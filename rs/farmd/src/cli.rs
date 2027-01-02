//! Bounded hand-rolled CLI: `quickstart`, `userguide`, `--help`, and
//! per-subcommand help, per repository convention. One command table
//! drives both platforms' usage and `adv` listing, the Windows
//! client-only refusals, the subcommand lists in usage errors, which
//! commands have help, and how each command answers the global
//! `--json`, because hand-written lists beside the parser are how the
//! help drifted from it in the first place.
//!
//! Environment variables follow the same rule about audiences.
//! `FARMD_UPDATE_CHECK_SECS` and `FARMD_WSLCONFIG` are named in the
//! help of the commands that read them, and the operator switches
//! `FARMD_SCOPED_GPU_DUTY` and `FARMD_GOVERNED_CONDOR_PROOF` are
//! documented in the guides. Every other `FARMD_*` name is an internal
//! seam — a scope, leaf, custody or spawn-risk channel between farmd
//! processes, values farmd injects into jobs, compile-time source
//! stamps, or a test seam such as `FARMD_SKIP_SLICE_APPLY` — and
//! setting one by hand is unsupported, which is why none of them
//! appears in help.

use crate::scheduler::{ReferenceScheduler, Scheduler};
use crate::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Who a command is for, which is what groups the top-level usage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Audience {
    Submit,
    Machine,
    Operators,
    Learn,
}

/// Where a command lives. The top level keeps the two first days —
/// submitting work and running a machine — beside the guides, and
/// `adv` carries the operator surface a person reaches for during an
/// incident rather than daily. Hidden is protocol and the `help`
/// spelling the usage line already teaches; protocol argv is a wire
/// format, so it doesn't move at all.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tier {
    Top,
    Adv,
    Hidden,
}

/// How a command answers `farmd --json <command> ...`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonClass {
    /// One JSON document on stdout, whether it always printed one or a
    /// text answer grew a document beside it. A failure is the one
    /// `farmd/error/v1` document, unless the command already printed
    /// its own document and carries the verdict in its exit code.
    Answers,
    /// No JSON form exists, for the stated reason. The flag refuses
    /// before the command does anything, so a script can try it and
    /// read the answer instead of guessing.
    Refuses(&'static str),
    /// The command answers, but the named subcommands don't: a minted
    /// token is a secret shown once, and a browser wizard isn't an
    /// answer. Each pair is the subcommand and its reason.
    RefusesSome(&'static [(&'static str, &'static str)]),
}

/// One row of the command table.
struct Command {
    name: &'static str,
    audience: Audience,
    linux: &'static str,
    /// `None` is what makes a command client-only on Windows, so the
    /// usage a Windows user reads and the refusal they meet can't name
    /// different sets.
    windows: Option<&'static str>,
    subcommands: &'static [&'static str],
    /// Spellings the parser accepts beside the subcommands, in the
    /// table so help works after them and nobody has to discover them
    /// by reading a match arm.
    subcommand_aliases: &'static [&'static str],
    /// Subcommands other programs start. Their help stays whole,
    /// since an operator installs them, but they don't appear in the
    /// `adv` row and they refuse that spelling.
    protocol_subcommands: &'static [&'static str],
    tier: Tier,
    json: JsonClass,
}

const fn row(
    name: &'static str,
    audience: Audience,
    linux: &'static str,
    windows: Option<&'static str>,
    subcommands: &'static [&'static str],
    tier: Tier,
    json: JsonClass,
) -> Command {
    Command {
        name,
        audience,
        linux,
        windows,
        subcommands,
        subcommand_aliases: &[],
        protocol_subcommands: &[],
        tier,
        json,
    }
}

const fn aliased(mut c: Command, aliases: &'static [&'static str]) -> Command {
    c.subcommand_aliases = aliases;
    c
}

const fn with_protocol(mut c: Command, protocol: &'static [&'static str]) -> Command {
    c.protocol_subcommands = protocol;
    c
}

const DOCUMENT: JsonClass = JsonClass::Refuses("it's a document, and prose is the answer");
const DAEMON: JsonClass =
    JsonClass::Refuses("it runs until it's stopped, so there's no one answer to print");

/// Every command the dispatch runs, in the order the usage has always
/// listed them. The renderer groups the top level by audience and
/// keeps this order inside each group and inside `adv`, so tiering a
/// command doesn't also shuffle it past its neighbours. `health` and
/// `htcondor` carry a verdict or a retry bit in their exit code and the rest mostly don't, which used
/// to put them in a dispatch of their own; the dispatch returns a code
/// for everybody now, and there's one match to keep beside this table.
const COMMANDS: &[Command] = &[
    row("quickstart", Audience::Learn, "install and run the local demo, limits first", Some("the demo and the Windows client, limits first"), &[], Tier::Top, DOCUMENT),
    row("userguide", Audience::Learn, "detailed rules, defaults, limits, and non-claims", Some("detailed rules, defaults, limits, and non-claims"), &[], Tier::Top, DOCUMENT),
    row("token", Audience::Operators, "mint|mint-pairing|approve|list|revoke|bind-worker-view tokens (hash stored, shown once)", None, &["mint", "mint-pairing", "approve", "list", "revoke", "bind-worker-view"], Tier::Adv, JsonClass::RefusesSome(&[("mint", "a minted token is a secret shown once in plain form, and it doesn't acquire a second machine-readable copy of itself here")])),
    row("image", Audience::Operators, "add|list|remove|trusted|public|private: container images the server hands out", None, &["add", "list", "remove", "trusted", "public", "private"], Tier::Adv, JsonClass::Answers),
    row("identity", Audience::Operators, "print the server public key clients pin (--server-key)", None, &[], Tier::Adv, JsonClass::Answers),
    row("serve", Audience::Operators, "queue server on numeric loopback or unix:/abs/path (+ --http-listen)", None, &[], Tier::Adv, DAEMON),
    row("worker", Audience::Operators, "pull worker from a strict JSON config", None, &[], Tier::Adv, DAEMON),
    row("doctor", Audience::Machine, "runtime discovery: version, rootless, storage, pinned image, gaps", None, &[], Tier::Top, JsonClass::Answers),
    row("submit", Audience::Submit, "submit a whole run (optional git bundle at an exact commit)", Some("submit a whole run (optional git bundle at an exact commit)"), &[], Tier::Top, JsonClass::Answers),
    row("status", Audience::Submit, "one job plus why it waits; also graph, queue health, local status", Some("one job plus why it waits; also queue health and local status"), &[], Tier::Top, JsonClass::Answers),
    row("queue", Audience::Submit, "all visible jobs and workers (reasons always included)", Some("all visible jobs and workers (reasons always included)"), &[], Tier::Top, JsonClass::Answers),
    row("memory-loss", Audience::Submit, "terminal resource receipts and memory-limit losses", Some("terminal resource receipts and memory-limit losses"), &[], Tier::Top, JsonClass::Answers),
    row("fleet", Audience::Operators, "farm load and jobs, admin (now|summary|machines|load|jobs)", None, &["now", "summary", "machines", "load", "jobs"], Tier::Adv, JsonClass::Answers),
    row("cancel", Audience::Submit, "cancel a queued job or tombstone a running one", Some("cancel a queued job or tombstone a running one"), &[], Tier::Top, JsonClass::Answers),
    row("hold", Audience::Submit, "hold a queued job", Some("hold a queued job"), &[], Tier::Top, JsonClass::Answers),
    row("release", Audience::Submit, "return a held job to the queue (keygen|sign for offline updates)", Some("return a held job to the queue"), &["keygen", "sign"], Tier::Top, JsonClass::Answers),
    row("reorder", Audience::Submit, "set a queued or held job's priority", Some("set a queued or held job's priority"), &[], Tier::Top, JsonClass::Answers),
    row("wait", Audience::Submit, "poll until terminal (exit 0 only on succeeded)", Some("poll until terminal (exit 0 only on succeeded)"), &[], Tier::Top, JsonClass::Answers),
    row("collect", Audience::Submit, "write job.json, the log, and hashed artifacts to a directory", Some("write job.json, the log, and hashed artifacts to a directory"), &[], Tier::Top, JsonClass::Answers),
    row("ping", Audience::Submit, "connectivity and identity for any role (claims nothing)", Some("connectivity and identity for any role (claims nothing)"), &[], Tier::Adv, JsonClass::Answers),
    row("health", Audience::Machine, "bounded read-only health JSON for a tray poll (exit 0/2/3)", Some("bounded read-only health JSON for a tray poll (exit 0/2/3)"), &[], Tier::Top, JsonClass::Answers),
    row("dashboard", Audience::Machine, "local dark-theme web dashboard and Full/Light/Pause controls", Some("local web dashboard with Full/Light/Pause controls"), &[], Tier::Top, JsonClass::Refuses("it serves a page until it's stopped, and health is the bounded JSON read of the state it shows")),
    row("tray", Audience::Machine, "run the tray; --once/--dump-menu/--invoke/--stream inspect or drive it", Some("run the tray; --once/--dump-menu/--invoke/--stream inspect or drive it"), &[], Tier::Adv, JsonClass::Refuses("the tray runs until it's stopped, and its --once and --stream forms already print their own JSON without the flag")),
    row("machine-service", Audience::Machine, "run the machine-wide client bridge service (for --scope machine)", Some("run the machine-wide client bridge service (for --scope machine)"), &[], Tier::Top, DAEMON),
    aliased(row("mode", Audience::Machine, "switch farm mode: full [--now] | light | pause [1h|4h|forever] | drain | resume", Some("switch farm mode: full [--now] | light | pause [1h|4h|forever] | drain | resume"), &["full", "light", "pause", "drain", "resume"], Tier::Top, JsonClass::Answers), &["paused", "pause-1h", "pause-4h"]),
    row("config", Audience::Machine, "get|set presence, per-mode CPU/RAM/GPU caps, and .wslconfig limits", Some("get|set presence, per-mode CPU/RAM/GPU caps, and .wslconfig limits"), &["get", "set"], Tier::Top, JsonClass::Answers),
    row("install", Audience::Machine, "plan|apply|status|gui [--scope user|machine] [--code-file FILE] [--request FILE|-]", Some("plan|apply|status|gui [--scope user|machine] [--code-file FILE] [--request FILE|-]"), &["plan", "apply", "status", "gui"], Tier::Top, JsonClass::RefusesSome(&[("gui", "the browser wizard serves a page until it's done, and install plan, apply, and status already print JSON")])),
    row("uninstall", Audience::Machine, "stop the tray/service and remove installed farmd files, config, and autostart", Some("stop the tray/service and remove installed farmd files, config, and autostart"), &[], Tier::Top, JsonClass::Answers),
    row("governor", Audience::Operators, "probe|status for a governed worker config", None, &["probe", "status"], Tier::Adv, JsonClass::Answers),
    row("storage", Audience::Operators, "audit: bounded read-only present bytes by tier (no mount)", None, &["audit"], Tier::Adv, JsonClass::Answers),
    row("accept-cache", Audience::Operators, "prove a custody journal against its slot and destination", None, &[], Tier::Adv, JsonClass::Answers),
    with_protocol(row("htcondor", Audience::Operators, "attrs|pool-templates|pool-check; the rest is protocol, see help", None, &["wrapper", "attrs", "pool-templates", "capacity-ad", "launcher", "launch", "pool-check"], Tier::Adv, JsonClass::Refuses("its surface is class advertisements, pool templates, and a wrapper and launcher that other programs start, and pool-check already prints JSON without the flag")), &["wrapper", "capacity-ad", "launcher", "launch"]),
    row("unit-templates", Audience::Operators, "print-only systemd user units (server, tunnel, worker)", None, &[], Tier::Adv, JsonClass::Refuses("it prints systemd units, which are another system's documents")),
    row("adv", Audience::Learn, "server and worker daemons, tokens, governor, HTCondor, storage; shortest unambiguous prefix works", Some("tray and ping; the farm's operator commands aren't in this client"), &[], Tier::Top, JsonClass::Refuses("it's a listing, and prose is the answer; the commands under it answer --json as they always did")),
    row("--version", Audience::Learn, "version, and the source commit when the build named one", Some("version, and the source commit when the build named one"), &[], Tier::Top, JsonClass::Answers),
    // Not usage rows: the Usage line already teaches `help`, and the
    // helpers are things other programs start, with argv for a wire
    // format that doesn't change here at all.
    row("help", Audience::Learn, "print a command's help", Some("print a command's help"), &[], Tier::Hidden, DOCUMENT),
    row("__cgroup-hook", Audience::Operators, "hidden cgroup delegation hook", None, &[], Tier::Hidden, JsonClass::Refuses("it's a hidden helper whose arguments belong to whoever spawned it")),
    row("__exec", Audience::Operators, "hidden executor helper", None, &[], Tier::Hidden, JsonClass::Refuses("it's a hidden helper whose arguments belong to whoever spawned it")),
];

/// The table row for a name the dispatch accepts. `version` is the one
/// alias, spelled beside `--version` since the first CLI; `--help` and
/// `-h` aren't commands, and the help position judges them before any
/// lookup needs them.
fn command(name: &str) -> Option<&'static Command> {
    let name = if name == "version" { "--version" } else { name };
    COMMANDS.iter().find(|c| c.name == name)
}

/// A command's subcommands as a usage error lists them, so an error
/// can't name three verbs where the parser runs five.
fn subcommand_list(name: &str) -> String {
    command(name)
        .map(|c| c.subcommands.join("|"))
        .unwrap_or_default()
}

/// Why `--json` refuses this call, when it does. The check reads the
/// command and, where only some subcommands refuse, the first argument
/// in subcommand position; nothing has run yet, so a refused mint
/// mints nothing and a refused daemon binds nothing.
fn json_refusal(cmd: &Command, rest: &[String]) -> Option<String> {
    match cmd.json {
        JsonClass::Answers => None,
        JsonClass::Refuses(why) => Some(json_unsupported(cmd.name, why)),
        JsonClass::RefusesSome(some) => {
            let sub = rest.first().map(|s| s.as_str())?;
            some.iter()
                .find(|(name, _)| *name == sub)
                .map(|(name, why)| json_unsupported(&format!("{} {name}", cmd.name), why))
        }
    }
}

const HELP_AND_JSON: &str = "\
--json before the command makes a failure one farmd/error/v1 document on
stdout, with the message still on stderr and the exit code unchanged;
commands that already print JSON don't change, and documents, daemons,
and a few others refuse the flag by name before doing anything.
--help works in command position only -- farmd --help, farmd <command>
--help, farmd help <command> -- so a --help later in the line belongs to
the command, as an option's value or an unknown option.
";

/// One command row. The rows have always started their summary in
/// the same column, with two spaces after a name too long for it, and
/// the `adv` listing uses the same shape so a script reading
/// two-space rows reads both listings the same way.
fn command_row(name: &str, summary: &str) -> String {
    let name = if name.len() >= 13 {
        format!("{name}  ")
    } else {
        format!("{name:<13}")
    };
    format!("  {name}{summary}\n")
}

/// The usage for one platform, rendered from the table. Both render
/// everywhere, because a Windows row nobody can test on Linux is a row
/// that drifts again; only the preamble and the footer prose stay per
/// platform, since the two builds have different things to explain.
/// Group headings stand at the margin, apart from the two-space command
/// rows a script may already be reading, and a group with no top-level
/// commands on this platform doesn't print a heading over nothing,
/// which is what happens to the operators' group now that `adv`
/// carries it.
fn usage_for(windows: bool) -> String {
    let mut out = String::from(if windows {
        "\
farmd -- trusted-machine pull-worker job farm, Windows client

This is an experimental trusted-machine prototype; the user guide says
what's proven and what isn't. This is the tray, dashboard, installer,
and job client for a farm that runs on Linux. There's no Windows worker
and no Windows server, and no HTCondor backend either, so this machine
runs no jobs and holds no queue. The client connects directly over HTTPS
using a one-time farmd1_ connection code from your farm portal (pinned
Ed25519 server key + private bearer token), or over numeric loopback TCP
through an SSH forward as an advanced option. Jobs name a
worker-configured profile, never a command, and Linux workers decide
admission.

Usage: farmd [--json] <command> [options]  (farmd help <command> for details)
"
    } else {
        "\
farmd -- trusted-machine pull-worker job farm

This is an experimental trusted-machine prototype; the user guide says
what's proven and what isn't. Whole runs spread over workers that only
dial out. Each worker decides admission from its config, veto file,
current accounting, and, for governed profiles, foreground presence.
Jobs name a worker-configured profile, never a command. The reference
server listens on numeric loopback or a Unix socket, and can optionally
serve an authenticated HTTPS API bridge (--http-listen behind a TLS
reverse proxy, pinned Ed25519 key + bearer token, with one-time farmd1_
connection codes). HTCondor is the wide-area-shaped backend
(HTCONDOR.md). Host or pinned-container profiles.

Usage: farmd [--json] <command> [options]  (farmd help <command> for details)
"
    });
    for (audience, heading) in [
        (Audience::Submit, "Submit work"),
        (Audience::Machine, "Run a machine"),
        (Audience::Operators, "Operate a farm"),
        (Audience::Learn, "Learn more"),
    ] {
        let rows: Vec<(&Command, &str)> = COMMANDS
            .iter()
            .filter(|c| c.audience == audience && c.tier == Tier::Top)
            .filter_map(|c| {
                if windows {
                    c.windows.map(|s| (c, s))
                } else {
                    Some((c, c.linux))
                }
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{heading}\n"));
        for (c, summary) in rows {
            out.push_str(&command_row(c.name, summary));
        }
    }
    out.push('\n');
    out.push_str(HELP_AND_JSON);
    if windows {
        // The Windows build is a client, so its usage lists a client
        // above. Listing the farm's own commands as rows and letting
        // each one refuse would read as a farm with some commands
        // broken; naming them here, from the same rows that refuse,
        // says what this build hasn't got. Their help still works,
        // since documentation about the Linux farm is worth having on
        // the machine that watches it.
        let absent: Vec<&str> = COMMANDS
            .iter()
            .filter(|c| c.tier != Tier::Hidden && c.windows.is_none())
            .map(|c| c.name)
            .collect();
        out.push_str(&format!(
            "\nThe farm's own commands refuse by name as windows-client-only:\n{}.\n\
             Their help still works, with that refusal first, because it\n\
             documents the farm this client watches.\n\n",
            absent.join(", ")
        ));
        out.push_str("\
Client options on ping/submit/status/queue/cancel/hold/release/reorder/wait/collect/health/dashboard/tray:
  --server ADDR       https://host/farm-api/v1 (direct HTTPS) or numeric
                      loopback TCP (default 127.0.0.1:7411, e.g. SSH forward)
  --token-file FILE   token file whose DACL lets nobody beyond its
                      owner, SYSTEM, and Administrators read it
                      (required, never argv)
  --server-key HEX    pinned server public key (required; farmd adv identity
                      on the Linux server prints it)
health, dashboard, and tray also take --client-config FILE instead,
which is the client.json the installer writes.
");
    } else {
        out.push('\n');
        out.push_str("\
Client options on submit/status/queue/cancel/hold/release/reorder/wait/collect/health/dashboard/tray: either
  --backend-config FILE  HTCondor coordinator config (see farmd adv htcondor --help)
or the reference server's (ping and worker take these only):
  --server ADDR       https://host/farm-api/v1, numeric loopback (default
                      127.0.0.1:7411), or unix:/abs/path
  --token-file FILE   mode-600 token file (required, never argv; keep it in
                      ~/.local/state/farmd/credentials/, mode 700)
  --server-key HEX    pinned server public key (required; farmd adv identity)
");
    }
    out
}

/// This build's usage.
fn usage() -> String {
    usage_for(cfg!(windows))
}

/// The commands `adv` carries, in table order, which is also the
/// listing order and the order an ambiguous prefix lists them in.
fn adv_commands() -> Vec<&'static Command> {
    COMMANDS.iter().filter(|c| c.tier == Tier::Adv).collect()
}

/// The `adv` listing for one platform, rendered from the same rows as
/// the usage. A Windows client runs two of these commands, and the
/// rest are named as absent beneath them rather than listed as rows
/// that refuse, exactly as the usage has it.
fn adv_listing_for(windows: bool) -> String {
    let mut out = String::from(
        "\
farmd adv -- the operator commands, and the ones you reach for rarely

Usage: farmd [--json] adv <command> [options]  (farmd help adv <command> for details)

",
    );
    for c in adv_commands() {
        let summary = if windows { c.windows } else { Some(c.linux) };
        if let Some(summary) = summary {
            out.push_str(&command_row(c.name, summary));
        }
    }
    if windows {
        let absent: Vec<&str> = adv_commands()
            .iter()
            .filter(|c| c.windows.is_none())
            .map(|c| c.name)
            .collect();
        out.push_str(&format!(
            "\nThe farm's own operator commands refuse by name as windows-client-only:\n{}.\n\
             Their help still works, with that refusal first, because it\n\
             documents the farm this client watches.\n",
            absent.join(", ")
        ));
    }
    out.push_str(
        "
The shortest unambiguous prefix works inside adv and nowhere else --
farmd adv tok is token, while an ambiguous prefix lists its
candidates rather than guessing, and an exact name always wins.
Prefixes are a typing aid, so scripts, units and skills always spell
commands in full. Every command here also keeps its old top-level
spelling as a hidden alias for this cycle, because rendered units,
the portal, installers and other programs name binaries they didn't
upgrade; the old spelling prints nothing extra on stdout, and a note
on stderr appears only when stderr is a terminal. Protocol isn't
here at all: the HTCondor wrapper, launcher, launch client and cron
capacity ad are started by other programs, so their argv hasn't
moved, and htcondor's help documents them for the operator who
installs them.
",
    );
    out
}

/// This build's `adv` listing.
fn adv_listing() -> String {
    adv_listing_for(cfg!(windows))
}

/// Resolve one token against names at its own level: an exact name
/// always wins, a unique prefix works, and an ambiguous one lists
/// its candidates in listing order rather than guessing. Farmd's
/// `adv` names happen to hold no exact-prefix sibling today, and the
/// rule is written once here so tomorrow's command doesn't need its
/// own.
fn resolve_prefix<'a>(token: &str, names: &[&'a str]) -> Result<&'a str, String> {
    if let Some(name) = names.iter().find(|n| **n == token) {
        return Ok(name);
    }
    let hits: Vec<&str> = if token.is_empty() {
        Vec::new()
    } else {
        names
            .iter()
            .copied()
            .filter(|n| n.starts_with(token))
            .collect()
    };
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "unknown adv command '{token}' in 'adv' (run 'farmd adv' to list its commands)"
        )),
        many => Err(format!(
            "ambiguous adv prefix '{token}' in 'adv': {}",
            many.join(", ")
        )),
    }
}

fn resolve_adv_command(token: &str) -> Result<&'static Command, String> {
    let names: Vec<&str> = adv_commands().iter().map(|c| c.name).collect();
    let name = resolve_prefix(token, &names)?;
    Ok(command(name).expect("an adv name is a table row"))
}

/// The deprecation note for an old top-level spelling, when it earns
/// one. It goes to stderr and only when stderr is a terminal, since
/// callers that capture both streams would break on a note they never
/// asked for, and stdout stays byte-identical either way. Protocol
/// subcommands earn none, because their spelling hasn't moved, and
/// neither does a command this build hasn't got.
fn alias_note(cmd: &Command, rest: &[String]) -> Option<String> {
    if cmd.tier != Tier::Adv {
        return None;
    }
    if cfg!(windows) && cmd.windows.is_none() {
        return None;
    }
    if rest
        .first()
        .is_some_and(|sub| cmd.protocol_subcommands.contains(&sub.as_str()))
    {
        return None;
    }
    Some(format!(
        "farmd: note: 'farmd {0}' is now 'farmd adv {0}'; the old spelling still works",
        cmd.name
    ))
}

/// The note that actually prints, which is the note only where a
/// person is watching. Kept apart from the terminal check so a test
/// can hold both halves without a pseudo-terminal.
fn note_to_print(note: Option<&str>, stderr_is_terminal: bool) -> Option<&str> {
    note.filter(|_| stderr_is_terminal)
}

/// One resolved invocation: the arguments the dispatch runs, whether
/// they arrived through `adv`, and the command an alias note may name.
struct Invocation {
    args: Vec<String>,
    via_adv: bool,
    alias: Option<&'static Command>,
}

/// Canonicalise `adv <command>` and `help adv <command>` to the
/// command the dispatch already owns, reading the command word and
/// never the tail. That's what makes the alias guarantee trivially
/// true: one parser keeps every subcommand, option value, document
/// and exit code exactly where it was, and a value that happens to be
/// the word `adv` is never looked at. The hidden helpers aren't
/// scanned either, since their arguments belong to whoever spawned
/// them, and neither is help under `--json`, where the document
/// refusal is the more useful answer.
fn resolve_invocation(args: Vec<String>, json: bool) -> Result<Invocation, String> {
    let plain = |args: Vec<String>| Invocation {
        args,
        via_adv: false,
        alias: None,
    };
    let Some(first) = args.first().map(|s| s.as_str()) else {
        return Ok(plain(args));
    };
    if matches!(first, "__cgroup-hook" | "__exec") {
        return Ok(plain(args));
    }
    if matches!(first, "--help" | "-h" | "help") {
        if json || args.get(1).map(|s| s.as_str()) != Some("adv") {
            return Ok(plain(args));
        }
        let Some(token) = args.get(2) else {
            // Bare `help adv` stays as typed, and the help branch
            // answers it with the listing.
            return Ok(plain(args));
        };
        let row = resolve_adv_command(token)?;
        let mut out = vec![args[0].clone(), row.name.to_string()];
        out.extend(args[3..].iter().cloned());
        return Ok(plain(out));
    }
    if first != "adv" {
        let alias = command(first).filter(|c| c.tier == Tier::Adv);
        return Ok(Invocation {
            args,
            via_adv: false,
            alias,
        });
    }
    let Some(token) = args.get(1) else {
        return Ok(plain(args));
    };
    if matches!(token.as_str(), "--help" | "-h") {
        // A help flag answers where it stands, whatever follows it.
        return Ok(plain(vec!["adv".to_string(), token.clone()]));
    }
    if token.starts_with('-') {
        return Err(if token == "--json" {
            "unexpected '--json' inside 'adv'; --json goes before 'adv'".to_string()
        } else {
            format!(
                "unexpected '{token}' inside 'adv'; options belong to the command, as in 'farmd adv token {token} ...'"
            )
        });
    }
    let row = resolve_adv_command(token)?;
    let mut out = vec![row.name.to_string()];
    out.extend(args[2..].iter().cloned());
    Ok(Invocation {
        args: out,
        via_adv: true,
        alias: None,
    })
}

/// The arguments a re-exec should carry, once the command word has
/// resolved. A governed worker re-executes into its scope and a
/// self-update replays argv into a newer binary, and neither may
/// carry what was typed: a prefix may not be unique tomorrow, an old
/// alias may have retired, and the canonical bare name this dispatch
/// runs would earn the alias note all over again in the new process.
/// A moved command therefore replays in its full `adv` form, while
/// protocol, which hasn't moved, replays exactly as it arrived.
static REPLAY_ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

fn replay_form(args: &[String], json: bool) -> Vec<String> {
    let mut out: Vec<String> = if json {
        vec!["--json".to_string()]
    } else {
        Vec::new()
    };
    let moved = args
        .first()
        .and_then(|name| command(name))
        .filter(|c| c.tier == Tier::Adv)
        .filter(|c| {
            !args
                .get(1)
                .is_some_and(|sub| c.protocol_subcommands.contains(&sub.as_str()))
        });
    if moved.is_some() {
        out.push("adv".to_string());
    }
    out.extend(args.iter().cloned());
    out
}

#[cfg(not(windows))]
pub(crate) fn replay_args() -> Option<Vec<String>> {
    REPLAY_ARGS.get().cloned()
}

/// An unknown top-level command, in one line. The whole usage used to
/// ride inside this error, which made the `--json` document enormous
/// exactly where a caller wanted a name and a pointer.
fn unknown_command(cmd: &str) -> String {
    format!("unknown command {cmd} (see farmd --help; operator commands are under farmd adv)")
}

/// An executable file of this name on `PATH` (an empty entry is the
/// current directory, as exec would have it). Doctor is the one
/// caller, and doctor isn't built for the client.
#[cfg(not(windows))]
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| {
        std::fs::metadata(d.join(name))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Whether the Windows client doesn't carry a command, hidden
/// helpers included: a table row with no Windows summary. The refusal,
/// the note that stands in front of their help, and the usage's list of
/// absent commands all read that one row, so a command can't refuse in
/// one place and read as available in another. It compiles under
/// `test` as well, which is what lets the Linux suite pin the refusal's
/// wording and both platforms' rows.
#[cfg(any(windows, test))]
fn client_only(cmd: &str) -> bool {
    command(cmd).is_some_and(|c| c.windows.is_none())
}

/// The one refusal for a command this build hasn't got. It names the
/// command and then the scope, under the prefix the installer uses
/// for a `backend_config` or a `worker_config`, so a reader who
/// meets one of them recognises the others.
#[cfg(any(windows, test))]
fn windows_client_only(cmd: &str) -> String {
    format!(
        "windows-client-only: farmd {cmd} isn't part of the Windows client, \
         which is the tray, dashboard, installer, and job client for a Linux \
         farm; there's no Windows worker, server, or HTCondor backend"
    )
}

/// Print one command's help. Help stays reachable on Windows for the
/// commands that refuse, since it's documentation about the farm
/// this client watches and somebody setting up an SSH forward needs
/// to read what `serve` prints. The refusal goes first, though, so
/// nobody follows a Linux runbook on Windows for a page before
/// finding out.
fn print_help(cmd: &str, text: &str) {
    #[cfg(windows)]
    if client_only(cmd) {
        println!(
            "{}\n\nWhat follows documents the Linux farm, not this build.\n",
            windows_client_only(cmd)
        );
    }
    #[cfg(not(windows))]
    let _ = cmd;
    print!("{text}");
}

/// Every command's help text, as a list rather than match arms, so a
/// test can walk the keys and hold them against the table. Six commands
/// carry a reading per platform, since what a Windows client can do
/// with a socket, a unit, or an output name isn't what Linux does.
const HELP: &[(&str, &str)] = &[
        ("token", "farmd token bind-worker-view --state DIR --id CLIENT --worker WORKER\n  Give an existing dashboard client access to the running jobs on one\n  registered worker. Example: farmd token bind-worker-view --state state --id desktop --worker w1\nfarmd token mint --state DIR --id ID --role submitter|worker|client|admin\nfarmd token mint-pairing --state DIR --id ID --role ROLE [--ttl-secs 900]\n    [--waiting]\nfarmd token approve --state DIR --id ID\n  With --waiting the computer may register, but gets no job, image or file\n  until you approve it. Look at who registered it before you do.\n  Mint-pairing prints one JSON single-use pairing token with its expiry;\n  the installer redeems it once for a long-lived credential.\nfarmd token list --state DIR\nfarmd token revoke --state DIR --id ID [--waiting]\n  With --waiting it refuses only a computer that waits for approval; one of\n  the same ID that already works stays.\n  Mint prints a 256-bit token once; only its SHA-256 is stored under\n  DIR/tokens/, and an existing ID refuses as token-exists. Never redirect\n  a mint straight at a token file: the shell truncates that file before\n  farmd can refuse, and the token cannot be recovered from its hash.\n  Refuse an existing destination, mint to a fresh temporary file in the\n  same directory, and move it into place only on success (replace DIR):\n    (set -eu; f=\"$HOME/.local/state/farmd/credentials/w1.token\"; [ ! -e \"$f\" ]; [ ! -L \"$f\" ]\n     install -d -m 700 \"$(dirname \"$f\")\"; tmp=$(mktemp \"$f.tmp.XXXXXX\")\n     if farmd token mint --state DIR --id w1 --role worker >\"$tmp\"\n     then chmod 600 \"$tmp\" && mv \"$tmp\" \"$f\"\n     else rm -f \"$tmp\"; exit 1; fi)\n  Credentials are state, not configuration: tokens belong in\n  ~/.local/state/farmd/credentials/ (directory 700, files 600), never\n  ~/.config, which home directory sync is built to carry; the non-secret\n  worker config stays there. .local/state is a convention, not a\n  guarantee: before minting, verify the credentials directory and the\n  server state (identity included) are local and excluded from home\n  directory sync, shared filesystems, and unchosen archives. Farmd\n  cannot detect sync. A token that has been synced or archived is\n  revoked and re-minted, never just moved. Tokens do not expire.\n  Revoke refuses new requests at once; it does not\n  stop a running attempt. A lost token file means drain, revoke, mint a\n  new token, and restart the client with the new file.\n"),
        ("image", "farmd image add --state DIR --archive FILE --unpacked-bytes N\n  Put a container image where workers can download it. Prepare it with:\n    podman tag IMAGE localhost/farm-image:TAG\n    podman save --format oci-archive -o FILE localhost/farm-image:TAG\n    podman image inspect --format '{{.Size}}' IMAGE   (this is N)\n  Prints the name a job uses as its image. Only registered workers of\n  trusted owners may download images or receive jobs that use them.\nfarmd image list --state DIR\nfarmd image remove --state DIR --digest HEX\nfarmd image trusted --state DIR [--owner LABEL --set NAME,NAME]\n  List current approvals or replace one approved owner's whole set of\n  registered workers. Use a private owner label and --set '' to revoke.\n  A new credential needs new approval. Only the server operator can do this.\nfarmd image public --state DIR --digest HEX\nfarmd image private --state DIR --digest HEX\n  Let every registered worker have this one image, or take that back. Check\n  first that it holds no weights, tokens or private files: a worker keeps\n  what it has downloaded.\n"),
        ("identity", "farmd identity --state DIR\n  Prints the server Ed25519 public key (64 hex), creating the mode-600\n  private identity in DIR on first use. Pin it on every client:\n  --server-key HEX. Clients verify a fresh nonce signature before\n  sending any token. Verify DIR is local and excluded from home\n  directory sync, shared filesystems, and unchosen archives.\n"),
        ("release", "farmd release --job ID [farm connection options]\n  Return the manually held job with ID from farmd queue to admission.\n  Example: farmd release --job job-000042 --backend-config farm.json\n\nfarmd release keygen --out FILE\nfarmd release sign --key FILE --dir DIR --version X.Y.Z [--platform-file PLAT=FILE]...\n  Offline Ed25519 release signing (separate from the live server's transport\n  identity.key). keygen writes a mode-600 private key to FILE and prints its\n  64-hex public key for pinning in client/worker release_keys and portal\n  --release-key. sign hashes each release binary in DIR and writes a pre-signed\n  DIR/releases.json; farmd serve never signs releases itself.\n"),
        ("serve", "farmd serve --state DIR [--listen 127.0.0.1:7411] [--lease-ms 15000]\n            [--protected-after-ms 1800000] [--log-cap-bytes 8388608]\n            [--artifact-cap-bytes 67108864] [--connection-deadline-ms 30000]\n            [--worker-stale-ms 60000] [--class-credit ci=7200000]...\n            [--max-queued-jobs 1000] [--max-active-per-submitter 500]\n            [--max-state-bytes 68719476736] [--retain-terminal-jobs 1000]\n            [--hold-uncollected-ms 86400000] [--keep-ended-ms 21600000]\n            [--attempt-grace-ms 3600000] [--releases-dir DIR]\n  Numeric loopback or unix:/abs/path only: anything else refuses by\n  name. Port 0 picks a free port. Prints one JSON line {\"listening\":...,\"state\":...,\"server_key\":...}. Class credits\n  (ms subtracted from submission time) default ci 7200000, benchmark 3600000,\n  batch 600000, backfill 0, soak 0; aged protection is decided before credits.\n  --releases-dir DIR publishes signed client/worker binaries from DIR over the\n  authenticated releases API (Linux farmd + Windows farmd.exe) for self-update.\n"),
        ("worker", "farmd worker --config FILE --server ADDR --server-key HEX --token-file FILE\n  farmd worker --config FILE --show-report\n  --show-report prints what this worker tells the farm about itself (version,\n  last update check, whether the release key, Podman and WSL are present) and\n  the steps for anything missing, then exits.\n  Strict JSON config: state_dir, slots, cpus, memory_bytes, disk_bytes,\n  labels [], veto_file null, allowed_submitters [], poll_ms 500, renew_ms 5000, setup_timeout_secs 600, bundle_cache_bytes 0 (off; opt-in pull-worker\n  bundle-cache quota in bytes, at most disk_bytes),\n  profiles {name: {argv: [...{checkout} {work} {job_id}...], classes: [...],\n  executor {kind host|podman|docker|oci-runner, image name@sha256:<64hex>,\n  binary, pids 512, storage_root, devices [], identity null, capabilities [],
  build_mount false, empty_mounts [], writable_rootfs false, seccomp runtime-default, unmask_proc false, systempaths_unconfined false, delegated_cgroup false, limits cgroup}, network none|egress|host, cpuset false}}.\n  devices is default-empty explicit grants, today only\n  [{\"path\": \"/dev/kvm\", \"access\": \"rw\"}] on ungoverned rootless\n  podman at network none; no privileged or group field\n  exists, and host/docker/oci-runner, egress/host,\n  governed, HTCondor, and CONTAINER_HOST refuse by name (the\n  snapshot withholds the label under a service, so no attempt is\n  burned), and a device grant requires non-empty\n  allowed_submitters. The\n  dev-kvm label is generated by a host probe that opens the device,\n  never typed. identity {size 65536, uid, gid} maps subordinate IDs only\n  (--uidmap=0:1:size; the worker isn't mapped) and starts at uid:gid,\n  governed rootless podman at network none for named trusted\n  submitters only, with the ranges and the worker's TMPDIR ancestry\n  probed before admission and again per attempt (a mode-700\n  ancestor refuses as identity-tmpdir-ancestry, could-not-run\n  rather than a crun exit; plain profiles aren't probed);\n  capabilities names CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL,\n  SETGID, or SETUID beside cap-drop ALL for root setup,\n  writable_rootfs names --read-only=false (the overlay is outside the disk\n  declaration), and build_mount gives /build a fresh kernel tmpfs\n  capped below the payload memory by a heap-and-init reserve (a\n  third of the payload, at least 134217728 bytes;\n  rw,nosuid,nodev,mode=1777, no noexec), so a full tree is a\n  clean ENOSPC rather than an OOM that takes init, and a payload\n  leaving under 33554432 bytes of build refuses as\n  build-mount-memory-under-reserve in admission and plan. The bytes\n  spend declared memory rather than disk, since the FUSE /work\n  records permissions without enforcing them, and no size or reserve\n  field exists in config. A builder\n  dropped from root keeps granted capabilities in its bounding set\n  (no SETPCAP), with empty effective and permitted sets.\n  Host/docker/oci-runner, egress/host, ungoverned, devices, HTCondor,\n  and CONTAINER_HOST refuse an identity by name. empty_mounts is\n  default-empty, today only [\"/test\"] from a closed in-code\n  allowlist: a fresh writable tmpfs per attempt on podman at any\n  network, governed or not\n  (--tmpfs=/test:rw,nosuid,nodev,mode=1777,size=<payload memory/2>,\n  no noexec), with no source, options, or size in config; the bytes\n  spend declared memory, not declared disk, and host/docker/oci-runner\n  and HTCondor refuse one by name. See farmd userguide.\n  CPU: quota+thread-cap env (OMP/RAYON/TOKIO/MAKEFLAGS etc at\n  ceil(millicores/1000)); nproc may report the host unless the profile\n  sets cpuset true (container or governed host only). Containers:\n  the profile network (none by default), no runtime socket, two host bind\n  mounts by default (/work rw, /checkout ro), a read-only root by default, a bounded tmpfs /tmp,\n  declared CPU/memory (8 MiB floor), and ungoverned no hard disk quota.\n  Settled containers.conf can't undo a podman profile's namespaces,\n  limits, mounts, or environment: farmd names private namespaces,\n  cgroups, privileged and the host environment off, and the\n  read-only root in both shapes on argv, while its pin clears the\n  settled mounts, devices, volumes, and environment lists. Seccomp stays the operator's settled default unless a trusted network-none podman profile names seccomp unconfined (#3113; devices, service, HTCondor and egress refuse). unmask_proc adds only --security-opt unmask=/proc/* on those same terms, so a nested namespace can mount fresh proc. systempaths_unconfined adds only --security-opt systempaths=unconfined on those terms, identity refusing beside it, so fresh sysfs mounts; masked proc paths become readable to trusted code. delegated_cgroup is governed-only and requires unconfined seccomp and systempaths (the probed shape, not yet re-probed without them), since a prestart hook delegates the Podman payload cgroup for nested cases and fresh-mounts cgroup2 over /sys/fs/cgroup in the container's namespaces before job code, so the job nests as its own uid where an ordinary container's in-box cgroup stays read-only; any mount failure refuses the attempt, the hook refuses a payload outside the attempt leaf, the job root is mode 700, trusted code can raise payload caps to the root declaration, and a live governed validate job still owes proof.\n  farmd fetches only images the farm server offers for a waiting\n  podman-oci job (farmd image --help), within images {cache_bytes 20 GiB,\n  min_free_bytes 20 GiB, max_bytes_per_sec 5000000}, and removes only those\n  again; a profile image it never pulls or prunes. A configured storage_root\n  refuses at load (storage-tier-overlap) where it overlaps\n  state_dir/attempts/ or bundles/ in either direction, or nests\n  inside a distinct store, symlinks resolved as far as they exist;\n  a sibling such as state_dir/podman, shared exactly, stays ordinary.\n  attempts/ and bundles/ may not resolve to overlapping trees either\n  (a pre-existing symlink, cache off included); attempts/ on a\n  separate scratch tree is ordinary.\n  limits is cgroup by default: declared CPU, memory and pids a delegated\n  controller enforces, and a box whose administrator hasn't delegated\n  them refuses every job as runtime-controllers-missing, with doctor\n  naming the user@.service.d Delegate= drop-in and the fresh session\n  it needs. limits wall-timeout-only is the operator's named choice for\n  such a box, never a fallback: ungoverned rootless podman at network\n  none, named trusted submitters, one slot, and no cpuset, device,\n  widening grant, service or HTCondor, because job code then runs with\n  no cgroup CPU, memory or pids bound at all (--cgroups=disabled, no\n  private cgroup namespace) and a runaway meets the host rather than\n  its declaration. The wall timeout still binds, declarations still\n  decide admission, thread caps and tmpfs sizes, the advertisement and\n  every attempt reason name the policy, and a box that can enforce\n  limits refuses the stale opt-in as limits-wall-timeout-unneeded.\n  An optional governor block (see farmd governor --help) makes host\n  profiles and podman network-none profiles (--cgroups=split inside the\n  job cgroup, ext4-image /work, 128 MiB of declared memory kept for the\n  runtime; docker/oci-runner and egress/host containers refuse)\n  foreground-aware; governed jobs declare memory and disk.\n  While veto_file exists the worker claims nothing.\n  FARMD_UPDATE_CHECK_SECS names the self-update check interval in\n  seconds (default 10800; a value that isn't a positive number\n  falls back to it), and FARMD_SCOPED_GPU_DUTY=1 opts a delegated\n  Linux host worker into cgroup-only GPU duty cycle. See farmd userguide.\n"),
        ("doctor", "farmd doctor [--config FILE]\n  Runs no job, pulls nothing, starts no container; a governed config's
  ext4-image quota is proved by mounting one minimum-size image under
  state_dir, O_TRUNC probe included, then removing it (an absent
  state_dir is created mode 700, as the worker would; an existing
  wider one is named state-permissions, neither chmodded nor probed
  under, and the verdict is nonzero), so a FUSE stack
  that keeps stale tails refuses here instead of corrupting a build; it\n  also prints the resolved fuse2fs path (configured fuse2fs_path or PATH\n  discovery) and its bounded -V, which is a name, not a gate. With a\n  worker config, one report per profile executor (host, podman, docker,\n  oci-runner): version, rootless, storage root/driver, architecture, pinned\n  image presence, a configured device opened on the host (host open\n  only; in-container use is the recorded acceptance probe and the\n  job's own assertion), a subordinate identity's ranges and TMPDIR\n  ancestry read on the host beside its FUSE /work and bounding-set\n  caveats, and the gaps it can see, by name. Without one, host\n  plus podman/docker on PATH. It does not prove SSH, the server, Git, a\n  profile program, or a real job. With a config it also prints\n  read-only storage lines before any governed probe: state_dir,\n  bundles (quota or off), attempts, and each distinct profile\n  storage_root, present or missing (never created by these lines; a\n  missing tier's filesystem is its nearest existing ancestor's, said\n  as such) with st_dev and statvfs capacity/available bytes, a podman or\n  docker profile without a storage_root named as the runtime's\n  resolved store (that profile's report names it when the runtime\n  answers), shared and unbounded, an oci-runner's store not\n  configured and not resolved by farmd (unbounded; jobs refuse\n  anyway), and the worst-case arithmetic once\n  (governed bounded disk_bytes + bundle_cache_bytes, checkout/setup/\n  log and the image store outside it; ungoverned no hard disk quota,\n  retention 20 directories of any size). Available bytes under the\n  bounded worst case are a named finding, not a failure; nothing\n  walks attempts or bundles, and there is no compiler-cache or\n  environment line. Docker is unproven live in this tree;\n  an oci-runner's jobs refuse (limits unenforced). Exits nonzero when\n  any report cannot run jobs.\n"),
        ("submit", "farmd submit --idempotency-key K --profile P [--label L] [--class ci]\n             [--oci-image NAME@sha256:HEX  (in place of --profile)]\n             [--bundle FILE --commit FULL40 --tree FULL40] [--cpus 1]\n             [--memory-bytes 0] [--disk-bytes 0] [--exclusive] [--require L]...\n             [--cpu-millicores 500] [--network none|egress|host]\n             [--classification undecided|internal-only|external-approved] [--placement foreground|background]\n             [--approval-ref <64 hex, external-approved only>]\n             [--timeout-secs 3600] [--max-attempts 3] [--output RELPATH]...\n             [--category NAME]\nfarmd submit --graph MANIFEST.json --backend-config FILE\n  With --graph MANIFEST.json: validates and submits a whole farmd/graph/v1\n  dependency graph in one call (lowered to HTCondor DAGMan; cycles and\n  unknown parents refuse before anything is queued).\n  Classes: ci benchmark batch backfill soak. Soak needs a governed worker with soak_memory_cap_bytes, never runs exclusively, and yields first. Classification says what the\n  content may reach, decided before anything transfers: HTCondor refuses\n  undecided at submit, internal-only runs only on an internal worker, and\n  external-approved needs --approval-ref, 64 lowercase hex hashing the\n  decision record rather than naming it. A worker with no data_tier takes\n  only undecided work, so classifying a job never widens where it can go.\n  --category is your own word for this kind of work (1 to 64 of\n  a-z A-Z 0-9 . _ -), used to group and filter jobs and nothing else.\n  No command, environment, or secret\n  may be submitted. A repeat key returns the same job; a changed body refuses.\n  Declare detail logs as fixed --output names and compress the ones\n  that can approach the artifact cap (out/build.log.gz): collection\n  runs after any exit code, while an oversized plain log drops as\n  artifact-cap. Declaration order is priority under that shared\n  cap (at most 64 outputs), so small provenance goes first and\n  build products last; a missing declared output lands in\n  missing_outputs rather than failing the job. See farmd userguide.\n"),
        ("status", "farmd status --job ID (--backend-config FILE | --client-config FILE | --server ADDR --server-key HEX --token-file FILE)\nfarmd status --graph GRAPH_ID --backend-config FILE\nfarmd status --queue-health [--warn-hours 4] [--alert-hours 1] [--default-job-secs 600] (--backend-config FILE | --client-config FILE | --server ...)\nfarmd status [--client-config FILE]\n  With --job ID: the job record plus explain (why it waits, runs, or ended).\n  With --graph GRAPH_ID: live reconciled state of every node in a dependency graph.\n  With --queue-health: farmd/queue-health/v1 JSON grading queue starvation\n  (OK/WARN/ALERT, runnable queued slot-hours excluding waiting/blocked DAG\n  nodes, idle slots, online capacity, and recommended_submit_slot_hours).\n  Bare (no --job): local client status, control mode, and live user presence.\n"),
        ("fleet", "farmd fleet [now|summary|machines|load|jobs] [--human] [--window 24h|7d] [--category NAME]\n            (--state DIR | --client-config FILE | --server ADDR --server-key HEX --token-file FILE)\n  The whole farm, for its operator. Every view prints JSON for programs\n  except `summary`, which prints a table unless --json comes before the\n  command (farmd --json fleet summary ...). --human prints any view as\n  tables; it can't be combined with --json.\n  now       every worker: online, working, idle or paused; CPU model, cores\n            and foreground, background and farm CPU; RAM, disk, GPU, VRAM,\n            TFLOPS and CUDA; running jobs; warnings and pause reasons.\n            The default view.\n  summary   one line per machine: has room, full, blocked or silent, and why.\n  machines  CPU, memory, disk and GPU readings over the last 24 hours, their\n            averages, and alarms.\n  load      the server's five-minute load history; --window picks 24h or 7d.\n  jobs      finished jobs, CPU-hours and GPU-hours, overall and by category;\n            --window picks the period, --category narrows it to one.\n  -h, --help after `fleet` or a view prints this text.\n  Reference server only. --state reads the server's own directory, and\n  needs its owner; the other forms need an admin token.\n  Example: farmd fleet now --human --state /var/lib/farmd/server\n  Example: farmd fleet jobs --window 7d --category ci --state /var/lib/farmd/server\n"),
        ("memory-loss", "farmd memory-loss [--window 24h|7d | --job ID] (--client-config FILE | --server ADDR --server-key HEX --token-file FILE)\n  Reference server admin report, in JSON. The default window is 24h.\n  Group retained terminal jobs and attempts by profile and class. Report\n  memory-limit job losses, measured core-seconds and evidence coverage.\n  --job returns the selected job's terminal resource receipt instead.\n  Example: farmd memory-loss --window 7d --client-config admin.json\n"),
        ("queue", "farmd queue [--explain] [--active] --server ADDR --server-key HEX --token-file FILE\nfarmd queue [--explain] --client-config FILE\n  A paired client sees the same machine jobs as its dashboard.\n  Submitters and administrators see the regular queue.\n  Visible jobs and registered workers; --explain is accepted explicitly\n  (reasons are always included in the JSON). --active leaves out jobs that\n  have ended, which are most of a busy farm's queue.\n"),
        ("hold", "farmd hold --job ID [farm connection options]\n  Hold the queued job with ID from farmd queue.\n  Example: farmd hold --job job-000042 --backend-config farm.json\n"),
        ("reorder", "farmd reorder --job ID --priority INTEGER [farm connection options]\n  Set the signed 32-bit queue priority of a queued or held job. Higher\n  priority comes first among otherwise comparable jobs.\n  Example: farmd reorder --job job-000042 --priority 50 --backend-config farm.json\n"),
        ("cancel", "farmd cancel --job ID --server ADDR --server-key HEX --token-file FILE\n  Queued ends cancelled; running gets a tombstone the worker learns on\n  lease renewal, stops its own process group, and reports aborted.\n"),
        ("wait", "farmd wait --job ID [--timeout-ms 600000] --server ADDR --server-key HEX --token-file FILE\n  Polls status until terminal; prints the record; exit 0 only on succeeded.\n"),
        #[cfg(not(windows))]
        ("collect", "farmd collect --job ID --out DIR --server ADDR --server-key HEX --token-file FILE\n  Writes DIR/job.json, DIR/job.log, and each artifact at its declared path,\n  verifying every artifact hash against the record.\n"),
        #[cfg(windows)]
        ("collect", "farmd collect --job ID --out DIR --server 127.0.0.1:7411 --server-key HEX --token-file FILE\n  Writes DIR/job.json, DIR/job.log, and each artifact at its declared path,\n  verifying every artifact hash against the record. A declared name\n  Windows can't hold inside DIR refuses as output-path-unsupported: before\n  anything is written, because the wire keeps its Unix vocabulary: a colon\n  (a drive, or an alternate data stream) would leave DIR altogether or hide\n  the bytes in a stream, a trailing dot or space is stripped and would land\n  on another file, and a device name such as NUL or COM1 would swallow an\n  artifact while the summary still called the collect a success, and\n  < > \" | ? * can't appear in a name at all. The whole set is judged\n  together, because Windows folds case: JOB.JSON is the record collect\n  writes itself, and Out/a.txt beside out/a.txt is one file, so a\n  collision with job.json, job.log, or another artifact refuses the\n  same way rather than quietly keeping one of them. A component\n  shaped like an 8.3 short name refuses too, directory included,\n  since Windows may already be using it as the alias of a longer\n  name: JOB~1.JSO commonly answers for the job.json collect just\n  wrote, and which file won ~1 depends on the volume and on what\n  the directory held first, so there's nothing sound to predict.\n  An ordinary tilde stays ordinary, and notes~draft.txt,\n  verylongname~1.txt, and backup~1.json all collect fine. Collect\n  that job on Linux, or declare the output under another name.\n"),
        #[cfg(not(windows))]
        ("ping", "farmd ping --server URL|ADDR|unix:PATH --server-key HEX --token-file FILE\n  Any role; returns id, role, version, wire. Claims and reads nothing.\n  Accepts an HTTPS API URL (https://host/farm-api/v1), numeric loopback\n  TCP, or unix:/abs/path.\n"),
        #[cfg(windows)]
        ("ping", "farmd ping --server https://host/farm-api/v1|127.0.0.1:7411 --server-key HEX --token-file FILE\n  Any role; returns id, role, version, wire. Claims and reads nothing.\n  --server accepts an HTTPS API URL (direct WAN connection with pinned\n  Ed25519 key verification) or numeric loopback TCP (such as an SSH forward\n  to the farm). A unix: address refuses as unix-socket-unsupported.\n"),
        #[cfg(not(windows))]
        ("health", "farmd health [--format json] [--timeout-ms 2000] [--config WORKER.json]\n             (--backend-config FILE | --server ADDR --server-key HEX --token-file FILE)\n  One farmd/health/v1 JSON snapshot for a tray poll: job and worker counts,\n  storage, limits, the local governor when --config names one, named\n  problems, and a tray icon/summary/read-only action ids. --format is json\n  only (the default); --timeout-ms is the overall bound in milliseconds,\n  100..=10000. Exit 0 ok, 2 degraded, 3 unavailable, JSON on stdout in all\n  three; 1 is usage only, on stderr, with a farmd/error/v1 document on\n  stdout under the global --json and no JSON without it. Read-only: no sweep,\n  retention, reconcile, probe, or doctor. Poll no oftener than every 5 s,\n  never overlap polls, back off on backend-busy/backend-timeout. It does\n  not prove a job can run, image presence, or worker-process liveness;\n  HTCondor jobs are as last reconciled. Example:\n    farmd health --config worker.json --server unix:/run/farmd.sock \\\n      --server-key HEX --token-file admin.token\n  See farmd userguide, Health and tray polling.\n"),
        #[cfg(windows)]
        ("health", "farmd health [--format json] [--timeout-ms 2000]\n             (--client-config FILE |\n              --server 127.0.0.1:7411 --server-key HEX --token-file FILE)\n  One farmd/health/v1 JSON snapshot for a tray poll: the farm's job and\n  worker counts, storage, and limits, named problems, and a tray\n  icon/summary/read-only action ids. The local section is always\n  not-configured, since there's no worker on this machine to describe, and\n  that isn't a problem. --format is json only (the default); --timeout-ms is\n  the overall bound in milliseconds, 100..=10000. Exit 0 ok, 2 degraded, 3\n  unavailable, JSON on stdout in all three; 1 is usage only, on stderr,\n  with a farmd/error/v1 document on stdout under the global --json and\n  no JSON without it. --config and --backend-config are usage here, refusing by name as\n  windows-client-only: because a worker config and an HTCondor backend are\n  both things this client hasn't got, and a client.json naming either one\n  refuses the same way when it's read, as one naming a unix: server refuses\n  as unix-socket-unsupported. A unix: server on\n  argv is different on purpose: the fetch refuses it as\n  unix-socket-unsupported, so health comes back as a red unavailable\n  snapshot rather than a usage error, which is what a tray needs to show.\n  Read-only: no sweep, retention, reconcile, or probe. Poll no oftener than\n  every 5 s, never overlap polls, back off on backend-busy/backend-timeout.\n  It does not prove a job can run, image presence, or worker-process\n  liveness. Example:\n    farmd health --server 127.0.0.1:7411 --server-key HEX \\\n      --token-file admin.token\n  See farmd userguide, Health and tray polling.\n"),
        #[cfg(not(windows))]
        ("dashboard", "farmd dashboard [--listen 127.0.0.1:0] [--timeout-ms 2000] [--config WORKER.json]\n             (--client-config FILE | --backend-config FILE | --server ADDR --server-key HEX --token-file FILE)\n  farmd dashboard --fixture SNAPSHOT.json [--listen 127.0.0.1:0]\n  Embedded local web dashboard on numeric loopback: shows farm state, live\n  running and queued jobs with a log viewer, Full/Light/Pause controls, CPU\n  and RAM usage, workers, and storage. --timeout-ms is the backend health\n  bound in milliseconds, 100..=10000 (default 2000); local storage probes\n  get their own two-second deadline. The server owns the poll contract\n  (5 s floor, backing off to 60 s while failing); a tab that stops hearing\n  from farmd shows a disconnected banner.\n  --listen is numeric loopback only (127.0.0.1 or [::1]); port 0 picks a\n  free one. It prints one JSON line,\n  {\"dashboard\":\"http://127.0.0.1:PORT/#token=...\",\"source\":\"live\"}, and that\n  URL is a credential (the token rides the fragment and is stripped from\n  history once read). --fixture replays a saved /api/dashboard.json under a\n  non-live banner. Example:\n    farmd dashboard --server https://farm.example.com/farm-api/v1 \\\n      --server-key HEX --token-file client.token\n  See farmd userguide, Dashboard and tray.\n"),
        #[cfg(windows)]
        ("dashboard", "farmd dashboard [--listen 127.0.0.1:0] [--timeout-ms 2000]\n             (--client-config FILE |\n              --server https://host/farm-api/v1|127.0.0.1:7411 --server-key HEX --token-file FILE)\n  farmd dashboard --fixture SNAPSHOT.json [--listen 127.0.0.1:0]\n  Embedded local web dashboard on numeric loopback: shows farm state, live\n  running and queued jobs with a log viewer, Full/Light/Pause controls,\n  workers, and storage. The tray keeps one dashboard server on a stable\n  loopback port for its lifetime and mints fresh one-time handoff codes.\n  --timeout-ms is the backend health bound in milliseconds, 100..=10000\n  (default 2000). The server owns the poll contract (5 s floor, backing off\n  to 60 s while failing); a tab that stops hearing from farmd shows a\n  disconnected banner. --listen is numeric loopback only (127.0.0.1 or\n  [::1]); port 0 picks a free one. It prints one JSON line,\n  {\"dashboard\":\"http://127.0.0.1:PORT/#token=...\",\"source\":\"live\"}, and that\n  URL is a credential (the token rides the fragment and is stripped from\n  history once read). --fixture replays a saved /api/dashboard.json under a\n  non-live banner. Example:\n    farmd dashboard --client-config \"%LOCALAPPDATA%\\farmd\\config\\client.json\"\n  See farmd userguide, Dashboard and tray.\n"),
        #[cfg(not(windows))]
        ("tray", "farmd tray [--timeout-ms 2000] [--config WORKER.json]\n           (--client-config FILE | --backend-config FILE | --server ADDR --server-key HEX --token-file FILE)\n  farmd tray --once|--dump-menu|--invoke ACTION|--stream [--polls N] (the same client options)\n  farmd tray --once --fixture SNAPSHOT.json\n  Runs the Linux StatusNotifierItem tray (green tractor when running/Full,\n  amber Light/degraded, grey Paused/idle, red unreachable), keeping one\n  stable local dashboard server per tray lifetime. Menu includes title,\n  status, running and queued jobs, Open farmd dashboard, Full now, Pause\n  (1h/4h/until resumed), Start on login, Uninstall farmd..., and Quit farmd.\n  Full now lasts until you're away 10 min by default. Use farmd mode full --now\n  or farmd tray --invoke mode-full-now.\n  --config adds this machine's local governor and no storage tier is probed.\n  --once prints farmd/tray/v1 JSON (Exit 0 whenever a state prints, red included);\n  --dump-menu prints the menu and theme; --invoke ACTION executes an action;\n  --stream [--polls N] prints JSON lines per poll; --fixture replays a\n  saved snapshot. --detach-console is accepted and ignored on Linux.\n  Example:\n    farmd tray --once --client-config ~/.config/farmd/client.json\n  FARMD_UPDATE_CHECK_SECS names the self-update check interval in\n  seconds (default 10800). See farmd userguide, Dashboard and tray.\n"),
        #[cfg(windows)]
        ("tray", "farmd tray [--detach-console] [--timeout-ms 2000]\n           (--client-config FILE |\n            --server https://host/farm-api/v1|127.0.0.1:7411 --server-key HEX --token-file FILE)\n  farmd tray --once|--dump-menu|--invoke ACTION|--stream [--polls N] (the same client options)\n  farmd tray --once --fixture SNAPSHOT.json\n  Bare, runs the Windows system tray (Shell_NotifyIconW; refuses as\n  tray-no-shell where the shell won't take one) with a DPI-aware tractor\n  icon colored by state (green running/Full, amber Light/degraded, grey\n  Paused/idle, red unreachable) and a native popup menu that follows\n  Windows dark/light app theme. Left-click opens or reuses a single local\n  dashboard server on a stable loopback port; right-click shows the farmd\n  version/status header, running and queued jobs, Open farmd dashboard,\n  Full now, Pause now (1h/4h/until resumed), Drain then pause, Start on login, Uninstall\n  farmd..., and Quit farmd. Full now lasts until you're away 10 min by\n  default. Use farmd mode full --now or farmd tray --invoke mode-full-now.\n  --detach-console frees the console once the tray is ready to run (used by\n  the installed launcher). --once prints farmd/tray/v1 JSON; --dump-menu\n  prints the menu items and active dark/light theme; --invoke ACTION\n  triggers a menu action on the tray (light, full, pause-1h, pause-4h,\n  pause-forever, drain-forever, open-dashboard, refresh, quit); --stream [--polls N]\n  prints one JSON line per poll. --timeout-ms bounds health fetches\n  (100..=10000, default 2000). Example:\n    farmd tray --dump-menu --client-config \"%LOCALAPPDATA%\\farmd\\config\\client.json\"\n  FARMD_UPDATE_CHECK_SECS names the self-update check interval in\n  seconds (default 10800). See farmd userguide, Dashboard and tray.\n"),
        #[cfg(not(windows))]
        ("install", "Headless CLI install / upgrade (no browser, no TTY):\n  farmd install apply --yes --code-file FILE [--client] [--worker]\n                      [--prefix DIR] [--config-dir DIR] [--units-dir DIR] [--launch-tray]\n\nFull syntax:\n  farmd install plan|apply|status|gui [--code-file FILE] [--keep-code-file]\n                [--client] [--worker] [--prefix DIR] [--config-dir DIR] [--units-dir DIR]\n                [--request FILE|-] [--listen 127.0.0.1:0] [--yes] [--no-open]\n                [--launch-tray] [--uninstall]\n\n  `install apply --yes --code-file FILE` installs or upgrades farmd in place,\n  redeems the one-time farmd1_ connection code from FILE (deleting FILE on\n  success unless --keep-code-file), writes the client config and systemd user\n  units, starts them, verifies a live round trip to the farm, prints a JSON\n  result, and exits 0. Pass --client (default) for the desktop tray/dashboard\n  client and/or --worker to install and start the worker service.\n  `install gui` opens the optional local browser wizard; --no-open prints an\n  installer_url line carrying the single-use code. Apply is transactional\n  (rolling back partial failures); overlapping directories refuse as\n  install-path-collision. Use `farmd uninstall` or `farmd install gui --uninstall`\n  to remove an installation.\n"),
        #[cfg(windows)]
        ("install", "Headless CLI install / upgrade (no browser, no TTY):\n  farmd.exe install apply --yes --code-file FILE [--prefix DIR] [--config-dir DIR] [--launch-tray]\n\nFull syntax:\n  farmd.exe install plan|apply|status|gui [--code-file FILE] [--keep-code-file]\n                    [--prefix DIR] [--config-dir DIR] [--request FILE|-]\n                    [--listen 127.0.0.1:0] [--yes] [--no-open] [--launch-tray] [--uninstall]\n\n  Installs or upgrades the Windows farmd client, tray, and per-user Apps &\n  Features uninstall entry (no admin elevation required). Run `install apply\n  --yes --code-file FILE --launch-tray` for a full unattended install/upgrade\n  that redeems the one-time farmd1_ connection code from FILE (deleting FILE\n  on success unless --keep-code-file), verifies a live HTTPS connection to\n  the farm, prints JSON, and exits 0. Double-clicking farmd.exe opens the\n  optional local browser wizard (--no-open prints an installer_url line).\n  farmd stops any running older tray or dashboard, stores the long-lived\n  credential with an owner-only DACL, writes prefix\\bin\\farmd.exe,\n  config_dir\\client.json, config_dir\\farmd-tray.cmd, and the per-user\n  Startup stub, and exits cleanly on Finish / Close installer or idle timeout.\n  Apply is transactional (rolling back on failure; overlapping directories\n  refuse as install-path-collision; paths with % or ! refuse as\n  install-batch-path when autostart is on). Status is read-only (note Task\n  Manager's StartupApproved switch is separate, and token_file_mode is null\n  on Windows because DACLs replace Unix modes). Use `farmd uninstall` or\n  `farmd install gui --uninstall` to remove an installation.\n"),
        ("governor", "farmd governor probe|status --config FILE\n  probe: one JSON presence observation. status: the worker's published\n  governor.json with age_ms and stale. Config: governor {profile\n  devserver|desktop, probe {kind login|file|command,...}, cpu/memory\n  floor/ceiling percent, idle_after_secs, ramp_step_percent,\n  ramp_interval_secs, poll_ms, external_cpu_block_percent,\n  host_memory_reserve_percent, cpu_weight, pids_per_job, presence_uids,\n  allow_no_session_idle, disk_quota ext4-image (required),\n  fuse2fs_path absolute pinned fuse2fs (optional; unset is PATH\n  discovery, set must be a regular executable, no fallback)}.\n  See userguide.\n"),
        ("unit-templates", "farmd unit-templates [--binary PATH] [--state DIR] [--config FILE]\n  [--socket PATH] [--remote-socket PATH] [--ssh-host HOST]\n  [--token-file FILE] [--server-key HEX]\n  Prints three systemd user units; installs and starts nothing.\n  Defaults: --state %h/.local/state/farmd/server, --config\n  %h/.config/farmd/worker.json (non-secret), --token-file\n  %h/.local/state/farmd/credentials/worker.token (directory 700,\n  file 600; verify it local and unsynced, see farmd help token).\n  Start limits sit in [Unit], where systemd reads them.\n"),
        ("htcondor", "farmd htcondor wrapper --config WORKER.json --node NODE [ignored wrapper args...]\n  USER_JOB_WRAPPER for an execute box: ignores the transferred\n  executable, runs only a profile from WORKER.json, and leaves one\n  result, log, and upload bundle. The box must declare data_tier.\n  A pinned envelope's whole manifest claim is re-derived from\n  the one config load just before the plan; a mismatch is a typed\n  giveback and spawns nothing. No submit path pins one yet.\nfarmd htcondor attrs --config WORKER.json --node NODE\n  Prints the startd FarmNode/FarmDataTier/FarmProfiles/FarmLabels\n  attributes, refusing a tierless or governed box by name.\nfarmd htcondor pool-templates --config POOL.json\n  Prints a standing pool from one inventory -- condor configs with\n  partitionable primary and backfill slots, absolute disk, fixed\n  ports outside the ephemeral range, START judging class,\n  classification, and a fresh capacity ad, COLLECTOR_REQUIREMENTS\n  binding each node token to its own names, units, tool shims, a\n  token script, and backend.json -- and installs nothing. POOL.json\n  is strict: {domain, operator_user, submitter, condor_image\n  (digest-pinned), farmd_binary, state_root, server {name, address,\n  port}, nodes [{name, address, port, worker_config, backfill true}],\n  ephemeral_ports null, token_lifetime_secs, upload_quota_bytes,\n  upload_quota_files, capacity_staleness_secs 120,\n  memory_quantum_mib 128, ignore_invalidate true}.\nfarmd htcondor pool-check --backend-config FILE\n  What the ads show per listed node: ready, not-ready with reasons\n  (no-ccb-address, no-partitionable-slot, no-data-tier), ambiguous,\n  or missing. Exits 1 unless every node is ready.\nfarmd htcondor launcher --config WORKER.json --node NODE --socket S\n             --execute-root DIR [--log FILE]\n  Host side of one execute node. The startd container sends a\n  scratch directory and nothing else; the launcher judges image\n  readiness before custody, reclaim, or declaration, bounds one\n  attempt per scratch, the worker's slots, and aggregate declared\n  CPU, memory, and disk, then runs the wrapper. A cold, stale, or\n  unprobed profile refuses by name. An unpinned job still spends\n  that Condor start, while a pinned claim the box can't prove\n  gives back typed at either readiness gate; no submit path pins\n  one yet, so nothing live changes. Podman work only.\n  A pinned manifest claim is judged before anything is displaced,\n  though the wrapper's own check stays the authority.\n  A slow thread also publishes capacity/manifests.json: one\n  hermetic claim or its reason per profile, bound to the config\n  bytes it judged.\nfarmd htcondor launch --socket S\n  The wrapper client inside the container.\nfarmd htcondor capacity-ad --config WORKER.json\n  The startd-cron capacity ad START judges: veto, envelope, and\n  when it was observed, beside the image readiness the host\n  launcher last swept (FarmReadyProfiles, FarmUnreadyProfiles\n  as name:code, FarmReadyObserved; always emitted, and each\n  profile carries its own probe date in the file, so one stale or\n  wedged store drops out alone while warm profiles keep matching.\n  A missing file matches nothing, while an ad too old to carry\n  these attributes keeps matching and the launcher gate plus the\n  wrapper preflight still refuse a cold digest). The launcher\n  probes each profile digest on the host, in parallel, since the\n  cron container sees no image store. The launcher's manifest\n  claims ride beside it (FarmManifests, empty where the fact is\n  missing or doesn't judge whole); nothing matches on a claim yet.\n  Client verbs pick this backend with --backend-config FILE: strict JSON\n  {backend:\"htcondor\", state_dir, submitter, condor_config,\n  condor_bin_dir null, schedd null, inventory [\"ep1\"],\n  upload_quota_bytes, upload_quota_files, log_cap_bytes 8388608,\n  command_timeout_secs 60}. Inventory is non-empty and required;\n  queue names ambiguous_nodes and not_ready_nodes. Submit refuses\n  undecided classification. See common/docs/farmd/HTCONDOR.md.\n"),
        ("storage", "farmd storage audit [--state DIR] [--config FILE]\n  Bounded read-only present bytes for whichever roles are named (at\n  least one): reference-server jobs/workers/tokens/blobs/logs/staging\n  with blob inputs, outputs, both, and unreferenced split from the job\n  records that pass the loader's checks, and the staging-to-blobs\n  rename filesystem; worker attempts by component (work.ext4, work,\n  checkout, input.bundle, job.log, custody records, other), bundles,\n  and image stores by identity only. --state doesn't price an HTCondor\n  coordinator's records/, cas/, or spool/, and names those markers\n  when they're present. Every tier says whether its bound is physical,\n  accounting, or absent, with apparent beside allocated bytes\n  (st_blocks, hardlinked allocation once per tier). It creates,\n  mounts, locks, and contacts nothing -- unlike governed doctor, which\n  mounts a probe image -- charges at most 200000 entries per tier\n  including enumeration (the blob split lists jobs/ and blobs/\n  again under the same cap), caps job records at 1 MiB each and 64 MiB in\n  total, follows a named tier root that's a symlink and says so on\n  its line, and never follows a nested symlink. A tier it couldn't\n  finish says partial or incomplete on the lines that spoils;\n  custody it couldn't prove is custody-unknown. It never walks a\n  Podman store and never reads token, identity, or credential\n  content, though a token kept inside state_dir can appear by name. The\n  server bulk quota is a serve argument, not state, so the audit does\n  not guess it.\n  Findings never fail it; usage errors do. Example:\n    farmd storage audit --state ~/.local/state/farmd/server \\\n      --config ~/.local/state/farmd/worker.json\n"),
        ("mode", "farmd mode full [--now] | light | pause [1h|4h|forever] [--yes] | drain | resume\n    [--control-file FILE] [--client-config FILE]\n  Set a cap on the farm's share, or a pause timer. What Full does while you're\n  away or present is set by when_away and when_present in farmd config. Pause now closes admission and freezes\n  running jobs. A scoped preview or --yes confirms configured requeues.\n  Drain closes admission and lets active jobs finish before pausing. Use full --now to allow Full\n  during the current presence session (until you're away 10 min by default).\n  Updates control.json and presence.json (triggering live farm.slice/GPU\n  changes within seconds) and signals the running tray if present.\n  Examples:\n    farmd mode light\n    farmd mode pause 1h\n    farmd mode full --now\n  paused, pause-1h and pause-4h are aliases for pause forever,\n  pause 1h and pause 4h. A pause duration also reads indefinite,\n  60m or 60, and 240m or 240.\n"),
        ("config", "farmd config get [KEY] [--control-file FILE]\nfarmd config set KEY VALUE [--control-file FILE]\n  Read or update presence timeout, down-shift grace, per-mode CPU/RAM/GPU\n  caps (applied live to farm.slice and GPU jobs), and .wslconfig limits.\n  Keys: when_away (full|light), when_present (full|light|none),\n  bound_background_by_foreground (true|false),\n  away_after_mins, downshift_grace_secs, gpu_duty_cycle_ms,\n  full.cpus, full.memory_gb, full.gpu_memory_gb, full.gpu_compute_percent,\n  light.cpus, light.memory_gb, light.gpu_memory_gb, light.gpu_compute_percent,\n  pause.class.CLASS and pause.profile.PROFILE (freeze|requeue),\n  wsl.processors, wsl.memory_gb, wsl.priority (read-only, all-users service).\n  Examples:\n    farmd config get\n    farmd config set away_after_mins 10\n    farmd config set light.gpu_compute_percent 0\n    farmd config set wsl.processors 14\n  FARMD_WSLCONFIG names the .wslconfig file on Linux where the\n  search through a readable Windows profile finds none, or finds\n  the wrong one.\n"),
        ("uninstall", "farmd uninstall [--scope user|machine] [--prefix DIR] [--config-dir DIR] [--units-dir DIR]\n  Stop the farmd tray (and machine service when --scope machine) and remove\n  installed farmd files, config, and autostart entries. Prints JSON listing\n  every path removed.\n"),
        ("machine-service", "farmd machine-service --client-config FILE [--endpoint-file FILE] [--listen 127.0.0.1:0] [--foreground] [--manage-wsl-priority]\n  Run the machine-wide client bridge service for an all-users Windows install.\n  Owns the admin/SYSTEM-only farm credential (client.token), serves an\n  authenticated loopback bridge to each signed-in user's tray and dashboard,\n  and aggregates presence signals across all active interactive sessions.\n  --manage-wsl-priority opts the elevated SCM service into WSL VM priority\n  changes. The standard install leaves this off.\n  FARMD_UPDATE_CHECK_SECS names the self-update check interval in\n  seconds (default 10800).\n"),
        ("accept-cache", "farmd accept-cache --journal FILE --slot DIR --store DIR\n  The accepting half of a wrkslots cache custody transfer, and the\n  proof that transfer deletes on. It reads the journal strictly (at\n  most 64 KiB, the v1 shape, a 64-hex hash, state staged or\n  accepted), checks the journal against the slot and store you\n  pinned here, and re-hashes both the current slot and\n  STORE/objects/<sha256> before it accepts anything. Proving the\n  destination alone wouldn't do, because a stale journal over a\n  recreated slot still has its old destination hashing correctly;\n  that case refuses as cache-custody-stale-journal, and a\n  destination that doesn't match refuses as cache-not-proved. The\n  journal, slot and store can't overlap, symlinks hash as symlinks\n  and never get followed, and unreadable or special files refuse\n  instead of vanishing. On success it prints the\n  farmd/cache-custody-acceptance/v1 JSON carrying exactly the hash,\n  bytes, slot and store it proved; exit 1 is every refusal, on\n  stderr. Acceptance serves nothing: no job mounts the tree and\n  nothing claims it's warm. Example:\n    farmd accept-cache --journal custody.json --slot /srv/slots/a/cache \\\n      --store /srv/cache-custody\n  See farmd userguide, Cache custody.\n"),
];

fn help(cmd: &str) -> Option<&'static str> {
    HELP.iter()
        .find(|(name, _)| *name == cmd)
        .map(|(_, text)| *text)
}

/// The one refusal for a call that hasn't got a JSON form.
fn json_unsupported(spelling: &str, why: &str) -> String {
    format!("json-unsupported: farmd {spelling} hasn't got a --json form: {why}")
}

/// Whether `--help` or `-h` stands where it asks for documentation:
/// immediately after the command, or immediately after one of its
/// known subcommands, which prints the same command help. Anywhere
/// else the flag belongs to the parser that's already running, so
/// `--label --help` is a label and a flag late in the line is an
/// unknown option. The hidden helpers never reach this check, since
/// their arguments belong to whoever spawned them.
fn help_in_command_position(cmd: &Command, rest: &[String]) -> bool {
    let flag = |arg: Option<&String>| matches!(arg.map(|s| s.as_str()), Some("--help" | "-h"));
    flag(rest.first())
        || (rest.first().is_some_and(|sub| {
            cmd.subcommands.contains(&sub.as_str())
                || cmd.subcommand_aliases.contains(&sub.as_str())
        }) && flag(rest.get(1)))
}

#[derive(Default)]
struct Opts(BTreeMap<String, Vec<String>>);

impl Opts {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).and_then(|v| v.last()).map(|s| s.as_str())
    }
    fn req(&self, k: &str) -> Result<&str, String> {
        self.get(k)
            .ok_or_else(|| format!("missing --{k} (see farmd --help)"))
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.0.get(k).cloned().unwrap_or_default()
    }
    fn flag(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
    fn num(&self, k: &str, default: u64) -> Result<u64, String> {
        self.get(k).map_or(Ok(default), |v| {
            v.parse()
                .map_err(|_| format!("--{k} {v:?} is not a number"))
        })
    }
}

fn parse_opts(args: &[String], allowed: &[&str], bools: &[&str]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let Some(k) = args[i].strip_prefix("--") else {
            return Err(format!(
                "unexpected argument {:?} (options start --)",
                args[i]
            ));
        };
        if !allowed.contains(&k) && !bools.contains(&k) {
            return Err(format!("unknown option --{k}"));
        }
        if bools.contains(&k) {
            o.0.entry(k.into()).or_default();
            i += 1;
        } else {
            let v = args.get(i + 1).ok_or(format!("--{k} needs a value"))?;
            o.0.entry(k.into()).or_default().push(v.clone());
            i += 2;
        }
    }
    Ok(o)
}

const CLIENT: [&str; 4] = ["server", "token-file", "server-key", "backend-config"];

fn client(o: &Opts) -> Result<(String, String, String), String> {
    Ok((
        o.get("server").unwrap_or("127.0.0.1:7411").into(),
        read_token_file(Path::new(o.req("token-file")?))?,
        o.req("server-key")?.into(),
    ))
}

#[derive(Clone)]
enum BackendChoice {
    // No HTCondor variant on Windows, rather than a variant nothing
    // can construct: `--backend-config` refuses by name before a
    // choice exists, and a client.json naming one refuses when
    // `install::load_client` reads it.
    #[cfg(not(windows))]
    HtCondor(htcondor::CondorConfig),
    // The token file unread yet: health reports a bad one as an
    // unavailable snapshot, not a usage error.
    Reference {
        addr: String,
        token_file: String,
        key: String,
    },
    /// Per-session client talking to the local `farmd-client` machine service
    /// over its authenticated loopback bridge (never reads `client.token`).
    MachineService { endpoint: PathBuf },
}

/// The one backend selection, shared by the job verbs and health so
/// the refusal cannot drift: one config file names the backend,
/// never a per-command flag a script could disagree on; reference
/// options beside it refuse.
fn client_config(o: &Opts) -> Result<Option<install::Client>, String> {
    let Some(f) = o.get("client-config") else {
        return Ok(None);
    };
    if o.get("backend-config").is_some()
        || o.get("server").is_some()
        || o.get("token-file").is_some()
        || o.get("server-key").is_some()
        || o.get("config").is_some()
    {
        return Err("bad-backend: --client-config names the backend and worker config, so it takes no backend or --config options beside it".into());
    }
    Ok(Some(install::load_client(Path::new(f))?.client))
}

fn backend_choice(o: &Opts) -> Result<BackendChoice, String> {
    // The option stays in the parser on Windows so it can refuse by
    // name instead of reading as a typo, and the check comes first
    // here, as `install::validate_client` has it: a backend config
    // is named as what it is rather than as a mixture. A mixture
    // with `--client-config` can still meet `worker_config` first on
    // the health surfaces, which refuses it as `bad-backend` in the
    // order Linux has.
    #[cfg(windows)]
    if o.get("backend-config").is_some() {
        return Err("windows-client-only: --backend-config names the HTCondor backend, and there's no Windows backend; name a reference server over loopback TCP instead".into());
    }
    if let Some(c) = client_config(o)? {
        // `load_client` already refused a `backend_config` on
        // Windows, so the reference triple is the only thing that
        // reaches here and there's no second check to write.
        #[cfg(not(windows))]
        if let Some(f) = c.backend_config {
            return Ok(BackendChoice::HtCondor(htcondor::load_config(&f)?));
        }
        if let (Some(endpoint), None) = (c.machine_service_endpoint, &c.token_file) {
            return Ok(BackendChoice::MachineService { endpoint });
        }
        return Ok(BackendChoice::Reference {
            addr: c.server.unwrap(),
            token_file: c.token_file.unwrap().to_string_lossy().into_owned(),
            key: c.server_key.unwrap(),
        });
    }
    #[cfg(not(windows))]
    if let Some(f) = o.get("backend-config") {
        if o.get("server").is_some()
            || o.get("token-file").is_some()
            || o.get("server-key").is_some()
        {
            return Err(
                "bad-backend: --backend-config or the reference --server/--token-file/--server-key, not both"
                    .into(),
            );
        }
        return Ok(BackendChoice::HtCondor(htcondor::load_config(Path::new(
            f,
        ))?));
    }
    // A `unix:` server isn't refused here on Windows. The fetch
    // refuses it under the `unix-socket` prefix, which health maps to
    // an unreachable backend, so a tray pointed at a socket goes red
    // instead of failing to start over a usage error nobody sees.
    Ok(BackendChoice::Reference {
        addr: o.get("server").unwrap_or("127.0.0.1:7411").into(),
        token_file: o.req("token-file")?.into(),
        key: o.req("server-key")?.into(),
    })
}

/// The scheduler backend the client verbs run against: the reference
/// queue server, or HTCondor behind the same trait where that backend
/// exists. Client commands see only `dyn Scheduler`, never a wire verb.
fn queue_control(cmd: &str, args: &[String]) -> Result<(), String> {
    use crate::scheduler::QueueControl;
    let mut options = CLIENT.to_vec();
    options.push("job");
    if cmd == "reorder" {
        options.push("priority");
    }
    let o = parse_opts(args, &options, &[])?;
    let control = match cmd {
        "hold" => QueueControl::Hold,
        "release" => QueueControl::Release,
        _ => QueueControl::Reorder(
            o.req("priority")?
                .parse::<i32>()
                .map_err(|_| "--priority requires a signed 32-bit integer")?,
        ),
    };
    print(&backend(&o)?.control_queue(o.req("job")?, control)?);
    Ok(())
}

fn backend(o: &Opts) -> Result<Box<dyn Scheduler>, String> {
    scheduler_for(backend_choice(o)?)
}

fn scheduler_for(choice: BackendChoice) -> Result<Box<dyn Scheduler>, String> {
    Ok(match choice {
        #[cfg(not(windows))]
        BackendChoice::HtCondor(cfg) => Box::new(htcondor::HtCondorScheduler::new(cfg)),
        BackendChoice::Reference {
            addr,
            token_file,
            key,
        } => Box::new(ReferenceScheduler::new(
            addr,
            read_token_file(Path::new(&token_file))?,
            key,
        )),
        BackendChoice::MachineService { .. } => {
            return Err(
                "machine-service-read-only: this machine-wide client config talks to the local \
                 farmd-client service and holds no submitter token; pass --server/--server-key/--token-file \
                 with a submitter credential to submit or cancel jobs"
                    .into(),
            );
        }
    })
}

fn print(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap());
}

/// Entry point; returns the process exit code.
///
/// `--json` stands only before the command, and what it mostly buys is
/// a failure a caller doesn't have to parse prose for: one
/// `farmd/error/v1` document on stdout beside the same message on
/// stderr, with the exit code where it was, as agentctl has it. This
/// keys off `Err`, never off the exit code. A command that prints its
/// own document and then reports a verdict -- an unhealthy `doctor`, a
/// `wait` over a job that didn't succeed, `health` at 2 or 3, the
/// HTCondor wrapper's 75 -- returns `Ok(code)`, and an error envelope
/// after its document would destroy the answer a caller came for.
pub fn main(args: Vec<String>) -> i32 {
    let (json, args) = match args.split_first() {
        Some((first, rest)) if first == "--json" => (true, rest.to_vec()),
        _ => (false, args),
    };
    let typed = args.first().cloned();
    // `adv` is resolved before the dispatch, so the error document
    // names the canonical command by either spelling, while an
    // unresolved token names `adv`, the listing it failed in.
    // Re-executions carry `replay_form` rather than these arguments.
    let (invocation, failure) = match resolve_invocation(args, json) {
        Ok(invocation) => (Some(invocation), None),
        Err(e) => (None, Some(e)),
    };
    let (name, result) = match invocation {
        Some(invocation) => {
            if let Some(note) = invocation
                .alias
                .and_then(|c| alias_note(c, &invocation.args[1..]))
            {
                use std::io::IsTerminal;
                if let Some(note) = note_to_print(Some(&note), std::io::stderr().is_terminal()) {
                    eprintln!("{note}");
                }
            }
            let _ = REPLAY_ARGS.set(replay_form(&invocation.args, json));
            (
                invocation.args.first().cloned(),
                run(&invocation.args, json, invocation.via_adv),
            )
        }
        None => (typed, Err(failure.expect("a resolution failure"))),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("farmd: {e}");
            if json {
                print(&json!({"schema": "farmd/error/v1", "command": name, "error": e}));
            }
            1
        }
    }
}

/// A command that is only success or an error, as a code.
/// `farmd image`: the images this server hands out, and to whom.
#[cfg(not(windows))]
fn image_command(rest: &[String], json: bool) -> Result<i32, String> {
    let sub = rest.first().map_or("", String::as_str);
    let options: &[&str] = match sub {
        "add" => &["state", "archive", "unpacked-bytes"],
        "list" => &["state"],
        "remove" | "public" | "private" => &["state", "digest"],
        "trusted" => &["state", "owner", "set"],
        _ => {
            return Err(format!(
                "usage: farmd image {} --state DIR",
                subcommand_list("image")
            ))
        }
    };
    let o = parse_opts(&rest[1..], options, &[])?;
    let state = Path::new(o.req("state")?);
    match sub {
        "add" => {
            let unpacked = o
                .req("unpacked-bytes")?
                .parse()
                .map_err(|_| "bad-unpacked-bytes: want a whole number")?;
            let image = image_store::add(state, Path::new(o.req("archive")?), unpacked)?;
            if json {
                print(&serde_json::to_value(&image).unwrap());
            } else {
                println!("{}", image.offer.image);
            }
        }
        "list" => {
            let images = image_store::list(state)?;
            let public = image_store::public(state)?;
            if json {
                print(
                    &json!({"schema": "farmd/image-list/v1", "images": images, "public": public}),
                );
            } else {
                for i in &images {
                    let open = oci_image_digest(&i.offer.image).is_some_and(|d| public.contains(d));
                    let who = if open {
                        "every worker"
                    } else {
                        "trusted owners"
                    };
                    println!("{}\t{} bytes\t{who}", i.offer.image, i.offer.bytes);
                }
            }
        }
        "remove" => {
            let digest = o.req("digest")?;
            image_store::remove(state, digest)?;
            if json {
                print(&json!({"schema": "farmd/image-remove/v1", "digest": digest}));
            }
        }
        "public" | "private" => {
            let digest = o.req("digest")?;
            image_store::set_public(state, digest, sub == "public")?;
            if json {
                print(
                    &json!({"schema": "farmd/image-audience/v1", "digest": digest, "audience": sub}),
                );
            }
        }
        _ => {
            match (o.get("owner"), o.get("set")) {
                (Some(owner), Some(names)) => {
                    let mut workers = std::collections::BTreeSet::new();
                    if !names.is_empty() {
                        workers.extend(names.split(',').map(|n| n.trim().to_owned()));
                    }
                    image_store::set_trusted(state, owner, &workers)?;
                }
                (None, None) => {}
                _ => return Err("usage: supply both --owner LABEL and --set NAME,NAME".into()),
            }
            let trusted = image_store::trusted(state)?;
            if json {
                print(&json!({"schema": "farmd/image-trusted/v1", "trusted": trusted}));
            } else {
                for (owner, ids) in trusted {
                    for id in ids {
                        println!("{owner}\t{id}");
                    }
                }
            }
        }
    }
    Ok(0)
}

fn done(result: Result<(), String>) -> Result<i32, String> {
    result.map(|()| 0)
}

/// The dispatch, returning the process exit code. `health` carries a
/// verdict in its code (0/2/3, usage still an error), the HTCondor
/// wrapper its retry bit (75 for a written could-not-run, #3068
/// htcondor-setup-retry, with `launch` and `pool-check` carrying codes
/// of their own), and `doctor` and `wait` print their answer before
/// they fail; everybody else is success or an error, and they all sit
/// in the one match beside the table now.
fn run(args: &[String], json: bool, via_adv: bool) -> Result<i32, String> {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        if json {
            return Err("missing command (see farmd --help)".into());
        }
        #[cfg(windows)]
        if crate::win32::launched_from_shell() {
            return done(windows_double_click());
        }
        print!("{}", usage());
        return Ok(0);
    };
    let rest = &args[1..];
    // The hidden helpers run before help is looked for, since their
    // arguments belong to whoever spawned them and a `--help` among
    // them is theirs. On Windows they refuse in that same place: they
    // aren't documentation, and printing the usage at a container hook
    // would say nothing it could use. A global `--json` in front of one
    // isn't part of its argv, though, and it refuses as a protocol
    // surface rather than wrapping whatever the helper does.
    if matches!(cmd, "__cgroup-hook" | "__exec") {
        let refusal = if json {
            command(cmd).and_then(|c| json_refusal(c, rest))
        } else {
            None
        };
        if let Some(why) = refusal {
            return Err(why);
        }
        #[cfg(not(windows))]
        {
            if cmd == "__cgroup-hook" {
                return done(crate::executor::cgroup_hook());
            }
            return done(governor::exec_helper(rest));
        }
        #[cfg(windows)]
        return Err(windows_client_only(cmd));
    }
    // Help in command position, in its three spellings. `--json
    // --help` refuses with the other documents, since prose wrapped in
    // a string would help nobody.
    if matches!(cmd, "--help" | "-h" | "help") {
        if json {
            return Err(json_unsupported(
                cmd,
                "it's a document, and prose is the answer",
            ));
        }
        match rest.first().map(|s| s.as_str()) {
            Some("adv") => print!("{}", adv_listing()),
            Some(c) => print_help(c, help(c).ok_or(format!("no help for {c}"))?),
            None => print!("{}", usage()),
        }
        return Ok(0);
    }
    let Some(row) = command(cmd) else {
        return Err(unknown_command(cmd));
    };
    if help_in_command_position(row, rest) {
        if json {
            return Err(json_unsupported(
                &format!("{cmd} --help"),
                "it's a document, and prose is the answer",
            ));
        }
        match help(row.name) {
            Some(text) => print_help(row.name, text),
            None if row.name == "adv" => print!("{}", adv_listing()),
            // The guides and the version have no per-command help; the
            // usage is what their `--help` has always printed.
            None => print!("{}", usage()),
        }
        return Ok(0);
    }
    // Everything the farm runs, refused in one place rather than in
    // an arm each. The arms below are gated too, because the modules
    // they'd call aren't built here, but this is what gives the
    // refusal its name; without it they'd read as unknown commands.
    // It stands before the `--json` refusal, since a build that hasn't
    // got a command at all has the more useful thing to say about it.
    #[cfg(windows)]
    if client_only(cmd) {
        return Err(windows_client_only(cmd));
    }
    if via_adv {
        if let Some(sub) = rest
            .first()
            .filter(|sub| row.protocol_subcommands.contains(&sub.as_str()))
        {
            return Err(format!(
                "htcondor-protocol: farmd {cmd} {sub} is started by another program, so it isn't under adv and its spelling hasn't moved (see farmd adv htcondor --help)"
            ));
        }
    }
    let refusal = if json { json_refusal(row, rest) } else { None };
    if let Some(why) = refusal {
        return Err(why);
    }
    match cmd {
        "adv" => {
            print!("{}", adv_listing());
            Ok(0)
        }
        "quickstart" => {
            print!("{}", include_str!("embedded_quickstart.md"));
            Ok(0)
        }
        "userguide" => {
            print!("{}", include_str!("embedded_userguide.md"));
            Ok(0)
        }
        #[cfg(not(windows))]
        "image" => image_command(rest, json),
        #[cfg(not(windows))]
        "identity" => {
            let o = parse_opts(rest, &["state"], &[])?;
            let key = server::identity(Path::new(o.req("state")?))?;
            if json {
                print(&json!({"schema": "farmd/identity/v1", "server_key": key}));
            } else {
                println!("{key}");
            }
            Ok(0)
        }
        #[cfg(not(windows))]
        "token" => {
            match rest.first().map(|s| s.as_str()) {
                Some("mint") => {
                    let o = parse_opts(&rest[1..], &["state", "id", "role"], &["waiting"])?;
                    println!(
                        "{}",
                        server::mint_token(
                            Path::new(o.req("state")?),
                            o.req("id")?,
                            o.req("role")?,
                            o.flag("waiting")
                        )?
                    );
                }
                Some("mint-pairing") => {
                    let o = parse_opts(&rest[1..], &["state", "id", "role", "ttl-secs"], &["waiting"])?;
                    let ttl = o.num("ttl-secs", 900)?;
                    let (pairing_token, expires_ms) = server::mint_pairing_token(
                        Path::new(o.req("state")?),
                        o.req("id")?,
                        o.req("role")?,
                        ttl,
                        o.flag("waiting"),
                    )?;
                    println!(
                        "{}",
                        json!({"pairing_token": pairing_token, "expires_ms": expires_ms})
                    );
                }
                Some("approve") => {
                    let o = parse_opts(&rest[1..], &["state", "id"], &[])?;
                    let id = o.req("id")?;
                    server::token_approve(Path::new(o.req("state")?), id)?;
                    if json {
                        print(&json!({"schema": "farmd/token-approve/v1", "id": id, "approved": true}));
                    } else {
                        println!("approved {id}");
                    }
                }
                Some("bind-worker-view") => {
                    let o = parse_opts(&rest[1..], &["state", "id", "worker"], &[])?;
                    let (id, worker) = (o.req("id")?, o.req("worker")?);
                    server::bind_worker_view(Path::new(o.req("state")?), id, worker)?;
                    if json {
                        print(&json!({"schema": "farmd/token-bind-worker-view/v1", "id": id, "worker": worker}));
                    }
                }
                Some("list") => {
                    let o = parse_opts(&rest[1..], &["state"], &[])?;
                    let tokens = server::token_list(Path::new(o.req("state")?))?;
                    if json {
                        let rows: Vec<_> = tokens
                            .iter()
                            .map(|(id, role)| json!({"id": id, "role": role}))
                            .collect();
                        print(&json!({"schema": "farmd/token-list/v1", "tokens": rows}));
                    } else {
                        for (id, role) in &tokens {
                            println!("{id}\t{role}");
                        }
                    }
                }
                Some("revoke") => {
                    let o = parse_opts(
                        &rest[1..],
                        &[
                            "state",
                            "id",
                            "htcondor-revoke-file",
                            "htcondor-domain",
                            "condor-reconfig",
                        ],
                        &["waiting"],
                    )?;
                    let id = o.req("id")?;
                    if o.flag("waiting") {
                        server::token_refuse(Path::new(o.req("state")?), id)?;
                        if json {
                            print(&json!({"schema": "farmd/token-revoke/v1", "id": id, "refused": true}));
                        } else {
                            println!("refused the new registration of {id}");
                        }
                        return Ok(0);
                    }
                    server::token_revoke(Path::new(o.req("state")?), id)?;
                    if let Some(revoke_file) = o.get("htcondor-revoke-file") {
                        let domain = o.req("htcondor-domain")?;
                        server::revoke_htcondor_node(
                            Path::new(revoke_file),
                            domain,
                            id,
                            o.get("condor-reconfig").map(Path::new),
                        )?;
                    }
                    if json {
                        print(&json!({"schema": "farmd/token-revoke/v1", "id": id, "revoked": true}));
                    } else {
                        println!("revoked {id}");
                    }
                }
                _ => {
                    return Err(format!(
                        "usage: farmd token {} --state DIR [--id ID] [--role ROLE]",
                        subcommand_list("token")
                    ))
                }
            }
            Ok(0)
        }
        #[cfg(not(windows))]
        "release" if matches!(rest.first().map(String::as_str), Some("keygen" | "sign")) => {
            match rest.first().map(|s| s.as_str()) {
                Some("keygen") => {
                    let o = parse_opts(&rest[1..], &["out"], &[])?;
                    let out = PathBuf::from(o.req("out")?);
                    let pub_hex = self_update::generate_release_key(&out)?;
                    print(&json!({
                        "key_file": out.display().to_string(),
                        "public_key": pub_hex,
                    }));
                    Ok(0)
                }
                Some("sign") => {
                    let o = parse_opts(&rest[1..], &["key", "dir", "version", "platform-file"], &[])?;
                    let key = PathBuf::from(o.req("key")?);
                    let dir = PathBuf::from(o.req("dir")?);
                    let version = o.req("version")?;
                    let mut pairs = Vec::new();
                    for raw in o.all("platform-file") {
                        let (plat, file) = raw
                            .split_once('=')
                            .ok_or_else(|| format!("--platform-file {raw:?}, want platform=filename"))?;
                        pairs.push((plat.to_string(), file.to_string()));
                    }
                    let summary = self_update::sign_releases_dir(&key, &dir, version, &pairs)?;
                    print(&summary);
                    Ok(0)
                }
                _ => Err("usage: farmd release keygen --out FILE | sign --key FILE --dir DIR --version X.Y.Z [--platform-file PLAT=FILE]...".into()),
            }
        }
        "--version" | "version" => {
            // The crate version alone cannot tell two commits apart.
            // rs/farmd/install.sh names the source it built in these
            // variables (a plain Cargo build may set them too); no
            // build script reads Git, so a build that named none says
            // so rather than looking like a release, and the document
            // carries a null commit for the same reason.
            let commit = option_env!("FARMD_SOURCE_COMMIT").filter(|c| !c.is_empty());
            let dirty = commit.is_some() && option_env!("FARMD_SOURCE_DIRTY") == Some("1");
            if json {
                print(&json!({
                    "schema": "farmd/version/v1",
                    "version": env!("CARGO_PKG_VERSION"),
                    "commit": commit,
                    "dirty": dirty,
                }));
            } else {
                println!("farmd {}", env!("CARGO_PKG_VERSION"));
                match commit {
                    Some(commit) => {
                        println!("commit {commit}{}", if dirty { " dirty" } else { "" })
                    }
                    None => println!("commit unknown (this build named none)"),
                }
            }
            Ok(0)
        }
        "ping" => {
            // Provisioning, not a Scheduler verb: any role, claims and
            // reads nothing, and names the reference server itself
            // (HTCondor, where it exists, has its own daemon identity).
            // The six client job verbs go through `backend` instead.
            let o = parse_opts(rest, &CLIENT[..3], &[])?;
            let (addr, token, key) = client(&o)?;
            print(&request(&addr, &key, Some(&token), "ping", json!({}), &[])?.0);
            Ok(0)
        }
        "health" => health_cli(rest),
        #[cfg(not(windows))]
        "governor" => done(governor_cli(rest)),
        "dashboard" => done(dashboard_cli(rest)),
        "tray" => done(tray_cli(rest)),
        "machine-service" => done(machine_service_cli(rest)),
        "mode" => done(mode_cli(rest)),
        "config" => done(config_cli(rest)),
        "install" => done(install_cli(rest)),
        "uninstall" => done(uninstall_cli(rest)),
        #[cfg(not(windows))]
        "storage" => done(storage_cli(rest, json)),
        #[cfg(not(windows))]
        "accept-cache" => {
            let o = parse_opts(rest, &["journal", "slot", "store"], &[])?;
            print(&crate::cache_custody::accept(
                Path::new(o.req("journal")?),
                Path::new(o.req("slot")?),
                Path::new(o.req("store")?),
            )?);
            Ok(0)
        }
        #[cfg(not(windows))]
        "htcondor" => htcondor_cli(rest),
        #[cfg(not(windows))]
        "unit-templates" => done(unit_templates(rest)),
        #[cfg(not(windows))]
        "serve" => {
            let o = parse_opts(
                rest,
                &[
                    "state",
                    "listen",
                    "http-listen",
                    "releases-dir",
                    "backend-config",
                    "lease-ms",
                    "protected-after-ms",
                    "log-cap-bytes",
                    "artifact-cap-bytes",
                    "connection-deadline-ms",
                    "worker-stale-ms",
                    "max-queued-jobs",
                    "max-active-per-submitter",
                    "max-state-bytes",
                    "retain-terminal-jobs",
                    "hold-uncollected-ms",
                    "keep-ended-ms",
                    "attempt-grace-ms",
                    "class-credit",
                ],
                &[],
            )?;
            let mut cfg = ServerConfig::new(PathBuf::from(o.req("state")?));
            cfg.http_listen = o.get("http-listen").map(str::to_string);
            cfg.releases_dir = o.get("releases-dir").map(PathBuf::from);
            if let Some(bc) = o.get("backend-config") {
                cfg.htcondor_backend = Some(htcondor::load_config(Path::new(bc))?);
            }
            cfg.lease_ms = o.num("lease-ms", cfg.lease_ms)?;
            cfg.protected_after_ms = o.num("protected-after-ms", cfg.protected_after_ms)?;
            cfg.log_cap = o.num("log-cap-bytes", cfg.log_cap)?;
            cfg.artifact_cap = o.num("artifact-cap-bytes", cfg.artifact_cap)?;
            cfg.connection_deadline_ms =
                o.num("connection-deadline-ms", cfg.connection_deadline_ms)?;
            cfg.worker_stale_ms = o.num("worker-stale-ms", cfg.worker_stale_ms)?;
            cfg.max_queued_jobs = o.num("max-queued-jobs", cfg.max_queued_jobs)?;
            cfg.max_active_per_submitter =
                o.num("max-active-per-submitter", cfg.max_active_per_submitter)?;
            cfg.max_state_bytes = o.num("max-state-bytes", cfg.max_state_bytes)?;
            cfg.retain_terminal_jobs = o.num("retain-terminal-jobs", cfg.retain_terminal_jobs)?;
            cfg.hold_uncollected_ms = o.num("hold-uncollected-ms", cfg.hold_uncollected_ms)?;
            cfg.keep_ended_ms = o.num("keep-ended-ms", cfg.keep_ended_ms)?;
            cfg.attempt_grace_ms = o.num("attempt-grace-ms", cfg.attempt_grace_ms)?;
            for c in o.all("class-credit") {
                let (k, v) = c
                    .split_once('=')
                    .ok_or(format!("--class-credit {c:?}, want class=ms"))?;
                if !CLASSES.contains(&k) {
                    return Err(format!("bad-class: {k}"));
                }
                cfg.credits_ms.insert(
                    k.into(),
                    v.parse().map_err(|_| format!("--class-credit {c:?}"))?,
                );
            }
            done(server::serve(cfg, o.get("listen").unwrap_or("127.0.0.1:7411")))
        }
        #[cfg(not(windows))]
        "worker" => {
            let o = parse_opts(
                rest,
                &["config", CLIENT[0], CLIENT[1], CLIENT[2]],
                &["show-report"],
            )?;
            let config = Path::new(o.req("config")?);
            if !o.flag("show-report") {
                if let Ok(exe) = std::env::current_exe() {
                    worker::begin_update_trial(&exe);
                }
            }
            let cfg = worker::load_config(config)?;
            if o.flag("show-report") {
                let mut report = crate::self_report::SelfReport::last(&cfg.state_dir)?
                    .unwrap_or_else(|| crate::self_report::SelfReport::observe(&cfg, Default::default()));
                if report.disk_encrypted == "unknown" {
                    // This look may take a few seconds; the worker's own runs beside its work.
                    let (encrypted, laptop) = crate::self_report::look_at_drive(&cfg.state_dir);
                    report.disk_encrypted = encrypted.into();
                    report.laptop = laptop.unwrap_or(report.laptop);
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "sent_to_the_farm": report,
                        "last_machine_sample": crate::utilization::last(&cfg.state_dir)?,
                        "next_steps": report.next_steps(),
                    }))
                    .unwrap()
                );
                return Ok(0);
            }
            if cfg.governor.is_some() {
                governor::ensure_scope(&cfg.state_dir, &replay_args().unwrap_or_else(|| args.to_vec()))?;
            }
            let token_file = o.get("token-file").map(PathBuf::from);
            let (addr, token, key) = client(&o)?;
            done(worker::run_with_token_file(addr, key, token, token_file, cfg))
        }
        #[cfg(not(windows))]
        "doctor" => {
            let o = parse_opts(rest, &["config"], &[])?;
            let reports: Vec<(String, executor::Executor, String, bool, bool)> =
                match o.get("config") {
                    Some(f) => {
                        let cfg = worker::load_config(Path::new(f))?;
                        let governed = cfg.governor.is_some();
                        cfg.profiles
                            .into_iter()
                            .map(|(n, p)| {
                                (
                                    format!("profile {n}"),
                                    p.executor,
                                    p.network,
                                    p.cpuset,
                                    governed,
                                )
                            })
                            .collect()
                    }
                    // Host plus the runtimes actually on PATH, as the help
                    // says: probing an absent runtime made a healthy
                    // Podman-only box's bare doctor exit nonzero forever.
                    // A configured profile above still names its absent
                    // binary, because that profile cannot run jobs.
                    None => std::iter::once("host")
                        .chain(["podman", "docker"].into_iter().filter(|k| on_path(k)))
                        .map(|k| {
                            (
                                k.into(),
                                executor::Executor {
                                    kind: k.into(),
                                    ..Default::default()
                                },
                                "none".into(),
                                false,
                                false,
                            )
                        })
                        .collect(),
                };
            let mut healthy = true;
            // Under `--json` the report collects into one document,
            // and collecting is also what keeps a partway failure
            // clean: a governor config that won't resolve errors
            // after the storage lines, and lines printed already
            // would leave the error document trailing prose. Without
            // the flag each line prints as its probe finishes, as it
            // always did. The probes run in the same order either
            // way, so a missing tier is still the state as found.
            let mut collected: Vec<String> = Vec::new();
            let mut emit = |line: String| {
                if json {
                    collected.push(line);
                } else {
                    println!("{line}");
                }
            };
            if let Some(f) = o.get("config") {
                let cfg = worker::load_config(Path::new(f))?;
                if cfg.bundle_cache_bytes == 0 {
                    emit("bundle-cache: off (bundle_cache_bytes 0; every attempt fetches its bundle)".into());
                } else {
                    emit(format!(
                        "bundle-cache: quota {} bytes under {}/bundles (plaintext bundles persist until evicted or purged; checkouts and running setup are still outside job disk declarations)",
                        cfg.bundle_cache_bytes,
                        cfg.state_dir.display()
                    ));
                }
                // Read-only, and before the governed probe below may
                // create an absent state_dir: a missing tier is the
                // state as found, and no finding here is a failure.
                for line in doctor_storage::storage_lines(&cfg) {
                    emit(line);
                }
                if let Some(g) = &cfg.governor {
                    let (lines, ok) = governor::doctor_lines(
                        &g.resolve()?,
                        cfg.millicores(),
                        cfg.memory_bytes,
                        cfg.cpuset_wanted(),
                        &cfg.state_dir,
                    );
                    healthy &= ok;
                    for line in lines {
                        emit(line);
                    }
                }
            }
            if let Some(f) = o.get("config") {
                let cfg = worker::load_config(Path::new(f))?;
                for n in cfg.profiles.keys() {
                    match manifest::manifest_claim(&cfg, n) {
                        Ok(c) => emit(format!("profile {n}: manifest claim {} leased={} fingerprint={} (from config now; a running worker may differ until restart)", c.mode, c.leased, c.fingerprint)),
                        Err(e) => emit(format!("profile {n}: no manifest claim: {e} (from config now; a running worker may differ until restart)")),
                    }
                }
            }
            for (label, ex, network, cpuset, governed) in reports {
                let (lines, ok) = ex.doctor(&label, &network, cpuset, governed);
                healthy &= ok;
                for line in lines {
                    emit(line);
                }
            }
            if json {
                print(&json!({"schema": "farmd/doctor/v1", "healthy": healthy, "lines": collected}));
            }
            if healthy {
                Ok(0)
            } else {
                // The report is the answer, so the verdict rides in
                // the code rather than in an error that would print a
                // second document after it.
                eprintln!("farmd: doctor: a runtime above cannot run jobs (named in its report)");
                Ok(1)
            }
        }
        "submit" => done(submit(rest)),
        "status" => {
            let o = parse_opts(
                rest,
                &[
                    CLIENT[0],
                    CLIENT[1],
                    CLIENT[2],
                    CLIENT[3],
                    "job",
                    "graph",
                    "client-config",
                    "warn-hours",
                    "alert-hours",
                    "default-job-secs",
                ],
                &["queue-health"],
            )?;
            if o.flag("queue-health") {
                let mut policy = scheduler::QueueHealthPolicy::default();
                if let Some(w) = o.get("warn-hours") {
                    policy.warn_hours = w
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .ok_or_else(|| format!("bad --warn-hours {w:?}"))?;
                }
                if let Some(a) = o.get("alert-hours") {
                    policy.alert_hours = a
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .ok_or_else(|| format!("bad --alert-hours {a:?}"))?;
                }
                if let Some(s) = o.get("default-job-secs") {
                    policy.default_job_secs = s
                        .parse::<u64>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or_else(|| format!("bad --default-job-secs {s:?}"))?;
                }
                let q = backend(&o)?.queue()?;
                let qh = scheduler::evaluate_queue_health(&q, &policy, now_ms());
                print(&serde_json::to_value(&qh).unwrap());
                return Ok(0);
            }
            if let Some(graph_id) = o.get("graph") {
                print(&backend(&o)?.graph_status(graph_id)?);
                return Ok(0);
            }
            if let Some(job) = o.get("job") {
                print(&backend(&o)?.status(job)?);
                return Ok(0);
            }
            // Local client status (no --job): version, install state, tray
            // running, control mode, live user presence, and farm reachability.
            let d = default_install_defaults();
            let cfg_path = o
                .get("client-config")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(&d.config_dir).join("client.json"));
            let control_path = cfg_path
                .parent()
                .map(|p| p.join("control.json"))
                .unwrap_or_else(|| PathBuf::from(&d.config_dir).join("control.json"));
            let now = now_ms();
            let control = tray::ControlState::load(&control_path, now);
            let presence = tray::probe_user_presence(&control, now);
            let tray_running = tray::host().tray_running();
            let loaded_client = install::load_client(&cfg_path).ok();
            let server = loaded_client.as_ref().and_then(|c| c.client.server.clone());
            let installed_version = detect_existing_version(Path::new(&d.prefix));
            let health_summary = if cfg_path.is_file() {
                let mut ho = Opts::default();
                ho.0.insert(
                    "client-config".into(),
                    vec![cfg_path.to_string_lossy().into_owned()],
                );
                live_source(&ho)
                    .and_then(|(timeout, cfg, choice)| {
                        Ok(fetch_health(&choice, cfg.as_ref(), timeout)?.0)
                    })
                    .ok()
                    .map(|h| {
                        json!({
                            "reachable": h.backend.reachable,
                            "status": h.status,
                            "server_version": h.backend.version,
                            "summary": h.tray.summary,
                            "workers_online": h.workers.as_ref().map(|w| w.fresh),
                            "workers_total": h.workers.as_ref().map(|w| w.total),
                        })
                    })
            } else {
                None
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema": "farmd/client-status/v1",
                    "version": env!("CARGO_PKG_VERSION"),
                    "installed_version": installed_version,
                    "prefix": d.prefix,
                    "client_config": cfg_path.display().to_string(),
                    "server": server,
                    "tray_running": tray_running,
                    "control": {
                        "mode": control.mode,
                        "label": control.mode_label(now),
                        "paused_until_ms": control.paused_until_ms,
                    },
                    "presence": presence,
                    "health": health_summary,
                }))
                .unwrap()
            );
            Ok(0)
        }
        #[cfg(windows)]
        "release" if matches!(rest.first().map(String::as_str), Some("keygen" | "sign")) => {
            Err(windows_client_only("release keygen/sign"))
        }
        "hold" | "release" | "reorder" => done(queue_control(cmd, rest)),
        "cancel" => {
            let o = parse_opts(
                rest,
                &[CLIENT[0], CLIENT[1], CLIENT[2], CLIENT[3], "job"],
                &[],
            )?;
            let job = o.req("job")?.to_string();
            print(&backend(&o)?.cancel(&job)?);
            Ok(0)
        }
        #[cfg(not(windows))]
        "fleet" => {
            let (view, rest) = match rest.split_first() {
                Some((v, rest)) if !v.starts_with("--") => (v.as_str(), rest),
                _ => ("now", rest),
            };
            let mut options = CLIENT.to_vec();
            options.extend(["client-config", "state", "window", "category"]);
            let o = parse_opts(rest, &options, &["human"])?;
            let human = o.flag("human");
            if human && json {
                return Err("bad-options: --json and --human are mutually exclusive".into());
            }
            let body = server::FleetBody {
                view: view.into(),
                hours: match o.get("window").unwrap_or("24h") {
                    "24h" => 24,
                    "7d" => 168,
                    _ => return Err("bad-window: expected 24h or 7d".into()),
                },
                category: o.get("category").map(String::from),
            };
            // Scripts and the portal read the other views bare, so those stay
            // JSON unless a table is asked for.
            let show = |v: &serde_json::Value| -> Result<i32, String> {
                if human || (body.view == "summary" && !json) {
                    print!("{}", crate::fleet_text::text(&body.view, v)?);
                } else {
                    print(v);
                }
                Ok(0)
            };
            if let Some(state) = o.get("state") {
                return show(&server::local_fleet(Path::new(state), &body)?);
            }
            let BackendChoice::Reference { addr, key, token_file } = backend_choice(&o)? else {
                return Err("fleet: requires a reference server with an admin connection".into());
            };
            let token = read_token_file(Path::new(&token_file))?;
            let (reply, _) = request_with_deadline(
                &addr, &key, Some(&token), "fleet",
                serde_json::to_value(&body).map_err(|e| e.to_string())?,
                &[], Duration::from_secs(10),
            )?;
            show(&reply)
        }
        "memory-loss" => {
            let mut options = CLIENT.to_vec();
            options.extend(["client-config", "window", "job"]);
            let o = parse_opts(rest, &options, &[])?;
            if o.get("job").is_some() && o.get("window").is_some() {
                return Err("bad-options: --job and --window are mutually exclusive".into());
            }
            let hours = match o.get("window").unwrap_or("24h") {
                "24h" => 24,
                "7d" => 168,
                _ => return Err("bad-window: expected 24h or 7d".into()),
            };
            let BackendChoice::Reference { addr, key, token_file } = backend_choice(&o)? else {
                return Err("memory-loss: requires a reference server with an admin connection".into());
            };
            let token = read_token_file(Path::new(&token_file))?;
            let (body, _) = request_with_deadline(
                &addr, &key, Some(&token), "memory-loss",
                json!({"hours": hours, "job_id": o.get("job")}), &[], Duration::from_secs(10),
            )?;
            print(&body);
            Ok(0)
        }
        "queue" => {
            let mut options = CLIENT.to_vec();
            options.push("client-config");
            let o = parse_opts(rest, &options, &["explain", "active"])?;
            // --explain is accepted explicitly; explanations are always
            // in the records, whichever backend produced them.
            let result = match backend_choice(&o)? {
                BackendChoice::MachineService { endpoint } => {
                    let (jobs, worker, queued) =
                        crate::machine_service::client_fetch_jobs(&endpoint)?;
                    json!({"jobs": jobs, "worker_id": worker, "queued": queued})
                }
                choice if o.flag("active") => scheduler_for(choice)?.active_queue()?,
                choice => scheduler_for(choice)?.queue()?,
            };
            print(&result);
            Ok(0)
        }
        "wait" => {
            let o = parse_opts(
                rest,
                &[
                    CLIENT[0],
                    CLIENT[1],
                    CLIENT[2],
                    CLIENT[3],
                    "job",
                    "timeout-ms",
                ],
                &[],
            )?;
            let (job, timeout) = (o.req("job")?.to_string(), o.num("timeout-ms", 600_000)?);
            let body = backend(&o)?.wait(&job, timeout)?;
            print(&body);
            let state = body["job"]["state"].as_str().unwrap_or("");
            if state == "succeeded" {
                Ok(0)
            } else {
                // The job is already on stdout, so this can't also be
                // an error: under `--json` an error document after it
                // would make stdout unparseable exactly when a caller
                // most needs the job. The message and the code are
                // where they always were.
                eprintln!("farmd: job {job} ended {state}");
                Ok(1)
            }
        }
        "collect" => done(collect(rest)),
        // The table already refused an unknown name, and help and the
        // hidden helpers answered above, so this is the backstop for a
        // row nobody gave an arm: it reads as unknown rather than
        // doing nothing quietly.
        other => Err(unknown_command(other)),
    }
}

fn submit(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &[
            CLIENT[0],
            CLIENT[1],
            CLIENT[2],
            CLIENT[3],
            "idempotency-key",
            "label",
            "class",
            "placement",
            "profile",
            "oci-image",
            "cache",
            "bundle",
            "commit",
            "tree",
            "cpus",
            "cpu-millicores",
            "network",
            "classification",
            "approval-ref",
            "memory-bytes",
            "disk-bytes",
            "require",
            "timeout-secs",
            "max-attempts",
            "output",
            "category",
            "graph",
        ],
        &["exclusive"],
    )?;
    if let Some(graph_path) = o.get("graph") {
        let bytes =
            std::fs::read(graph_path).map_err(|e| format!("graph manifest {graph_path}: {e}"))?;
        let manifest: dag::GraphManifest = serde_json::from_slice(&bytes)
            .map_err(|e| format!("bad-graph-manifest: {graph_path}: {e}"))?;
        print(&backend(&o)?.submit_graph(&manifest)?);
        return Ok(());
    }
    let (input, blob) = match o.get("bundle") {
        Some(p) => (
            Input {
                kind: "git-bundle".into(),
                blob_sha256: None,
                commit: Some(o.req("commit")?.into()),
                tree: Some(o.req("tree")?.into()),
            },
            std::fs::read(p).map_err(|e| format!("bundle {p}: {e}"))?,
        ),
        None => (
            Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            vec![],
        ),
    };
    let idempotency_key: String = o.req("idempotency-key")?.into();
    let label: String = o.get("label").unwrap_or(&idempotency_key).into();
    let oci_image = o.get("oci-image").map(String::from);
    let mut caches: Vec<CacheRequest> = Vec::new();
    for raw in o.all("cache") {
        let (name, mode) = match raw.split_once(':') {
            Some((n, m)) => (n.to_string(), m.to_string()),
            None => (raw, "ro".into()),
        };
        caches.push(CacheRequest { name, mode });
    }
    let profile = match o.get("profile") {
        Some(p) => p.into(),
        None if oci_image.is_some() => shared::GENERIC_OCI_PROFILE.into(),
        None => o.req("profile")?.into(),
    };
    let spec = SubmitBody {
        idempotency_key,
        label,
        class: o.get("class").unwrap_or("ci").into(),
        profile,
        input,
        resources: Resources {
            cpus: match o.get("cpu-millicores") {
                Some(_) => o.num("cpu-millicores", 0)?.div_ceil(1000),
                None => o.num("cpus", 1)?,
            },
            cpu_millicores: match o.get("cpu-millicores") {
                Some(_) => Some(o.num("cpu-millicores", 0)?),
                None => None,
            },
            memory_bytes: o.num("memory-bytes", 0)?,
            disk_bytes: o.num("disk-bytes", 0)?,
            exclusive: o.flag("exclusive"),
        },
        requirements: o.all("require"),
        timeout_secs: o.num("timeout-secs", 3600)?,
        max_attempts: o.num("max-attempts", 3)?,
        outputs: o.all("output"),
        network: o.get("network").unwrap_or("none").into(),
        classification: o.get("classification").unwrap_or("undecided").into(),
        approval_ref: o.get("approval-ref").map(String::from),
        validate: None,
        placement: o.get("placement").unwrap_or("foreground").into(),
        category: o.get("category").map(String::from),
        oci_image,
        caches,
    };
    let answer = backend(&o)?.submit(&spec, &blob)?;
    if let Some(warning) = answer["warning"].as_str() {
        eprintln!("farmd: warning: {warning}");
    }
    print(&answer);
    Ok(())
}

fn collect(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &[CLIENT[0], CLIENT[1], CLIENT[2], CLIENT[3], "job", "out"],
        &[],
    )?;
    let (job, out) = (o.req("job")?.to_string(), o.req("out")?.to_string());
    print(&backend(&o)?.collect(&job, Path::new(&out))?);
    Ok(())
}

/// `farmd health`: diagnosis outside the `Scheduler` trait. Usage
/// (flags, format, timeout range, backend selection, an unreadable
/// `--config`/`--backend-config`, or either of those on Windows) is an
/// error, which the global `--json` turns into the error document
/// and nothing else; a failed backend fetch is an unavailable
/// snapshot, never a propagated raw error.
fn health_cli(rest: &[String]) -> Result<i32, String> {
    let o = parse_opts(
        rest,
        &[
            CLIENT[0],
            CLIENT[1],
            CLIENT[2],
            CLIENT[3],
            "format",
            "timeout-ms",
            "config",
            "client-config",
        ],
        &[],
    )?;
    if o.get("format").unwrap_or("json") != "json" {
        return Err(format!(
            "bad-format: {:?} (json only; the JSON carries tray.summary)",
            o.get("format").unwrap()
        ));
    }
    let timeout = health_timeout(&o)?;
    let cfg = worker_config(&o)?;
    let (snapshot, code) = fetch_health(&backend_choice(&o)?, cfg.as_ref(), timeout)?;
    println!("{}", serde_json::to_string_pretty(&snapshot).unwrap());
    Ok(code)
}

fn health_timeout(o: &Opts) -> Result<u64, String> {
    let timeout = o.num("timeout-ms", 2000)?;
    if !(100..=10_000).contains(&timeout) {
        return Err(format!("bad-timeout-ms: {timeout} (100..=10000)"));
    }
    Ok(timeout)
}

#[cfg(not(windows))]
fn worker_config(o: &Opts) -> Result<Option<shared::WorkerConfig>, String> {
    if let Some(c) = client_config(o)? {
        return c
            .worker_config
            .as_deref()
            .map(worker::load_config)
            .transpose();
    }
    o.get("config")
        .map(|f| worker::load_config(Path::new(f)))
        .transpose()
}

/// The same question where there's no worker to configure. A
/// `--config` on argv refuses by its presence, since quietly ignoring
/// one would leave a tray that looks configured and isn't. A
/// `worker_config` in client.json doesn't need a check here:
/// `install::validate_client` refuses it when `load_client` reads the
/// file, so what reaches this function never names one. The client
/// config is still read first all the same, which keeps a bad file or
/// a mixture refusing in the order Linux has.
#[cfg(windows)]
fn worker_config(o: &Opts) -> Result<Option<shared::WorkerConfig>, String> {
    if client_config(o)?.is_some() {
        return Ok(None);
    }
    if o.get("config").is_some() {
        return Err("windows-client-only: --config names this machine's worker, and there's no Windows worker".into());
    }
    Ok(None)
}

/// One health snapshot, shared by `health`, the dashboard's poll,
/// and `tray --once`, so the three surfaces can't disagree about
/// backend selection, deadlines, or what a failed fetch means. The
/// reference token file is read on every fetch, as `health` always
/// did: a rotated credential doesn't need a dashboard restart, and
/// an unreadable one is an unavailable snapshot rather than a crash.
fn fetch_health(
    choice: &BackendChoice,
    cfg: Option<&shared::WorkerConfig>,
    timeout: u64,
) -> Result<(health::Health, i32), String> {
    let (now, deadline) = (now_ms(), Instant::now() + Duration::from_millis(timeout));
    let local = health::local_snapshot(cfg, now)?;
    if let BackendChoice::MachineService { endpoint } = choice {
        return match crate::machine_service::client_fetch_health(
            endpoint,
            Duration::from_millis(timeout),
        ) {
            Ok(h) => {
                let code = match h.status.as_str() {
                    "ok" => 0,
                    "degraded" => 2,
                    _ => 3,
                };
                Ok((h, code))
            }
            Err(e) => Ok(health::snapshot(now, "machine-service", Err(e), local)),
        };
    }
    let (kind, sections) = match choice {
        #[cfg(not(windows))]
        BackendChoice::HtCondor(cfg) => (
            "htcondor",
            htcondor::HtCondorScheduler::new(cfg.clone()).health_snapshot(deadline, now, None),
        ),
        BackendChoice::Reference {
            addr,
            token_file,
            key,
        } => (
            "reference",
            read_token_file(Path::new(token_file)).and_then(|token| {
                let left = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                    .ok_or("overall deadline before connect")?;
                let (v, _) =
                    request_with_deadline(addr, key, Some(&token), "health", json!({}), &[], left)?;
                serde_json::from_value(v).map_err(|e| format!("malformed-health-response: {e}"))
            }),
        ),
        BackendChoice::MachineService { .. } => unreachable!(),
    };
    Ok(health::snapshot(now, kind, sections, local))
}

/// A replayed fixture, when one was named. A fixture beside a
/// backend, a config, or a timeout refuses, because a page that's
/// half replay and half live is the one thing the banner couldn't
/// describe, and a timeout a replay silently ignores — an
/// out-of-range one included — is an option that doesn't apply
/// being accepted anyway.
fn fixture_doc(o: &Opts) -> Result<Option<dashboard::Dashboard>, String> {
    let Some(f) = o.get("fixture") else {
        return Ok(None);
    };
    if o.get("config").is_some()
        || o.get("backend-config").is_some()
        || o.get("server").is_some()
        || o.get("token-file").is_some()
        || o.get("server-key").is_some()
        || o.get("timeout-ms").is_some()
        || o.get("client-config").is_some()
    {
        return Err(
            "bad-fixture: --fixture replays a saved snapshot, so it takes no \
             --config, no backend options, and no --timeout-ms beside it"
                .into(),
        );
    }
    let mut bytes = Vec::new();
    std::fs::File::open(f)
        .and_then(|file| file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("bad-fixture: {f}: {e}"))?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("bad-fixture: past 4 MiB, which no snapshot is".into());
    }
    Ok(Some(dashboard::fixture(&bytes)?))
}

/// The live options `health` takes, resolved once: a bad governor
/// block is a usage error at startup rather than a page that fails
/// every poll. Config edits need a restart, which the guide says. A
/// Windows client resolves no governor, since `worker_config` has
/// already refused the config one would live in and the config type
/// holds no such field there.
fn live_source(o: &Opts) -> Result<(u64, Option<shared::WorkerConfig>, BackendChoice), String> {
    let timeout = health_timeout(o)?;
    let cfg = worker_config(o)?;
    #[cfg(not(windows))]
    if let Some(g) = cfg.as_ref().and_then(|c| c.governor.as_ref()) {
        g.resolve()?;
    }
    Ok((timeout, cfg, backend_choice(o)?))
}

fn control_file_path(o: &Opts) -> Option<PathBuf> {
    if let Some(p) = o.get("control-file") {
        return Some(PathBuf::from(p));
    }
    if let Some(cc) = o.get("client-config") {
        return Path::new(cc).parent().map(|d| d.join("control.json"));
    }
    None
}

fn initial_control(o: &Opts, path: Option<&Path>) -> Result<tray::ControlState, String> {
    let now = now_ms();
    if let Some(mode) = o.get("mode") {
        let pause_mins = if mode == "paused" { Some(60) } else { None };
        return tray::ControlState::from_mode(mode, pause_mins, now);
    }
    Ok(path
        .map(|p| tray::ControlState::load(p, now))
        .unwrap_or_else(tray::ControlState::default_full))
}

fn fetch_live_jobs(choice: &BackendChoice, timeout: u64) -> crate::machine_service::WorkerJobs {
    if let BackendChoice::MachineService {
        endpoint: endpoint_path,
    } = choice
    {
        return crate::machine_service::client_fetch_jobs(endpoint_path).unwrap_or_default();
    }
    #[allow(irrefutable_let_patterns)]
    let BackendChoice::Reference {
        addr,
        token_file,
        key,
    } = choice
    else {
        return Default::default();
    };
    let Ok(token) = read_token_file(Path::new(token_file)) else {
        return Default::default();
    };
    let left = Duration::from_millis(timeout);
    let scoped =
        request_with_deadline(addr, key, Some(&token), "worker-jobs", json!({}), &[], left);
    let response = match scoped {
        Ok((ref view, _)) if view["worker_id"].is_string() => scoped,
        _ => request_with_deadline(
            addr,
            key,
            Some(&token),
            "queue",
            json!({"limit": 100, "offset": 0}),
            &[],
            left,
        )
        .or(scoped),
    };
    let Ok((v, _)) = response else {
        return Default::default();
    };
    let now = now_ms();
    let Some(entries) = v.get("jobs").and_then(|x| x.as_array()) else {
        return Default::default();
    };
    let mut rows = Vec::new();
    for entry in entries {
        let job = entry.get("job").unwrap_or(entry);
        let state = job.get("state").and_then(|x| x.as_str()).unwrap_or("");
        if !matches!(state, "running" | "queued") {
            continue;
        }
        let id = job
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let spec = job.get("spec");
        let label = spec
            .and_then(|s| s.get("label"))
            .or_else(|| job.get("label"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let profile = spec
            .and_then(|s| s.get("profile"))
            .or_else(|| job.get("profile"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let class = spec
            .and_then(|s| s.get("class"))
            .or_else(|| job.get("class"))
            .and_then(|x| x.as_str())
            .unwrap_or("batch")
            .to_string();
        let last_attempt = job
            .get("attempts")
            .and_then(|a| a.as_array())
            .and_then(|a| a.last());
        let worker = last_attempt
            .and_then(|a| a.get("worker"))
            .or_else(|| job.get("worker"))
            .and_then(|x| x.as_str())
            .map(str::to_string);
        let running_ms = last_attempt
            .and_then(|a| a.get("started_ms"))
            .and_then(|x| x.as_u64())
            .map(|started| now.saturating_sub(started))
            .or_else(|| job.get("running_ms").and_then(|x| x.as_u64()));
        let progress = job
            .get("progress")
            .and_then(|x| x.as_str())
            .map(str::to_string);
        let why = entry
            .get("why")
            .and_then(|x| x.as_str())
            .map(str::to_string);
        rows.push(dashboard::JobRow {
            id,
            label,
            profile,
            class,
            state: state.into(),
            worker,
            running_ms,
            progress,
            why,
            cpu_millicores: job
                .get("cpu_millicores")
                .and_then(|v| v.as_u64())
                .or_else(|| {
                    let resources = spec?.get("resources")?;
                    resources
                        .get("cpu_millicores")
                        .and_then(|v| v.as_u64())
                        .filter(|n| *n > 0)
                        .or_else(|| Some(resources.get("cpus")?.as_u64()?.saturating_mul(1000)))
                }),
            memory_bytes: job
                .get("memory_bytes")
                .or_else(|| spec?.get("resources")?.get("memory_bytes"))
                .and_then(|v| v.as_u64()),
            gpu: job.get("gpu").and_then(|v| v.as_bool()),
            started_ms: last_attempt
                .and_then(|a| a.get("started_ms"))
                .or_else(|| job.get("started_ms"))
                .and_then(|v| v.as_u64()),
            category: job
                .get("category")
                .or_else(|| spec?.get("category"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
        });
    }
    let worker = v["worker_id"].as_str().map(str::to_string);
    (rows, worker, v["queued"].as_u64())
}

fn fetch_tray_health(
    choice: &BackendChoice,
    cfg: Option<&shared::WorkerConfig>,
    timeout: u64,
) -> Result<(health::Health, Option<tray::LocalJobs>), String> {
    let (mut health, _) = fetch_health(choice, cfg, timeout)?;
    let mut jobs = None;
    if health.backend.reachable {
        let (rows, worker, queued) = fetch_live_jobs(choice, timeout);
        jobs = tray::LocalJobs::from_rows(&rows, worker.as_deref(), queued);
        if let Some(worker) = worker {
            let local_running = rows
                .iter()
                .filter(|row| {
                    row.state == "running" && row.worker.as_deref() == Some(worker.as_str())
                })
                .count() as u64;
            tray::apply_local_running_count(&mut health, local_running);
        } else if let Some(reported) = health
            .workers
            .as_ref()
            .map(|workers| workers.running_reported)
            .filter(|&count| count > 0)
        {
            tray::apply_running_summary(&mut health, reported, true);
        }
    }
    Ok((health, jobs))
}

fn pause_preview(
    choice: &BackendChoice,
    policy: &crate::policy::ModePolicy,
    timeout: u64,
) -> Vec<(String, String)> {
    let (rows, worker, _) = fetch_live_jobs(choice, timeout);
    let Some(worker) = worker else {
        return Vec::new();
    };
    let mut jobs: Vec<_> = rows
        .into_iter()
        .filter(|row| {
            row.state == "running"
                && row.worker.as_deref() == Some(worker.as_str())
                && policy.pause_behavior(&row.class, &row.profile)
                    == crate::policy::PauseBehavior::Requeue
        })
        .map(|row| {
            let label = clean_text(&row.label).replace(['\n', '\t'], " ");
            let description = format!("{label} ({})", row.class);
            (row.id, description)
        })
        .collect();
    jobs.sort_unstable();
    jobs.truncate(64);
    jobs
}

fn pause_warning(jobs: &[(String, String)]) -> String {
    let list = jobs
        .iter()
        .map(|(id, label)| format!("- {label} — {id}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Pausing now will stop and requeue {} time-sensitive farm job(s).\n{list}\n\nContinue?",
        jobs.len()
    )
}

fn fetch_live_log(choice: &BackendChoice, job_id: &str, timeout: u64) -> Result<String, String> {
    #[allow(irrefutable_let_patterns)]
    let BackendChoice::Reference {
        addr,
        token_file,
        key,
    } = choice
    else {
        return Err("logs are only available on the reference server".into());
    };
    let token = read_token_file(Path::new(token_file))?;
    let (_v, body) = request_with_deadline(
        addr,
        key,
        Some(&token),
        "get-log",
        json!({"job_id": job_id, "offset": 0}),
        &[],
        Duration::from_millis(timeout),
    )?;
    let text = String::from_utf8_lossy(&body);
    let max_chars = 64 * 1024;
    if text.len() > max_chars {
        Ok(format!(
            "…(showing last 64 KiB)…\n{}",
            &text[text.len() - max_chars..]
        ))
    } else {
        Ok(text.into_owned())
    }
}

type DashboardSetup = (
    dashboard::Provider,
    Option<dashboard::LogFetcher>,
    Option<PathBuf>,
);

/// The dashboard's snapshot source.
fn dashboard_provider_with_controls(
    o: &Opts,
    control: Arc<std::sync::Mutex<tray::ControlState>>,
    control_path: Option<PathBuf>,
) -> Result<DashboardSetup, String> {
    if let Some(mut doc) = fixture_doc(o)? {
        let initial = control.lock().unwrap().clone();
        doc.control = Some(initial);
        let shared_doc = Arc::new(doc);
        let ctrl = control.clone();
        return Ok((
            dashboard::Provider::Fixture(Box::new(move || {
                let mut d = (*shared_doc).clone();
                d.source = "fixture".into();
                d.control = Some(ctrl.lock().unwrap().effective(now_ms()));
                Ok(d)
            })),
            None,
            None,
        ));
    }
    let (timeout, cfg, choice) = live_source(o)?;
    let client = client_config(o)?;
    let server_target = match &choice {
        BackendChoice::Reference { addr, .. } => Some(addr.clone()),
        #[cfg(not(windows))]
        BackendChoice::HtCondor(_) => Some("HTCondor".into()),
        BackendChoice::MachineService { .. } => client
            .as_ref()
            .and_then(|c| c.server.clone())
            .or_else(|| Some("farmd-client service".into())),
    };
    let viewer_os_user = std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" })
        .ok()
        .filter(|s| !s.is_empty());
    let last_server_poll = std::sync::Mutex::new(None);
    #[cfg(not(windows))]
    let veto_file = cfg.as_ref().and_then(|c| c.veto_file.clone());
    #[cfg(windows)]
    let veto_file: Option<PathBuf> = None;
    let log_choice = choice.clone();
    let log_fetcher: dashboard::LogFetcher =
        Arc::new(move |job_id: &str| fetch_live_log(&log_choice, job_id, timeout));
    #[cfg(not(windows))]
    let storage = cfg.clone().map(dashboard::StorageProber::new);
    Ok((
        dashboard::Provider::Live(Box::new(move || {
            let (snapshot, _code) = fetch_health(&choice, cfg.as_ref(), timeout)?;
            #[cfg(not(windows))]
            let tiers = storage
                .as_ref()
                .map_or_else(dashboard::storage_not_configured, |p| p.snapshot());
            #[cfg(windows)]
            let tiers = dashboard::storage_not_configured();
            let mut d = dashboard::build(snapshot, cfg.as_ref(), tiers);
            d.server_target = server_target.clone();
            {
                let mut last = last_server_poll.lock().unwrap();
                if d.health.backend.reachable && !dashboard::health_busy(&d.health) {
                    *last = Some(d.health.generated_ms);
                }
                d.last_server_poll_ms = *last;
            }
            let now = now_ms();
            let cur_ctrl = if let Some(path) = &control_path {
                let loaded = tray::ControlState::load(path, now);
                *control.lock().unwrap() = loaded.clone();
                loaded
            } else {
                control.lock().unwrap().effective(now)
            };
            d.control = Some(cur_ctrl);
            d.mode_policy = control_path
                .as_deref()
                .map(crate::policy::ModePolicy::load_beside_control);
            if let BackendChoice::MachineService { endpoint } = &choice {
                d.install_scope = Some("machine".into());
                if let Ok(service) = crate::machine_service::read_endpoint(endpoint) {
                    d.install_scope = service.install_scope.or(d.install_scope);
                    d.worker_os_user = service.worker_os_user;
                }
                d.viewer_os_user = viewer_os_user.clone();
                if let Ok((current, policy, presence)) =
                    crate::machine_service::client_fetch_state(endpoint)
                {
                    d.user_presence = Some(tray::user_presence_from_snapshot(
                        &presence, &current, &policy, now,
                    ));
                    d.control = Some(current);
                    d.mode_policy = Some(policy);
                }
                d.update_status = endpoint
                    .parent()
                    .and_then(crate::machine_update::load_status);
            } else {
                d.install_scope = client.as_ref().and_then(|c| c.install_scope.clone());
            }
            if let Some(record_dir) = control_path.as_deref().and_then(Path::parent) {
                d.last_update = crate::self_update::load_recent_update_record(record_dir, now)
                    .filter(|rec| rec.to_version == env!("CARGO_PKG_VERSION"));
            }
            if d.health.backend.reachable {
                (d.job_rows, d.jobs_worker, d.jobs_queued) = fetch_live_jobs(&choice, timeout);
            }
            Ok(d)
        })),
        Some(log_fetcher),
        veto_file,
    ))
}

fn dashboard_opts(rest: &[String], extra: &[&str], bools: &[&str]) -> Result<Opts, String> {
    let mut allowed = vec![
        CLIENT[0],
        CLIENT[1],
        CLIENT[2],
        CLIENT[3],
        "config",
        "timeout-ms",
        "fixture",
        "client-config",
        "mode",
        "control-file",
    ];
    allowed.extend_from_slice(extra);
    parse_opts(rest, &allowed, bools)
}

fn use_installed_client(o: &mut Opts) {
    if o.get("fixture").is_some()
        || o.get("client-config").is_some()
        || CLIENT.iter().any(|k| o.get(k).is_some())
    {
        return;
    }
    let defaults = Opts::default();
    let installed = resolve_default_control_path(&defaults).with_file_name("client.json");
    if installed.is_file() {
        o.0.insert(
            "client-config".into(),
            vec![installed.to_string_lossy().into_owned()],
        );
    }
}

/// `farmd dashboard`: the loopback page, served until it's stopped.
fn dashboard_cli(rest: &[String]) -> Result<(), String> {
    let mut o = dashboard_opts(rest, &["listen"], &["handoff", "no-open"])?;
    use_installed_client(&mut o);
    let listen = o.get("listen").unwrap_or("127.0.0.1:0").to_string();
    let control_path = control_file_path(&o);
    let machine_endpoint = o
        .get("client-config")
        .and_then(|cc| install::load_client(Path::new(cc)).ok())
        .and_then(|c| c.client.machine_service_endpoint);
    let control = Arc::new(std::sync::Mutex::new(
        machine_endpoint
            .as_deref()
            .and_then(|ep| crate::machine_service::client_fetch_state(ep).ok())
            .map(|(c, _, _)| c)
            .unwrap_or(initial_control(&o, control_path.as_deref())?),
    ));
    let (provider, log_fetcher, veto_file) =
        dashboard_provider_with_controls(&o, control.clone(), control_path.clone())?;
    #[cfg(windows)]
    let _ = veto_file;
    let controls = dashboard::DashboardControls {
        control,
        control_path,
        machine_endpoint,
        #[cfg(not(windows))]
        veto_file,
        log_fetcher,
    };
    dashboard::serve_with_controls(provider, &listen, o.flag("handoff"), controls)
}

/// Hand a page to the reader's browser. One opener serves the tray's
/// dashboard click and the installer's walkthrough, because two
/// spellings would only drift about what a failure means. The URL
/// isn't in any refusal here, since both pages carry a single-use
/// handoff code in it.
///
/// Windows asks `ShellExecuteW`, which either finds a browser or says
/// it couldn't, and there's no child to wait on. Elsewhere a
/// successful `xdg-open` spawn is what can honestly be known: waiting
/// for it could block a tray click, or the installer's own server,
/// behind a browser that's still starting, so a thread reaps it and
/// its exit status isn't a verdict about the page.
#[cfg(not(windows))]
fn create_handoff_redirect_file(url: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    let uid = unsafe { libc::geteuid() };
    let base_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("farmd-open"))
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state/farmd/tmp"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join(format!("farmd-open-{uid}")));
    std::fs::create_dir_all(&base_dir)
        .map_err(|e| format!("open-url-failed: redirect dir {}: {e}", base_dir.display()))?;
    std::fs::set_permissions(&base_dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("open-url-failed: chmod {}: {e}", base_dir.display()))?;
    let meta = std::fs::symlink_metadata(&base_dir)
        .map_err(|e| format!("open-url-failed: stat {}: {e}", base_dir.display()))?;
    if meta.file_type().is_symlink() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return Err(format!(
            "open-url-failed: unsafe redirect dir {}",
            base_dir.display()
        ));
    }
    let nonce = dashboard::mint_token()?;
    let file_path = base_dir.join(format!("open-{}.html", &nonce[..16]));
    let js_url = serde_json::to_string(url).map_err(|e| format!("open-url-failed: {e}"))?;
    let html_url = url
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let doc = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"refresh\" content=\"0;url={html_url}\">\
         <title>Opening farmd…</title></head>\
         <body><script>window.location.replace({js_url});</script></body></html>\n"
    );
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file_path)
        .map_err(|e| format!("open-url-failed: create {}: {e}", file_path.display()))?;
    std::io::Write::write_all(&mut f, doc.as_bytes())
        .map_err(|e| format!("open-url-failed: write {}: {e}", file_path.display()))?;
    Ok(file_path)
}

fn open_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::win32::open_url(url)
    }
    #[cfg(not(windows))]
    {
        // Never pass URLs carrying a #code= or #token= secret directly in
        // xdg-open's argv (visible in /proc/<pid>/cmdline — HIGH-7). Write a
        // short-lived mode-0600 redirect HTML file in a mode-0700 dir instead.
        let (target, cleanup) = if url.contains('#') {
            let redirect_path = create_handoff_redirect_file(url)?;
            let target = format!("file://{}", redirect_path.display());
            (target, Some(redirect_path))
        } else {
            (url.to_string(), None)
        };
        let mut opener = std::process::Command::new("xdg-open")
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                if let Some(ref p) = cleanup {
                    let _ = std::fs::remove_file(p);
                }
                format!(
                    "open-url-failed: couldn't start xdg-open, so no browser took the page: {e}"
                )
            })?;
        std::thread::spawn(move || {
            let _ = opener.wait();
            if let Some(p) = cleanup {
                std::thread::sleep(Duration::from_secs(15));
                let _ = std::fs::remove_file(p);
            }
        });
        Ok(())
    }
}

/// The tray's own options, minus the ones only a tray takes, for the
/// dashboard a click starts. `--detach-console` is the one that
/// matters in practice: the Windows launcher passes it, the dashboard
/// doesn't take it, and passing it through would kill the child on an
/// unknown option before it ever listened. Values ride along with
/// their option even when they look like flags, since `--token-file
/// --detach-console` names a file, however odd a name that is. The
/// arguments have already been through `parse_opts`, so every option
/// here is a known bool or carries a value.
fn dashboard_args(rest: &[String]) -> Vec<String> {
    let mut args = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--once" | "--stream" | "--detach-console" => i += 1,
            "--polls" => i += 2,
            _ => {
                args.push(rest[i].clone());
                if let Some(value) = rest.get(i + 1) {
                    args.push(value.clone());
                }
                i += 2;
            }
        }
    }
    args
}

enum TraySource {
    Fixture(Box<health::Health>),
    Live(Box<(u64, Option<shared::WorkerConfig>, BackendChoice)>),
}

fn tray_source(o: &Opts) -> Result<TraySource, String> {
    if let Some(doc) = fixture_doc(o)? {
        return Ok(TraySource::Fixture(Box::new(doc.health)));
    }
    Ok(TraySource::Live(Box::new(live_source(o)?)))
}

fn autostart_stub_path() -> PathBuf {
    let d = default_install_defaults();
    #[cfg(windows)]
    {
        PathBuf::from(&d.units_dir).join("farmd-tray.cmd")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(&d.units_dir)
            .join("graphical-session.target.wants")
            .join("farmd-tray.service")
    }
}

fn toggle_autostart(launcher_dir: Option<&Path>) -> bool {
    let stub = autostart_stub_path();
    if stub.exists() || stub.is_symlink() {
        let _ = std::fs::remove_file(&stub);
        return false;
    }
    let Some(dir) = launcher_dir else {
        return false;
    };
    #[cfg(windows)]
    {
        let launcher = dir.join("farmd-tray.cmd");
        if launcher.is_file() && install::batch_path(&launcher, "tray-launcher").is_ok() {
            if let Some(parent) = stub.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let body = install::tray_stub(&launcher);
            return std::fs::write(&stub, body).is_ok();
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        let unit = PathBuf::from(&default_install_defaults().units_dir).join("farmd-tray.service");
        if unit.is_file() {
            if let Some(parent) = stub.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            return std::os::unix::fs::symlink(&unit, &stub).is_ok();
        }
        false
    }
}

/// `farmd tray`: the typed state with `--once`, JSON lines with
/// `--stream`, and this platform's tray without either — the Linux
/// StatusNotifierItem, or `Shell_NotifyIconW` on Windows.
fn tray_cli(rest: &[String]) -> Result<(), String> {
    let mut o = dashboard_opts(
        rest,
        &["polls", "invoke"],
        &["once", "dump-menu", "stream", "detach-console"],
    )?;
    use_installed_client(&mut o);
    if o.flag("stream") && !o.flag("once") && !o.flag("dump-menu") && o.get("invoke").is_none() {
        return tray_stream(&o);
    }
    if o.get("polls").is_some() && !o.flag("stream") {
        return Err("bad-polls: --polls bounds --stream, so it needs it".into());
    }
    let control_path = control_file_path(&o);
    let launcher_dir = o
        .get("client-config")
        .and_then(|cc| Path::new(cc).parent().map(Path::to_path_buf));
    let tray_client_cfg = o
        .get("client-config")
        .and_then(|cc| install::load_client(Path::new(cc)).ok());
    let machine_endpoint = tray_client_cfg
        .as_ref()
        .and_then(|c| c.client.machine_service_endpoint.clone());
    #[cfg(windows)]
    let _machine_tray_lock = if machine_endpoint.is_some()
        && !o.flag("once")
        && !o.flag("dump-menu")
        && o.get("invoke").is_none()
    {
        match crate::win32::MachineTrayLock::acquire()
            .map_err(|e| format!("machine tray lock: {e}"))?
        {
            Some(lock) => Some(lock),
            None => return Ok(()),
        }
    } else {
        None
    };
    let mut control = machine_endpoint
        .as_deref()
        .and_then(|ep| crate::machine_service::client_fetch_state(ep).ok())
        .map(|(c, _, _)| c)
        .unwrap_or(initial_control(&o, control_path.as_deref())?);
    let autostart_enabled = launcher_dir.as_ref().map(|_| {
        let p = autostart_stub_path();
        p.exists() || p.is_symlink()
    });
    if let Some(invoked) = o.get("invoke") {
        let norm = invoked.trim().to_ascii_lowercase();
        let action = match norm.as_str() {
            "open-dashboard" | "open farmd dashboard" => "open-dashboard",
            "mode-full" | "mode: full" | "full" => "mode-full",
            "mode-full-now" | "full now" => "mode-full-now",
            "mode-light" | "mode: light" | "light" => "mode-light",
            "resume" | "resume farm jobs" => "resume",
            "pause-1h" | "pause for 1 hour" | "pause now for 1 hour" => "pause-1h",
            "pause-4h" | "pause for 4 hours" | "pause now for 4 hours" => "pause-4h",
            "pause-forever" | "pause until resumed" | "pause now until resumed" => "pause-forever",
            "drain-forever" | "drain then pause" => "drain-forever",
            "autostart-toggle" | "start on login" => "autostart-toggle",
            "uninstall" | "uninstall farmd..." => "uninstall",
            "quit-tray" | "quit farmd" | "quit" => "quit-tray",
            "refresh" | "refresh farm status" => "refresh",
            other => {
                return Err(format!("unknown-tray-action: {other:?}"));
            }
        };
        let now = now_ms();
        #[cfg(windows)]
        {
            if crate::tray_windows::send_action_to_running_tray(action) {
                match action {
                    "quit-tray" => {
                        crate::tray_windows::close_existing_tray();
                    }
                    "mode-full" | "mode-light" | "resume" | "drain-forever" => {
                        control.apply_action(action, now);
                        if let Some(path) = &control_path {
                            control.save(path)?;
                        }
                    }
                    _ => {}
                }
                println!(
                    "{}",
                    json!({"invoked": action, "ok": true, "via": "running-tray"})
                );
                return Ok(());
            }
        }
        match action {
            "open-dashboard" => {
                let mut args = dashboard_args(rest);
                if let Some(pos) = args.iter().position(|a| a == "--invoke") {
                    args.drain(pos..(pos + 2).min(args.len()));
                }
                open_dashboard(&args);
                println!("{}", json!({"invoked": action, "ok": true}));
            }
            "autostart-toggle" => {
                let enabled = toggle_autostart(launcher_dir.as_deref());
                println!(
                    "{}",
                    json!({"invoked": action, "autostart_enabled": enabled})
                );
            }
            "quit-tray" => {
                #[cfg(windows)]
                crate::tray_windows::close_existing_tray();
                println!("{}", json!({"invoked": action, "ok": true}));
            }
            "uninstall" => {
                if let Ok(exe) = std::env::current_exe() {
                    #[cfg(windows)]
                    crate::win32::disable_std_handle_inheritance();
                    let mut cmd = std::process::Command::new(exe);
                    cmd.args(["install", "gui", "--uninstall"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
                    }
                    let _ = cmd.spawn();
                }
                println!("{}", json!({"invoked": action, "ok": true}));
            }
            "refresh" => {
                println!("{}", json!({"invoked": action, "ok": true}));
            }
            _ => {
                if let Some(ref ep) = machine_endpoint {
                    let updated = crate::machine_service::client_send_control(ep, action)?;
                    println!("{}", json!({"invoked": action, "control": updated}));
                } else {
                    let changed = if action == "mode-full-now" {
                        let policy = control_path
                            .as_deref()
                            .map(crate::policy::ModePolicy::load_beside_control)
                            .unwrap_or_default();
                        control.request_full_now(tray::host().presence_signals(), &policy, now)
                    } else {
                        control.apply_action(action, now)
                    };
                    if !changed {
                        return Err("full-now-requires-presence".into());
                    }
                    if let Some(path) = &control_path {
                        control.save(path)?;
                        let _ = tray::publish_presence_beside(path, &control, now);
                    }
                    println!("{}", json!({"invoked": action, "control": control}));
                }
            }
        }
        return Ok(());
    }
    if !o.flag("once") && !o.flag("dump-menu") {
        if let Ok(exe) = std::env::current_exe() {
            crate::self_update::cleanup_prev_binary(&exe);
        }
        let mut adapter = tray::platform()?;
        let source = tray_source(&o)?;
        let loaded_client_cfg = o
            .get("client-config")
            .and_then(|cc| install::load_client(Path::new(cc)).ok());
        let _tunnel = loaded_client_cfg.as_ref().and_then(|cfg| {
            let server = cfg.client.server.clone()?;
            let tunnel = cfg.client.ssh_tunnel.clone()?;
            Some(SshTunnelSupervisor::start(server, tunnel))
        });
        // Periodic background auto-update for the tray client (Windows/Linux).
        if let (Some(cc_path), Some(cfg)) = (o.get("client-config"), loaded_client_cfg.as_ref()) {
            if cfg.client.machine_service_endpoint.is_some() {
                // The service updates the shared binary; follow it.
                if let Ok(exe) = std::env::current_exe() {
                    let cc = PathBuf::from(cc_path);
                    crate::machine_update::watch_binary(exe, move |exe| relaunch_tray(exe, &cc));
                }
            } else if cfg.client.auto_update && cfg.client.release_keys.is_empty() {
                eprintln!(
                    "farmd tray: auto-update skipped (no offline release_keys pinned in client.json)"
                );
            } else if cfg.client.auto_update {
                if let (Some(server), Some(server_key), Some(token_file)) = (
                    cfg.client.server.clone(),
                    cfg.client.server_key.clone(),
                    cfg.client.token_file.clone(),
                ) {
                    let release_keys = cfg.client.release_keys.clone();
                    let cc_buf = PathBuf::from(cc_path);
                    let rec_dir = cc_buf
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| PathBuf::from("."));
                    let interval = update_check_interval();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(15));
                        loop {
                            if let (Ok(exe), Ok(tok)) =
                                (std::env::current_exe(), read_token_file(&token_file))
                            {
                                match crate::self_update::check_and_apply(
                                    &server,
                                    &server_key,
                                    &release_keys,
                                    &tok,
                                    &token_file,
                                    &exe,
                                    &rec_dir,
                                    env!("CARGO_PKG_VERSION"),
                                    Duration::from_secs(15),
                                ) {
                                    Ok(Some(rec)) => {
                                        eprintln!(
                                            "farmd tray: updated {} -> {}; relaunching",
                                            rec.from_version, rec.to_version
                                        );
                                        #[cfg(windows)]
                                        {
                                            if let Some(prefix) =
                                                exe.parent().and_then(Path::parent)
                                            {
                                                crate::win32::register_windows_uninstall_entry(
                                                    prefix,
                                                    &rec.to_version,
                                                );
                                            }
                                        }
                                        relaunch_tray(&exe, &cc_buf);
                                        return;
                                    }
                                    Ok(None) => {}
                                    Err(e) => {
                                        eprintln!("farmd tray: auto-update skipped/failed: {e}");
                                    }
                                }
                            }
                            std::thread::sleep(interval);
                        }
                    });
                }
            }
        }
        let args = dashboard_args(rest);
        let mut open = move || open_dashboard(&args);
        #[cfg(not(windows))]
        let veto_file = match &source {
            TraySource::Live(live) => live.1.as_ref().and_then(|c| c.veto_file.clone()),
            TraySource::Fixture(_) => None,
        };
        #[cfg(windows)]
        if o.flag("detach-console") {
            crate::win32::detach_console();
        }
        let shared_ctrl = Arc::new(std::sync::Mutex::new(control));
        let shared_auto = Arc::new(std::sync::Mutex::new(autostart_enabled));
        // Fast 1.5-second presence publisher thread so Windows keyboard/mouse
        // input transitions presence.json to Light within 2 seconds without
        // waiting for the 5-second server health poll.
        let presence_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let presence_thread = if let Some(ep) = machine_endpoint.clone() {
            let stop = presence_stop.clone();
            let ctrl_ref = shared_ctrl.clone();
            let sid = crate::machine_service::current_session_id();
            Some(
                std::thread::Builder::new()
                    .name("presence-bridge".into())
                    .spawn(move || {
                        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                            let signals = tray::host().presence_signals();
                            let _ =
                                crate::machine_service::client_report_presence(&ep, sid, signals);
                            if let Ok((cur, _, _)) = crate::machine_service::client_fetch_state(&ep)
                            {
                                *ctrl_ref.lock().unwrap() = cur;
                            }
                            for _ in 0..15 {
                                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                                    return;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                        }
                    })
                    .ok(),
            )
        } else {
            control_path.clone().map(|p| {
                let stop = presence_stop.clone();
                let ctrl_ref = shared_ctrl.clone();
                std::thread::Builder::new()
                    .name("presence-poll".into())
                    .spawn(move || {
                        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                            let now = now_ms();
                            let cur = tray::ControlState::load(&p, now);
                            *ctrl_ref.lock().unwrap() = cur.clone();
                            let _ = tray::publish_presence_beside(&p, &cur, now);
                            for _ in 0..15 {
                                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                                    return;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                        }
                    })
                    .ok()
            })
        };
        let poll_ctrl = shared_ctrl.clone();
        let poll_auto = shared_auto.clone();
        let poll_path = control_path.clone();
        let poll_ep = machine_endpoint.clone();
        let update_notice = tray_client_cfg
            .as_ref()
            .filter(|_| poll_ep.is_some())
            .and_then(|cfg| self_update_notice(&cfg.client));
        let pause_source = match &source {
            TraySource::Live(live) => Some((live.0, live.2.clone())),
            TraySource::Fixture(_) => None,
        };
        let mut poll = move || {
            let now = now_ms();
            let (cur, pol, presence) = if let Some(ref ep) = poll_ep {
                if let Ok((c, p, snap)) = crate::machine_service::client_fetch_state(ep) {
                    *poll_ctrl.lock().unwrap() = c.clone();
                    let observed = tray::user_presence_from_snapshot(&snap, &c, &p, now);
                    (c, p, observed)
                } else {
                    let ctrl = poll_ctrl.lock().unwrap().effective(now);
                    let pol = crate::policy::ModePolicy::default();
                    let presence = tray::probe_user_presence_with_policy(&ctrl, &pol, now);
                    (ctrl, pol, presence)
                }
            } else if let Some(path) = &poll_path {
                let loaded = tray::ControlState::load(path, now);
                let pol = crate::policy::ModePolicy::load_beside_control(path);
                *poll_ctrl.lock().unwrap() = loaded.clone();
                let snap = tray::publish_presence_beside(path, &loaded, now);
                let observed = snap
                    .as_ref()
                    .map(|snap| tray::user_presence_from_snapshot(snap, &loaded, &pol, now))
                    .unwrap_or_else(|| tray::probe_user_presence_with_policy(&loaded, &pol, now));
                (loaded, pol, observed)
            } else {
                let ctrl = poll_ctrl.lock().unwrap().effective(now);
                let pol = crate::policy::ModePolicy::default();
                let observed = tray::probe_user_presence_with_policy(&ctrl, &pol, now);
                (ctrl, pol, observed)
            };
            let auto = *poll_auto.lock().unwrap();
            match &source {
                TraySource::Fixture(h) => Ok((
                    tray::state_with_control_policy_and_presence(
                        h,
                        &cur,
                        &pol,
                        auto,
                        Some(presence),
                        now,
                    ),
                    dashboard::health_busy(h),
                )),
                TraySource::Live(live) => {
                    let (timeout, cfg, choice) = &**live;
                    fetch_tray_health(choice, cfg.as_ref(), *timeout).map(|(h, jobs)| {
                        let mut state = tray::state_with_control_policy_and_presence(
                            &h,
                            &cur,
                            &pol,
                            auto,
                            Some(presence),
                            now,
                        );
                        if let Some(jobs) = &jobs {
                            tray::add_local_jobs(&mut state, jobs);
                        }
                        if let Some(notice) = update_notice {
                            tray::add_update_notice(&mut state, notice);
                        }
                        (state, dashboard::health_busy(&h))
                    })
                }
            }
        };
        let mut on_action = move |act: &str| -> bool {
            let now = now_ms();
            if act == "uninstall" {
                if let Ok(exe) = std::env::current_exe() {
                    let mut cmd = std::process::Command::new(exe);
                    cmd.args(["install", "gui", "--uninstall"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        cmd.creation_flags(CREATE_NO_WINDOW);
                    }
                    let _ = cmd.spawn();
                }
                return false;
            }
            if act == "autostart-toggle" {
                let next = toggle_autostart(launcher_dir.as_deref());
                *shared_auto.lock().unwrap() = Some(next);
                return true;
            }
            let mut pause_requeues = None;
            if act.starts_with("pause-") {
                if let Some((timeout, choice)) = &pause_source {
                    let policy = machine_endpoint
                        .as_deref()
                        .and_then(|ep| {
                            crate::machine_service::client_fetch_state(ep)
                                .ok()
                                .map(|(_, policy, _)| policy)
                        })
                        .or_else(|| {
                            control_path
                                .as_deref()
                                .map(crate::policy::ModePolicy::load_beside_control)
                        })
                        .unwrap_or_default();
                    let jobs = pause_preview(choice, &policy, *timeout);
                    if !jobs.is_empty() {
                        #[cfg(windows)]
                        let confirmed =
                            Some(crate::tray_windows::confirm_pause(&pause_warning(&jobs)));
                        #[cfg(not(windows))]
                        let confirmed = match confirm_pause_desktop(&jobs) {
                            Ok(confirmed) => Some(confirmed),
                            Err(e) => {
                                eprintln!("farmd tray: {e}; pausing with all jobs frozen");
                                None
                            }
                        };
                        if let Some(confirmed) = confirmed {
                            if !confirmed || pause_preview(choice, &policy, *timeout) != jobs {
                                return false;
                            }
                            pause_requeues = Some(tray::PauseRequeues::Listed(
                                jobs.into_iter().map(|(id, _)| id).collect(),
                            ));
                        }
                    }
                }
            }
            if let Some(ref ep) = machine_endpoint {
                if let Ok(updated) = crate::machine_service::client_send_pause_control(
                    ep,
                    act,
                    pause_requeues.as_ref(),
                ) {
                    *shared_ctrl.lock().unwrap() = updated;
                    return true;
                }
                return false;
            }
            let mut guard = shared_ctrl.lock().unwrap();
            let changed = if act == "mode-full-now" {
                let policy = control_path
                    .as_deref()
                    .map(crate::policy::ModePolicy::load_beside_control)
                    .unwrap_or_default();
                guard.request_full_now(tray::host().presence_signals(), &policy, now)
            } else {
                guard.apply_action(act, now)
            };
            if changed {
                guard.pause_requeues = pause_requeues;
                if let Some(path) = &control_path {
                    let _ = guard.save(path);
                    let _ = tray::publish_presence_beside(path, &guard, now);
                }
                #[cfg(not(windows))]
                if let Some(veto) = &veto_file {
                    tray::sync_veto_file(veto, &guard, now);
                }
                return true;
            }
            false
        };
        let res = tray::run_loop_with_actions(
            adapter.as_mut(),
            &mut poll,
            None,
            &mut open,
            &mut on_action,
        );
        presence_stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(Some(handle)) = presence_thread {
            let _ = handle.join();
        }
        close_dashboard();
        return res;
    }
    let fetched = match tray_source(&o)? {
        TraySource::Fixture(health) => Ok((*health, None)),
        TraySource::Live(live) => {
            let (timeout, cfg, choice) = *live;
            fetch_tray_health(&choice, cfg.as_ref(), timeout)
        }
    };
    let now = now_ms();
    control = control.effective(now);
    let pol = control_path
        .as_deref()
        .map(crate::policy::ModePolicy::load_beside_control)
        .unwrap_or_default();
    let state = match fetched {
        Ok((health, jobs)) => {
            let mut state = tray::state_with_control_and_policy(
                &health,
                &control,
                &pol,
                autostart_enabled,
                now,
            );
            if let Some(jobs) = &jobs {
                tray::add_local_jobs(&mut state, jobs);
            }
            state
        }
        Err(_) => tray::unavailable(dashboard::SNAPSHOT_FAILED, now),
    };
    if o.flag("dump-menu") {
        let theme = tray::host().theme_name();
        println!("theme: {theme}");
        println!("tooltip: {}", state.tooltip);
        println!("icon: {} ({})", state.icon, state.color);
        if let Some(ref p) = state.presence {
            match p.idle_ms {
                Some(ms) => println!("presence: {} ({ms} ms) — {}", p.state, p.label),
                None => println!("presence: {}", p.state),
            }
        }
        for m in &state.menu {
            let checked = m.label.starts_with("✓ ");
            let flags = match (m.enabled, m.default, checked) {
                (false, _, _) => "[disabled]",
                (true, true, _) => "[default]",
                (true, false, true) => "[checked]",
                (true, false, false) => "[enabled]",
            };
            println!("{flags:10} {:18} {}", m.id, m.label);
        }
        return Ok(());
    }
    println!("{}", serde_json::to_string_pretty(&state).unwrap());
    Ok(())
}

fn resolve_default_control_path(o: &Opts) -> PathBuf {
    if let Some(p) = control_file_path(o) {
        return p;
    }
    let m = machine_install_defaults();
    let m_cfg = PathBuf::from(&m.config_dir).join("client.json");
    if m_cfg.is_file() {
        return PathBuf::from(&m.config_dir).join("control.json");
    }
    let d = default_install_defaults();
    PathBuf::from(&d.config_dir).join("control.json")
}

/// Seconds between self-update checks, from `FARMD_UPDATE_CHECK_SECS`.
fn update_check_interval() -> Duration {
    let secs = std::env::var("FARMD_UPDATE_CHECK_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(crate::self_update::UPDATE_CHECK_INTERVAL_SECS);
    Duration::from_secs(secs)
}

/// Replace this tray process with one running the binary now at `exe`.
fn relaunch_tray(exe: &Path, client_config: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        crate::win32::disable_std_handle_inheritance();
        let spawned = std::process::Command::new(exe)
            .args(["tray", "--client-config"])
            .arg(client_config)
            .arg("--detach-console")
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_ok() {
            crate::tray_windows::close_existing_tray();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = client_config;
        if let Err(e) = crate::self_update::reexec_self(exe) {
            eprintln!("farmd tray: {e}");
        }
    }
}

/// `farmd machine-service`: runs the privileged all-users client bridge
/// service (Windows `farmd-client` SCM service or foreground bridge).
fn machine_service_cli(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &["client-config", "endpoint-file", "listen"],
        &["foreground", "manage-wsl-priority"],
    )?;
    let default_cfg =
        machine_service_config_path(Path::new(&machine_install_defaults().config_dir));
    let cfg_path = o
        .get("client-config")
        .map(PathBuf::from)
        .unwrap_or(default_cfg);
    let config_dir = cfg_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // Counted before anything that a bad release could fail at.
    let exe = std::env::current_exe().ok();
    let rolled_back = exe
        .as_deref()
        .is_some_and(|exe| crate::machine_update::begin(exe, &config_dir));
    let cfg = install::load_client(&cfg_path)?;
    let control_path = config_dir.join("control.json");
    let endpoint_path = o
        .get("endpoint-file")
        .map(PathBuf::from)
        .unwrap_or_else(|| machine_endpoint_path(&config_dir));
    let listen = o.get("listen").unwrap_or("127.0.0.1:0").to_string();
    let addr = cfg
        .client
        .server
        .clone()
        .ok_or("machine-service: service.json missing server")?;
    let key = cfg
        .client
        .server_key
        .clone()
        .ok_or("machine-service: service.json missing server_key")?;
    let token_file = cfg
        .client
        .token_file
        .clone()
        .ok_or("machine-service: service.json missing token_file")?;
    let choice = BackendChoice::Reference {
        addr: addr.clone(),
        token_file: token_file.to_string_lossy().into_owned(),
        key: key.clone(),
    };
    let job_choice = choice.clone();
    let jobs: crate::machine_service::JobsFetcher =
        Arc::new(move || fetch_live_jobs(&job_choice, 2000));
    let fetcher: crate::machine_service::HealthFetcher =
        Arc::new(move || fetch_health(&choice, None, 4000).map(|(h, _)| h));

    if let Some(exe) = exe.clone() {
        if !rolled_back {
            crate::machine_update::spawn_confirmation(exe.clone(), endpoint_path.clone());
            crate::machine_update::MachineUpdater {
                exe,
                config_dir: config_dir.clone(),
                server: addr,
                server_key: key,
                token_file,
                release_keys: cfg.client.release_keys.clone(),
                auto_update: cfg.client.auto_update,
            }
            .spawn(update_check_interval());
        }
    }

    #[cfg(windows)]
    if !o.flag("foreground") {
        let listen_c = listen.clone();
        let ctrl_c = control_path.clone();
        let ep_c = endpoint_path.clone();
        let f_c = fetcher.clone();
        let manage_wsl_priority = o.flag("manage-wsl-priority");
        let machine_install = cfg.client.install_scope.as_deref() == Some("machine")
            && crate::machine_service::current_session_id() == 0
            && crate::win32::is_process_elevated();
        return crate::win32::run_windows_service_main(
            crate::machine_service::WINDOWS_SERVICE_NAME,
            move |stop| {
                // Only a service that has reported itself running gets the
                // Service Control Manager's restart action.
                if let Some(exe) = exe.as_ref().filter(|_| rolled_back) {
                    crate::machine_update::restart_service(exe);
                }
                crate::machine_service::serve_bridge(
                    &listen_c,
                    ctrl_c,
                    ep_c,
                    f_c,
                    jobs,
                    stop,
                    crate::machine_service::BridgePresence::machine(
                        manage_wsl_priority && crate::win32::is_process_elevated(),
                    )
                    .with_session_trays(exe.filter(|_| machine_install)),
                )
            },
        );
    }
    if let Some(exe) = exe.filter(|_| rolled_back) {
        crate::machine_update::restart_service(&exe);
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::machine_service::serve_bridge(
        &listen,
        control_path,
        endpoint_path,
        fetcher,
        jobs,
        stop,
        crate::machine_service::BridgePresence::machine(false),
    )
}

fn installed_wsl_priority(
    control_path: &Path,
) -> Option<crate::machine_service::WslVmPriorityStatus> {
    let endpoint = machine_endpoint_path(control_path.parent()?);
    crate::machine_service::client_fetch_wsl_priority(&endpoint)
        .ok()
        .flatten()
}

/// `farmd mode full [--now] | light | pause [1h|4h|forever] | drain | resume [--control-file FILE]`
fn confirm_pause_cli(jobs: &[(String, String)]) -> bool {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return false;
    }
    eprint!("{} [y/N] ", pause_warning(jobs));
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(not(windows))]
fn confirm_pause_desktop(jobs: &[(String, String)]) -> Result<bool, String> {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err("no graphical session for a pause confirmation".into());
    }
    let message = pause_warning(jobs);
    let mut dialog = if on_path("zenity") {
        let mut cmd = std::process::Command::new("zenity");
        cmd.args(["--question", "--title=Pause farm jobs", "--default-cancel"])
            .arg(format!("--text={message}"));
        cmd
    } else if on_path("kdialog") {
        let mut cmd = std::process::Command::new("kdialog");
        cmd.args(["--title", "Pause farm jobs", "--yesno", &message]);
        cmd
    } else {
        return Err("no desktop confirmation program (zenity or kdialog)".into());
    };
    match dialog.status().map_err(|e| e.to_string())?.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        other => Err(format!("desktop confirmation returned {other:?}")),
    }
}

fn mode_cli(rest: &[String]) -> Result<(), String> {
    let mut positional: Vec<&str> = Vec::new();
    let mut flag_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if matches!(rest[i].as_str(), "--now" | "--yes") {
            flag_args.push(rest[i].clone());
            i += 1;
        } else if rest[i].starts_with("--") {
            flag_args.push(rest[i].clone());
            if let Some(v) = rest.get(i + 1) {
                flag_args.push(v.clone());
            }
            i += 2;
        } else {
            positional.push(&rest[i]);
            i += 1;
        }
    }
    let o = parse_opts(
        &flag_args,
        &["control-file", "client-config"],
        &["now", "yes"],
    )?;
    if o.flag("now") && positional.as_slice() != ["full"] {
        return Err("--now applies to farmd mode full only".into());
    }
    if o.flag("yes") && positional.first() != Some(&"pause") {
        return Err("--yes applies to farmd mode pause only".into());
    }
    let control_path = resolve_default_control_path(&o);
    let now = now_ms();
    let endpoint = control_path
        .parent()
        .map(machine_endpoint_path)
        .filter(|path| path.is_file());
    if positional.is_empty() {
        let (cur, pol, pres) = if let Some(ref endpoint) = endpoint {
            let (cur, pol, snap) = crate::machine_service::client_fetch_state(endpoint)?;
            let pres = tray::user_presence_from_snapshot(&snap, &cur, &pol, now);
            (cur, pol, pres)
        } else {
            let cur = tray::ControlState::load(&control_path, now);
            let pol = crate::policy::ModePolicy::load_beside_control(&control_path);
            let pres = tray::probe_user_presence_with_policy(&cur, &pol, now);
            (cur, pol, pres)
        };
        println!(
            "{}",
            json!({
                "control_path": control_path.display().to_string(),
                "control": cur,
                "presence": pres,
                "policy": pol,
                "wsl_vm_priority": installed_wsl_priority(&control_path),
            })
        );
        return Ok(());
    }
    let action = match (
        positional.first().copied().unwrap_or(""),
        positional.get(1).copied(),
    ) {
        ("full", None) if o.flag("now") => "mode-full-now",
        ("full", None) => "mode-full",
        ("resume", None) => "resume",
        ("light", None) => "mode-light",
        ("pause", None) | ("pause", Some("forever" | "indefinite")) | ("paused", None) => {
            "pause-forever"
        }
        ("pause", Some("1h" | "60m" | "60")) | ("pause-1h", None) => "pause-1h",
        ("pause", Some("4h" | "240m" | "240")) | ("pause-4h", None) => "pause-4h",
        ("drain", None | Some("forever")) => "drain-forever",
        (a, b) => {
            return Err(format!(
                "unknown mode {:?}{} (want: {}, pause taking [1h|4h|forever])",
                a,
                b.map(|s| format!(" {s}")).unwrap_or_default(),
                subcommand_list("mode")
            ));
        }
    };
    let pause_config = o
        .get("client-config")
        .map(PathBuf::from)
        .unwrap_or_else(|| control_path.with_file_name("client.json"));
    let pause_requeues = if o.flag("yes") {
        Some(tray::PauseRequeues::All)
    } else if action.starts_with("pause-") && pause_config.is_file() {
        let mut options = Opts::default();
        options.0.insert(
            "client-config".into(),
            vec![pause_config.to_string_lossy().into_owned()],
        );
        let policy = endpoint
            .as_deref()
            .and_then(|ep| {
                crate::machine_service::client_fetch_state(ep)
                    .ok()
                    .map(|(_, policy, _)| policy)
            })
            .unwrap_or_else(|| crate::policy::ModePolicy::load_beside_control(&control_path));
        if let Ok(choice) = backend_choice(&options) {
            let jobs = pause_preview(&choice, &policy, 2000);
            if jobs.is_empty() {
                None
            } else {
                if !confirm_pause_cli(&jobs) {
                    return Err("pause was not confirmed; use a terminal to confirm the list or --yes to authorize configured requeues".into());
                }
                if pause_preview(&choice, &policy, 2000) != jobs {
                    return Err("running jobs changed, refresh the pause preview".into());
                }
                Some(tray::PauseRequeues::Listed(
                    jobs.into_iter().map(|(id, _)| id).collect(),
                ))
            }
        } else {
            None
        }
    } else {
        None
    };
    let (control, snap) = if let Some(ref endpoint) = endpoint {
        let control = crate::machine_service::client_send_pause_control(
            endpoint,
            action,
            pause_requeues.as_ref(),
        )?;
        let snapshot = crate::machine_service::client_fetch_state(endpoint)
            .ok()
            .map(|(_, _, snapshot)| snapshot);
        (control, snapshot)
    } else {
        let mut control = tray::ControlState::load(&control_path, now);
        if action == "mode-full-now" {
            let policy = crate::policy::ModePolicy::load_beside_control(&control_path);
            if !control.request_full_now(tray::host().presence_signals(), &policy, now) {
                return Err("full-now-requires-presence".into());
            }
        } else {
            control.apply_action(action, now);
        }
        control.pause_requeues = pause_requeues;
        control.save(&control_path)?;
        let snapshot = tray::publish_presence_beside(&control_path, &control, now);
        (control, snapshot)
    };
    #[cfg(target_os = "linux")]
    {
        let pol = crate::policy::ModePolicy::load_beside_control(&control_path);
        let eff_mode = snap
            .as_ref()
            .and_then(|s| s.effective_mode.as_deref())
            .unwrap_or(control.mode.as_str());
        let _ = crate::policy::apply_farm_slice_limits(eff_mode, &pol);
    }
    println!(
        "{}",
        json!({
            "ok": true,
            "action": action,
            "control": control,
            "presence": snap,
        })
    );
    Ok(())
}

/// `farmd config get [KEY]` / `farmd config set KEY VALUE`
fn config_cli(rest: &[String]) -> Result<(), String> {
    let mut positional: Vec<&str> = Vec::new();
    let mut flag_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i].starts_with("--") {
            flag_args.push(rest[i].clone());
            if let Some(v) = rest.get(i + 1) {
                flag_args.push(v.clone());
            }
            i += 2;
        } else {
            positional.push(&rest[i]);
            i += 1;
        }
    }
    let o = parse_opts(&flag_args, &["control-file", "client-config"], &[])?;
    let control_path = resolve_default_control_path(&o);
    let policy_path = crate::policy::ModePolicy::path_beside_control(&control_path);
    match positional.first().copied() {
        Some("get") => {
            let pol = crate::policy::ModePolicy::load(&policy_path);
            let wsl = crate::policy::read_wslconfig_summary();
            let slice = crate::policy::read_farm_slice_status();
            if let Some(key) = positional.get(1).copied() {
                let val = match key {
                    "wsl.processors" => json!(wsl.processors),
                    "wsl.memory_gb" => json!(wsl.memory_gb),
                    "wsl.priority" => json!(installed_wsl_priority(&control_path)),
                    other => pol
                        .get_key(other)
                        .ok_or_else(|| format!("unknown config key {other:?}"))?,
                };
                println!("{}", json!({"key": key, "value": val}));
            } else {
                println!(
                    "{}",
                    json!({
                        "policy_path": policy_path.display().to_string(),
                        "policy": pol,
                        "wsl": wsl,
                        "wsl_vm_priority": installed_wsl_priority(&control_path),
                        "farm_slice": slice,
                    })
                );
            }
            Ok(())
        }
        Some("set") => {
            let key = positional
                .get(1)
                .copied()
                .ok_or("usage: farmd config set KEY VALUE")?;
            let value = positional
                .get(2)
                .copied()
                .ok_or("usage: farmd config set KEY VALUE")?;
            if key == "wsl.processors" {
                let p: u32 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid integer for {key}: {value:?}"))?;
                let wsl = crate::policy::write_wslconfig_settings(Some(p), None)?;
                println!(
                    "{}",
                    json!({
                        "ok": true,
                        "key": key,
                        "value": p,
                        "wsl": wsl,
                        "note": "Saved to .wslconfig; takes effect at next WSL restart.",
                    })
                );
                return Ok(());
            }
            if key == "wsl.memory_gb" {
                let m: u32 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid integer for {key}: {value:?}"))?;
                let wsl = crate::policy::write_wslconfig_settings(None, Some(m))?;
                println!(
                    "{}",
                    json!({
                        "ok": true,
                        "key": key,
                        "value": m,
                        "wsl": wsl,
                        "note": "Saved to .wslconfig; takes effect at next WSL restart.",
                    })
                );
                return Ok(());
            }
            let mut pol = crate::policy::ModePolicy::load(&policy_path);
            pol.set_key(key, value)?;
            pol.save(&policy_path)?;
            let now = now_ms();
            let cur = tray::ControlState::load(&control_path, now);
            let _snap = tray::publish_presence_beside(&control_path, &cur, now);
            #[cfg(target_os = "linux")]
            let slice_msg = {
                let eff_mode = _snap
                    .as_ref()
                    .and_then(|s| s.effective_mode.as_deref())
                    .unwrap_or(cur.mode.as_str());
                crate::policy::apply_farm_slice_limits(eff_mode, &pol).ok()
            };
            #[cfg(not(target_os = "linux"))]
            let slice_msg: Option<String> = None;
            println!(
                "{}",
                json!({
                    "ok": true,
                    "key": key,
                    "value": pol.get_key(key),
                    "policy": pol,
                    "farm_slice_applied": slice_msg,
                })
            );
            Ok(())
        }
        _ => Err(format!(
            "usage: farmd config {} (get [KEY] | set KEY VALUE)",
            subcommand_list("config")
        )),
    }
}

fn read_connection_code_file(path: &str) -> Result<https_wire::ConnectionCode, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("connection code file {path}: {e}"))?;
    if bytes.len() > 8192 {
        return Err(format!("connection code file {path}: exceeds 8 KiB"));
    }
    let raw = String::from_utf8(bytes)
        .map_err(|_| format!("connection code file {path}: not valid UTF-8"))?;
    https_wire::parse_connection_code(raw.trim())
}

fn default_request_for_code(code: &https_wire::ConnectionCode, scope: &str) -> install::Request {
    let d = if scope == "machine" {
        machine_install_defaults()
    } else {
        default_install_defaults()
    };
    install::Request {
        schema: "farmd/install-request/v1".into(),
        prefix: PathBuf::from(d.prefix),
        config_dir: PathBuf::from(d.config_dir),
        units_dir: PathBuf::from(d.units_dir),
        tray_autostart: d.tray_autostart,
        client: install::Client {
            server: Some(code.server.clone()),
            server_key: Some(code.server_key.clone()),
            token_file: Some(PathBuf::from(d.token_file)),
            backend_config: None,
            worker_config: None,
            ssh_tunnel: None,
            auto_update: true,
            release_keys: code.release_keys.clone(),
            machine_service_endpoint: None,
            install_scope: Some(scope.into()),
        },
    }
}

fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        crate::win32::is_process_elevated()
    }
    #[cfg(not(windows))]
    {
        unsafe { libc::geteuid() == 0 }
    }
}

fn machine_endpoint_path(config_dir: &Path) -> PathBuf {
    config_dir
        .parent()
        .unwrap_or(config_dir)
        .join("state")
        .join("service-endpoint.json")
}

fn machine_service_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join("service.json")
}

fn write_admin_only_token_file(path: &Path, raw_token: &str) -> Result<(), String> {
    let token = raw_token.trim();
    if token.is_empty()
        || token.len() > 4096
        || token.contains('\n')
        || token.contains('\r')
        || token.contains('\0')
    {
        return Err("bad-token-value: token must be a single non-empty line".into());
    }
    #[cfg(windows)]
    {
        crate::win32::write_admin_only_token_file(path, format!("{token}\n").as_bytes())
    }
    #[cfg(not(windows))]
    {
        write_private_token_file(path, token)
    }
}

/// farmd copies that a packaged app's sandbox hides from the usual place.
fn sandboxed_installs() -> Vec<sandbox_install::UserInstall> {
    std::env::var_os("LOCALAPPDATA")
        .map(|local| sandbox_install::find(Path::new(&local)))
        .unwrap_or_default()
}

/// Remove installs that the one now at `keep` replaces, trays included.
fn remove_old_installs(old_installs: &[sandbox_install::UserInstall], keep: &Path) {
    for old in old_installs {
        let binary = old
            .prefix
            .join("bin")
            .join(if cfg!(windows) { "farmd.exe" } else { "farmd" });
        if !binary.is_file() || sandbox_install::same_folder(keep, &old.prefix) {
            continue;
        }
        let token_file = old.token_file();
        let removed = remove_managed_install_with_scope(
            &old.prefix,
            &old.config_dir,
            &old.units_dir,
            Some(&token_file),
            false,
        )
        .expect("per-user cleanup does not manage the machine tray task");
        eprintln!(
            "farmd install: replaced the older install at {} ({} files removed)",
            old.prefix.display(),
            removed.len()
        );
    }
}

/// Before a per-user install: keep the release keys already pinned for this
/// farm, and take over the credential of a sandboxed copy when this install
/// has none of its own.
fn adopt_existing_user_install(request: &mut install::Request, has_new_credential: bool) {
    let sandboxed = sandboxed_installs();
    let known: Vec<install::Client> = install::load_client(&request.config_dir.join("client.json"))
        .ok()
        .map(|c| c.client)
        .into_iter()
        .chain(sandboxed.iter().filter_map(|i| i.client()))
        .collect();
    request.client.release_keys = sandbox_install::carried_release_keys(
        &request.client.release_keys,
        request.client.server_key.as_deref(),
        &known,
    );
    let Some(token_file) = request.client.token_file.as_deref() else {
        return;
    };
    if has_new_credential || token_file.exists() {
        return;
    }
    let adopted = sandboxed.iter().find_map(|old| {
        let same_farm = old
            .client()
            .is_some_and(|c| c.server_key == request.client.server_key);
        same_farm.then(|| old.token()).flatten()
    });
    if let Some(token) = adopted {
        if let Err(e) = write_private_token_file(token_file, &token) {
            eprintln!("farmd install: could not take over the older credential: {e}");
        }
    }
}

/// After a per-user install: remove copies hidden in a packaged app.
fn retire_sandboxed_installs(prefix: &Path) {
    let old = sandboxed_installs();
    for install in &old {
        if !sandbox_install::same_folder(prefix, &install.prefix) {
            stop_installed_processes(&install.prefix);
        }
    }
    remove_old_installs(&old, prefix);
}

struct MachineApplyOutcome {
    report: install::Report,
    public_request: install::Request,
    migrated_from_user: Option<String>,
}

/// Apply an all-users (`--scope machine`) install:
/// - Requires Administrator elevation on Windows.
/// - Migrates any existing per-user install (preserving its credential if no
///   fresh token/code was supplied, then removing the old per-user install).
/// - Writes `client.token` with an admin/SYSTEM-only DACL and `service.json`
///   for the `farmd-client` service.
/// - Writes user-readable `client.json` pointing to `service-endpoint.json`
///   (never `token_file`), installs & starts the `farmd-client` Windows service,
///   and registers the `HKLM` Uninstall entry.
fn apply_machine_install(
    request: &install::Request,
    fresh_token: Option<&str>,
    self_bytes: &[u8],
    progress: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Result<MachineApplyOutcome, String> {
    #[cfg(windows)]
    if !crate::win32::is_process_elevated() {
        return Err(
            "elevation-required: installing for all users requires Administrator permission; \
             restart the installer as Administrator"
                .into(),
        );
    }
    let user_d = default_install_defaults();
    let mut old_installs = vec![sandbox_install::UserInstall {
        prefix: PathBuf::from(&user_d.prefix),
        config_dir: PathBuf::from(&user_d.config_dir),
        units_dir: PathBuf::from(&user_d.units_dir),
    }];
    old_installs.extend(sandboxed_installs());
    old_installs.retain(|old| old.prefix != request.prefix);
    let migrated_from_user = old_installs
        .iter()
        .find_map(|old| detect_existing_version(&old.prefix));

    let mut effective_server = request.client.server.clone();
    let mut effective_key = request.client.server_key.clone();
    let mut resolved_token: Option<String> = fresh_token.map(str::to_string);

    if resolved_token.is_none() {
        // First check existing machine token (in-place machine upgrade), then per-user token (migration).
        if let Some(tf) = request.client.token_file.as_deref() {
            if let Ok(tok) = read_token_file(tf) {
                resolved_token = Some(tok);
            }
        }
    }
    if resolved_token.is_none() {
        for old in &old_installs {
            let (Some(client), Some(token)) = (old.client(), old.token()) else {
                continue;
            };
            resolved_token = Some(token);
            if effective_server.is_none() || effective_server.as_deref() == Some("127.0.0.1:7411") {
                effective_server = client.server;
            }
            if effective_key.as_deref().is_none_or(|k| k.is_empty()) {
                effective_key = client.server_key;
            }
            break;
        }
    }
    let known_clients: Vec<install::Client> = ["service.json", "client.json"]
        .iter()
        .filter_map(|f| install::load_client(&request.config_dir.join(f)).ok())
        .map(|c| c.client)
        .chain(old_installs.iter().filter_map(|i| i.client()))
        .collect();
    let effective_release_keys = sandbox_install::carried_release_keys(
        &request.client.release_keys,
        effective_key.as_deref(),
        &known_clients,
    );

    // Stop any running per-user and machine tray/dashboard processes before replacing files.
    for old in &old_installs {
        stop_installed_processes(&old.prefix);
    }
    stop_installed_processes(&request.prefix);

    let machine_token_path = request
        .client
        .token_file
        .clone()
        .unwrap_or_else(|| PathBuf::from(machine_install_defaults().token_file));
    if let Some(ref tok) = resolved_token {
        write_admin_only_token_file(&machine_token_path, tok)?;
    }

    let endpoint_path = machine_endpoint_path(&request.config_dir);
    let service_cfg_path = machine_service_config_path(&request.config_dir);
    let _ = std::fs::create_dir_all(&request.config_dir);
    let service_client = install::ClientConfig {
        schema: install::CLIENT_SCHEMA.into(),
        client: install::Client {
            server: effective_server.clone(),
            server_key: effective_key.clone(),
            token_file: Some(machine_token_path.clone()),
            backend_config: None,
            worker_config: None,
            ssh_tunnel: request.client.ssh_tunnel.clone(),
            auto_update: request.client.auto_update,
            release_keys: effective_release_keys.clone(),
            machine_service_endpoint: None,
            install_scope: Some("machine".into()),
        },
    };
    let service_json_bytes = serde_json::to_vec_pretty(&service_client).unwrap();
    #[cfg(windows)]
    crate::win32::write_admin_only_token_file(&service_cfg_path, &service_json_bytes)?;
    #[cfg(not(windows))]
    {
        std::fs::write(&service_cfg_path, &service_json_bytes)
            .map_err(|e| format!("write {}: {e}", service_cfg_path.display()))?;
    }

    let mut public_request = request.clone();
    public_request.client.server = effective_server;
    public_request.client.server_key = effective_key;
    public_request.client.token_file = None;
    public_request.client.machine_service_endpoint = Some(endpoint_path.clone());
    public_request.client.install_scope = Some("machine".into());
    public_request.client.release_keys = effective_release_keys;

    let report = match progress {
        Some(cb) => install::run_progress("apply", &public_request, self_bytes, cb)
            .map_err(|e| e.message)?,
        None => install::run("apply", &public_request, self_bytes)?,
    };
    cleanup_prev_binary(&public_request.prefix);

    #[cfg(windows)]
    {
        let bin = public_request.prefix.join("bin").join("farmd.exe");
        crate::machine_service::install_windows_service(&bin, &service_cfg_path)?;
        let client_path = public_request.config_dir.join("client.json");
        crate::machine_service::configure_windows_tray_task(
            public_request
                .tray_autostart
                .then_some((&bin, &client_path)),
        )?;
        // Wait briefly for the service to bind its loopback bridge and write service-endpoint.json.
        for _ in 0..40 {
            if endpoint_path.is_file() {
                break;
            }
            std::thread::sleep(Duration::from_millis(125));
        }
        crate::win32::register_windows_uninstall_scope(
            &public_request.prefix,
            env!("CARGO_PKG_VERSION"),
            true,
        );
    }

    // Remove the migrated per-user installs so the user doesn't end up with duplicate trays/entries.
    remove_old_installs(&old_installs, &public_request.prefix);

    Ok(MachineApplyOutcome {
        report,
        public_request,
        migrated_from_user,
    })
}

/// Fail unless the worker service still runs a few seconds after its start.
/// systemd calls a service started as soon as its program is launched, so a
/// worker that exits at once would otherwise look installed.
#[cfg(not(windows))]
fn worker_unit_stays_up(started: bool) -> Result<(), String> {
    const LOG: &str = "To see the reason, enter: journalctl --user -u farmd-worker -n 20";
    if !started {
        return Err(format!("worker-not-started: the farm program is installed, but this computer runs no jobs, because its worker service could not be started. {LOG}"));
    }
    for _ in 0..5 {
        std::thread::sleep(Duration::from_secs(1));
        let up = std::process::Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", "farmd-worker.service"])
            .status()
            .is_ok_and(|s| s.success());
        if !up {
            return Err(format!("worker-not-started: the farm program is installed, but this computer runs no jobs, because its worker stops right after it starts. {LOG}"));
        }
    }
    Ok(())
}

/// Whether this install will update itself, for the installer's report: an
/// install without a pinned key stays at its version.
fn self_update_state(client: &install::Client) -> &'static str {
    if !client.auto_update {
        "off"
    } else if client.release_keys.is_empty() {
        "off-no-release-key"
    } else {
        "on"
    }
}

fn self_update_notice(client: &install::Client) -> Option<&'static str> {
    match self_update_state(client) {
        "off-no-release-key" => Some("Automatic updates are off. Reinstall with a fresh farm portal connection code to pin a release key."),
        "off" => Some("Automatic updates are disabled in the machine service settings."),
        _ => None,
    }
}

/// `farmd install`: the GUI's typed backend. One JSON request on
/// stdin or in a file, one JSON report out, and no credential in
/// either direction. `install gui` without `--request` opens the
/// interactive browser setup with platform defaults; `--code-file FILE`
/// reads a `farmd1_` connection code from disk without exposing it in
/// argv or browser DOM.
fn install_cli(rest: &[String]) -> Result<(), String> {
    let mode = rest.first().map(|s| s.as_str()).unwrap_or("");
    if !command("install").is_some_and(|c| c.subcommands.contains(&mode)) {
        return Err(format!(
            "usage: farmd install {} [--request FILE|-] [--code-file FILE] [--yes] [--launch-tray]",
            subcommand_list("install")
        ));
    }
    let o = parse_opts(
        &rest[1..],
        &[
            "request",
            "listen",
            "code-file",
            "prefix",
            "config-dir",
            "units-dir",
            "scope",
        ],
        &[
            "yes",
            "no-open",
            "uninstall",
            "launch-tray",
            "keep-code-file",
            "client",
            "worker",
        ],
    )?;
    let requested_scope = match o.get("scope") {
        Some("user") => Some("user"),
        Some("machine") => Some("machine"),
        Some(other) => {
            return Err(format!(
                "bad-install-scope: --scope must be user or machine (got {other:?})"
            ))
        }
        None => None,
    };
    let effective_scope = requested_scope.unwrap_or_else(|| {
        if cfg!(windows)
            && mode == "gui"
            && o.get("request").is_none()
            && o.get("code-file").is_none()
            && !o.flag("yes")
        {
            // Open a machine reinstall on the scope that owns its existing connection.
            if !machine_install_defaults().server_key.is_empty() {
                return "machine";
            }
        }
        if mode == "status" {
            let m = machine_install_defaults();
            if PathBuf::from(&m.config_dir).join("client.json").is_file() {
                return "machine";
            }
        }
        "user"
    });
    let code_file_path = o.get("code-file").map(PathBuf::from);
    let keep_code_file = o.flag("keep-code-file");
    let initial_code = match o.get("code-file") {
        Some(path) => Some(read_connection_code_file(path)?),
        None => None,
    };
    let mut request = if let Some(source) = o.get("request") {
        let mut bytes = Vec::new();
        if source == "-" {
            std::io::stdin()
                .take(65537)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("install request: {e}"))?;
        } else {
            bytes = std::fs::read(source).map_err(|e| format!("install request {source}: {e}"))?;
        }
        if bytes.len() > 65536 {
            return Err("bad-install-request: past 64 KiB".into());
        }
        let req: install::Request =
            serde_json::from_slice(&bytes).map_err(|e| format!("bad-install-request: {e}"))?;
        Some(req)
    } else if mode == "gui" && !o.flag("yes") {
        None
    } else if let Some(ref code) = initial_code {
        let mut r = default_request_for_code(code, effective_scope);
        if let Some(p) = o.get("prefix") {
            r.prefix = PathBuf::from(p);
            if effective_scope != "machine" {
                r.client.token_file = Some(r.prefix.join("credentials").join("client.token"));
            }
        }
        if let Some(c) = o.get("config-dir") {
            r.config_dir = PathBuf::from(c);
        }
        if let Some(u) = o.get("units-dir") {
            r.units_dir = PathBuf::from(u);
        }
        Some(r)
    } else if mode == "status" || (mode == "apply" && effective_scope == "machine") {
        let d = if effective_scope == "machine" {
            machine_install_defaults()
        } else {
            default_install_defaults()
        };
        let cfg_path = PathBuf::from(&d.config_dir).join("client.json");
        let existing_client = install::load_client(&cfg_path).ok().map(|c| c.client);
        let client = existing_client.unwrap_or_else(|| install::Client {
            server: Some(d.server),
            server_key: if d.server_key.is_empty() {
                Some("0".repeat(64))
            } else {
                Some(d.server_key)
            },
            token_file: Some(PathBuf::from(d.token_file)),
            backend_config: None,
            worker_config: None,
            ssh_tunnel: None,
            auto_update: true,
            release_keys: Vec::new(),
            machine_service_endpoint: None,
            install_scope: Some(effective_scope.into()),
        });
        Some(install::Request {
            schema: "farmd/install-request/v1".into(),
            prefix: PathBuf::from(d.prefix),
            config_dir: PathBuf::from(d.config_dir),
            units_dir: PathBuf::from(d.units_dir),
            tray_autostart: d.tray_autostart,
            client,
        })
    } else {
        return Err("missing --request (or pass --code-file FILE)".into());
    };
    if let (Some(ref mut req), Some(ref code)) = (&mut request, &initial_code) {
        req.client.server = Some(code.server.clone());
        req.client.server_key = Some(code.server_key.clone());
        req.client.ssh_tunnel = None;
        if !code.release_keys.is_empty() {
            req.client.release_keys = code.release_keys.clone();
        }
    }
    let exe = std::env::current_exe().map_err(|e| format!("install: own binary: {e}"))?;
    let self_bytes =
        std::fs::read(&exe).map_err(|e| format!("install: own binary {}: {e}", exe.display()))?;
    if mode == "gui" && !o.flag("yes") {
        return install_gui(
            request,
            initial_code,
            code_file_path,
            keep_code_file,
            self_bytes,
            o.get("listen").unwrap_or("127.0.0.1:0"),
            !o.flag("no-open"),
            o.flag("uninstall"),
            effective_scope.into(),
        );
    }
    let mut request = request.ok_or("missing --request (or pass --code-file FILE)")?;
    let mode = if mode == "gui" { "apply" } else { mode };
    if mode == "apply" && effective_scope != "machine" {
        adopt_existing_user_install(&mut request, initial_code.is_some());
    }
    if mode == "apply" && effective_scope == "machine" {
        let existing_version = detect_existing_version(&request.prefix);
        let (redeemed_tok, worker_id, role) = if let Some(code) = initial_code {
            let (tok, wid, r) = https_wire::redeem_pairing_code(&code, Duration::from_secs(15))?;
            if !keep_code_file {
                if let Some(ref cf) = code_file_path {
                    let _ = std::fs::remove_file(cf);
                }
            }
            (Some(tok), Some(wid), Some(r))
        } else {
            (None, None, None)
        };
        let applied = apply_machine_install(&request, redeemed_tok.as_deref(), &self_bytes, None)?;
        let health = check_installed_health(&applied.public_request);
        let h = match &health {
            Ok(h) if h.backend.reachable => h.clone(),
            _ => {
                let (detail, hint) = diagnose_install_health(&applied.public_request, &health);
                return Err(format!("install-health-failed ({detail}): {hint}"));
            }
        };
        record_manual_upgrade(
            &applied.public_request.config_dir,
            existing_version
                .as_deref()
                .or(applied.migrated_from_user.as_deref()),
        );
        let mut tray_launched = false;
        if o.flag("launch-tray") {
            let _child = spawn_installed_tray(&applied.public_request)?;
            tray_launched = true;
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema": "farmd/install-paired/v1",
                "install_scope": "machine",
                "version": env!("CARGO_PKG_VERSION"),
                "existing_version": existing_version.or(applied.migrated_from_user),
                "paired_id": worker_id,
                "paired_role": role,
                "tray_launched": tray_launched,
                "self_update": self_update_state(&applied.public_request.client),
                "health": {
                    "reachable": h.backend.reachable,
                    "status": h.status,
                    "summary": h.tray.summary,
                    "server_version": h.backend.version,
                },
                "report": applied.report,
            }))
            .unwrap()
        );
        return Ok(());
    }
    if mode == "apply" {
        if let Some(code) = initial_code {
            let existing_version = detect_existing_version(&request.prefix);
            stop_installed_processes(&request.prefix);
            let (tok, worker_id, role) =
                https_wire::redeem_pairing_code(&code, Duration::from_secs(15))?;
            if let Some(tf) = request.client.token_file.as_deref() {
                write_private_token_file(Path::new(tf), &tok)?;
            }
            if !keep_code_file {
                if let Some(ref cf) = code_file_path {
                    let _ = std::fs::remove_file(cf);
                }
            }
            let report = install::run("apply", &request, &self_bytes)?;
            cleanup_prev_binary(&request.prefix);
            retire_sandboxed_installs(&request.prefix);
            #[cfg(windows)]
            crate::win32::register_windows_uninstall_entry(
                &request.prefix,
                env!("CARGO_PKG_VERSION"),
            );
            let health = check_installed_health(&request);
            let h = match &health {
                Ok(h) if h.backend.reachable => h.clone(),
                _ => {
                    let (detail, hint) = diagnose_install_health(&request, &health);
                    return Err(format!("install-health-failed ({detail}): {hint}"));
                }
            };
            record_manual_upgrade(&request.config_dir, existing_version.as_deref());
            let mut tray_launched = false;
            #[cfg_attr(windows, allow(unused_mut))]
            let mut systemd_started: Vec<String> = Vec::new();
            #[cfg(not(windows))]
            let mut missing: Option<&'static str> = None;
            #[cfg(not(windows))]
            if o.flag("worker") {
                // On Linux with --worker, locate an existing worker config in
                // config_dir (preferring worker.json, then any worker-*.json),
                // or create a minimal default worker.json if none exists.
                let worker_cfg = {
                    let primary = request.config_dir.join("worker.json");
                    if primary.is_file() {
                        primary
                    } else {
                        let legacy = std::fs::read_dir(&request.config_dir)
                            .ok()
                            .into_iter()
                            .flatten()
                            .flatten()
                            .map(|e| e.path())
                            .find(|p| {
                                p.is_file()
                                    && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                                        n.starts_with("worker-") && n.ends_with(".json")
                                    })
                            });
                        if let Some(found) = legacy {
                            found
                        } else {
                            let state_dir = request.prefix.join("worker-state");
                            let _ = std::fs::create_dir_all(&request.config_dir);
                            let default_cfg = json!({
                                "state_dir": state_dir,
                                "slots": 1,
                                "cpus": 2,
                                "memory_bytes": 4_294_967_296u64,
                                "disk_bytes": 10_737_418_240u64,
                                "release_keys": request.client.release_keys,
                                "profiles": {}
                            });
                            let _ = atomic_write(
                                &primary,
                                &serde_json::to_vec_pretty(&default_cfg).unwrap(),
                            );
                            primary
                        }
                    }
                };
                if !request.client.release_keys.is_empty() {
                    if let Ok(raw) = std::fs::read_to_string(&worker_cfg) {
                        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) {
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert(
                                    "release_keys".into(),
                                    json!(request.client.release_keys),
                                );
                                let _ = atomic_write(
                                    &worker_cfg,
                                    &serde_json::to_vec_pretty(&v).unwrap(),
                                );
                            }
                        }
                    }
                }
                let unit_path = request.units_dir.join("farmd-worker.service");
                let bin = request.prefix.join("bin").join("farmd");
                let server = request.client.server.as_deref().unwrap_or("");
                let skey = request.client.server_key.as_deref().unwrap_or("");
                let tf = request
                    .client
                    .token_file
                    .as_deref()
                    .ok_or("bad-install-request: missing token_file for worker unit")?;
                let unit = render_linux_worker_unit(&bin, &worker_cfg, server, skey, tf)?;
                let _ = std::fs::create_dir_all(&request.units_dir);
                std::fs::write(&unit_path, unit)
                    .map_err(|e| format!("write {}: {e}", unit_path.display()))?;
                // The worker refuses a bad config at every start, long after
                // this installer has gone.
                let cfg = worker::load_config(&worker_cfg).map_err(|e| {
                    format!("worker-not-started: the farm program is installed, but this computer runs no jobs, because its worker settings are not valid: {e}")
                })?;
                if cfg.profiles.is_empty() {
                    missing = crate::self_report::SelfReport::observe(&cfg, Default::default())
                        .blocks_jobs();
                }
            }
            #[cfg(not(windows))]
            {
                let default_units = PathBuf::from(default_install_defaults().units_dir);
                if request.units_dir == default_units && (o.flag("client") || o.flag("worker")) {
                    // When switching a worker onto direct HTTPS, retire any legacy
                    // SSH tunnel or per-host worker units so they don't collide.
                    if o.flag("worker") {
                        if let Ok(entries) = std::fs::read_dir(&request.units_dir) {
                            for entry in entries.flatten() {
                                let name = entry.file_name().to_string_lossy().into_owned();
                                let is_legacy = name.starts_with("farmd-tunnel")
                                    || (name.starts_with("farmd-worker-")
                                        && name.ends_with(".service"));
                                if is_legacy && name != "farmd-worker.service" {
                                    let _ = std::process::Command::new("systemctl")
                                        .args(["--user", "disable", "--now", &name])
                                        .stdin(std::process::Stdio::null())
                                        .stdout(std::process::Stdio::null())
                                        .stderr(std::process::Stdio::null())
                                        .status();
                                }
                            }
                        }
                    }
                    let _ = std::process::Command::new("systemctl")
                        .args(["--user", "daemon-reload"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                    if o.flag("client")
                        && std::process::Command::new("systemctl")
                            .args(["--user", "enable", "--now", "farmd-tray.service"])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status()
                            .is_ok_and(|s| s.success())
                    {
                        let _ = std::process::Command::new("systemctl")
                            .args(["--user", "restart", "farmd-tray.service"])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status();
                        systemd_started.push("farmd-tray.service".into());
                    }
                    if o.flag("worker")
                        && request.units_dir.join("farmd-worker.service").is_file()
                        && std::process::Command::new("systemctl")
                            .args(["--user", "enable", "--now", "farmd-worker.service"])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status()
                            .is_ok_and(|s| s.success())
                    {
                        let _ = std::process::Command::new("systemctl")
                            .args(["--user", "restart", "farmd-worker.service"])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status();
                        systemd_started.push("farmd-worker.service".into());
                    }
                    if o.flag("worker") {
                        worker_unit_stays_up(
                            systemd_started.iter().any(|u| u == "farmd-worker.service"),
                        )?;
                    }
                }
            }
            // The worker runs and notices the missing piece once it is there, but nobody should
            // read this as a finished setup.
            #[cfg(not(windows))]
            if let Some(step) = missing {
                return Err(format!(
                    "worker-not-ready: the farm program is installed. {step}"
                ));
            }
            if o.flag("launch-tray") {
                let _child = spawn_installed_tray(&request)?;
                tray_launched = true;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema": "farmd/install-paired/v1",
                    "version": env!("CARGO_PKG_VERSION"),
                    "existing_version": existing_version,
                    "paired_id": worker_id,
                    "paired_role": role,
                    "tray_launched": tray_launched,
                    "self_update": self_update_state(&request.client),
                    "systemd_started": systemd_started,
                    "health": {
                        "reachable": h.backend.reachable,
                        "status": h.status,
                        "summary": h.tray.summary,
                        "server_version": h.backend.version,
                    },
                    "report": report,
                }))
                .unwrap()
            );
            return Ok(());
        }
    }
    let prior = (mode == "apply")
        .then(|| detect_existing_version(&request.prefix))
        .flatten();
    let report = install::run(mode, &request, &self_bytes)?;
    if mode == "apply" {
        record_manual_upgrade(&request.config_dir, prior.as_deref());
        if effective_scope != "machine" {
            retire_sandboxed_installs(&request.prefix);
        }
    }
    if mode == "apply" && o.flag("launch-tray") {
        let _child = spawn_installed_tray(&request)?;
    }
    if mode == "status" && o.get("request").is_none() && o.get("code-file").is_none() {
        let now = now_ms();
        let ctrl_path = request.config_dir.join("control.json");
        let control = tray::ControlState::load(&ctrl_path, now);
        let presence = tray::probe_user_presence(&control, now);
        let tray_running = tray::host().tray_running();
        let connected = check_installed_health(&request)
            .ok()
            .is_some_and(|h| h.backend.reachable);
        let mut val = serde_json::to_value(&report).unwrap();
        if let Some(obj) = val.as_object_mut() {
            obj.insert("install_scope".into(), json!(effective_scope));
            obj.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
            obj.insert(
                "installed_version".into(),
                json!(detect_existing_version(&request.prefix)),
            );
            obj.insert("server".into(), json!(request.client.server));
            obj.insert("connected".into(), json!(connected));
            obj.insert(
                "self_update".into(),
                json!(self_update_state(&request.client)),
            );
            obj.insert("tray_running".into(), json!(tray_running));
            obj.insert("presence".into(), json!(presence));
        }
        println!("{}", serde_json::to_string_pretty(&val).unwrap());
        return Ok(());
    }
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    Ok(())
}

/// The status stream a tray or GUI reads: one JSON line per poll,
/// carrying the real health snapshot and the tray state drawn from
/// it, so a click can't open a story the icon didn't tell. The
/// five-second floor and the backoff to a minute live here rather
/// than in each adapter. A fixture polls without waiting, since no
/// backend stands behind it.
fn tray_stream(o: &Opts) -> Result<(), String> {
    let polls = o.num("polls", 0)?;
    let source = tray_source(o)?;
    let mut sick = 0u32;
    let mut done = 0u64;
    loop {
        let started = Instant::now();
        let (health, fixture) = match &source {
            TraySource::Fixture(h) => ((**h).clone(), true),
            TraySource::Live(live) => {
                let (timeout, cfg, choice) = &**live;
                match fetch_tray_health(choice, cfg.as_ref(), *timeout) {
                    Ok((h, _)) => (h, false),
                    Err(_) => {
                        // A poll that couldn't be had is a red line,
                        // not a dead stream.
                        let state = tray::unavailable(dashboard::SNAPSHOT_FAILED, now_ms());
                        println!(
                            "{}",
                            json!({"schema":"farmd/status-stream/v1","source":"live","health":null,"tray":state})
                        );
                        std::io::stdout().flush().ok();
                        done += 1;
                        if polls > 0 && done >= polls {
                            return Ok(());
                        }
                        let floor = dashboard::scaled_floor(sick);
                        sick += 1;
                        std::thread::sleep(floor.saturating_sub(started.elapsed()));
                        continue;
                    }
                }
            }
        };
        let busy = dashboard::health_busy(&health);
        println!(
            "{}",
            json!({
                "schema": "farmd/status-stream/v1",
                "source": if fixture { "fixture" } else { "live" },
                "tray": tray::state(&health),
                "health": health,
            })
        );
        std::io::stdout().flush().ok();
        done += 1;
        if polls > 0 && done >= polls {
            return Ok(());
        }
        if fixture {
            continue;
        }
        let floor = if busy {
            dashboard::scaled_floor(sick.saturating_add(1))
        } else {
            Duration::from_secs(5)
        };
        sick = if busy { sick + 1 } else { 0 };
        std::thread::sleep(floor.saturating_sub(started.elapsed()));
    }
}

/// What the walkthrough says it's installing, before it lists a
/// single file. The page draws whatever the session carries rather
/// than deciding for itself, since only the binary knows which
/// platform it was built for. Neither reading claims a farm: on
/// Linux the worker and the server are separate operator acts, and on
/// Windows they don't exist at all.
const INSTALL_SCOPE: &str = if cfg!(windows) {
    "Installs the farmd client and system tray on Windows so you can submit \
     jobs and monitor your Linux job farm. Windows runs the client only — \
     Linux workers run the jobs."
} else {
    "Installs the farmd binary, client settings, and system tray autostart. \
     Workers and servers are configured separately."
};

/// Map a post-install health failure to a short status code and one plain,
/// actionable sentence telling the user what failed and what to do next.
fn diagnose_install_health(
    request: &install::Request,
    health: &Result<health::Health, String>,
) -> (String, String) {
    if let Some(token_path) = &request.client.token_file {
        if !token_path.exists() {
            return (
                "missing-token-file".into(),
                format!(
                    "Token file not found at {}. Register on the farm portal, save your token \
                     to that path, then click Check connection again.",
                    token_path.display()
                ),
            );
        }
    }
    let server = request.client.server.as_deref().unwrap_or("127.0.0.1:7411");
    match health {
        Ok(h) => {
            let codes: Vec<&str> = h.problems.iter().map(|p| p.code.as_str()).collect();
            if codes.contains(&"backend-auth") {
                (
                    "auth-failed".into(),
                    "The server rejected authentication, or the token file permissions are too \
                     open. Make sure the token file is readable only by your user account and \
                     the pinned server key matches your farm portal."
                        .into(),
                )
            } else if codes.contains(&"backend-health-unsupported")
                || codes.contains(&"backend-error")
            {
                (
                    "server-version-mismatch".into(),
                    "The farm server could not handle the health check. Make sure the server \
                     is upgraded to a compatible farmd version."
                        .into(),
                )
            } else if codes.contains(&"backend-corrupt") {
                (
                    "server-state-error".into(),
                    "The farm server reported a corrupt or incompatible state record. \
                     Check that the farm server has been upgraded to match this client version."
                        .into(),
                )
            } else if codes.contains(&"backend-timeout") {
                (
                    "connection-timed-out".into(),
                    if https_wire::is_http_server(server) {
                        format!(
                            "Timed out connecting to {server}. Check your internet connection and \
                             that the farm server is running, then try again."
                        )
                    } else {
                        format!(
                            "Timed out connecting to {server}. Check that your SSH tunnel and the \
                             farm server are running, then click Check connection again."
                        )
                    },
                )
            } else {
                (
                    "server-unreachable".into(),
                    if https_wire::is_http_server(server) {
                        format!(
                            "Could not connect to {server}. Check your network connection and \
                             the server address, then try again."
                        )
                    } else {
                        format!(
                            "Could not connect to {server}. Start your SSH tunnel forwarding {server} \
                             to the farm server, or check the server address, then click Check \
                             connection again."
                        )
                    },
                )
            }
        }
        Err(e) if e.starts_with("ssh-tunnel-") => (
            "ssh-tunnel-failed".into(),
            format!(
                "Could not open the SSH tunnel ({e}). Make sure you copied your SSH public key \
                 into portal Step 2 and registered this machine, then click Try again."
            ),
        ),
        Err(_) => (
            "check-failed".into(),
            format!(
                "Could not check farm health at {server}. Verify the server address, pinned \
                 server key, and token file, then click Try again."
            ),
        ),
    }
}

fn spawn_ssh_tunnel(
    local_addr: &str,
    tunnel: &install::SshTunnel,
) -> Result<std::process::Child, String> {
    if tunnel.target.is_empty()
        || tunnel.target.starts_with('-')
        || tunnel
            .target
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("bad-ssh-tunnel: invalid ssh_tunnel.target".into());
    }
    let remote = tunnel
        .remote_forward
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("/run/farmd/farmd.sock");
    if remote.starts_with('-') || remote.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("bad-ssh-tunnel: invalid ssh_tunnel.remote_forward".into());
    }
    let forward = format!("{local_addr}:{remote}");
    #[cfg(windows)]
    let mut cmd = std::process::Command::new(crate::win32::system32_openssh_exe("ssh.exe"));
    #[cfg(not(windows))]
    let mut cmd = std::process::Command::new("ssh");
    cmd.args([
        "-N",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "StrictHostKeyChecking=yes",
    ]);
    if let Some(kh) = &tunnel.known_hosts_file {
        if !kh.is_file() {
            return Err(format!(
                "missing-known-hosts: pinned SSH host key file {} does not exist (TOFU disabled)",
                kh.display()
            ));
        }
        cmd.arg("-o")
            .arg(format!("UserKnownHostsFile={}", kh.display()));
    }
    cmd.arg("-i")
        .arg(&tunnel.identity_file)
        .arg("-L")
        .arg(&forward)
        .arg("--")
        .arg(&tunnel.target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map_err(|e| format!("ssh-tunnel-spawn: could not start ssh ({e})"))
}

fn tcp_accepting(addr: &str) -> bool {
    addr.parse::<std::net::SocketAddr>().ok().is_some_and(|sa| {
        std::net::TcpStream::connect_timeout(&sa, Duration::from_millis(250)).is_ok()
    })
}

struct SshTunnelSupervisor {
    stop: Arc<std::sync::atomic::AtomicBool>,
    child: Arc<std::sync::Mutex<Option<std::process::Child>>>,
}

impl SshTunnelSupervisor {
    fn start(local_addr: String, tunnel: install::SshTunnel) -> Self {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_slot: Arc<std::sync::Mutex<Option<std::process::Child>>> =
            Arc::new(std::sync::Mutex::new(None));
        let stop_bg = stop.clone();
        let child_bg = child_slot.clone();
        // Start first connection synchronously up to 3s so the initial tray poll sees live data.
        if !tcp_accepting(&local_addr) {
            if let Ok(c) = spawn_ssh_tunnel(&local_addr, &tunnel) {
                *child_slot.lock().unwrap() = Some(c);
                let deadline = Instant::now() + Duration::from_secs(4);
                while Instant::now() < deadline && !tcp_accepting(&local_addr) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        std::thread::spawn(move || {
            let mut backoff_ms = 2_000u64;
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                let alive = {
                    let mut g = child_bg.lock().unwrap();
                    match g.as_mut() {
                        Some(c) => match c.try_wait() {
                            Ok(None) => true,
                            _ => {
                                *g = None;
                                false
                            }
                        },
                        None => false,
                    }
                };
                if !alive && !tcp_accepting(&local_addr) {
                    if let Ok(c) = spawn_ssh_tunnel(&local_addr, &tunnel) {
                        *child_bg.lock().unwrap() = Some(c);
                        backoff_ms = 2_000;
                    } else {
                        backoff_ms = (backoff_ms * 2).min(30_000);
                    }
                }
                let mut waited = 0u64;
                while waited < backoff_ms && !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(250));
                    waited += 250;
                }
            }
        });
        Self {
            stop,
            child: child_slot,
        }
    }
}

impl Drop for SshTunnelSupervisor {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn ensure_ssh_keypair(cred_dir: &Path) -> Option<(PathBuf, String)> {
    let key_path = cred_dir.join("id_ed25519");
    let pub_path = cred_dir.join("id_ed25519.pub");
    if !key_path.is_file() || !pub_path.is_file() {
        let _ = std::fs::create_dir_all(cred_dir);
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(cred_dir, std::fs::Permissions::from_mode(0o700));
        }
        #[cfg(windows)]
        let mut cmd =
            std::process::Command::new(crate::win32::system32_openssh_exe("ssh-keygen.exe"));
        #[cfg(not(windows))]
        let mut cmd = std::process::Command::new("ssh-keygen");
        cmd.args(["-t", "ed25519", "-N", "", "-C", "farmd-client", "-f"])
            .arg(&key_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if !cmd.status().is_ok_and(|s| s.success()) {
            return None;
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
        #[cfg(windows)]
        {
            let _ = crate::win32::lock_token_file_to_owner(&key_path);
        }
    }
    let pub_text = std::fs::read_to_string(&pub_path).ok()?.trim().to_string();
    if pub_text.is_empty() {
        return None;
    }
    Some((key_path, pub_text))
}

fn record_manual_upgrade(config_dir: &Path, from: Option<&str>) {
    let to = env!("CARGO_PKG_VERSION");
    if let Some(from) = from.filter(|from| *from != to) {
        crate::self_update::save_update_record(
            config_dir,
            &crate::self_update::UpdateRecord {
                schema: "farmd/update-record/v1".into(),
                from_version: from.into(),
                to_version: to.into(),
                updated_ms: now_ms(),
            },
        );
    }
}

fn detect_existing_version(prefix: &Path) -> Option<String> {
    let bin = prefix
        .join("bin")
        .join(if cfg!(windows) { "farmd.exe" } else { "farmd" });
    if !bin.is_file() {
        return None;
    }
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim()
        .strip_prefix("farmd ")
        .and_then(|s| s.split_whitespace().next())
        .map(str::to_string)
}

fn check_installed_health(request: &install::Request) -> Result<health::Health, String> {
    // If an SSH tunnel is configured and the local loopback port isn't
    // already open, bring up a short-lived tunnel for this check so we
    // verify the full end-to-end path before reporting "installed".
    let mut temp_tunnel: Option<std::process::Child> = None;
    if let (Some(server), Some(tunnel)) = (&request.client.server, &request.client.ssh_tunnel) {
        if !tcp_accepting(server) {
            let mut child = spawn_ssh_tunnel(server, tunnel)?;
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                if tcp_accepting(server) {
                    break;
                }
                if let Ok(Some(status)) = child.try_wait() {
                    let mut err = String::new();
                    if let Some(mut se) = child.stderr.take() {
                        let _ = std::io::Read::read_to_string(&mut se, &mut err);
                    }
                    let msg = err.trim();
                    return Err(format!(
                        "ssh-tunnel-failed: SSH exited ({status}){}",
                        if msg.is_empty() {
                            String::new()
                        } else {
                            format!(": {msg}")
                        }
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !tcp_accepting(server) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "ssh-tunnel-timeout: SSH tunnel to {} did not open {server} within 8 seconds",
                    tunnel.target
                ));
            }
            temp_tunnel = Some(child);
        }
    }
    let mut o = Opts::default();
    o.0.insert(
        "client-config".into(),
        vec![request
            .config_dir
            .join("client.json")
            .to_string_lossy()
            .into_owned()],
    );
    let res = live_source(&o)
        .and_then(|(timeout, cfg, choice)| fetch_tray_health(&choice, cfg.as_ref(), timeout))
        .map(|(health, _)| health);
    if let Some(mut child) = temp_tunnel {
        let _ = child.kill();
        let _ = child.wait();
    }
    res
}

#[derive(Clone, Serialize)]
struct InstallDefaults {
    prefix: String,
    config_dir: String,
    units_dir: String,
    tray_autostart: bool,
    server: String,
    server_key: String,
    token_file: String,
    ssh_target: String,
    ssh_remote: String,
    ssh_identity_file: String,
    ssh_public_key: String,
}

fn default_install_defaults() -> InstallDefaults {
    let mut d = {
        #[cfg(windows)]
        {
            let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| r"C:\Users\Public".into());
            let roaming = std::env::var("APPDATA").unwrap_or_else(|_| local.clone());
            InstallDefaults {
                prefix: format!(r"{local}\farmd"),
                config_dir: format!(r"{local}\farmd\config"),
                units_dir: format!(r"{roaming}\Microsoft\Windows\Start Menu\Programs\Startup"),
                tray_autostart: true,
                server: "127.0.0.1:7411".into(),
                server_key: String::new(),
                token_file: format!(r"{local}\farmd\credentials\client.token"),
                ssh_target: String::new(),
                ssh_remote: "/run/farmd/farmd.sock".into(),
                ssh_identity_file: format!(r"{local}\farmd\credentials\id_ed25519"),
                ssh_public_key: String::new(),
            }
        }
        #[cfg(not(windows))]
        {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            InstallDefaults {
                prefix: format!("{home}/.local"),
                config_dir: format!("{home}/.config/farmd"),
                units_dir: format!("{home}/.config/systemd/user"),
                tray_autostart: true,
                server: "127.0.0.1:7411".into(),
                server_key: String::new(),
                token_file: format!("{home}/.local/state/farmd/credentials/client.token"),
                ssh_target: String::new(),
                ssh_remote: "/run/farmd/farmd.sock".into(),
                ssh_identity_file: format!("{home}/.local/state/farmd/credentials/id_ed25519"),
                ssh_public_key: String::new(),
            }
        }
    };
    // Pre-fill from an existing install's client.json when upgrading in place.
    let existing_cfg = PathBuf::from(&d.config_dir).join("client.json");
    if !existing_cfg.is_file() {
        // The token path stays this install's own: the credential is copied.
        if let Some(old) = sandboxed_installs().iter().find_map(|i| i.client()) {
            d.server = old.server.unwrap_or(d.server);
            d.server_key = old.server_key.unwrap_or(d.server_key);
        }
    }
    if let Ok(cfg) = install::load_client(&existing_cfg) {
        if let Some(s) = cfg.client.server {
            d.server = s;
        }
        if let Some(k) = cfg.client.server_key {
            d.server_key = k;
        }
        if let Some(tf) = cfg.client.token_file {
            d.token_file = tf.display().to_string();
        }
        if let Some(t) = cfg.client.ssh_tunnel {
            d.ssh_target = t.target;
            d.ssh_identity_file = t.identity_file.display().to_string();
            if let Some(rf) = t.remote_forward {
                d.ssh_remote = rf;
            }
        }
    }
    d
}

fn machine_install_defaults() -> InstallDefaults {
    let mut d = {
        #[cfg(windows)]
        {
            let prog_files =
                std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
            let prog_data =
                std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
            InstallDefaults {
                prefix: format!(r"{prog_files}\farmd"),
                config_dir: format!(r"{prog_data}\farmd\config"),
                units_dir: format!(r"{prog_data}\Microsoft\Windows\Start Menu\Programs\Startup"),
                tray_autostart: true,
                server: "127.0.0.1:7411".into(),
                server_key: String::new(),
                token_file: format!(r"{prog_data}\farmd\credentials\client.token"),
                ssh_target: String::new(),
                ssh_remote: "/run/farmd/farmd.sock".into(),
                ssh_identity_file: format!(r"{prog_data}\farmd\credentials\id_ed25519"),
                ssh_public_key: String::new(),
            }
        }
        #[cfg(not(windows))]
        {
            InstallDefaults {
                prefix: "/opt/farmd".into(),
                config_dir: "/etc/farmd".into(),
                units_dir: "/etc/systemd/user".into(),
                tray_autostart: true,
                server: "127.0.0.1:7411".into(),
                server_key: String::new(),
                token_file: "/var/lib/farmd/credentials/client.token".into(),
                ssh_target: String::new(),
                ssh_remote: "/run/farmd/farmd.sock".into(),
                ssh_identity_file: "/var/lib/farmd/credentials/id_ed25519".into(),
                ssh_public_key: String::new(),
            }
        }
    };
    let existing_cfg = PathBuf::from(&d.config_dir).join("client.json");
    if let Ok(cfg) = install::load_client(&existing_cfg) {
        if let Some(s) = cfg.client.server {
            d.server = s;
        }
        if let Some(k) = cfg.client.server_key {
            d.server_key = k;
        }
    }
    d
}

#[cfg(windows)]
fn windows_double_click() -> Result<(), String> {
    let user_d = default_install_defaults();
    let mach_d = machine_install_defaults();
    let me = std::env::current_exe().ok();
    let mut running_client_json: Option<PathBuf> = None;
    for d in [&mach_d, &user_d] {
        let installed_exe = PathBuf::from(&d.prefix).join("bin").join("farmd.exe");
        let client_json = PathBuf::from(&d.config_dir).join("client.json");
        if me.as_ref().is_some_and(|p| {
            p.to_string_lossy()
                .eq_ignore_ascii_case(&installed_exe.to_string_lossy())
        }) && client_json.is_file()
        {
            running_client_json = Some(client_json);
            break;
        }
    }
    // Double-clicking a downloaded farmd.exe (outside the install folder)
    // opens the install/upgrade wizard even when an older version is
    // already installed; double-clicking the installed copy runs the tray.
    let res = if let Some(client_json) = running_client_json {
        tray_cli(&[
            "--client-config".into(),
            client_json.to_string_lossy().into_owned(),
            "--detach-console".into(),
        ])
    } else {
        install_cli(&["gui".into()])
    };
    if let Err(ref e) = res {
        eprintln!("farmd: {e}");
        eprintln!("Press Enter to close...");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
    res
}

fn stop_installed_processes(prefix: &Path) {
    tray::host().stop_installed_processes(prefix);
}

fn cleanup_prev_binary(prefix: &Path) {
    let prev = prefix.join("bin").join(if cfg!(windows) {
        "farmd.exe.prev"
    } else {
        "farmd.prev"
    });
    let _ = std::fs::remove_file(prev);
    let exe = prefix
        .join("bin")
        .join(if cfg!(windows) { "farmd.exe" } else { "farmd" });
    // A manual install supersedes whatever an automatic one was proving.
    for marker in crate::update_trial::marker_paths(&exe) {
        let _ = std::fs::remove_file(marker);
    }
    crate::self_update::cleanup_prev_binary(&exe);
}

fn managed_install_paths(
    prefix: &Path,
    config_dir: &Path,
    units_dir: &Path,
    token_file: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        paths.push(units_dir.join("farmd-tray.cmd"));
        paths.push(config_dir.join("farmd-tray.cmd"));
        paths.push(config_dir.join("client.json"));
        paths.push(config_dir.join("control.json"));
        paths.push(config_dir.join("presence.json"));
        paths.push(config_dir.join("update-record.json"));
        paths.push(prefix.join("bin").join("farmd.exe.prev"));
        paths.push(prefix.join("bin").join("farmd.exe"));
    }
    #[cfg(not(windows))]
    {
        paths.push(
            units_dir
                .join("graphical-session.target.wants")
                .join("farmd-tray.service"),
        );
        paths.push(units_dir.join("farmd-tray.service"));
        paths.push(config_dir.join("client.json"));
        paths.push(config_dir.join("control.json"));
        paths.push(config_dir.join("presence.json"));
        paths.push(config_dir.join("update-record.json"));
        paths.push(prefix.join("bin").join("farmd.prev"));
        paths.push(prefix.join("bin").join("farmd"));
    }
    for dir in [
        prefix.join("bin"),
        config_dir.to_path_buf(),
        units_dir.to_path_buf(),
    ] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with(".farmd-backup-") {
                    paths.push(entry.path());
                }
            }
        }
    }
    if let Some(tf) = token_file {
        if tf.starts_with(config_dir)
            || tf.parent().is_some_and(|p| {
                p.file_name().is_some_and(|n| n == "credentials") && p.starts_with(prefix)
            })
        {
            paths.push(tf.to_path_buf());
        }
    }
    let default_tok = PathBuf::from(&default_install_defaults().token_file);
    if (default_tok.starts_with(prefix) || default_tok.starts_with(config_dir))
        && !paths.contains(&default_tok)
    {
        paths.push(default_tok);
    }
    let exe = prefix
        .join("bin")
        .join(if cfg!(windows) { "farmd.exe" } else { "farmd" });
    paths.extend(crate::update_trial::marker_paths(&exe));
    paths.extend(crate::self_update::retired_binaries(&exe));
    for extra in [
        config_dir.join("update-status.json"),
        prefix.join(".install.lock"),
        config_dir.join(".install.lock"),
        config_dir.join("service.json"),
        machine_endpoint_path(config_dir),
        prefix.join("credentials").join("known_hosts"),
        prefix.join("credentials").join("id_ed25519"),
        prefix.join("credentials").join("id_ed25519.pub"),
    ] {
        if !paths.contains(&extra) {
            paths.push(extra);
        }
    }
    paths
}

fn remove_managed_install(
    prefix: &Path,
    config_dir: &Path,
    units_dir: &Path,
    token_file: Option<&Path>,
) -> Result<Vec<String>, String> {
    let is_machine = config_dir.join("service.json").is_file()
        || PathBuf::from(machine_install_defaults().config_dir) == config_dir;
    remove_managed_install_with_scope(prefix, config_dir, units_dir, token_file, is_machine)
}

fn remove_managed_install_with_scope(
    prefix: &Path,
    config_dir: &Path,
    units_dir: &Path,
    token_file: Option<&Path>,
    all_users: bool,
) -> Result<Vec<String>, String> {
    #[cfg(windows)]
    if all_users {
        crate::machine_service::configure_windows_tray_task(None)?;
        let _ = crate::machine_service::remove_windows_service();
    }
    stop_installed_processes(prefix);
    #[cfg(windows)]
    crate::win32::unregister_windows_uninstall_scope(all_users);
    #[cfg(not(windows))]
    let _ = all_users;
    let self_exe = std::env::current_exe().ok();
    let mut removed = Vec::new();
    for path in managed_install_paths(prefix, config_dir, units_dir, token_file) {
        if !path.exists() && !path.is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            let is_self = self_exe.as_ref().is_some_and(|me| {
                if me
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
                {
                    return true;
                }
                match (std::fs::canonicalize(me), std::fs::canonicalize(&path)) {
                    (Ok(a), Ok(b)) => a
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&b.to_string_lossy()),
                    _ => false,
                }
            });
            let schedule_self_delete = is_self || {
                if std::fs::remove_file(&path).is_ok() {
                    removed.push(path.display().to_string());
                    continue;
                }
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            };
            if schedule_self_delete {
                // Running binary on Windows cannot unlink itself directly;
                // schedule retried deletion + empty-dir cleanup after process exit.
                // All paths are validated against cmd metacharacters and passed
                // via environment variables into a fixed static command string
                // run by %SystemRoot%\System32\cmd.exe (HIGH-5, HIGH-6).
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                crate::win32::disable_std_handle_inheritance();
                let bin_dir = prefix.join("bin");
                let cred_dir = prefix.join("credentials");
                if let Ok(plan) =
                    windows_self_delete_cmd_and_env(&path, &bin_dir, config_dir, &cred_dir, prefix)
                {
                    let mut cmd = std::process::Command::new(crate::win32::system32_exe("cmd.exe"));
                    cmd.raw_arg(&plan.raw_args)
                        .current_dir(std::env::temp_dir())
                        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    for (k, v) in plan.envs {
                        cmd.env(k, v);
                    }
                    let _ = cmd.spawn();
                    removed.push(format!("{} (scheduled on exit)", path.display()));
                }
                continue;
            }
            continue;
        }
        #[cfg(not(windows))]
        {
            let _ = &self_exe;
            if std::fs::remove_file(&path).is_ok() {
                removed.push(path.display().to_string());
            }
        }
    }
    // Best-effort cleanup of empty managed directories (never deletes non-empty user dirs).
    let state_dir = config_dir.parent().unwrap_or(config_dir).join("state");
    let config_parent_creds = config_dir
        .parent()
        .unwrap_or(config_dir)
        .join("credentials");
    for dir in [
        prefix.join("bin"),
        config_dir.to_path_buf(),
        state_dir,
        config_parent_creds,
        prefix.join("credentials"),
        config_dir.parent().unwrap_or(config_dir).to_path_buf(),
        prefix.to_path_buf(),
    ] {
        let _ = std::fs::remove_dir(&dir);
    }
    Ok(removed)
}

fn uninstall_cli(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &["prefix", "config-dir", "units-dir", "scope"],
        &["yes"],
    )?;
    let scope = match o.get("scope") {
        Some("machine") => "machine",
        Some("user") => "user",
        Some(other) => {
            return Err(format!(
                "bad-install-scope: --scope must be user or machine (got {other:?})"
            ))
        }
        None => {
            let m = machine_install_defaults();
            if o.get("prefix").is_none()
                && PathBuf::from(&m.config_dir).join("client.json").is_file()
            {
                "machine"
            } else {
                "user"
            }
        }
    };
    let all_users = scope == "machine";
    let d = if all_users {
        machine_install_defaults()
    } else {
        default_install_defaults()
    };
    let prefix = PathBuf::from(o.get("prefix").unwrap_or(&d.prefix));
    let config_dir = PathBuf::from(o.get("config-dir").unwrap_or(&d.config_dir));
    let units_dir = PathBuf::from(o.get("units-dir").unwrap_or(&d.units_dir));
    let token_from_cfg = std::fs::read_to_string(config_dir.join("service.json"))
        .or_else(|_| std::fs::read_to_string(config_dir.join("client.json")))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("client")
                .and_then(|c| c.get("token_file"))
                .or_else(|| v.get("token_file"))
                .and_then(|x| x.as_str())
                .map(PathBuf::from)
        })
        .or_else(|| Some(PathBuf::from(&d.token_file)));
    let removed = remove_managed_install_with_scope(
        &prefix,
        &config_dir,
        &units_dir,
        token_from_cfg.as_deref(),
        all_users,
    )?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema": "farmd/uninstall/v1",
            "install_scope": scope,
            "removed": removed,
        }))
        .unwrap()
    );
    Ok(())
}

fn spawn_installed_tray(request: &install::Request) -> Result<std::process::Child, String> {
    let bin_name = if cfg!(windows) { "farmd.exe" } else { "farmd" };
    let bin = request.prefix.join("bin").join(bin_name);
    let client_json = request.config_dir.join("client.json");
    #[cfg(windows)]
    crate::win32::disable_std_handle_inheritance();
    let mut command = std::process::Command::new(&bin);
    command
        .arg("tray")
        .arg("--client-config")
        .arg(&client_json)
        .arg("--detach-console")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    command
        .spawn()
        .map_err(|e| format!("start-tray {}: {e}", bin.display()))
}

/// The visible walkthrough. It serves the same plan, apply, and
/// status the CLI prints, over the dashboard's loopback server and
/// guards, and it opens the system browser with a single-use code
/// rather than the bearer token. When no `--request` was supplied,
/// it opens in `setup` phase with editable defaults so a user who
/// double-clicked `farmd.exe` can preview, install, and launch the
/// tray without hand-authoring a JSON file first.
#[allow(clippy::too_many_arguments)]
fn install_gui(
    initial_request: Option<install::Request>,
    initial_code: Option<https_wire::ConnectionCode>,
    initial_code_file: Option<PathBuf>,
    keep_code_file: bool,
    self_bytes: Vec<u8>,
    listen: &str,
    open: bool,
    uninstall_mode: bool,
    initial_scope: String,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    #[derive(Clone, Serialize)]
    struct Step {
        id: String,
        label: String,
        state: String,
        detail: String,
    }
    #[derive(Clone, Serialize)]
    struct Session {
        schema: String,
        version: String,
        existing_version: Option<String>,
        commit: String,
        scope: String,
        install_scope: String,
        elevated: bool,
        per_user_existing: Option<String>,
        user_defaults: Option<InstallDefaults>,
        machine_defaults: Option<InstallDefaults>,
        phase: String,
        code_from_file: bool,
        defaults: Option<InstallDefaults>,
        steps: Vec<Step>,
        report: Option<install::Report>,
        health: Option<health::Health>,
        health_hint: String,
        update_notice: Option<String>,
        tray_launched: bool,
        #[serde(default)]
        removed: Vec<String>,
        error: String,
    }
    const LABELS: [(&str, &str); 6] = [
        ("binary", "Copy farmd binary"),
        ("client-config", "Write client config"),
        ("tray-unit", install::TRAY_STEP_LABEL),
        ("tray-enabled-link", "Enable autostart at sign-in"),
        ("health", "Checking the connection to the farm"),
        ("setup", "Verify installed files"),
    ];
    fn make_steps(plan: Option<&install::Report>) -> Vec<Step> {
        LABELS
            .iter()
            .map(|(id, label)| Step {
                id: (*id).into(),
                label: (*label).into(),
                state: if plan.is_some_and(|p| {
                    p.actions
                        .iter()
                        .any(|a| a.kind == *id && a.action == "unchanged")
                }) {
                    "unchanged".into()
                } else {
                    "waiting".into()
                },
                detail: String::new(),
            })
            .collect()
    }
    let user_defaults_val = default_install_defaults();
    let machine_defaults_val = machine_install_defaults();
    let per_user_existing =
        detect_existing_version(Path::new(&user_defaults_val.prefix)).or_else(|| {
            sandboxed_installs()
                .iter()
                .find_map(|old| detect_existing_version(&old.prefix))
        });
    let machine_existing = detect_existing_version(Path::new(&machine_defaults_val.prefix));
    let (initial_phase, initial_plan, defaults, initial_removed, existing_version) =
        if uninstall_mode {
            let is_mach = initial_scope == "machine"
                || PathBuf::from(&machine_defaults_val.config_dir)
                    .join("client.json")
                    .is_file();
            let d = if is_mach {
                machine_defaults_val.clone()
            } else {
                user_defaults_val.clone()
            };
            let existing: Vec<String> = managed_install_paths(
                Path::new(&d.prefix),
                Path::new(&d.config_dir),
                Path::new(&d.units_dir),
                Some(Path::new(&d.token_file)),
            )
            .into_iter()
            .filter(|p| p.exists() || p.is_symlink())
            .map(|p| p.display().to_string())
            .collect();
            let ev = detect_existing_version(Path::new(&d.prefix));
            ("uninstall-confirm", None, None, existing, ev)
        } else {
            match &initial_request {
                Some(req) => {
                    let plan = install::run("plan", req, &self_bytes)?;
                    let ev = detect_existing_version(&req.prefix);
                    ("planned", Some(plan), None, Vec::new(), ev)
                }
                None => {
                    let mut d = if initial_scope == "machine" {
                        machine_defaults_val.clone()
                    } else {
                        user_defaults_val.clone()
                    };
                    if let Some(ref code) = initial_code {
                        d.server = code.server.clone();
                        d.server_key = code.server_key.clone();
                    }
                    let ev = if initial_scope == "machine" {
                        machine_existing.clone().or(per_user_existing.clone())
                    } else {
                        per_user_existing.clone()
                    };
                    // Read-only check for an existing SSH public key; never write
                    // files before the user clicks Install (and HTTPS mode needs no SSH key).
                    let pub_path = PathBuf::from(&d.ssh_identity_file).with_extension("pub");
                    if let Ok(pub_key) = std::fs::read_to_string(&pub_path) {
                        let trimmed = pub_key.trim().to_string();
                        if !trimmed.is_empty() {
                            d.ssh_public_key = trimmed;
                        }
                    }
                    ("setup", None, Some(d), Vec::new(), ev)
                }
            }
        };
    let has_preloaded_code = initial_code.is_some();
    let trusted_prefix = initial_request
        .as_ref()
        .map(|r| r.prefix.clone())
        .unwrap_or_else(|| PathBuf::from(default_install_defaults().prefix));
    let trusted_machine_prefix = PathBuf::from(&machine_defaults_val.prefix);
    let selected_scope_state = Arc::new(Mutex::new(initial_scope.clone()));
    let active_request = Arc::new(Mutex::new(initial_request));
    let pending_token: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let pending_known_hosts: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let preloaded_code: Arc<Mutex<Option<https_wire::ConnectionCode>>> =
        Arc::new(Mutex::new(initial_code.clone()));
    let pending_code: Arc<Mutex<Option<https_wire::ConnectionCode>>> =
        Arc::new(Mutex::new(initial_code));
    let pending_code_file: Arc<Mutex<Option<PathBuf>>> =
        Arc::new(Mutex::new(initial_code_file.clone()));
    let launched_tray: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
    let last_activity = Arc::new(AtomicU64::new(now_ms()));
    let session = Arc::new(Mutex::new(Session {
        schema: "farmd/install-session/v1".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        existing_version,
        commit: option_env!("FARMD_SOURCE_COMMIT")
            .unwrap_or("")
            .chars()
            .take(12)
            .collect(),
        scope: INSTALL_SCOPE.into(),
        install_scope: initial_scope.clone(),
        elevated: is_elevated(),
        per_user_existing,
        user_defaults: Some(user_defaults_val),
        machine_defaults: if cfg!(windows) {
            Some(machine_defaults_val)
        } else {
            None
        },
        phase: initial_phase.into(),
        code_from_file: has_preloaded_code,
        defaults,
        steps: make_steps(initial_plan.as_ref()),
        report: initial_plan,
        health: None,
        health_hint: String::new(),
        update_notice: None,
        tray_launched: false,
        removed: initial_removed,
        error: String::new(),
    }));
    // Idle-exit watchdog: exits the local installer automatically once
    // finished/failed/uninstalled (5 min idle) or abandoned (15 min idle).
    {
        let watch_session = session.clone();
        let watch_activity = last_activity.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(15));
            let idle_ms = now_ms().saturating_sub(watch_activity.load(Ordering::Relaxed));
            let phase = watch_session.lock().unwrap().phase.clone();
            let limit_ms = match phase.as_str() {
                "done"
                | "installed-health-failed"
                | "uninstalled"
                | "rolled-back"
                | "recovery-owed" => 5 * 60 * 1000,
                "running" => u64::MAX,
                _ => 15 * 60 * 1000,
            };
            if idle_ms >= limit_ms {
                std::process::exit(0);
            }
        });
    }
    let token = dashboard::mint_token()?;
    let code = Arc::new(Mutex::new(Some((
        dashboard::mint_token()?,
        Instant::now() + Duration::from_secs(60),
    ))));
    let addr = dashboard::loopback(listen)?;
    let max_body = 16 * 1024;
    dashboard::serve_loopback_with_body(addr, "installer", max_body, move |bound| {
        let handoff = code.lock().unwrap().as_ref().unwrap().0.clone();
        let url = format!("http://{bound}/#code={handoff}");
        println!(
            "{}",
            json!({"installer": format!("http://{bound}/"), "phase": initial_phase})
        );
        let _ = std::io::stdout().flush();
        // The code is what the opener sees, and it's worth one race
        // against the browser that's already starting. The token
        // isn't. A browser that won't take the page gets the same
        // line `--no-open` prints, because the alternative is a
        // walkthrough serving on loopback with nobody able to
        // authenticate to it, and nothing on the terminal saying why.
        let opened = if open {
            match open_url(&url) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("farmd install: {e}; open the installer_url below instead");
                    false
                }
            }
        } else {
            false
        };
        if !opened {
            println!("{}", json!({"installer_url": url}));
            let _ = std::io::stdout().flush();
        } else if initial_phase == "setup" {
            eprintln!("farmd installer opened in your browser. Close this window when finished.");
        }
        let host = bound.to_string();
        Arc::new(move |req: &dashboard::Request| {
            last_activity.store(now_ms(), Ordering::Relaxed);
            let route_max_body = if req.method == "POST"
                && matches!(req.path.as_str(), "/api/plan" | "/api/recheck")
            {
                max_body
            } else {
                0
            };
            if let Err(r) = dashboard::guard_body(req, &host, &["GET", "POST"], route_max_body) {
                return r;
            }
            let page = |ct, body: &str| dashboard::Response {
                status: 200,
                content_type: ct,
                body: body.as_bytes().to_vec(),
                set_cookie: None,
            };
            let given = match dashboard::header(req, "authorization") {
                Ok(v) => v
                    .and_then(|v| v.strip_prefix("Bearer "))
                    .map(str::to_string),
                Err(status) => return dashboard::error(status, "bad-request"),
            };
            if req.path == "/api/handoff" && req.method == "POST" {
                let mut held = code.lock().unwrap();
                let ok = held.as_ref().is_some_and(|(c, until)| {
                    Instant::now() < *until
                        && given
                            .as_deref()
                            .is_some_and(|g| dashboard::token_matches(g, c))
                });
                if !ok {
                    return dashboard::error(401, "unauthorized");
                }
                *held = None;
                return page("application/json", &json!({"token": token}).to_string());
            }
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/") => page("text/html; charset=utf-8", include_str!("install.html")),
                ("GET", "/app.js") => {
                    page("text/javascript; charset=utf-8", include_str!("install.js"))
                }
                ("GET", "/app.css") => {
                    page("text/css; charset=utf-8", include_str!("dashboard.css"))
                }
                ("GET", "/favicon.ico") => dashboard::Response {
                    status: 204,
                    content_type: "image/x-icon",
                    body: Vec::new(),
                    set_cookie: None,
                },
                ("GET", "/api/install.json")
                | ("POST", "/api/plan")
                | ("POST", "/api/apply")
                | ("POST", "/api/recheck")
                | ("POST", "/api/undo")
                | ("POST", "/api/close")
                | ("POST", "/api/relaunch-elevated")
                | ("POST", "/api/start-tray") => {
                    if !given
                        .as_deref()
                        .is_some_and(|g| dashboard::token_matches(g, &token))
                    {
                        return dashboard::error(401, "unauthorized");
                    }
                    if req.path == "/api/relaunch-elevated" {
                        #[cfg(windows)]
                        {
                            let mut args = String::from("install gui --scope machine");
                            if let Some(ref cf) = *pending_code_file.lock().unwrap() {
                                args.push_str(&format!(" --code-file \"{}\"", cf.display()));
                            }
                            if let Err(e) = crate::win32::relaunch_elevated(&args) {
                                return dashboard::Response {
                                    status: 500,
                                    content_type: "application/json",
                                    body: json!({"error": e}).to_string().into_bytes(),
                                    set_cookie: None,
                                };
                            }
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_millis(300));
                                std::process::exit(0);
                            });
                            return page("application/json", r#"{"relaunched":true}"#);
                        }
                        #[cfg(not(windows))]
                        {
                            return dashboard::error(400, "not-supported-on-this-platform");
                        }
                    }
                    if req.path == "/api/plan" {
                        let mut s = session.lock().unwrap();
                        if !matches!(s.phase.as_str(), "setup" | "planned") {
                            return dashboard::error(409, "already-running");
                        }
                        let mut raw_val =
                            match serde_json::from_slice::<serde_json::Value>(&req.body) {
                                Ok(v) => v,
                                Err(e) => {
                                    s.error = format!("bad-install-request: {e}");
                                    return page(
                                        "application/json",
                                        &serde_json::to_string(&*s).unwrap(),
                                    );
                                }
                            };
                        let req_scope = raw_val
                            .as_object_mut()
                            .and_then(|o| o.remove("install_scope"))
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_else(|| "user".into());
                        let req_scope = if req_scope == "machine" {
                            "machine".to_string()
                        } else {
                            "user".to_string()
                        };
                        *selected_scope_state.lock().unwrap() = req_scope.clone();
                        s.install_scope = req_scope.clone();
                        let pasted_token = raw_val
                            .as_object_mut()
                            .and_then(|o| o.remove("token"))
                            .and_then(|v| v.as_str().map(|t| t.trim().to_string()))
                            .filter(|t| !t.is_empty());
                        let pasted_kh = raw_val
                            .as_object_mut()
                            .and_then(|o| o.remove("ssh_known_hosts"))
                            .and_then(|v| v.as_str().map(|t| t.trim().to_string()))
                            .filter(|t| !t.is_empty());
                        let pasted_code_str = raw_val
                            .as_object_mut()
                            .and_then(|o| o.remove("connection_code"))
                            .and_then(|v| v.as_str().map(|t| t.trim().to_string()))
                            .filter(|t| !t.is_empty());
                        // Reject connection_code_file over HTTP (CLI --code-file only — HIGH-7).
                        if raw_val
                            .as_object_mut()
                            .and_then(|o| o.remove("connection_code_file"))
                            .is_some()
                        {
                            *active_request.lock().unwrap() = None;
                            *pending_token.lock().unwrap() = None;
                            *pending_known_hosts.lock().unwrap() = None;
                            *pending_code.lock().unwrap() = None;
                            *pending_code_file.lock().unwrap() = None;
                            s.steps = make_steps(None);
                            s.report = None;
                            s.phase = "setup".into();
                            s.error = "bad-install-request: connection_code_file is only accepted via the --code-file CLI option, not over HTTP".into();
                            return page("application/json", &serde_json::to_string(&*s).unwrap());
                        }
                        let (parsed_code, resolved_code_file) = match pasted_code_str {
                            Some(ref raw) => match https_wire::parse_connection_code(raw) {
                                Ok(c) => (Some(c), None),
                                Err(msg) => {
                                    *active_request.lock().unwrap() = None;
                                    *pending_token.lock().unwrap() = None;
                                    *pending_known_hosts.lock().unwrap() = None;
                                    *pending_code.lock().unwrap() = None;
                                    *pending_code_file.lock().unwrap() = None;
                                    s.steps = make_steps(None);
                                    s.report = None;
                                    s.phase = "setup".into();
                                    s.error = msg;
                                    return page(
                                        "application/json",
                                        &serde_json::to_string(&*s).unwrap(),
                                    );
                                }
                            },
                            None => (
                                preloaded_code.lock().unwrap().clone(),
                                initial_code_file.clone(),
                            ),
                        };
                        match serde_json::from_value::<install::Request>(raw_val)
                            .map_err(|e| format!("bad-install-request: {e}"))
                            .and_then(|mut parsed| {
                                if let Some(ref code) = parsed_code {
                                    parsed.client.server = Some(code.server.clone());
                                    parsed.client.server_key = Some(code.server_key.clone());
                                    parsed.client.ssh_tunnel = None;
                                    if !code.release_keys.is_empty() {
                                        parsed.client.release_keys = code.release_keys.clone();
                                    }
                                }
                                if let Some(ref kh_line) = pasted_kh {
                                    let _ = kh_line;
                                    if let Some(ref mut tunnel) = parsed.client.ssh_tunnel {
                                        if tunnel.known_hosts_file.is_none() {
                                            if let Some(cred_dir) = tunnel.identity_file.parent() {
                                                tunnel.known_hosts_file =
                                                    Some(cred_dir.join("known_hosts"));
                                            }
                                        }
                                    }
                                }
                                install::run("plan", &parsed, &self_bytes)
                                    .map(|plan| (parsed, plan))
                            }) {
                            Ok((parsed, plan)) => {
                                // Only probe existing_version on trusted default/CLI prefixes;
                                // never execute an arbitrary binary named in POST /api/plan (HIGH-7).
                                s.existing_version = if parsed.prefix == trusted_prefix
                                    || parsed.prefix == trusted_machine_prefix
                                {
                                    detect_existing_version(&parsed.prefix).or_else(|| {
                                        if req_scope == "machine" {
                                            s.per_user_existing.clone()
                                        } else {
                                            None
                                        }
                                    })
                                } else {
                                    None
                                };
                                *active_request.lock().unwrap() = Some(parsed);
                                *pending_token.lock().unwrap() = pasted_token;
                                *pending_known_hosts.lock().unwrap() = pasted_kh;
                                *pending_code.lock().unwrap() = parsed_code;
                                *pending_code_file.lock().unwrap() = resolved_code_file;
                                s.steps = make_steps(Some(&plan));
                                s.report = Some(plan);
                                s.phase = "planned".into();
                                s.error.clear();
                            }
                            Err(msg) => {
                                *active_request.lock().unwrap() = None;
                                *pending_token.lock().unwrap() = None;
                                *pending_known_hosts.lock().unwrap() = None;
                                *pending_code.lock().unwrap() = None;
                                s.steps = make_steps(None);
                                s.report = None;
                                s.phase = "setup".into();
                                s.error = msg;
                            }
                        }
                        return page("application/json", &serde_json::to_string(&*s).unwrap());
                    }
                    if req.path == "/api/recheck" {
                        let req_val = {
                            let s = session.lock().unwrap();
                            if !matches!(s.phase.as_str(), "done" | "installed-health-failed") {
                                return dashboard::error(409, "not-installed");
                            }
                            active_request.lock().unwrap().clone()
                        };
                        let mut req_val = match req_val {
                            Some(r) => r,
                            None => return dashboard::error(409, "not-installed"),
                        };
                        if !req.body.is_empty() {
                            let parsed_body =
                                serde_json::from_slice::<serde_json::Value>(&req.body).ok();
                            let retry_code = parsed_body
                                .as_ref()
                                .and_then(|v| v.get("connection_code"))
                                .and_then(|t| t.as_str())
                                .map(|t| t.trim().to_string())
                                .filter(|t| !t.is_empty());
                            if let Some(raw_code) = retry_code {
                                match https_wire::parse_connection_code(&raw_code).and_then(
                                    |code| {
                                        let (tok, _, _) = https_wire::redeem_pairing_code(
                                            &code,
                                            Duration::from_secs(15),
                                        )?;
                                        Ok((code, tok))
                                    },
                                ) {
                                    Ok((code, tok)) => {
                                        req_val.client.server = Some(code.server);
                                        req_val.client.server_key = Some(code.server_key);
                                        req_val.client.ssh_tunnel = None;
                                        if !code.release_keys.is_empty() {
                                            req_val.client.release_keys = code.release_keys;
                                        }
                                        if let Some(tf) = &req_val.client.token_file {
                                            if let Err(e) =
                                                write_private_token_file(Path::new(tf), &tok)
                                            {
                                                let mut s = session.lock().unwrap();
                                                s.health_hint =
                                                    format!("Could not save token file: {e}");
                                                return page(
                                                    "application/json",
                                                    &serde_json::to_string(&*s).unwrap(),
                                                );
                                            }
                                        }
                                        let _ = install::run("apply", &req_val, &self_bytes);
                                        *active_request.lock().unwrap() = Some(req_val.clone());
                                    }
                                    Err(e) => {
                                        let mut s = session.lock().unwrap();
                                        s.health_hint = format!(
                                            "Could not redeem connection code: {e}. Generate a fresh code on your farm portal and click Try again."
                                        );
                                        return page(
                                            "application/json",
                                            &serde_json::to_string(&*s).unwrap(),
                                        );
                                    }
                                }
                            } else {
                                let retry_tok = parsed_body
                                    .as_ref()
                                    .and_then(|v| v.get("token"))
                                    .and_then(|t| t.as_str())
                                    .map(|t| t.trim().to_string())
                                    .filter(|t| !t.is_empty());
                                if let Some(tok) = retry_tok {
                                    if let Some(tf) = &req_val.client.token_file {
                                        if let Err(e) =
                                            write_private_token_file(Path::new(tf), &tok)
                                        {
                                            let mut s = session.lock().unwrap();
                                            s.health_hint =
                                                format!("Could not save token file: {e}");
                                            return page(
                                                "application/json",
                                                &serde_json::to_string(&*s).unwrap(),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        let health = check_installed_health(&req_val);
                        let mut s = session.lock().unwrap();
                        match &health {
                            Ok(h) if h.backend.reachable => {
                                s.health = Some(h.clone());
                                s.steps[4].state = "done".into();
                                s.steps[4].detail.clear();
                                s.steps[5].state = "done".into();
                                s.steps[5].detail.clear();
                                s.health_hint.clear();
                                if req_val.tray_autostart && !s.tray_launched {
                                    if let Ok(child) = spawn_installed_tray(&req_val) {
                                        *launched_tray.lock().unwrap() = Some(child);
                                        s.tray_launched = true;
                                    }
                                }
                                s.phase = "done".into();
                            }
                            _ => {
                                if let Ok(h) = &health {
                                    s.health = Some(h.clone());
                                }
                                let (detail, hint) = diagnose_install_health(&req_val, &health);
                                s.steps[4].state = "failed".into();
                                s.steps[4].detail = detail;
                                s.health_hint = hint;
                                s.phase = "installed-health-failed".into();
                            }
                        }
                        return page("application/json", &serde_json::to_string(&*s).unwrap());
                    }
                    if req.path == "/api/close" {
                        std::thread::spawn(|| {
                            std::thread::sleep(Duration::from_millis(150));
                            std::process::exit(0);
                        });
                        return page("application/json", r#"{"closed":true}"#);
                    }
                    if req.path == "/api/undo" {
                        if let Some(mut child) = launched_tray.lock().unwrap().take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        let req_opt = active_request.lock().unwrap().clone();
                        let d = default_install_defaults();
                        let removed = match req_opt {
                            Some(r) => remove_managed_install(
                                &r.prefix,
                                &r.config_dir,
                                &r.units_dir,
                                r.client.token_file.as_deref().map(Path::new),
                            ),
                            None => remove_managed_install(
                                Path::new(&d.prefix),
                                Path::new(&d.config_dir),
                                Path::new(&d.units_dir),
                                Some(Path::new(&d.token_file)),
                            ),
                        };
                        let mut s = session.lock().unwrap();
                        let removed = match removed {
                            Ok(removed) => removed,
                            Err(e) => {
                                s.error = e;
                                return page(
                                    "application/json",
                                    &serde_json::to_string(&*s).unwrap(),
                                );
                            }
                        };
                        s.tray_launched = false;
                        s.health = None;
                        s.health_hint.clear();
                        s.error.clear();
                        s.removed = removed;
                        s.phase = "uninstalled".into();
                        return page("application/json", &serde_json::to_string(&*s).unwrap());
                    }
                    if req.path == "/api/start-tray" {
                        let mut s = session.lock().unwrap();
                        if !matches!(s.phase.as_str(), "done" | "installed-health-failed") {
                            return dashboard::error(409, "not-installed");
                        }
                        let Some(req_val) = active_request.lock().unwrap().clone() else {
                            return dashboard::error(409, "not-installed");
                        };
                        match spawn_installed_tray(&req_val) {
                            Ok(child) => {
                                *launched_tray.lock().unwrap() = Some(child);
                                s.tray_launched = true;
                                s.error.clear();
                            }
                            Err(msg) => {
                                s.error = msg;
                            }
                        }
                        return page("application/json", &serde_json::to_string(&*s).unwrap());
                    }
                    if req.path == "/api/apply" {
                        let mut s = session.lock().unwrap();
                        if s.phase != "planned" {
                            return dashboard::error(409, "already-running");
                        }
                        let Some(mut request) = active_request.lock().unwrap().clone() else {
                            return dashboard::error(409, "not-planned");
                        };
                        let token_to_write = pending_token.lock().unwrap().take();
                        let kh_to_write = pending_known_hosts.lock().unwrap().take();
                        let code_to_redeem = pending_code.lock().unwrap().take();
                        let code_file_to_delete = pending_code_file.lock().unwrap().take();
                        let apply_scope = selected_scope_state.lock().unwrap().clone();
                        if apply_scope != "machine" {
                            adopt_existing_user_install(
                                &mut request,
                                token_to_write.is_some() || code_to_redeem.is_some(),
                            );
                            *active_request.lock().unwrap() = Some(request.clone());
                        }
                        s.phase = "running".into();
                        drop(s);
                        let (session, self_bytes, launched_tray, active_request_bg) = (
                            session.clone(),
                            self_bytes.clone(),
                            launched_tray.clone(),
                            active_request.clone(),
                        );
                        std::thread::spawn(move || {
                            if apply_scope == "machine" {
                                let mut redeem_err: Option<String> = None;
                                let mut fresh_tok = token_to_write;
                                if let Some(code) = code_to_redeem {
                                    match https_wire::redeem_pairing_code(
                                        &code,
                                        Duration::from_secs(15),
                                    ) {
                                        Ok((tok, _, _)) => {
                                            fresh_tok = Some(tok);
                                            if !keep_code_file {
                                                if let Some(ref cf) = code_file_to_delete {
                                                    let _ = std::fs::remove_file(cf);
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            redeem_err = Some(format!(
                                                "Could not redeem connection code: {e}"
                                            ));
                                        }
                                    }
                                }
                                let mark = session.clone();
                                let cb = move |kind: &str| {
                                    if let Some(step) =
                                        mark.lock().unwrap().steps.iter_mut().find(|x| x.id == kind)
                                    {
                                        step.state = "done".into();
                                    }
                                };
                                let applied = apply_machine_install(
                                    &request,
                                    fresh_tok.as_deref(),
                                    &self_bytes,
                                    Some(&cb),
                                );
                                match applied {
                                    Err(msg) => {
                                        let mut s = session.lock().unwrap();
                                        s.phase = "rolled-back".into();
                                        s.error = msg;
                                        return;
                                    }
                                    Ok(out) => {
                                        *active_request_bg.lock().unwrap() =
                                            Some(out.public_request.clone());
                                        {
                                            let mut s = session.lock().unwrap();
                                            for a in &out.report.actions {
                                                if let Some(step) =
                                                    s.steps.iter_mut().find(|x| x.id == a.kind)
                                                {
                                                    step.state = if a.action == "unchanged" {
                                                        "unchanged".into()
                                                    } else {
                                                        "done".into()
                                                    };
                                                }
                                            }
                                            record_manual_upgrade(
                                                &out.public_request.config_dir,
                                                s.existing_version
                                                    .as_deref()
                                                    .or(out.migrated_from_user.as_deref()),
                                            );
                                            s.report = Some(out.report);
                                            s.update_notice =
                                                self_update_notice(&out.public_request.client)
                                                    .map(str::to_string);
                                        }
                                        let health = if let Some(ref re) = redeem_err {
                                            Err(re.clone())
                                        } else {
                                            check_installed_health(&out.public_request)
                                        };
                                        let mut s = session.lock().unwrap();
                                        match &health {
                                            Ok(h) if h.backend.reachable => {
                                                s.health = Some(h.clone());
                                                s.steps[4].state = "done".into();
                                                s.steps[4].detail.clear();
                                                s.steps[5].state = "done".into();
                                                s.steps[5].detail.clear();
                                                s.health_hint.clear();
                                                s.phase = "done".into();
                                            }
                                            _ => {
                                                let (detail, hint) = if let Some(re) = redeem_err {
                                                    (
                                                        "pairing-failed".into(),
                                                        format!(
                                                            "{re}. Paste a fresh connection code from your farm portal below and click Try again, or click Undo install."
                                                        ),
                                                    )
                                                } else {
                                                    diagnose_install_health(
                                                        &out.public_request,
                                                        &health,
                                                    )
                                                };
                                                s.steps[4].state = "failed".into();
                                                s.steps[4].detail = detail;
                                                s.steps[5].state = "waiting".into();
                                                s.steps[5].detail = "not connected".into();
                                                s.health_hint = hint;
                                                s.phase = "installed-health-failed".into();
                                            }
                                        }
                                        return;
                                    }
                                }
                            }
                            // Stop any running older tray and dashboards before upgrading files in place.
                            stop_installed_processes(&request.prefix);
                            if let Some(ref tunnel) = request.client.ssh_tunnel {
                                if let Some(cred_dir) = tunnel.identity_file.parent() {
                                    let _ = ensure_ssh_keypair(cred_dir);
                                }
                            }
                            let mut redeem_err: Option<String> = None;
                            if let Some(code) = code_to_redeem {
                                match https_wire::redeem_pairing_code(
                                    &code,
                                    Duration::from_secs(15),
                                ) {
                                    Ok((tok, _, _)) => {
                                        if let Some(tf) = request.client.token_file.as_deref() {
                                            if let Err(e) =
                                                write_private_token_file(Path::new(tf), &tok)
                                            {
                                                redeem_err = Some(format!(
                                                    "Could not save credential file: {e}"
                                                ));
                                            } else if !keep_code_file {
                                                if let Some(ref cf) = code_file_to_delete {
                                                    let _ = std::fs::remove_file(cf);
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        redeem_err =
                                            Some(format!("Could not redeem connection code: {e}"));
                                    }
                                }
                            } else if let (Some(tok), Some(tf)) =
                                (token_to_write, request.client.token_file.as_deref())
                            {
                                if let Err(e) = write_private_token_file(Path::new(tf), &tok) {
                                    redeem_err = Some(format!("Could not save token file: {e}"));
                                }
                            }
                            if let (Some(kh_line), Some(kh_path)) = (
                                kh_to_write,
                                request
                                    .client
                                    .ssh_tunnel
                                    .as_ref()
                                    .and_then(|t| t.known_hosts_file.as_deref()),
                            ) {
                                if let Some(parent) = kh_path.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                #[cfg(not(windows))]
                                let _ = atomic_write(kh_path, format!("{kh_line}\n").as_bytes());
                                #[cfg(windows)]
                                let _ = crate::win32::write_owner_only_file(
                                    kh_path,
                                    format!("{kh_line}\n").as_bytes(),
                                );
                            }
                            let mark = session.clone();
                            let applied = install::run_progress(
                                "apply",
                                &request,
                                &self_bytes,
                                &move |kind| {
                                    if let Some(step) =
                                        mark.lock().unwrap().steps.iter_mut().find(|x| x.id == kind)
                                    {
                                        step.state = "done".into();
                                    }
                                },
                            );
                            let mut s = session.lock().unwrap();
                            match applied {
                                Err(e) => {
                                    s.phase = if e.recovery_owed {
                                        "recovery-owed".into()
                                    } else {
                                        "rolled-back".into()
                                    };
                                    s.error = dashboard::SNAPSHOT_FAILED.into();
                                    eprintln!("farmd install: {}", e.message);
                                    let label = s.phase.clone();
                                    for step in &mut s.steps {
                                        if step.state == "waiting" {
                                            step.state = label.clone();
                                        }
                                    }
                                }
                                Ok(report) => {
                                    for a in &report.actions {
                                        if let Some(step) =
                                            s.steps.iter_mut().find(|x| x.id == a.kind)
                                        {
                                            step.state = if a.action == "unchanged" {
                                                "unchanged".into()
                                            } else {
                                                "done".into()
                                            };
                                        }
                                    }
                                    record_manual_upgrade(
                                        &request.config_dir,
                                        s.existing_version.as_deref(),
                                    );
                                    s.report = Some(report);
                                    cleanup_prev_binary(&request.prefix);
                                    retire_sandboxed_installs(&request.prefix);
                                    #[cfg(windows)]
                                    crate::win32::register_windows_uninstall_entry(
                                        &request.prefix,
                                        env!("CARGO_PKG_VERSION"),
                                    );
                                    drop(s);
                                    // Real health through the config just
                                    // written, then the finished setup.
                                    let health = if let Some(ref re) = redeem_err {
                                        Err(re.clone())
                                    } else {
                                        check_installed_health(&request)
                                    };
                                    let mut s = session.lock().unwrap();
                                    match &health {
                                        Ok(h) if h.backend.reachable => {
                                            s.health = Some(h.clone());
                                            s.steps[4].state = "done".into();
                                            s.steps[4].detail.clear();
                                            s.health_hint.clear();
                                        }
                                        _ => {
                                            if let Ok(h) = &health {
                                                s.health = Some(h.clone());
                                            }
                                            if let Err(e) = &health {
                                                eprintln!("farmd install health: {e}");
                                            }
                                            let (detail, hint) = if let Some(re) = redeem_err {
                                                (
                                                    "pairing-failed".into(),
                                                    format!(
                                                        "{re}. Paste a fresh connection code from your farm portal below and click Try again, or click Undo install."
                                                    ),
                                                )
                                            } else {
                                                diagnose_install_health(&request, &health)
                                            };
                                            s.steps[4].state = "failed".into();
                                            s.steps[4].detail = detail;
                                            s.health_hint = hint;
                                        }
                                    }
                                    let reachable =
                                        s.health.as_ref().is_some_and(|h| h.backend.reachable);
                                    if reachable {
                                        if let Ok(status) =
                                            install::run("status", &request, &self_bytes)
                                        {
                                            s.report = Some(status);
                                        }
                                        s.steps[5].detail.clear();
                                        s.steps[5].state = "done".into();
                                        if request.tray_autostart && !s.tray_launched {
                                            if let Ok(child) = spawn_installed_tray(&request) {
                                                *launched_tray.lock().unwrap() = Some(child);
                                                s.tray_launched = true;
                                            }
                                        }
                                        s.phase = "done".into();
                                    } else {
                                        s.steps[5].state = "waiting".into();
                                        s.steps[5].detail = "not connected".into();
                                        s.phase = "installed-health-failed".into();
                                    }
                                }
                            }
                        });
                    }
                    page(
                        "application/json",
                        &serde_json::to_string(&*session.lock().unwrap()).unwrap(),
                    )
                }
                _ => dashboard::error(404, "not-found"),
            }
        })
    })
}

// The farm's own commands, gated whole rather than branch by
// branch: the modules they call aren't built for the Windows
// client, and the dispatch has already refused their names.

/// `storage audit`: a config loads through the real loader, so a
/// config the worker would refuse is refused here by the same name
/// before anything is walked. A missing `--state` is a finding in
/// the report, not a usage error, because sizing a farm that does
/// not exist yet is an ordinary question.
#[cfg(not(windows))]
fn storage_cli(rest: &[String], json: bool) -> Result<(), String> {
    if rest.first().map(|s| s.as_str()) != Some("audit") {
        return Err(format!(
            "usage: farmd storage {} [--state DIR] [--config FILE]",
            subcommand_list("storage")
        ));
    }
    let o = parse_opts(&rest[1..], &["state", "config"], &[])?;
    if o.get("state").is_none() && o.get("config").is_none() {
        return Err(
            "storage audit: name --state DIR, --config FILE, or both (see farmd help storage)"
                .into(),
        );
    }
    let cfg = o
        .get("config")
        .map(|f| worker::load_config(Path::new(f)))
        .transpose()?;
    let lines = doctor_storage::audit_lines(cfg.as_ref(), o.get("state").map(Path::new));
    if json {
        print(&json!({"schema": "farmd/storage-audit/v1", "lines": lines}));
    } else {
        for line in &lines {
            println!("{line}");
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn governor_cli(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(rest.get(1..).unwrap_or(&[]), &["config"], &[])?;
    let cfg = worker::load_config(Path::new(o.req("config")?))?;
    let g = cfg
        .governor
        .as_ref()
        .ok_or("governor: config has no governor block")?;
    let r = g.resolve()?;
    match rest.first().map(|s| s.as_str()) {
        Some("probe") => {
            println!(
                "{}",
                serde_json::to_string_pretty(&governor::probe(&r)).unwrap()
            );
            Ok(())
        }
        Some("status") => {
            let path = cfg.state_dir.join("governor.json");
            let mut v: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&path)
                    .map_err(|e| format!("governor status {}: {e}", path.display()))?,
            )
            .map_err(|e| format!("governor status: {e}"))?;
            let age = now_ms().saturating_sub(v["published_ms"].as_u64().unwrap_or(0));
            v["age_ms"] = json!(age);
            v["stale"] = json!(health::governor_stale(age, r.poll_ms));
            print(&v);
            Ok(())
        }
        _ => Err(format!(
            "usage: farmd governor {} --config FILE",
            subcommand_list("governor")
        )),
    }
}

/// Print-only systemd user units. Installing, enabling, moving tokens,
/// and editing authorized_keys stay operator acts.
#[cfg(not(windows))]
fn unit_templates(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &[
            "binary",
            "state",
            "config",
            "socket",
            "remote-socket",
            "ssh-host",
            "token-file",
            "server-key",
        ],
        &[],
    )?;
    let bin = o.get("binary").unwrap_or("%h/.local/bin/farmd");
    let state = o.get("state").unwrap_or("%h/.local/state/farmd/server");
    let config = o.get("config").unwrap_or("%h/.config/farmd/worker.json");
    let socket = o.get("socket").unwrap_or("%t/farmd/farmd.sock");
    let remote = o
        .get("remote-socket")
        .unwrap_or("/run/user/UID/farmd/farmd.sock");
    let host = o.get("ssh-host").unwrap_or("FARM_SERVER_SSH_ALIAS");
    let token = o
        .get("token-file")
        .unwrap_or("%h/.local/state/farmd/credentials/worker.token");
    let key = o.get("server-key").unwrap_or("PINNED_SERVER_KEY_HEX");
    // The socket's own parent, and every interpolated value quoted as
    // one systemd word ($ doubled so it is not a variable; % stays, so
    // %t/%h specifiers still work, as the defaults need).
    let parent = socket
        .rsplit_once('/')
        .map(|(p, _)| p)
        .unwrap_or("%t/farmd");
    let q = |s: &str| {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('$', "$$")
                .replace('\n', "\\n")
        )
    };
    let (bin, state, config, token, key, host) =
        (q(bin), q(state), q(config), q(token), q(key), q(host));
    let (parent_q, unix_socket, forward) = (
        q(parent),
        q(&format!("unix:{socket}")),
        q(&format!("{socket}:{remote}")),
    );
    println!("\
# farmd-server.service (server box; socket parent must be own mode 700)
[Unit]
Description=farmd queue server
StartLimitIntervalSec=60
StartLimitBurst=10
[Service]
ExecStartPre=/usr/bin/install -d -m 700 {parent_q}
ExecStart={bin} serve --state {state} --listen {unix_socket}
Restart=on-failure
RestartSec=2
[Install]
WantedBy=default.target

# farmd-tunnel.service (worker box; stream-local, no loopback port)
[Unit]
Description=farmd SSH stream-local tunnel
After=network-online.target
StartLimitIntervalSec=0
[Service]
ExecStartPre=/usr/bin/install -d -m 700 {parent_q}
ExecStart=/usr/bin/ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes -o StreamLocalBindUnlink=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o StrictHostKeyChecking=yes -L {forward} {host}
Restart=always
RestartSec=5
[Install]
WantedBy=default.target

# farmd-worker.service (worker box; drain via veto file before stopping)
[Unit]
Description=farmd pull worker
Requires=farmd-tunnel.service
After=farmd-tunnel.service
StartLimitIntervalSec=60
StartLimitBurst=10
[Service]
Environment=PATH=/usr/local/bin:/usr/bin:/bin
ExecStart={bin} worker --config {config} --server {unix_socket} --server-key {key} --token-file {token}
Restart=on-failure
RestartSec=2
# A governed worker re-execs into its own delegated scope; no Delegate=
# here, and TimeoutStopSec must cover lease-bounded reports.
TimeoutStopSec=30
[Install]
WantedBy=default.target");
    Ok(())
}

#[cfg(not(windows))]
fn htcondor_cli(rest: &[String]) -> Result<i32, String> {
    match rest.first().map(|s| s.as_str()) {
        Some("attrs") => {
            let o = parse_opts(&rest[1..], &["config", "node"], &[])?;
            print!(
                "{}",
                htcondor::startd_attrs(Path::new(o.req("config")?), o.req("node")?)?
            );
            Ok(0)
        }
        Some("wrapper") => {
            // HTCondor appends the executable and job arguments after
            // our options; they are ignored by design (see htcondor).
            // Exactly our two option pairs are parsed, then parsing
            // stops unconditionally: a trailing `--config EVIL` (the
            // executable token need not be a plain filename) can
            // never overwrite the execute box's own config or node.
            let args = &rest[1..];
            let mut config = None;
            let mut node = None;
            for pair in args.chunks(2).take(2) {
                let [flag, value] = pair else { break };
                match flag.as_str() {
                    "--config" if config.is_none() => config = Some(value.clone()),
                    "--node" if node.is_none() => node = Some(value.clone()),
                    other => return Err(format!("unknown option {other}")),
                }
            }
            htcondor::wrapper(
                Path::new(&config.ok_or("missing --config (see farmd htcondor --help)")?),
                &node.ok_or("missing --node (see farmd htcondor --help)")?,
            )
        }
        Some("pool-templates") => {
            let o = parse_opts(&rest[1..], &["config"], &[])?;
            print!("{}", pool::pool_templates(Path::new(o.req("config")?))?);
            Ok(0)
        }
        Some("capacity-ad") => {
            let o = parse_opts(&rest[1..], &["config"], &[])?;
            print!("{}", pool::capacity_ad(Path::new(o.req("config")?))?);
            Ok(0)
        }
        Some("launcher") => {
            let o = parse_opts(
                &rest[1..],
                &["config", "node", "socket", "execute-root", "log"],
                &[],
            )?;
            let wcfg = worker::load_config(Path::new(o.req("config")?))?;
            if wcfg.governor.is_some()
                && std::env::var("FARMD_GOVERNED_CONDOR_PROOF").as_deref() == Ok("disposable")
            {
                governor::ensure_scope(
                    &wcfg.state_dir,
                    &replay_args().unwrap_or_else(|| std::env::args().skip(1).collect()),
                )?;
            }
            // The environment the wrapper runs in, adopted before the
            // launcher starts a thread. The pool's `run_wrapper`
            // strips every inherited `CONTAINERS_*` from the wrapper,
            // while the executor's pin removes only the config and
            // connections files and names its own override -- it
            // drops `CONTAINERS_STORAGE_CONF` only where a profile
            // configures a storage root. Left alone, an in-process
            // image probe for a profile on the runtime's own store
            // could judge a store the wrapper won't use, which is the
            // one answer readiness exists to get right.
            // `CONTAINER_HOST` stays: the wrapper inherits it too, and
            // both refuse a remote one by name. This sits after
            // `ensure_scope` so it runs in the process that actually
            // serves, rather than in one a re-exec is about to replace
            // with whatever environment the user manager hands it.
            for (key, _) in std::env::vars_os() {
                if key.to_string_lossy().starts_with("CONTAINERS_") {
                    // SAFETY: this arm is the process entry, and
                    // nothing ahead of it has spawned a thread. The
                    // dispatch and the option parse read arguments,
                    // `load_config` reads and validates one file, and
                    // `ensure_scope` either didn't run, found the
                    // scope already its own, or replaced this process
                    // through `systemd-run`, in which case this is the
                    // fresh one. Its recovery and its `--help` probe
                    // may run child processes, which carry their own
                    // copy of the environment; they start no threads
                    // here. The governor, heartbeat, readiness, and
                    // handler threads all belong to
                    // `serve`, below, and a test that calls `serve`
                    // in-process never reaches this.
                    unsafe { std::env::remove_var(&key) };
                }
            }
            pool::Launcher::new(
                Path::new(o.req("config")?),
                o.req("node")?,
                Path::new(o.req("socket")?),
                Path::new(o.req("execute-root")?),
                o.get("log").map(Path::new),
            )?
            .serve()?;
            Ok(0)
        }
        Some("launch") => {
            let o = parse_opts(&rest[1..], &["socket"], &[])?;
            pool::launch(Path::new(o.req("socket")?))
        }
        Some("pool-check") => {
            let o = parse_opts(&rest[1..], &["backend-config"], &[])?;
            let cfg = htcondor::load_config(Path::new(o.req("backend-config")?))?;
            let check = htcondor::HtCondorScheduler::new(cfg).pool_check()?;
            println!("{}", serde_json::to_string_pretty(&check).unwrap());
            Ok(if check["ready"] == true { 0 } else { 1 })
        }
        _ => Err(format!(
            "usage: farmd htcondor {} (see farmd htcondor --help)",
            subcommand_list("htcondor")
        )),
    }
}

/// Whether a click lands on the dashboard a click just started,
/// rather than starting another. Five seconds is what bounds a
/// double click, or a menu entry chosen twice, without making a
/// later click do nothing at all.
fn dashboard_coalesces(live: bool, age: Duration) -> bool {
    live && age < Duration::from_secs(5)
}

struct RunningDashboard {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
    opened_at: Instant,
}

static OPEN_DASHBOARD: std::sync::Mutex<Option<RunningDashboard>> = std::sync::Mutex::new(None);

fn close_dashboard() {
    let mut held = OPEN_DASHBOARD.lock().unwrap();
    if let Some(mut running) = held.take() {
        let _ = running.child.kill();
        let _ = running.child.wait();
    }
}

/// Write a pasted access token to `path` with strict owner-only
/// permissions (0600 on Unix, owner-only DACL on Windows).
fn write_private_token_file(path: &Path, raw_token: &str) -> Result<(), String> {
    let token = raw_token.trim();
    if token.is_empty()
        || token.len() > 4096
        || token.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("bad-token-value: token must be a single non-empty token without whitespace or control characters".into());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("token dir {}: {e}", parent.display()))?;
            #[cfg(not(windows))]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("token dir chmod 700 {}: {e}", parent.display()))?;
            }
        }
    }
    #[cfg(not(windows))]
    {
        atomic_write(path, format!("{token}\n").as_bytes())
    }
    #[cfg(windows)]
    {
        crate::win32::write_owner_only_file(path, format!("{token}\n").as_bytes())
    }
}

#[cfg(any(windows, test))]
struct SelfDeletePlan {
    raw_args: String,
    envs: Vec<(&'static str, String)>,
}

/// Build the fixed static `cmd.exe` self-delete command line and sanitized
/// environment bindings (HIGH-5). No user-supplied path ever appears inside
/// the command string itself, and cmd metacharacters are rejected up front.
#[cfg(any(windows, test))]
fn windows_self_delete_cmd_and_env(
    exe: &Path,
    bin_dir: &Path,
    config_dir: &Path,
    cred_dir: &Path,
    prefix: &Path,
) -> Result<SelfDeletePlan, String> {
    let sanitize = |p: &Path, what: &str| -> Result<String, String> {
        let s = p
            .to_str()
            .ok_or_else(|| format!("bad-uninstall-path: {what} is not valid UTF-8"))?;
        let cleaned = s.strip_prefix(r"\\?\").unwrap_or(s);
        install::batch_path(Path::new(cleaned), what)?;
        if cleaned
            .chars()
            .any(|c| matches!(c, '&' | '|' | '^' | '<' | '>'))
        {
            return Err(format!(
                "bad-uninstall-path: {what} contains cmd shell metacharacter"
            ));
        }
        Ok(cleaned.to_string())
    };
    let envs = vec![
        ("FARMD_DEL_EXE", sanitize(exe, "exe")?),
        ("FARMD_DEL_BIN", sanitize(bin_dir, "bin_dir")?),
        ("FARMD_DEL_CFG", sanitize(config_dir, "config_dir")?),
        ("FARMD_DEL_CRED", sanitize(cred_dir, "cred_dir")?),
        ("FARMD_DEL_PREFIX", sanitize(prefix, "prefix")?),
    ];
    let raw_args =
        "/d /v:off /s /c \"ping -n 2 127.0.0.1 >nul & del /f /q \"%FARMD_DEL_EXE%\" >nul 2>&1 & \
               ping -n 2 127.0.0.1 >nul & del /f /q \"%FARMD_DEL_EXE%\" >nul 2>&1 & \
               ping -n 2 127.0.0.1 >nul & del /f /q \"%FARMD_DEL_EXE%\" >nul 2>&1 & \
               rd /q \"%FARMD_DEL_BIN%\" >nul 2>&1 & rd /q \"%FARMD_DEL_CFG%\" >nul 2>&1 & \
               rd /q \"%FARMD_DEL_CRED%\" >nul 2>&1 & rd /q \"%FARMD_DEL_PREFIX%\" >nul 2>&1\""
            .to_string();
    Ok(SelfDeletePlan { raw_args, envs })
}

/// Render the Linux `farmd-worker.service` systemd user unit with strict
/// control-character validation and `systemd_word` quoting (HIGH-5).
#[cfg(not(windows))]
fn render_linux_worker_unit(
    bin: &Path,
    worker_cfg: &Path,
    server: &str,
    server_key: &str,
    token_file: &Path,
) -> Result<String, String> {
    let check = |s: &str, what: &str| -> Result<(), String> {
        if s.is_empty() || s.chars().any(char::is_control) {
            return Err(format!(
                "bad-worker-unit: {what} is empty or contains control characters"
            ));
        }
        Ok(())
    };
    let bin_s = bin.to_str().ok_or("bad-worker-unit: bin path not UTF-8")?;
    let cfg_s = worker_cfg
        .to_str()
        .ok_or("bad-worker-unit: worker config path not UTF-8")?;
    let tf_s = token_file
        .to_str()
        .ok_or("bad-worker-unit: token file path not UTF-8")?;
    check(bin_s, "bin")?;
    check(cfg_s, "worker_cfg")?;
    check(server, "server")?;
    check(server_key, "server_key")?;
    check(tf_s, "token_file")?;
    Ok(format!(
        "[Unit]\nDescription=farmd pull worker\nAfter=network-online.target\n\n\
         [Service]\nCPUWeight=50\nIOWeight=1\n\
         ExecStart={} worker --config {} --server {} --server-key {} --token-file {}\n\
         Restart=always\nRestartSec=15\n\n[Install]\nWantedBy=default.target\n",
        install::systemd_word(bin_s),
        install::systemd_word(cfg_s),
        install::systemd_word(server),
        install::systemd_word(server_key),
        install::systemd_word(tf_s),
    ))
}

/// Open the dashboard on a single stable loopback server for the
/// lifetime of the tray. The first click spawns one `farmd dashboard
/// --handoff` child; later clicks reuse that same server and port by
/// asking it over stdin for a fresh single-use handoff code, so
/// existing browser tabs stay connected and the port never drifts.
fn open_dashboard(args: &[String]) {
    {
        let mut held = OPEN_DASHBOARD.lock().unwrap();
        if let Some(running) = held.as_mut() {
            if running.child.try_wait().is_ok_and(|s| s.is_none()) {
                if dashboard_coalesces(true, running.opened_at.elapsed()) {
                    return;
                }
                let minted = std::io::Write::write_all(&mut running.stdin, b"mint\n")
                    .and_then(|_| std::io::Write::flush(&mut running.stdin))
                    .ok()
                    .and_then(|_| running.lines.recv_timeout(Duration::from_secs(3)).ok())
                    .and_then(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
                    .and_then(|v| v["dashboard"].as_str().map(str::to_string));
                if let Some(url) = minted {
                    if let Err(e) = open_url(&url) {
                        eprintln!("farmd tray: couldn't open the dashboard: {e}");
                    } else {
                        running.opened_at = Instant::now();
                    }
                    return;
                }
            }
            let _ = running.child.kill();
            let _ = running.child.wait();
        }
        *held = None;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    #[cfg(windows)]
    crate::win32::disable_std_handle_inheritance();
    let mut command = std::process::Command::new(exe);
    command
        .arg("dashboard")
        .arg("--handoff")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    // The tray may have detached its console, or never had one, and
    // a console program started without one gets a window of its
    // own. Stdout is a pipe either way, which is where the JSON lines
    // below come from.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let Ok(mut child) = command.spawn() else {
        return;
    };
    let (Some(stdin), Some(out)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let reader = BufReader::new(out);
        for line in reader.lines() {
            let Ok(line) = line else {
                break;
            };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let Ok(line) = rx.recv_timeout(Duration::from_secs(5)) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let Some(url) = v["dashboard"].as_str() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    if let Err(e) = open_url(url) {
        eprintln!("farmd tray: couldn't open the dashboard: {e}");
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    *OPEN_DASHBOARD.lock().unwrap() = Some(RunningDashboard {
        child,
        stdin,
        lines: rx,
        opened_at: Instant::now(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_click_reopens_rather_than_coalescing_forever() {
        assert!(dashboard_coalesces(true, Duration::from_secs(1)));
        assert!(!dashboard_coalesces(true, Duration::from_secs(61)));
        assert!(!dashboard_coalesces(false, Duration::from_secs(1)));
    }

    #[test]
    fn a_click_carries_the_client_options_and_not_the_trays_own() {
        let args =
            |rest: &[&str]| dashboard_args(&rest.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        // The launcher's spelling, which is the case that would
        // otherwise kill the dashboard on an unknown option.
        assert_eq!(
            args(&["--client-config", "client.json", "--detach-console"]),
            ["--client-config", "client.json"]
        );
        assert_eq!(
            args(&[
                "--stream",
                "--polls",
                "3",
                "--once",
                "--timeout-ms",
                "500",
                "--fixture",
                "s.json"
            ]),
            ["--timeout-ms", "500", "--fixture", "s.json"]
        );
        // A value that looks like a flag is still a value.
        assert_eq!(
            args(&[
                "--token-file",
                "--detach-console",
                "--server",
                "127.0.0.1:7411"
            ]),
            [
                "--token-file",
                "--detach-console",
                "--server",
                "127.0.0.1:7411"
            ]
        );
        assert!(args(&[]).is_empty());
    }

    #[test]
    fn the_client_only_refusal_names_every_command_it_covers() {
        // The set the table derives, spelled out once so a row that
        // gains or loses a Windows summary has to say so here too.
        let absent: Vec<&str> = COMMANDS
            .iter()
            .filter(|c| client_only(c.name))
            .map(|c| c.name)
            .collect();
        assert_eq!(
            absent,
            [
                "token",
                "image",
                "identity",
                "serve",
                "worker",
                "doctor",
                "fleet",
                "governor",
                "storage",
                "accept-cache",
                "htcondor",
                "unit-templates",
                "__cgroup-hook",
                "__exec"
            ]
        );
        for cmd in absent {
            let refusal = windows_client_only(cmd);
            assert!(
                refusal.starts_with(&format!("windows-client-only: farmd {cmd} ")),
                "{refusal}"
            );
            assert!(refusal.contains("no Windows worker"), "{refusal}");
            // Help stays reachable for the public ones, since it
            // documents the farm the client watches. The hidden
            // helpers never had any.
            assert_eq!(help(cmd).is_some(), !cmd.starts_with("__"), "{cmd} help");
        }
        for cmd in [
            "quickstart",
            "userguide",
            "help",
            "--version",
            "ping",
            "submit",
            "status",
            "queue",
            "cancel",
            "hold",
            "release",
            "reorder",
            "wait",
            "collect",
            "health",
            "dashboard",
            "tray",
            "install",
        ] {
            assert!(!client_only(cmd), "{cmd} is a client command");
        }
    }

    /// The command rows, read the way `scheduler_quarantine` reads
    /// them: two spaces, then a word that isn't an option. Group
    /// headings stand at the margin, so they don't read as commands
    /// here or to a script that learned these rows before the groups.
    fn usage_rows(text: &str) -> Vec<&str> {
        text.lines()
            .filter_map(|l| l.strip_prefix("  "))
            .filter(|l| !l.starts_with(' ') && !l.starts_with('-'))
            .filter_map(|l| l.split_whitespace().next())
            .collect()
    }

    #[test]
    fn the_usage_lists_what_each_build_actually_runs() {
        // Both usages render here, whatever this build is, in grouped
        // order with the table's order kept inside each group.
        let linux = usage_for(false);
        assert_eq!(
            usage_rows(&linux),
            [
                "submit",
                "status",
                "queue",
                "memory-loss",
                "cancel",
                "hold",
                "release",
                "reorder",
                "wait",
                "collect",
                "doctor",
                "health",
                "dashboard",
                "machine-service",
                "mode",
                "config",
                "install",
                "uninstall",
                "quickstart",
                "userguide",
                "adv",
            ]
        );
        let windows = usage_for(true);
        assert_eq!(
            usage_rows(&windows),
            [
                "submit",
                "status",
                "queue",
                "memory-loss",
                "cancel",
                "hold",
                "release",
                "reorder",
                "wait",
                "collect",
                "health",
                "dashboard",
                "machine-service",
                "mode",
                "config",
                "install",
                "uninstall",
                "quickstart",
                "userguide",
                "adv",
            ]
        );
        for heading in ["Submit work", "Run a machine", "Learn more"] {
            assert!(
                linux.contains(&format!("\n{heading}\n")),
                "{heading}: {linux}"
            );
            assert!(!usage_rows(&linux).contains(&heading));
        }
        // The operators' group lives under adv now, on both builds,
        // and a heading over nothing would say otherwise.
        assert!(!linux.contains("Operate a farm"), "{linux}");
        assert!(!windows.contains("Operate a farm"), "{windows}");
        // Both adv listings render here too, in table order. The
        // client runs two of them and names the rest as absent,
        // rather than listing rows that refuse.
        let adv = adv_listing_for(false);
        assert_eq!(
            usage_rows(&adv),
            [
                "token",
                "image",
                "identity",
                "serve",
                "worker",
                "fleet",
                "ping",
                "tray",
                "governor",
                "storage",
                "accept-cache",
                "htcondor",
                "unit-templates"
            ]
        );
        let adv_windows = adv_listing_for(true);
        assert_eq!(usage_rows(&adv_windows), ["ping", "tray"]);
        for c in adv_commands().iter().filter(|c| c.windows.is_none()) {
            assert!(
                adv_windows.contains(c.name),
                "{} not named: {adv_windows}",
                c.name
            );
        }
        // The bare tray is the tray, so the row has to say so rather
        // than listing only the ways to print its state.
        assert!(adv.contains("run the tray;"), "{adv}");
        // Protocol isn't listed: htcondor's row names the operator
        // verbs, and the footer says where the rest went.
        let htcondor_row = adv
            .lines()
            .find(|l| l.starts_with("  htcondor"))
            .expect("an htcondor row");
        for sub in ["attrs", "pool-templates", "pool-check"] {
            assert!(htcondor_row.contains(sub), "{htcondor_row}");
        }
        for sub in ["wrapper", "capacity-ad", "launcher", "launch"] {
            assert!(!htcondor_row.contains(sub), "{htcondor_row}");
        }
        for text in [&adv, &adv_windows] {
            assert!(text.contains("shortest unambiguous prefix"), "{text}");
            assert!(text.contains("old top-level"), "{text}");
            assert!(!text.contains("__exec"), "{text}");
        }
        assert_eq!(adv_listing(), adv_listing_for(cfg!(windows)));
        assert!(linux.contains("\n  --version    version,"), "{linux}");
        assert!(windows.contains("\n  --version    version,"), "{windows}");
        // The same maturity claim the guides make, and the two rules a
        // reader meets before any command's own help.
        for text in [&linux, &windows] {
            assert!(
                text.contains("experimental trusted-machine prototype"),
                "{text}"
            );
            assert!(text.contains("Usage: farmd [--json] <command>"), "{text}");
            assert!(
                text.contains("--help works in command position only"),
                "{text}"
            );
            assert!(
                !text.contains("__exec") && !text.contains("__cgroup-hook"),
                "{text}"
            );
        }
        assert!(windows.contains("no Windows worker") && windows.contains("no Windows server"));
        assert!(windows.contains("SSH forward") && windows.contains("DACL"));
        assert!(!windows.contains("mode-600") && !windows.contains("unix:/"));
        // The absent commands are named from the rows that refuse.
        for c in COMMANDS
            .iter()
            .filter(|c| c.tier != Tier::Hidden && client_only(c.name))
        {
            assert!(windows.contains(c.name), "{} not named: {windows}", c.name);
        }
        assert_eq!(usage(), usage_for(cfg!(windows)));
    }

    #[test]
    fn the_table_the_help_and_the_usage_name_one_surface() {
        // What this holds: every table command has help or is a guide,
        // the version, or hidden; every help text belongs to a table
        // command, once; the two listings partition the visible
        // commands for each platform; and a command's subcommands all appear in its
        // help and its Linux row, which is the check that would have
        // caught htcondor listing four verbs where seven run and
        // token's help missing mint-pairing. What it can't reach is a
        // dispatch arm nobody added a row for, because match arms
        // aren't values a test can walk. The dispatch refuses a name
        // the table hasn't got and answers a row nobody gave an arm as
        // unknown, so that drift fails when somebody types it rather
        // than staying quiet, but this test doesn't prove the arm set.
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "a command is in the table twice");
        let mut keys: Vec<&str> = HELP.iter().map(|(name, _)| *name).collect();
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(
            keys.len(),
            count,
            "a command has two help texts in this build"
        );
        for key in &keys {
            assert!(
                command(key).is_some(),
                "help for {key}, which isn't a command"
            );
        }
        for c in COMMANDS {
            let exempt = c.tier == Tier::Hidden
                || matches!(c.name, "quickstart" | "userguide" | "--version" | "adv");
            assert_eq!(help(c.name).is_some(), !exempt, "{} help", c.name);
            assert!(!c.linux.is_empty(), "{} has no Linux summary", c.name);
            if let Some(text) = help(c.name) {
                for &sub in c.subcommands {
                    assert!(text.contains(sub), "{} help doesn't name {sub}", c.name);
                    // Protocol stays in the help, since an operator
                    // installs it, and off the row, since nobody is
                    // meant to type it.
                    if c.protocol_subcommands.contains(&sub) {
                        assert!(!c.linux.contains(sub), "{} row lists {sub}", c.name);
                    } else {
                        assert!(c.linux.contains(sub), "{} row doesn't name {sub}", c.name);
                    }
                }
                for &alias in c.subcommand_aliases {
                    assert!(text.contains(alias), "{} help doesn't name {alias}", c.name);
                }
            }
            if let JsonClass::RefusesSome(some) = c.json {
                for (sub, _) in some {
                    assert!(
                        c.subcommands.contains(sub),
                        "{} refuses --json for {sub}, which it hasn't got",
                        c.name
                    );
                }
            }
        }
        // The two lists that had already drifted, spelled out.
        assert_eq!(
            command("htcondor").unwrap().subcommands,
            &[
                "wrapper",
                "attrs",
                "pool-templates",
                "capacity-ad",
                "launcher",
                "launch",
                "pool-check"
            ][..]
        );
        assert_eq!(
            command("token").unwrap().subcommands,
            &[
                "mint",
                "mint-pairing",
                "approve",
                "list",
                "revoke",
                "bind-worker-view"
            ][..]
        );
        assert_eq!(
            command("install").unwrap().subcommands,
            &["plan", "apply", "status", "gui"][..]
        );
        // The two listings partition the visible table for the
        // platform, the version aside, since an option-shaped row
        // isn't a command row to the reader above. A command in both
        // tiers, or in neither, fails here.
        for windows in [false, true] {
            let usage = usage_for(windows);
            let listing = adv_listing_for(windows);
            let top = usage_rows(&usage);
            let adv = usage_rows(&listing);
            for name in &top {
                assert!(!adv.contains(name), "{name} is in both tiers");
            }
            let mut rows: Vec<&str> = top.into_iter().chain(adv).collect();
            rows.sort_unstable();
            let mut visible: Vec<&str> = COMMANDS
                .iter()
                .filter(|c| c.tier != Tier::Hidden && c.name != "--version")
                .filter(|c| !windows || c.windows.is_some())
                .map(|c| c.name)
                .collect();
            visible.sort_unstable();
            assert_eq!(rows, visible, "windows={windows}");
        }
        // The moved set, spelled out, beside the daily verbs that
        // postdate the inventory and stay at the top.
        let moved: Vec<&str> = adv_commands().iter().map(|c| c.name).collect();
        assert_eq!(
            moved,
            [
                "token",
                "image",
                "identity",
                "serve",
                "worker",
                "fleet",
                "ping",
                "tray",
                "governor",
                "storage",
                "accept-cache",
                "htcondor",
                "unit-templates"
            ]
        );
        for name in [
            "hold",
            "release",
            "reorder",
            "mode",
            "config",
            "uninstall",
            "machine-service",
            "doctor",
            "adv",
        ] {
            assert_eq!(command(name).unwrap().tier, Tier::Top, "{name}");
        }
        assert_eq!(
            command("htcondor").unwrap().protocol_subcommands,
            &["wrapper", "capacity-ad", "launcher", "launch"][..]
        );
        assert_eq!(
            command("mode").unwrap().subcommand_aliases,
            &["paused", "pause-1h", "pause-4h"][..]
        );
        // Health's exit codes were already documented; the usage error
        // beside them is what changed, in whichever reading this build
        // carries.
        let health = help("health").unwrap();
        assert!(health.contains("Exit 0 ok, 2 degraded, 3"), "{health}");
        assert!(health.contains("farmd/error/v1"), "{health}");
    }

    #[test]
    fn help_stands_in_command_position_only() {
        let args = |rest: &[&str]| rest.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        let asks =
            |cmd: &str, rest: &[&str]| help_in_command_position(command(cmd).unwrap(), &args(rest));
        assert!(asks("submit", &["--help"]));
        assert!(asks("submit", &["-h"]));
        assert!(asks("health", &["--help"]));
        assert!(asks("htcondor", &["--help"]));
        // Immediately after a known subcommand is the same command help.
        assert!(asks("token", &["mint", "--help"]));
        assert!(asks("htcondor", &["wrapper", "-h"]));
        assert!(asks("install", &["gui", "--help"]));
        assert!(asks("release", &["keygen", "--help"]));
        // Mode's aliases are table rows now, so help works after them
        // instead of refusing spellings the parser accepts.
        for alias in ["paused", "pause-1h", "pause-4h"] {
            assert!(asks("mode", &[alias, "--help"]), "{alias}");
        }
        // A value is a value, and a flag late in the line belongs to
        // the parser that's already running.
        assert!(!asks("submit", &["--label", "--help"]));
        assert!(!asks("submit", &["--profile", "p", "--help"]));
        assert!(!asks("health", &["--format", "json", "--help"]));
        assert!(!asks("token", &["mint", "--state", "d", "--help"]));
        assert!(!asks("token", &["bogus", "--help"]));
        // The wrapper's trailing arguments are HTCondor's, ignored by
        // design; help doesn't reach into them either.
        assert!(!asks(
            "htcondor",
            &["wrapper", "--config", "w.json", "--node", "n", "--help"]
        ));
        assert!(!asks("submit", &[]));
    }

    #[test]
    fn json_refuses_documents_daemons_and_the_secret() {
        let args = |rest: &[&str]| rest.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        let refusal = |cmd: &str, rest: &[&str]| json_refusal(command(cmd).unwrap(), &args(rest));
        for cmd in [
            "quickstart",
            "userguide",
            "help",
            "serve",
            "worker",
            "dashboard",
            "tray",
            "machine-service",
            "unit-templates",
            "htcondor",
            "__exec",
            "__cgroup-hook",
            "adv",
        ] {
            let why = refusal(cmd, &[]).unwrap_or_else(|| panic!("{cmd} answers --json"));
            assert!(
                why.starts_with(&format!("json-unsupported: farmd {cmd} ")),
                "{why}"
            );
        }
        // pool-check already prints JSON without the flag, and the
        // protocol around it doesn't acquire a second form.
        assert!(refusal("htcondor", &["pool-check"]).is_some());
        let mint = refusal("token", &["mint"]).unwrap();
        assert!(
            mint.contains("farmd token mint") && mint.contains("shown once"),
            "{mint}"
        );
        assert!(refusal("install", &["gui"]).is_some());
        // Everything a caller reads answers, mint-pairing and the rest
        // of install included.
        for (cmd, rest) in [
            ("token", &["mint-pairing"][..]),
            ("token", &["list"][..]),
            ("token", &["revoke"][..]),
            ("token", &["bind-worker-view"][..]),
            ("install", &["plan"][..]),
            ("install", &["apply"][..]),
            ("install", &["status"][..]),
            ("submit", &[][..]),
            ("health", &[][..]),
            ("doctor", &[][..]),
            ("storage", &["audit"][..]),
            ("--version", &[][..]),
            ("identity", &[][..]),
            ("wait", &[][..]),
        ] {
            assert!(refusal(cmd, rest).is_none(), "{cmd} {rest:?}");
        }
    }

    #[test]
    fn prefixes_work_inside_adv_and_nowhere_else() {
        let args = |rest: &[&str]| rest.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        // An exact name wins over a sibling it prefixes. Farmd's names
        // hold no such pair today, so the rule gets a synthetic list.
        assert_eq!(
            resolve_prefix("watch", &["watch", "watch-agents"]).unwrap(),
            "watch"
        );
        assert_eq!(
            resolve_prefix("watch-", &["watch", "watch-agents"]).unwrap(),
            "watch-agents"
        );
        assert_eq!(resolve_adv_command("tok").unwrap().name, "token");
        assert_eq!(resolve_adv_command("token").unwrap().name, "token");
        assert_eq!(resolve_adv_command("a").unwrap().name, "accept-cache");
        // Ambiguous lists its candidates in listing order, and a
        // command that stayed put, hidden protocol and a typo all
        // read as unknown in adv.
        assert_eq!(
            resolve_adv_command("t").err().unwrap(),
            "ambiguous adv prefix 't' in 'adv': token, tray"
        );
        assert_eq!(
            resolve_adv_command("s").err().unwrap(),
            "ambiguous adv prefix 's' in 'adv': serve, storage"
        );
        for token in ["submit", "__exec", "help", "adv", "bogus", ""] {
            let err = resolve_adv_command(token).err().unwrap();
            assert!(err.starts_with("unknown adv command"), "{token}: {err}");
        }
        // The top level doesn't prefix, and neither do subcommands:
        // both reach the dispatch exactly as typed.
        let top = resolve_invocation(args(&["tok", "list"]), false).unwrap();
        assert_eq!(top.args, args(&["tok", "list"]));
        assert!(!top.via_adv && top.alias.is_none());
        let sub = resolve_invocation(args(&["adv", "token", "li"]), false).unwrap();
        assert_eq!(sub.args, args(&["token", "li"]));
        // A value that happens to be the word adv, or --help, is never
        // looked at, because the scan reads the command word only.
        let label = resolve_invocation(args(&["submit", "--label", "adv"]), false).unwrap();
        assert_eq!(label.args, args(&["submit", "--label", "adv"]));
        let helper = resolve_invocation(args(&["__exec", "adv", "token"]), false).unwrap();
        assert_eq!(helper.args, args(&["__exec", "adv", "token"]));
        // An option inside adv is an error rather than a command run
        // from the wrong place.
        assert_eq!(
            resolve_invocation(args(&["adv", "--json", "token"]), false)
                .err()
                .unwrap(),
            "unexpected '--json' inside 'adv'; --json goes before 'adv'"
        );
        assert!(resolve_invocation(args(&["adv", "--state", "d"]), false)
            .err()
            .unwrap()
            .contains("options belong to the command"));
    }

    #[test]
    fn adv_and_its_aliases_reach_one_dispatch() {
        let args = |rest: &[&str]| rest.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        // Full, prefixed and old spellings canonicalise to one line,
        // which is what keeps every document and exit code put.
        for typed in [
            &["adv", "token", "list", "--state", "d"][..],
            &["adv", "tok", "list", "--state", "d"][..],
            &["token", "list", "--state", "d"][..],
        ] {
            let got = resolve_invocation(args(typed), true).unwrap();
            assert_eq!(
                got.args,
                args(&["token", "list", "--state", "d"]),
                "{typed:?}"
            );
        }
        assert!(
            resolve_invocation(args(&["adv", "token"]), false)
                .unwrap()
                .via_adv
        );
        // Help forms: the listing, and one page by every spelling.
        for typed in [&["adv"][..], &["help", "adv"][..]] {
            assert_eq!(
                resolve_invocation(args(typed), false).unwrap().args,
                args(typed)
            );
        }
        let flag = resolve_invocation(args(&["adv", "--help", "junk"]), false).unwrap();
        assert_eq!(flag.args, args(&["adv", "--help"]));
        for typed in [
            &["help", "adv", "token"][..],
            &["help", "adv", "tok"][..],
            &["--help", "adv", "token"][..],
        ] {
            let got = resolve_invocation(args(typed), false).unwrap();
            assert_eq!(got.args[1], "token", "{typed:?}");
            assert!(got.alias.is_none(), "help earns no alias note");
        }
        // An unknown name under help adv gets the adv error, and help
        // under --json isn't scanned at all.
        assert!(resolve_invocation(args(&["help", "adv", "bogus"]), false)
            .err()
            .unwrap()
            .starts_with("unknown adv command"));
        let json_help = resolve_invocation(args(&["help", "adv", "bogus"]), true).unwrap();
        assert_eq!(json_help.args, args(&["help", "adv", "bogus"]));
        // The note names a moved command, and only a moved one.
        // The tray runs on both builds, which is why the note gets
        // pinned on it rather than on a command the client hasn't got.
        let note = alias_note(command("tray").unwrap(), &[]).unwrap();
        assert_eq!(
            note,
            "farmd: note: 'farmd tray' is now 'farmd adv tray'; the old spelling still works"
        );
        #[cfg(windows)]
        assert!(alias_note(command("token").unwrap(), &args(&["list"])).is_none());
        assert!(alias_note(command("submit").unwrap(), &[]).is_none());
        // Protocol hasn't moved, so it earns no note pointing at a
        // spelling that refuses.
        for sub in ["wrapper", "launcher", "launch", "capacity-ad"] {
            assert!(
                alias_note(command("htcondor").unwrap(), &args(&[sub])).is_none(),
                "{sub}"
            );
        }
        #[cfg(not(windows))]
        assert!(alias_note(command("htcondor").unwrap(), &args(&["pool-check"])).is_some());
        // An unknown command is one line now, with no usage in it.
        assert_eq!(note_to_print(Some("note"), true), Some("note"));
        assert_eq!(note_to_print(Some("note"), false), None);
        assert_eq!(note_to_print(None, true), None);
        // A re-exec carries the full adv form, whatever was typed,
        // and protocol carries exactly what arrived.
        assert_eq!(
            replay_form(&args(&["worker", "--config", "w.json"]), false),
            args(&["adv", "worker", "--config", "w.json"])
        );
        assert_eq!(
            replay_form(&args(&["token", "list"]), true),
            args(&["--json", "adv", "token", "list"])
        );
        assert_eq!(
            replay_form(&args(&["htcondor", "launcher", "--node", "n"]), false),
            args(&["htcondor", "launcher", "--node", "n"])
        );
        assert_eq!(replay_form(&args(&["submit"]), false), args(&["submit"]));
        let err = unknown_command("bogus");
        assert_eq!(
            err,
            "unknown command bogus (see farmd --help; operator commands are under farmd adv)"
        );
        assert!(!err.contains('\n'));
    }

    #[test]
    fn the_installer_scope_claims_no_farm() {
        #[cfg(windows)]
        {
            assert!(INSTALL_SCOPE.contains("client and system tray"));
            assert!(INSTALL_SCOPE.contains("client only"));
        }
        #[cfg(not(windows))]
        {
            assert!(INSTALL_SCOPE.contains("configured separately"));
            assert!(!INSTALL_SCOPE.contains("farmd.exe"));
        }
        // The step label follows the file the installer writes, and
        // the browser walkthrough asserts the Linux spelling.
        #[cfg(not(windows))]
        assert_eq!(install::TRAY_STEP_LABEL, "Write the tray unit");
        #[cfg(windows)]
        assert_eq!(install::TRAY_STEP_LABEL, "Write the tray launcher");
    }

    #[test]
    fn install_health_diagnosis_names_exact_cause() {
        let missing = PathBuf::from("/nonexistent/farmd-missing-token-canary");
        let req = install::Request {
            schema: "farmd/install-request/v1".into(),
            prefix: PathBuf::from("/tmp/p"),
            config_dir: PathBuf::from("/tmp/c"),
            units_dir: PathBuf::from("/tmp/u"),
            tray_autostart: true,
            client: install::Client {
                server: Some("127.0.0.1:7411".into()),
                server_key: Some("a".repeat(64)),
                token_file: Some(missing),
                backend_config: None,
                worker_config: None,
                ssh_tunnel: None,
                auto_update: true,
                release_keys: Vec::new(),
                machine_service_endpoint: None,
                install_scope: None,
            },
        };
        let (code, hint) = diagnose_install_health(&req, &Err("nope".into()));
        assert_eq!(code, "missing-token-file");
        assert!(hint.contains("Token file not found") && hint.contains("Check connection again"));

        let mut req_existing = req.clone();
        req_existing.client.token_file = Some(PathBuf::from("/"));
        let (code2, hint2) = diagnose_install_health(&req_existing, &Err("nope".into()));
        assert_eq!(code2, "check-failed");
        assert!(hint2.contains("127.0.0.1:7411"));
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_help_describes_the_client_it_ships_with() {
        let tray = help("tray").unwrap();
        for said in [
            "Shell_NotifyIconW",
            "tray-no-shell",
            "--detach-console",
            "Example:",
        ] {
            assert!(tray.contains(said), "tray help lacks {said}: {tray}");
        }
        let dashboard = help("dashboard").unwrap();
        for said in [
            "that\n  URL is a credential",
            "100..=10000",
            "disconnected banner",
            "Example:",
        ] {
            assert!(dashboard.contains(said), "dashboard help lacks {said:?}");
        }
        assert!(help("health").unwrap().contains("not-configured"));
        assert!(help("health").unwrap().contains("unix-socket-unsupported"));
        let collect = help("collect").unwrap();
        assert!(collect.contains("output-path-unsupported:"), "{collect}");
        assert!(collect.contains("JOB~1.JSO"), "{collect}");
        assert!(help("ping").unwrap().contains("SSH forward"));
        let install = help("install").unwrap();
        for said in [
            "StartupApproved",
            "token_file_mode is null",
            "farmd-tray.cmd",
            "installer_url",
        ] {
            assert!(
                install.contains(said),
                "install help lacks {said}: {install}"
            );
        }
        // Nothing here sends the reader after a socket, a unit, or an
        // opener this platform hasn't got.
        for cmd in ["tray", "dashboard", "health", "install", "ping", "collect"] {
            let text = help(cmd).unwrap();
            for absent in [
                "unix:/",
                "systemd",
                "xdg-open",
                "StatusNotifierItem",
                "--config WORKER",
            ] {
                assert!(!text.contains(absent), "{cmd} help names {absent}: {text}");
            }
        }
    }

    #[test]
    fn code_file_reads_and_builds_default_request() {
        use base64::Engine as _;
        let dir = std::env::temp_dir().join(format!("farmd-codefile-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("code.txt");
        let payload = json!({
            "v": 1,
            "server": "https://farm.example.com/farm-api/v1",
            "server_key": "a".repeat(64),
            "pairing_token": "tok_test_123",
            "expires_ms": now_ms() + 60_000,
        });
        let encoded = format!(
            "farmd1_{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).unwrap())
        );
        std::fs::write(&path, format!("{encoded}\n")).unwrap();
        let parsed = read_connection_code_file(&path.to_string_lossy()).unwrap();
        assert_eq!(parsed.server, "https://farm.example.com/farm-api/v1");
        assert_eq!(parsed.pairing_token, "tok_test_123");
        let req = default_request_for_code(&parsed, "user");
        assert_eq!(
            req.client.server.as_deref(),
            Some("https://farm.example.com/farm-api/v1")
        );
        assert_eq!(
            req.client.server_key.as_deref(),
            Some("a".repeat(64).as_str())
        );
        assert!(req.client.ssh_tunnel.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn high5_windows_self_delete_uses_env_vars_and_rejects_metachars() {
        let plan = windows_self_delete_cmd_and_env(
            Path::new(r"C:\Users\alice\AppData\Local\farmd\bin\farmd.exe"),
            Path::new(r"C:\Users\alice\AppData\Local\farmd\bin"),
            Path::new(r"C:\Users\alice\AppData\Local\farmd\config"),
            Path::new(r"C:\Users\alice\AppData\Local\farmd\credentials"),
            Path::new(r"C:\Users\alice\AppData\Local\farmd"),
        )
        .unwrap();
        assert!(plan.raw_args.contains("/v:off"));
        assert!(
            !plan.raw_args.contains("alice"),
            "paths must ride in env vars, not command string"
        );
        assert_eq!(plan.envs.len(), 5);

        // Injection attempts must be refused cleanly.
        for bad in [
            r"C:\Users\a&calc.exe\farmd.exe",
            r"C:\Users\a|calc.exe\farmd.exe",
            "C:\\Users\\a\"&calc\\farmd.exe",
            r"C:\Users\%TEMP%\farmd.exe",
        ] {
            assert!(
                windows_self_delete_cmd_and_env(
                    Path::new(bad),
                    Path::new(r"C:\a\bin"),
                    Path::new(r"C:\a\cfg"),
                    Path::new(r"C:\a\cred"),
                    Path::new(r"C:\a"),
                )
                .is_err(),
                "expected refusal for {bad:?}"
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn high5_linux_worker_unit_quotes_and_rejects_newlines() {
        let unit = render_linux_worker_unit(
            Path::new("/home/alice/my dir/farmd"),
            Path::new("/home/alice/cfg/worker.json"),
            "https://farm.example.com/farm-api/v1",
            &"a".repeat(64),
            Path::new("/home/alice/creds/client.token"),
        )
        .unwrap();
        assert!(unit.contains("ExecStart=\"/home/alice/my dir/farmd\" worker --config"));
        assert!(render_linux_worker_unit(
            Path::new("/home/alice/farmd\nExecStartPost=/bin/id"),
            Path::new("/home/alice/worker.json"),
            "https://farm.example.com/farm-api/v1",
            &"a".repeat(64),
            Path::new("/home/alice/client.token"),
        )
        .is_err());
    }

    #[test]
    fn high6_win32_system32_resolves_absolute_paths() {
        let p = crate::win32::system32_exe("icacls.exe");
        let s = p.to_string_lossy();
        assert!(s.contains("System32") && s.ends_with("icacls.exe"), "{s}");
        let ssh = crate::win32::system32_openssh_exe("ssh.exe");
        let ss = ssh.to_string_lossy();
        assert!(ss.contains("System32") && ss.ends_with("ssh.exe"), "{ss}");
    }

    #[cfg(not(windows))]
    #[test]
    fn high7_linux_redirect_file_hides_handoff_code_from_argv_and_is_0600() {
        use std::os::unix::fs::PermissionsExt as _;
        let secret = "handoff_secret_canary_123456";
        let url = format!("http://127.0.0.1:43210/#code={secret}");
        let path = create_handoff_redirect_file(&url).unwrap();
        let path_str = path.to_string_lossy();
        assert!(
            !path_str.contains(secret),
            "redirect file path must never carry the secret: {path_str}"
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "redirect file must be mode 0600");
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "redirect dir must be mode 0700");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains(&url));
        let _ = std::fs::remove_file(&path);
    }
}
