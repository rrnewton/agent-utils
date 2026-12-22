//! Command-line entry point: argument parsing, help, and dispatch. One
//! command table drives the top-level help, per-command help, the
//! subcommand lists in usage errors, and how each command answers
//! `--json`, because the hand-written help beside the parser is how
//! five relay commands went undocumented and three commands
//! advertised a `--json` they ignored (#3358 agent-teams-cli-slice1).

use crate::deliver::deliverer_for_envelope;
use crate::envelope::{build_envelope, derived_key, message_id_with_agents, team_tag};
use crate::jsonfile::{read_json, write_json_atomic, DataError};
use crate::ledger::{
    accept, fence, list_entries, read_entry, receipt, retract, AcceptContext, PeerAuth,
};
use crate::model::{
    load_declaration, load_routes, load_teams, route_dirs, Declaration, RoutesFile, TeamsFile,
};
use crate::proof::{
    ancestry_has_agent, coordinator_liveness, identity_of, inside_unit, load_declarations,
    sender_standing, CoordinatorLiveness, SenderStanding,
};
use crate::route::{banner, read_frame, route_for, AttemptOutcome, Route};
use crate::sender::{
    exit_code_for, find_by_key, is_terminal, log_event, next_seq, read_outbox, write_outbox,
};
use crate::serve::{handle_verb_with_peer_auth, probe};
use crate::timeutil::{
    format_rfc3339_ms, now_unix, now_unix_ms, parse_duration_seconds, parse_rfc3339_ms,
};
use serde_json::{json, Value};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

const QUICKSTART: &str = include_str!("embedded_quickstart.md");
const USERGUIDE: &str = include_str!("embedded_userguide.md");

/// Which job a command belongs to, which is what groups the top-level
/// help. Everything still lives at the top level: grouping says which
/// commands are yours without moving any of them, and tiering the
/// protocol under `adv` is a later slice with aliases of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Message,
    Look,
    Setup,
    Relay,
    Repair,
    Protocol,
    Learn,
}

/// How a command answers `--json`, wherever the flag stands. The flag
/// has always been accepted after the command (and leading, which one
/// command-line reader documents), so this slice keeps both positions
/// and gives the flag an answer everywhere instead of moving it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JsonClass {
    /// One JSON document on stdout, whether it always printed one or a
    /// text answer grew a document beside it. A failure is the one
    /// `agent-teams-error/v1` document, unless the command already
    /// printed its own document and carries the verdict in its exit
    /// code, the way `check` and a refused `relay trust-key` do.
    Answers,
    /// No JSON form exists, for the stated reason: the output is a
    /// document, another system's protocol, or bytes that must stay
    /// exact. The flag refuses before the command does anything, so a
    /// script can try it and read the answer instead of guessing.
    Refuses(&'static str),
    /// The command answers, but the named subcommands don't: a link
    /// runner never returns, and relay setup prints a walkthrough for
    /// a person. Each pair is the subcommand and its reason.
    RefusesSome(&'static [(&'static str, &'static str)]),
}

/// A command's handler, carried by its table row so the dispatch
/// can't disagree with the help about which commands exist.
type Handler = fn(&Globals, &[String]) -> Result<i32, DataError>;

/// One row of the command table. The table drives the top-level help,
/// `help CMD`, `<command> --help`, the subcommand lists in usage
/// errors, how each command answers `--json`, and the dispatch itself,
/// because the hand-written help beside the parser is how five relay
/// commands went undocumented and three commands advertised a
/// `--json` they ignored. A row whose arm was never written doesn't
/// compile: every row but `--version`, which the global scan answers
/// before a command exists, names its handler.
struct Command {
    name: &'static str,
    group: Group,
    summary: &'static str,
    subcommands: &'static [&'static str],
    json: JsonClass,
    help: &'static str,
    run: Option<Handler>,
}

const fn row(
    name: &'static str,
    group: Group,
    summary: &'static str,
    subcommands: &'static [&'static str],
    json: JsonClass,
    help: &'static str,
    run: Option<Handler>,
) -> Command {
    Command {
        name,
        group,
        summary,
        subcommands,
        json,
        help,
        run,
    }
}

const DOCUMENT: JsonClass = JsonClass::Refuses("it's a document, and prose is the answer");

/// The message-state exit codes, spelled once so the commands that
/// return them can't describe them differently. The mapping itself is
/// `sender::exit_code_for`, and nothing here moves a code.
const STATE_EXITS: &str = "\
  0 delivered (or journaled) · 75 not settled (accepted, deferred,
  awaiting-pull, in-custody, claimed, typing, presented, undeliverable,
  and any state this build doesn't recognize) · 76 uncertain (ambiguous,
  ambiguous-expired, possibly_submitted, lost, failed, stranded) ·
  65 terminal and undelivered (expired, superseded, retracted, refused,
  fenced, journaled-halted) · 2 usage or configuration";

const COMMANDS: &[Command] = &[
    row("send", Group::Message, "send a message to another team, exactly once", &[], JsonClass::Answers, SEND_HELP, Some(cmd_send)),
    row("reply", Group::Message, "answer a message this host received", &[], JsonClass::Answers, REPLY_HELP, Some(cmd_reply)),
    row("retract", Group::Message, "tombstone a local message that hasn't been typed", &[], JsonClass::Answers, RETRACT_HELP, Some(cmd_retract)),
    row("status", Group::Message, "one message, from the outbox and the recipient", &[], JsonClass::Answers, STATUS_HELP, Some(cmd_status)),
    row("body", Group::Message, "the stored body of a message, byte-exact", &[], JsonClass::Refuses("the body is byte-exact, and wrapping it in JSON would make stdout something other than what was sent; --out FILE writes the bytes to a file instead"), BODY_HELP, Some(cmd_body)),
    row("outbox", Group::Message, "list this host's outbox", &[], JsonClass::Answers, OUTBOX_HELP, Some(cmd_outbox)),
    row("pump", Group::Message, "retry deferred and ambiguous messages", &[], JsonClass::Answers, PUMP_HELP, Some(cmd_pump)),
    row("seen", Group::Message, "has this host's ledger got a message?", &[], JsonClass::Answers, SEEN_HELP, Some(cmd_seen)),
    row("show", Group::Look, "teams, hosts, routes and freshness", &[], JsonClass::Answers, SHOW_HELP, Some(cmd_show)),
    row("coordinators", Group::Look, "who coordinates what here, plus the remote teams", &[], JsonClass::Answers, COORDINATORS_HELP, Some(cmd_coordinators)),
    row("check", Group::Look, "verify declarations, contacts and delivery targets", &[], JsonClass::Answers, CHECK_HELP, Some(cmd_check)),
    row("accepts", Group::Look, "this host's accepts_from rules for a fleet, or amend one sender", &["add-kind", "remove-kind"], JsonClass::Answers, ACCEPTS_HELP, Some(cmd_accepts)),
    row("probe", Group::Look, "what this host's own tools say, as JSON (for peers)", &[], JsonClass::Answers, PROBE_HELP, Some(cmd_probe)),
    row("topology", Group::Look, "check: merge topology.d fragments, report conflicts", &["check"], JsonClass::Answers, TOPOLOGY_HELP, Some(cmd_topology)),
    row("import", Group::Look, "convert a coordinators file; prints a proposal only", &[], JsonClass::Answers, IMPORT_HELP, Some(cmd_import)),
    row("init", Group::Setup, "declare a team on this host", &[], JsonClass::Answers, INIT_HELP, Some(cmd_init)),
    row("join", Group::Setup, "one-step setup: declaration plus the teams.json entry", &[], JsonClass::Answers, JOIN_HELP, Some(cmd_join)),
    row("ssh", Group::Setup, "enroll: make a key and print the authorized_keys line", &["enroll"], JsonClass::Refuses("it prints an authorized_keys line for another system's file, with ssh-keygen's own chatter beside it"), SSH_HELP, Some(cmd_ssh)),
    row("link", Group::Setup, "managed persistent ssh links: run, up, down, status", &["run", "up", "down", "status"], JsonClass::RefusesSome(&[("run", "the link runner pings until it's stopped, so there's no one answer to print; link status is the bounded read")]), LINK_HELP, Some(cmd_link)),
    row("relay", Group::Relay, "the chat relay: status, keys, quarantine, alarms, strangers", &["setup", "status", "announce", "teams", "confirm", "trust-key", "keys", "untrust-key", "reset-sig-v2", "ban", "unban", "alarms", "keygen", "quarantine", "possibly"], JsonClass::RefusesSome(&[("setup", "it prints a walkthrough with config snippets for a person to follow, and it writes nothing a script could read back")]), RELAY_HELP, Some(cmd_relay)),
    row("prune", Group::Repair, "drop terminal entries 30 days past not_after", &[], JsonClass::Answers, PRUNE_HELP, Some(cmd_prune)),
    row("resolve", Group::Repair, "settle one ledger entry by hand, on the receiving host", &[], JsonClass::Answers, RESOLVE_HELP, Some(cmd_resolve)),
    row("serve", Group::Protocol, "the route endpoint: banner, one frame, one answer", &[], JsonClass::Refuses("stdout is the route protocol itself -- a banner line, then one JSON answer -- and a flag can't reshape a wire format"), SERVE_HELP, Some(cmd_serve)),
    row("accept", Group::Protocol, "claim an envelope in a ledger and deliver it once", &[], JsonClass::Answers, ACCEPT_HELP, Some(cmd_accept)),
    row("receipt", Group::Protocol, "one ledger entry as JSON, reconciled first", &[], JsonClass::Answers, RECEIPT_HELP, Some(cmd_receipt)),
    row("fence", Group::Protocol, "bar a message ID before it arrives", &[], JsonClass::Answers, FENCE_HELP, Some(cmd_fence)),
    row("drain-one", Group::Protocol, "bounded delivery-on-arrival helper; prints nothing", &[], JsonClass::Refuses("it's a helper the deliverer spawns with stdout discarded, and it prints nothing to give a form to"), DRAIN_ONE_HELP, Some(cmd_drain_one)),
    row("hook", Group::Protocol, "harness hook for the hook-inbox deliverer", &[], JsonClass::Refuses("stdout becomes prompt text for the harness that ran the hook, so it isn't ours to reshape"), HOOK_HELP, Some(cmd_hook)),
    row("relay-in", Group::Protocol, "one admitted relay post on stdin, from a chat bridge", &[], JsonClass::Answers, RELAY_IN_HELP, Some(cmd_relay_in)),
    row("quickstart", Group::Learn, "five minutes: two teams on one host, one message", &[], DOCUMENT, "agent-teams quickstart\n\n  Print the quickstart: set up two teams on one host, send one\n  message, and see what exactly-once buys you. Exit 0.\n", Some(cmd_quickstart)),
    row("userguide", Group::Learn, "the full guide: routes, relay, exits, exactly-once", &[], DOCUMENT, "agent-teams userguide\n\n  Print the full user guide, including the files each command reads,\n  the route drivers, the chat relay, and the exactly-once rules.\n  Exit 0.\n", Some(cmd_userguide)),
    row("help", Group::Learn, "this help, or one command's: help [CMD [SUBCOMMAND]]", &[], DOCUMENT, "agent-teams help [CMD [SUBCOMMAND]]\n\n  With no topic, the top-level help. With a command (and a\n  subcommand where one exists), that command's help -- the same text\n  `agent-teams CMD --help` prints. An unknown topic is a usage error\n  (exit 2) that names what does exist, rather than the full help\n  under a name that isn't a command.\n", Some(cmd_help)),
    row("--version", Group::Learn, "version and build commit, or JSON under --json", &[], JsonClass::Answers, "agent-teams --version\n\n  The version and the build commit the stamp beside the binary\n  names. Either order with --json answers one\n  agent-teams-version/v1 document instead. --version works before\n  the command only, so a message whose text is --version is a\n  message. Exit 0.\n", None),
];

/// The table row for a name the dispatch accepts.
fn command(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// A command's subcommands as a usage error lists them, so an error
/// can't name fewer verbs than the parser runs.
fn subcommand_list(name: &str) -> String {
    command(name)
        .map(|c| c.subcommands.join(", "))
        .unwrap_or_default()
}

/// Why `--json` refuses this call, when it does. Nothing has run yet,
/// so a refused enroll makes no key and a refused body writes no file.
fn json_refusal(cmd: &Command, args: &[String]) -> Option<String> {
    let unsupported = |what: &str, why: &str| format!("{what} has no --json form: {why}");
    match cmd.json {
        JsonClass::Answers => None,
        JsonClass::Refuses(why) => Some(unsupported(cmd.name, why)),
        JsonClass::RefusesSome(some) => {
            let sub = positional(args).into_iter().next()?;
            some.iter()
                .find(|(name, _)| *name == sub)
                .map(|(name, why)| unsupported(&format!("{} {name}", cmd.name), why))
        }
    }
}

/// The top-level help, rendered from the table so a command can't exist
/// without a row or keep a row after it stops existing. The prose
/// around the rows stays hand-written, since the two things a new user
/// needs first -- what a fleet is, and which commands aren't theirs --
/// aren't in any single row.
fn top_help() -> String {
    let mut out = String::from(
        "\
agent-teams: message another team's coordinator, across hosts, exactly once

A team is one host's agents under one coordinator. A fleet is all the
teams across hosts on the same repository; in `FLEET@HOST` the name before
the `@` is the fleet and the whole address names one team. Only a team's
coordinator, a lieutenant the root granted a revocable team-speaker right
(`agentctl org speaker grant NAME`, registry teams with an agentctl queue
only), or a registered service may send; all of them are proved from the
process ancestry, nearest registered agent first. Mail goes to the other
team's coordinator, or to a current team speaker when it names one. Every
route ends at the receiving host's own `agent-teams accept`, which claims
the message ID in that team's ledger before handing it to a local
deliverer, so retries and second routes cannot deliver twice. Command and
flag names, teams.json keys, teams.d paths and JSON team fields keep their
historical names.

Usage: agent-teams [--teams FILE] [--routes DIR]... [--state-dir DIR]
                   <command> [args] [--json]

       agent-teams help <command>   one command's flags, JSON and exits
",
    );
    let groups: &[(Group, &str)] = &[
        (Group::Message, "Message a team"),
        (Group::Look, "Look at what's here"),
        (Group::Setup, "Set up teams and routes"),
        (Group::Relay, "The chat relay"),
        (Group::Repair, "Repair a ledger by hand"),
        (
            Group::Protocol,
            "Run by routes, bridges and deliverers, not by hand",
        ),
        (Group::Learn, "Learn more"),
    ];
    for (group, heading) in groups {
        out.push_str(&format!("\n{heading}\n"));
        for cmd in COMMANDS.iter().filter(|c| c.group == *group) {
            out.push_str(&format!("  {:<14}{}\n", cmd.name, cmd.summary));
        }
    }
    out.push_str(
        "\
Global options, which stand before or after the command
  --teams FILE     teams.json (default $AGENT_TEAMS_FILE, else
                   $XDG_CONFIG_HOME/agent-teams/teams.json).
  --routes DIR     Extra routes directory, repeatable (after routes.d and
                   $AGENT_TEAMS_ROUTES_PATH).
  --state-dir DIR  State directory (default $AGENT_TEAMS_STATE_DIR, else
                   $XDG_STATE_HOME/agent-teams). Ledgers, outboxes,
                   declarations, keys and link records live here, per
                   host; never put it in a tree that syncs between hosts.
  --json           One JSON document on stdout and nothing else, where
                   the command has a form for it. A failure is one
                   agent-teams-error/v1 document, with the same message
                   still on stderr and the exit code unchanged; documents,
                   protocol endpoints and a few others refuse the flag by
                   name before doing anything. `help <command>` says which.

  There is no project to discover and no -C: the configuration is this
  host's, found the same way from any directory. $AGENT_TEAMS_HOST names
  this host where its hostname isn't the name the teams file uses,
  $AGENT_TEAMS_AGENTCTL picks the agentctl binary designation reads shell
  out to, and $AGENT_TEAMS_SELF_BIN the binary a deliverer spawns.

  --help and --version work in command position only -- agent-teams
  --help, <command> --help, help <command>, and --help immediately
  after a known subcommand however the command spells it, so relay
  quarantine list --help, accepts FLEET add-kind --help and relay
  --team T status --help all print help. A --help or --version
  later in the line belongs to the command, as an option's value or an argument it doesn't know. A value is never taken
  from the line either: --text --json is a message whose text is --json,
  and everything after init's --argv belongs to the deliverer command.

Exit status, in short
  Message commands carry the message's state: 0 delivered, 75 not
  settled, 76 uncertain, 65 terminal and undelivered, and 77 when
  backpressure queued nothing. Checks and lookups use 1 for \"no\" or
  \"problems found\", and 2 is usage or configuration everywhere.
  `help <command>` spells out the codes that command returns, since
  they aren't the same set twice.

Examples
  agent-teams init tools --registry ~/work/dev-tools/.agentctl --accepts-from sim
  agent-teams send sim --text 'Please hold landing' --kind hold --topic ci-hold
  agent-teams check --strict
",
    );
    out
}

/// One command's help, with the state exits appended where the command
/// returns them. The placeholder keeps that paragraph in one place.
fn command_help(cmd: &Command) -> String {
    cmd.help.replace("@STATE_EXITS@", STATE_EXITS)
}

/// `help [CMD [SUBCOMMAND]]`. An unknown topic refuses by name instead
/// of printing the full help under a name that isn't a command.
fn cmd_help(_globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let Some((name, rest)) = args.split_first() else {
        print!("{}", top_help());
        return Ok(0);
    };
    let Some(cmd) = command(name) else {
        return Err(err(
            "usage",
            format!(
                "unknown command {name:?}; see agent-teams help ({})",
                COMMANDS
                    .iter()
                    .map(|c| c.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    };
    if let Some(sub) = rest.first() {
        if !cmd.subcommands.contains(&sub.as_str()) {
            return Err(err(
                "usage",
                if cmd.subcommands.is_empty() {
                    format!("{} has no subcommands, so {sub:?} isn't one", cmd.name)
                } else {
                    format!(
                        "unknown {} subcommand {sub:?}; subcommands: {}",
                        cmd.name,
                        subcommand_list(cmd.name)
                    )
                },
            ));
        }
    }
    print!("{}", command_help(cmd));
    Ok(0)
}

/// Whether the line asks for a command's help: `--help` or `-h`
/// immediately after the command, or immediately after a known
/// subcommand in the position that command spells it. The positions
/// differ and all of them count, because the help itself teaches
/// them: the subcommand is usually the first word, wherever the
/// options before it stood (`relay --team T status --help`), it
/// follows the fleet for `accepts FLEET add-kind --help`, and relay
/// nests two more verbs under it (`relay quarantine list --help`,
/// `relay possibly dismiss --help`). Words are read through
/// `flag_tokens`, so an option's value can't pose as a subcommand,
/// and a `--help` after an argument rather than a verb -- `relay
/// confirm s1 --help`, `relay quarantine dismiss ID --help` -- still
/// belongs to the command. Topology keeps its older, wider rule
/// inside its own handler.
fn wants_command_help(cmd: &Command, args: &[String]) -> bool {
    let is_help = |a: Option<&String>| matches!(a.map(String::as_str), Some("--help" | "-h"));
    if is_help(args.first()) {
        return true;
    }
    // The words of the line with their places in it: no flags, and no
    // option values, which belong to the option that took them.
    let words: Vec<(usize, &str)> = flag_tokens(args)
        .into_iter()
        .filter(|(_, token)| !token.starts_with('-'))
        .map(|(at, token)| (at, token.as_str()))
        .collect();
    let help_after = |at: usize| is_help(args.get(at + 1));
    let Some(&(first_at, first)) = words.first() else {
        return false;
    };
    if cmd.subcommands.contains(&first) && help_after(first_at) {
        return true;
    }
    let Some(&(second_at, second)) = words.get(1) else {
        return false;
    };
    match cmd.name {
        // accepts FLEET add-kind, the canonical spelling.
        "accepts" => cmd.subcommands.contains(&second) && help_after(second_at),
        "relay" => {
            matches!(
                (first, second),
                ("quarantine", "list" | "retry" | "dismiss" | "drop") | ("possibly", "dismiss")
            ) && help_after(second_at)
        }
        _ => false,
    }
}

const SEND_HELP: &str = r#"agent-teams send FLEET[@HOST] (--file FILE | --text TEXT) [--key KEY | --again]
      [--topic SLUG] [--supersedes KEY]... [--ttl DUR | --expires TIME]
      [--kind info|request|hold|resume|reply] [--private]
      [--from-service NAME] [--from-team FLEET] [--to-agent NAME]
      [--in-reply-to ID] [--queue-anyway] [--json]

  Send one message to another team and walk its routes now. The
  outbox entry is written before any route runs, and the receiving
  host claims the message ID in its ledger before delivering, so
  re-running the same send is a retry of the same key rather than a
  second copy. --file - reads stdin, and --text wins when both
  appear. --expires wins over --ttl. A team missing from teams.json
  resolves through a live coordinator index entry on this host.

  --to-agent NAME addresses one agent at the destination; the
  receiver delivers to that person only when they are a current team
  speaker, and otherwise to the coordinator with a warning line.
  Example: agent-teams send sim --to-agent lt --text 'Can sim land?'
  --in-reply-to ID links the message to the one it answers, which is
  what `reply` sets for you and what an acknowledgement names by
  hand. The sender team's declaration may allow-list destinations
  (may_send_to: fleet or fleet@host); refused destinations name the
  allowed front door. Only a coordinator, a granted team speaker, or
  a registered service (--from-service NAME, with --from-team naming
  the team it speaks for where the service entry doesn't) may send.

  --json answers {"id","key","state","tag","steps":[...]}, with
  "undeliverable" added where a local target pre-flight kept the
  message deferred. A same-key retry answers JSON too, carrying
  "retry": true and a detail that says "retry of the same key", so a
  caller never has to parse text on exactly the path a retry takes.
  A failure is one agent-teams-error/v1 document with no id or state
  in it, because a refusal that queued nothing must not read as
  custody.

EXIT STATUS
@STATE_EXITS@
  77 backpressure: nothing was queued, because the destination
  already has 3 unsettled outbox messages or one over 15 minutes
  old; --queue-anyway overrides it, and a same-key retry is answered
  before this check. 65 also covers a key conflict (the same key
  with a different body) and a repeat of a settled message under a
  derived key. Sender proof and may_send_to refusals are 2.
"#;

const REPLY_HELP: &str = r#"agent-teams reply ID (--file FILE | --text TEXT) [--key KEY]
      [--to-agent NAME] [--from-team FLEET] [--queue-anyway] [--json]

  Answer a message this host's ledgers hold. The reply goes to the
  sender's team, and to the team speaker who sent the original when
  one did; --to-agent only overrules that. The key defaults to
  reply:ID, the kind is reply, and the in-reply-to link is set for
  you, so flags that belong to a fresh send (--ttl, --topic,
  --private, --from-service) aren't forwarded. --from-team names the
  sending team where the ancestry proof needs it.

  Output, JSON and exits are send's, backpressure at 77 included; an
  ID no ledger here holds is 2.

EXIT STATUS
@STATE_EXITS@
  77 backpressure, with nothing queued; --queue-anyway overrides it.
"#;

const RETRACT_HELP: &str = r#"agent-teams retract ID [--json]

  Tombstone a message whose recorded recipient queue is on this
  host, so it isn't typed. Protocol 1 has no retract verb, so a
  message to another host refuses here rather than pretending.
  --json answers {"schema":"agent-teams-retract/v1","id","outcome",
  "state"} where the outcome is retracted, too-late or unknown.

EXIT STATUS
  65 retracted (terminal, and undelivered on purpose) · 1 too late,
  or the receiving ledger never had it · 2 no outbox entry here, no
  declaration for the recipient team, or a remote destination.
"#;

const STATUS_HELP: &str = r#"agent-teams status ID [--json]

  One message, from this host's outbox, its ledgers, and the
  recipient: a non-terminal outbox entry is queried over the routes
  when status runs, and the outcome it learns is recorded, so this
  isn't a pure read however it looks. delivery_outcome is pending,
  delivered, possibly_submitted, failed, or "expired undelivered
  (held)" where a receiver-held message is past not_after. A held
  message shows its since and a bounded, sanitized reason.

  --json answers {"id","outbox","delivery_outcome","recipient_state",
  "expired_held","ledger"}, with the raw outbox row and ledger entry
  where they exist and null where they don't.

EXIT STATUS
@STATE_EXITS@
  The code follows the recipient state, else the ledger's, else the
  outbox's. An ID nothing here knows is the one asymmetry worth
  knowing: text exits 76 (uncertain, which is the honest answer)
  while --json exits 75, because the JSON path maps the state name
  "unknown" through the same table and an unrecognized state is not
  settled. Both are pinned by tests rather than quietly aligned,
  since a caller may already branch on either.
"#;

const BODY_HELP: &str = r#"agent-teams body ID [--team FLEET] [--out FILE] [--force] [--raw]

  The stored body of ID, byte-exact: printed exactly as sent, never
  the rendered and escaped form, and verified against the stored
  body_sha256 first. The provenance line goes to stderr so stdout is
  the body and nothing else. --out writes FILE with mode 0600,
  follows no symlink, and refuses to overwrite unless --force is
  given. --raw permits control characters on a terminal.

  This is the one strict parser in the tool: an unknown flag, an
  extra argument, a missing value, or a flag where a value belongs
  is a usage error, because a command that prints exact bytes
  shouldn't guess which bytes you meant. There's no --json form for
  the same reason. It refuses by name when no stored body remains or
  its hash doesn't match, and prints nothing to stdout then.

EXIT STATUS
  0 printed or written · 2 usage, an unknown ID, no stored body, a
  hash mismatch, or a refused --json.
"#;

const OUTBOX_HELP: &str = r#"agent-teams outbox [--json]

  List this host's outbox, one line per message, with undeliverable
  and held reasons where they apply. --json answers a bare array of
  the raw stored rows, sorted by ID -- envelope, body, proof and
  attempts included -- which is the shape it has always had. Rows
  that won't parse are skipped rather than failing the listing.

EXIT STATUS
  0, including for an empty outbox.
"#;

const PUMP_HELP: &str = r#"agent-teams pump [--retry-refused] [--deferred] [--json]

  Retry deferred and ambiguous messages, one pump per state
  directory at a time. --deferred retries only deferred ones, which
  is how the watcher pumps, so an accepted message isn't re-asked
  about every few minutes. Before walking, the pump replays held
  relay posts, delivers due assemblies, raises stranger alarms and
  drains quarantine, all under the same lock. An entry it can't walk
  is reported with the reason and kept, never skipped silently, and
  a refused ID is never reopened: --retry-refused names the
  successor key to send instead.

  --json answers one agent-teams-pump/v1 document: {"ran","entries":
  [{"id","outcome","state","reason","exit_code"}...],"worst","detail"},
  where an outcome
  is walked, skipped or refused. Every row carries every field:
  "exit_code" is the walked entry's code and null for a skipped or
  refused one, which contributed no code, "state" is always a
  string, and "reason" is null where the entry was walked. "ran" is
  false where another pump held the lock and nothing was done.

EXIT STATUS
  The numeric maximum of the walked entries' codes, so 76 masks 75
  masks 65, and 0 where there was nothing to do, everything was
  skipped, or another pump was running. Per entry:
@STATE_EXITS@
"#;

const SEEN_HELP: &str = r#"agent-teams seen ID [--json]

  Has this host's ledger got ID, and in what state? Finished typing
  is folded into the ledger first, so the answer is the queue's real
  outcome rather than the hand-over state recorded at accept.
  --json answers {"schema":"agent-teams-seen/v1","id","known",
  "team","state","recorded_at"}.

EXIT STATUS
  0 for any ledger state, delivered or not · 1 not seen here · 2
  usage. The state itself isn't in the code, which is what status
  and receipt are for.
"#;

const SHOW_HELP: &str = r#"agent-teams show [FLEET] [--json]

  Teams, hosts, routes and freshness, with each entry's contacts and
  effective routes and this host's accepts_from rules. A team nobody
  has reviewed in over 7 days says stale?. FLEET narrows the text
  listing to that fleet; in --json it narrows accepts_from only,
  because the document is the raw teams file plus "route_names",
  "warnings" and "accepts_from", and reshaping a document callers
  already read isn't this slice's business. Route warnings print in
  text and aren't in the JSON warnings.

EXIT STATUS
  0, including for a fleet the file doesn't name · 2 where the teams
  or routes files won't load.
"#;

const COORDINATORS_HELP: &str = r#"agent-teams coordinators [--json]

  Who coordinates what on this host, from the per-host coordinator
  index, plus the teams file's entries on other hosts with their
  routes. This is the command to run before guessing a team name:
  each row names the team, the coordinator, live or stale, the
  harness directory, and the repository origin where one was found.
  An unreadable teams or routes file degrades to the local rows
  rather than failing the question. --json answers
  {"host","local":[...],"remote":[...]}, with the local rows'
  team, coordinator, registry, harness directory, repository
  origins and liveness, and the remote rows' team, coordinator,
  host and routes.

EXIT STATUS
  0, including where nobody is known.
"#;

const CHECK_HELP: &str = r#"agent-teams check [FLEET[@HOST]]... [--strict] [--json]

  Verify declarations, contacts and routes, and flag unhealthy
  delivery targets (pinned, missing, archived, not live, child,
  wrong root) with the command that fixes each one. --strict turns
  warnings into problems, including state sitting under a config
  tree that might sync between hosts. A target matches a fleet name
  or anything starting fleet@, so it selects the fleet rather than
  one entry, and the global checks run whatever you name. The check
  shells out for liveness and agentctl capability, so it reads more
  than files.

  --json answers {"ok","problems":[...],"lines":[{"kind","detail",
  "severity","fix"}...]} at both exit codes, so a caller reads the
  verdict from the document or the code as it prefers.

EXIT STATUS
  0 clean · 1 any problem · 2 where the configuration won't load.
"#;

const ACCEPTS_HELP: &str = r#"agent-teams accepts FLEET [--json]
agent-teams accepts FLEET add-kind SENDER KIND... [--json]
agent-teams accepts FLEET remove-kind SENDER KIND... [--json]

  This host's accepts_from rules for FLEET, which is the supported
  way to read them; never open declaration.json for this.
  add-kind adds kinds to one exact sender string, creating it with
  only those kinds where it's absent and keeping every other rule
  and declaration field. remove-kind edits only that exact string,
  so a bare or scoped sibling may still accept what you removed, and
  it refuses to take a sender's last kind away. KIND is
  info|request|hold|resume|reply.

  An amendment prints the listing it leaves behind, JSON included:
  --json answers {"team","accepts_from":[...]} on all three forms.

EXIT STATUS
  0 · 2 for an invalid fleet name, no declaration, an unknown verb
  or kind, or a refused amendment.
"#;

const PROBE_HELP: &str = r#"agent-teams probe [--json]

  What this host's own tools say, for peers: declarations, deliverers,
  accepts_from rules, relay keys and channels, coordinator liveness,
  and findings. It's JSON with or without the flag, since a peer
  reading it over a route is the only audience it has ever had, and
  a declaration that won't load becomes a finding rather than a
  failure. It never reads another host's panes. The document is
  {"outcome":"probe","host","boot_id","protocol","teams":[...],
  "findings":[...],"echo"}, one teams row per local declaration.

EXIT STATUS
  0.
"#;

const IMPORT_HELP: &str = r#"agent-teams import --coordinators-file FILE --team NAME [--json]

  Convert a per-host coordinators file into a proposed teams.json
  and routes file, with notes naming everything that didn't map.
  JSON with or without the flag -- {"teams.json":{...},
  "routes.d/imported.json":{...},"notes":[...]} -- and it prints
  only: review the proposal, then write it yourself.

EXIT STATUS
  0 · 2 where the file won't load or the team name isn't valid.
"#;

const INIT_HELP: &str = r#"agent-teams init FLEET (--registry R | --coordinator-self [--coordinator-pid PID])
      [--deliver agentctl-queue|hook-inbox|command] [--argv CMD...]
      [--accepts-from SENDER]... [--accepts-relay-from HUB]...
      [--relay ROUTE:CHANNEL:SENDER=FLEET[@HOST][,SENDER=FLEET[@HOST]...]]...
      [--json]

  Declare a team on this host. --registry names only the registry and
  resolves its designated coordinator at send time, which is the form
  to prefer; --coordinator-self pins the current harness process and
  says so, because that pin goes stale when the session retires.
  --registry wins where both appear. --accepts-from SENDER is fleet,
  fleet@host or service:NAME[@host], and a bare fleet means that
  fleet on any host.

  Everything after --argv belongs to the command deliverer, exactly
  as typed, so init's own flags come before it and a deliverer flag
  spelled --json or --teams stays the deliverer's. Re-running init
  keeps accepts_from (where you name none), comments, may_send_to and
  relay channels, and resets limits, the default TTL and
  accepts_relay_from.

  --json answers one agent-teams-init/v1 document: the team, host,
  declaration path and deliverer kind, with the warnings the text
  form prints carried as "warnings" rather than dropped.

EXIT STATUS
  0 declared · 2 for an invalid name, neither --registry nor
  --coordinator-self, a dead coordinator pid, or a bad --relay spec.
"#;

const JOIN_HELP: &str = r#"agent-teams join FLEET --registry R [--accepts-from SENDER]... [--json]

  One-step team setup on this host: the declaration, then this host's
  entry in teams.json where it isn't there yet. Join forwards its
  arguments to init, so init's whole surface works here, --argv
  included. A teams file that won't load falls back to a fresh
  skeleton before writing, which is worth knowing before you run it
  against a file you care about.

  --json answers one agent-teams-join/v1 document, with init's
  document nested under "init" and "added" saying whether the entry
  was new. A failure after the declaration landed is the one error
  document, not a half-printed success.

EXIT STATUS
  0, including where the entry already existed · 2 as init, or where
  teams.json hasn't got the shape an entry needs.
"#;

const SSH_HELP: &str = r#"agent-teams ssh enroll --peer HOST [--from ADDR]

  Make this host's key for a peer under the state directory, at mode
  0700 for the directory, and print the authorized_keys line to
  install there. The line's forced command is
  `serve --stdio --peer <this host> --peer-auth key`, and only that
  line passes --peer-auth key: the key's holder can choose neither
  flag, which is what makes an authenticated peer mean anything. An
  existing key is kept. There's no --json form, since the output is
  a line for another system's file.

EXIT STATUS
  0 · 2 for another verb, no --peer, or a keygen failure.
"#;

const LINK_HELP: &str = r#"agent-teams link run ROUTE
agent-teams link up ROUTE [--json]
agent-teams link down ROUTE [--json]
agent-teams link status [ROUTE] [--json]

  Managed persistent ssh links. Health skips a route only while it is
  fresher than twice link.ping_seconds (default 30); status names a
  stale record, and a manual down stays down. `up` pings once and
  records what it found, `run` keeps pinging on the route's own
  interval until it's stopped, and `down` asks ssh to exit the master
  and records a manual down without looking the route up first.

  --json answers agent-teams-link-status/v1 for status, with each ssh
  route's recorded health as an object rather than JSON embedded in a
  line, plus whether the record is stale and why. up and down answer
  agent-teams-link/v1. run refuses the flag, since it never returns.

EXIT STATUS
  status 0, including for a route name nothing defines, which reads
  as no ssh routes · up 0 where the peer answered and 1 where it
  didn't · down 0 · 2 for an unknown verb, an undefined or non-ssh
  route, or a route whose link mode is none.
"#;

const RELAY_HELP: &str = r#"agent-teams relay <subcommand> ...

  The chat relay, which is provider-neutral: Slack, Discord, or any
  bridge that reports the poster's sender ID and can post into a
  channel. Unconfirmed claims are never admitted. The bridge's
  inbound hand-off is relay-in, a top-level command of its own.

  setup [--team T] [--provider slack|discord|generic]
        [--channel-name NAME] [--channel ID] [--route R] [--sender-id ID]
        [--peer ID=FLEET[@HOST]]... [--repo-url URL]
      Print the owner steps and config snippets. It creates no
      channel and writes nothing, so there's no --json form of a
      walkthrough. --repo-url is accepted and not read, because
      operators copy older help.
  status [--json]
      Relay routes, channels, candidates, quarantine and part
      assemblies. Text and JSON don't carry quite the same facts:
      open alarms and refused parts are text-only, assembly bytes
      JSON-only.
  announce --route R [--team T] [--sender-id ID] [--repo-url URL]
        [--print | --json]
      Post this team's announce, or print the post instead. Even
      --print creates the signing key where it's missing, and --json
      describes a posted announce, so the two flags refuse each other.
  teams [--repo ID | --repo-url URL] [--json]
      Teams learned in the channel, confirmed and candidate. --repo
      wins where both appear, and --json is a bare array of the raw
      store rows.
  confirm SENDER [--team T] [--owner-approved] [--json]
      Confirm a candidate mapping by a trusted-route check or by owner
      approval, then drain what quarantine held for it. Where no route
      confirms the claim, nothing is admitted and the answer names the
      one line an owner can approve it with.
  trust-key FLEET@HOST [--replace] [--json]
      Trust only that team's signing key, read from its host's verified
      probe over a trusted route. It maps no sender, so it works with
      a shared relay bot. Re-keying needs --replace, and trusting a key
      releases quarantined posts claiming FLEET@HOST.
  keys [--json]                 List trusted signing keys.
  keygen --team T [--json]
      Create this team@host's signing key where it's missing and print
      the public key and its fingerprint. The private seed stays in
      this host's state at mode 0600 and is never posted, in JSON
      either.
  untrust-key FLEET@HOST [--json]   Remove a trusted signing key.
  reset-sig-v2 FLEET@HOST [--json]
      Clear a trusted key's sticky v2 record after that peer rolled
      back to a v1 build, so its sig-only envelopes are admitted again.
  ban SENDER [--json] / unban SENDER [--json]
      Stop a sender's alarm and drop its posts, or make it a stranger
      again until it's confirmed.
  alarms [--json]
      Open stranger, integrity and unparseable alarms. This isn't a
      pure read: it replays held body-hash posts and raises due
      alarms, which can deliver notices.
  quarantine [list] [--json]
      Quarantined posts, with peer fields escaped in text. --json is a
      bare array of the raw posts, envelope and post text included.
  quarantine retry [ID] [--json]
      Retry one quarantined post, or all of them where no ID is named.
  quarantine dismiss ID [--json]    (alias: drop)
      Remove a quarantined post without delivering it, and close the
      alarms that named it.
  possibly [--json]
      Late message parts that may have been delivered, kept and never
      retyped.
  possibly dismiss ID [--json]
      Print the kept texts and record them as dismissed. --json
      carries the texts as strings rather than escaped blocks. Any
      other word after possibly isn't a verb it has, so it lists
      what's held, the way extra positionals are ignored elsewhere.

  Each --json form above is one document at every exit code the
  subcommand returns, including the refusals trust-key and confirm
  used to print as prose, and including a re-key, whose old key
  travels in the document instead of before it.

EXIT STATUS
  0 for most of it · 1 where confirm couldn't confirm, trust-key
  found no key or refused a re-key, untrust-key or reset-sig-v2 had
  nothing recorded, or a quarantine ID isn't there · 2 for usage, an
  unknown sender, route or target, a remap conflict, and possibly
  dismiss where nothing is held or a relay sweep is working on the ID
  (run it again). quarantine retry is 0 even where nothing matched.
"#;

const PRUNE_HELP: &str = r#"agent-teams prune [FLEET] [--json]

  Drop terminal entries 30 days past their own not_after. A named
  fleet prunes only that ledger and skips the outbox; unnamed prunes
  every ledger plus the outbox. --json answers one
  agent-teams-prune/v1 document with the count per store and the
  total, stores that lost nothing included.

EXIT STATUS
  0 · 2 where a store won't load or write.
"#;

const RESOLVE_HELP: &str = r#"agent-teams resolve ID (--fence | --mark-delivered) [--team FLEET] [--json]

  Settle one ledger entry by hand, on the receiving host, where the
  evidence a person has is better than the evidence the ledger has.
  Nothing checks that a human is running it, so the restraint is
  yours: marking an uncertain message delivered is a claim other
  commands will believe. --mark-delivered wins where both flags
  appear, and --team picks the ledger where several could hold the
  ID. --json answers one agent-teams-resolve/v1 document.

EXIT STATUS
  0 settled · 2 where no entry holds the ID, or neither flag is given.
"#;

const SERVE_HELP: &str = r#"agent-teams serve --stdio --peer HOST [--peer-auth key|asserted]

  The protocol endpoint every route ends at, run by routes and by
  enrolled authorized_keys lines rather than by hand. It prints one
  banner line, reads at most one length-prefixed frame, and answers
  with one compact JSON line, so stdout is the wire format and takes
  no --json flag. Verbs are ping, probe, receipt, fence and accept.

  --stdio is a marker every generated and enrolled command carries,
  and the handler doesn't check it; --peer defaults to unknown where
  a route doesn't name one. Only the forced command `ssh enroll`
  prints passes --peer-auth key, and only an authenticated peer may
  carry the one hub hop a relayed envelope claims. Routes never pass
  it, so their peer stays asserted.

EXIT STATUS
  0 for every protocol answer, no frame and a malformed frame
  included · 2 for a bad --peer-auth or a stdout failure.
"#;

const ACCEPT_HELP: &str = r#"agent-teams accept --protocol 1 [--team T] (--envelope - | --envelope-base64 B)

  Claim an envelope in the receiving team's ledger and deliver it
  once. JSON with or without --json. --envelope-base64 wins where
  it's present and stdin is read otherwise; --team and the value of
  --envelope aren't read, because the envelope names its own team,
  and both stay accepted because routes and tests spell them.

EXIT STATUS
  0 for every protocol answer, a route refusal included · 2 for bad
  base64, bad JSON, or a ledger error.
"#;

const RECEIPT_HELP: &str = r#"agent-teams receipt ID [--team T] [--json]

  One ledger entry as JSON, with or without the flag. Queue delivery
  is reconciled first, so a receipt reflects what the queue really
  did rather than the hand-over state recorded at accept, and that
  reconciliation can write.

EXIT STATUS
@STATE_EXITS@
  An ID nothing knows answers {"known": false, "state": "unknown"}
  and exits 75, since an unrecognized state is not settled. Text
  `status` calls the same ID uncertain at 76; both are pinned.
"#;

const FENCE_HELP: &str = r#"agent-teams fence ID --team T [--not-after TIME] [--json]

  Bar a message ID before it arrives, so a later copy is refused
  rather than delivered. --not-after defaults to seven days out.
  JSON with or without the flag, including the error object a fence
  it couldn't write answers with.

EXIT STATUS
  0, the error object included · 2 for a missing ID or team, or an
  I/O failure.
"#;

const DRAIN_ONE_HELP: &str = r#"agent-teams drain-one --queue-dir D --registry R --agent A --id ID
      --ready-timeout S [--state-dir DIR] [--team T]

  The bounded delivery-on-arrival helper the deliverer spawns, with
  stdout discarded. It runs one lock-guarded agentctl drain and logs
  the outcome, and it prints nothing, so --json has no form here.
  --state-dir after the command is a spelling the deliverer
  generates, which is one reason the global options work in that
  position too.

EXIT STATUS
  0 whenever the required arguments parse, whatever the drain does ·
  2 for a missing flag or a non-numeric timeout.
"#;

const HOOK_HELP: &str = r#"agent-teams hook [--team FLEET]

  The harness hook for the hook-inbox deliverer: it claims queued
  items by rename, prints sanitized text for the harness to present,
  and marks what it printed presented. Stdout becomes prompt text,
  so there's no --json form. An unknown --team is a silent success,
  since a hook that fails a turn over a team nobody declared helps
  nobody.

EXIT STATUS
  0 · 2 where the declarations won't load.
"#;

const RELAY_IN_HELP: &str = r#"agent-teams relay-in --route R --peer-sender ID [--channel C] [--thread T]
      [--thread-reply true|false]

  Run by a chat bridge for one admitted relay post on stdin, and
  never typed as a prompt. Envelopes go to the ledger, receipts
  update the outbox, and posts for other teams are filtered silently.
  --thread-reply says whether the post was in a thread, which decides
  whether a receipt counts as in-thread; only the exact value true
  counts. It answers one compact JSON line, {"outcome","detail",
  "receipt_text","receipt_posted"}, with or without --json, because
  the bridge checks the exit and then reads that line.

EXIT STATUS
  0 for every handled post · 2 for a missing required flag, a stdin
  failure, or a relay error.
"#;

struct Globals {
    teams_path: Option<PathBuf>,
    routes_extra: Vec<PathBuf>,
    state: PathBuf,
    config: PathBuf,
    host: String,
    json: bool,
}

impl Globals {
    fn teams_file(&self) -> PathBuf {
        if let Some(path) = &self.teams_path {
            return path.clone();
        }
        if let Ok(path) = std::env::var("AGENT_TEAMS_FILE") {
            return PathBuf::from(path);
        }
        self.config.join("teams.json")
    }
    fn load_teams(&self) -> Result<TeamsFile, DataError> {
        load_teams(&self.teams_file())
    }
    fn load_routes(&self) -> Result<RoutesFile, DataError> {
        load_routes(&route_dirs(&self.config, &self.routes_extra))
    }
    fn links_dir(&self) -> PathBuf {
        self.state.join("links")
    }
}

fn err(code: &'static str, message: impl Into<String>) -> DataError {
    DataError::new(code, message)
}

/// Run the CLI; returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    match run_inner(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("agent-teams: {e}");
            error_exit(&e)
        }
    }
}

/// The exit code an error carries. Message state lives in the codes
/// handlers return; an error is a settled refusal, backpressure, or
/// the usage and configuration bucket everything else has always
/// fallen into.
fn error_exit(e: &DataError) -> i32 {
    match e.code {
        "refused-repeat" | "refused-conflict" => 65,
        "backpressure" => 77,
        _ => 2,
    }
}

/// One `agent-teams-error/v1` document. It carries no message `id` and
/// no `state` on purpose: a service caller reads those two fields from
/// any JSON a send prints, so a backpressure refusal that queued
/// nothing must not be able to read as custody. The message stays
/// whole, since callers search it, and the same line still goes to
/// stderr for the person watching.
fn print_error_document(command: Option<&str>, e: &DataError) {
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema": "agent-teams-error/v1",
            "command": command,
            "code": e.code,
            "error": e.message,
            "exit_code": error_exit(e),
        }))
        .unwrap_or_default()
    );
}

/// Print one JSON document the way every `--json` answer prints it.
fn print_json(value: &Value) -> Result<(), DataError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn run_inner(args: &[String]) -> Result<i32, DataError> {
    // What the line has established so far, so a failure during the
    // parse itself -- a global with no value, a refused --json -- can
    // still answer the error document a leading --json asked for.
    let mut json = false;
    let mut named: Option<String> = None;
    match run_parsed(args, &mut json, &mut named) {
        Err(e) if json => {
            print_error_document(named.as_deref(), &e);
            Err(e)
        }
        other => other,
    }
}

fn run_parsed(
    args: &[String],
    json_seen: &mut bool,
    named: &mut Option<String>,
) -> Result<i32, DataError> {
    let mut globals = Globals {
        teams_path: None,
        routes_extra: Vec::new(),
        state: crate::proof::state_dir(),
        config: crate::proof::config_dir(),
        host: crate::proof::this_host(),
        json: false,
    };
    let mut rest: Vec<String> = Vec::new();
    // Help or version asked for in command position, answered after
    // the scan so `--version --json` and `--json --version` mean the
    // same thing, the way the other globals already did.
    let mut pending: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        // Everything after init's --argv is the deliverer command,
        // exactly as typed, and an option's value is a value: the
        // scan used to take --json, --teams and --version out of both,
        // so `--text --version` printed a version and a deliverer
        // couldn't have a flag of its own spelled like one of ours.
        // The globals themselves still stand on either side of the
        // command, because the deliverer generates `drain-one ...
        // --state-dir DIR` and every other caller spells --json last.
        if matches!(rest.first().map(String::as_str), Some("init" | "join")) && args[i] == "--argv"
        {
            rest.extend(args[i..].iter().cloned());
            break;
        }
        if !rest.is_empty() && VALUE_FLAGS.contains(&args[i].as_str()) {
            rest.push(args[i].clone());
            if let Some(value) = args.get(i + 1) {
                rest.push(value.clone());
                i += 1;
            }
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--teams" => {
                globals.teams_path = Some(PathBuf::from(next(args, &mut i, "--teams")?));
            }
            "--routes" => {
                globals
                    .routes_extra
                    .push(PathBuf::from(next(args, &mut i, "--routes")?));
            }
            "--state-dir" => {
                globals.state = PathBuf::from(next(args, &mut i, "--state-dir")?);
            }
            "--json" => {
                globals.json = true;
                *json_seen = true;
            }
            "--help" | "-h" if rest.is_empty() && pending.is_none() => {
                pending = Some(false);
            }
            // Command position only, as --help has always been. A
            // --version after the command belongs to the command,
            // where it's an argument it doesn't know rather than a
            // version that swallows a send.
            "--version" if rest.is_empty() && pending.is_none() => {
                pending = Some(true);
            }
            other => {
                // The command is part of what the line has established,
                // so a global with no value later in it still names
                // the command in its error document.
                if rest.is_empty() {
                    *named = Some(other.to_string());
                }
                rest.push(other.to_string());
            }
        }
        i += 1;
    }
    if let Some(version) = pending {
        if !version {
            if globals.json {
                return Err(err(
                    "usage",
                    "help has no --json form: it's a document, and prose is the answer",
                ));
            }
            print!("{}", top_help());
            return Ok(0);
        }
        let commit = build_stamp::commit_text(
            option_env!("AGENT_TEAMS_BUILD_COMMIT"),
            option_env!("AGENT_TEAMS_BUILD_DIRTY"),
        );
        if globals.json {
            print_json(&json!({
                "schema": "agent-teams-version/v1",
                "version": env!("CARGO_PKG_VERSION"),
                "commit": commit,
            }))?;
        } else {
            println!("agent-teams {}\ncommit {commit}", env!("CARGO_PKG_VERSION"));
        }
        return Ok(0);
    }
    let (name, cmd_args) = match rest.split_first() {
        Some((c, a)) => (c.as_str(), a),
        None if globals.json => {
            return Err(err(
                "usage",
                "agent-teams needs a command; see agent-teams help",
            ));
        }
        None => {
            print!("{}", top_help());
            return Ok(2);
        }
    };
    *named = Some(name.to_string());
    // The table decides which names exist, so a dispatch arm nobody
    // added a row for isn't reachable at all.
    let Some(cmd) = command(name).filter(|c| c.name != "--version") else {
        return Err(err(
            "usage",
            format!("unknown command {name:?}; see agent-teams help"),
        ));
    };
    if wants_command_help(cmd, cmd_args) {
        if globals.json {
            return Err(err(
                "usage",
                "help has no --json form: it's a document, and prose is the answer",
            ));
        }
        print!("{}", command_help(cmd));
        return Ok(0);
    }
    if globals.json {
        if let Some(why) = json_refusal(cmd, cmd_args) {
            return Err(err("usage", why));
        }
    }
    // The row carries its handler, so there's no second match to
    // forget a command in. Only --version has none, and the filter
    // above already refused it as a command name.
    match cmd.run {
        Some(run) => run(&globals, cmd_args),
        None => Err(err(
            "usage",
            format!("unknown command {name:?}; see agent-teams help"),
        )),
    }
}

fn cmd_quickstart(_globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    Ok(print_text(QUICKSTART))
}

fn cmd_userguide(_globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    Ok(print_text(USERGUIDE))
}

fn print_text(text: &str) -> i32 {
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
    0
}

fn next(args: &[String], i: &mut usize, flag: &str) -> Result<String, DataError> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| err("usage", format!("{flag} needs a value")))
}

/// The tokens a handler may read as flags: every token except the
/// values of value flags, which belong to the option that took them.
/// Without this a handler resurrects exactly what the global scan
/// shielded, and `--text --queue-anyway` would override backpressure
/// with a message body. A dangling value flag stays, as it always has.
fn flag_tokens(args: &[String]) -> Vec<(usize, &String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        out.push((i, &args[i]));
        i += if VALUE_FLAGS.contains(&args[i].as_str()) && i + 1 < args.len() {
            2
        } else {
            1
        };
    }
    out
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    flag_tokens(args)
        .into_iter()
        .find(|(_, token)| token.as_str() == flag)
        .and_then(|(i, _)| args.get(i + 1).cloned())
}

fn flag_values(args: &[String], flag: &str) -> Vec<String> {
    flag_tokens(args)
        .into_iter()
        .filter(|(_, token)| token.as_str() == flag)
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect()
}

fn has_flag(args: &[String], flag: &str) -> bool {
    flag_tokens(args)
        .iter()
        .any(|(_, token)| token.as_str() == flag)
}

/// Split init's `--argv` deliverer command off the line: the head the
/// command reads, and everything after the flag exactly as typed. The
/// flag is found through `flag_tokens`, never in the raw slice,
/// because `--registry --argv` and `--accepts-from --argv` give the
/// token to the option before it, and a raw search resurrects exactly
/// the value the global scan shielded, losing the registry on the
/// way. Both `init` and `join` read the head this returns, so join
/// can't take its fleet name from inside the deliverer command.
fn split_argv(args: &[String]) -> (&[String], Vec<String>) {
    match flag_tokens(args)
        .into_iter()
        .find(|(_, token)| token.as_str() == "--argv")
    {
        Some((at, _)) => (&args[..at], args[at + 1..].to_vec()),
        None => (args, Vec::new()),
    }
}

/// Flags that take the next token as their value, in one list for the
/// global scan and for `positional`, since two lists would let the
/// scan take a value the positional reader then missed. `--wait`,
/// `--via` and `--jump-to` are read by nothing and stay anyway: they
/// have always eaten a token, and dropping them would turn that token
/// into a positional that shifts a command's arguments.
const VALUE_FLAGS: &[&str] = &[
    "--file",
    "--text",
    "--key",
    "--topic",
    "--supersedes",
    "--ttl",
    "--expires",
    "--kind",
    "--from-service",
    "--from-team",
    "--to-agent",
    "--wait",
    "--team",
    "--registry",
    "--deliver",
    "--accepts-from",
    "--accepts-relay-from",
    "--coordinator-pid",
    "--coordinators-file",
    "--peer",
    "--peer-auth",
    "--not-after",
    "--envelope",
    "--envelope-base64",
    "--protocol",
    "--from",
    "--via",
    "--peer-sender",
    "--route",
    "--in-reply-to",
    "--jump-to",
    "--queue-dir",
    "--ready-timeout",
    "--id",
    "--agent",
    "--channel",
    "--thread",
    "--channel-name",
    "--sender-id",
    "--repo",
    "--repo-url",
    "--provider",
    "--relay",
    "--dir",
    "--out",
    "--thread-reply",
];

fn positional(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if VALUE_FLAGS.contains(&args[i].as_str()) {
            i += 2;
        } else if args[i].starts_with("--") {
            i += 1;
        } else {
            out.push(args[i].clone());
            i += 1;
        }
    }
    out
}

fn parse_target(text: &str) -> (String, Option<String>) {
    match text.split_once('@') {
        Some((team, host)) => (team.to_string(), Some(host.to_string())),
        None => (text.to_string(), None),
    }
}

fn reviewed_age(team: &crate::model::Team) -> String {
    let Some(at) = team
        .reviewed
        .as_ref()
        .and_then(|r| r.get("at"))
        .and_then(Value::as_str)
    else {
        return "never reviewed (stale?)".to_string();
    };
    match parse_rfc3339_ms(at) {
        Some(ms) => {
            let age_days = (now_unix_ms() - ms) / 86_400_000;
            if age_days > 7 {
                format!("reviewed {at} ({age_days}d ago, stale?)")
            } else {
                format!("reviewed {at}")
            }
        }
        None => format!("reviewed {at}"),
    }
}

fn cmd_show(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let teams = globals.load_teams()?;
    let routes = globals.load_routes()?;
    let wanted = positional(args).into_iter().next();
    if globals.json {
        let mut value = teams.raw.clone();
        value["route_names"] = json!(routes.routes.keys().collect::<Vec<_>>());
        value["warnings"] = json!(teams.warnings);
        value["accepts_from"] = local_accepts(globals, wanted.as_deref());
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    for warning in teams.warnings.iter().chain(routes.warnings.iter()) {
        println!("warning: {warning}");
    }
    if !teams.hubs.is_empty() {
        println!("topology: star, hubs {}", teams.hubs.join(", "));
    }
    for (name, host) in &teams.hosts {
        println!(
            "host {name}: routes [{}]{}",
            host.routes.join(", "),
            host.agent_teams
                .as_ref()
                .map(|p| format!(" agent-teams={p}"))
                .unwrap_or_default()
        );
        for (svc, entry) in &host.services {
            println!(
                "  service {svc}: unit {}{}",
                entry.unit,
                entry
                    .team
                    .as_ref()
                    .map(|team| format!(" team {team}"))
                    .unwrap_or_default()
            );
        }
    }
    for (name, team) in &teams.teams {
        if wanted.as_deref().is_some_and(|w| w != name) {
            continue;
        }
        println!(
            "team {name}{}: {}",
            team.description
                .as_ref()
                .map(|d| format!(" ({d})"))
                .unwrap_or_default(),
            reviewed_age(team)
        );
        for entry in &team.entries {
            let contacts: Vec<String> = entry.contacts.iter().map(|c| c.label()).collect();
            let effective = Some(route_names_for(globals, &teams, &routes, name, entry, None));
            println!(
                "  @{}{}: contacts [{}]{}",
                entry.host,
                entry
                    .coordinator
                    .as_ref()
                    .map(|c| format!(" coordinator={c} (informational)"))
                    .unwrap_or_default(),
                contacts.join(", "),
                effective
                    .map(|names| format!(" routes [{}]", names.join(", ")))
                    .unwrap_or_default()
            );
        }
    }
    if let Some(rules) = local_accepts(globals, wanted.as_deref()).as_object() {
        for (team, list) in rules {
            println!("accepts_from {team}: {list}");
        }
    }
    println!(
        "routes: {}",
        routes.routes.keys().cloned().collect::<Vec<_>>().join(", ")
    );
    Ok(0)
}

/// Warn when host state sits under a config tree: some setups sync
/// `~/.config` between hosts (live-trial finding, 2026-10-25), and a synced
/// ledger, outbox or declaration would break exactly-once. The teams file
/// and public routes may be shared; host state may not.
fn synced_state_warning(state: &Path, config: &Path) -> Option<String> {
    let under_config = state.starts_with(config)
        || state
            .components()
            .any(|c| c.as_os_str() == std::ffi::OsStr::new(".config"));
    if under_config {
        Some(format!(
            "state directory {} is under a config tree; if that tree syncs              between hosts, ledgers/outboxes/declarations would be shared              and exactly-once would break - move state under              $XDG_STATE_HOME/agent-teams (default ~/.local/state/agent-teams)",
            state.display()
        ))
    } else {
        None
    }
}

const TOPOLOGY_HELP: &str = "\
agent-teams topology check [--dir DIR] [--json]

Merge the per-fleet topology fragments in DIR, validate them, and report
conflicts as a list. Conflicts are never silently merged.

ARGUMENTS
  --dir DIR    Fragment directory. Default: $XDG_CONFIG_HOME/agent-utils/topology.d,
               else ~/.config/agent-utils/topology.d. Tests and fixtures pass a
               temp directory here; the default tree is never required to exist
               for --dir runs.
  --json       Print one JSON object ({\"ok\", \"dir\", \"instances\", \"conflicts\"})
               instead of text lines. Also honoured as the global --json.

INPUT
  One JSON file per fleet, <fleet>.json with schema agent-utils-topology/v1
  (see ai_docs/plans/2026-11-12-team-topology-config.md). The global --teams
  FILE supplies the declared routes used to validate routes_override entries.

WRITERS (dotsync)
  The default directory is dotsynced across hosts, and dotsync is
  last-writer-wins: each fleet's fragment has exactly one writer host. Edit
  <fleet>.json only on that fleet's writer host (normally where its lead
  lands it from its own harness repo); other hosts only read and check.

EXIT STATUS
  0 clean · 1 any conflict (including unparseable fragments) · 2 usage.

EXAMPLE
  agent-teams topology check --dir /tmp/fixture-topology.d --json
";

fn cmd_topology(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    if has_flag(args, "--help") || has_flag(args, "-h") {
        if globals.json {
            return Err(err(
                "usage",
                "help has no --json form: it's a document, and prose is the answer",
            ));
        }
        print!("{TOPOLOGY_HELP}");
        return Ok(0);
    }
    match args.first().map(String::as_str) {
        Some("check") => {}
        _ if globals.json => {
            return Err(err(
                "usage",
                format!("topology subcommands: {}", subcommand_list("topology")),
            ));
        }
        _ => {
            print!("{TOPOLOGY_HELP}");
            return Ok(2);
        }
    }
    let rest = &args[1..];
    let dir = match flag_value(rest, "--dir") {
        Some(dir) => PathBuf::from(dir),
        None => match std::env::var_os("XDG_CONFIG_HOME") {
            Some(xdg) => PathBuf::from(xdg).join("agent-utils/topology.d"),
            None => crate::jsonfile::expand_home("~/.config/agent-utils/topology.d"),
        },
    };
    let json_out = globals.json;
    let (fragments, mut problems) = crate::topology::load_fragments(&dir);
    let instance_count;
    match crate::topology::merge(fragments.clone(), None) {
        Ok(topology) => {
            instance_count = topology.instances.len();
            if problems.is_empty() {
                let teams = globals.load_teams()?;
                let declared = |host: &str| -> std::collections::BTreeSet<String> {
                    teams
                        .hosts
                        .get(host)
                        .map(|h| h.routes.iter().cloned().collect())
                        .unwrap_or_default()
                };
                problems.extend(crate::topology::validate_routes(&topology, &declared));
            }
        }
        Err(conflicts) => {
            instance_count = fragments.iter().map(|f| f.instances.len()).sum();
            problems.extend(conflicts);
        }
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": problems.is_empty(),
                "dir": dir.display().to_string(),
                "instances": instance_count,
                "conflicts": problems,
            }))
            .unwrap_or_default()
        );
    } else if problems.is_empty() {
        println!(
            "topology: clean ({} instance(s) in {})",
            instance_count,
            dir.display()
        );
    } else {
        println!(
            "topology: {} conflict(s) in {}:",
            problems.len(),
            dir.display()
        );
        for problem in &problems {
            println!("- {problem}");
        }
    }
    Ok(if problems.is_empty() { 0 } else { 1 })
}

fn cmd_check(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let teams = globals.load_teams()?;
    let routes = globals.load_routes()?;
    let strict = has_flag(args, "--strict");
    let targets = positional(args);
    let declarations = load_declarations(&globals.state).unwrap_or_default();
    let mut problems: Vec<String> = Vec::new();
    let mut lines: Vec<Value> = Vec::new();
    for warning in teams.warnings.iter().chain(routes.warnings.iter()) {
        if strict {
            problems.push(warning.clone());
        }
        lines.push(json!({"kind": "warning", "detail": warning}));
    }
    if let Some(warning) = synced_state_warning(&globals.state, &globals.config) {
        if strict {
            problems.push(warning.clone());
        }
        lines.push(json!({"kind": "warning", "detail": warning}));
    }
    // Hosts must name routes that exist.
    for (name, host) in &teams.hosts {
        for route_name in &host.routes {
            if !routes.routes.contains_key(route_name) {
                problems.push(format!("host {name}: route {route_name:?} is not defined"));
            }
        }
        // A service that names its team (#861) must name a declared team.
        for (svc, entry) in &host.services {
            if let Some(team) = &entry.team {
                if !teams.teams.contains_key(team) {
                    problems.push(format!(
                        "host {name}: service {svc} names team {team:?}, which teams.json does not declare"
                    ));
                }
            }
        }
        let remote = name != &globals.host;
        if remote && host.agent_teams.is_none() && !host.routes.is_empty() {
            lines.push(json!({"kind": "warning", "detail": format!("host {name}: no agent_teams path; remote routes need one")}));
        }
    }
    // Teams and entries must name routes that exist (#770 per-team routes).
    for (name, team) in &teams.teams {
        for route_name in team.routes.iter().flatten() {
            if !routes.routes.contains_key(route_name) {
                problems.push(format!("team {name}: route {route_name:?} is not defined"));
            }
        }
        for entry in &team.entries {
            for route_name in entry.routes.iter().flatten() {
                if !routes.routes.contains_key(route_name) {
                    problems.push(format!(
                        "team {name}@{}: route {route_name:?} is not defined",
                        entry.host
                    ));
                }
            }
        }
        // An explicit relay in a team's or entry's list is an opt-in, but
        // the sending side still needs the team's declaration to name it;
        // warn when this host's declaration for the team does not.
        let explicit_relays: Vec<&String> = team
            .routes
            .iter()
            .flatten()
            .chain(team.entries.iter().flat_map(|e| e.routes.iter().flatten()))
            .filter(|route_name| {
                routes
                    .routes
                    .get(route_name.as_str())
                    .is_some_and(crate::route::is_relay_def)
            })
            .collect();
        if !explicit_relays.is_empty()
            && declarations.iter().any(|(t, _, _)| t == name)
            && !explicit_relays
                .iter()
                .all(|route_name| relay_enabled_for_team(globals, name, route_name))
        {
            lines.push(json!({"kind": "warning", "detail": format!(
                "team {name}: explicit routes name a relay ({}) but its declaration names no relay_channels for it; sends from {name} will not use it",
                explicit_relays.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(", ")
            )}));
        }
    }
    // A relay route whose envelope limit exceeds its post cap can never
    // post the envelopes it admits: warn, do not refuse (#763).
    for def in routes.routes.values() {
        if crate::route::is_relay_def(def) {
            let max_post = def
                .raw
                .get("max_post_bytes")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
                .unwrap_or(crate::relay::DEFAULT_MAX_POST_BYTES as u64);
            let max_envelope = def
                .raw
                .get("max_envelope_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(10_000);
            if max_envelope > max_post {
                lines.push(json!({"kind": "warning", "detail": format!(
                    "route {}: max_envelope_bytes {max_envelope} exceeds max_post_bytes {max_post}; envelopes over the post cap skip this route",
                    def.name
                )}));
            }
        }
    }
    // Star: every spoke needs a route toward the first hub.
    if let Some(hub) = teams.hubs.first() {
        if globals.host != *hub {
            match teams.hosts.get(hub) {
                Some(hub_host) if !hub_host.routes.is_empty() => {
                    lines.push(json!({"kind": "topology", "detail": format!("hub {hub} routes [{}]", hub_host.routes.join(", "))}));
                }
                _ => problems.push(format!("no-hub-link: no route from this host to hub {hub}")),
            }
        }
    }
    // Entries: local ones need a live declaration; remote ones a route.
    for (name, team) in &teams.teams {
        if !targets.is_empty()
            && !targets
                .iter()
                .any(|t| t == name || t.starts_with(&format!("{name}@")))
        {
            continue;
        }
        for entry in &team.entries {
            if entry.host == globals.host {
                match declarations.iter().find(|(t, _, _)| t == name) {
                    Some((_, _, declaration)) => {
                        let registry = declaration
                            .deliverer
                            .get("registry")
                            .and_then(Value::as_str)
                            .map(crate::jsonfile::expand_home);
                        match coordinator_liveness(&declaration.designation, registry.as_deref()) {
                            CoordinatorLiveness::Live => {
                                lines.push(json!({"kind": "ok", "detail": format!("team {name}@{}: declaration live ({})", entry.host, declaration.deliverer_kind)}));
                            }
                            CoordinatorLiveness::NotLive => {
                                problems.push(format!(
                                    "team {name}@{}: designated coordinator is not live",
                                    entry.host
                                ));
                            }
                            CoordinatorLiveness::Unreachable(reason) => {
                                problems.push(format!(
                                    "team {name}@{}: designated coordinator liveness unverified (agentcloud orchestrator unreachable: {reason})",
                                    entry.host
                                ));
                            }
                        }
                    }
                    None => problems.push(format!(
                        "team {name}@{}: no declaration on this host; run agent-teams init {name}",
                        entry.host
                    )),
                }
            } else {
                match teams.hosts.get(&entry.host) {
                    Some(_host)
                        if !route_names_for(globals, &teams, &routes, name, entry, None)
                            .is_empty() =>
                    {
                        let names = route_names_for(globals, &teams, &routes, name, entry, None);
                        lines.push(json!({"kind": "ok", "detail": format!("team {name}@{}: routes [{}] (not probed)", entry.host, names.join(", "))}));
                    }
                    _ => problems.push(format!("team {name}@{}: no-route", entry.host)),
                }
            }
        }
    }
    // Delivery-target health (#721): a declaration pinned to a retired
    // coordinator, or resolving to a missing/archived/child agent, loses
    // messages silently - flag every declaration, named or not.
    for (team, _, declaration) in &declarations {
        if !targets.is_empty()
            && !targets
                .iter()
                .any(|t| t == team || t.starts_with(&format!("{team}@")))
        {
            continue;
        }
        // Errors lose messages today; warnings (a pin that goes stale
        // later, a tree shape) are problems only under --strict, like
        // every other warning here.
        let health = crate::health::evaluate(declaration);
        for flag in &health.flags {
            if strict || flag.is_error() {
                problems.push(format!("{} — fix: {}", flag.detail, flag.fix));
            }
            lines.push(json!({"kind": flag.kind, "severity": flag.severity, "detail": flag.detail, "fix": flag.fix}));
        }
    }
    // Team items land in the inbox.v2 lane; an agentctl predating lanes
    // would leave them untyped forever, so that is a hard problem here.
    let needs_lanes = declarations
        .iter()
        .any(|(_, _, declaration)| declaration.deliverer_kind == "agentctl-queue");
    if needs_lanes {
        match crate::proof::agentctl_supports_lanes() {
            Some(true) => lines.push(json!({"kind": "ok", "detail": format!("agentctl {} supports queue lanes (inbox.v2)", crate::proof::agentctl_binary().display())})),
            Some(false) => problems.push(format!(
                "agentctl {} predates queue lanes (inbox.v2); agentctl-queue items would never be typed; upgrade agentctl",
                crate::proof::agentctl_binary().display()
            )),
            None => lines.push(json!({"kind": "warning", "detail": format!("could not ask agentctl {} for its capabilities; lane support unverified", crate::proof::agentctl_binary().display())})),
        }
    }
    if globals.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": problems.is_empty(), "problems": problems, "lines": lines,
            }))?
        );
    } else {
        for line in &lines {
            println!(
                "{}: {}",
                line["kind"].as_str().unwrap_or("?"),
                line["detail"].as_str().unwrap_or("")
            );
        }
        for problem in &problems {
            println!("problem: {problem}");
        }
        println!(
            "{}",
            if problems.is_empty() {
                "check: OK"
            } else {
                "check: FAILED"
            }
        );
    }
    Ok(if problems.is_empty() { 0 } else { 1 })
}

/// `coordinators`: who coordinates what on this host (the per-host index
/// `agentctl` maintains at `coordinator set`/`clear`), plus the teams
/// file's entries on other hosts. Answers the owner's "which team-lead
/// coordinators are active here, in what directories, and how do I
/// message one" without scanning harnesses.
/// A local mirror path resolves through its own origin (#637), bounded.
fn resolve_mirror_origin(origin: &str) -> String {
    let mut current = origin.to_string();
    for _ in 0..8 {
        let path = Path::new(&current);
        if !path.is_absolute() || !path.exists() {
            break;
        }
        let Ok(out) = std::process::Command::new("git")
            .args(["-C", &current, "remote", "get-url", "origin"])
            .output()
        else {
            break;
        };
        if !out.status.success() {
            break;
        }
        let next = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if next.is_empty() || next == current {
            break;
        }
        current = next;
    }
    current
}

fn cmd_coordinators(globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    // A missing/unreadable teams file lists nothing remotely; the local
    // index below is the primary source anyway.
    let teams = globals
        .load_teams()
        .unwrap_or_else(|_| crate::model::TeamsFile {
            raw: Value::Null,
            hosts: Default::default(),
            teams: Default::default(),
            hubs: Vec::new(),
            warnings: Vec::new(),
        });
    let routes_for_coords = globals.load_routes().unwrap_or_else(|_| RoutesFile {
        routes: Default::default(),
        warnings: Vec::new(),
    });
    let local: Vec<Value> = crate::hostindex::load()
        .iter()
        .map(|entry| {
            json!({
                "team": entry.team,
                "coordinator": entry.name,
                "registry": entry.registry.to_string_lossy(),
                "harness_cwd": entry.harness_cwd.to_string_lossy(),
                "repo_origins": entry.repo_origins.iter().map(|x| resolve_mirror_origin(x)).collect::<Vec<_>>(),
                "where": globals.host,
                "live": crate::hostindex::live(entry),
            })
        })
        .collect();
    let mut remote: Vec<Value> = Vec::new();
    for (name, team) in &teams.teams {
        for entry in &team.entries {
            if entry.host != globals.host {
                remote.push(json!({
                    "team": name,
                    "coordinator": entry.coordinator,
                    "where": entry.host,
                    "routes": route_names_for(globals, &teams, &routes_for_coords, name, entry, None),
                }));
            }
        }
    }
    if globals.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "host": globals.host, "local": local, "remote": remote,
            }))?
        );
        return Ok(0);
    }
    if local.is_empty() && remote.is_empty() {
        println!(
            "no coordinators known on {} (no host index entries, no remote teams)",
            globals.host
        );
        return Ok(0);
    }
    for row in &local {
        let state = if row["live"].as_bool() == Some(true) {
            "live"
        } else {
            "stale"
        };
        let team = row["team"].as_str().unwrap_or("(no team declared)");
        let repo = row["repo_origins"]
            .as_array()
            .filter(|list| !list.is_empty())
            .map(|list| format!(" repo {}", list[0].as_str().unwrap_or_default()))
            .unwrap_or_default();
        println!(
            "{team} @{}: coordinator {} ({state}) in {}{repo} - message: agent-teams send {team}",
            globals.host,
            row["coordinator"].as_str().unwrap_or("?"),
            row["harness_cwd"].as_str().unwrap_or("?"),
        );
    }
    for row in &remote {
        println!(
            "{} @{}: coordinator {} via routes [{}] - message: agent-teams send {}@{}",
            row["team"].as_str().unwrap_or("?"),
            row["where"].as_str().unwrap_or("?"),
            row["coordinator"].as_str().unwrap_or("(per declaration)"),
            row["routes"]
                .as_array()
                .map(|list| list
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default(),
            row["team"].as_str().unwrap_or("?"),
            row["where"].as_str().unwrap_or("?"),
        );
    }
    Ok(0)
}

/// `join TEAM --registry R ...`: one-step team setup on this host - the
/// declaration `init` writes, plus this host's entry in teams.json when
/// it is not there yet.
fn cmd_join(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    // The fleet comes from the head, before --argv: join --registry R
    // --argv fleet names no fleet at all, and only declare_team's later
    // failure kept the deliverer command from naming one.
    let team = positional(split_argv(args).0)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "join needs a FLEET name"))?;
    let (declared, lines) = declare_team(globals, args)?;
    if !globals.json {
        for line in &lines {
            println!("{line}");
        }
    }
    // Add the entry to the teams file unless one for this host exists.
    let mut raw = globals
        .load_teams()
        .map(|teams| teams.raw)
        .unwrap_or_else(|_| json!({"schema": "agent-teams-teams/v1", "hosts": {}, "teams": {}}));
    let coordinator = crate::hostindex::live_coordinator_for_team(&team).map(|entry| entry.name);
    let teams_map = raw
        .get_mut("teams")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| err("config", "teams.json has no teams object"))?;
    let team_obj = teams_map.entry(team.clone()).or_insert_with(|| json!({}));
    let entries = team_obj
        .as_object_mut()
        .ok_or_else(|| err("config", format!("team {team} is not an object")))?
        .entry("entries")
        .or_insert_with(|| json!([]));
    let list = entries
        .as_array_mut()
        .ok_or_else(|| err("config", format!("team {team} entries is not a list")))?;
    if list
        .iter()
        .any(|entry| entry.get("host").and_then(Value::as_str) == Some(globals.host.as_str()))
    {
        if globals.json {
            print_json(&json!({
                "schema": "agent-teams-join/v1", "team": team, "host": globals.host,
                "added": false, "teams_file": globals.teams_file().display().to_string(),
                "init": declared,
            }))?;
        } else {
            println!("join: team {team} already has an entry on {}", globals.host);
        }
        return Ok(0);
    }
    let mut entry = json!({"host": globals.host, "contacts": [{"kind": "host"}]});
    if let Some(name) = coordinator {
        entry["coordinator"] = json!(name);
    }
    // Entry ordering contract: local entry first (hosts skip their own
    // local route for the other entries; see model.rs).
    list.insert(0, entry);
    let path = globals.teams_file();
    crate::jsonfile::write_json_atomic(&path, &raw)?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-join/v1", "team": team, "host": globals.host,
            "added": true, "teams_file": path.display().to_string(), "init": declared,
        }))?;
    } else {
        println!(
            "join: added {team}@{} to {} (declaration written by init)",
            globals.host,
            path.display()
        );
    }
    Ok(0)
}

fn local_accepts(globals: &Globals, wanted: Option<&str>) -> Value {
    let mut out = serde_json::Map::new();
    let dir = globals.state.join("teams.d");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let team = e.file_name().to_string_lossy().to_string();
            if wanted.is_some_and(|w| w != team) {
                continue;
            }
            if let Ok(d) = load_declaration(&declaration_path(globals, &team)) {
                out.insert(
                    team,
                    d.raw
                        .get("accepts_from")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                );
            }
        }
    }
    Value::Object(out)
}

fn amend_accepts(
    raw: &mut Value,
    add: bool,
    sender: &str,
    kinds: &[String],
) -> Result<(), DataError> {
    const KINDS: [&str; 5] = ["info", "request", "hold", "resume", "reply"];
    if kinds.is_empty() || kinds.iter().any(|k| !KINDS.contains(&k.as_str())) {
        return Err(err(
            "usage",
            "kinds must be one or more of info|request|hold|resume|reply",
        ));
    }
    if raw.get("accepts_from").is_none() {
        raw["accepts_from"] = json!([]);
    }
    let list = raw["accepts_from"]
        .as_array_mut()
        .ok_or_else(|| err("data", "accepts_from is not a list"))?;
    // Refuse non-string kinds on the target rather than silently narrowing all.
    for rule in list
        .iter()
        .filter(|r| r.get("sender").and_then(Value::as_str) == Some(sender))
    {
        if let Some(k) = rule.get("kinds") {
            if !k
                .as_array()
                .is_some_and(|a| a.iter().all(|v| v.is_string()))
            {
                return Err(err("data", "rule kinds must be a list of strings"));
            }
        }
    }
    let exact = |r: &Value| r.get("sender").and_then(Value::as_str) == Some(sender);
    if !list.iter().any(exact) {
        if !add {
            return Err(err(
                "usage",
                format!("no accepts_from rule for sender {sender:?}"),
            ));
        }
        let mut uniq: Vec<String> = Vec::new();
        for k in kinds {
            if !uniq.contains(k) {
                uniq.push(k.clone());
            }
        }
        list.push(json!({"sender": sender, "kinds": uniq}));
        return Ok(());
    }
    // Empty kinds means all kinds, and several exact rules are a union.
    let effective = |r: &Value| -> Vec<String> {
        let k: Vec<String> = r["kinds"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if k.is_empty() {
            KINDS.iter().map(|s| s.to_string()).collect()
        } else {
            k
        }
    };
    if add {
        if list.iter().filter(|r| exact(r)).any(|r| {
            r.get("kinds").is_none() || r["kinds"].as_array().is_some_and(|a| a.is_empty())
        }) {
            return Ok(());
        }
        let rule = list.iter_mut().find(|r| exact(r)).unwrap();
        let current = rule["kinds"]
            .as_array_mut()
            .ok_or_else(|| err("data", "rule kinds is not a list"))?;
        for k in kinds {
            if !current.iter().any(|v| v.as_str() == Some(k)) {
                current.push(json!(k));
            }
        }
        return Ok(());
    }
    let mut remaining: Vec<String> = Vec::new();
    for r in list.iter().filter(|r| exact(r)) {
        for k in effective(r) {
            if !kinds.contains(&k) && !remaining.contains(&k) {
                remaining.push(k);
            }
        }
    }
    if remaining.is_empty() {
        return Err(err("usage", "refusing to remove a sender's last kind: empty kinds means all kinds; edit the whole policy deliberately instead"));
    }
    for r in list.iter_mut().filter(|r| exact(r)) {
        let kept: Vec<String> = effective(r)
            .into_iter()
            .filter(|k| !kinds.contains(k))
            .collect();
        r["kinds"] = json!(kept);
    }
    list.retain(|r| !exact(r) || r["kinds"].as_array().is_some_and(|a| !a.is_empty()));
    Ok(())
}

fn cmd_accepts(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let pos = positional(args);
    let team = pos
        .first()
        .ok_or_else(|| err("usage", "accepts needs FLEET"))?
        .clone();
    if !crate::model::valid_team_name(&team) {
        return Err(err("usage", "invalid fleet name"));
    }
    let path = declaration_path(globals, &team);
    let mut declaration = load_declaration(&path)?;
    if pos.len() > 1 {
        let add = match pos[1].as_str() {
            "add-kind" => true,
            "remove-kind" => false,
            _ => {
                return Err(err(
                    "usage",
                    "accepts FLEET [add-kind|remove-kind SENDER KIND...]",
                ))
            }
        };
        let sender = pos
            .get(2)
            .ok_or_else(|| err("usage", "accepts amendment needs SENDER"))?;
        amend_accepts(&mut declaration.raw, add, sender, &pos[3.min(pos.len())..])?;
        declaration.raw["updated_at"] = json!(format_rfc3339_ms(now_unix_ms()));
        declaration.raw["updated_by"] = json!("agent-teams accepts");
        write_json_atomic(&path, &declaration.raw)?;
    }
    let rules = declaration
        .raw
        .get("accepts_from")
        .cloned()
        .unwrap_or_else(|| json!([]));
    if globals.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"team": team, "accepts_from": rules}))?
        );
    } else if let Some(list) = rules.as_array() {
        if list.is_empty() {
            println!("{team} accepts_from: (none)");
        }
        for r in list {
            println!(
                "{team} accepts {} kinds {}",
                r["sender"].as_str().unwrap_or("?"),
                r["kinds"]
            );
        }
    }
    Ok(0)
}

fn cmd_probe(globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    let value = probe(&globals.state, &globals.host);
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(0)
}

fn cmd_import(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let file = flag_value(args, "--coordinators-file")
        .ok_or_else(|| err("usage", "import needs --coordinators-file FILE"))?;
    let team =
        flag_value(args, "--team").ok_or_else(|| err("usage", "import needs --team NAME"))?;
    if !crate::model::valid_team_name(&team) {
        return Err(err(
            "usage",
            format!("team name {team:?} must match ^[a-z0-9-]{{1,32}}$"),
        ));
    }
    let source = read_json(Path::new(&file))?;
    let hosts_in = source
        .get("hosts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut hosts_out = serde_json::Map::new();
    let mut entries = Vec::new();
    let mut routes_out = serde_json::Map::new();
    let mut notes = Vec::new();
    for (short, host_value) in &hosts_in {
        let fqdn = host_value
            .get("fqdn")
            .and_then(Value::as_str)
            .unwrap_or(short.as_str());
        let route_name = format!("ssh-{short}");
        let mut host_routes = vec![route_name.clone()];
        if *short == globals.host {
            host_routes = vec!["local".to_string()];
        } else {
            routes_out.insert(
                route_name,
                json!({
                    "driver": "ssh",
                    "target": fqdn,
                    "use_user_ssh_config": true,
                    "comment": "imported; dedicated keys stay optional (design 10.3)",
                }),
            );
        }
        let coordinator = host_value
            .get("coordinator")
            .cloned()
            .unwrap_or(Value::Null);
        let mut contacts = vec![json!({"kind": "host"})];
        if let Some(list) = coordinator.get("contacts").and_then(Value::as_array) {
            for contact in list {
                match contact.get("kind").and_then(Value::as_str) {
                    Some("agentcloud") => {
                        contacts.push(json!({
                            "kind": "session",
                            "route": "cloud-session",
                            "session": contact.get("session"),
                            "comment": "imported session contact; define the cloud-session route in a private routes file",
                        }));
                    }
                    Some("herdr") => notes.push(format!("host {short}: herdr contact dropped (never mapped)")),
                    Some("agentctl") => notes.push(format!(
                        "host {short}: agentctl registry {:?} belongs in that host's declaration (deliverer.registry)",
                        contact.get("registry").and_then(Value::as_str).unwrap_or("?")
                    )),
                    other => notes.push(format!("host {short}: contact kind {other:?} not mapped")),
                }
            }
        }
        hosts_out.insert(
            short.clone(),
            json!({"routes": host_routes, "agent_teams": "~/.local/bin/agent-teams"}),
        );
        entries.push(json!({
            "host": short,
            "coordinator": coordinator.get("name"),
            "contacts": contacts,
        }));
    }
    let proposal = json!({
        "teams.json": {
            "schema": "agent-teams-teams/v1",
            "comment": "Printed by agent-teams import; review before use. Nothing was written.",
            "hosts": hosts_out,
            "teams": { team.clone(): {"entries": entries} },
        },
        "routes.d/imported.json": {
            "schema": "agent-teams-routes/v1",
            "routes": routes_out,
        },
        "notes": notes,
    });
    println!("{}", serde_json::to_string_pretty(&proposal)?);
    Ok(0)
}

fn declaration_path(globals: &Globals, team: &str) -> PathBuf {
    globals
        .state
        .join("teams.d")
        .join(team)
        .join("declaration.json")
}

fn cmd_init(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let (document, lines) = declare_team(globals, args)?;
    if globals.json {
        print_json(&document)?;
    } else {
        for line in lines {
            println!("{line}");
        }
    }
    Ok(0)
}

/// Write a declaration and answer both forms of what happened, so
/// `join` can nest init's document instead of printing init's lines
/// and then failing over teams.json with a success already on stdout.
fn declare_team(globals: &Globals, args: &[String]) -> Result<(Value, Vec<String>), DataError> {
    // Split the deliverer command off before any other read, so its
    // flags can't grant a sender, pick a registry, or name a team --
    // through flag_tokens, so a --argv an option took as its value
    // stays that value.
    let (args, argv) = split_argv(args);
    let team = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "init needs a FLEET name"))?;
    if !crate::model::valid_team_name(&team) {
        return Err(err(
            "usage",
            format!("team name {team:?} must match ^[a-z0-9-]{{1,32}}$"),
        ));
    }
    let registry = flag_value(args, "--registry");
    let deliver = flag_value(args, "--deliver").unwrap_or_else(|| {
        if registry.is_some() {
            "agentctl-queue".to_string()
        } else {
            "hook-inbox".to_string()
        }
    });
    let (coordinator, deliverer) = if let Some(registry) = &registry {
        let mut deliverer = json!({"kind": deliver, "registry": crate::jsonfile::expand_home(registry).to_string_lossy()});
        if deliver == "command" {
            deliverer["argv"] = json!(argv);
        }
        (
            json!({"designation": "registry", "comment": "the registry's own coordinator designation; agentctl keeps it current"}),
            deliverer,
        )
    } else if has_flag(args, "--coordinator-self") {
        let pid: u64 = match flag_value(args, "--coordinator-pid") {
            Some(text) => text
                .parse()
                .map_err(|_| err("usage", "--coordinator-pid must be a process ID"))?,
            None => crate::proof::ancestry()
                .get(1)
                .copied()
                .unwrap_or_else(|| u64::from(std::process::id())),
        };
        let identity =
            identity_of(pid).ok_or_else(|| err("usage", format!("process {pid} is not live")))?;
        let mut deliverer = json!({"kind": deliver});
        if deliver == "command" {
            deliverer["argv"] = json!(argv);
        }
        (
            json!({
                "designation": "pinned",
                "harness_identity": serde_json::to_value(&identity)?,
                "comment": "refresh by re-running init --coordinator-self from the new session",
            }),
            deliverer,
        )
    } else {
        return Err(err(
            "usage",
            "init needs --registry R or --coordinator-self",
        ));
    };
    let accepts: Vec<Value> = flag_values(args, "--accepts-from")
        .iter()
        .map(|sender| json!({"sender": sender, "kinds": ["info", "request", "hold", "resume", "reply"]}))
        .collect();
    // Relay channels: --relay ROUTE:CHANNEL:SENDER=TEAM[,SENDER=TEAM...]
    // Several sender IDs may map to the same team.
    let mut relay_channels: Vec<Value> = Vec::new();
    for spec in flag_values(args, "--relay") {
        let mut parts = spec.splitn(3, ':');
        let (Some(route), Some(channel), Some(peers)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(err(
                "usage",
                format!("--relay {spec:?} must be ROUTE:CHANNEL:SENDER=FLEET[@HOST][,SENDER=FLEET[@HOST]...]"),
            ));
        };
        let mut peer_map = serde_json::Map::new();
        for pair in peers.split(',') {
            let Some((sender, team)) = pair.split_once('=') else {
                return Err(err(
                    "usage",
                    format!("--relay peer {pair:?} must be SENDER=FLEET[@HOST]"),
                ));
            };
            peer_map.insert(sender.to_string(), json!(team));
        }
        relay_channels.push(json!({"route": route, "channel": channel, "peers": peer_map}));
    }
    let mut declaration = json!({
        "schema": "agent-teams-declaration/v1",
        "team": team,
        "deliverer": deliverer,
        "coordinator": coordinator,
        "accepts_from": accepts,
        "may_send_to": [],
        "limits": {"max_bytes": 8192, "per_sender_per_hour": 30, "max_ttl_seconds": 604800},
        "default_ttl_seconds": 7200,
        "accepts_relay_from": flag_values(args, "--accepts-relay-from"),
        "relay_channels": relay_channels,
        "updated_at": format_rfc3339_ms(now_unix_ms()),
        "updated_by": "agent-teams init",
    });
    let path = declaration_path(globals, &team);
    // Preserve comments and policy of an existing declaration on re-init.
    if let Ok(existing) = load_declaration(&path) {
        if declaration["accepts_from"]
            .as_array()
            .is_some_and(|a| a.is_empty())
        {
            declaration["accepts_from"] = existing.raw["accepts_from"].clone();
        }
        for key in ["comment", "notes", "may_send_to"] {
            if existing.raw.get(key).is_some() && !existing.raw[key].is_null() {
                declaration[key] = existing.raw[key].clone();
            }
        }
        if declaration["relay_channels"]
            .as_array()
            .is_some_and(|a| a.is_empty())
        {
            if let Some(existing_channels) = existing.raw.get("relay_channels") {
                declaration["relay_channels"] = existing_channels.clone();
            }
        }
    }
    write_json_atomic(&path, &declaration)?;
    let mut lines = vec![format!(
        "declared team {team} on {} ({})",
        globals.host,
        path.display()
    )];
    let mut warnings: Vec<String> = Vec::new();
    if has_flag(args, "--coordinator-self") {
        warnings.push(format!(
            "this declaration pins the current harness process; when that session is retired the pin goes stale and deliveries can be lost - prefer `agent-teams init {team} --registry <registry>`, which names only the registry and resolves its designated coordinator at send time (#721)"
        ));
    }
    if declaration["deliverer"]
        .get("agent")
        .and_then(Value::as_str)
        .is_some()
    {
        warnings.push(format!(
            "this declaration pins deliverer agent {:?}; a pinned name goes stale when that agent is retired - name the registry instead (#721)",
            declaration["deliverer"]["agent"].as_str().unwrap_or_default()
        ));
    }
    for warning in &warnings {
        lines.push(format!("warning: {warning}"));
    }
    let hook = (deliver == "hook-inbox").then(|| {
        lines.push("hook-inbox never wakes an idle agent. Add this harness hook:".to_string());
        lines.push(format!(
            "  command: agent-teams hook --team {team}   (UserPromptSubmit or Stop)"
        ));
        format!("agent-teams hook --team {team}")
    });
    Ok((
        json!({
            "schema": "agent-teams-init/v1", "team": team, "host": globals.host,
            "declaration": path.display().to_string(),
            "deliverer": declaration.get("deliverer").and_then(|d| d.get("kind")),
            "warnings": warnings, "hook_command": hook,
        }),
        lines,
    ))
}

/// Which team a `--from-service` sender speaks for (#861): the service
/// entry's own `team` wins, then `--from-team`, then the legacy fallback of
/// the host's only declaration. With several declarations and no team named
/// either way, None: the caller refuses rather than guess.
fn service_team(
    entry: &crate::model::ServiceEntry,
    args: &[String],
    declaration_teams: &[String],
) -> Option<String> {
    entry
        .team
        .clone()
        .or_else(|| flag_value(args, "--from-team"))
        .or_else(|| {
            if declaration_teams.len() == 1 {
                Some(declaration_teams[0].clone())
            } else {
                None
            }
        })
}

/// Who proved themselves for one send: the team, and the person
/// beside it when a team speaker sent (#3135 org-move-team-speaker).
struct ProvedSender {
    /// The sending team, or `service:NAME`.
    sender: String,
    /// Proof string for the envelope.
    proof_kind: String,
    /// The sending team's declaration.
    own: Declaration,
    /// `(agent, grant_id)` for a team speaker; nobody else has one.
    speaker: Option<(String, String)>,
}

/// Prove the sender for `send`/`reply`: the root coordinator of a
/// declared team on this host, a lieutenant that root granted a
/// current team-speaker right, or a registered service.
fn prove_sender(
    globals: &Globals,
    teams: &TeamsFile,
    args: &[String],
) -> Result<ProvedSender, DataError> {
    if let Some(service) = flag_value(args, "--from-service") {
        let host = teams.hosts.get(&globals.host);
        let entry = host.and_then(|h| h.services.get(&service)).ok_or_else(|| {
            err(
                "refused",
                format!(
                    "refused: sender-not-service (no service {service:?} registered for host {})",
                    globals.host
                ),
            )
        })?;
        let unit = &entry.unit;
        // A worker refused as itself cannot retry as a service.
        for (_, _, declaration) in load_declarations(&globals.state).unwrap_or_default() {
            if let Some(registry) = declaration
                .deliverer
                .get("registry")
                .and_then(Value::as_str)
                .map(crate::jsonfile::expand_home)
            {
                if ancestry_has_agent(&registry) {
                    return Err(err(
                        "refused",
                        "refused: sender-is-agent (an agent harness is in the ancestry; services are not agents)",
                    ));
                }
            }
        }
        if !inside_unit(unit) {
            return Err(err(
                "refused",
                format!("refused: sender-not-service (this process is not inside unit {unit})"),
            ));
        }
        // The service sends as its own team (#861), never as whichever
        // declaration sorts first on this host.
        let declarations = load_declarations(&globals.state).unwrap_or_default();
        let declaration_teams: Vec<String> = declarations
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect();
        let team = service_team(entry, args, &declaration_teams).ok_or_else(|| {
            err(
                "refused",
                format!(
                    "refused: sender-team-unknown (service {service:?} must name its team: set \
                     \"team\" in its services entry in teams.json or pass --from-team)"
                ),
            )
        })?;
        let own = declarations
            .into_iter()
            .find(|(name, _, _)| name == &team)
            .map(|(_, _, d)| d)
            .ok_or_else(|| {
                err(
                    "refused",
                    format!(
                        "refused: sender-team-undeclared (no declaration for team {team:?} on \
                         this host; declare it under the teams state dir or point the service \
                         at a declared team)"
                    ),
                )
            })?;
        return Ok(ProvedSender {
            sender: format!("service:{service}"),
            proof_kind: "service-unit".to_string(),
            own,
            speaker: None,
        });
    }
    let wanted = flag_value(args, "--from-team");
    let declarations = load_declarations(&globals.state)?;
    let mut refused: Option<String> = None;
    for (team, _, declaration) in declarations {
        if wanted.as_deref().is_some_and(|w| w != team) {
            continue;
        }
        let registry = crate::proof::declaration_registry(&declaration);
        match sender_standing(&declaration, registry.as_deref()) {
            SenderStanding::Coordinator => {
                return Ok(ProvedSender {
                    sender: team,
                    proof_kind: "harness-ancestry".to_string(),
                    own: declaration,
                    speaker: None,
                });
            }
            SenderStanding::Speaker { agent, grant_id } => {
                return Ok(ProvedSender {
                    sender: team,
                    // Direct routes print the proof, so even an old
                    // receiver's coordinator can see a speaker sent it.
                    proof_kind: "team-speaker".to_string(),
                    own: declaration,
                    speaker: Some((agent, grant_id)),
                });
            }
            SenderStanding::NotCoordinator { reason, .. }
            | SenderStanding::Ambiguous { reason } => {
                // Another declared team may still prove this caller;
                // the first real refusal is the one worth keeping.
                if refused.is_none() {
                    refused = Some(format!("refused: sender-not-coordinator ({reason})"));
                }
            }
            SenderStanding::Unknown => {}
        }
    }
    Err(err(
        "refused",
        refused.unwrap_or_else(|| {
            "refused: sender-not-coordinator (no declared team's coordinator or granted \
             team speaker is in this process ancestry; a team-speaker grant is consulted \
             only for a registry designation with an agentctl-queue deliverer; ask your \
             coordinator)"
                .to_string()
        }),
    ))
}

fn read_body(args: &[String]) -> Result<String, DataError> {
    if let Some(text) = flag_value(args, "--text") {
        return Ok(text);
    }
    if let Some(file) = flag_value(args, "--file") {
        if file == "-" {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|e| err("io", e.to_string()))?;
            return Ok(text);
        }
        return std::fs::read_to_string(&file).map_err(|e| err("io", format!("{file}: {e}")));
    }
    Err(err("usage", "needs --file FILE or --text TEXT"))
}

/// Whether the destination team is relay-enabled for one route: a local
/// declaration for that team names a `relay_channels` entry for the
/// route (#770/#782). The sender proves it from the declaration it can
/// read; a team it cannot prove relay-enabled gets no relay route and
/// no mirror — fail-closed, because relay routes expose the body.
fn relay_enabled_for_team(globals: &Globals, team: &str, route_name: &str) -> bool {
    crate::proof::load_declarations(&globals.state).is_ok_and(|declarations| {
        declarations.iter().any(|(name, _, declaration)| {
            name == team
                && declaration
                    .relay_channels
                    .iter()
                    .any(|channel| channel.route == route_name)
        })
    })
}

/// Whether a relay route may carry a message from one team to another:
/// BOTH teams must be relay-enabled for it. The destination check alone
/// is not enough — a sender with no relay declaration (and, for a
/// mirror, no signing key) would post bodies its own team never agreed
/// to expose, and the receiver would meet them as unsigned strangers.
fn relay_route_allowed(
    globals: &Globals,
    sender_decl_team: Option<&str>,
    team_name: &str,
    route_name: &str,
    explicit: bool,
) -> bool {
    // A team's or entry's own list is the destination's explicit opt-in;
    // otherwise the destination must declare the relay too.
    if !explicit && !relay_enabled_for_team(globals, team_name, route_name) {
        return false;
    }
    // The sender side has no explicit opt-in: its declaration must list
    // the route. Checks without a known sender (display, `check`) use
    // the destination side only.
    match sender_decl_team {
        Some(sender) => relay_enabled_for_team(globals, sender, route_name),
        None => true,
    }
}

/// The ordered route NAMES for one entry after the relay filter (#770):
/// the entry's own `routes` win, then its team's, then the host's
/// (older files: the host's, as today), with relay routes dropped unless
/// [`relay_route_allowed`] keeps them. `send` builds routes from this;
/// `check`, `show` and `coordinators` print it, so they agree.
fn route_names_for(
    globals: &Globals,
    teams: &TeamsFile,
    routes: &RoutesFile,
    team_name: &str,
    entry: &crate::model::Entry,
    sender_decl_team: Option<&str>,
) -> Vec<String> {
    let Some(host) = teams.hosts.get(&entry.host) else {
        return Vec::new();
    };
    let names = crate::model::effective_route_names(host, teams.teams.get(team_name), entry);
    let explicit: Vec<&String> = match (&entry.routes, teams.teams.get(team_name)) {
        (Some(list), _) => list.iter().collect(),
        (None, Some(team)) => team.routes.iter().flatten().collect(),
        (None, None) => Vec::new(),
    };
    names
        .into_iter()
        .filter(|name| {
            let is_relay = routes
                .routes
                .get(name.as_str())
                .is_some_and(crate::route::is_relay_def);
            !is_relay
                || relay_route_allowed(
                    globals,
                    sender_decl_team,
                    team_name,
                    name,
                    explicit.iter().any(|e| e.as_str() == name.as_str()),
                )
        })
        .collect()
}

/// The ordered candidate routes for one destination entry (#770).
fn routes_for_entry(
    globals: &Globals,
    teams: &TeamsFile,
    routes: &RoutesFile,
    team_name: &str,
    entry: &crate::model::Entry,
    sender_decl_team: Option<&str>,
) -> Result<Vec<Box<dyn Route>>, DataError> {
    let host_name = &entry.host;
    let host = teams.hosts.get(host_name).ok_or_else(|| {
        err(
            "unknown-host",
            format!("no host {host_name:?} in teams.json"),
        )
    })?;
    let remote_binary = host
        .agent_teams
        .clone()
        .unwrap_or_else(|| "agent-teams".to_string());
    let names = route_names_for(globals, teams, routes, team_name, entry, sender_decl_team);
    let kept: Vec<&String> = names.iter().collect();
    build_routes(globals, routes, host_name, &remote_binary, &kept)
}

fn build_routes(
    globals: &Globals,
    routes: &RoutesFile,
    host_name: &str,
    remote_binary: &str,
    names: &[&String],
) -> Result<Vec<Box<dyn Route>>, DataError> {
    // The chat relay is always the fallback: it never precedes a direct
    // (ssh / node-exec / local) route, whatever order teams.json lists.
    let mut ordered: Vec<&String> = names.to_vec();
    ordered.sort_by_key(|name| {
        routes
            .routes
            .get(name.as_str())
            .is_some_and(crate::route::is_relay_def)
    });
    let mut out = Vec::new();
    for name in ordered {
        let def = routes
            .routes
            .get(name.as_str())
            .ok_or_else(|| err("unknown-route", format!("route {name:?} is not defined")))?;
        out.push(route_for(
            def,
            &globals.host,
            host_name,
            remote_binary,
            &globals.links_dir(),
        )?);
    }
    Ok(out)
}

/// Mirror routes for one message (#782 agent-teams-relay-mirror): every
/// relay route definition carrying `"mirror": true` that BOTH teams are
/// relay-enabled for and that the sender can sign for. Mirror routes are
/// found in `routes.d` whether or not any host lists them — mirroring is
/// a copy of a direct delivery, not a candidate route in the walk. The
/// signing key is required, not optional: an unsigned mirror copy is
/// indistinguishable from a stranger's post at the receiver.
fn mirror_routes_for(
    globals: &Globals,
    routes: &RoutesFile,
    team_name: &str,
    entry: &crate::model::Entry,
    sender_decl_team: &str,
    sender_key_team: &str,
) -> Vec<Box<dyn Route>> {
    if crate::relay::own_public_key(&globals.state, sender_key_team, &globals.host).is_none() {
        return Vec::new();
    }
    let remote_binary = "agent-teams".to_string();
    routes
        .routes
        .values()
        .filter(|def| crate::route::mirror_enabled(def))
        .filter(|def| {
            relay_route_allowed(globals, Some(sender_decl_team), team_name, &def.name, false)
        })
        .filter_map(|def| {
            route_for(
                def,
                &globals.host,
                &entry.host,
                &remote_binary,
                &globals.links_dir(),
            )
            .ok()
        })
        .collect()
}

/// The send allow list (#843): a team's declaration may name where its agents
/// may send, as `team` (any host) or `team@host` (only that host — the front
/// door). Same-team traffic is always allowed; an empty list allows everything
/// (today's behaviour). Returns the refusal text, naming the allowed front
/// door, when the destination is not allowed. The check runs on the sending
/// host, in `send` (and so in `reply`, which delegates to it); a relay/serve
/// hop does NOT re-check, because the envelope was already admitted by the
/// sender's host under the sender team's list — re-checking there would apply
/// the relay team's list to another team's traffic.
fn may_send_refusal(own: &Declaration, to_team: &str, to_host: &str) -> Option<String> {
    if to_team == own.team || own.may_send_to.is_empty() {
        return None;
    }
    let addressed = format!("{to_team}@{to_host}");
    let allowed = own
        .may_send_to
        .iter()
        .any(|entry| entry == to_team || entry == addressed.as_str());
    if allowed {
        return None;
    }
    let doors = own
        .may_send_to
        .iter()
        .map(|entry| {
            if entry.contains('@') {
                entry.clone()
            } else {
                format!("{entry}@*")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "refused: may-send-to (team {} may not send to {addressed}; allowed: {doors}; \
         same-team sends are always allowed)",
        own.team
    ))
}

const BACKPRESSURE_COUNT: usize = 3;
const BACKPRESSURE_AGE_MS: i64 = 15 * 60 * 1_000;

/// Sender backpressure (#762): refuse a new message when this host's
/// outbox already holds at least three unsettled messages for the
/// same team and host, or one older than 15 minutes. The envelope
/// destination wins over `addressed_to`, so a bare local address and
/// the same team with its host named cannot split the count.
/// Terminal rows and `presented` rows do not count: the latter have
/// reached the reader and only await a stronger receipt. A malformed
/// or unreadable neighbour is skipped, as in `find_by_key`, so one
/// damaged file cannot stop every send; it also cannot prove a
/// destination or state. This is a fail-fast scan, not a lock, so
/// simultaneous senders can still race past it.
fn backpressure_refusal(
    state: &Path,
    to_team: &str,
    to_host: &str,
    local_host: &str,
    now_ms: i64,
) -> Option<DataError> {
    let destination = format!("{to_team}@{to_host}");
    let entries = std::fs::read_dir(crate::sender::outbox_dir(state)).ok()?;
    let mut stuck: Vec<(Option<i64>, String, String, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !crate::ledger::is_entry_file_name(&name) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let row_destination = match (
            value["envelope"]["to"].get("team").and_then(Value::as_str),
            value["envelope"]["to"].get("host").and_then(Value::as_str),
        ) {
            (Some(team), Some(host)) if !team.is_empty() && !host.is_empty() => {
                format!("{team}@{host}")
            }
            _ => match value.get("addressed_to").and_then(Value::as_str) {
                Some(addressed) if addressed.contains('@') => addressed.to_string(),
                Some(addressed) if !addressed.is_empty() => {
                    format!("{addressed}@{local_host}")
                }
                _ => continue,
            },
        };
        if row_destination != destination {
            continue;
        }
        let Some(row_state) = value
            .get("state")
            .and_then(Value::as_str)
            .filter(|state| !state.is_empty())
        else {
            continue;
        };
        if is_terminal(row_state) || row_state == "presented" {
            continue;
        }
        let created_ms = value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
            .or_else(|| {
                value["envelope"]
                    .get("created_at")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_ms)
            });
        let reason = value
            .get("undeliverable")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
            .or_else(|| {
                value
                    .get("attempts")
                    .and_then(Value::as_array)
                    .and_then(|attempts| {
                        attempts
                            .iter()
                            .rev()
                            .filter(|attempt| {
                                attempt.get("verb").and_then(Value::as_str) != Some("mirror")
                            })
                            .find_map(|attempt| {
                                attempt
                                    .get("detail")
                                    .and_then(Value::as_str)
                                    .filter(|detail| !detail.is_empty())
                                    .or_else(|| {
                                        attempt
                                            .get("classification")
                                            .and_then(Value::as_str)
                                            .filter(|class| !class.is_empty())
                                    })
                            })
                    })
            })
            .unwrap_or("no reason recorded");
        stuck.push((
            created_ms,
            name.trim_end_matches(".json").to_string(),
            row_state.to_string(),
            reason.to_string(),
        ));
    }
    stuck.sort_by(|a, b| {
        a.0.is_none()
            .cmp(&b.0.is_none())
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    let oldest = stuck.first()?;
    let too_old = oldest
        .0
        .is_some_and(|created| now_ms.saturating_sub(created) > BACKPRESSURE_AGE_MS);
    if stuck.len() < BACKPRESSURE_COUNT && !too_old {
        return None;
    }
    let label = if oldest.0.is_some() {
        "oldest"
    } else {
        "first by id, with no readable creation time,"
    };
    Some(err(
        "backpressure",
        format!(
            "destination {} has {} unsettled message(s); {label} {} is {} (reason: {}); \
             nothing was queued; fix the destination or pass --queue-anyway",
            crate::envelope::escape_field(&destination),
            stuck.len(),
            crate::envelope::escape_field(&oldest.1),
            crate::envelope::escape_field(&oldest.2),
            crate::envelope::escape_field(&oldest.3),
        ),
    ))
}

fn cmd_send(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let target = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "send needs FLEET[@HOST]"))?;
    let (to_team, to_host_arg) = parse_target(&target);
    let body = read_body(args)?;
    let teams = globals.load_teams()?;
    let routes = globals.load_routes()?;
    let ProvedSender {
        sender,
        proof_kind,
        own,
        speaker,
    } = prove_sender(globals, &teams, args)?;
    let from_agent = speaker.as_ref().map(|(agent, _)| agent.as_str());
    // One named agent at the destination, when asked for. The name is
    // only shaped here; whether that person is a current team speaker
    // is the receiving host's judgement, made against its own registry.
    let to_agent = match flag_value(args, "--to-agent") {
        Some(name)
            if name.is_empty() || name.chars().any(|c| c.is_control() || c.is_whitespace()) =>
        {
            return Err(err(
                "usage",
                "--to-agent needs one agent name, with no spaces or controls",
            ));
        }
        other => other,
    };
    let from_team = sender
        .strip_prefix("service:")
        .map(|name| format!("svc.{name}"))
        .unwrap_or_else(|| sender.clone());
    let entry = match teams.pick_entry(&to_team, to_host_arg.as_deref(), &globals.host) {
        Ok(entry) => entry.clone(),
        Err(error) => {
            // Not in the teams file: the host coordinator index may know
            // the team on this host (another harness's coordinator). Same
            // user, same host: address it at its designated coordinator
            // through the local route.
            let local = if to_host_arg
                .as_deref()
                .is_none_or(|host| host == globals.host)
            {
                crate::hostindex::live_coordinator_for_team(&to_team)
            } else {
                None
            };
            match local {
                Some(found) => crate::model::Entry {
                    host: globals.host.clone(),
                    coordinator: Some(found.name.clone()),
                    contacts: vec![crate::model::Contact::Host],
                    routes: None,
                },
                None => return Err(error),
            }
        }
    };
    let to_host = entry.host.clone();
    if let Some(refusal) = may_send_refusal(&own, &to_team, &to_host) {
        return Err(err("refused", refusal));
    }
    let addressed_to = if to_host_arg.is_some() || entry.host != globals.host {
        format!("{to_team}@{to_host}")
    } else {
        to_team.clone()
    };
    let kind = flag_value(args, "--kind").unwrap_or_else(|| "info".to_string());
    if !["info", "request", "hold", "resume", "reply"].contains(&kind.as_str()) {
        return Err(err("usage", format!("unknown kind {kind:?}")));
    }
    let topic = flag_value(args, "--topic");
    let mut key =
        flag_value(args, "--key").unwrap_or_else(|| derived_key(&kind, topic.as_deref(), &body));
    let key_was_derived = flag_value(args, "--key").is_none();
    if has_flag(args, "--again") {
        key = format!("{key}~{}", now_unix());
    }
    let id = message_id_with_agents(
        &sender,
        &globals.host,
        &addressed_to,
        &key,
        from_agent,
        to_agent.as_deref(),
    );
    // Same identity and key, same body is a retry; different body is a
    // conflict. The agents involved are part of the identity, so a
    // lieutenant's identical message is never the coordinator's retry.
    if let Some(existing) = find_by_key(
        &globals.state,
        &sender,
        &addressed_to,
        &key,
        from_agent,
        to_agent.as_deref(),
    ) {
        let existing_body = existing["envelope"]["body"].as_str().unwrap_or_default();
        if existing_body != body {
            return Err(err(
                "refused-conflict",
                format!("refused: conflict (key {key:?} already sent {id} with a different body; use a new --key that supersedes it)"),
            ));
        }
        let state = existing["state"].as_str().unwrap_or("deferred").to_string();
        // A repeat of a settled message under a derived key is refused, so a
        // second identical hold is never silently swallowed (section 8.1).
        if key_was_derived && is_terminal(&state) && !has_flag(args, "--again") {
            return Err(err(
                "refused-repeat",
                format!("refused: repeat (already {state} as {id}; pass --key or --again to send it again)"),
            ));
        }
        // JSON on the retry path too (#3358): a service caller had to
        // regex this text line, because it was the one answer a send
        // under --json didn't give as a document. The phrase travels
        // in the document, since that caller also reads it to tell a
        // 65 after a 76 from a fresh refusal.
        if globals.json {
            print_json(&json!({
                "id": id, "key": key, "state": state,
                "tag": team_tag(&existing["envelope"]),
                "retry": true, "detail": "retry of the same key", "steps": [],
            }))?;
        } else {
            println!("{id} {state} (retry of the same key)");
        }
        return Ok(exit_code_for(&state));
    }
    let now_ms = now_unix_ms();
    if !has_flag(args, "--queue-anyway") {
        if let Some(refusal) =
            backpressure_refusal(&globals.state, &to_team, &to_host, &globals.host, now_ms)
        {
            return Err(refusal);
        }
    }
    let default_ttl = load_declarations(&globals.state)
        .ok()
        .and_then(|ds| ds.into_iter().find(|(t, _, _)| *t == sender))
        .map(|(_, _, d)| d.default_ttl_seconds)
        .unwrap_or(7200);
    // Replies get at least 24 hours by default (#770): the messages that
    // expired in the relay-fallback incident were mostly replies waiting
    // out a down route, and a relayed reply must also survive the
    // bridges' rescan window. An explicit --ttl/--expires always wins.
    // Older receivers REFUSE an envelope whose not_after is beyond their
    // max_ttl_seconds (current ones deliver it, #2420), so where the
    // destination's declaration is readable here, cap the default at its
    // max; where it is not (a remote team), an older destination must
    // allow 24 h (max_ttl_seconds >= 86400; the default is 7 days).
    let default_ttl = if kind == "reply" {
        let wanted = default_ttl.max(86_400);
        let receiver_max = load_declarations(&globals.state)
            .ok()
            .and_then(|ds| ds.into_iter().find(|(t, _, _)| *t == to_team))
            .map(|(_, _, d)| d.max_ttl_seconds)
            .filter(|max| *max > 0);
        match receiver_max {
            Some(max) => wanted.min(max),
            None => wanted,
        }
    } else {
        default_ttl
    };
    let not_after_ms = if let Some(expires) = flag_value(args, "--expires") {
        parse_rfc3339_ms(&expires).ok_or_else(|| {
            err(
                "usage",
                format!("--expires {expires:?} is not an RFC 3339 time"),
            )
        })?
    } else if let Some(ttl) = flag_value(args, "--ttl") {
        let secs = parse_duration_seconds(&ttl)
            .ok_or_else(|| err("usage", format!("--ttl {ttl:?} is not a duration")))?;
        now_ms + secs * 1000
    } else {
        now_ms + default_ttl * 1000
    };
    let mut envelope = build_envelope(
        &id,
        &key,
        &from_team,
        &globals.host,
        next_seq(&globals.state),
        &proof_kind,
        &to_team,
        &to_host,
        &kind,
        topic.as_deref(),
        &flag_values(args, "--supersedes"),
        has_flag(args, "--private"),
        now_ms,
        not_after_ms,
        flag_value(args, "--in-reply-to").as_deref(),
        &body,
    );
    // #2035: a service sender's replies route to the team it is
    // declared for (its own svc.* name has no inbox); provenance
    // stays in `from`.
    let declared = sender.starts_with("service:").then_some(own.team.as_str());
    envelope["reply_to"]["team"] = json!(crate::envelope::reply_team(&from_team, declared));
    // Speaker fields are additive and absent otherwise (#3135), and
    // they are stamped before signing so `relay.sig4` covers them.
    crate::envelope::stamp_agent_fields(&mut envelope, from_agent, to_agent.as_deref());
    // Signed identity is the default once this team@host has a key
    // (created by `relay keygen` or `relay announce`): envelopes then
    // carry its signature, and the seed never leaves this host's state.
    // A team with no key yet sends unsigned under the legacy
    // one-bot-per-team mapping (the documented weaker mode).
    if crate::relay::own_public_key(&globals.state, &from_team, &globals.host).is_some() {
        let _ = crate::relay::sign_envelope(&globals.state, &mut envelope);
    }
    let mut proof = json!({
        "sender": sender, "proof": proof_kind, "host": globals.host,
        "pid": std::process::id(), "at": format_rfc3339_ms(now_ms),
    });
    if let Some((agent, grant_id)) = &speaker {
        // The local record reply routing trusts (#3135): this host
        // proved this person under this grant, whatever a later
        // envelope claims about itself.
        proof["agent"] = json!(agent);
        proof["grant_id"] = json!(grant_id);
    }
    let mut outbox_entry = write_outbox(&globals.state, &envelope, &addressed_to, &proof)?;
    // Local undeliverable pre-flight (#721): never walk a route to a local
    // declaration whose delivery target is missing or archived; say so
    // loudly and keep the message in the outbox for retry after the fix.
    // The health it reads is the coordinator's, so mail addressed to one
    // agent skips it: the receiver checks the queue it actually routes
    // to, and a missing coordinator must not strand a lieutenant.
    if entry.host == globals.host && to_agent.is_none() {
        if let Ok(declarations) = load_declarations(&globals.state) {
            if let Some((_, _, declaration)) = declarations.iter().find(|(t, _, _)| t == &to_team) {
                let health = crate::health::evaluate(declaration);
                if let Some(flag) = health.undeliverable() {
                    // Stored as `deferred` with the reason beside it, the
                    // state every build's pump retries (#721).
                    outbox_entry["state"] = json!("deferred");
                    outbox_entry["undeliverable"] =
                        json!(format!("{} — fix: {}", flag.detail, flag.fix));
                    write_json_atomic(
                        &crate::sender::outbox_path(&globals.state, &id),
                        &outbox_entry,
                    )?;
                    if globals.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "id": id, "key": key, "state": "deferred", "tag": team_tag(&envelope),
                                "undeliverable": outbox_entry["undeliverable"], "steps": [],
                            }))?
                        );
                    } else {
                        println!("{id}: undeliverable: {} — fix: {}", flag.detail, flag.fix);
                        println!("kept in the outbox as deferred; fix the target, then `agent-teams pump` (agentctl watch-agents pumps this host's outbox every 10 minutes)");
                    }
                    return Ok(75);
                }
            }
        }
    }
    let host_obj = teams
        .hosts
        .get(&to_host)
        .ok_or_else(|| err("unknown-host", format!("no host {to_host:?} in teams.json")))?
        .clone();
    let route_objs =
        routes_for_entry(globals, &teams, &routes, &to_team, &entry, Some(&from_team))?;
    let mirror_objs = mirror_routes_for(globals, &routes, &to_team, &entry, &from_team, &from_team);
    let result = crate::sender::walk(
        &globals.state,
        &mut outbox_entry,
        &entry,
        &host_obj,
        &route_objs,
        &mirror_objs,
    )?;
    log_event(
        &globals.state,
        &json!({
            "event": "send", "id": id, "key": key, "sender": sender,
            "to": addressed_to, "state": result.state, "tag": team_tag(&envelope),
        }),
    );
    if globals.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "id": id, "key": key, "state": result.state, "tag": team_tag(&envelope),
                "steps": result.steps.iter().map(|s| json!({"contact": s.contact, "route": s.route, "detail": s.detail})).collect::<Vec<_>>(),
            }))?
        );
    } else {
        println!("{}", team_tag(&envelope));
        for step in &result.steps {
            // Step details come from a remote host: escaped, never raw (#2566 review).
            println!(
                "  {} {} {}",
                crate::envelope::escape_field(&step.contact),
                crate::envelope::escape_field(&step.route),
                crate::envelope::escape_field(&step.detail)
            );
        }
        println!("{id}: {}", result.state);
        if let Some(reason) = outbox_entry["undeliverable"].as_str() {
            println!("undeliverable: {reason}");
            println!("kept in the outbox as deferred; it is retried by `agent-teams pump` (agentctl watch-agents pumps this host's outbox every 10 minutes)");
        }
    }
    Ok(result.exit_code)
}

fn find_ledger_entry_any_team(globals: &Globals, id: &str) -> Option<(String, Value)> {
    // A raw peer ID resolves to its minted entry in each team (#2566 review).
    let lookup = |team: &str| {
        let local = crate::ledger::resolve_local_id(&globals.state, team, id);
        read_entry(&globals.state, team, &local)
    };
    for (team, _, _) in load_declarations(&globals.state).ok()? {
        if let Some(entry) = lookup(&team) {
            return Some((team, entry));
        }
    }
    // Also search ledger directories of undeclared teams (an old declaration).
    let dir = globals.state.join("teams.d");
    for team_dir in std::fs::read_dir(dir).ok()?.flatten() {
        let team = team_dir.file_name().to_string_lossy().into_owned();
        if let Some(entry) = lookup(&team) {
            return Some((team, entry));
        }
    }
    None
}

fn cmd_reply(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "reply needs an ID"))?;
    let (team, entry) = find_ledger_entry_any_team(globals, &id)
        .ok_or_else(|| err("unknown", format!("no message {id} in this host's ledgers")))?;
    let original = entry.get("envelope").cloned().ok_or_else(|| {
        err(
            "unknown",
            format!("ledger entry {id} holds no envelope to reply to"),
        )
    })?;
    let to_team = original["reply_to"]["team"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let to_host = original["reply_to"]["host"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let _ = team;
    let mut send_args: Vec<String> = vec![format!("{to_team}@{to_host}")];
    if let Some(file) = flag_value(args, "--file") {
        send_args.extend(["--file".into(), file]);
    }
    if let Some(text) = flag_value(args, "--text") {
        send_args.extend(["--text".into(), text]);
    }
    send_args.extend(["--kind".into(), "reply".into()]);
    let key = flag_value(args, "--key").unwrap_or_else(|| format!("reply:{id}"));
    send_args.extend(["--key".into(), key, "--in-reply-to".into(), id.clone()]);
    // A speaker's message is answered to the speaker (#3135), while
    // `in_reply_to` above keeps carrying the link an older build's
    // reply would be routed by. Agent fields a valid sig4 does not
    // prove steer nothing here either. An explicit --to-agent wins.
    let original_speaker = crate::relay::agent_fields_trusted(&original)
        .then(|| {
            crate::envelope::reply_to_agent(&original)
                .or_else(|| {
                    (original["from"]["role"].as_str() == Some("team-speaker"))
                        .then(|| crate::envelope::from_agent(&original))
                        .flatten()
                })
                .map(str::to_string)
        })
        .flatten();
    if let Some(agent) = flag_value(args, "--to-agent").or(original_speaker) {
        send_args.extend(["--to-agent".into(), agent]);
    }
    if let Some(from_team) = flag_value(args, "--from-team") {
        send_args.extend(["--from-team".into(), from_team]);
    }
    if has_flag(args, "--queue-anyway") {
        send_args.push("--queue-anyway".into());
    }
    cmd_send(globals, &send_args)
}

fn cmd_retract(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "retract needs an ID"))?;
    let entry = read_outbox(&globals.state, &id)
        .ok_or_else(|| err("unknown", format!("no outbox entry {id}")))?;
    let envelope = &entry["envelope"];
    let to_team = envelope["to"]["team"].as_str().unwrap_or_default();
    let to_host = envelope["to"]["host"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if to_host == globals.host {
        let declarations = load_declarations(&globals.state)?;
        let (_, _, declaration) = declarations
            .iter()
            .find(|(t, _, _)| t == to_team)
            .ok_or_else(|| err("unknown", format!("no declaration for team {to_team}")))?;
        let ledger_path = crate::ledger::entry_path(&globals.state, to_team, &id);
        // The recorded target, so the tombstone lands in the queue
        // that holds the message — a speaker's as readily as the
        // coordinator's (#3135).
        let (deliverer, _warning) = deliverer_for_envelope(
            &globals.state,
            declaration,
            &globals.state.join("teams.d").join(to_team),
            &ledger_path,
            envelope,
        )?;
        let answer = retract(&globals.state, to_team, &id, deliverer.as_ref())?;
        if globals.json {
            print_json(&json!({
                "schema": "agent-teams-retract/v1", "id": id,
                "outcome": answer["outcome"], "state": answer.get("state"),
            }))?;
        } else {
            println!("{id}: {}", answer["outcome"].as_str().unwrap_or("?"));
        }
        return Ok(if answer["outcome"] == "retracted" {
            65
        } else {
            1
        });
    }
    // Remote retract rides a fence-style verb: ask, then report. A tombstone
    // verb is not in protocol 1, so retract over a route is refused here.
    Err(err(
        "usage",
        format!("retract to host {to_host} needs a route call; run it again when pump can reach that host (protocol 1 has no retract verb)"),
    ))
}

fn held_terminal(s: &str) -> bool {
    is_terminal(s) || crate::sender::delivery_outcome(s) != "pending"
}

/// A peer held object reduced to its proved fields (#2326). Times must
/// parse; the reason and target are control-sanitized and bounded, so
/// a broken peer cannot persist terminal escapes or an unbounded draft
/// on the sender host. The receiver caps its own reason before ledger.
fn sanitized_held(value: &Value) -> Option<Value> {
    let since = format_rfc3339_ms(parse_rfc3339_ms(value.get("since")?.as_str()?)?);
    let checked = format_rfc3339_ms(parse_rfc3339_ms(value.get("checked_at")?.as_str()?)?);
    let reason = value
        .get("reason")?
        .as_str()
        .filter(|r| !r.trim().is_empty())?;
    let clean = |text: &str, cap: usize| {
        crate::envelope::sanitize_controls(text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(cap)
            .collect::<String>()
    };
    let mut held = json!({
        "since": since, "reason": clean(reason, 512), "checked_at": checked,
    });
    if let Some(target) = value
        .get("target")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        held["target"] = json!(clean(target, 128));
    }
    Some(held)
}

fn held_visible(entry: &Value, exit_state: Option<&str>) -> bool {
    entry
        .get("held")
        .is_some_and(|held| sanitized_held(held).is_some())
        && !held_terminal(entry["state"].as_str().unwrap_or_default())
        && !exit_state.is_some_and(held_terminal)
        && !entry["delivery_outcome_recipient_state"]
            .as_str()
            .is_some_and(held_terminal)
        && entry["delivery_outcome"]
            .as_str()
            .is_none_or(|o| o == "pending")
}
fn expired_held(entry: &Value, outcome: Option<&str>, now: i64) -> bool {
    entry["held"].is_object()
        && outcome == Some("pending")
        && entry["envelope"]["not_after"]
            .as_str()
            .and_then(parse_rfc3339_ms)
            .is_some_and(|ms| ms <= now)
}
fn cmd_status(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "status needs an ID"))?;
    let mut outbox = read_outbox(&globals.state, &id);
    // #904 agent-teams-delivery-outcome: ask the recipient side, through
    // the existing serve/route machinery (the `receipt` verb), what
    // finally happened, and record the outcome in the sender's ledger
    // (the outbox entry). A recipient that cannot be reached leaves the
    // locally recorded outcome in place; status stays a pure read of it.
    let mut recipient_state: Option<String> = None;
    if let Some(entry) = outbox.as_mut() {
        if !crate::sender::is_terminal(entry["state"].as_str().unwrap_or_default()) {
            if let Ok(teams) = globals.load_teams() {
                if let Ok(routes) = globals.load_routes() {
                    let (to_team, to_host_arg) =
                        parse_target(entry["addressed_to"].as_str().unwrap_or_default());
                    if let Ok(team_entry) =
                        teams.pick_entry(&to_team, to_host_arg.as_deref(), &globals.host)
                    {
                        let team_entry = team_entry.clone();
                        let sender_decl = entry["envelope"]["from"]["team"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        if let Ok(route_objs) = routes_for_entry(
                            globals,
                            &teams,
                            &routes,
                            &to_team,
                            &team_entry,
                            Some(&sender_decl),
                        ) {
                            if let Some(answer) =
                                crate::sender::query_recipient_state(entry, &route_objs, &to_team)
                            {
                                if answer["known"].as_bool() == Some(true) {
                                    let state =
                                        answer["state"].as_str().unwrap_or("accepted").to_string();
                                    crate::sender::record_delivery_outcome(
                                        &globals.state,
                                        entry,
                                        &state,
                                    );
                                    match (!held_terminal(&state))
                                        .then(|| sanitized_held(&answer["held"]))
                                        .flatten()
                                    {
                                        Some(held) => entry["held"] = held,
                                        None => {
                                            if let Some(o) = entry.as_object_mut() {
                                                o.remove("held");
                                            }
                                        }
                                    }
                                    recipient_state = Some(state);
                                    let _ = crate::jsonfile::write_json_atomic(
                                        &crate::sender::outbox_path(&globals.state, &id),
                                        entry,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let outcome = outbox.as_ref().map(|entry| {
        entry["delivery_outcome"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                crate::sender::delivery_outcome(entry["state"].as_str().unwrap_or_default())
                    .to_string()
            })
    });
    // Same-host ledger: reconcile before answering, so status never
    // reports the hand-over state after typing finished (#2029 a-d).
    if let Some((team, _)) = find_ledger_entry_any_team(globals, &id) {
        let _ = crate::ledger::reconcile_queue_delivery(&globals.state, &team, &id);
    }
    let ledger = find_ledger_entry_any_team(globals, &id);
    // Exit by the reconciled recipient state when one is known (#2029 e):
    // a delivered recipient must exit 0 even while the outbox still
    // says accepted.
    let exit_state = recipient_state.clone().or_else(|| {
        ledger
            .as_ref()
            .and_then(|(_, entry)| entry["state"].as_str().map(str::to_string))
    });
    let expired = outbox.as_ref().is_some_and(|e| {
        held_visible(e, exit_state.as_deref()) && expired_held(e, outcome.as_deref(), now_unix_ms())
    });
    // Heal a stale held object an older build persisted, in JSON too.
    if let Some(entry) = outbox.as_mut() {
        if entry.get("held").is_some() && !held_visible(entry, exit_state.as_deref()) {
            if let Some(fields) = entry.as_object_mut() {
                fields.remove("held");
            }
            let _ = crate::jsonfile::write_json_atomic(
                &crate::sender::outbox_path(&globals.state, &id),
                entry,
            );
        } else if let Some(held) = entry.get("held").and_then(sanitized_held) {
            entry["held"] = held;
        }
    }
    let outcome = if expired {
        Some("expired undelivered (held)".to_string())
    } else {
        outcome
    };
    if globals.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "id": id,
                "outbox": outbox,
                "delivery_outcome": outcome,
                "recipient_state": recipient_state,
                "expired_held": expired,
                "ledger": ledger.map(|(team, mut entry)| {
                    match (!held_terminal(entry["state"].as_str().unwrap_or_default()))
                        .then(|| entry.get("held").and_then(sanitized_held))
                        .flatten()
                    {
                        Some(held) => entry["held"] = held,
                        None => {
                            if let Some(fields) = entry.as_object_mut() {
                                fields.remove("held");
                            }
                        }
                    }
                    json!({"team": team, "entry": entry})
                }),
            }))?
        );
        let state = exit_state
            .clone()
            .or_else(|| {
                outbox
                    .as_ref()
                    .and_then(|o| o["state"].as_str().map(str::to_string))
            })
            .unwrap_or_else(|| "unknown".to_string());
        return Ok(exit_code_for(&state));
    }
    match (&outbox, &ledger) {
        (Some(entry), _) => {
            println!(
                "{id}: {} -> {} ({})",
                entry["state"].as_str().unwrap_or("?"),
                entry["addressed_to"].as_str().unwrap_or("?"),
                entry["envelope"]["key"].as_str().unwrap_or("?")
            );
            if let Some(outcome) = &outcome {
                println!("delivery_outcome: {outcome}");
            }
            if held_visible(entry, exit_state.as_deref()) {
                println!(
                    "held at the receiver since {}: {}",
                    entry["held"]["since"].as_str().unwrap_or("?"),
                    entry["held"]["reason"].as_str().unwrap_or("?")
                );
            }
            if let Some(attempts) = entry["attempts"].as_array() {
                for attempt in attempts {
                    println!(
                        "  {} {} {} {}",
                        attempt["at"].as_str().unwrap_or("?"),
                        attempt["route"].as_str().unwrap_or("?"),
                        attempt["verb"].as_str().unwrap_or("?"),
                        attempt["classification"].as_str().unwrap_or("?")
                    );
                }
            }
            Ok(exit_code_for(exit_state.as_deref().unwrap_or_else(|| {
                entry["state"].as_str().unwrap_or("deferred")
            })))
        }
        (None, Some((team, entry))) => {
            println!(
                "{id}: {} in team {team}'s ledger",
                entry["state"].as_str().unwrap_or("?")
            );
            Ok(exit_code_for(entry["state"].as_str().unwrap_or("deferred")))
        }
        (None, None) => {
            println!("{id}: unknown here");
            Ok(76)
        }
    }
}

/// `body ID [--out FILE] [--force]`: the stored body, byte-exact (#2566).
/// Never the rendered form; verified against the stored hash first.
fn cmd_body(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    use std::io::Write as _;
    // Strict flags (#2566 review): a value flag with no value, a flag
    // where a value belongs, or an unknown flag is a usage error, never
    // silently ignored.
    let mut id: Option<String> = None;
    let mut out: Option<String> = None;
    let mut team: Option<String> = None;
    let mut force = false;
    let mut raw = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--out" | "--team" => {
                let value = iter
                    .next()
                    .filter(|v| !v.starts_with('-'))
                    .ok_or_else(|| err("usage", format!("body: {arg} needs a value")))?;
                if arg == "--out" {
                    out = Some(value.clone());
                } else {
                    team = Some(value.clone());
                }
            }
            "--force" => force = true,
            "--raw" => raw = true,
            _ if arg.starts_with('-') => {
                return Err(err("usage", format!("body: unknown flag {arg}")));
            }
            _ if id.is_none() => id = Some(arg.clone()),
            _ => return Err(err("usage", format!("body: unexpected argument {arg}"))),
        }
    }
    let id = id.ok_or_else(|| err("usage", "body needs an ID"))?;
    if !crate::envelope::valid_message_id(&id) {
        return Err(err("usage", format!("body: {id:?} is not a message ID")));
    }
    let (body, digest, source) = crate::ledger::stored_body(&globals.state, &id, team.as_deref())
        .map_err(|reason| err("unknown", reason))?;
    if let Some(out_path) = out {
        write_body_out(&out_path, &body, force)?;
        println!(
            "body {id}: {} bytes written to {out_path} (from {source}, sha256 {digest})",
            body.len()
        );
        return Ok(0);
    }
    // Raw controls to a terminal would act on it (#2566 review):
    // refuse without --out or an explicit --raw.
    {
        use std::io::IsTerminal as _;
        let has_controls = body.chars().any(|c| {
            (c.is_control() && c != '\n' && c != '\t') || crate::envelope::is_default_ignorable(c)
        });
        if has_controls && !raw && std::io::stdout().is_terminal() {
            return Err(err(
                "refused",
                format!("body {id} contains raw control characters; refusing to print them to a terminal — use --out FILE or --raw to force"),
            ));
        }
    }
    eprintln!("agent-teams: body {id} from {source} sha256 {digest}");
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(body.as_bytes())?;
    stdout.flush()?;
    Ok(0)
}

/// Write `--out` through a temp file plus rename (#2566 review): the
/// target always ends mode 0600, a failed write leaves no partial file,
/// and a symlinked target is refused rather than followed.
fn write_body_out(out_path: &str, body: &str, force: bool) -> Result<(), DataError> {
    use std::io::Write as _;
    let target = std::path::Path::new(out_path);
    if std::fs::symlink_metadata(target).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(err(
            "refused",
            format!("body: {out_path} is a symlink; refusing to write through it"),
        ));
    }
    if target.exists() && !force {
        return Err(err(
            "refused",
            format!("body: {out_path} already exists; give --force to overwrite it"),
        ));
    }
    let dir = target.parent().filter(|p| !p.as_os_str().is_empty());
    // create_new at 0600 from the first byte, never following a symlink,
    // retrying on a name clash (#2566 review).
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut attempt = 0u64;
    let (tmp, mut file) = loop {
        let tmp_name = format!(
            ".tmp-agent-teams-body-{}-{}-{attempt}",
            std::process::id(),
            crate::timeutil::now_unix_ms()
        );
        let tmp = match dir {
            Some(dir) => dir.join(tmp_name),
            None => std::path::PathBuf::from(tmp_name),
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
        {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
            }
            Err(error) => {
                return Err(err("io", format!("body: cannot write {out_path}: {error}")));
            }
        }
    };
    let write = (|| -> std::io::Result<()> {
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, target)
    })();
    if let Err(error) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(err("io", format!("body: cannot write {out_path}: {error}")));
    }
    Ok(())
}

fn cmd_outbox(globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    let dir = crate::sender::outbox_dir(&globals.state);
    let mut rows = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if !crate::ledger::is_entry_file_name(&entry.file_name().to_string_lossy()) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(entry.path()) {
                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                    rows.push(value);
                }
            }
        }
    }
    for row in &mut rows {
        if row.get("held").is_some() && !held_visible(row, None) {
            if let Some(fields) = row.as_object_mut() {
                fields.remove("held");
            }
        } else if let Some(held) = row.get("held").and_then(sanitized_held) {
            row["held"] = held;
        }
    }
    rows.sort_by_key(|row| row["id"].as_str().unwrap_or_default().to_string());
    if globals.json {
        println!("{}", serde_json::to_string_pretty(&json!(rows))?);
        return Ok(0);
    }
    if rows.is_empty() {
        println!("outbox is empty");
    }
    for row in &rows {
        println!(
            "{} {} -> {} key={}{}",
            row["id"].as_str().unwrap_or("?"),
            row["state"].as_str().unwrap_or("?"),
            row["addressed_to"].as_str().unwrap_or("?"),
            row["envelope"]["key"].as_str().unwrap_or("?"),
            row["undeliverable"]
                .as_str()
                .map(|reason| format!(" (undeliverable: {reason})"))
                .unwrap_or_default()
                + if held_visible(row, None) {
                    " (held)"
                } else {
                    ""
                }
        );
    }
    Ok(0)
}

fn cmd_pump(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let retry_refused = has_flag(args, "--retry-refused");
    // Only messages that never reached a receiver (`agentctl watch-agents` pumps this way,
    // so an accepted message is not re-asked about every few minutes).
    let deferred_only = has_flag(args, "--deferred");
    // One pump at a time per state directory: two watchers sharing it, or a watcher and a
    // person, would otherwise walk the same entry at once and the last outbox write would win.
    // (`send` takes no lock, so a pump can still walk an entry a send is walking; the
    // receiver's ledger claim keeps that delivery single.)
    std::fs::create_dir_all(&globals.state)?;
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(globals.state.join("pump.lock"))?;
    if fs2::FileExt::try_lock_exclusive(&lock_file).is_err() {
        if globals.json {
            print_json(&json!({
                "schema": "agent-teams-pump/v1", "ran": false, "entries": [], "worst": 0,
                "detail": "another pump is running on this state directory; nothing done",
            }))?;
        } else {
            println!("pump: another pump is running on this state directory; nothing done");
        }
        return Ok(0);
    }
    // Unlocked explicitly when the pump returns, not only closed (#1032).
    let _lock = agent_queue::fsio::HeldLock::new(lock_file);
    // Stranger alarms repeat on their timer whenever pump runs; under the
    // lock, so two pumps never post the same alarm or race the quarantine.
    // #2420: posts a #2160 build held for a body-hash mismatch are delivered now.
    let _ = crate::relay::replay_held_body_hash_posts(&globals.state, &globals.host);
    // Messages sent in parts whose missing parts are due are delivered (#2420 R12).
    let _ = crate::relay::deliver_due_assemblies(&globals.state, &globals.host);
    let _ = crate::relay::raise_due_alarms(&globals.state, now_unix_ms());
    let _ = crate::relay::drain_quarantine(&globals.state, &globals.host);
    let teams = globals.load_teams()?;
    let routes = globals.load_routes()?;
    let dir = crate::sender::outbox_dir(&globals.state);
    let mut worst = 0;
    let mut count = 0;
    // One row per entry the pump reported on, so --json carries the
    // skips and the refused hint beside the walks instead of a summary
    // a caller can't act on.
    let mut rows: Vec<Value> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for file in entries.flatten() {
            if !crate::ledger::is_entry_file_name(&file.file_name().to_string_lossy()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(file.path()) else {
                continue;
            };
            let Ok(mut entry) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let state = entry["state"].as_str().unwrap_or("deferred").to_string();
            // In-custody (posted to the relay, awaiting its thread receipt)
            // gets a deadline: 15 minutes after its last attempt pump
            // re-walks it. Where a receipt-capable route exists the walk
            // asks for the receipt; on a relay-only route it surfaces as
            // ambiguous (loud, exit 76) instead of sitting silent forever.
            let last_attempt_ms = entry["attempts"]
                .as_array()
                .and_then(|list| list.last())
                .and_then(|attempt| attempt["at"].as_str())
                .and_then(crate::timeutil::parse_rfc3339_ms)
                .or_else(|| {
                    entry["created_at"]
                        .as_str()
                        .and_then(crate::timeutil::parse_rfc3339_ms)
                });
            let stale_custody = state == "in-custody"
                && last_attempt_ms.is_some_and(|at| now_unix_ms() - at > 900_000);
            // `undeliverable` is only what the first #721 build stored;
            // current builds store `deferred` with the reason beside it.
            let retryable = if deferred_only {
                matches!(state.as_str(), "deferred" | "undeliverable")
            } else {
                matches!(
                    state.as_str(),
                    "deferred" | "ambiguous" | "accepted" | "claimed" | "undeliverable"
                ) || stale_custody
                    || (retry_refused && state == "refused")
            };
            if !retryable {
                continue;
            }
            if retry_refused && state == "refused" {
                // A successor under a new key, never the refused ID (9.4).
                let id = entry["id"].as_str().unwrap_or("?").to_string();
                rows.push(json!({
                    "id": id, "outcome": "refused", "state": "refused",
                    "reason": "send a successor with --key <key>~2 (pump never reopens a refused ID)",
                    "exit_code": null,
                }));
                if !globals.json {
                    println!(
                        "{id}: refused; send a successor with --key <key>~2 (pump never reopens a refused ID)"
                    );
                }
                continue;
            }
            let (to_team, to_host_arg) =
                parse_target(entry["addressed_to"].as_str().unwrap_or_default());
            // An entry whose team or host is no longer in teams.json is reported and kept, never
            // skipped silently (#2420 R15): it would otherwise never be walked, never expire
            // and never be seen.
            let team_entry = match teams.pick_entry(&to_team, to_host_arg.as_deref(), &globals.host)
            {
                Ok(team_entry) => team_entry.clone(),
                Err(error) => {
                    report_pump_skip(globals, &mut entry, &error.to_string(), &mut rows);
                    count += 1;
                    continue;
                }
            };
            let Some(host_obj) = teams.hosts.get(&team_entry.host).cloned() else {
                let reason = format!("no host {:?} in teams.json", team_entry.host);
                report_pump_skip(globals, &mut entry, &reason, &mut rows);
                count += 1;
                continue;
            };
            let sender_decl = entry["envelope"]["from"]["team"]
                .as_str()
                .unwrap_or("")
                .to_string();
            // One entry the pump cannot build routes for (a host naming an undefined route)
            // is skipped and reported, never a failure that leaves every other entry unwalked
            // (#2420 R14).
            let route_objs = match routes_for_entry(
                globals,
                &teams,
                &routes,
                &to_team,
                &team_entry,
                Some(&sender_decl),
            ) {
                Ok(route_objs) => route_objs,
                Err(error) => {
                    report_pump_skip(globals, &mut entry, &error.to_string(), &mut rows);
                    count += 1;
                    continue;
                }
            };
            let mirror_objs = mirror_routes_for(
                globals,
                &routes,
                &to_team,
                &team_entry,
                &sender_decl,
                &sender_decl,
            );
            let result = match crate::sender::walk(
                &globals.state,
                &mut entry,
                &team_entry,
                &host_obj,
                &route_objs,
                &mirror_objs,
            ) {
                Ok(result) => result,
                Err(error) => {
                    report_pump_skip(globals, &mut entry, &error.to_string(), &mut rows);
                    count += 1;
                    continue;
                }
            };
            let id = entry["id"].as_str().unwrap_or("?").to_string();
            rows.push(json!({
                "id": id, "outcome": "walked", "state": result.state,
                "exit_code": result.exit_code, "reason": null,
            }));
            if !globals.json {
                println!("{id}: {}", result.state);
            }
            worst = worst.max(result.exit_code);
            count += 1;
        }
    }
    if globals.json {
        // Entries keep the directory's order, as the text lines did.
        print_json(&json!({
            "schema": "agent-teams-pump/v1", "ran": true, "entries": rows,
            "worst": worst, "detail": null,
        }))?;
    } else if count == 0 {
        println!("pump: nothing to do");
    }
    Ok(worst)
}

/// Report an outbox entry `pump` could not walk this run (#2420): printed with the reason,
/// logged, and kept on the entry as `pump_skipped` {reason, at}, so `status` and `outbox` show
/// it. The entry stays in the outbox and is tried again on the next pump.
fn report_pump_skip(globals: &Globals, entry: &mut Value, reason: &str, rows: &mut Vec<Value>) {
    let id = entry["id"].as_str().unwrap_or("?").to_string();
    rows.push(json!({
        "id": id, "outcome": "skipped",
        // The same default cmd_pump judged it by, so the row's state
        // is a string like every other row's, and no code, since
        // nothing was walked.
        "state": entry["state"].as_str().unwrap_or("deferred"),
        "reason": reason, "exit_code": null,
    }));
    if !globals.json {
        println!("{id}: skipped: {reason}");
    }
    crate::sender::log_event(
        &globals.state,
        &json!({"event": "pump", "outcome": "skipped", "id": id, "reason": reason}),
    );
    entry["pump_skipped"] =
        json!({"reason": reason, "at": crate::timeutil::format_rfc3339_ms(now_unix_ms())});
    if crate::envelope::valid_message_id(&id) {
        let _ = crate::jsonfile::write_json_atomic(
            &crate::sender::outbox_path(&globals.state, &id),
            entry,
        );
    }
}

/// `prune`: remove terminal ledger/outbox entries 30 days past their own
/// `not_after` (design 9.2). Prints one line per store that lost entries.
fn cmd_prune(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let now_ms = crate::timeutil::now_unix_ms();
    let wanted = positional(args).into_iter().next();
    let mut total = 0_usize;
    let teams = match &wanted {
        Some(team) => vec![(
            team.clone(),
            crate::ledger::prune_team(&globals.state, team, now_ms)?,
        )],
        None => crate::ledger::prune_all(&globals.state, now_ms)?,
    };
    let mut stores: Vec<Value> = Vec::new();
    for (team, removed) in &teams {
        stores.push(json!({"store": "ledger", "team": team, "removed": removed}));
        if *removed > 0 {
            if !globals.json {
                println!("pruned {removed} ledger entries in team {team}");
            }
            total += removed;
        }
    }
    if wanted.is_none() {
        let removed = crate::ledger::prune_outbox(&globals.state, now_ms)?;
        stores.push(json!({"store": "outbox", "team": null, "removed": removed}));
        if removed > 0 {
            if !globals.json {
                println!("pruned {removed} outbox entries");
            }
            total += removed;
        }
    }
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-prune/v1", "stores": stores, "removed": total,
        }))?;
    } else {
        println!("prune: {total} entries removed");
    }
    Ok(0)
}

fn cmd_seen(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "seen needs an ID"))?;
    // Fold any finished typing into the ledger before answering.
    if let Some((team, _)) = find_ledger_entry_any_team(globals, &id) {
        let _ = crate::ledger::reconcile_queue_delivery(&globals.state, &team, &id);
    }
    match find_ledger_entry_any_team(globals, &id) {
        Some((team, entry)) => {
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-seen/v1", "id": id, "known": true,
                    "team": team, "state": entry.get("state"),
                    "recorded_at": entry.get("recorded_at"),
                }))?;
            } else {
                println!(
                    "{id}: {} in team {team}'s ledger{}",
                    entry["state"].as_str().unwrap_or("?"),
                    entry
                        .get("recorded_at")
                        .and_then(Value::as_str)
                        .map(|at| format!(" since {at}"))
                        .unwrap_or_default()
                );
            }
            Ok(0)
        }
        None => {
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-seen/v1", "id": id, "known": false,
                    "team": null, "state": null, "recorded_at": null,
                }))?;
            } else {
                println!("{id}: not seen here");
            }
            Ok(1)
        }
    }
}

fn cmd_resolve(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "resolve needs an ID"))?;
    let team_arg = flag_value(args, "--team");
    let (team, mut entry) = match &team_arg {
        Some(team) => (
            team.clone(),
            read_entry(&globals.state, team, &id)
                .ok_or_else(|| err("unknown", format!("no entry {id} for team {team}")))?,
        ),
        None => find_ledger_entry_any_team(globals, &id)
            .ok_or_else(|| err("unknown", format!("no ledger entry {id} here")))?,
    };
    if has_flag(args, "--mark-delivered") {
        entry["state"] = json!("delivered");
        entry["detail"] = json!("marked delivered by a human (resolve)");
    } else if has_flag(args, "--fence") {
        entry["state"] = json!("fenced");
        entry["detail"] = json!("fenced by a human (resolve)");
    } else {
        return Err(err("usage", "resolve needs --fence or --mark-delivered"));
    }
    entry["recorded_at"] = json!(format_rfc3339_ms(now_unix_ms()));
    write_json_atomic(
        &crate::ledger::entry_path(&globals.state, &team, &id),
        &entry,
    )?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-resolve/v1", "id": id, "team": team,
            "state": entry.get("state"), "detail": entry.get("detail"),
        }))?;
    } else {
        println!("{id}: {}", entry["state"].as_str().unwrap_or("?"));
    }
    Ok(0)
}

/// A hook-inbox item its writer deliberately gave no ledger entry (#2766).
///
/// The key shape, topic, and recorded ID must all agree. A filename alone
/// does not earn printing: an unrecognised ledgerless file is refused by
/// name instead of having its text presented as a delivery.
fn ledgerless_hook_kind(name: &str, item: &Value) -> Option<&'static str> {
    fn hex12(value: &str) -> bool {
        value.len() == 12
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
    let topic = item
        .get("topic")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
    if id == name && topic == "late-body-parts" {
        let (base, hash) = name.rsplit_once("-rest-")?;
        return (!base.is_empty() && hex12(hash)).then_some("late parts");
    }
    if id == name && topic == "unverified-relay-post" {
        return name
            .strip_prefix("unverified-")
            .is_some_and(hex12)
            .then_some("unverified relay post");
    }
    if id == name && topic == "unparseable-relay-post" {
        return name
            .strip_prefix("unparseable-")
            .is_some_and(hex12)
            .then_some("unparseable relay post");
    }
    if topic == "stranger-alarm" && id.starts_with("alarm-") {
        let rest = name.strip_prefix("stranger-")?;
        let (hash, raised) = rest.split_once('-')?;
        return (hex12(hash)
            && !raised.is_empty()
            && raised.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some("stranger alarm");
    }
    None
}

fn cmd_hook(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    // Stream: a later item's error must not take earlier claimed items
    // with it.
    let stdout = std::io::stdout();
    hook_output(globals, args, &mut stdout.lock())?;
    Ok(0)
}

fn hook_output(
    globals: &Globals,
    args: &[String],
    output: &mut dyn Write,
) -> Result<(), DataError> {
    // The hook claims items by rename, re-checks expiry and tombstones, and
    // prints what survives (section 9.5). A later run in the same harness
    // upgrades `presented` to `delivered`.
    let wanted = flag_value(args, "--team");
    let declarations = load_declarations(&globals.state)?;
    for (team, _, declaration) in &declarations {
        if wanted.as_deref().is_some_and(|w| w != team) {
            continue;
        }
        if declaration.deliverer_kind != "hook-inbox" {
            continue;
        }
        let inbox = declaration
            .deliverer
            .get("inbox_dir")
            .and_then(Value::as_str)
            .map(crate::jsonfile::expand_home)
            .unwrap_or_else(|| globals.state.join("teams.d").join(team).join("hook-inbox"));
        // Upgrade earlier presented items: this run proves the harness took them.
        for mut entry in list_entries(&globals.state, team) {
            if entry["state"] == "presented" {
                entry["state"] = json!("delivered");
                let id = entry["id"].as_str().unwrap_or_default().to_string();
                write_json_atomic(
                    &crate::ledger::entry_path(&globals.state, team, &id),
                    &entry,
                )?;
            }
        }
        let claimed_dir = inbox.join("claimed");
        crate::jsonfile::create_private_dir_all(&claimed_dir)?;
        let Ok(files) = std::fs::read_dir(&inbox) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = files
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_stem().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let claimed = claimed_dir.join(format!("{name}.json"));
            if std::fs::rename(&path, &claimed).is_err() {
                continue; // another hook run claimed it
            }
            if inbox.join("cancel").join(format!("{name}.json")).exists() {
                continue; // a deliberate cancellation
            }
            // #2766: claiming is the point no item may vanish at. Writers
            // give late parts, unverified and unparseable posts, and alarms
            // no ledger entry, so the ledger cannot be the print gate.
            // Anything not printed is named here, with where it is kept.
            let refuse = |output: &mut dyn Write, reason: &str| -> Result<(), DataError> {
                write!(
                    output,
                    "{}",
                    crate::envelope::sanitize_controls(&format!(
                        "[relay warning: hook inbox item {} not printed: {reason}; kept at {}]\n",
                        crate::envelope::escape_field(&name),
                        crate::envelope::escape_field(&claimed.display().to_string())
                    ))
                )?;
                output.flush()?;
                Ok(())
            };
            let ledger = read_entry(&globals.state, team, &name);
            if let Some(entry) = &ledger {
                match entry["state"].as_str() {
                    Some("accepted" | "claimed") => {}
                    // Seen already, or deliberately cancelled.
                    Some("presented" | "delivered" | "retracted") => continue,
                    state => {
                        refuse(
                            output,
                            &format!(
                                "ledger state {} is not printable",
                                crate::envelope::escape_field(state.unwrap_or("<missing>"))
                            ),
                        )?;
                        continue;
                    }
                }
            }
            let Ok(text) = std::fs::read_to_string(&claimed) else {
                refuse(output, "it could not be read")?;
                continue;
            };
            let Ok(item) = serde_json::from_str::<Value>(&text) else {
                refuse(output, "it is not readable JSON")?;
                continue;
            };
            if ledger.is_none() && ledgerless_hook_kind(&name, &item).is_none() {
                refuse(output, "no ledger entry and no recognised ledgerless kind")?;
                continue;
            }
            // An item past its not_after was moved aside unprinted (#2420 R4b): it is printed
            // late, the late warning on its first line, never dropped.
            let mut text = item["text"].as_str().unwrap_or_default().to_string();
            if text.is_empty() {
                refuse(output, "it carries no text")?;
                continue;
            }
            // A newer message superseded it after it was queued (#2420 R7): printed with
            // "superseded by <id>: reconfirm before acting" on its first line.
            if let Some(newer) = ledger
                .as_ref()
                .and_then(|entry| entry.get("superseded_by"))
                .and_then(Value::as_str)
            {
                let warning = crate::ledger::superseded_warning(newer);
                if !text.contains(&warning) {
                    text = crate::envelope::add_header_warning(&text, &warning);
                }
            }
            let not_after = item["not_after"].as_str().unwrap_or_default();
            let not_after_ms = parse_rfc3339_ms(not_after);
            if let Some(not_after_ms) = not_after_ms.filter(|ms| *ms <= now_unix_ms()) {
                let late = crate::ledger::late_warning(not_after_ms, now_unix_ms());
                // Any existing late warning (its age text ages) counts (#2566 review).
                if !text
                    .lines()
                    .next()
                    .is_some_and(|first| first.contains("· warning: late:"))
                {
                    text = crate::envelope::add_header_warning(&text, &late);
                }
            }
            // Print first: a ledger write failure after the claim must
            // not lose this item, or the items after it.
            write!(output, "{}", crate::envelope::sanitize_controls(&text))?;
            output.flush()?;
            if let Some(mut entry) = ledger {
                entry["state"] = json!("presented");
                if let Err(error) = write_json_atomic(
                    &crate::ledger::entry_path(&globals.state, team, &name),
                    &entry,
                ) {
                    write!(
                        output,
                        "{}",
                        crate::envelope::sanitize_controls(&format!(
                            "[relay warning: hook inbox item {} was printed, but its ledger entry could not be recorded as presented: {}; kept at {}]\n",
                            crate::envelope::escape_field(&name),
                            crate::envelope::escape_field(&error.to_string()),
                            crate::envelope::escape_field(&claimed.display().to_string())
                        ))
                    )?;
                    output.flush()?;
                }
            }
        }
    }
    Ok(())
}

/// `drain-one`: the detached delivery-on-arrival helper. Spawned by the
/// agentctl-queue deliverer on the receiving host; runs one bounded
/// `agentctl drain` under the per-agent lock. Outcomes land in
/// `team-log.jsonl`, never in message state.
fn cmd_drain_one(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let need = |flag: &str| {
        flag_value(args, flag).ok_or_else(|| err("usage", format!("drain-one needs {flag}")))
    };
    let queue_dir = PathBuf::from(need("--queue-dir")?);
    let registry = PathBuf::from(need("--registry")?);
    let agent = need("--agent")?;
    let id = need("--id")?;
    let ready_timeout: u64 = need("--ready-timeout")?
        .parse()
        .map_err(|_| err("usage", "--ready-timeout must be seconds"))?;
    let state = flag_value(args, "--state-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| globals.state.clone());
    let team = flag_value(args, "--team");
    crate::deliver::run_auto_drain(
        &state,
        &queue_dir,
        &registry,
        &agent,
        &id,
        ready_timeout,
        team.as_deref(),
    );
    Ok(0)
}

fn cmd_serve(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let peer = flag_value(args, "--peer").unwrap_or_else(|| "unknown".to_string());
    // Only the forced command `ssh enroll` prints passes `key`, and
    // the key's holder can choose neither flag (#3115). Routes send no
    // --peer-auth at all, including dedicated-key ones, because the
    // forced command replaces whatever they asked ssh to run.
    let peer_auth = match flag_value(args, "--peer-auth") {
        None => PeerAuth::Asserted,
        Some(text) => PeerAuth::parse(&text).ok_or_else(|| {
            err(
                "usage",
                format!("--peer-auth is key or asserted, not {text:?}"),
            )
        })?,
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(out, "{}", banner(&globals.host)).map_err(|e| err("io", e.to_string()))?;
    out.flush().map_err(|e| err("io", e.to_string()))?;
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    // A forced command may get its verb from SSH_ORIGINAL_COMMAND; the frame
    // still carries verb and payload, and the frame wins.
    let _ = std::env::var("SSH_ORIGINAL_COMMAND");
    if let Some((verb, payload)) = read_frame(&mut reader) {
        let answer = handle_verb_with_peer_auth(
            &globals.state,
            &globals.host,
            &peer,
            peer_auth,
            &verb,
            &payload,
        );
        writeln!(out, "{}", answer).map_err(|e| err("io", e.to_string()))?;
        out.flush().map_err(|e| err("io", e.to_string()))?;
    }
    Ok(0)
}

fn cmd_accept(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    if flag_value(args, "--protocol").as_deref() != Some("1") {
        println!(
            "{}",
            json!({"outcome": "route-refused", "detail": "remote-too-old: accept needs --protocol 1"})
        );
        return Ok(0);
    }
    let envelope: Value = if let Some(encoded) = flag_value(args, "--envelope-base64") {
        let bytes = base64_decode(&encoded)
            .ok_or_else(|| err("usage", "--envelope-base64 is not base64"))?;
        serde_json::from_slice(&bytes)?
    } else {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| err("io", e.to_string()))?;
        serde_json::from_str(&text)?
    };
    let team_name = envelope["to"]["team"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let declarations = load_declarations(&globals.state)?;
    let Some((_, _, declaration)) = declarations.iter().find(|(t, _, _)| *t == team_name) else {
        println!(
            "{}",
            json!({"outcome": "route-refused", "detail": format!("no declaration for team {team_name} on this host")})
        );
        return Ok(0);
    };
    let ledger_path = crate::ledger::entry_path(
        &globals.state,
        &team_name,
        &crate::envelope::delivered_id(&envelope),
    );
    let (deliverer, routing_warning) = deliverer_for_envelope(
        &globals.state,
        declaration,
        &globals.state.join("teams.d").join(&team_name),
        &ledger_path,
        &envelope,
    )?;
    let proof = envelope["from"]["proof"].as_str().unwrap_or("asserted");
    let ctx = AcceptContext {
        state: &globals.state,
        this_host: &globals.host,
        declaration,
        via: "local",
        proof_note: &format!("sender proved on {} ({proof})", globals.host),
        peer_host: &globals.host,
        peer_auth: PeerAuth::Asserted,
        via_chat_relay: false,
        routing_warning,
    };
    let answer = accept(&ctx, &envelope, deliverer.as_ref())?;
    println!("{}", serde_json::to_string_pretty(&answer.to_json())?);
    Ok(0)
}

fn cmd_receipt(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "receipt needs an ID"))?;
    let team = flag_value(args, "--team");
    // Reconcile on read (#2029): a receipt must reflect the real queue
    // outcome, not the hand-over state recorded at accept.
    if let Some(team) = &team {
        let local = crate::ledger::resolve_local_id(&globals.state, team, &id);
        let _ = crate::ledger::reconcile_queue_delivery(&globals.state, team, &local);
    } else if let Some((team, _)) = find_ledger_entry_any_team(globals, &id) {
        let local = crate::ledger::resolve_local_id(&globals.state, &team, &id);
        let _ = crate::ledger::reconcile_queue_delivery(&globals.state, &team, &local);
    }
    let value = match &team {
        Some(team) => receipt(&globals.state, team, &id),
        None => match find_ledger_entry_any_team(globals, &id) {
            Some((team, _)) => receipt(&globals.state, &team, &id),
            None => json!({"known": false, "id": id, "state": "unknown"}),
        },
    };
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(exit_code_for(value["state"].as_str().unwrap_or("unknown")))
}

fn cmd_fence(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let id = positional(args)
        .into_iter()
        .next()
        .ok_or_else(|| err("usage", "fence needs an ID"))?;
    let team = flag_value(args, "--team").ok_or_else(|| err("usage", "fence needs --team T"))?;
    let not_after = flag_value(args, "--not-after")
        .unwrap_or_else(|| format_rfc3339_ms(now_unix_ms() + 604_800_000));
    let value = fence(&globals.state, &team, &id, &not_after, None)?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(0)
}

/// `relay-in`: run by a chat bridge for one admitted relay post on stdin.
/// Prints one JSON object; `receipt_text` is for the caller to post in the
/// post's thread unless `receipt_posted` is true.
fn cmd_relay_in(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let route =
        flag_value(args, "--route").ok_or_else(|| err("usage", "relay-in needs --route R"))?;
    let peer_sender = flag_value(args, "--peer-sender")
        .ok_or_else(|| err("usage", "relay-in needs --peer-sender ID"))?;
    let channel = flag_value(args, "--channel").unwrap_or_default();
    let thread = flag_value(args, "--thread").unwrap_or_default();
    let in_thread = flag_value(args, "--thread-reply").as_deref() == Some("true");
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| err("io", e.to_string()))?;
    // Any relay activity re-raises overdue stranger alarms.
    // #2420: posts a #2160 build held for a body-hash mismatch are delivered now.
    let _ = crate::relay::replay_held_body_hash_posts(&globals.state, &globals.host);
    let _ = crate::relay::raise_due_alarms(&globals.state, now_unix_ms());
    // Loop-back guard for this bridge's own bot posts: LEGACY MODE ONLY.
    // In signed mode the bot ID proves nothing (one bot may post for
    // every team), so `relay_in` decides from the signature itself: a
    // post signed by a confirmed peer key is delivered, a post signed
    // by our own key is ignored there. This shortcut therefore applies
    // only to unsigned envelopes, and never to one addressed to a local
    // team@host: such a post goes through `relay_in`, where an
    // inadmissible drop is a loud quarantined stranger, never silent.
    if let Ok(routes) = globals.load_routes() {
        let own_bot = routes.routes.values().any(|def| {
            crate::route::is_relay_def(def)
                && def.raw.get("sender_id").and_then(Value::as_str) == Some(peer_sender.as_str())
        });
        if own_bot {
            if let Ok(crate::relay::RelayPost::Envelope(envelope)) = crate::relay::parse_post(&text)
            {
                let signed = envelope
                    .get("relay")
                    .and_then(|relay| relay.get("pubkey"))
                    .and_then(Value::as_str)
                    .is_some();
                let to_team = envelope
                    .get("to")
                    .and_then(|to| to.get("team"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let to_host = envelope
                    .get("to")
                    .and_then(|to| to.get("host"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let addressed_here = to_host == globals.host
                    && load_declarations(&globals.state).is_ok_and(|declarations| {
                        declarations.iter().any(|(team, _, _)| team == to_team)
                    });
                if !signed && !addressed_here {
                    println!(
                        "{}",
                        json!({"outcome": "ignored-own-bot", "detail": "unsigned envelope posted by this bridge's own bot and addressed elsewhere; loop-back in legacy one-bot-per-team mode", "receipt_text": null, "receipt_posted": false})
                    );
                    return Ok(0);
                }
            }
        }
    }
    let out = crate::relay::relay_in(
        &globals.state,
        &globals.host,
        &route,
        &peer_sender,
        &channel,
        &thread,
        in_thread,
        &text,
    )?;
    // One compact JSON line: bridges parse the outcome from stdout.
    println!(
        "{}",
        json!({
            "outcome": out.outcome, "detail": out.detail,
            "receipt_text": out.receipt_text, "receipt_posted": out.receipt_posted,
        })
    );
    Ok(0)
}

fn cmd_relay(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let verb = positional(args).into_iter().next();
    match verb.as_deref() {
        Some("setup") => cmd_relay_setup(globals, args),
        Some("status") => cmd_relay_status(globals, args),
        Some("announce") => cmd_relay_announce(globals, args),
        Some("teams") => cmd_relay_teams(globals, args),
        Some("confirm") => cmd_relay_confirm(globals, args),
        Some("trust-key") => cmd_relay_trust_key(globals, args),
        Some("keys") => cmd_relay_keys(globals, args),
        Some("untrust-key") => cmd_relay_untrust_key(globals, args),
        Some("reset-sig-v2") => cmd_relay_reset_sig_v2(globals, args),
        Some("ban") => cmd_relay_ban(globals, args),
        Some("unban") => cmd_relay_unban(globals, args),
        Some("alarms") => cmd_relay_alarms(globals, args),
        Some("keygen") => cmd_relay_keygen(globals, args),
        Some("quarantine") => cmd_relay_quarantine(globals, args),
        Some("possibly") => cmd_relay_possibly(globals, args),
        _ => Err(err(
            "usage",
            format!("relay subcommands: {}", subcommand_list("relay")),
        )),
    }
}

fn cmd_relay_quarantine(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    // args still carries the leading "quarantine" verb from cmd_relay.
    let positional = positional(args);
    let verb = positional.get(1).map(String::as_str);
    let target = positional.get(2).map(String::as_str);
    match verb {
        Some("list") | None => {
            let posts = crate::relay::quarantined_posts(&globals.state);
            if globals.json {
                println!("{}", serde_json::to_string_pretty(&json!(posts))?);
                return Ok(0);
            }
            if posts.is_empty() {
                println!("quarantine is empty");
            }
            for post in &posts {
                // Stored peer fields: escaped, never raw (#2566 review).
                println!(
                    "{} from {} on {} ({}): {}",
                    crate::envelope::escape_field(post["id"].as_str().unwrap_or("?")),
                    crate::envelope::escape_field(post["peer_sender"].as_str().unwrap_or("?")),
                    crate::envelope::escape_field(post["route"].as_str().unwrap_or("?")),
                    crate::envelope::escape_field(post["quarantined_at"].as_str().unwrap_or("?")),
                    crate::envelope::escape_field(post["reason"].as_str().unwrap_or("?")),
                );
            }
            Ok(0)
        }
        Some("retry") => {
            let results = crate::relay::retry_quarantine(&globals.state, &globals.host, target)?;
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-relay-quarantine-retry/v1",
                    "results": results.iter().map(|(id, outcome)| json!({"id": id, "outcome": outcome})).collect::<Vec<_>>(),
                }))?;
                return Ok(0);
            }
            if results.is_empty() {
                println!("no quarantined post matched");
            }
            for (id, outcome) in &results {
                println!("{id}: {outcome}");
            }
            Ok(0)
        }
        Some(verb @ ("drop" | "dismiss")) => {
            let Some(id) = target else {
                return Err(err(
                    "usage",
                    "relay quarantine dismiss needs a quarantine ID",
                ));
            };
            let removed = crate::relay::drop_quarantined(&globals.state, id)?;
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-relay-quarantine-dismiss/v1",
                    "id": id, "removed": removed, "delivered": false,
                }))?;
            } else if removed {
                println!(
                    "{} quarantined post {id} (not delivered)",
                    if verb == "drop" {
                        "dropped"
                    } else {
                        "dismissed"
                    }
                );
            } else {
                println!("no quarantined post with ID {id}");
            }
            Ok(if removed { 0 } else { 1 })
        }
        _ => Err(err(
            "usage",
            "relay quarantine subcommands: list, retry [<id>], dismiss <id> (alias: drop)",
        )),
    }
}

fn cmd_relay_keygen(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let team = flag_value(args, "--team").ok_or_else(|| {
        err(
            "usage",
            "relay keygen needs --team T (the fleet whose key to create)",
        )
    })?;
    let (_, public) = crate::relay::ensure_signing_key(&globals.state, &team, &globals.host)?;
    let fingerprint = crate::envelope::sha256_hex(public.as_bytes())[..16].to_string();
    if globals.json {
        // The public key only, as in text: the seed has no form here.
        print_json(&json!({
            "schema": "agent-teams-relay-keygen/v1", "team": team,
            "host": globals.host, "pubkey": public, "fingerprint": fingerprint,
        }))?;
        return Ok(0);
    }
    println!("{team}@{} public key: {public}", globals.host);
    println!("fingerprint: {fingerprint}");
    println!(
        "the private seed stays in this host's agent-teams state (mode 0600) and is never posted"
    );
    Ok(0)
}

fn relay_route_defs(globals: &Globals) -> Result<Vec<crate::model::RouteDef>, DataError> {
    let routes = globals.load_routes()?;
    Ok(routes
        .routes
        .values()
        .filter(|def| crate::route::is_relay_def(def))
        .cloned()
        .collect())
}

fn cmd_relay_setup(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let provider = flag_value(args, "--provider").unwrap_or_else(|| "generic".to_string());
    let team = flag_value(args, "--team").unwrap_or_else(|| "<your-fleet>".to_string());
    // One shared relay channel for all fleets is the default layout
    // (#agent-teams-relay): routing is by signed envelope metadata, not by
    // channel. A per-fleet channel (#relay-<fleet>) stays an option with
    // --channel-name relay-<fleet> plus fleet scoping in the declaration.
    let channel_name =
        flag_value(args, "--channel-name").unwrap_or_else(|| "agent-teams-relay".to_string());
    let channel = flag_value(args, "--channel").unwrap_or_else(|| "<channel-id>".to_string());
    let route = flag_value(args, "--route").unwrap_or_else(|| "relay-coord".to_string());
    let sender_id =
        flag_value(args, "--sender-id").unwrap_or_else(|| "<your-bot-user-id>".to_string());
    let mut peers = serde_json::Map::new();
    for pair in flag_values(args, "--peer") {
        if let Some((sender, peer_team)) = pair.split_once('=') {
            peers.insert(sender.to_string(), json!(peer_team));
        }
    }
    if peers.is_empty() {
        peers.insert("<peer-bot-user-id>".to_string(), json!("<peer-team>"));
    }
    println!("# agent-teams chat relay setup (provider: {provider})");
    println!("# Nothing was created or written. The owner does step 1 by hand.");
    println!();
    println!("## 1. Owner: create the channel (agents never create channels)");
    match provider.as_str() {
        "discord" => {
            println!(
                "- In Discord, create a text channel named #{channel_name} in the shared server."
            );
            println!("- Invite each team's bot account to the server and give every bot permission to view #{channel_name}, read its history, and send messages there. Each team may use a different bot account; a team with two vibing bots invites both.");
        }
        "slack" => {
            println!("- In Slack, create a channel named #{channel_name} and note its channel ID.");
            println!("- Invite each team's Slack app (bot user) to #{channel_name}. Each team should post as its own app/bot user.");
        }
        _ => {
            println!("- Create one clearly named channel (suggested: #{channel_name}) on your chat provider and note its channel/space ID.");
            println!("- Add every team's bot/app account to the channel with permission to read history and post. Each team posts as its own bot account; one team may use several bot accounts.");
        }
    }
    println!();
    println!("## 2. Each team: note every bot user ID visible in the channel");
    println!("Run `agent-teams relay status` after configuring, announce with `agent-teams relay announce --route {route}`, and confirm peers with `agent-teams relay confirm` (see step 4). Proposed peer mapping for this host:");
    println!("{}", serde_json::to_string_pretty(&json!(peers))?);
    println!();
    println!("## 3a. Bridge configuration (agentctl chat): add to bridge.json config");
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "relay_channels": [{
                "channel": channel,
                "peer_senders": peers,
                "command": ["agent-teams", "relay-in", "--route", route],
                "comment": "Relay posts are never typed as prompts; they go only to this command."
            }]
        }))?
    );
    println!("The bridge appends --peer-sender, --channel and --thread when it runs the command.");
    if provider == "slack" {
        println!("Slack only: also add the same peers to the Slack backend configuration so the provider admits bot posts in this channel:");
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "backend_configuration": {"data": {"relay_channels": [{"channel": channel, "peer_senders": peers.keys().collect::<Vec<_>>()}]}}
            }))?
        );
    }
    println!();
    println!("## 3b. This team's declaration: agent-teams init {team} ... --relay {route}:{channel}:<SENDER=FLEET[@HOST],...>");
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "relay_channels": [{
                "route": route, "channel": channel, "fleet": team, "peers": peers,
                "receipt_argv": ["<your-chat-outbound-helper>", "post", "--channel", "{channel}", "--thread", "{thread}", "--text-file", "{text_file}"],
                "comment": "fleet scopes this channel to one fleet (posts naming another fleet are refused); omit fleet for a channel shared by several fleets. receipt_argv posts receipts in the post thread; omit it and relay-in prints the receipt for its caller."
            }]
        }))?
    );
    println!();
    println!("## 3c. Sender route (routes.d): a command route in relay mode");
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema": "agent-teams-routes/v1",
            "routes": { route.clone(): {
                "driver": "command", "mode": "relay", "channel": channel,
                "sender_id": sender_id,
                "post_argv": ["<your-chat-outbound-helper>", "post", "--channel", "{channel}", "--text-file", "{text_file}"],
                "list_argv": ["<your-chat-outbound-helper>", "list", "--channel", "{channel}", "--message-id", "{message_id}"],
                "max_envelope_bytes": 10000, "limits": {"per_hour": 6},
                "visible_to_owner": true,
                "comment": "Bodies are visible to every channel member; --private messages never take this route."
            }}
        }))?
    );
    println!("Add {route:?} to the target host's routes list in teams.json (last: chat is the fallback route).");
    println!();
    println!("## 4. Confirm peers before trusting them");
    println!("Announcements make candidates only. `agent-teams relay teams` lists them; `agent-teams relay confirm <sender-id>` verifies over a trusted route when possible, else asks for one-line owner approval (`--owner-approved`). Never admit an unconfirmed claim.");
    let _ = globals;
    Ok(0)
}

/// The relay quarantine and body-hash warnings for `relay status`: every kept post, and the
/// relay copies delivered with a warning although their body differs from its hash (#2420).
fn quarantine_summary(globals: &Globals) -> Value {
    let posts = crate::relay::quarantined_posts(&globals.state).len();
    let (warned, last) = crate::relay::body_hash_warning_count(&globals.state);
    let (assemblies, assembly_bytes) = crate::relay::assembly_summary(&globals.state);
    let possibly: Vec<Value> = crate::relay::possibly_parts_summary(&globals.state)
        .into_iter()
        .map(|(id, parts)| json!({"id": id, "possibly_parts": parts}))
        .collect();
    let held_orphans: Vec<Value> = crate::relay::held_orphans_summary(&globals.state)
        .into_iter()
        .map(|(id, attempts, parts)| json!({"id": id, "attempts": attempts, "parts": parts}))
        .collect();
    let unsettled: Vec<Value> = crate::relay::unsettled_parts_summary(&globals.state)
        .into_iter()
        .map(|(id, parts)| json!({"id": id, "unsettled_parts": parts}))
        .collect();
    json!({
        "posts": posts,
        "delivered_with_body_hash_warning": warned,
        "last_body_hash_warning": last.map(|(id, at)| json!({"id": id, "at": at})),
        "body_part_assemblies": assemblies,
        "body_part_assembly_bytes": assembly_bytes,
        "possibly_delivered_parts": possibly,
        "unsettled_parts": unsettled,
        "held_orphans": held_orphans,
        "parked_assemblies": crate::relay::parked_assembly_count(&globals.state),
    })
}

fn cmd_relay_status(globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    let defs = relay_route_defs(globals)?;
    let declarations = load_declarations(&globals.state).unwrap_or_default();
    let store = crate::relay::load_store(&globals.state);
    let mut channels: Vec<Value> = Vec::new();
    for (_, _, declaration) in &declarations {
        for entry in &declaration.relay_channels {
            channels.push(json!({
                "team": declaration.team, "route": entry.route, "channel": entry.channel,
                "peers": entry.peers, "receipt_argv": entry.receipt_argv,
            }));
        }
    }
    let value = json!({
        "host": globals.host,
        "relay_routes": defs.iter().map(|def| json!({
            "name": def.name, "channel": def.raw.get("channel"),
            "sender_id": def.raw.get("sender_id"),
        })).collect::<Vec<_>>(),
        "declaration_channels": channels,
        "candidates": store.get("candidates").cloned().unwrap_or(json!([])),
        "confirmed": store.get("confirmed").cloned().unwrap_or(json!([])),
        "quarantine": quarantine_summary(globals),
        "notes": [
            "A provider that cannot deliver other bots' posts cannot carry a relay on its live stream; the Slack rescan (90s by default, 24h window) is the fallback path and bounds latency.",
            "Candidates are never admitted. Only declaration/bridge peer mappings and confirmed peers speak for a team.",
        ],
    });
    if globals.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    for alarm in crate::relay::alarms(&globals.state)
        .iter()
        .filter(|alarm| alarm.get("state").and_then(Value::as_str) == Some("open"))
    {
        println!(
            "STRANGER ALARM: sender {} claims {}@{} -> team {} ({}) - confirm: agent-teams relay confirm {} - ban: agent-teams relay ban {}",
            crate::envelope::escape_field(alarm["sender_id"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["claimed_from"]["team"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["claimed_from"]["host"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["local_team"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["reason"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["sender_id"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["sender_id"].as_str().unwrap_or("?")),
        );
    }
    println!(
        "relay on {}: {} route(s), {} declaration channel(s)",
        globals.host,
        defs.len(),
        value["declaration_channels"].as_array().map_or(0, Vec::len)
    );
    for route in value["relay_routes"].as_array().into_iter().flatten() {
        println!(
            "  route {} channel {} sender {}",
            route["name"], route["channel"], route["sender_id"]
        );
    }
    for row in crate::relay::known_teams(&globals.state, None) {
        println!(
            "  {} sender {} team {}@{} repo {}",
            if row["confirmed"].as_bool() == Some(true) {
                "confirmed"
            } else {
                "candidate"
            },
            row["sender_id"].as_str().unwrap_or("?"),
            row["team"].as_str().unwrap_or("?"),
            row["host"].as_str().unwrap_or("?"),
            row["repo_id"].as_str().unwrap_or("?"),
        );
    }
    let quarantine = &value["quarantine"];
    println!("quarantined posts: {}", quarantine["posts"]);
    let last = &quarantine["last_body_hash_warning"];
    println!(
        "delivered with a body-hash warning: {}{}",
        quarantine["delivered_with_body_hash_warning"],
        if last.is_object() {
            format!(
                " (last {} at {})",
                last["id"].as_str().unwrap_or("?"),
                last["at"].as_str().unwrap_or("?")
            )
        } else {
            String::new()
        }
    );
    for (id, attempts, parts) in crate::relay::refused_parts_summary(&globals.state) {
        println!(
            "late parts refused before typing, retrying with backoff: {} part(s) {:?} ({} attempt(s))",
            crate::envelope::escape_field(&id),
            parts,
            attempts
        );
    }
    for row in quarantine["possibly_delivered_parts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        println!(
            "possibly-delivered parts awaiting reconciliation: {} part(s) {} (text kept in the assembly)",
            crate::envelope::escape_field(row["id"].as_str().unwrap_or("?")),
            row["possibly_parts"]
        );
    }
    for row in quarantine["unsettled_parts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        println!(
            "late parts handed over with no recorded outcome, kept until the deliverer can be asked: {} part(s) {}",
            crate::envelope::escape_field(row["id"].as_str().unwrap_or("?")),
            row["unsettled_parts"]
        );
    }
    for row in quarantine["held_orphans"].as_array().into_iter().flatten() {
        println!(
            "body parts to deliver UNVERIFIED (no envelope arrived, or failing their signed hash) whose hand-over failed, retrying with backoff: {} part(s) {} ({} attempt(s))",
            crate::envelope::escape_field(row["id"].as_str().unwrap_or("?")),
            row["parts"],
            row["attempts"]
        );
    }
    let parked = quarantine["parked_assemblies"].as_u64().unwrap_or(0);
    if parked > 0 {
        println!(
            "messages sent in parts parked with their kept texts (relay/parked-parts, never retried): {parked}"
        );
    }
    println!("note: candidates are never admitted until confirmed (relay confirm).");
    Ok(0)
}

/// `relay possibly [dismiss ID]`: list possibly-delivered parts, or
/// resolve one message by printing its kept texts and clearing the
/// possibly record (#2566 review).
fn cmd_relay_possibly(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let positional = positional(args);
    if positional.get(1).map(String::as_str) == Some("dismiss") {
        let id = positional
            .get(2)
            .ok_or_else(|| err("usage", "relay possibly dismiss needs an ID"))?;
        return match crate::relay::dismiss_possibly(&globals.state, id)? {
            crate::relay::DismissOutcome::Dismissed(texts) if globals.json => {
                print_json(&json!({
                    "schema": "agent-teams-relay-possibly/v1", "id": id,
                    "dismissed": true,
                    "parts": texts.iter().map(|(index, text)| json!({
                        "index": index, "bytes": text.len(), "text": text,
                    })).collect::<Vec<_>>(),
                }))?;
                Ok(0)
            }
            crate::relay::DismissOutcome::Dismissed(texts) => {
                // Each kept text as its own block (#2566 review round
                // 13): lines that could pass for a header are indented
                // and controls shown as escapes, and the block says so.
                for (index, text) in &texts {
                    let (shown, escape) = crate::envelope::escape_body_lines(text);
                    let note = if escape.is_clean() {
                        String::new()
                    } else {
                        format!(
                            "; {} line(s) indented by two spaces, {} control character(s) shown as escapes",
                            escape.lines, escape.controls
                        )
                    };
                    println!("--- part {index}: {} bytes{note} ---", text.len());
                    print!("{shown}");
                    if !shown.ends_with('\n') {
                        println!();
                    }
                    println!("--- end of part {index} ---");
                }
                println!(
                    "resolved {}: {} possibly part(s) recorded as dismissed (never retyped); the kept texts are above",
                    crate::envelope::escape_field(id),
                    texts.len()
                );
                Ok(0)
            }
            crate::relay::DismissOutcome::NoneHeld => Err(err(
                "unknown",
                format!(
                    "no possibly-delivered parts held for {}",
                    crate::envelope::escape_field(id)
                ),
            )),
            crate::relay::DismissOutcome::Busy => Err(err(
                "busy",
                format!(
                    "a relay sweep is working on {} right now; nothing was changed, run the command again",
                    crate::envelope::escape_field(id)
                ),
            )),
        };
    }
    let rows = crate::relay::possibly_parts_summary(&globals.state);
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-possibly/v1",
            "held": rows.iter().map(|(id, parts)| json!({"id": id, "parts": parts})).collect::<Vec<_>>(),
        }))?;
        return Ok(0);
    }
    if rows.is_empty() {
        println!("no possibly-delivered parts held");
    }
    for (id, parts) in &rows {
        println!(
            "{}: possibly part(s) {:?} (resolve: agent-teams relay possibly dismiss {})",
            crate::envelope::escape_field(id),
            parts,
            crate::envelope::escape_field(id)
        );
    }
    Ok(0)
}

fn cmd_relay_announce(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    if globals.json && has_flag(args, "--print") {
        return Err(err(
            "usage",
            "relay announce --print prints the post itself, so it has no --json form; --json describes a posted announce",
        ));
    }
    let route_name = flag_value(args, "--route")
        .ok_or_else(|| err("usage", "relay announce needs --route R"))?;
    let routes = globals.load_routes()?;
    let def = routes
        .routes
        .get(&route_name)
        .filter(|def| crate::route::is_relay_def(def))
        .ok_or_else(|| {
            err(
                "unknown-route",
                format!("route {route_name:?} is not a relay route"),
            )
        })?;
    let declarations = load_declarations(&globals.state)?;
    let team = match flag_value(args, "--team") {
        Some(team) => team,
        None => declarations
            .first()
            .map(|(team, _, _)| team.clone())
            .ok_or_else(|| {
                err(
                    "usage",
                    "relay announce needs --team or a local declaration",
                )
            })?,
    };
    let sender_id = flag_value(args, "--sender-id")
        .or_else(|| {
            def.raw
                .get("sender_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| {
            err(
                "usage",
                "relay announce needs --sender-id or sender_id in the route",
            )
        })?;
    let repo_url = flag_value(args, "--repo-url").or_else(|| {
        crate::hostindex::load()
            .into_iter()
            .find(|entry| entry.team.as_deref() == Some(team.as_str()))
            .and_then(|entry| entry.repo_origins.into_iter().next())
    });
    let mut announce = crate::relay::build_announce(
        &team,
        &globals.host,
        &sender_id,
        repo_url.as_deref().unwrap_or(""),
    );
    // The announce carries this team@host's public key (never the seed).
    let (_, public) = crate::relay::ensure_signing_key(&globals.state, &team, &globals.host)?;
    announce["pubkey"] = json!(public);
    announce["integrity"] = json!(crate::relay::announce_integrity(&announce));
    let text = crate::relay::render_announce(&announce);
    if has_flag(args, "--print") {
        print!("{text}");
        return Ok(0);
    }
    let route = crate::route::relay_route_for(def, &globals.links_dir());
    route
        .post_text(&text)
        .map_err(|reason| err("relay-post", reason))?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-announce/v1", "team": team,
            "host": globals.host, "sender_id": sender_id, "channel": route.channel,
        }))?;
    } else {
        println!(
            "announced {team}@{} as {sender_id} in channel {}",
            globals.host, route.channel
        );
    }
    Ok(0)
}

fn cmd_relay_teams(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let repo_filter = match (flag_value(args, "--repo"), flag_value(args, "--repo-url")) {
        (Some(repo), _) => Some(repo),
        (None, Some(url)) => Some(crate::relay::repo_id(&url)),
        (None, None) => None,
    };
    let rows = crate::relay::known_teams(&globals.state, repo_filter.as_deref());
    if globals.json {
        println!("{}", serde_json::to_string_pretty(&json!(rows))?);
        return Ok(0);
    }
    if rows.is_empty() {
        println!("no relay teams known here (no announcements seen yet)");
    }
    for row in &rows {
        println!(
            "{}: {}@{} sender {} repo {}{}",
            if row["confirmed"].as_bool() == Some(true) {
                "confirmed"
            } else {
                "candidate"
            },
            row["team"].as_str().unwrap_or("?"),
            row["host"].as_str().unwrap_or("?"),
            row["sender_id"].as_str().unwrap_or("?"),
            row["repo_id"].as_str().unwrap_or("?"),
            row.get("source")
                .and_then(Value::as_str)
                .map(|s| format!(" via {s}"))
                .unwrap_or_default(),
        );
    }
    Ok(0)
}

/// One confirmed mapping in either form, so the trusted-route and
/// owner-approval branches can't describe the same drain differently.
fn print_confirmed(
    globals: &Globals,
    sender: &str,
    team: &str,
    host: &str,
    source: &str,
    words: &str,
    delivered: &crate::relay::DrainOutcome,
) -> Result<(), DataError> {
    if globals.json {
        return print_json(&json!({
            "schema": "agent-teams-relay-confirm/v1", "confirmed": true,
            "sender": sender, "team": team, "host": host, "source": source,
            "delivered": delivered.delivered,
            "kept_quarantined": delivered.dropped.iter()
                .map(|(id, state)| json!({"id": id, "state": state}))
                .collect::<Vec<_>>(),
            "detail": null, "fix": null,
        }));
    }
    println!(
        "confirmed {sender} -> {team}@{host} ({words}); delivered {} quarantined post(s): {}{}",
        delivered.delivered.len(),
        delivered.delivered.join(", "),
        if delivered.dropped.is_empty() {
            String::new()
        } else {
            format!(
                "; refused by the ledger and kept quarantined: {}",
                delivered
                    .dropped
                    .iter()
                    .map(|(id, state)| format!("{id} ({state})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    );
    Ok(())
}

fn cmd_relay_confirm(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let sender = positional(args)
        .into_iter()
        .nth(1)
        .ok_or_else(|| err("usage", "relay confirm needs a SENDER id"))?;
    let store = crate::relay::load_store(&globals.state);
    let candidate = store
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .rev()
                .find(|c| c.get("sender_id").and_then(Value::as_str) == Some(sender.as_str()))
        })
        .cloned();
    let Some(candidate) = candidate else {
        return Err(err(
            "unknown-sender",
            format!("no announcement candidate for sender {sender}; nothing to confirm"),
        ));
    };
    let team = candidate["team"].as_str().unwrap_or_default().to_string();
    if let Some(asked) = flag_value(args, "--team") {
        if asked != team {
            return Err(err(
                "usage",
                format!("candidate {sender} claims team {team}, not {asked}; confirm the claim as announced, or have the bot re-announce"),
            ));
        }
    }
    let host = candidate["host"].as_str().unwrap_or_default().to_string();
    let repo = candidate["repo_id"].as_str().map(str::to_string);
    // First try an already-trusted (non-relay) route: ask that host's own
    // agent-teams probe whether its declaration maps this sender to the
    // claimed team. The claim is never trusted from the channel alone.
    let mut trusted = false;
    if let Ok(teams) = globals.load_teams() {
        if let Ok(entry) = teams.pick_entry(&team, Some(&host), &globals.host) {
            let entry = entry.clone();
            if let Ok(all_routes) = globals.load_routes() {
                if let Some(host_obj) = teams.hosts.get(&entry.host).cloned() {
                    let _ = host_obj;
                    if let Ok(route_objs) =
                        routes_for_entry(globals, &teams, &all_routes, &team, &entry, None)
                    {
                        for route in route_objs.iter() {
                            if route.is_relay() {
                                continue;
                            }
                            if let AttemptOutcome::Answered(probe) =
                                route.run_verb("probe", &json!({}))
                            {
                                // A key confirmed over a trusted route: the
                                // host's own probe reports its public key.
                                let claimed_key = candidate
                                    .get("pubkey")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let key_match = !claimed_key.is_empty()
                                    && probe
                                        .get("teams")
                                        .and_then(Value::as_array)
                                        .into_iter()
                                        .flatten()
                                        .filter(|t| {
                                            t.get("team").and_then(Value::as_str)
                                                == Some(team.as_str())
                                        })
                                        .any(|t| {
                                            t.get("relay_pubkey").and_then(Value::as_str)
                                                == Some(claimed_key)
                                        });
                                if key_match {
                                    trusted = true;
                                    break;
                                }
                                let mapped = probe
                                    .get("teams")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .filter(|t| {
                                        t.get("team").and_then(Value::as_str) == Some(team.as_str())
                                    })
                                    .any(|t| {
                                        t.get("relay_peers").and_then(Value::as_object).is_some_and(
                                            |peers| {
                                                peers
                                                    .get(&sender)
                                                    .and_then(Value::as_str)
                                                    .is_some_and(|mapped| {
                                                        // Mappings name TEAM@HOST: the fleet
                                                        // and, when named, the host must both
                                                        // match the claimed team@host.
                                                        let (fleet, mapped_host) =
                                                            match mapped.split_once('@') {
                                                                Some((fleet, host)) => {
                                                                    (fleet, Some(host))
                                                                }
                                                                None => (mapped, None),
                                                            };
                                                        fleet == team
                                                            && mapped_host.is_none_or(|h| h == host)
                                                    })
                                            },
                                        )
                                    });
                                if mapped {
                                    trusted = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if trusted {
        crate::relay::confirm_peer(
            &globals.state,
            &sender,
            &team,
            &host,
            repo.as_deref(),
            "trusted-route",
            candidate.get("route").and_then(Value::as_str),
        )?;
        if let Some(pubkey) = candidate.get("pubkey").and_then(Value::as_str) {
            if !pubkey.is_empty() {
                crate::relay::trust_key(&globals.state, &team, &host, pubkey, "trusted-route")?;
            }
        }
        crate::relay::close_alarm(&globals.state, &sender)?;
        let delivered = crate::relay::drain_quarantine(&globals.state, &globals.host)?;
        print_confirmed(
            globals,
            &sender,
            &team,
            &host,
            "trusted-route",
            "verified over a trusted route",
            &delivered,
        )?;
        return Ok(0);
    }
    if has_flag(args, "--owner-approved") {
        crate::relay::confirm_peer(
            &globals.state,
            &sender,
            &team,
            &host,
            repo.as_deref(),
            "owner",
            candidate.get("route").and_then(Value::as_str),
        )?;
        if let Some(pubkey) = candidate.get("pubkey").and_then(Value::as_str) {
            if !pubkey.is_empty() {
                crate::relay::trust_key(&globals.state, &team, &host, pubkey, "owner")?;
            }
        }
        crate::relay::close_alarm(&globals.state, &sender)?;
        let delivered = crate::relay::drain_quarantine(&globals.state, &globals.host)?;
        print_confirmed(
            globals,
            &sender,
            &team,
            &host,
            "owner",
            "owner approval",
            &delivered,
        )?;
        return Ok(0);
    }
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-confirm/v1", "confirmed": false,
            "sender": sender, "team": team, "host": host, "source": null,
            "delivered": [], "kept_quarantined": [],
            "detail": "no trusted route confirms it; until an owner approves it, it is not admitted anywhere",
            "fix": format!("agent-teams relay confirm {sender} --owner-approved"),
        }))?;
    } else {
        println!("candidate {sender} claims {team}@{host}, but no trusted route confirms it.");
        println!("Owner: if this mapping is right, approve it with one line:");
        println!("  agent-teams relay confirm {sender} --owner-approved");
        println!("Until then it is not admitted anywhere.");
    }
    Ok(1)
}

/// `relay trust-key TEAM@HOST`: trust ONLY a team's signing key, learned
/// from that host's own `probe` over an already-trusted (non-relay)
/// route. Unlike `relay confirm` it records no sender mapping, so it
/// works when several teams share one relay bot (where `confirm` must
/// refuse to remap the bot). Signed admission consults the trusted key
/// and the declaration's peer list, never the sender mapping.
fn cmd_relay_trust_key(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let target = positional(args)
        .into_iter()
        .nth(1)
        .ok_or_else(|| err("usage", "relay trust-key needs FLEET@HOST"))?;
    let (team, host) = target
        .split_once('@')
        .filter(|(team, host)| !team.is_empty() && !host.is_empty())
        .ok_or_else(|| {
            err(
                "usage",
                format!("relay trust-key needs FLEET@HOST, not {target:?}"),
            )
        })?;
    let (team, host) = (team.to_string(), host.to_string());
    let teams = globals.load_teams()?;
    let entry = teams
        .pick_entry(&team, Some(&host), &globals.host)
        .map_err(|e| err("unknown-target", e.to_string()))?
        .clone();
    let routes = globals.load_routes()?;
    let route_objs = routes_for_entry(globals, &teams, &routes, &team, &entry, None)?;
    let mut probed_key: Option<String> = None;
    for route in route_objs.iter() {
        if route.is_relay() {
            continue;
        }
        // A route that cannot reach the target host (a local route to
        // another host) must not be probed: it would answer with THIS
        // host's probe and bind this host's key as the target's (#790).
        if route.skip_reason(0).is_some() {
            continue;
        }
        if let AttemptOutcome::Answered(probe) = route.run_verb("probe", &json!({})) {
            if probe.get("host").and_then(Value::as_str) != Some(host.as_str()) {
                continue;
            }
            probed_key = probe
                .get("teams")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|t| t.get("team").and_then(Value::as_str) == Some(team.as_str()))
                .find_map(|t| t.get("relay_pubkey").and_then(Value::as_str))
                .map(str::to_string);
            if probed_key.is_some() {
                break;
            }
        }
    }
    let Some(pubkey) = probed_key.filter(|key| !key.is_empty()) else {
        let detail = format!(
            "no trusted route reports a relay signing key for {team}@{host}; nothing trusted. Have that host run `agent-teams relay keygen --team {team}` and announce, or check that a direct route to {host} works."
        );
        if globals.json {
            print_json(&json!({
                "schema": "agent-teams-relay-trust-key/v1", "ok": false,
                "team": team, "host": host, "detail": detail,
            }))?;
        } else {
            println!("{detail}");
        }
        return Ok(1);
    };
    // Re-keying is explicit: a different key already trusted refuses
    // without --replace, and the change is printed either way.
    let replace = has_flag(args, "--replace");
    let mut replaced: Option<String> = None;
    if let Some(old) = crate::relay::trusted_key(&globals.state, &team, &host) {
        if old != pubkey && !replace {
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-relay-trust-key/v1", "ok": false,
                    "team": team, "host": host, "old_pubkey": old, "pubkey": pubkey,
                    "detail": "already trusts a different key; nothing changed. Re-run with --replace to re-key.",
                }))?;
            } else {
                println!(
                    "{team}@{host} already trusts a different key:\n  old: {old}\n  new: {pubkey}\n\
                     Nothing changed. Re-run with --replace to re-key."
                );
            }
            return Ok(1);
        }
        if old != pubkey {
            // Under --json the old key travels in the document below.
            // Printed first, it made a re-key's stdout unparseable
            // exactly where a caller most wanted the answer.
            if !globals.json {
                println!(
                    "replacing the trusted key for {team}@{host}:\n  old: {old}\n  new: {pubkey}"
                );
            }
            replaced = Some(old);
        }
    }
    crate::relay::trust_key(&globals.state, &team, &host, &pubkey, "trusted-route")?;
    // Release quarantined posts claiming this team@host through signed
    // admission now that its key is trusted, and close their alarms.
    let released = crate::relay::retry_quarantine(&globals.state, &globals.host, None)?;
    let released_ids: Vec<&str> = released
        .iter()
        .filter(|(_, outcome)| {
            matches!(
                outcome.as_str(),
                "accepted" | "known" | "possibly-delivered"
            )
        })
        .map(|(id, _)| id.as_str())
        .collect();
    crate::relay::close_alarms_claiming(&globals.state, &team, &host)?;
    if globals.json {
        // The clean success document keeps its exact fields; a re-key
        // gains the old key it used to print in front of it.
        let mut document = json!({"team": team, "host": host, "pubkey": pubkey, "source": "trusted-route", "released": released_ids});
        if let Some(old) = replaced {
            document["replaced_pubkey"] = json!(old);
        }
        print_json(&document)?;
    } else {
        println!(
            "trusted the signing key for {team}@{host} (from its host's probe over a trusted \
             route): {pubkey}\nNo sender was mapped: sender-to-team confirmation is unchanged, \
             so a shared relay bot keeps its existing mapping."
        );
        if !released_ids.is_empty() {
            println!(
                "released {} quarantined post(s) claiming {team}@{host}: {}",
                released_ids.len(),
                released_ids.join(", ")
            );
        }
    }
    Ok(0)
}

fn cmd_relay_keys(globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    let keys = crate::relay::trusted_keys(&globals.state);
    if globals.json {
        println!("{}", serde_json::to_string_pretty(&json!({"keys": keys}))?);
        return Ok(0);
    }
    if keys.is_empty() {
        println!("no trusted relay signing keys");
    }
    for key in &keys {
        println!(
            "{}@{}: {} (source {}, confirmed {})",
            key["team"].as_str().unwrap_or("?"),
            key["host"].as_str().unwrap_or("?"),
            key["pubkey"].as_str().unwrap_or("?"),
            key["source"].as_str().unwrap_or("?"),
            key["confirmed_at"].as_str().unwrap_or("?"),
        );
    }
    Ok(0)
}

fn cmd_relay_untrust_key(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let target = positional(args)
        .into_iter()
        .nth(1)
        .ok_or_else(|| err("usage", "relay untrust-key needs FLEET@HOST"))?;
    let (team, host) = target
        .split_once('@')
        .filter(|(team, host)| !team.is_empty() && !host.is_empty())
        .ok_or_else(|| {
            err(
                "usage",
                format!("relay untrust-key needs FLEET@HOST, not {target:?}"),
            )
        })?;
    let removed = crate::relay::untrust_key(&globals.state, team, host)?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-untrust-key/v1",
            "team": team, "host": host, "removed": removed,
        }))?;
    } else if removed {
        println!("removed the trusted signing key for {team}@{host}");
    } else {
        println!("no trusted signing key recorded for {team}@{host}");
    }
    Ok(if removed { 0 } else { 1 })
}

fn cmd_relay_reset_sig_v2(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let target = positional(args)
        .into_iter()
        .nth(1)
        .ok_or_else(|| err("usage", "relay reset-sig-v2 needs FLEET@HOST"))?;
    let (team, host) = target
        .split_once('@')
        .filter(|(team, host)| !team.is_empty() && !host.is_empty())
        .ok_or_else(|| {
            err(
                "usage",
                format!("relay reset-sig-v2 needs FLEET@HOST, not {target:?}"),
            )
        })?;
    let cleared = crate::relay::reset_trusted_key_sig_v2(&globals.state, team, host)?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-reset-sig-v2/v1",
            "team": team, "host": host, "cleared": cleared,
        }))?;
    } else if cleared {
        println!(
            "cleared the sticky envelope-v2 record for {team}@{host}: its sig-only envelopes are admitted again until it next verifies a v2 signature"
        );
    } else {
        println!("no sticky envelope-v2 record for {team}@{host}");
    }
    Ok(if cleared { 0 } else { 1 })
}

fn cmd_relay_ban(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let sender = positional(args)
        .into_iter()
        .nth(1)
        .ok_or_else(|| err("usage", "relay ban needs a SENDER id"))?;
    crate::relay::ban_sender(&globals.state, &sender)?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-ban/v1", "sender": sender, "banned": true,
        }))?;
    } else {
        println!("banned {sender} in the relay: its alarm stops and its posts are dropped");
    }
    Ok(0)
}

fn cmd_relay_unban(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let sender = positional(args)
        .into_iter()
        .nth(1)
        .ok_or_else(|| err("usage", "relay unban needs a SENDER id"))?;
    crate::relay::unban_sender(&globals.state, &sender)?;
    if globals.json {
        print_json(&json!({
            "schema": "agent-teams-relay-ban/v1", "sender": sender, "banned": false,
        }))?;
    } else {
        println!("unbanned {sender} in the relay: it is a stranger again until confirmed");
    }
    Ok(0)
}

fn cmd_relay_alarms(globals: &Globals, _args: &[String]) -> Result<i32, DataError> {
    // #2420: posts a #2160 build held for a body-hash mismatch are delivered now.
    let _ = crate::relay::replay_held_body_hash_posts(&globals.state, &globals.host);
    let raised = crate::relay::raise_due_alarms(&globals.state, now_unix_ms())?;
    let all = crate::relay::alarms(&globals.state);
    let open: Vec<&Value> = all
        .iter()
        .filter(|alarm| alarm.get("state").and_then(Value::as_str) == Some("open"))
        .collect();
    if globals.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"raised_now": raised, "alarms": all}))?
        );
        return Ok(0);
    }
    if open.is_empty() {
        println!("no open stranger alarms");
    }
    for alarm in &open {
        if alarm.get("kind").and_then(Value::as_str) == Some("integrity") {
            println!(
                "RELAY ALARM (integrity): confirmed sender {} -> team {} ({}; raised {}x, last {}) — dismiss: agent-teams relay quarantine dismiss {}",
                crate::envelope::escape_field(alarm["sender_id"].as_str().unwrap_or("?")),
                crate::envelope::escape_field(alarm["local_team"].as_str().unwrap_or("?")),
                crate::envelope::escape_field(alarm["reason"].as_str().unwrap_or("?")),
                alarm["raises"].as_u64().unwrap_or(0),
                crate::envelope::escape_field(alarm["last_raised_at"].as_str().unwrap_or("never")),
                crate::envelope::escape_field(alarm["quarantine_id"].as_str().unwrap_or("?")),
            );
            continue;
        }
        if alarm.get("kind").and_then(Value::as_str) == Some("unparseable") {
            println!(
                "RELAY ALARM (unparseable): confirmed sender {} -> team {} ({}; raised {}x, last {}) — dismiss: agent-teams relay quarantine dismiss {}",
                crate::envelope::escape_field(alarm["sender_id"].as_str().unwrap_or("?")),
                crate::envelope::escape_field(alarm["local_team"].as_str().unwrap_or("?")),
                crate::envelope::escape_field(alarm["reason"].as_str().unwrap_or("?")),
                alarm["raises"].as_u64().unwrap_or(0),
                crate::envelope::escape_field(alarm["last_raised_at"].as_str().unwrap_or("never")),
                crate::envelope::escape_field(alarm["quarantine_id"].as_str().unwrap_or("?")),
            );
            continue;
        }
        println!(
            "STRANGER ALARM: sender {} claims {}@{} -> team {} ({}; raised {}x, last {})",
            crate::envelope::escape_field(alarm["sender_id"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["claimed_from"]["team"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["claimed_from"]["host"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["local_team"].as_str().unwrap_or("?")),
            crate::envelope::escape_field(alarm["reason"].as_str().unwrap_or("?")),
            alarm["raises"].as_u64().unwrap_or(0),
            crate::envelope::escape_field(alarm["last_raised_at"].as_str().unwrap_or("never")),
        );
    }
    println!(
        "quarantined posts: {}",
        crate::relay::quarantined_posts(&globals.state).len()
    );
    // #2420: a body that differs from its hash is delivered with a warning, never held.
    let (warned, _) = crate::relay::body_hash_warning_count(&globals.state);
    println!("delivered with a body-hash warning: {warned}");
    Ok(0)
}

fn cmd_ssh(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let verb = positional(args).into_iter().next();
    if verb.as_deref() != Some("enroll") {
        return Err(err(
            "usage",
            format!("ssh subcommands: {}", subcommand_list("ssh")),
        ));
    }
    let peer =
        flag_value(args, "--peer").ok_or_else(|| err("usage", "ssh enroll needs --peer HOST"))?;
    // Keys are per-host secrets: they live under the state directory, never
    // under ~/.config, which some setups sync between hosts.
    let dir = globals.state.join("ssh");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let key = dir.join(format!("{}-to-{}", globals.host, peer));
    if !key.exists() {
        let status = std::process::Command::new("ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .arg("-C")
            .arg(format!("agent-teams {}->{}", globals.host, peer))
            .status()
            .map_err(|e| err("io", format!("ssh-keygen failed to start: {e}")))?;
        if !status.success() {
            return Err(err("io", "ssh-keygen failed"));
        }
    }
    let public = std::fs::read_to_string(key.with_extension("pub"))?
        .trim()
        .to_string();
    let binary = std::env::current_exe()?;
    let from = flag_value(args, "--from")
        .map(|addr| format!("from=\"{addr}\","))
        .unwrap_or_default();
    println!("# Add this line to the peer account's authorized_keys on {peer} (agent-teams never edits it):");
    println!(
        "{from}command=\"{} serve --stdio --peer {} --peer-auth key\",restrict {public}",
        binary.display(),
        globals.host
    );
    println!("# Private key: {} (mode 0600)", key.display());
    println!("# Dedicated keys are optional; use_user_ssh_config routes need no enroll.");
    println!("# --peer-auth key is what lets this peer carry a relayed envelope: the key's holder chooses neither flag. A line enrolled before that flag existed still carries direct mail; add the flag to it before this peer relays anything.");
    Ok(0)
}

fn cmd_link(globals: &Globals, args: &[String]) -> Result<i32, DataError> {
    let parts = positional(args);
    let (verb, route_name) = match parts.as_slice() {
        [v] => (v.as_str(), None),
        [v, r, ..] => (v.as_str(), Some(r.clone())),
        [] => {
            return Err(err(
                "usage",
                format!("link subcommands: {} [ROUTE]", subcommand_list("link")),
            ))
        }
    };
    let teams = globals.load_teams()?;
    let routes = globals.load_routes()?;
    match verb {
        "status" => {
            let dir = globals.links_dir();
            let mut any = false;
            let mut rows: Vec<Value> = Vec::new();
            for (name, def) in &routes.routes {
                if def.driver != "ssh" {
                    continue;
                }
                if route_name.as_deref().is_some_and(|r| r != name) {
                    continue;
                }
                any = true;
                let state_file = dir.join(format!("{name}.json"));
                let recorded = std::fs::read_to_string(&state_file).ok();
                let state_text = recorded
                    .clone()
                    .unwrap_or_else(|| "{\"state\":\"unknown\"}".to_string());
                // A record nobody has refreshed says nothing about the
                // link now (#3115), and status is where an operator
                // would otherwise believe it.
                let route = crate::route::SshRoute::from_def(
                    name,
                    &def.raw,
                    &globals.host,
                    "agent-teams",
                    &dir,
                );
                let parsed = recorded
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok());
                let health = parsed.clone();
                let stale = if recorded.is_some() && parsed.is_none() {
                    " (stale: unreadable health record; a sender tries the route)".to_string()
                } else {
                    parsed
                        .filter(|state| {
                            !crate::route::link_health_is_current(
                                state,
                                route.link_ping_seconds,
                                now_unix_ms(),
                            )
                        })
                        .map(|state| match crate::route::link_checked_at_ms(&state) {
                            Some(at) if at > now_unix_ms() => {
                                " (stale: check stamp is in the future; a sender tries the route)"
                                    .to_string()
                            }
                            Some(at) => format!(
                                " (stale: last checked {} ago; a sender tries the route)",
                                crate::timeutil::age_text(now_unix_ms().saturating_sub(at))
                            ),
                            None => " (stale: no usable check stamp; a sender tries the route)"
                                .to_string(),
                        })
                        .unwrap_or_default()
                };
                rows.push(json!({
                    "route": name,
                    "health": health.unwrap_or_else(|| json!({"state": "unknown"})),
                    "stale": !stale.is_empty(),
                    "stale_reason": if stale.is_empty() { Value::Null } else { json!(stale.trim().trim_start_matches('(').trim_end_matches(')')) },
                }));
                if !globals.json {
                    println!("{name}: {}{stale}", state_text.trim());
                }
            }
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-link-status/v1", "links": rows,
                }))?;
            } else if !any {
                println!("no ssh routes");
            }
            Ok(0)
        }
        "up" | "run" => {
            let name = route_name.ok_or_else(|| err("usage", "link up needs a ROUTE"))?;
            let def = routes
                .routes
                .get(&name)
                .ok_or_else(|| err("unknown-route", format!("route {name:?} is not defined")))?;
            if def.driver != "ssh" {
                return Err(err("usage", format!("route {name:?} is not an ssh route")));
            }
            // Find any host that uses this route, for its binary path.
            let remote_binary = teams
                .hosts
                .values()
                .find(|h| h.routes.contains(&name))
                .and_then(|h| h.agent_teams.clone())
                .unwrap_or_else(|| "agent-teams".to_string());
            let route = crate::route::SshRoute::from_def(
                &name,
                &def.raw,
                &globals.host,
                &remote_binary,
                &globals.links_dir(),
            );
            link_run(globals, &route, verb == "up")
        }
        "down" => {
            let name = route_name.ok_or_else(|| err("usage", "link down needs a ROUTE"))?;
            let socket = crate::route::control_socket(&name);
            // Discarded, never inherited: under --json stdout is one
            // document, and whatever ssh or a ProxyCommand prints
            // isn't part of it.
            let _ = std::process::Command::new("ssh")
                .args([
                    "-O",
                    "exit",
                    "-o",
                    &format!("ControlPath={}", socket.display()),
                    "x",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            write_link_state(globals, &name, "down", None, 0, true);
            if globals.json {
                print_json(&json!({
                    "schema": "agent-teams-link/v1", "route": name,
                    "state": "down", "manual": true, "peer_boot_id": null,
                }))?;
            } else {
                println!("{name}: down");
            }
            Ok(0)
        }
        other => Err(err("usage", format!("unknown link verb {other:?}"))),
    }
}

fn write_link_state(
    globals: &Globals,
    route: &str,
    state: &str,
    boot_id: Option<&str>,
    failures: u32,
    manual: bool,
) {
    // `checked_at` is the stamp freshness is judged by (#3115). The
    // old writer rewrote `since` on every ping, so `since` could not
    // say how long a state had held and `last_ok` vanished on the
    // first failure; both are carried over while they stay true.
    let path = globals.links_dir().join(format!("{route}.json"));
    let before = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let now = format_rfc3339_ms(now_unix_ms());
    let since = before
        .as_ref()
        .filter(|old| {
            old.get("state").and_then(Value::as_str) == Some(state)
                && crate::route::link_is_manual_down(old) == (manual && state == "down")
        })
        .and_then(|old| old.get("since").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| now.clone());
    let last_ok = if state == "up" {
        json!(now)
    } else {
        before
            .as_ref()
            .and_then(|old| old.get("last_ok").cloned())
            .unwrap_or(Value::Null)
    };
    let value = json!({
        "state": state,
        "since": since,
        "checked_at": now,
        "last_ok": last_ok,
        "peer_boot_id": boot_id,
        "consecutive_failures": failures,
        "manual": manual,
    });
    let _ = crate::jsonfile::write_json_atomic_bounded(&path, &value);
}

fn link_run(
    globals: &Globals,
    route: &crate::route::SshRoute,
    once: bool,
) -> Result<i32, DataError> {
    // Ping through the route's master: our own socket for dedicated-key
    // routes, the owner's live master for use_user_ssh_config routes (no
    // control_path there, by design).
    if route.link_mode == "none" {
        return Err(err(
            "usage",
            format!(
                "route {:?} has link mode none; set link.mode on-demand or persistent",
                route.name
            ),
        ));
    }
    if let Some(parent) = route.control_path.as_ref().and_then(|c| c.parent()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut failures: u32 = 0;
    loop {
        let started = std::time::Instant::now();
        match route.run_verb("ping", &json!({})) {
            AttemptOutcome::Answered(answer) => {
                failures = 0;
                write_link_state(
                    globals,
                    &route.name,
                    "up",
                    answer["boot_id"].as_str(),
                    0,
                    false,
                );
                if once {
                    if globals.json {
                        print_json(&json!({
                            "schema": "agent-teams-link/v1", "route": route.name,
                            "state": "up", "manual": false,
                            "peer_boot_id": answer.get("boot_id"),
                        }))?;
                    } else {
                        println!(
                            "{}: up (peer boot {})",
                            route.name,
                            answer["boot_id"].as_str().unwrap_or("?")
                        );
                    }
                    return Ok(0);
                }
            }
            _ => {
                failures += 1;
                let state = if failures >= route.link_down_after_failures {
                    "down"
                } else {
                    "degraded"
                };
                write_link_state(globals, &route.name, state, None, failures, false);
                if once {
                    if globals.json {
                        print_json(&json!({
                            "schema": "agent-teams-link/v1", "route": route.name,
                            "state": state, "manual": false, "peer_boot_id": null,
                        }))?;
                    } else {
                        println!("{}: {state}", route.name);
                    }
                    return Ok(1);
                }
            }
        }
        // Ping on the route's own interval, measured from the start
        // of the check: a slow ping must not push the next one past
        // the window its own health record stays current for.
        let interval = std::time::Duration::from_secs(route.link_ping_seconds);
        std::thread::sleep(interval.saturating_sub(started.elapsed()));
    }
}

/// Minimal base64 decoder for `--envelope-base64`.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for chunk in clean.chunks(4) {
        let mut acc: u32 = 0;
        let mut count = 0;
        for &b in chunk {
            if b == b'=' {
                break;
            }
            acc = (acc << 6) | value(b)? as u32;
            count += 1;
        }
        match count {
            2 => out.push((acc >> 4) as u8),
            3 => {
                out.push((acc >> 10) as u8);
                out.push((acc >> 2) as u8);
            }
            4 => {
                out.push((acc >> 16) as u8);
                out.push((acc >> 8) as u8);
                out.push(acc as u8);
            }
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_team_entry_wins_over_flag_and_first_declaration() {
        let entry = crate::model::ServiceEntry {
            unit: "nightly.service".to_string(),
            team: Some("team-b".to_string()),
        };
        let declarations = vec!["team-a".to_string(), "team-b".to_string()];
        // Several declarations: the entry's team, not the first sorted.
        assert_eq!(
            service_team(&entry, &[], &declarations).as_deref(),
            Some("team-b")
        );
        // The entry wins over --from-team too.
        let args = vec!["--from-team".to_string(), "team-a".to_string()];
        assert_eq!(
            service_team(&entry, &args, &declarations).as_deref(),
            Some("team-b")
        );
    }

    #[test]
    fn service_reply_to_routes_to_the_declared_team() {
        // #2035: from stays the service; reply_to is the declared team.
        assert_eq!(
            crate::envelope::reply_team("svc.nightly", Some("tools")),
            "tools"
        );
        assert_eq!(
            crate::envelope::reply_team("svc.nightly", None),
            "svc.nightly"
        );
        assert_eq!(crate::envelope::reply_team("tools", Some("other")), "tools");
        let envelope = crate::envelope::build_envelope(
            "tm-svc-1",
            "k",
            "svc.nightly",
            "host-a",
            1,
            "service-unit",
            "ops",
            "host-a",
            "info",
            None,
            &[],
            false,
            0,
            7_200_000,
            None,
            "alert",
        );
        let mut envelope = envelope;
        envelope["reply_to"]["team"] =
            serde_json::json!(crate::envelope::reply_team("svc.nightly", Some("tools")));
        assert_eq!(envelope["from"]["team"], "svc.nightly");
        assert_eq!(envelope["reply_to"]["team"], "tools");
        assert_eq!(envelope["reply_to"]["host"], "host-a");
    }

    #[test]
    fn service_team_flag_then_single_declaration_legacy() {
        let entry = crate::model::ServiceEntry {
            unit: "nightly.service".to_string(),
            team: None,
        };
        let declarations = vec!["team-a".to_string(), "team-b".to_string()];
        let args = vec!["--from-team".to_string(), "team-b".to_string()];
        assert_eq!(
            service_team(&entry, &args, &declarations).as_deref(),
            Some("team-b")
        );
        // No team named anywhere and several declarations: refuse to guess.
        assert_eq!(service_team(&entry, &[], &declarations), None);
        // The single-declaration legacy case is unchanged.
        assert_eq!(
            service_team(&entry, &[], &["only-team".to_string()]).as_deref(),
            Some("only-team")
        );
    }

    #[test]
    fn backpressure_counts_unsettled_and_uses_the_age_boundary() {
        let root =
            std::env::temp_dir().join(format!("agent-teams-backpressure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let outbox = crate::sender::outbox_dir(&root);
        std::fs::create_dir_all(&outbox).expect("outbox");
        let base = 1_800_000_000_000;
        let write = |id: &str, addressed_to: &str, state: &str, created: i64, extra: Value| {
            let mut value = json!({
                "id": id,
                "addressed_to": addressed_to,
                "state": state,
                "created_at": format_rfc3339_ms(created),
                "envelope": {"id": id, "key": id},
                "attempts": [],
            });
            if let (Some(fields), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
                fields.extend(extra.clone());
            }
            std::fs::write(
                outbox.join(format!("{id}.json")),
                serde_json::to_string(&value).expect("entry json"),
            )
            .expect("entry");
        };
        // The oldest id sorts last, so time rather than name must pick it.
        write(
            "tm-sim-ffffffffffffffff",
            "tools",
            "deferred",
            base,
            json!({"undeliverable": "route down\nfor now"}),
        );
        write(
            "tm-sim-0000000000000001",
            "tools@host-a",
            "accepted",
            base + 1_000,
            json!({}),
        );
        write(
            "tm-sim-0000000000000002",
            "tools",
            "delivered",
            base - 100_000,
            json!({}),
        );
        write(
            "tm-sim-0000000000000003",
            "tools",
            "presented",
            base - 100_000,
            json!({}),
        );
        write(
            "tm-sim-0000000000000004",
            "other",
            "deferred",
            base - 100_000,
            json!({}),
        );
        std::fs::write(outbox.join("tm-sim-0000000000000005.json"), "not json")
            .expect("malformed neighbour");

        assert!(backpressure_refusal(
            &root,
            "tools",
            "host-a",
            "host-a",
            base + BACKPRESSURE_AGE_MS
        )
        .is_none());
        let aged = backpressure_refusal(
            &root,
            "tools",
            "host-a",
            "host-a",
            base + BACKPRESSURE_AGE_MS + 1,
        )
        .expect("one message over the age bound");
        assert_eq!(aged.code, "backpressure");
        assert!(aged.message.contains("2 unsettled"), "{}", aged.message);
        assert!(
            aged.message
                .contains("oldest tm-sim-ffffffffffffffff is deferred"),
            "{}",
            aged.message
        );
        assert!(aged.message.contains("route down"), "{}", aged.message);
        assert!(!aged.message.contains('\n'), "{}", aged.message);

        write(
            "tm-sim-0000000000000006",
            "tools",
            "ambiguous",
            base + 2_000,
            json!({}),
        );
        let counted = backpressure_refusal(&root, "tools", "host-a", "host-a", base + 2_000)
            .expect("three unsettled");
        assert!(
            counted.message.contains("3 unsettled"),
            "{}",
            counted.message
        );
        assert!(
            counted.message.contains("--queue-anyway"),
            "{}",
            counted.message
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn synced_state_warning_flags_config_tree_only() {
        let config = Path::new("/home/u/.config/agent-teams");
        assert!(
            synced_state_warning(Path::new("/home/u/.config/agent-teams/state"), config).is_some()
        );
        assert!(synced_state_warning(Path::new("/home/u/.config/other"), config).is_some());
        assert!(
            synced_state_warning(Path::new("/home/u/.local/state/agent-teams"), config).is_none()
        );
    }
}

#[cfg(test)]
mod relay_gate_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn globals_with_declarations(teams: &[(&str, bool)]) -> (Globals, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "agent-teams-relay-gate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        for (team, relay) in teams {
            let sub = dir.join("teams.d").join(team);
            std::fs::create_dir_all(&sub).expect("mkdir");
            let channels = if *relay {
                json!([{"route": "relay-coord", "channel": "C1", "peers": {}}])
            } else {
                json!([])
            };
            std::fs::write(
                sub.join("declaration.json"),
                serde_json::to_string(&json!({
                    "schema": "agent-teams-declaration/v1", "team": team, "deliverer": {"kind": "hook-inbox"},
                    "relay_channels": channels,
                }))
                .expect("json"),
            )
            .expect("write");
        }
        (
            Globals {
                teams_path: None,
                routes_extra: Vec::new(),
                state: dir.clone(),
                config: dir.clone(),
                host: "host-a".to_string(),
                json: false,
            },
            dir,
        )
    }

    #[test]
    fn relay_needs_both_teams_and_services_have_no_declaration() {
        let (globals, dir) = globals_with_declarations(&[("tools", true), ("sim", true)]);
        // Both relay-enabled: allowed.
        assert!(relay_route_allowed(
            &globals,
            Some("sim"),
            "tools",
            "relay-coord",
            false
        ));
        // A service sender (svc.<name>) has no declaration: denied, as in pump.
        assert!(!relay_route_allowed(
            &globals,
            Some("svc.tick-hub"),
            "tools",
            "relay-coord",
            false
        ));
        // Destination explicit opt-in still requires the sending side.
        assert!(!relay_route_allowed(
            &globals,
            Some("svc.tick-hub"),
            "tools",
            "relay-coord",
            true
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let (globals, dir) = globals_with_declarations(&[("tools", true), ("sim", false)]);
        assert!(!relay_route_allowed(
            &globals,
            Some("sim"),
            "tools",
            "relay-coord",
            false
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod hook_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn hook_prints_ledgerless_kinds_and_names_refusals() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "agent-teams-hook-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let team_dir = dir.join("teams.d/tools");
        let inbox = team_dir.join("hook-inbox");
        std::fs::create_dir_all(&inbox).expect("mkdir");
        std::fs::write(
            team_dir.join("declaration.json"),
            serde_json::to_string(&json!({
                "schema": "agent-teams-declaration/v1", "team": "tools",
                "deliverer": {"kind": "hook-inbox"}, "relay_channels": [],
            }))
            .expect("json"),
        )
        .expect("declaration");
        let globals = Globals {
            teams_path: None,
            routes_extra: Vec::new(),
            state: dir.clone(),
            config: dir.clone(),
            host: "host-a".to_string(),
            json: false,
        };
        let ledger = |id: &str, state: &str| {
            let path = crate::ledger::entry_path(&dir, "tools", id);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(
                path,
                serde_json::to_string(&json!({"id": id, "state": state})).expect("json"),
            )
            .expect("ledger");
        };
        let item = |key: &str, id: &str, topic: &str, text: &str| {
            std::fs::write(
                inbox.join(format!("{key}.json")),
                serde_json::to_string(&json!({
                    "id": id, "text": text, "topic": topic,
                    "not_after": "2999-01-01T00:00:00Z", "envelope": {"id": id},
                }))
                .expect("json"),
            )
            .expect("item");
        };
        ledger("tm-a-1", "accepted");
        item("tm-a-1", "tm-a-1", "work", "accepted body\n");
        ledger("tm-a-2", "delivered");
        item("tm-a-2", "tm-a-2", "work", "delivered again\n");
        item(
            "tm-a-1-rest-0123456789ab",
            "tm-a-1-rest-0123456789ab",
            "late-body-parts",
            "late parts body\n",
        );
        item(
            "unverified-0123456789ab",
            "unverified-0123456789ab",
            "unverified-relay-post",
            "unverified body\n",
        );
        item(
            "unparseable-0123456789ab",
            "unparseable-0123456789ab",
            "unparseable-relay-post",
            "unparseable body\n",
        );
        item(
            "stranger-0123456789ab-123",
            "alarm-sender",
            "stranger-alarm",
            "alarm body\n",
        );
        item("mystery", "mystery", "work", "mystery body\n");
        std::fs::write(inbox.join("broken.json"), "{not json").expect("broken");
        for (id, state) in [
            ("tm-possibly", "possibly_submitted"),
            ("tm-stranded", "stranded"),
            ("tm-failed", "failed"),
            ("tm-fenced", "fenced"),
        ] {
            ledger(id, state);
            item(id, id, "work", &format!("{state} body\n"));
        }
        let missing = crate::ledger::entry_path(&dir, "tools", "tm-missing-state");
        std::fs::write(
            missing,
            serde_json::to_string(&json!({"id": "tm-missing-state"})).expect("json"),
        )
        .expect("ledger");
        item(
            "tm-missing-state",
            "tm-missing-state",
            "work",
            "missing-state body\n",
        );
        // A tombstone is a deliberate cancellation, not a drop.
        ledger("tm-a-3", "accepted");
        item("tm-a-3", "tm-a-3", "work", "cancelled body\n");
        std::fs::create_dir_all(inbox.join("cancel")).expect("cancel");
        std::fs::write(inbox.join("cancel/tm-a-3.json"), "{}").expect("tombstone");

        let mut bytes = Vec::new();
        hook_output(&globals, &[], &mut bytes).expect("hook");
        let output = String::from_utf8(bytes).expect("utf8");
        for body in [
            "accepted body",
            "late parts body",
            "unverified body",
            "unparseable body",
            "alarm body",
        ] {
            assert!(output.contains(body), "{body} missing from {output:?}");
        }
        assert!(!output.contains("delivered again"), "{output:?}");
        assert!(!output.contains("cancelled body"), "{output:?}");
        assert!(!output.contains("mystery body"), "{output:?}");
        assert!(
            output.contains("mystery") && output.contains("not printed"),
            "{output:?}"
        );
        assert!(
            output.contains("broken") && output.contains("not printed"),
            "{output:?}"
        );
        for (id, state) in [
            ("tm-possibly", "possibly_submitted"),
            ("tm-stranded", "stranded"),
            ("tm-failed", "failed"),
            ("tm-fenced", "fenced"),
            ("tm-missing-state", "<missing>"),
        ] {
            assert!(
                output.contains(id) && output.contains(state),
                "{id}: {output:?}"
            );
            assert!(!output.contains(&format!("{state} body")), "{output:?}");
        }
        assert!(!output.contains("missing-state body"), "{output:?}");
        for key in [
            "tm-a-1-rest-0123456789ab",
            "unverified-0123456789ab",
            "unparseable-0123456789ab",
            "stranger-0123456789ab-123",
            "mystery",
            "broken",
        ] {
            assert!(inbox.join(format!("claimed/{key}.json")).exists(), "{key}");
        }
        assert_eq!(
            read_entry(&dir, "tools", "tm-a-1").expect("entry")["state"],
            "presented"
        );
        let mut again = Vec::new();
        hook_output(&globals, &[], &mut again).expect("second hook");
        assert_eq!(again, b"");

        // A ledger write failure after the claim loses neither the
        // accepted item nor the one after it.
        use std::os::unix::fs::PermissionsExt;
        ledger("aaa-1", "accepted");
        item("aaa-1", "aaa-1", "work", "unrecorded body\n");
        item(
            "zzz-rest-0123456789ab",
            "zzz-rest-0123456789ab",
            "late-body-parts",
            "after failure body\n",
        );
        let ledger_dir = crate::ledger::entry_path(&dir, "tools", "aaa-1")
            .parent()
            .expect("parent")
            .to_path_buf();
        std::fs::set_permissions(&ledger_dir, std::fs::Permissions::from_mode(0o555))
            .expect("read-only ledger");
        let mut bytes = Vec::new();
        let result = hook_output(&globals, &[], &mut bytes);
        std::fs::set_permissions(&ledger_dir, std::fs::Permissions::from_mode(0o700))
            .expect("restore ledger");
        result.expect("hook with ledger failure");
        let output = String::from_utf8(bytes).expect("utf8");
        assert!(output.contains("unrecorded body"), "{output:?}");
        assert!(output.contains("after failure body"), "{output:?}");
        assert!(output.contains("could not be recorded"), "{output:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;
    #[test]
    fn mirror_origin_resolves_to_upstream() {
        let root = std::env::temp_dir().join(format!("agent-teams-url-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::process::Command::new("git")
            .args(["init", "-q", root.to_str().unwrap()])
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args([
                "-C",
                root.to_str().unwrap(),
                "remote",
                "add",
                "origin",
                "https://example.invalid/repo.git",
            ])
            .status()
            .unwrap();
        assert_eq!(
            resolve_mirror_origin(root.to_str().unwrap()),
            "https://example.invalid/repo.git"
        );
        assert_eq!(resolve_mirror_origin("https://x/y"), "https://x/y");
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod accepts_tests {
    use super::*;
    #[test]
    fn amend_one_sender_preserves_everything_else() {
        let mut raw = json!({"comment":"keep","accepts_from":[
            {"sender":"a","kinds":["request"],"authority":"peer"},
            {"sender":"b","kinds":["info"]}]});
        amend_accepts(&mut raw, true, "a", &["info".into(), "info".into()]).unwrap();
        assert_eq!(raw["accepts_from"][0]["kinds"], json!(["request", "info"]));
        assert_eq!(
            raw["accepts_from"][1],
            json!({"sender":"b","kinds":["info"]})
        );
        assert_eq!(raw["comment"], "keep");
        amend_accepts(&mut raw, false, "a", &["request".into()]).unwrap();
        assert_eq!(raw["accepts_from"][0]["kinds"], json!(["info"]));
        assert!(amend_accepts(&mut raw, false, "a", &["info".into()]).is_err());
        assert!(amend_accepts(&mut raw, true, "a", &["bogus".into()]).is_err());
        amend_accepts(&mut raw, true, "c@h", &["info".into()]).unwrap();
        assert_eq!(raw["accepts_from"][2]["kinds"], json!(["info"]));
    }
    #[test]
    fn empty_kinds_all_and_union_are_honoured() {
        let mut raw =
            json!({"accepts_from":[{"sender":"a","kinds":[]},{"sender":"b","kinds":["info"]}]});
        amend_accepts(&mut raw, true, "a", &["info".into()]).unwrap();
        assert_eq!(raw["accepts_from"][0]["kinds"], json!([]));
        amend_accepts(&mut raw, false, "a", &["info".into()]).unwrap();
        assert_eq!(
            raw["accepts_from"][0]["kinds"],
            json!(["request", "hold", "resume", "reply"])
        );
        // Duplicate exact union, bare vs scoped exactness, legacy shapes.
        let mut raw = json!({"accepts_from":[
            {"sender":"a","kinds":["info"]},{"sender":"a","kinds":["request"]},
            {"sender":"a@h","kinds":["info"]}]});
        amend_accepts(&mut raw, false, "a", &["info".into()]).unwrap();
        assert_eq!(
            raw["accepts_from"],
            json!([{"sender":"a","kinds":["request"]},{"sender":"a@h","kinds":["info"]}])
        );
        assert!(amend_accepts(&mut raw, false, "a", &["request".into()]).is_err());
        let mut raw = json!({});
        amend_accepts(&mut raw, true, "a", &["info".into()]).unwrap();
        assert_eq!(raw["accepts_from"][0]["kinds"], json!(["info"]));
        let mut raw = json!({"accepts_from":[{"sender":"a"}]});
        amend_accepts(&mut raw, true, "a", &["info".into()]).unwrap();
        assert!(raw["accepts_from"][0].get("kinds").is_none());
        let mut raw = json!({"accepts_from":[{"sender":"a","kinds":[123]}]});
        assert!(amend_accepts(&mut raw, true, "a", &["info".into()]).is_err());
    }
}

#[cfg(test)]
mod held_tests {
    use super::*;
    #[test]
    fn expired_only_pending_past() {
        let e = json!({"held":{},"envelope":{"not_after":"2026-01-01T00:00:00Z"}});
        let now = parse_rfc3339_ms("2026-01-02T00:00:00Z").unwrap();
        assert!(expired_held(&e, Some("pending"), now));
        assert!(!expired_held(&e, Some("delivered"), now));
        assert!(!expired_held(&e, Some("pending"), now - 172_800_000));
        assert!(held_terminal("stranded"));
        assert!(held_terminal("delivered"));
        assert!(!held_terminal("accepted"));
    }
}

#[cfg(test)]
mod cli_table_tests {
    use super::*;

    #[test]
    fn the_table_is_the_whole_surface_and_the_help_renders_it() {
        // The recount at the slice's base (#3358): 32 commands plus
        // --version, where the inventory that prompted the plan said
        // about 31 and the old help named 27 of them. There's no
        // dispatch match beside the table to drift from it: each row
        // carries its handler, so a row whose arm was never written
        // doesn't compile, and this test holds --version as the one
        // row without one. What it can't reach is the verb matches
        // inside relay, link, accepts and quarantine, which the
        // end-to-end cases invoke verb by verb instead.
        assert_eq!(COMMANDS.len(), 33);
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), COMMANDS.len(), "a name appears twice");
        let handlerless: Vec<&str> = COMMANDS
            .iter()
            .filter(|c| c.run.is_none())
            .map(|c| c.name)
            .collect();
        assert_eq!(handlerless, ["--version"]);

        let help = top_help();
        let rows: Vec<&str> = help
            .lines()
            .filter_map(|line| {
                let rest = line.strip_prefix("  ")?;
                if rest.starts_with(' ') {
                    return None;
                }
                let name = rest.split_whitespace().next()?;
                COMMANDS.iter().any(|c| c.name == name).then_some(name)
            })
            .collect();
        assert_eq!(
            rows.len(),
            COMMANDS.len(),
            "top help rows aren't the table: {rows:?}"
        );
        for heading in [
            "Message a team",
            "Look at what's here",
            "Set up teams and routes",
            "The chat relay",
            "Repair a ledger by hand",
            "Run by routes, bridges and deliverers, not by hand",
            "Learn more",
        ] {
            assert!(help.contains(heading), "missing {heading}");
        }
        // Nothing moved under adv in this slice, and the help doesn't
        // promise a tier that isn't there.
        assert!(!help.contains("adv "), "{help}");
    }

    #[test]
    fn every_help_text_names_its_subcommands_and_its_json_answer() {
        for cmd in COMMANDS {
            let help = command_help(cmd);
            assert!(help.starts_with("agent-teams"), "{}: {help}", cmd.name);
            assert!(!help.contains("@STATE_EXITS@"), "{}", cmd.name);
            for sub in cmd.subcommands {
                assert!(help.contains(sub), "{} help doesn't name {sub}", cmd.name);
            }
            if cmd.group != Group::Learn {
                assert!(
                    help.contains("--json"),
                    "{} help is silent on --json",
                    cmd.name
                );
                assert!(
                    help.contains("EXIT STATUS"),
                    "{} help has no exits",
                    cmd.name
                );
            }
        }
        // The five the old help never mentioned, plus the nested forms.
        let relay = command_help(command("relay").expect("relay"));
        for needle in [
            "ban SENDER",
            "unban SENDER",
            "alarms",
            "keygen --team",
            "quarantine [list]",
            "quarantine retry",
            "quarantine dismiss",
            "possibly dismiss",
        ] {
            assert!(relay.contains(needle), "relay help misses {needle}");
        }
        assert_eq!(command("relay").expect("relay").subcommands.len(), 15);
        assert!(subcommand_list("relay").contains("quarantine"));
    }

    #[test]
    fn the_state_codes_appear_where_they_are_returned() {
        for name in ["send", "reply", "status", "receipt", "pump"] {
            let help = command_help(command(name).expect(name));
            for code in ["65", "75", "76"] {
                assert!(help.contains(code), "{name} help misses {code}");
            }
            // The states the old table left out.
            for state in ["fenced", "stranded", "undeliverable", "in-custody"] {
                assert!(help.contains(state), "{name} help misses {state}");
            }
        }
        for name in ["send", "reply"] {
            assert!(command_help(command(name).expect(name)).contains("77 backpressure"));
        }
        // The mapping itself didn't move, unknown included.
        assert_eq!(exit_code_for("delivered"), 0);
        assert_eq!(exit_code_for("accepted"), 75);
        assert_eq!(exit_code_for("unknown"), 75);
        assert_eq!(exit_code_for("ambiguous"), 76);
        assert_eq!(exit_code_for("fenced"), 65);
    }

    #[test]
    fn json_refusals_name_the_reason_and_only_the_named_subcommands() {
        let relay = command("relay").expect("relay");
        assert!(json_refusal(relay, &["setup".to_string()]).is_some());
        assert!(json_refusal(relay, &["status".to_string()]).is_none());
        let link = command("link").expect("link");
        assert!(json_refusal(link, &["run".to_string(), "r".to_string()]).is_some());
        assert!(json_refusal(link, &["status".to_string()]).is_none());
        for name in ["body", "hook", "serve", "drain-one", "ssh", "quickstart"] {
            let why = json_refusal(command(name).expect(name), &[]).expect(name);
            assert!(why.contains("has no --json form:"), "{why}");
        }
        // The three that advertised --json and ignored it answer now.
        for name in ["retract", "pump"] {
            assert_eq!(command(name).expect(name).json, JsonClass::Answers);
        }
    }

    #[test]
    fn help_stands_in_command_position_only() {
        let send = command("send").expect("send");
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(wants_command_help(send, &args(&["--help"])));
        assert!(!wants_command_help(
            send,
            &args(&["tools", "--text", "--help"])
        ));
        let relay = command("relay").expect("relay");
        assert!(wants_command_help(relay, &args(&["status", "--help"])));
        assert!(!wants_command_help(
            relay,
            &args(&["confirm", "s1", "--help"])
        ));
        // The canonical spellings, in the positions the help teaches:
        // a fleet before accepts' verb, relay's nested verbs, and an
        // option before the verb.
        let accepts = command("accepts").expect("accepts");
        assert!(wants_command_help(
            accepts,
            &args(&["tools", "add-kind", "--help"])
        ));
        assert!(!wants_command_help(
            accepts,
            &args(&["tools", "add-kind", "sim", "--help"])
        ));
        for line in [
            &["quarantine", "list", "--help"][..],
            &["quarantine", "dismiss", "--help"][..],
            &["possibly", "dismiss", "--help"][..],
            &["--team", "tools", "status", "--help"][..],
        ] {
            assert!(wants_command_help(relay, &args(line)), "{line:?}");
        }
        for line in [
            &["quarantine", "dismiss", "q1", "--help"][..],
            &["possibly", "bogus", "--help"][..],
            // A value can't pose as a verb, and a verb an option took
            // isn't one either.
            &["--team", "status", "--help"][..],
            &["confirm", "status", "--help"][..],
        ] {
            assert!(!wants_command_help(relay, &args(line)), "{line:?}");
        }
    }

    #[test]
    fn an_argv_an_option_took_as_its_value_stays_that_value() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // The global scan shielded both of these; a raw search for
        // --argv in the handler gave the token back and lost the
        // registry beside it.
        let line = args(&["solo", "--accepts-from", "--argv", "--registry", "R"]);
        let (head, argv) = split_argv(&line);
        assert_eq!(head, &line[..]);
        assert!(argv.is_empty());
        assert_eq!(flag_value(head, "--registry").as_deref(), Some("R"));
        assert_eq!(flag_values(head, "--accepts-from"), ["--argv"]);
        let line = args(&["solo", "--registry", "--argv"]);
        let (head, argv) = split_argv(&line);
        assert_eq!(head, &line[..]);
        assert!(argv.is_empty());
        assert_eq!(flag_value(head, "--registry").as_deref(), Some("--argv"));
        // A real --argv still splits, and everything after it is the
        // deliverer's, its own --argv included.
        let line = args(&["--registry", "R", "--argv", "/bin/echo", "--argv", "fleet"]);
        let (head, argv) = split_argv(&line);
        assert_eq!(positional(head), Vec::<String>::new());
        assert_eq!(argv, ["/bin/echo", "--argv", "fleet"]);
    }
}
