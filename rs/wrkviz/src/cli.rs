//! The CLI surface: `wrkviz inspect --output <archive>`.
//!
//! Hand-parsed, the way `wrkslotsd`'s surface is hand-matched to
//! its oracle: output and refusal spellings are the Python
//! edition's. Subcommands the Rust edition has not ported refuse
//! by name rather than falling back.

use crate::inspect::inspect;
use std::cell::Cell;
use std::path::PathBuf;

/// The Python edition's top-level help, verbatim.
pub const TOP_HELP: &str = r#"usage: wrkviz [-h] [--version] [--userguide]
              {quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}
              ...

An agent timeline reconstruction, visualisation and summary tool. Turns
coordinator/subagent transcripts into a zoomable, multi-level summary site.

positional arguments:
  {quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}
    quickstart          print a short end-to-end example
    ingest-project      ingest registered project teams and extract
                        transcripts; zero tokens
    ingest              normalize Codex logs; do not call a model
    ingest-claude       normalize Claude logs; do not call a model
    ingest-claude-history
                        normalize the owner's Claude Code prompt history; do
                        not call a model
    ingest-muse         normalize a Muse session and its subagents; do not
                        call a model
    ingest-orc          snapshot and normalize Orc SQLite logs; do not call a
                        model
    summarize           fill structured summary cache misses
    summarize-project   roll several teams' weekly summaries into one project
                        weekly
    build               regenerate Markdown/site from cached data; zero tokens
    extract-transcripts
                        write append-only prompt/response JSONL from
                        normalized logs, as seekable gzip with a sidecar
                        index; zero tokens
    export              build a zero-token website slice in a separate
                        directory
    refresh             idempotent ingest + summarize + build
    github-metadata     conditionally cache GitHub pull titles, then rebuild
                        the site
    refresh-claude      idempotent Claude ingest + summarize + build
    refresh-orc         idempotent Orc ingest + summarize + build
    serve               serve a built archive on localhost
    inspect             print archive/run/source counts as JSON
    gc                  report what a built archive no longer produces; delete
                        only when asked
    migrate-build-state
                        move intermediate build state out of the published
                        archive
    migrate-snapshots   move an archive's vendor source snapshots out of the
                        published tree
    audit-glossary      audit retired glossary candidates without publishing
                        links
    audit-losslessness  account for every vendor row against the archive; no
                        lock, no model call
    query               navigate a built timeline without starting the website
    responsiveness      measure how promptly an agentctl coordinator answers
                        its children; zero tokens
    discover-agents     find every agent session under a project's
                        coordinators, across harnesses; zero tokens

options:
  -h, --help            show this help message and exit
  --version             show program's version number and exit
  --userguide           print the complete embedded guide
"#;
/// The Python edition's top-level usage block, verbatim.
pub const TOP_USAGE: &str = "usage: wrkviz [-h] [--version] [--userguide]\n              {quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}\n              ...";

/// The complete embedded guide, read from its single home (the
/// Python edition ships the same file as `wrkviz/USER_GUIDE.md`),
/// so both editions print one text.
pub const USER_GUIDE: &str = include_str!("../../../common/docs/wrkviz/USER_GUIDE.md");

/// Subcommand names the top-level parser accepts, in help order.
const SUBCOMMANDS: [&str; 26] = [
    "quickstart",
    "ingest-project",
    "ingest",
    "ingest-claude",
    "ingest-claude-history",
    "ingest-muse",
    "ingest-orc",
    "summarize",
    "summarize-project",
    "build",
    "extract-transcripts",
    "export",
    "refresh",
    "github-metadata",
    "refresh-claude",
    "refresh-orc",
    "serve",
    "inspect",
    "gc",
    "migrate-build-state",
    "migrate-snapshots",
    "audit-glossary",
    "audit-losslessness",
    "query",
    "responsiveness",
    "discover-agents",
];

/// A top-level flag the oracle's parser defines ahead of the
/// subcommands.
#[derive(Clone, Copy, PartialEq)]
enum TopFlag {
    Help,
    Version,
    Userguide,
}

impl TopFlag {
    fn label(self) -> &'static str {
        match self {
            TopFlag::Help => "-h/--help",
            TopFlag::Version => "--version",
            TopFlag::Userguide => "--userguide",
        }
    }
}

/// Classify a token as a top-level flag: the flag plus any
/// explicit `=value`. Long names accept an unambiguous prefix,
/// the way the oracle's parser abbreviates them; the three names
/// start with distinct letters, so a prefix never matches two.
fn top_flag(token: &str) -> Option<(TopFlag, Option<String>)> {
    let (head, explicit) = match token.split_once('=') {
        Some((head, value)) => (head, Some(value.to_string())),
        None => (token, None),
    };
    if head == "-h" {
        return Some((TopFlag::Help, explicit));
    }
    if head.len() <= 2 || !head.starts_with("--") {
        return None;
    }
    let mut found: Option<TopFlag> = None;
    for (name, flag) in [
        ("--help", TopFlag::Help),
        ("--version", TopFlag::Version),
        ("--userguide", TopFlag::Userguide),
    ] {
        if name.starts_with(head) {
            if found.is_some() {
                return None;
            }
            found = Some(flag);
        }
    }
    found.map(|flag| (flag, explicit))
}

/// The oracle rejects a flag that carries an explicit argument.
fn explicit_argument_error(flag: TopFlag, value: &str) -> u8 {
    argparse_error(
        TOP_USAGE,
        "wrkviz",
        &format!(
            "argument {}: ignored explicit argument '{value}'",
            flag.label()
        ),
    )
}

thread_local! {
    static VALIDATING: Cell<bool> = const { Cell::new(false) };
}

/// Payload panicked at an execution boundary while validating
/// subcommand arguments for `--userguide`.
#[derive(Debug)]
pub(crate) struct Validated;

/// Stop before executing when only validating arguments: the
/// `--userguide` parse runs the real subcommand parser, and a
/// well-formed command must print the guide instead of running.
/// Execution entry points call this after parsing succeeds.
pub(crate) fn validation_checkpoint() {
    if VALIDATING.with(|flag| flag.get()) {
        std::panic::panic_any(Validated);
    }
}

/// Parse (never run) a subcommand after `--userguide`, the way
/// the oracle's single `parse_args` does: its help and its parse
/// errors surface, a well-formed command prints the guide.
fn validate_then_guide(name: &str, args: &[String]) -> u8 {
    let mut full: Vec<String> = vec![name.to_string()];
    full.extend(args.iter().cloned());
    VALIDATING.with(|flag| flag.set(true));
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&full)));
    let _taken = std::panic::take_hook();
    std::panic::set_hook(previous_hook);
    VALIDATING.with(|flag| flag.set(false));
    match result {
        Ok(code) => code,
        Err(payload) => {
            if payload.downcast_ref::<Validated>().is_some() {
                print!("{USER_GUIDE}");
                0
            } else {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// Print the embedded guide. The parser actions and errors that
/// can still fire after `--userguide` are honoured: `-h`/`--help`
/// and `--version` act as soon as they appear, unknown options
/// are collected and reported at the end, and a subcommand that
/// follows is only parsed, never run, so a well-formed one
/// changes nothing while an invalid one reports its own error.
fn run_userguide(rest: &[String]) -> u8 {
    let mut unrecognized: Vec<&str> = Vec::new();
    let mut after_separator = false;
    for (index, token) in rest.iter().enumerate() {
        if !after_separator {
            if token == "--" {
                after_separator = true;
                continue;
            }
            if let Some((flag, explicit)) = top_flag(token) {
                if let Some(value) = &explicit {
                    return explicit_argument_error(flag, value);
                }
                match flag {
                    TopFlag::Help => {
                        print!("{TOP_HELP}");
                        return 0;
                    }
                    TopFlag::Version => {
                        println!("{}", version());
                        return 0;
                    }
                    TopFlag::Userguide => continue,
                }
            }
            if token.starts_with('-') && token.len() > 1 {
                unrecognized.push(token.as_str());
                continue;
            }
        }
        // The first positional token names the subcommand.
        if !unrecognized.is_empty() {
            return argparse_error(
                TOP_USAGE,
                "wrkviz",
                &format!("unrecognized arguments: {}", unrecognized.join(" ")),
            );
        }
        if SUBCOMMANDS.contains(&token.as_str()) {
            return validate_then_guide(token, &rest[index + 1..]);
        }
        return argparse_error(
            TOP_USAGE,
            "wrkviz",
            &format!(
                "argument command: invalid choice: '{token}' (choose from {})",
                SUBCOMMANDS.join(", ")
            ),
        );
    }
    if !unrecognized.is_empty() {
        return argparse_error(
            TOP_USAGE,
            "wrkviz",
            &format!("unrecognized arguments: {}", unrecognized.join(" ")),
        );
    }
    print!("{USER_GUIDE}");
    0
}

/// The Python edition's inspect help, verbatim.
pub const INSPECT_HELP: &str = r#"usage: wrkviz inspect [-h] --output OUTPUT

print archive/run/source counts as JSON

options:
  -h, --help       show this help message and exit
  --output OUTPUT
"#;

const INSPECT_USAGE: &str = "usage: wrkviz inspect [-h] --output OUTPUT";

/// The Python edition's query help, verbatim.
pub const QUERY_HELP: &str = r#"usage: wrkviz query [-h] --output OUTPUT [--format {json,jsonl,markdown,text}]
                    {list,show,search,prompts,messages,stats,usage} ...

navigate a built timeline without starting the website

positional arguments:
  {list,show,search,prompts,messages,stats,usage}
    list                list concise records and stable references
    show                resolve one stable reference
    search              search prompts, responses, full transcript text, and
                        summaries
    prompts             list verbatim human-authored prompts in global
                        timestamp order
    messages            list prompts and their mechanically associated
                        responses
    stats               count prompt, response, and generated-summary text
    usage               sum per-turn model token counters; counts and coverage
                        only

options:
  -h, --help            show this help message and exit
  --output OUTPUT       built single- or multi-team archive
  --format {json,jsonl,markdown,text}
                        response format (default: json)
"#;

/// The Python edition's query-list help, verbatim.
pub const QUERY_LIST_HELP: &str = r#"usage: wrkviz query list [-h] [--team TEAM] [--start-time START_TIME]
                         [--end-time END_TIME]
                         [--kind {hourly,daily,weekly,monthly,quarterly}]
                         [--agent AGENT]
                         {teams,agents,phases,rollups}

list concise records and stable references

positional arguments:
  {teams,agents,phases,rollups}

options:
  -h, --help            show this help message and exit
  --team TEAM           team slug to include; repeat to select multiple teams
  --start-time START_TIME
                        first RFC3339 instant to overlap (inclusive)
  --end-time END_TIME   exclusive RFC3339 overlap boundary
  --kind {hourly,daily,weekly,monthly,quarterly}
                        rollup kind to include; repeat as needed
  --agent AGENT         canonical agent:TEAM::ID reference to select
"#;

/// The Python edition's query-show help, verbatim.
pub const QUERY_SHOW_HELP: &str = r#"usage: wrkviz query show [-h] [--transcript] reference

resolve one stable reference

positional arguments:
  reference     team:, agent:, phase:, rollup:, message:, or tool: reference

options:
  -h, --help    show this help message and exit
  --transcript  include condensed transcript messages when showing a work
                phase
"#;

/// The Python edition's query-stats help, verbatim.
pub const QUERY_STATS_HELP: &str = r#"usage: wrkviz query stats [-h] [--team TEAM] [--start-time START_TIME]
                          [--end-time END_TIME]
                          [--kind {hourly,daily,weekly,monthly,quarterly}]

count records, whitespace-delimited words, and UTF-8 text bytes for attributed
and unattributed prompts, responses, and generated summaries; read-only and
zero-model

options:
  -h, --help            show this help message and exit
  --team TEAM           team slug; repeat as needed
  --start-time START_TIME
                        inclusive RFC3339 instant
  --end-time END_TIME   exclusive RFC3339 instant
  --kind {hourly,daily,weekly,monthly,quarterly}
                        rollup kind to count; repeat as needed
"#;

/// The Python edition's query-prompts help, verbatim.
pub const QUERY_PROMPTS_HELP: &str = r#"usage: wrkviz query prompts [-h] [--range ORDINAL_RANGE]
                            [--which {human,bot,all}] [--limit N] [--tail N]
                            [--verify] [--team TEAM] [--start-time START_TIME]
                            [--end-time END_TIME]

list verbatim human-authored prompts in global timestamp order

options:
  -h, --help            show this help message and exit
  --range ORDINAL_RANGE
                        one prompt ordinal or inclusive range, for example
                        200-300
  --which {human,bot,all}
                        select human, bot, or all prompt authorship (default:
                        human)
  --limit N             return at most N records from the start of the
                        selection
  --tail N              return the last N records of the selection
  --verify              re-read every consulted projection end to end and
                        reproduce its manifest digest, and resolve
                        prompt/response linkage by full scan rather than seek
  --team TEAM           team slug; repeat as needed
  --start-time START_TIME
                        inclusive RFC3339 instant
  --end-time END_TIME   exclusive RFC3339 instant
"#;

/// The Python edition's query-messages help, verbatim.
pub const QUERY_MESSAGES_HELP: &str = r#"usage: wrkviz query messages [-h] [--range ORDINAL_RANGE]
                             [--which {human,bot,all}] [--limit N] [--tail N]
                             [--verify] [--team TEAM]
                             [--start-time START_TIME] [--end-time END_TIME]

list prompts and their mechanically associated responses

options:
  -h, --help            show this help message and exit
  --range ORDINAL_RANGE
                        one prompt ordinal or inclusive range, for example
                        200-300
  --which {human,bot,all}
                        select human, bot, or all prompt authorship (default:
                        human)
  --limit N             return at most N records from the start of the
                        selection
  --tail N              return the last N records of the selection
  --verify              re-read every consulted projection end to end and
                        reproduce its manifest digest, and resolve
                        prompt/response linkage by full scan rather than seek
  --team TEAM           team slug; repeat as needed
  --start-time START_TIME
                        inclusive RFC3339 instant
  --end-time END_TIME   exclusive RFC3339 instant
"#;

const QUERY_PROMPTS_USAGE: &str = "usage: wrkviz query prompts [-h] [--range ORDINAL_RANGE]\n                            [--which {human,bot,all}] [--limit N] [--tail N]\n                            [--verify] [--team TEAM] [--start-time START_TIME]\n                            [--end-time END_TIME]";
const QUERY_MESSAGES_USAGE: &str = "usage: wrkviz query messages [-h] [--range ORDINAL_RANGE]\n                             [--which {human,bot,all}] [--limit N] [--tail N]\n                             [--verify] [--team TEAM]\n                             [--start-time START_TIME] [--end-time END_TIME]";

/// The Python edition's query-search help, verbatim.
pub const QUERY_SEARCH_HELP: &str = r#"usage: wrkviz query search [-h]
                           [--in {owner-prompts,agent-responses,all-transcript}]
                           [--scope {summaries,transcripts,all}]
                           [--match {smart,phrase,literal}]
                           [--sort {relevance,newest,oldest}]
                           [--prompt-author {any,owner,agent,unclassified}]
                           [--linkage {any,linked,unlinked}]
                           [--role {user,assistant,agent,system,external,goal,tool,event}]
                           [--case-sensitive] [--offset OFFSET]
                           [--limit LIMIT] [--team TEAM]
                           [--start-time START_TIME] [--end-time END_TIME]
                           [--kind {hourly,daily,weekly,monthly,quarterly}]
                           [--agent AGENT]
                           text

search the canonical transcript corpus with stable message references, or use
--scope for compatibility phase-transcript search

positional arguments:
  text                  text or pattern to find

options:
  -h, --help            show this help message and exit
  --in {owner-prompts,agent-responses,all-transcript}
                        search-v2 corpus: owner prompts, agent responses, or
                        all transcript
  --scope {summaries,transcripts,all}
                        compatibility search scope (default when --in is
                        absent: summaries)
  --match {smart,phrase,literal}
  --sort {relevance,newest,oldest}
  --prompt-author {any,owner,agent,unclassified}
  --linkage {any,linked,unlinked}
  --role {user,assistant,agent,system,external,goal,tool,event}
  --case-sensitive
  --offset OFFSET
  --limit LIMIT
  --team TEAM           team slug to include; repeat to select multiple teams
  --start-time START_TIME
                        first RFC3339 instant to overlap (inclusive)
  --end-time END_TIME   exclusive RFC3339 overlap boundary
  --kind {hourly,daily,weekly,monthly,quarterly}
                        rollup kind to include; repeat as needed
  --agent AGENT         canonical agent:TEAM::ID reference to select
"#;

const QUERY_SEARCH_USAGE: &str = "usage: wrkviz query search [-h]\n                           [--in {owner-prompts,agent-responses,all-transcript}]\n                           [--scope {summaries,transcripts,all}]\n                           [--match {smart,phrase,literal}]\n                           [--sort {relevance,newest,oldest}]\n                           [--prompt-author {any,owner,agent,unclassified}]\n                           [--linkage {any,linked,unlinked}]\n                           [--role {user,assistant,agent,system,external,goal,tool,event}]\n                           [--case-sensitive] [--offset OFFSET]\n                           [--limit LIMIT] [--team TEAM]\n                           [--start-time START_TIME] [--end-time END_TIME]\n                           [--kind {hourly,daily,weekly,monthly,quarterly}]\n                           [--agent AGENT]\n                           text";

const QUERY_USAGE: &str = "usage: wrkviz query [-h] --output OUTPUT [--format {json,jsonl,markdown,text}]\n                    {list,show,search,prompts,messages,stats,usage} ...";
const QUERY_STATS_USAGE: &str = "usage: wrkviz query stats [-h] [--team TEAM] [--start-time START_TIME]\n                          [--end-time END_TIME]\n                          [--kind {hourly,daily,weekly,monthly,quarterly}]";
const QUERY_USAGE_USAGE: &str = "usage: wrkviz query usage [-h] [--team TEAM] [--by BY] [--since SINCE]\n                          [--until UNTIL]";

/// The Python edition's query-usage help, verbatim.
pub const QUERY_USAGE_HELP: &str = r#"usage: wrkviz query usage [-h] [--team TEAM] [--by BY] [--since SINCE]
                          [--until UNTIL]

sum stored per-turn token counters by team, model and day; prints only counts
and coverage (sessions read, sessions and turns without usage fields, named
gaps) and never transcript content; read-only and zero-model

options:
  -h, --help     show this help message and exit
  --team TEAM    team slug; repeat as needed
  --by BY        comma-joined grouping fields from team,model,day (default:
                 team,model)
  --since SINCE  first day to include, YYYY-MM-DD (inclusive)
  --until UNTIL  first day to exclude, YYYY-MM-DD (exclusive)
"#;
const QUERY_SHOW_USAGE: &str = "usage: wrkviz query show [-h] [--transcript] reference";
const QUERY_LIST_USAGE: &str = "usage: wrkviz query list [-h] [--team TEAM] [--start-time START_TIME]\n                         [--end-time END_TIME]\n                         [--kind {hourly,daily,weekly,monthly,quarterly}]\n                         [--agent AGENT]\n                         {teams,agents,phases,rollups}";

/// `wrkviz <semver>` and the commit this binary was built from, when one is recorded.
fn version() -> String {
    format!(
        "wrkviz {}",
        build_stamp::version_text(
            env!("CARGO_PKG_VERSION"),
            option_env!("WRKVIZ_BUILD_COMMIT"),
            option_env!("WRKVIZ_BUILD_DIRTY"),
        )
    )
}

/// Expand a leading `~` the way `Path.expanduser` does (the
/// password database fallback is not modelled).
fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" || raw.starts_with("~/") {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                let rest = raw.strip_prefix('~').unwrap_or("");
                let mut path = PathBuf::from(home);
                for part in rest.split('/').filter(|part| !part.is_empty()) {
                    path.push(part);
                }
                return path;
            }
        }
    }
    PathBuf::from(raw)
}

/// The path as Python's `Path(...)` spells it: leading `~`
/// expanded, `.` and empty components normalized away.
fn cli_path(raw: &str) -> PathBuf {
    let expanded = expand_user(raw);
    let mut out = PathBuf::new();
    for part in expanded.components() {
        match part {
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Run the CLI and return the process exit code.
pub fn run(args: &[String]) -> u8 {
    let Some(first) = args.first() else {
        print!("{TOP_HELP}");
        return 0;
    };
    if let Some((flag, explicit)) = top_flag(first) {
        if let Some(value) = &explicit {
            return explicit_argument_error(flag, value);
        }
        return match flag {
            TopFlag::Help => {
                print!("{TOP_HELP}");
                0
            }
            TopFlag::Version => {
                println!("{}", version());
                0
            }
            TopFlag::Userguide => run_userguide(&args[1..]),
        };
    }
    match first.as_str() {
        "inspect" => run_inspect(&args[1..]),
        "query" => run_query(&args[1..]),
        "serve" => run_serve(&args[1..]),
        "quickstart" => run_quickstart(&args[1..]),
        "extract-transcripts" => run_extract_transcripts(&args[1..]),
        "ingest-claude-history" => run_ingest_claude_history(&args[1..]),
        "ingest-claude" => run_ingest_session_claude(&args[1..]),
        "ingest-muse" => run_ingest_session_muse(&args[1..]),
        "ingest-orc" => run_ingest_session_orc(&args[1..]),
        "ingest-project" => run_ingest_project(&args[1..]),
        "ingest" => run_ingest(&args[1..]),
        "summarize" => run_summarize(&args[1..]),
        "summarize-project" => run_summarize_project(&args[1..]),
        "build" => run_build(&args[1..]),
        "export" => run_export(&args[1..]),
        "gc" => run_gc(&args[1..]),
        "migrate-build-state" => run_migrate_build_state(&args[1..]),
        "migrate-snapshots" => run_migrate_snapshots(&args[1..]),
        "github-metadata" => run_github_metadata(&args[1..]),
        "refresh" => run_refresh(&args[1..], RefreshKind::Codex),
        "refresh-claude" => run_refresh(&args[1..], RefreshKind::Claude),
        "refresh-orc" => run_refresh(&args[1..], RefreshKind::Orc),
        "audit-glossary" => run_audit_glossary(&args[1..]),
        "audit-losslessness" => run_audit_losslessness(&args[1..]),
        "responsiveness" => run_responsiveness(&args[1..]),
        "discover-agents" => run_discover_agents(&args[1..]),
        other => {
            eprintln!(
                "wrkviz: the Rust edition has not ported '{other}' yet; the Python edition remains the oracle for it"
            );
            2
        }
    }
}

/// The Python edition's quickstart help, verbatim.
pub const QUICKSTART_HELP: &str = r#"usage: wrkviz quickstart [-h]

print a short end-to-end example

options:
  -h, --help  show this help message and exit
"#;

const QUICKSTART_USAGE: &str = "usage: wrkviz quickstart [-h]";

fn run_quickstart(args: &[String]) -> u8 {
    let mut extras: Vec<String> = Vec::new();
    for arg in args {
        let help_plain = arg == "-h"
            || (arg.len() > 2
                && arg.starts_with("--")
                && !arg.contains('=')
                && "--help".starts_with(arg.as_str()));
        if help_plain {
            print!("{QUICKSTART_HELP}");
            return 0;
        }
        if let Some((head, value)) = arg.split_once('=') {
            if head.len() > 2 && head.starts_with("--") && "--help".starts_with(head) {
                return argparse_error(
                    QUICKSTART_USAGE,
                    "wrkviz quickstart",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
        }
        extras.push(arg.clone());
    }
    if !extras.is_empty() {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    validation_checkpoint();
    print!(concat!(
        "wrkviz v",
        env!("CARGO_PKG_VERSION"),
        "\n\nBuild a version-controllable, multi-resolution website from an agent team's append-only logs.\n\n1. Ingest, summarize only cache misses, and build the site:\n\n   wrkviz refresh \\\n     --root-session SESSION_UUID --team example-team \\\n     --output ./timelines/example-team \\\n     --timezone America/New_York\n\n   Summaries come from the zero-rated headless muse CLI by default; --backend codex or\n   --backend claude (with --model) uses those CLIs instead.\n\n2. Open it locally:\n\n   cd ./timelines/example-team\n   make serve\n   # http://127.0.0.1:8765/\n\n3. Rerun the same refresh later. New log records are normalized; content-addressed summaries are\n   reused; only changed time windows and calendar rollups spend model tokens.\n\n4. See what a summarize run would spend before it spends anything, and cap it:\n\n   wrkviz summarize --team example-team --output ./timelines/example-team      --price input=2,output=10 --plan\n   wrkviz summarize --team example-team --output ./timelines/example-team      --price input=2,output=10 --budget-usd 20\n\n   A run estimated over the budget refuses to start; one that reaches it anyway stops, marks\n   summary_data/summarize_state.json partial, and the next run resumes from the cache.\n\nThe stages are separate on purpose: `ingest`, `summarize`, and `build`. The `build` command never\ncalls a model, so formatting and UI changes can be regenerated for free.\n"
    ));
    println!();
    0
}

/// The Python edition's extract-transcripts help, verbatim.
pub const EXTRACT_HELP: &str = r#"usage: wrkviz extract-transcripts [-h] --output OUTPUT [--team TEAM]

write append-only prompt/response JSONL from normalized logs, as seekable gzip
with a sidecar index; zero tokens. Run it once on an archive an older wrkviz
extracted: it migrates the plain .jsonl corpus in place, which prompts,
messages and stats queries need before they will read it.

options:
  -h, --help       show this help message and exit
  --output OUTPUT  durable archive directory
  --team TEAM      ingested team slug to include; repeat as needed (default:
                   all teams)
"#;

const EXTRACT_USAGE: &str = "usage: wrkviz extract-transcripts [-h] --output OUTPUT [--team TEAM]";

fn run_extract_transcripts(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut teams: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let help_plain = arg == "-h"
            || (arg.len() > 2
                && arg.starts_with("--")
                && !arg.contains('=')
                && "--help".starts_with(arg.as_str()));
        if help_plain {
            print!("{EXTRACT_HELP}");
            return 0;
        }
        if let Some((head, value)) = arg.split_once('=') {
            if head.len() > 2 && head.starts_with("--") && "--help".starts_with(head) {
                return argparse_error(
                    EXTRACT_USAGE,
                    "wrkviz extract-transcripts",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
        }
        let mut handled = true;
        for name in ["--output", "--team"] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    if name == "--output" {
                        output = Some(value);
                    } else {
                        teams.push(value);
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(EXTRACT_USAGE, "wrkviz extract-transcripts", &message)
                }
            }
        }
        if !is_option_token(arg, &["--output", "--team"]) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let Some(output) = output else {
        return argparse_error(
            EXTRACT_USAGE,
            "wrkviz extract-transcripts",
            "the following arguments are required: --output",
        );
    };
    if !extras.is_empty() {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "extract-transcripts".to_string()];
    command.extend(args.iter().cloned());
    let selected: Result<Vec<String>, String> = (|| {
        if !teams.is_empty() {
            let unique: std::collections::BTreeSet<&String> = teams.iter().collect();
            if unique.len() != teams.len() {
                return Err("--team must not repeat a team slug".to_string());
            }
            return Ok(teams.clone());
        }
        let discovered = crate::build_store::ingested_team_slugs(&archive)?;
        if discovered.is_empty() {
            return Err(format!("no ingested teams found in {}", archive.display()));
        }
        Ok(discovered)
    })();
    let selected = match selected {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    let report = match crate::transcript_export::extract_transcripts_archive(&archive, &selected) {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &selected[0],
                    error: Some(&error),
                    team_slugs: &selected,
                    mechanical: None,
                    ingest: None,
                },
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    let partiality = report.partiality_summary();
    let mechanical = {
        let mut value = serde_json::Map::new();
        value.insert("transcript_extraction".to_string(), report.to_json());
        serde_json::Value::Object(value)
    };
    let run_path = match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: if partiality.is_some() {
                "failed"
            } else {
                "completed"
            },
            team_slug: &selected[0],
            error: partiality.as_deref(),
            team_slugs: &selected,
            mechanical: Some(mechanical),
            ingest: None,
        },
    ) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    for skip in &report.skipped_teams {
        eprintln!(
            "wrkviz: transcripts: team {} -- carried forward unchanged from its last good extraction; nothing since is projected",
            skip.summary()
        );
    }
    for dropped in &report.dropped_authorship_rules {
        eprintln!(
            "wrkviz: transcripts: prompt authorship rule {} -- not applied",
            dropped.summary()
        );
    }
    let skipped_note = if report.skipped_teams.is_empty() {
        String::new()
    } else {
        format!(
            " ({} further team(s) carried forward unread)",
            report.skipped_teams.len()
        )
    };
    println!(
        "transcripts: {} prompts, {} responses, {} system inputs across {} teams{}; {} historical records retained, {} source records reclassified, {} files changed",
        report.prompts,
        report.responses,
        report.system_inputs,
        report.teams,
        skipped_note,
        report.carried_forward,
        report.reclassified,
        report.files_changed
    );
    println!(
        "JSONL: {}",
        archive
            .join("extracted")
            .join("transcripts")
            .join("prompts.jsonl.gz")
            .display()
    );
    println!("run metadata: {}", run_path.display());
    if let Some(partiality) = partiality {
        eprintln!("wrkviz: {partiality}");
        return 2;
    }
    0
}

/// The Python edition's ingest help, verbatim.
pub const INGEST_HELP: &str = r#"usage: wrkviz ingest [-h] --output OUTPUT --team TEAM [--snapshot-root DIR]
                     [--sessions-root SESSIONS_ROOT] --root-session
                     ROOT_SESSION [--continuation-session UUID]
                     [--timezone TIMEZONE]
                     [--start-date START_DATE | --start-time START_TIME]
                     [--end-date END_DATE | --end-time END_TIME]
                     [--project LABEL=REPOSITORY_URL] [--source-host HOSTNAME]

normalize Codex logs; do not call a model

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --sessions-root SESSIONS_ROOT
                        Codex rollout tree (default: ~/.codex/sessions)
  --root-session ROOT_SESSION
                        coordinator thread UUID
  --continuation-session UUID
                        explicit successor coordinator session; repeat in
                        chronological order
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work"
"#;

const INGEST_USAGE: &str = "usage: wrkviz ingest [-h] --output OUTPUT --team TEAM [--snapshot-root DIR]\n                     [--sessions-root SESSIONS_ROOT] --root-session\n                     ROOT_SESSION [--continuation-session UUID]\n                     [--timezone TIMEZONE]\n                     [--start-date START_DATE | --start-time START_TIME]\n                     [--end-date END_DATE | --end-time END_TIME]\n                     [--project LABEL=REPOSITORY_URL] [--source-host HOSTNAME]";

const INGEST_OPTIONS: [&str; 13] = [
    "--output",
    "--team",
    "--snapshot-root",
    "--sessions-root",
    "--root-session",
    "--continuation-session",
    "--timezone",
    "--start-date",
    "--start-time",
    "--end-date",
    "--end-time",
    "--project",
    "--source-host",
];

#[allow(clippy::too_many_arguments)]
fn run_ingest(args: &[String]) -> u8 {
    run_ingest_impl(args)
}

fn run_ingest_impl(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut team: Option<String> = None;
    let mut snapshot_root: Option<String> = None;
    let mut sessions_root: Option<String> = None;
    let mut root_session: Option<String> = None;
    let mut continuations: Vec<String> = Vec::new();
    let mut timezone = "America/New_York".to_string();
    let mut start_date: Option<String> = None;
    let mut start_time: Option<String> = None;
    let mut end_date: Option<String> = None;
    let mut end_time: Option<String> = None;
    let mut projects: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut sep_extras: Vec<String> = Vec::new();
    let mut separated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if separated {
            sep_extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            separated = true;
            index += 1;
            continue;
        }
        let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
        if arg == "-h" {
            print!("{INGEST_HELP}");
            return 0;
        }
        if head.len() > 2
            && head.starts_with("--")
            && head != "--help"
            && !INGEST_OPTIONS.contains(&head)
        {
            let mut candidates: Vec<&str> = vec!["--help"];
            candidates.extend(INGEST_OPTIONS.iter().copied());
            let matches: Vec<&str> = candidates
                .into_iter()
                .filter(|name| name.starts_with(head))
                .collect();
            if matches.len() > 1 {
                return argparse_error(
                    INGEST_USAGE,
                    "wrkviz ingest",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        matches.join(", ")
                    ),
                );
            }
            if matches == ["--help"] {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        INGEST_USAGE,
                        "wrkviz ingest",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INGEST_HELP}");
                return 0;
            }
        }
        if head == "--help" {
            if let Some((_, value)) = arg.split_once('=') {
                return argparse_error(
                    INGEST_USAGE,
                    "wrkviz ingest",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{INGEST_HELP}");
            return 0;
        }
        let mut handled = true;
        let canonical: Option<&'static str> = if INGEST_OPTIONS.contains(&head) {
            INGEST_OPTIONS.iter().copied().find(|name| *name == head)
        } else if head.len() > 2 && head.starts_with("--") {
            let matches: Vec<&'static str> = INGEST_OPTIONS
                .iter()
                .copied()
                .filter(|name| name.starts_with(head))
                .collect();
            matches.first().copied()
        } else {
            None
        };
        let ordered: Vec<&'static str> = canonical
            .into_iter()
            .chain(
                INGEST_OPTIONS
                    .iter()
                    .copied()
                    .filter(|name| Some(*name) != canonical),
            )
            .collect();
        for name in ordered {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    let conflict = match name {
                        "--start-time" if start_date.is_some() => Some("--start-date"),
                        "--start-date" if start_time.is_some() => Some("--start-time"),
                        "--end-time" if end_date.is_some() => Some("--end-date"),
                        "--end-date" if end_time.is_some() => Some("--end-time"),
                        _ => None,
                    };
                    if let Some(other) = conflict {
                        return argparse_error(
                            INGEST_USAGE,
                            "wrkviz ingest",
                            &format!("argument {name}: not allowed with argument {other}"),
                        );
                    }
                    match name {
                        "--output" => output = Some(value),
                        "--team" => team = Some(value),
                        "--snapshot-root" => snapshot_root = Some(value),
                        "--sessions-root" => sessions_root = Some(value),
                        "--root-session" => root_session = Some(value),
                        "--continuation-session" => continuations.push(value),
                        "--timezone" => timezone = value,
                        "--start-date" => start_date = Some(value),
                        "--start-time" => start_time = Some(value),
                        "--end-date" => end_date = Some(value),
                        "--end-time" => end_time = Some(value),
                        "--project" => projects.push(value),
                        "--source-host" => hosts.push(value),
                        _ => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(INGEST_USAGE, "wrkviz ingest", &message)
                }
            }
        }
        if !is_option_token(arg, &INGEST_OPTIONS) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let mut required: Vec<&str> = Vec::new();
    if output.is_none() {
        required.push("--output");
    }
    if team.is_none() {
        required.push("--team");
    }
    if root_session.is_none() {
        required.push("--root-session");
    }
    if !required.is_empty() {
        return argparse_error(
            INGEST_USAGE,
            "wrkviz ingest",
            &format!(
                "the following arguments are required: {}",
                required.join(", ")
            ),
        );
    }
    if !extras.is_empty() || !sep_extras.is_empty() {
        let mut reported = extras.clone();
        if !sep_extras.is_empty() {
            reported.push("--".to_string());
            reported.extend(sep_extras.iter().cloned());
        }
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            reported.join(" ")
        );
        return 2;
    }
    let output = output.unwrap();
    let team_slug = team.unwrap();
    let root_session = root_session.unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "ingest".to_string()];
    command.extend(args.iter().cloned());
    let outcome: Result<crate::ingest::IngestReport, String> = (|| {
        let timezone_explicit = args
            .iter()
            .any(|item| item == "--timezone" || item.starts_with("--timezone="));
        let (parsed_projects, parsed_hosts) =
            crate::identity::parse_identity_overrides(&projects, &hosts)?;
        let overrides = crate::identity::IdentityOverrides {
            projects: parsed_projects,
            hosts: parsed_hosts,
            display_timezone_source: if timezone_explicit {
                "explicit".to_string()
            } else {
                "default".to_string()
            },
        };
        let date_window = crate::window::parse_date_window(
            start_date.as_deref(),
            end_date.as_deref(),
            &timezone,
            start_time.as_deref(),
            end_time.as_deref(),
        )?;
        let sessions = match &sessions_root {
            Some(raw) => cli_path(raw),
            None => cli_path("~/.codex/sessions"),
        };
        let (_, report) = crate::ingest::ingest_codex(
            &archive,
            &sessions,
            &root_session,
            &team_slug,
            &timezone,
            date_window.as_ref(),
            &overrides,
            &continuations,
            snapshot_root.as_deref().map(cli_path).as_deref(),
        )?;
        Ok(report)
    })();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    print_ingest_receipt(&report, &archive);
    let ingest_json = report.to_json();
    match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: "completed",
            team_slug: &team_slug,
            error: None,
            team_slugs: &[],
            mechanical: None,
            ingest: Some(ingest_json),
        },
    ) {
        Ok(run_path) => println!("run metadata: {}", run_path.display()),
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    0
}

fn print_ingest_receipt(report: &crate::ingest::IngestReport, archive: &std::path::Path) {
    println!(
        "ingest: {} agents, {} messages/events, {} outer tools, {} edges from {} source files ({:.1} MiB); {} archive files changed",
        report.agents,
        report.events,
        report.tool_calls,
        report.edges,
        report.sources,
        report.source_bytes as f64 / (1024.0 * 1024.0),
        report.files_changed
    );
    if report.snapshot_root_established {
        let where_ = crate::json::resolve_path(&archive.join(&report.snapshot_root));
        if report.snapshot_root_layout == "in-archive-legacy" {
            eprintln!(
                "wrkviz: {}: this archive keeps its vendor source snapshots inside itself, at {}; they are ingest input rather than published output, and they are reachable over HTTP from `make serve` until they are moved. `wrkviz migrate-snapshots --output {}` says what moving them would do",
                report.team_slug,
                where_.display(),
                archive.display()
            );
        } else {
            eprintln!(
                "wrkviz: {}: vendor source snapshots are being kept in {}, outside the published archive, because they are ingest input and are usually the largest thing here. The archive records the location; back it up with the archive if you want incremental ingest to keep working",
                report.team_slug,
                where_.display()
            );
        }
    }
    if report.history_unmatched_prompts != 0 || report.history_covered_prompts != 0 {
        let mut parts: Vec<String> = Vec::new();
        if report.history_unmatched_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) typed outside the project pattern",
                report.history_unmatched_prompts
            ));
        }
        if report.history_covered_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) from {} session(s) whose full transcript is archived as its own team",
                report.history_covered_prompts, report.history_covered_sessions
            ));
        }
        eprintln!(
            "wrkviz: {}: left out {}",
            report.team_slug,
            parts.join("; ")
        );
    }
    if report.retired_message_projections != 0 {
        eprintln!(
            "wrkviz: {}: removed {} retired raw/messages/<thread-id>.json file(s) ({:.1} MiB); the tool no longer writes that per-thread projection, which nothing read and which raw/team.json still fully describes",
            report.team_slug,
            report.retired_message_projections,
            report.retired_message_projection_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if report.newly_promoted_task_notes != 0 {
        eprintln!(
            "wrkviz: {}: promoted {} task note(s) into raw/task-notes.jsonl ({} total); the archive now keeps this text under version control instead of only inside gitignored source_snapshots/",
            report.team_slug, report.newly_promoted_task_notes, report.task_notes
        );
        if report.task_notes_upstream_deleted != 0 {
            eprintln!(
                "wrkviz: {}: {} of those notes no longer exist in the upstream task table; for those this archive is the only copy",
                report.team_slug, report.task_notes_upstream_deleted
            );
        }
    }
    for shard in &report.damaged_payload_shards {
        eprintln!("wrkviz: {}: payload store: {shard}", report.team_slug);
    }
    if !report.pruned_payload_shards.is_empty() {
        eprintln!(
            "wrkviz: {}: {} payload shard(s) recorded by the previous ingest are no longer in the tree; the manifest no longer claims them",
            report.team_slug,
            report.pruned_payload_shards.len()
        );
    }
    if report.newly_stored_tool_payloads != 0 {
        eprintln!(
            "wrkviz: {}: stored {} tool payload(s) ({:.1} MiB) into gitignored teams/{}/payloads/ ({} total); the archive now keeps command arguments and output instead of discarding them and deferring to the vendor logs",
            report.team_slug,
            report.newly_stored_tool_payloads,
            report.newly_stored_tool_payload_bytes as f64 / (1024.0 * 1024.0),
            report.team_slug,
            report.tool_payloads
        );
    }
}

/// The Python edition's ingest-claude-history help, verbatim.
pub const INGEST_HISTORY_HELP: &str = r#"usage: wrkviz ingest-claude-history [-h] --output OUTPUT --team TEAM
                                    [--snapshot-root DIR] --history-file
                                    HISTORY_FILE --project-pattern REGEX
                                    [--covered-session SESSION_UUID]
                                    [--timezone TIMEZONE]
                                    [--start-date START_DATE | --start-time START_TIME]
                                    [--end-date END_DATE | --end-time END_TIME]
                                    [--project LABEL=REPOSITORY_URL]
                                    [--source-host HOSTNAME]

normalize ~/.claude/history.jsonl into one prompt-only team, so prompts whose
transcripts Claude Code has since deleted still reach the timeline and the
prompt projection; does not call a model. Example: wrkviz ingest-claude-
history --history-file ~/.claude/history.jsonl --project-pattern
'/work/widget' --team claude-history-host01 --output ./timelines/widget

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --history-file HISTORY_FILE
                        Claude Code prompt history, normally
                        ~/.claude/history.jsonl; one line per prompt the owner
                        submitted, kept by Claude Code after the transcript
                        itself is cleaned up
  --project-pattern REGEX
                        Python regular expression searched against each
                        prompt's recorded working directory; only matching
                        prompts join this team, for example
                        '/work/widget|/worktrees/widget-'
  --covered-session SESSION_UUID
                        a Claude session whose full transcript is archived as
                        its own team; its prompts are left out of this team so
                        they are not projected twice; repeatable. ingest-
                        project derives this list from the manifest's claude
                        teams by itself
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
"#;

const INGEST_HISTORY_USAGE: &str = "usage: wrkviz ingest-claude-history [-h] --output OUTPUT --team TEAM\n                                    [--snapshot-root DIR] --history-file\n                                    HISTORY_FILE --project-pattern REGEX\n                                    [--covered-session SESSION_UUID]\n                                    [--timezone TIMEZONE]\n                                    [--start-date START_DATE | --start-time START_TIME]\n                                    [--end-date END_DATE | --end-time END_TIME]\n                                    [--project LABEL=REPOSITORY_URL]\n                                    [--source-host HOSTNAME]";

const INGEST_HISTORY_OPTIONS: [&str; 13] = [
    "--output",
    "--team",
    "--snapshot-root",
    "--history-file",
    "--project-pattern",
    "--covered-session",
    "--timezone",
    "--start-date",
    "--start-time",
    "--end-date",
    "--end-time",
    "--project",
    "--source-host",
];

fn run_ingest_claude_history(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut team: Option<String> = None;
    let mut snapshot_root: Option<String> = None;
    let mut history_file: Option<String> = None;
    let mut project_pattern: Option<String> = None;
    let mut covered: Vec<String> = Vec::new();
    let mut timezone = "America/New_York".to_string();
    let mut start_date: Option<String> = None;
    let mut start_time: Option<String> = None;
    let mut end_date: Option<String> = None;
    let mut end_time: Option<String> = None;
    let mut projects: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut sep_extras: Vec<String> = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();
    let mut separated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if separated {
            sep_extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            separated = true;
            index += 1;
            continue;
        }
        // argparse resolution: an exact long name wins, else
        // the prefix must name exactly one candidate, with
        // `--help` itself among the candidates.
        let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
        if arg == "-h" {
            print!("{INGEST_HISTORY_HELP}");
            return 0;
        }
        if head.len() > 2
            && head.starts_with("--")
            && head != "--help"
            && !INGEST_HISTORY_OPTIONS.contains(&head)
        {
            let mut candidates: Vec<&str> = vec!["--help"];
            candidates.extend(INGEST_HISTORY_OPTIONS.iter().copied());
            let matches: Vec<&str> = candidates
                .into_iter()
                .filter(|name| name.starts_with(head))
                .collect();
            if matches.len() > 1 {
                return argparse_error(
                    INGEST_HISTORY_USAGE,
                    "wrkviz ingest-claude-history",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        matches.join(", ")
                    ),
                );
            }
            if matches == ["--help"] {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        INGEST_HISTORY_USAGE,
                        "wrkviz ingest-claude-history",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INGEST_HISTORY_HELP}");
                return 0;
            }
        }
        if head == "--help" {
            if let Some((_, value)) = arg.split_once('=') {
                return argparse_error(
                    INGEST_HISTORY_USAGE,
                    "wrkviz ingest-claude-history",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{INGEST_HISTORY_HELP}");
            return 0;
        }
        let mut handled = true;
        let canonical: Option<&'static str> = if INGEST_HISTORY_OPTIONS.contains(&head) {
            INGEST_HISTORY_OPTIONS
                .iter()
                .copied()
                .find(|name| *name == head)
        } else if head.len() > 2 && head.starts_with("--") {
            let matches: Vec<&'static str> = INGEST_HISTORY_OPTIONS
                .iter()
                .copied()
                .filter(|name| name.starts_with(head))
                .collect();
            matches.first().copied()
        } else {
            None
        };
        let ordered: Vec<&'static str> = canonical
            .into_iter()
            .chain(
                INGEST_HISTORY_OPTIONS
                    .iter()
                    .copied()
                    .filter(|name| Some(*name) != canonical),
            )
            .collect();
        for name in ordered {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    seen.push(name);
                    // argparse validates the mutually exclusive
                    // bounds once the second value is in hand.
                    let conflict = match name {
                        "--start-time" if start_date.is_some() => Some("--start-date"),
                        "--start-date" if start_time.is_some() => Some("--start-time"),
                        "--end-time" if end_date.is_some() => Some("--end-date"),
                        "--end-date" if end_time.is_some() => Some("--end-time"),
                        _ => None,
                    };
                    if let Some(other) = conflict {
                        return argparse_error(
                            INGEST_HISTORY_USAGE,
                            "wrkviz ingest-claude-history",
                            &format!("argument {name}: not allowed with argument {other}"),
                        );
                    }
                    match name {
                        "--output" => output = Some(value),
                        "--team" => team = Some(value),
                        "--snapshot-root" => snapshot_root = Some(value),
                        "--history-file" => history_file = Some(value),
                        "--project-pattern" => project_pattern = Some(value),
                        "--covered-session" => covered.push(value),
                        "--timezone" => timezone = value,
                        "--start-date" => start_date = Some(value),
                        "--start-time" => start_time = Some(value),
                        "--end-date" => end_date = Some(value),
                        "--end-time" => end_time = Some(value),
                        "--project" => projects.push(value),
                        "--source-host" => hosts.push(value),
                        _ => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(
                        INGEST_HISTORY_USAGE,
                        "wrkviz ingest-claude-history",
                        &message,
                    )
                }
            }
        }
        if !is_option_token(arg, &INGEST_HISTORY_OPTIONS) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let mut required: Vec<&str> = Vec::new();
    if output.is_none() {
        required.push("--output");
    }
    if team.is_none() {
        required.push("--team");
    }
    if history_file.is_none() {
        required.push("--history-file");
    }
    if project_pattern.is_none() {
        required.push("--project-pattern");
    }
    if !required.is_empty() {
        return argparse_error(
            INGEST_HISTORY_USAGE,
            "wrkviz ingest-claude-history",
            &format!(
                "the following arguments are required: {}",
                required.join(", ")
            ),
        );
    }
    if !extras.is_empty() || !sep_extras.is_empty() {
        let mut reported = extras.clone();
        if !sep_extras.is_empty() {
            reported.push("--".to_string());
            reported.extend(sep_extras.iter().cloned());
        }
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            reported.join(" ")
        );
        return 2;
    }
    let output = output.unwrap();
    let team_slug = team.unwrap();
    let history_file = history_file.unwrap();
    let project_pattern = project_pattern.unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "ingest-claude-history".to_string()];
    command.extend(args.iter().cloned());
    let outcome: Result<crate::ingest::IngestReport, String> = (|| {
        let timezone_explicit = args
            .iter()
            .any(|item| item == "--timezone" || item.starts_with("--timezone="));
        let (parsed_projects, parsed_hosts) =
            crate::identity::parse_identity_overrides(&projects, &hosts)?;
        let overrides = crate::identity::IdentityOverrides {
            projects: parsed_projects,
            hosts: parsed_hosts,
            display_timezone_source: if timezone_explicit {
                "explicit".to_string()
            } else {
                "default".to_string()
            },
        };
        let date_window = crate::window::parse_date_window(
            start_date.as_deref(),
            end_date.as_deref(),
            &timezone,
            start_time.as_deref(),
            end_time.as_deref(),
        )?;
        let (_, report) = crate::ingest::ingest_claude_history(
            &archive,
            &cli_path(&history_file),
            &team_slug,
            &timezone,
            &project_pattern,
            &covered,
            date_window.as_ref(),
            &overrides,
            snapshot_root.as_deref().map(cli_path).as_deref(),
        )?;
        Ok(report)
    })();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    println!(
        "ingest: {} agents, {} messages/events, {} outer tools, {} edges from {} source files ({:.1} MiB); {} archive files changed",
        report.agents,
        report.events,
        report.tool_calls,
        report.edges,
        report.sources,
        report.source_bytes as f64 / (1024.0 * 1024.0),
        report.files_changed
    );
    if report.snapshot_root_established {
        let where_ = crate::json::resolve_path(&archive.join(&report.snapshot_root));
        if report.snapshot_root_layout == "in-archive-legacy" {
            eprintln!(
                "wrkviz: {}: this archive keeps its vendor source snapshots inside itself, at {}; they are ingest input rather than published output, and they are reachable over HTTP from `make serve` until they are moved. `wrkviz migrate-snapshots --output {}` says what moving them would do",
                report.team_slug,
                where_.display(),
                archive.display()
            );
        } else {
            eprintln!(
                "wrkviz: {}: vendor source snapshots are being kept in {}, outside the published archive, because they are ingest input and are usually the largest thing here. The archive records the location; back it up with the archive if you want incremental ingest to keep working",
                report.team_slug,
                where_.display()
            );
        }
    }
    if report.history_unmatched_prompts != 0 || report.history_covered_prompts != 0 {
        let mut parts: Vec<String> = Vec::new();
        if report.history_unmatched_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) typed outside the project pattern",
                report.history_unmatched_prompts
            ));
        }
        if report.history_covered_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) from {} session(s) whose full transcript is archived as its own team",
                report.history_covered_prompts, report.history_covered_sessions
            ));
        }
        eprintln!(
            "wrkviz: {}: left out {}",
            report.team_slug,
            parts.join("; ")
        );
    }
    if report.retired_message_projections != 0 {
        eprintln!(
            "wrkviz: {}: removed {} retired raw/messages/<thread-id>.json file(s) ({:.1} MiB); the tool no longer writes that per-thread projection, which nothing read and which raw/team.json still fully describes",
            report.team_slug,
            report.retired_message_projections,
            report.retired_message_projection_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if report.newly_promoted_task_notes != 0 {
        eprintln!(
            "wrkviz: {}: promoted {} task note(s) into raw/task-notes.jsonl ({} total); the archive now keeps this text under version control instead of only inside gitignored source_snapshots/",
            report.team_slug, report.newly_promoted_task_notes, report.task_notes
        );
        if report.task_notes_upstream_deleted != 0 {
            eprintln!(
                "wrkviz: {}: {} of those notes no longer exist in the upstream task table; for those this archive is the only copy",
                report.team_slug, report.task_notes_upstream_deleted
            );
        }
    }
    for shard in &report.damaged_payload_shards {
        eprintln!("wrkviz: {}: payload store: {shard}", report.team_slug);
    }
    if !report.pruned_payload_shards.is_empty() {
        eprintln!(
            "wrkviz: {}: {} payload shard(s) recorded by the previous ingest are no longer in the tree; the manifest no longer claims them",
            report.team_slug,
            report.pruned_payload_shards.len()
        );
    }
    if report.newly_stored_tool_payloads != 0 {
        eprintln!(
            "wrkviz: {}: stored {} tool payload(s) ({:.1} MiB) into gitignored teams/{}/payloads/ ({} total); the archive now keeps command arguments and output instead of discarding them and deferring to the vendor logs",
            report.team_slug,
            report.newly_stored_tool_payloads,
            report.newly_stored_tool_payload_bytes as f64 / (1024.0 * 1024.0),
            report.team_slug,
            report.tool_payloads
        );
    }
    let ingest_json = report.to_json();
    match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: "completed",
            team_slug: &team_slug,
            error: None,
            team_slugs: &[],
            mechanical: None,
            ingest: Some(ingest_json),
        },
    ) {
        Ok(run_path) => println!("run metadata: {}", run_path.display()),
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    0
}

/// The Python edition's serve help, verbatim.
/// The Python edition's ingest-claude help, verbatim.
pub const INGEST_CLAUDE_HELP: &str = r#"usage: wrkviz ingest-claude [-h] --output OUTPUT --team TEAM
                            [--snapshot-root DIR] --session-file SESSION_FILE
                            [--timezone TIMEZONE]
                            [--start-date START_DATE | --start-time START_TIME]
                            [--end-date END_DATE | --end-time END_TIME]
                            [--project LABEL=REPOSITORY_URL]
                            [--source-host HOSTNAME]

normalize Claude logs; do not call a model

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --session-file SESSION_FILE
                        Claude coordinator JSONL; nested subagents are
                        discovered beside it
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
"#;

const INGEST_CLAUDE_USAGE: &str = "usage: wrkviz ingest-claude [-h] --output OUTPUT --team TEAM\n                            [--snapshot-root DIR] --session-file SESSION_FILE\n                            [--timezone TIMEZONE]\n                            [--start-date START_DATE | --start-time START_TIME]\n                            [--end-date END_DATE | --end-time END_TIME]\n                            [--project LABEL=REPOSITORY_URL]\n                            [--source-host HOSTNAME]";

const INGEST_CLAUDE_OPTIONS: [&str; 11] = [
    "--output",
    "--team",
    "--snapshot-root",
    "--session-file",
    "--timezone",
    "--start-date",
    "--start-time",
    "--end-date",
    "--end-time",
    "--project",
    "--source-host",
];

/// The Python edition's ingest-orc help, verbatim.
pub const INGEST_ORC_HELP: &str = r#"usage: wrkviz ingest-orc [-h] --output OUTPUT --team TEAM
                         [--snapshot-root DIR] --source-root SOURCE_ROOT
                         --root-session ROOT_SESSION
                         [--continuation-session SESSION_OR_JSON]
                         [--accept-orc-prefix-rewrite SESSION]
                         [--timezone TIMEZONE]
                         [--start-date START_DATE | --start-time START_TIME]
                         [--end-date END_DATE | --end-time END_TIME]
                         [--project LABEL=REPOSITORY_URL]
                         [--source-host HOSTNAME]

snapshot and normalize Orc SQLite logs; do not call a model

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --source-root SOURCE_ROOT
                        project root containing Orc .orc/ and task .tg/
                        directories
  --root-session ROOT_SESSION
                        Orc coordinator session UUID
  --continuation-session SESSION_OR_JSON
                        explicit successor coordinator session; use a session
                        id for the whole session or compact JSON with
                        session_id and start_message_id for a reused session;
                        repeat in chronological order
  --accept-orc-prefix-rewrite SESSION
                        operator override: accept this one session's recorded
                        append prefix having been rewritten in place, re-
                        baselining its digest and marking the source degraded;
                        repeat per session; the changed rows and columns are
                        printed and recorded; a rewritten session not named
                        here still refuses, and rows that disappeared from or
                        appeared inside the prefix are refused for every
                        session
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
"#;

const INGEST_ORC_USAGE: &str = "usage: wrkviz ingest-orc [-h] --output OUTPUT --team TEAM\n                         [--snapshot-root DIR] --source-root SOURCE_ROOT\n                         --root-session ROOT_SESSION\n                         [--continuation-session SESSION_OR_JSON]\n                         [--accept-orc-prefix-rewrite SESSION]\n                         [--timezone TIMEZONE]\n                         [--start-date START_DATE | --start-time START_TIME]\n                         [--end-date END_DATE | --end-time END_TIME]\n                         [--project LABEL=REPOSITORY_URL]\n                         [--source-host HOSTNAME]";

const INGEST_ORC_OPTIONS: [&str; 14] = [
    "--output",
    "--team",
    "--snapshot-root",
    "--source-root",
    "--root-session",
    "--continuation-session",
    "--accept-orc-prefix-rewrite",
    "--timezone",
    "--start-date",
    "--start-time",
    "--end-date",
    "--end-time",
    "--project",
    "--source-host",
];

/// The Python edition's ingest-project help, verbatim.
pub const INGEST_PROJECT_HELP: &str = r#"usage: wrkviz ingest-project [-h] --config CONFIG [--team TEAM]
                             [--accept-orc-prefix-rewrite TEAM:SESSION]

ingest teams from a strict JSON manifest, then refresh the global transcript
JSONL; does not call a model or build the website

options:
  -h, --help            show this help message and exit
  --config CONFIG       schema-v1 project ingest JSON file
  --team TEAM           registered team slug to ingest; repeat as needed
                        (default: every team); transcript extraction still
                        covers every normalized archive team
  --accept-orc-prefix-rewrite TEAM:SESSION
                        operator override: accept an in-place append-prefix
                        rewrite for this one session of this one Orc team, re-
                        baselining its digest and marking the source degraded;
                        repeat per session; the slug must be an Orc team this
                        run ingests and the session id is the one that team's
                        refusal named
"#;

const INGEST_PROJECT_USAGE: &str = "usage: wrkviz ingest-project [-h] --config CONFIG [--team TEAM]\n                             [--accept-orc-prefix-rewrite TEAM:SESSION]";

const INGEST_PROJECT_OPTIONS: [&str; 3] = ["--config", "--team", "--accept-orc-prefix-rewrite"];

fn run_ingest_project(args: &[String]) -> u8 {
    let mut config: Option<String> = None;
    let mut teams: Vec<String> = Vec::new();
    let mut accepts: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut sep_extras: Vec<String> = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();
    let mut separated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if separated {
            sep_extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            separated = true;
            index += 1;
            continue;
        }
        // argparse resolution: an exact long name wins, else
        // the prefix must name exactly one candidate, with
        // `--help` itself among the candidates.
        let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
        if arg == "-h" || (arg.len() > 2 && arg.starts_with("-h") && !arg.starts_with("--")) {
            // argparse fires the `-h` action at the head of a
            // single-dash cluster (`-help`) too.
            print!("{INGEST_PROJECT_HELP}");
            return 0;
        }
        if head.len() > 2
            && head.starts_with("--")
            && head != "--help"
            && !INGEST_PROJECT_OPTIONS.contains(&head)
        {
            let mut candidates: Vec<&str> = vec!["--help"];
            candidates.extend(INGEST_PROJECT_OPTIONS.iter().copied());
            let matches: Vec<&str> = candidates
                .into_iter()
                .filter(|name| name.starts_with(head))
                .collect();
            if matches.len() > 1 {
                return argparse_error(
                    INGEST_PROJECT_USAGE,
                    "wrkviz ingest-project",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        matches.join(", ")
                    ),
                );
            }
            if matches == ["--help"] {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        INGEST_PROJECT_USAGE,
                        "wrkviz ingest-project",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INGEST_PROJECT_HELP}");
                return 0;
            }
        }
        if head == "--help" {
            if let Some((_, value)) = arg.split_once('=') {
                return argparse_error(
                    INGEST_PROJECT_USAGE,
                    "wrkviz ingest-project",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{INGEST_PROJECT_HELP}");
            return 0;
        }
        let mut handled = true;
        let canonical: Option<&'static str> = if INGEST_PROJECT_OPTIONS.contains(&head) {
            INGEST_PROJECT_OPTIONS
                .iter()
                .copied()
                .find(|name| *name == head)
        } else if head.len() > 2 && head.starts_with("--") {
            let matches: Vec<&'static str> = INGEST_PROJECT_OPTIONS
                .iter()
                .copied()
                .filter(|name| name.starts_with(head))
                .collect();
            matches.first().copied()
        } else {
            None
        };
        let ordered: Vec<&'static str> = canonical
            .into_iter()
            .chain(
                INGEST_PROJECT_OPTIONS
                    .iter()
                    .copied()
                    .filter(|name| Some(*name) != canonical),
            )
            .collect();
        for name in ordered {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    seen.push(name);
                    // argparse validates the mutually exclusive
                    // bounds once the second value is in hand.
                    let conflict: Option<&str> = None;
                    if let Some(other) = conflict {
                        return argparse_error(
                            INGEST_PROJECT_USAGE,
                            "wrkviz ingest-project",
                            &format!("argument {name}: not allowed with argument {other}"),
                        );
                    }
                    match name {
                        "--config" => config = Some(value),
                        "--team" => teams.push(value),
                        "--accept-orc-prefix-rewrite" => accepts.push(value),
                        _ => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(INGEST_PROJECT_USAGE, "wrkviz ingest-project", &message)
                }
            }
        }
        if !is_option_token(arg, &INGEST_PROJECT_OPTIONS) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let mut required: Vec<&str> = Vec::new();
    if config.is_none() {
        required.push("--config");
    }
    if !required.is_empty() {
        return argparse_error(
            INGEST_PROJECT_USAGE,
            "wrkviz ingest-project",
            &format!(
                "the following arguments are required: {}",
                required.join(", ")
            ),
        );
    }
    if !extras.is_empty() || !sep_extras.is_empty() {
        let mut reported = extras.clone();
        if !sep_extras.is_empty() {
            reported.push("--".to_string());
            reported.extend(sep_extras.iter().cloned());
        }
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            reported.join(" ")
        );
        return 2;
    }
    let config_raw = config.unwrap();
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "ingest-project".to_string()];
    command.extend(args.iter().cloned());
    let loaded: Result<(crate::project_config::ProjectIngestConfig, Vec<String>), String> =
        (|| {
            let config = crate::project_config::load_project_ingest_config(&cli_path(&config_raw))?;
            let selected: Vec<String> = config
                .select_teams(&teams)?
                .iter()
                .map(|team| team.slug.clone())
                .collect();
            Ok((config, selected))
        })();
    let (config, selected_slugs) = match loaded {
        Ok(pair) => pair,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    let archive = config.output.clone();
    let minimal_receipt = |config: &crate::project_config::ProjectIngestConfig,
                           selected: &[String],
                           error: &str|
     -> Option<PathBuf> {
        let mut inner = serde_json::Map::new();
        inner.insert("schema_version".into(), 1.into());
        inner.insert(
            "config_sha256".into(),
            serde_json::Value::String(config.config_sha256.clone()),
        );
        inner.insert("model_calls".into(), 0.into());
        inner.insert("model_tokens".into(), 0.into());
        inner.insert(
            "website_build_performed".into(),
            serde_json::Value::Bool(false),
        );
        let mut mechanical = serde_json::Map::new();
        mechanical.insert("project_ingest".into(), serde_json::Value::Object(inner));
        crate::pipeline::record_run(
            &config.output,
            &crate::pipeline::RunReceipt {
                command: &command,
                started_at: &started,
                status: "failed",
                team_slug: &selected[0],
                error: Some(error),
                team_slugs: selected,
                mechanical: Some(serde_json::Value::Object(mechanical)),
                ingest: None,
            },
        )
        .ok()
    };
    let report = match crate::project_config::ingest_project(&config, &selected_slugs, &accepts) {
        Ok(report) => report,
        Err(error) => {
            if let Some(run_path) = minimal_receipt(&config, &selected_slugs, &error) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    let failure_summary = report.failure_summary();
    let mut mechanical = serde_json::Map::new();
    mechanical.insert("project_ingest".into(), report.to_json());
    let run_path = match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: if report.failed() {
                "failed"
            } else {
                "completed"
            },
            team_slug: &selected_slugs[0],
            error: failure_summary.as_deref(),
            team_slugs: &selected_slugs,
            mechanical: Some(serde_json::Value::Object(mechanical)),
            ingest: None,
        },
    ) {
        Ok(path) => path,
        Err(error) => {
            if let Some(run_path) = minimal_receipt(&config, &selected_slugs, &error) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    for team in &report.teams {
        print!("{} ({}): ", team.team_slug, team.provider);
        std::io::Write::flush(&mut std::io::stdout()).ok();
        print_ingest_receipt(&team.ingest, &archive);
        for override_ in &team.ingest.orc_prefix_overrides {
            for line in override_.describe() {
                eprintln!("wrkviz: {}: {line}", team.ingest.team_slug);
            }
        }
    }
    for failure in &report.failures {
        eprintln!("wrkviz: team {}", failure.summary());
    }
    println!(
        "teams: {} succeeded, {} failed",
        report.teams.len(),
        report.failures.len()
    );
    match &report.transcripts {
        None => {
            eprintln!(
                "wrkviz: transcript extraction failed: {}",
                report.transcript_error.as_deref().unwrap_or_default()
            );
            println!("transcripts: not extracted");
        }
        Some(transcripts) => {
            for skip in &transcripts.skipped_teams {
                eprintln!(
                    "wrkviz: transcripts: team {} -- carried forward unchanged from its last good extraction; nothing since is projected",
                    skip.summary()
                );
            }
            for dropped in &transcripts.dropped_authorship_rules {
                eprintln!(
                    "wrkviz: transcripts: prompt authorship rule {} -- not applied",
                    dropped.summary()
                );
            }
            let skipped_note = if transcripts.skipped_teams.is_empty() {
                String::new()
            } else {
                format!(
                    " ({} further team(s) carried forward unread)",
                    transcripts.skipped_teams.len()
                )
            };
            println!(
                "transcripts: {} prompts, {} responses, {} system inputs across {} normalized archive teams{}; {} files changed",
                transcripts.prompts,
                transcripts.responses,
                transcripts.system_inputs,
                transcripts.teams,
                skipped_note,
                transcripts.files_changed
            );
            println!(
                "JSONL: {}",
                archive
                    .join("extracted")
                    .join("transcripts")
                    .join("prompts.jsonl.gz")
                    .display()
            );
        }
    }
    println!("website: not built (run `wrkviz build` separately)");
    println!("run metadata: {}", run_path.display());
    if report.failed() {
        eprintln!("wrkviz: {}", failure_summary.unwrap_or_default());
        return 2;
    }
    0
}

fn run_ingest_session_orc(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut team: Option<String> = None;
    let mut snapshot_root: Option<String> = None;
    let mut source_root: Option<String> = None;
    let mut root_session: Option<String> = None;
    let mut continuation_sessions: Vec<String> = Vec::new();
    let mut accept_rewrites: Vec<String> = Vec::new();

    let mut timezone = "America/New_York".to_string();
    let mut start_date: Option<String> = None;
    let mut start_time: Option<String> = None;
    let mut end_date: Option<String> = None;
    let mut end_time: Option<String> = None;
    let mut projects: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut sep_extras: Vec<String> = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();
    let mut separated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if separated {
            sep_extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            separated = true;
            index += 1;
            continue;
        }
        // argparse resolution: an exact long name wins, else
        // the prefix must name exactly one candidate, with
        // `--help` itself among the candidates.
        let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
        if arg == "-h" || (arg.len() > 2 && arg.starts_with("-h") && !arg.starts_with("--")) {
            // argparse fires the `-h` action at the head of a
            // single-dash cluster (`-help`) too.
            print!("{INGEST_ORC_HELP}");
            return 0;
        }
        if head.len() > 2
            && head.starts_with("--")
            && head != "--help"
            && !INGEST_ORC_OPTIONS.contains(&head)
        {
            let mut candidates: Vec<&str> = vec!["--help"];
            candidates.extend(INGEST_ORC_OPTIONS.iter().copied());
            let matches: Vec<&str> = candidates
                .into_iter()
                .filter(|name| name.starts_with(head))
                .collect();
            if matches.len() > 1 {
                return argparse_error(
                    INGEST_ORC_USAGE,
                    "wrkviz ingest-orc",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        matches.join(", ")
                    ),
                );
            }
            if matches == ["--help"] {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        INGEST_ORC_USAGE,
                        "wrkviz ingest-orc",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INGEST_ORC_HELP}");
                return 0;
            }
        }
        if head == "--help" {
            if let Some((_, value)) = arg.split_once('=') {
                return argparse_error(
                    INGEST_ORC_USAGE,
                    "wrkviz ingest-orc",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{INGEST_ORC_HELP}");
            return 0;
        }
        let mut handled = true;
        let canonical: Option<&'static str> = if INGEST_ORC_OPTIONS.contains(&head) {
            INGEST_ORC_OPTIONS
                .iter()
                .copied()
                .find(|name| *name == head)
        } else if head.len() > 2 && head.starts_with("--") {
            let matches: Vec<&'static str> = INGEST_ORC_OPTIONS
                .iter()
                .copied()
                .filter(|name| name.starts_with(head))
                .collect();
            matches.first().copied()
        } else {
            None
        };
        let ordered: Vec<&'static str> = canonical
            .into_iter()
            .chain(
                INGEST_ORC_OPTIONS
                    .iter()
                    .copied()
                    .filter(|name| Some(*name) != canonical),
            )
            .collect();
        for name in ordered {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    seen.push(name);
                    // argparse validates the mutually exclusive
                    // bounds once the second value is in hand.
                    let conflict = match name {
                        "--start-time" if start_date.is_some() => Some("--start-date"),
                        "--start-date" if start_time.is_some() => Some("--start-time"),
                        "--end-time" if end_date.is_some() => Some("--end-date"),
                        "--end-date" if end_time.is_some() => Some("--end-time"),
                        _ => None,
                    };
                    if let Some(other) = conflict {
                        return argparse_error(
                            INGEST_ORC_USAGE,
                            "wrkviz ingest-orc",
                            &format!("argument {name}: not allowed with argument {other}"),
                        );
                    }
                    match name {
                        "--output" => output = Some(value),
                        "--team" => team = Some(value),
                        "--snapshot-root" => snapshot_root = Some(value),
                        "--source-root" => source_root = Some(value),
                        "--root-session" => root_session = Some(value),
                        "--continuation-session" => continuation_sessions.push(value),
                        "--accept-orc-prefix-rewrite" => accept_rewrites.push(value),

                        "--timezone" => timezone = value,
                        "--start-date" => start_date = Some(value),
                        "--start-time" => start_time = Some(value),
                        "--end-date" => end_date = Some(value),
                        "--end-time" => end_time = Some(value),
                        "--project" => projects.push(value),
                        "--source-host" => hosts.push(value),
                        _ => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(INGEST_ORC_USAGE, "wrkviz ingest-orc", &message)
                }
            }
        }
        if !is_option_token(arg, &INGEST_ORC_OPTIONS) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let mut required: Vec<&str> = Vec::new();
    if output.is_none() {
        required.push("--output");
    }
    if team.is_none() {
        required.push("--team");
    }
    if source_root.is_none() {
        required.push("--source-root");
    }
    if root_session.is_none() {
        required.push("--root-session");
    }
    if !required.is_empty() {
        return argparse_error(
            INGEST_ORC_USAGE,
            "wrkviz ingest-orc",
            &format!(
                "the following arguments are required: {}",
                required.join(", ")
            ),
        );
    }
    if !extras.is_empty() || !sep_extras.is_empty() {
        let mut reported = extras.clone();
        if !sep_extras.is_empty() {
            reported.push("--".to_string());
            reported.extend(sep_extras.iter().cloned());
        }
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            reported.join(" ")
        );
        return 2;
    }
    let output = output.unwrap();
    let team_slug = team.unwrap();
    let source_root = source_root.unwrap();
    let root_session = root_session.unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "ingest-orc".to_string()];
    command.extend(args.iter().cloned());
    let outcome: Result<crate::ingest::IngestReport, String> = (|| {
        let timezone_explicit = args
            .iter()
            .any(|item| item == "--timezone" || item.starts_with("--timezone="));
        let (parsed_projects, parsed_hosts) =
            crate::identity::parse_identity_overrides(&projects, &hosts)?;
        let overrides = crate::identity::IdentityOverrides {
            projects: parsed_projects,
            hosts: parsed_hosts,
            display_timezone_source: if timezone_explicit {
                "explicit".to_string()
            } else {
                "default".to_string()
            },
        };
        let date_window = crate::window::parse_date_window(
            start_date.as_deref(),
            end_date.as_deref(),
            &timezone,
            start_time.as_deref(),
            end_time.as_deref(),
        )?;
        let mut continuations: Vec<crate::orc::ContinuationSpec> = Vec::new();
        for raw in &continuation_sessions {
            continuations.push(orc_continuation_arg(raw)?);
        }
        let (_, report) = crate::ingest::ingest_orc(
            &archive,
            &cli_path(&source_root),
            &root_session,
            &team_slug,
            &timezone,
            date_window.as_ref(),
            &overrides,
            &continuations,
            &accept_rewrites,
            snapshot_root.as_deref().map(cli_path).as_deref(),
        )?;
        Ok(report)
    })();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    print_ingest_receipt(&report, &archive);
    for override_ in &report.orc_prefix_overrides {
        for line in override_.describe() {
            eprintln!("wrkviz: {}: {line}", report.team_slug);
        }
    }
    let ingest_json = report.to_json();
    match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: "completed",
            team_slug: &team_slug,
            error: None,
            team_slugs: &[],
            mechanical: None,
            ingest: Some(ingest_json),
        },
    ) {
        Ok(run_path) => println!("run metadata: {}", run_path.display()),
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    0
}

fn orc_continuation_arg(raw: &str) -> Result<crate::orc::ContinuationSpec, String> {
    let value: serde_json::Value = if raw.trim_start().starts_with('{') {
        serde_json::from_str(raw)
            .map_err(|error| format!("invalid --continuation-session JSON: {error}"))?
    } else {
        serde_json::Value::String(raw.to_string())
    };
    let is_string = value.as_str().is_some();
    let spec = crate::orc::ContinuationSpec::from_value(&value, "--continuation-session")?;
    if !is_string && spec.start_message_id.is_none() {
        return Err(
            "--continuation-session.start_message_id: expected a non-empty string".to_string(),
        );
    }
    Ok(spec)
}

fn run_ingest_session_claude(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut team: Option<String> = None;
    let mut snapshot_root: Option<String> = None;
    let mut session_file: Option<String> = None;

    let mut timezone = "America/New_York".to_string();
    let mut start_date: Option<String> = None;
    let mut start_time: Option<String> = None;
    let mut end_date: Option<String> = None;
    let mut end_time: Option<String> = None;
    let mut projects: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut sep_extras: Vec<String> = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();
    let mut separated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if separated {
            sep_extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            separated = true;
            index += 1;
            continue;
        }
        // argparse resolution: an exact long name wins, else
        // the prefix must name exactly one candidate, with
        // `--help` itself among the candidates.
        let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
        if arg == "-h" || (arg.len() > 2 && arg.starts_with("-h") && !arg.starts_with("--")) {
            // argparse fires the `-h` action at the head of a
            // single-dash cluster (`-help`) too.
            print!("{INGEST_CLAUDE_HELP}");
            return 0;
        }
        if head.len() > 2
            && head.starts_with("--")
            && head != "--help"
            && !INGEST_CLAUDE_OPTIONS.contains(&head)
        {
            let mut candidates: Vec<&str> = vec!["--help"];
            candidates.extend(INGEST_CLAUDE_OPTIONS.iter().copied());
            let matches: Vec<&str> = candidates
                .into_iter()
                .filter(|name| name.starts_with(head))
                .collect();
            if matches.len() > 1 {
                return argparse_error(
                    INGEST_CLAUDE_USAGE,
                    "wrkviz ingest-claude",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        matches.join(", ")
                    ),
                );
            }
            if matches == ["--help"] {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        INGEST_CLAUDE_USAGE,
                        "wrkviz ingest-claude",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INGEST_CLAUDE_HELP}");
                return 0;
            }
        }
        if head == "--help" {
            if let Some((_, value)) = arg.split_once('=') {
                return argparse_error(
                    INGEST_CLAUDE_USAGE,
                    "wrkviz ingest-claude",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{INGEST_CLAUDE_HELP}");
            return 0;
        }
        let mut handled = true;
        let canonical: Option<&'static str> = if INGEST_CLAUDE_OPTIONS.contains(&head) {
            INGEST_CLAUDE_OPTIONS
                .iter()
                .copied()
                .find(|name| *name == head)
        } else if head.len() > 2 && head.starts_with("--") {
            let matches: Vec<&'static str> = INGEST_CLAUDE_OPTIONS
                .iter()
                .copied()
                .filter(|name| name.starts_with(head))
                .collect();
            matches.first().copied()
        } else {
            None
        };
        let ordered: Vec<&'static str> = canonical
            .into_iter()
            .chain(
                INGEST_CLAUDE_OPTIONS
                    .iter()
                    .copied()
                    .filter(|name| Some(*name) != canonical),
            )
            .collect();
        for name in ordered {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    seen.push(name);
                    // argparse validates the mutually exclusive
                    // bounds once the second value is in hand.
                    let conflict = match name {
                        "--start-time" if start_date.is_some() => Some("--start-date"),
                        "--start-date" if start_time.is_some() => Some("--start-time"),
                        "--end-time" if end_date.is_some() => Some("--end-date"),
                        "--end-date" if end_time.is_some() => Some("--end-time"),
                        _ => None,
                    };
                    if let Some(other) = conflict {
                        return argparse_error(
                            INGEST_CLAUDE_USAGE,
                            "wrkviz ingest-claude",
                            &format!("argument {name}: not allowed with argument {other}"),
                        );
                    }
                    match name {
                        "--output" => output = Some(value),
                        "--team" => team = Some(value),
                        "--snapshot-root" => snapshot_root = Some(value),
                        "--session-file" => session_file = Some(value),

                        "--timezone" => timezone = value,
                        "--start-date" => start_date = Some(value),
                        "--start-time" => start_time = Some(value),
                        "--end-date" => end_date = Some(value),
                        "--end-time" => end_time = Some(value),
                        "--project" => projects.push(value),
                        "--source-host" => hosts.push(value),
                        _ => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(INGEST_CLAUDE_USAGE, "wrkviz ingest-claude", &message)
                }
            }
        }
        if !is_option_token(arg, &INGEST_CLAUDE_OPTIONS) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let mut required: Vec<&str> = Vec::new();
    if output.is_none() {
        required.push("--output");
    }
    if team.is_none() {
        required.push("--team");
    }
    if session_file.is_none() {
        required.push("--session-file");
    }
    if !required.is_empty() {
        return argparse_error(
            INGEST_CLAUDE_USAGE,
            "wrkviz ingest-claude",
            &format!(
                "the following arguments are required: {}",
                required.join(", ")
            ),
        );
    }
    if !extras.is_empty() || !sep_extras.is_empty() {
        let mut reported = extras.clone();
        if !sep_extras.is_empty() {
            reported.push("--".to_string());
            reported.extend(sep_extras.iter().cloned());
        }
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            reported.join(" ")
        );
        return 2;
    }
    let output = output.unwrap();
    let team_slug = team.unwrap();
    let session_file = session_file.unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "ingest-claude".to_string()];
    command.extend(args.iter().cloned());
    let outcome: Result<crate::ingest::IngestReport, String> = (|| {
        let timezone_explicit = args
            .iter()
            .any(|item| item == "--timezone" || item.starts_with("--timezone="));
        let (parsed_projects, parsed_hosts) =
            crate::identity::parse_identity_overrides(&projects, &hosts)?;
        let overrides = crate::identity::IdentityOverrides {
            projects: parsed_projects,
            hosts: parsed_hosts,
            display_timezone_source: if timezone_explicit {
                "explicit".to_string()
            } else {
                "default".to_string()
            },
        };
        let date_window = crate::window::parse_date_window(
            start_date.as_deref(),
            end_date.as_deref(),
            &timezone,
            start_time.as_deref(),
            end_time.as_deref(),
        )?;
        let (_, report) = crate::ingest::ingest_claude(
            &archive,
            &cli_path(&session_file),
            &team_slug,
            &timezone,
            date_window.as_ref(),
            &overrides,
            snapshot_root.as_deref().map(cli_path).as_deref(),
        )?;
        Ok(report)
    })();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    println!(
        "ingest: {} agents, {} messages/events, {} outer tools, {} edges from {} source files ({:.1} MiB); {} archive files changed",
        report.agents,
        report.events,
        report.tool_calls,
        report.edges,
        report.sources,
        report.source_bytes as f64 / (1024.0 * 1024.0),
        report.files_changed
    );
    if report.snapshot_root_established {
        let where_ = crate::json::resolve_path(&archive.join(&report.snapshot_root));
        if report.snapshot_root_layout == "in-archive-legacy" {
            eprintln!(
                "wrkviz: {}: this archive keeps its vendor source snapshots inside itself, at {}; they are ingest input rather than published output, and they are reachable over HTTP from `make serve` until they are moved. `wrkviz migrate-snapshots --output {}` says what moving them would do",
                report.team_slug,
                where_.display(),
                archive.display()
            );
        } else {
            eprintln!(
                "wrkviz: {}: vendor source snapshots are being kept in {}, outside the published archive, because they are ingest input and are usually the largest thing here. The archive records the location; back it up with the archive if you want incremental ingest to keep working",
                report.team_slug,
                where_.display()
            );
        }
    }
    if report.history_unmatched_prompts != 0 || report.history_covered_prompts != 0 {
        let mut parts: Vec<String> = Vec::new();
        if report.history_unmatched_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) typed outside the project pattern",
                report.history_unmatched_prompts
            ));
        }
        if report.history_covered_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) from {} session(s) whose full transcript is archived as its own team",
                report.history_covered_prompts, report.history_covered_sessions
            ));
        }
        eprintln!(
            "wrkviz: {}: left out {}",
            report.team_slug,
            parts.join("; ")
        );
    }
    if report.retired_message_projections != 0 {
        eprintln!(
            "wrkviz: {}: removed {} retired raw/messages/<thread-id>.json file(s) ({:.1} MiB); the tool no longer writes that per-thread projection, which nothing read and which raw/team.json still fully describes",
            report.team_slug,
            report.retired_message_projections,
            report.retired_message_projection_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if report.newly_promoted_task_notes != 0 {
        eprintln!(
            "wrkviz: {}: promoted {} task note(s) into raw/task-notes.jsonl ({} total); the archive now keeps this text under version control instead of only inside gitignored source_snapshots/",
            report.team_slug, report.newly_promoted_task_notes, report.task_notes
        );
        if report.task_notes_upstream_deleted != 0 {
            eprintln!(
                "wrkviz: {}: {} of those notes no longer exist in the upstream task table; for those this archive is the only copy",
                report.team_slug, report.task_notes_upstream_deleted
            );
        }
    }
    for shard in &report.damaged_payload_shards {
        eprintln!("wrkviz: {}: payload store: {shard}", report.team_slug);
    }
    if !report.pruned_payload_shards.is_empty() {
        eprintln!(
            "wrkviz: {}: {} payload shard(s) recorded by the previous ingest are no longer in the tree; the manifest no longer claims them",
            report.team_slug,
            report.pruned_payload_shards.len()
        );
    }
    if report.newly_stored_tool_payloads != 0 {
        eprintln!(
            "wrkviz: {}: stored {} tool payload(s) ({:.1} MiB) into gitignored teams/{}/payloads/ ({} total); the archive now keeps command arguments and output instead of discarding them and deferring to the vendor logs",
            report.team_slug,
            report.newly_stored_tool_payloads,
            report.newly_stored_tool_payload_bytes as f64 / (1024.0 * 1024.0),
            report.team_slug,
            report.tool_payloads
        );
    }
    let ingest_json = report.to_json();
    match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: "completed",
            team_slug: &team_slug,
            error: None,
            team_slugs: &[],
            mechanical: None,
            ingest: Some(ingest_json),
        },
    ) {
        Ok(run_path) => println!("run metadata: {}", run_path.display()),
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    0
}

/// The Python edition's serve help, verbatim.
/// The Python edition's ingest-muse help, verbatim.
pub const INGEST_MUSE_HELP: &str = r#"usage: wrkviz ingest-muse [-h] --output OUTPUT --team TEAM
                          [--snapshot-root DIR] --session-dir SESSION_DIR
                          [--timezone TIMEZONE]
                          [--start-date START_DATE | --start-time START_TIME]
                          [--end-date END_DATE | --end-time END_TIME]
                          [--project LABEL=REPOSITORY_URL]
                          [--source-host HOSTNAME]

snapshot and normalize one Muse session log and the logs of the subagents it
spawned; does not call a model. Example: wrkviz ingest-muse --session-dir
~/.local/share/muse/sessions/2026/10/20/SESSION-ID --team muse-lane --output
./timelines/widget

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --session-dir SESSION_DIR
                        Muse session directory, the one holding session.jsonl
                        (its name is the session id); subagents it spawned are
                        read from its subagent/ directory
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
"#;

const INGEST_MUSE_USAGE: &str = "usage: wrkviz ingest-muse [-h] --output OUTPUT --team TEAM\n                          [--snapshot-root DIR] --session-dir SESSION_DIR\n                          [--timezone TIMEZONE]\n                          [--start-date START_DATE | --start-time START_TIME]\n                          [--end-date END_DATE | --end-time END_TIME]\n                          [--project LABEL=REPOSITORY_URL]\n                          [--source-host HOSTNAME]";

const INGEST_MUSE_OPTIONS: [&str; 11] = [
    "--output",
    "--team",
    "--snapshot-root",
    "--session-dir",
    "--timezone",
    "--start-date",
    "--start-time",
    "--end-date",
    "--end-time",
    "--project",
    "--source-host",
];

fn run_ingest_session_muse(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut team: Option<String> = None;
    let mut snapshot_root: Option<String> = None;
    let mut session_dir: Option<String> = None;

    let mut timezone = "America/New_York".to_string();
    let mut start_date: Option<String> = None;
    let mut start_time: Option<String> = None;
    let mut end_date: Option<String> = None;
    let mut end_time: Option<String> = None;
    let mut projects: Vec<String> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut extras: Vec<String> = Vec::new();
    let mut sep_extras: Vec<String> = Vec::new();
    let mut seen: Vec<&'static str> = Vec::new();
    let mut separated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if separated {
            sep_extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            separated = true;
            index += 1;
            continue;
        }
        // argparse resolution: an exact long name wins, else
        // the prefix must name exactly one candidate, with
        // `--help` itself among the candidates.
        let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
        if arg == "-h" || (arg.len() > 2 && arg.starts_with("-h") && !arg.starts_with("--")) {
            // argparse fires the `-h` action at the head of a
            // single-dash cluster (`-help`) too.
            print!("{INGEST_MUSE_HELP}");
            return 0;
        }
        if head.len() > 2
            && head.starts_with("--")
            && head != "--help"
            && !INGEST_MUSE_OPTIONS.contains(&head)
        {
            let mut candidates: Vec<&str> = vec!["--help"];
            candidates.extend(INGEST_MUSE_OPTIONS.iter().copied());
            let matches: Vec<&str> = candidates
                .into_iter()
                .filter(|name| name.starts_with(head))
                .collect();
            if matches.len() > 1 {
                return argparse_error(
                    INGEST_MUSE_USAGE,
                    "wrkviz ingest-muse",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        matches.join(", ")
                    ),
                );
            }
            if matches == ["--help"] {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        INGEST_MUSE_USAGE,
                        "wrkviz ingest-muse",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INGEST_MUSE_HELP}");
                return 0;
            }
        }
        if head == "--help" {
            if let Some((_, value)) = arg.split_once('=') {
                return argparse_error(
                    INGEST_MUSE_USAGE,
                    "wrkviz ingest-muse",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{INGEST_MUSE_HELP}");
            return 0;
        }
        let mut handled = true;
        let canonical: Option<&'static str> = if INGEST_MUSE_OPTIONS.contains(&head) {
            INGEST_MUSE_OPTIONS
                .iter()
                .copied()
                .find(|name| *name == head)
        } else if head.len() > 2 && head.starts_with("--") {
            let matches: Vec<&'static str> = INGEST_MUSE_OPTIONS
                .iter()
                .copied()
                .filter(|name| name.starts_with(head))
                .collect();
            matches.first().copied()
        } else {
            None
        };
        let ordered: Vec<&'static str> = canonical
            .into_iter()
            .chain(
                INGEST_MUSE_OPTIONS
                    .iter()
                    .copied()
                    .filter(|name| Some(*name) != canonical),
            )
            .collect();
        for name in ordered {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    seen.push(name);
                    // argparse validates the mutually exclusive
                    // bounds once the second value is in hand.
                    let conflict = match name {
                        "--start-time" if start_date.is_some() => Some("--start-date"),
                        "--start-date" if start_time.is_some() => Some("--start-time"),
                        "--end-time" if end_date.is_some() => Some("--end-date"),
                        "--end-date" if end_time.is_some() => Some("--end-time"),
                        _ => None,
                    };
                    if let Some(other) = conflict {
                        return argparse_error(
                            INGEST_MUSE_USAGE,
                            "wrkviz ingest-muse",
                            &format!("argument {name}: not allowed with argument {other}"),
                        );
                    }
                    match name {
                        "--output" => output = Some(value),
                        "--team" => team = Some(value),
                        "--snapshot-root" => snapshot_root = Some(value),
                        "--session-dir" => session_dir = Some(value),

                        "--timezone" => timezone = value,
                        "--start-date" => start_date = Some(value),
                        "--start-time" => start_time = Some(value),
                        "--end-date" => end_date = Some(value),
                        "--end-time" => end_time = Some(value),
                        "--project" => projects.push(value),
                        "--source-host" => hosts.push(value),
                        _ => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(INGEST_MUSE_USAGE, "wrkviz ingest-muse", &message)
                }
            }
        }
        if !is_option_token(arg, &INGEST_MUSE_OPTIONS) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let mut required: Vec<&str> = Vec::new();
    if output.is_none() {
        required.push("--output");
    }
    if team.is_none() {
        required.push("--team");
    }
    if session_dir.is_none() {
        required.push("--session-dir");
    }
    if !required.is_empty() {
        return argparse_error(
            INGEST_MUSE_USAGE,
            "wrkviz ingest-muse",
            &format!(
                "the following arguments are required: {}",
                required.join(", ")
            ),
        );
    }
    if !extras.is_empty() || !sep_extras.is_empty() {
        let mut reported = extras.clone();
        if !sep_extras.is_empty() {
            reported.push("--".to_string());
            reported.extend(sep_extras.iter().cloned());
        }
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            reported.join(" ")
        );
        return 2;
    }
    let output = output.unwrap();
    let team_slug = team.unwrap();
    let session_dir = session_dir.unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "ingest-muse".to_string()];
    command.extend(args.iter().cloned());
    let outcome: Result<crate::ingest::IngestReport, String> = (|| {
        let timezone_explicit = args
            .iter()
            .any(|item| item == "--timezone" || item.starts_with("--timezone="));
        let (parsed_projects, parsed_hosts) =
            crate::identity::parse_identity_overrides(&projects, &hosts)?;
        let overrides = crate::identity::IdentityOverrides {
            projects: parsed_projects,
            hosts: parsed_hosts,
            display_timezone_source: if timezone_explicit {
                "explicit".to_string()
            } else {
                "default".to_string()
            },
        };
        let date_window = crate::window::parse_date_window(
            start_date.as_deref(),
            end_date.as_deref(),
            &timezone,
            start_time.as_deref(),
            end_time.as_deref(),
        )?;
        let (_, report) = crate::ingest::ingest_muse(
            &archive,
            &cli_path(&session_dir),
            &team_slug,
            &timezone,
            date_window.as_ref(),
            &overrides,
            snapshot_root.as_deref().map(cli_path).as_deref(),
        )?;
        Ok(report)
    })();
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    println!(
        "ingest: {} agents, {} messages/events, {} outer tools, {} edges from {} source files ({:.1} MiB); {} archive files changed",
        report.agents,
        report.events,
        report.tool_calls,
        report.edges,
        report.sources,
        report.source_bytes as f64 / (1024.0 * 1024.0),
        report.files_changed
    );
    if report.snapshot_root_established {
        let where_ = crate::json::resolve_path(&archive.join(&report.snapshot_root));
        if report.snapshot_root_layout == "in-archive-legacy" {
            eprintln!(
                "wrkviz: {}: this archive keeps its vendor source snapshots inside itself, at {}; they are ingest input rather than published output, and they are reachable over HTTP from `make serve` until they are moved. `wrkviz migrate-snapshots --output {}` says what moving them would do",
                report.team_slug,
                where_.display(),
                archive.display()
            );
        } else {
            eprintln!(
                "wrkviz: {}: vendor source snapshots are being kept in {}, outside the published archive, because they are ingest input and are usually the largest thing here. The archive records the location; back it up with the archive if you want incremental ingest to keep working",
                report.team_slug,
                where_.display()
            );
        }
    }
    if report.history_unmatched_prompts != 0 || report.history_covered_prompts != 0 {
        let mut parts: Vec<String> = Vec::new();
        if report.history_unmatched_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) typed outside the project pattern",
                report.history_unmatched_prompts
            ));
        }
        if report.history_covered_prompts != 0 {
            parts.push(format!(
                "{} prompt(s) from {} session(s) whose full transcript is archived as its own team",
                report.history_covered_prompts, report.history_covered_sessions
            ));
        }
        eprintln!(
            "wrkviz: {}: left out {}",
            report.team_slug,
            parts.join("; ")
        );
    }
    if report.retired_message_projections != 0 {
        eprintln!(
            "wrkviz: {}: removed {} retired raw/messages/<thread-id>.json file(s) ({:.1} MiB); the tool no longer writes that per-thread projection, which nothing read and which raw/team.json still fully describes",
            report.team_slug,
            report.retired_message_projections,
            report.retired_message_projection_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if report.newly_promoted_task_notes != 0 {
        eprintln!(
            "wrkviz: {}: promoted {} task note(s) into raw/task-notes.jsonl ({} total); the archive now keeps this text under version control instead of only inside gitignored source_snapshots/",
            report.team_slug, report.newly_promoted_task_notes, report.task_notes
        );
        if report.task_notes_upstream_deleted != 0 {
            eprintln!(
                "wrkviz: {}: {} of those notes no longer exist in the upstream task table; for those this archive is the only copy",
                report.team_slug, report.task_notes_upstream_deleted
            );
        }
    }
    for shard in &report.damaged_payload_shards {
        eprintln!("wrkviz: {}: payload store: {shard}", report.team_slug);
    }
    if !report.pruned_payload_shards.is_empty() {
        eprintln!(
            "wrkviz: {}: {} payload shard(s) recorded by the previous ingest are no longer in the tree; the manifest no longer claims them",
            report.team_slug,
            report.pruned_payload_shards.len()
        );
    }
    if report.newly_stored_tool_payloads != 0 {
        eprintln!(
            "wrkviz: {}: stored {} tool payload(s) ({:.1} MiB) into gitignored teams/{}/payloads/ ({} total); the archive now keeps command arguments and output instead of discarding them and deferring to the vendor logs",
            report.team_slug,
            report.newly_stored_tool_payloads,
            report.newly_stored_tool_payload_bytes as f64 / (1024.0 * 1024.0),
            report.team_slug,
            report.tool_payloads
        );
    }
    let ingest_json = report.to_json();
    match crate::pipeline::record_run(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: "completed",
            team_slug: &team_slug,
            error: None,
            team_slugs: &[],
            mechanical: None,
            ingest: Some(ingest_json),
        },
    ) {
        Ok(run_path) => println!("run metadata: {}", run_path.display()),
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    0
}

/// The Python edition's serve help, verbatim.
pub const SERVE_HELP: &str = r#"usage: wrkviz serve [-h] --output OUTPUT [--port PORT] [--open]

serve a built archive on localhost

options:
  -h, --help       show this help message and exit
  --output OUTPUT  built archive directory
  --port PORT      0 chooses an available port
  --open
"#;

const SERVE_USAGE: &str = "usage: wrkviz serve [-h] --output OUTPUT [--port PORT] [--open]";

fn run_serve(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut port: i64 = 8765;
    let mut open_browser = false;
    let mut extras: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let help_plain = arg == "-h"
            || (arg.len() > 2
                && arg.starts_with("--")
                && !arg.contains('=')
                && "--help".starts_with(arg.as_str()));
        if help_plain {
            print!("{SERVE_HELP}");
            return 0;
        }
        if let Some((head, value)) = arg.split_once('=') {
            if head.len() > 2 && head.starts_with("--") && "--help".starts_with(head) {
                return argparse_error(
                    SERVE_USAGE,
                    "wrkviz serve",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
        }
        {
            let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
            if head.len() > 1 && head.starts_with("--") && "--open".starts_with(head) {
                if let Some((_, value)) = arg.split_once('=') {
                    return argparse_error(
                        SERVE_USAGE,
                        "wrkviz serve",
                        &format!("argument --open: ignored explicit argument '{value}'"),
                    );
                }
                open_browser = true;
                index += 1;
                continue;
            }
        }
        let mut handled = true;
        for (name, is_port) in [("--output", false), ("--port", true)] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    if is_port {
                        let Some((parsed, _)) = parse_py_int(&value) else {
                            return argparse_error(
                                SERVE_USAGE,
                                "wrkviz serve",
                                &format!("argument --port: invalid int value: '{value}'"),
                            );
                        };
                        port = parsed;
                    } else {
                        output = Some(value);
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => return argparse_error(SERVE_USAGE, "wrkviz serve", &message),
            }
        }
        if !is_option_token(arg, &["--output", "--port", "--open"]) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    let Some(output) = output else {
        return argparse_error(
            SERVE_USAGE,
            "wrkviz serve",
            "the following arguments are required: --output",
        );
    };
    if !extras.is_empty() {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    if !(0..=65535).contains(&port) {
        eprintln!("wrkviz: port must be between 0 and 65535");
        return 2;
    }
    crate::serve::serve(&cli_path(&output), port as u16, open_browser)
}

fn argparse_error(usage: &str, prog: &str, message: &str) -> u8 {
    eprintln!("{usage}\n{prog}: error: {message}");
    2
}

fn named_value(
    args: &[String],
    index: &mut usize,
    name: &str,
) -> Result<Option<String>, (String, String)> {
    let arg = &args[*index];
    // An abbreviated long option may also carry `=value`
    // (`--te=alpha`): argparse matches the prefix before `=`.
    let (head, explicit) = match arg.split_once('=') {
        Some((head, value)) => (head, Some(value)),
        None => (arg.as_str(), None),
    };
    if head == name || (head.len() > 2 && head.starts_with("--") && name.starts_with(head)) {
        if let Some(value) = explicit {
            return Ok(Some(value.to_string()));
        }
    }
    if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
        return Ok(Some(value.to_string()));
    }
    // argparse also accepts an unambiguous prefix of a long option.
    if arg == name || (arg.len() > 2 && arg.starts_with("--") && name.starts_with(arg.as_str())) {
        *index += 1;
        // argparse will not take an option-shaped token as the
        // value: `--team --kind` is a missing value, not a team
        // named `--kind`.
        let looks_like_option = |value: &str| {
            // argparse's negative-number matcher takes `-1`
            // and `-.5` as values, never as options.
            let negative_number = value.len() > 1 && value.as_bytes()[1].is_ascii_digit()
                || (value.len() > 2
                    && value.starts_with("-.")
                    && value.as_bytes()[2].is_ascii_digit());
            value.len() > 1 && value.starts_with('-') && !negative_number
        };
        return match args.get(*index) {
            Some(value) if !looks_like_option(value) => Ok(Some(value.clone())),
            _ => Err((
                name.to_string(),
                format!("argument {name}: expected one argument"),
            )),
        };
    }
    Ok(None)
}

fn is_option_token(arg: &str, names: &[&str]) -> bool {
    let head = arg.split_once('=').map_or(arg, |(head, _)| head);
    names.iter().any(|name| {
        head == *name || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
    })
}

/// The Python edition's summarize help, verbatim.
pub const SUMMARIZE_HELP: &str = r##"usage: wrkviz summarize [-h] --output OUTPUT --team TEAM
                        [--backend {muse,codex,claude,heuristic}]
                        [--model MODEL] [--rollup-model ROLLUP_MODEL]
                        [--reasoning-effort REASONING_EFFORT]
                        [--service-tier SERVICE_TIER]
                        [--summary-workers SUMMARY_WORKERS]
                        [--summary-batch-size SUMMARY_BATCH_SIZE]
                        [--name-batch-size NAME_BATCH_SIZE]
                        [--phase-minutes PHASE_MINUTES]
                        [--context-chars CONTEXT_CHARS]
                        [--transcript-chars TRANSCRIPT_CHARS]
                        [--codex-command CODEX_COMMAND]
                        [--claude-command CLAUDE_COMMAND]
                        [--muse-command MUSE_COMMAND]
                        [--backend-timeout SECONDS]
                        [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]
                        [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]
                        [--summary-timezone SUMMARY_TIMEZONE]
                        [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]
                        [--budget-usd USD] [--price RATES] [--plan]
                        [--agent-scope {all,coordinator}]

fill structured summary cache misses

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --backend {muse,codex,claude,heuristic}
                        summary backend (default: muse). muse runs the
                        headless 'muse exec' with every tool disabled and is
                        zero-rated (no model spend); codex and claude run
                        those CLIs; heuristic is deterministic and offline
  --model MODEL         backend model for phase summaries, agent names and the
                        project overview. Defaults: muse 'muse-
                        spark-1.4-internal'; codex 'gpt-5.5' (or
                        WRKVIZ_MODEL); required for claude
  --rollup-model ROLLUP_MODEL
                        backend model for calendar rollups (default: --model,
                        except that muse without --model uses 'watermelon-
                        full-preview', which writes better rollups). Rollups
                        are cached under the model that wrote them
  --reasoning-effort REASONING_EFFORT
                        backend reasoning effort, recorded in cache provenance
                        (default: medium). A model/provider failure aborts
                        instead of selecting another model or backend
  --service-tier SERVICE_TIER
                        Codex service tier; Fast uses 'priority', omission
                        means 'default', and the effective value is recorded
                        in cache and run provenance
  --summary-workers SUMMARY_WORKERS
  --summary-batch-size SUMMARY_BATCH_SIZE
  --name-batch-size NAME_BATCH_SIZE
                        agents per hindsight-naming model call
  --phase-minutes PHASE_MINUTES
  --context-chars CONTEXT_CHARS
  --transcript-chars TRANSCRIPT_CHARS
  --codex-command CODEX_COMMAND
                        Codex executable (primarily for testing/wrappers)
  --claude-command CLAUDE_COMMAND
                        Claude executable (primarily for testing/wrappers)
  --muse-command MUSE_COMMAND
                        Muse executable (primarily for testing/wrappers)
  --backend-timeout SECONDS
                        stop one backend call (its whole process group) after
                        this many seconds and fail its batch, so a stalled
                        call cannot hold the run (default: 900.0); finished
                        batches stay cached and a rerun retries only the
                        failed ones
  --summary-start-date SUMMARY_START_DATE
                        first local date to summarize without truncating
                        archived data
  --summary-start-time SUMMARY_START_TIME
                        first RFC3339 instant to summarize, inclusive
  --summary-end-date SUMMARY_END_DATE
                        local date boundary where summarization stops,
                        exclusive
  --summary-end-time SUMMARY_END_TIME
                        RFC3339 instant where summarization stops, exclusive
  --summary-timezone SUMMARY_TIMEZONE
                        IANA timezone for summary date bounds (defaults to the
                        archived team timezone)
  --rollup-kind {hourly,daily,weekly,monthly,quarterly}
                        calendar summary level to generate; repeat as needed
                        (default: daily, weekly, monthly, quarterly)
  --budget-usd USD      spending cap for this run in US dollars; requires
                        --price. Before any model call the whole remaining
                        tree (phase summaries, agent names, overview, every
                        rollup) is estimated, and the run refuses to start,
                        spending nothing, when the estimate is over the cap.
                        If actual spend still reaches the cap, no new model
                        call starts, calls already running finish and are
                        cached, the run exits 3, and the team's
                        summary_data/summarize_state.json marks it partial;
                        rerun to resume (default: no cap)
  --price RATES         model prices in US dollars per million tokens, as inpu
                        t=N,output=N[,cached_input=N][,cache_write_input=N]; a
                        cache rate defaults to the input rate. Used to price
                        the plan and to enforce --budget-usd, e.g. --price inp
                        ut=2,output=10,cached_input=0.2,cache_write_input=2.5
                        (default: none; the plan then shows tokens only)
  --plan                print what the run would generate and its estimated
                        tokens and cost (with --price), then exit without any
                        model call; exits 3 when over --budget-usd
  --agent-scope {all,coordinator}
                        which of each team's agents to summarize: 'all' reads
                        the coordinator and every in-session child (subagents,
                        spawned threads); 'coordinator' reads only the root
                        session and its declared continuation sessions, writes
                        everything under
                        teams/<slug>/summary_scopes/coordinator/ (own caches,
                        rollups and Markdown, labelled coordinator-only) and
                        leaves summary_data/ and the website untouched
                        (default: all)
"##;

fn run_query(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut format = "json".to_string();
    let mut action: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let help_plain = arg == "-h"
            || (arg.len() > 2
                && arg.starts_with("--")
                && !arg.contains('=')
                && "--help".starts_with(arg.as_str()));
        if help_plain {
            match action.as_deref() {
                None => {
                    print!("{QUERY_HELP}");
                    return 0;
                }
                Some("show") => {
                    print!("{QUERY_SHOW_HELP}");
                    return 0;
                }
                Some("list") | Some("stats") | Some("prompts") | Some("messages")
                | Some("search") | Some("usage") => {
                    // These parsers validate their options in
                    // order; a `--help` after an invalid choice
                    // must not win over that error.
                    rest.push(arg.clone());
                    index += 1;
                    continue;
                }
                Some(other) => {
                    eprintln!(
                        "wrkviz: the Rust edition has not ported 'query {other}' yet; the Python edition remains the oracle for it"
                    );
                    return 2;
                }
            }
        }
        if action.is_some() {
            rest.push(arg.clone());
            index += 1;
            continue;
        }
        match named_value(args, &mut index, "--output") {
            Ok(Some(value)) => output = Some(value),
            Ok(None) => match named_value(args, &mut index, "--format") {
                Ok(Some(value)) => {
                    if !["json", "jsonl", "markdown", "text"].contains(&value.as_str()) {
                        return argparse_error(
                            QUERY_USAGE,
                            "wrkviz query",
                            &format!(
                                "argument --format: invalid choice: '{}' (choose from json, jsonl, markdown, text)",
                                value
                            ),
                        );
                    }
                    format = value;
                }
                Ok(None) => {
                    if arg.starts_with("--") {
                        return argparse_error(
                            QUERY_USAGE,
                            "wrkviz query",
                            &format!("unrecognized arguments: {arg}"),
                        );
                    }
                    if ![
                        "list", "show", "search", "prompts", "messages", "stats", "usage",
                    ]
                    .contains(&arg.as_str())
                    {
                        return argparse_error(
                            QUERY_USAGE,
                            "wrkviz query",
                            &format!(
                                "argument query_action: invalid choice: '{arg}' (choose from list, show, search, prompts, messages, stats, usage)"
                            ),
                        );
                    }
                    action = Some(arg.clone());
                }
                Err((_, message)) => return argparse_error(QUERY_USAGE, "wrkviz query", &message),
            },
            Err((_, message)) => return argparse_error(QUERY_USAGE, "wrkviz query", &message),
        }
        index += 1;
    }
    // The show parser runs before the query parser's
    // required-argument check: its own errors (a missing
    // reference, a refused explicit flag value) outrank a
    // missing --output, so always delegate.
    if action.as_deref() == Some("show") && output.is_none() {
        return run_query_show("", &format, &rest, true);
    }
    if action.as_deref() == Some("stats") && output.is_none() {
        // The stats parser runs before the query parser's
        // required-argument check: its own errors (an invalid
        // --kind choice, a refused explicit help value) and
        // its help outrank a missing --output.
        let early = rest.iter().any(|arg| {
            let head = arg.split_once('=').map_or(arg.as_str(), |(head, _)| head);
            head == "-h"
                || head == "--help"
                || (head.len() > 1 && head.starts_with("--") && "--help".starts_with(head))
                || (head.len() > 2 && head.starts_with("--") && "--kind".starts_with(head))
                || (head.len() > 1
                    && !head.starts_with("--")
                    && head.starts_with('-')
                    && head[1..].starts_with('h'))
        });
        if early {
            return run_query_stats("", &format, &rest, true);
        }
    }
    if action.as_deref() == Some("list") && output.is_none() {
        return run_query_list("", &format, &rest, true);
    }
    if action.as_deref() == Some("usage") && output.is_none() {
        return run_query_usage("", &format, &rest, true);
    }
    if action.as_deref() == Some("search") && output.is_none() {
        return run_query_search("", &format, &rest, true);
    }
    if matches!(action.as_deref(), Some("prompts") | Some("messages")) && output.is_none() {
        // The subcommand parser runs before the query parser's
        // required-argument check: its own errors and help
        // outrank a missing --output, so always delegate.
        let action = action.clone().unwrap_or_default();
        return run_query_transcript(&action, "", &format, &rest, true);
    }
    let mut missing: Vec<&str> = Vec::new();
    if output.is_none() {
        missing.push("--output");
    }
    if action.is_none() {
        missing.push("query_action");
    }
    if !missing.is_empty() {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    let output = output.unwrap_or_default();
    match action.as_deref() {
        Some("list") => run_query_list(&output, &format, &rest, false),
        Some("show") => run_query_show(&output, &format, &rest, false),
        Some("stats") => run_query_stats(&output, &format, &rest, false),
        Some("usage") => run_query_usage(&output, &format, &rest, false),
        Some(action @ ("prompts" | "messages")) => {
            run_query_transcript(action, &output, &format, &rest, false)
        }
        Some("search") => run_query_search(&output, &format, &rest, false),
        Some(other) => {
            eprintln!(
                "wrkviz: the Rust edition has not ported 'query {other}' yet; the Python edition remains the oracle for it"
            );
            2
        }
        None => 2,
    }
}

fn run_query_show(output: &str, format: &str, args: &[String], output_missing: bool) -> u8 {
    let mut reference: Option<String> = None;
    let mut transcript = false;
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    for arg in args {
        if !after_separator {
            if arg == "--" {
                after_separator = true;
                continue;
            }
            if let Some(long) = arg.strip_prefix("--") {
                // argparse long options: an exact name or an
                // unambiguous abbreviation, with an optional
                // `=value` a flag option refuses by name.
                let (name, value) = match long.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (long, None),
                };
                let spelled = format!("--{name}");
                if "--help".starts_with(spelled.as_str()) && name.len() > 1 {
                    if let Some(value) = value {
                        return argparse_error(
                            QUERY_SHOW_USAGE,
                            "wrkviz query show",
                            &format!("argument -h/--help: ignored explicit argument '{value}'"),
                        );
                    }
                    print!("{QUERY_SHOW_HELP}");
                    return 0;
                }
                if "--transcript".starts_with(spelled.as_str()) && name.len() > 1 {
                    if let Some(value) = value {
                        return argparse_error(
                            QUERY_SHOW_USAGE,
                            "wrkviz query show",
                            &format!("argument --transcript: ignored explicit argument '{value}'"),
                        );
                    }
                    transcript = true;
                    continue;
                }
                extras.push(arg.clone());
                continue;
            }
            if arg.len() > 1 && arg.starts_with('-') {
                if arg[1..].starts_with('h') {
                    print!("{QUERY_SHOW_HELP}");
                    return 0;
                }
                extras.push(arg.clone());
                continue;
            }
        }
        if reference.is_none() {
            reference = Some(arg.clone());
        } else {
            extras.push(arg.clone());
        }
    }
    let Some(reference) = reference else {
        return argparse_error(
            QUERY_SHOW_USAGE,
            "wrkviz query show",
            "the following arguments are required: reference",
        );
    };
    if output_missing {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            "the following arguments are required: --output",
        );
    }
    if !extras.is_empty() {
        // Once a subcommand parser is chosen, unknown
        // arguments are reported by the root parser with
        // the top-level usage (argparse's spelling here).
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    let timeline = match crate::query::Timeline::open(&cli_path(output)) {
        Ok(timeline) => timeline,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    match timeline.show_record(&reference, transcript) {
        Ok(item) => {
            match crate::query::format_query(&format!("show {reference}"), &[item], format) {
                Ok(text) => {
                    print!("{text}");
                    0
                }
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    2
                }
            }
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_query_transcript(
    action: &str,
    output: &str,
    format: &str,
    args: &[String],
    output_missing: bool,
) -> u8 {
    let (usage, help) = if action == "prompts" {
        (QUERY_PROMPTS_USAGE, QUERY_PROMPTS_HELP)
    } else {
        (QUERY_MESSAGES_USAGE, QUERY_MESSAGES_HELP)
    };
    let prog = format!("wrkviz query {action}");
    let mut range_raw: Option<String> = None;
    let mut which = "human".to_string();
    let mut limit: Option<i64> = None;
    let mut tail: Option<i64> = None;
    let mut verify = false;
    let mut filters = crate::query::Filters {
        teams: Vec::new(),
        start_time: None,
        end_time: None,
        kinds: Vec::new(),
        agent: None,
    };
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            after_separator = true;
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        {
            let (head, explicit) = match arg.split_once('=') {
                Some((head, value)) => (head, Some(value)),
                None => (arg.as_str(), None),
            };
            let long_help = head.len() > 1 && head.starts_with("--") && "--help".starts_with(head);
            let short_help = !head.starts_with("--")
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].starts_with('h');
            if long_help || short_help {
                if let Some(value) = explicit {
                    return argparse_error(
                        usage,
                        &prog,
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{help}");
                return 0;
            }
            if head.len() > 1 && head.starts_with("--") && "--verify".starts_with(head) {
                if let Some(value) = explicit {
                    return argparse_error(
                        usage,
                        &prog,
                        &format!("argument --verify: ignored explicit argument '{value}'"),
                    );
                }
                verify = true;
                index += 1;
                continue;
            }
        }
        let mut handled = true;
        for (name, target) in [
            ("--range", 0),
            ("--which", 1),
            ("--limit", 2),
            ("--tail", 3),
            ("--team", 4),
            ("--start-time", 5),
            ("--end-time", 6),
        ] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    match target {
                        0 => range_raw = Some(value),
                        1 => {
                            if !["human", "bot", "all"].contains(&value.as_str()) {
                                return argparse_error(
                                    usage,
                                    &prog,
                                    &format!(
                                        "argument --which: invalid choice: '{value}' (choose from human, bot, all)"
                                    ),
                                );
                            }
                            which = value;
                        }
                        2 | 3 => {
                            // Python ints are unbounded: a huge
                            // integer is a value, clamped here;
                            // anything else is argparse's error.
                            let int_shaped = {
                                let digits = value.strip_prefix('-').unwrap_or(&value);
                                !digits.is_empty()
                                    && digits.bytes().all(|byte| byte.is_ascii_digit())
                            };
                            let parsed = match value.parse::<i64>() {
                                Ok(parsed) => parsed,
                                Err(_) if int_shaped && value.starts_with('-') => i64::MIN + 1,
                                Err(_) if int_shaped => i64::MAX,
                                Err(_) => {
                                    return argparse_error(
                                        usage,
                                        &prog,
                                        &format!("argument {name}: invalid int value: '{value}'"),
                                    );
                                }
                            };
                            if target == 2 {
                                limit = Some(parsed);
                            } else {
                                tail = Some(parsed);
                            }
                        }
                        4 => filters.teams.push(value),
                        5 => filters.start_time = Some(value),
                        _ => filters.end_time = Some(value),
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => return argparse_error(usage, &prog, &message),
            }
        }
        if !is_option_token(
            arg,
            &[
                "--range",
                "--which",
                "--limit",
                "--tail",
                "--verify",
                "--team",
                "--start-time",
                "--end-time",
            ],
        ) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    if extras.iter().any(|arg| arg != "--") {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    if output_missing {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            "the following arguments are required: --output",
        );
    }
    let root = cli_path(output);
    let transcripts = match crate::query::TranscriptQuery::open(&root) {
        Ok(transcripts) => transcripts,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    if verify {
        if let Err(error) = transcripts.verify_all() {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    let ordinal_range = match &range_raw {
        None => None,
        Some(raw) => match crate::query::parse_ordinal_range(raw) {
            Ok(range) => Some(range),
            Err(error) => {
                eprintln!("wrkviz: {error}");
                return 2;
            }
        },
    };
    if let Err(error) = crate::query::check_window(&filters) {
        eprintln!("wrkviz: {error}");
        return 2;
    }
    let items = if action == "prompts" {
        transcripts.list_prompts(&filters, ordinal_range, &which, limit, tail)
    } else {
        transcripts.list_messages(&filters, ordinal_range, &which, limit, tail, verify)
    };
    match items {
        Ok(items) => match crate::query::format_query(action, &items, format) {
            Ok(text) => {
                print!("{text}");
                0
            }
            Err(error) => {
                eprintln!("wrkviz: {error}");
                2
            }
        },
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

/// CPython `int()` grammar for `--offset`/`--limit`: optional
/// surrounding whitespace and sign, digits with single
/// underscores between them. Returns the clamped value and
/// the canonical spelling (Python ints are unbounded).
fn parse_py_int(value: &str) -> Option<(i64, String)> {
    let trimmed = value.trim_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}']);
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let cleaned: String = digits.chars().filter(|ch| *ch != '_').collect();
    let magnitude = cleaned.trim_start_matches('0');
    let magnitude = if magnitude.is_empty() { "0" } else { magnitude };
    let canonical = if negative && magnitude != "0" {
        format!("-{magnitude}")
    } else {
        magnitude.to_string()
    };
    let clamped =
        canonical
            .parse::<i64>()
            .unwrap_or(if negative { i64::MIN + 1 } else { i64::MAX });
    Some((clamped, canonical))
}

fn looks_like_negative_number(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    if rest.starts_with('-') {
        return false;
    }
    let (whole, fraction) = match rest.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (rest, None),
    };
    match fraction {
        None => !whole.is_empty() && whole.bytes().all(|byte| byte.is_ascii_digit()),
        Some(fraction) => {
            (whole.is_empty() || whole.bytes().all(|byte| byte.is_ascii_digit()))
                && !fraction.is_empty()
                && fraction.bytes().all(|byte| byte.is_ascii_digit())
        }
    }
}

fn run_query_search(output: &str, format: &str, args: &[String], output_missing: bool) -> u8 {
    let prog = "wrkviz query search";
    let mut text: Option<String> = None;
    let mut corpus: Option<String> = None;
    let mut scope: Option<String> = None;
    let mut match_mode: Option<String> = None;
    let mut sort: Option<String> = None;
    let mut prompt_author: Option<String> = None;
    let mut linkage: Option<String> = None;
    let mut roles: Vec<String> = Vec::new();
    let mut case_sensitive = false;
    let mut offset: Option<i64> = None;
    let mut offset_display: Option<String> = None;
    let mut limit: i64 = 50;
    let mut filters = crate::query::Filters {
        teams: Vec::new(),
        start_time: None,
        end_time: None,
        kinds: Vec::new(),
        agent: None,
    };
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    let choice = |name: &str, value: &str, choices: &[&str], rendered: &str| -> Option<u8> {
        if choices.contains(&value) {
            return None;
        }
        Some(argparse_error(
            QUERY_SEARCH_USAGE,
            prog,
            &format!("argument {name}: invalid choice: '{value}' (choose from {rendered})"),
        ))
    };
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            if text.is_none() {
                text = Some(arg.clone());
            } else {
                extras.push(arg.clone());
            }
            index += 1;
            continue;
        }
        if arg == "--" {
            after_separator = true;
            index += 1;
            continue;
        }
        {
            let (head, explicit) = match arg.split_once('=') {
                Some((head, value)) => (head, Some(value)),
                None => (arg.as_str(), None),
            };
            let long_help = head.len() > 1 && head.starts_with("--") && "--help".starts_with(head);
            let short_help = !head.starts_with("--")
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].starts_with('h');
            if long_help || short_help {
                if let Some(value) = explicit {
                    return argparse_error(
                        QUERY_SEARCH_USAGE,
                        prog,
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{QUERY_SEARCH_HELP}");
                return 0;
            }
            if head.len() > 1 && head.starts_with("--") && "--case-sensitive".starts_with(head) {
                if let Some(value) = explicit {
                    return argparse_error(
                        QUERY_SEARCH_USAGE,
                        prog,
                        &format!("argument --case-sensitive: ignored explicit argument '{value}'"),
                    );
                }
                case_sensitive = true;
                index += 1;
                continue;
            }
        }
        let mut handled = true;
        for (name, target) in [
            ("--in", 0),
            ("--scope", 1),
            ("--match", 2),
            ("--sort", 3),
            ("--prompt-author", 4),
            ("--linkage", 5),
            ("--role", 6),
            ("--offset", 7),
            ("--limit", 8),
            ("--team", 9),
            ("--start-time", 10),
            ("--end-time", 11),
            ("--kind", 12),
            ("--agent", 13),
        ] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    match target {
                        0 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["owner-prompts", "agent-responses", "all-transcript"],
                                "owner-prompts, agent-responses, all-transcript",
                            ) {
                                return code;
                            }
                            corpus = Some(value);
                        }
                        1 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["summaries", "transcripts", "all"],
                                "summaries, transcripts, all",
                            ) {
                                return code;
                            }
                            scope = Some(value);
                        }
                        2 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["smart", "phrase", "literal"],
                                "smart, phrase, literal",
                            ) {
                                return code;
                            }
                            match_mode = Some(value);
                        }
                        3 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["relevance", "newest", "oldest"],
                                "relevance, newest, oldest",
                            ) {
                                return code;
                            }
                            sort = Some(value);
                        }
                        4 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["any", "owner", "agent", "unclassified"],
                                "any, owner, agent, unclassified",
                            ) {
                                return code;
                            }
                            prompt_author = Some(value);
                        }
                        5 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["any", "linked", "unlinked"],
                                "any, linked, unlinked",
                            ) {
                                return code;
                            }
                            linkage = Some(value);
                        }
                        6 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &[
                                    "user",
                                    "assistant",
                                    "agent",
                                    "system",
                                    "external",
                                    "goal",
                                    "tool",
                                    "event",
                                ],
                                "user, assistant, agent, system, external, goal, tool, event",
                            ) {
                                return code;
                            }
                            roles.push(value);
                        }
                        7 | 8 => {
                            let Some((parsed, canonical)) = parse_py_int(&value) else {
                                return argparse_error(
                                    QUERY_SEARCH_USAGE,
                                    prog,
                                    &format!("argument {name}: invalid int value: '{value}'"),
                                );
                            };
                            if target == 7 {
                                offset = Some(parsed);
                                offset_display = Some(canonical);
                            } else {
                                limit = parsed;
                            }
                        }
                        9 => filters.teams.push(value),
                        10 => filters.start_time = Some(value),
                        11 => filters.end_time = Some(value),
                        12 => {
                            if let Some(code) = choice(
                                name,
                                &value,
                                &["hourly", "daily", "weekly", "monthly", "quarterly"],
                                "hourly, daily, weekly, monthly, quarterly",
                            ) {
                                return code;
                            }
                            filters.kinds.push(value);
                        }
                        _ => filters.agent = Some(value),
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => return argparse_error(QUERY_SEARCH_USAGE, prog, &message),
            }
        }
        if !is_option_token(
            arg,
            &[
                "--in",
                "--scope",
                "--match",
                "--sort",
                "--prompt-author",
                "--linkage",
                "--role",
                "--case-sensitive",
                "--offset",
                "--limit",
                "--team",
                "--start-time",
                "--end-time",
                "--kind",
                "--agent",
            ],
        ) {
            handled = false;
        }
        if !handled {
            if text.is_none()
                && (!arg.starts_with('-') || arg == "-" || looks_like_negative_number(arg))
            {
                text = Some(arg.clone());
            } else {
                extras.push(arg.clone());
            }
        }
        index += 1;
    }
    let Some(needle) = text else {
        return argparse_error(
            QUERY_SEARCH_USAGE,
            prog,
            "the following arguments are required: text",
        );
    };
    if output_missing {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            "the following arguments are required: --output",
        );
    }
    if extras.iter().any(|arg| arg != "--") {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    let timeline = match crate::query::Timeline::open(&cli_path(output)) {
        Ok(timeline) => timeline,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    let command = format!("search {needle}");
    if let Some(corpus) = &corpus {
        if scope.is_some() {
            eprintln!("wrkviz: --in and --scope cannot be combined");
            return 2;
        }
        if let Err(error) = crate::query::check_window(&filters) {
            eprintln!("wrkviz: {error}");
            return 2;
        }
        return match timeline.search_v2(
            &needle,
            corpus,
            &filters,
            case_sensitive,
            match_mode.as_deref().unwrap_or("smart"),
            sort.as_deref().unwrap_or("relevance"),
            prompt_author.as_deref().unwrap_or("any"),
            linkage.as_deref().unwrap_or("any"),
            &roles,
            offset.unwrap_or(0),
            limit,
        ) {
            Ok(mut results) => {
                if let Some(display) = &offset_display {
                    results.offset_display = display.clone();
                }
                match crate::query::format_search_results(&results, &command, format) {
                    Ok(text) => {
                        print!("{text}");
                        0
                    }
                    Err(error) => {
                        eprintln!("wrkviz: {error}");
                        2
                    }
                }
            }
            Err(error) => {
                eprintln!("wrkviz: {error}");
                2
            }
        };
    }
    if match_mode.is_some()
        || sort.is_some()
        || prompt_author.is_some()
        || linkage.is_some()
        || offset.is_some()
        || !roles.is_empty()
    {
        eprintln!("wrkviz: search-v2 options require --in");
        return 2;
    }
    if let Err(error) = crate::query::check_window(&filters) {
        eprintln!("wrkviz: {error}");
        return 2;
    }
    match timeline.search(
        &needle,
        scope.as_deref().unwrap_or("summaries"),
        &filters,
        case_sensitive,
        limit,
    ) {
        Ok(items) => match crate::query::format_query(&command, &items, format) {
            Ok(text) => {
                print!("{text}");
                0
            }
            Err(error) => {
                eprintln!("wrkviz: {error}");
                2
            }
        },
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_query_stats(output: &str, format: &str, args: &[String], output_missing: bool) -> u8 {
    let mut filters = crate::query::Filters {
        teams: Vec::new(),
        start_time: None,
        end_time: None,
        kinds: Vec::new(),
        agent: None,
    };
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            after_separator = true;
            // argparse names the separator itself among the
            // unrecognized arguments when anything follows it.
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        // Help, in its plain and short-cluster spellings,
        // fires when argparse reaches it -- after the options
        // before it have been validated, before the rest.
        {
            let (head, explicit) = match arg.split_once('=') {
                Some((head, value)) => (head, Some(value)),
                None => (arg.as_str(), None),
            };
            let long_help = head.len() > 1 && head.starts_with("--") && "--help".starts_with(head);
            let short_help = !head.starts_with("--")
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].starts_with('h');
            if long_help || short_help {
                if let Some(value) = explicit {
                    return argparse_error(
                        QUERY_STATS_USAGE,
                        "wrkviz query stats",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{QUERY_STATS_HELP}");
                return 0;
            }
        }
        let mut handled = true;
        for (name, target) in [
            ("--team", 0),
            ("--start-time", 1),
            ("--end-time", 2),
            ("--kind", 3),
        ] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    match target {
                        0 => filters.teams.push(value),
                        1 => filters.start_time = Some(value),
                        2 => filters.end_time = Some(value),
                        _ => {
                            if !["hourly", "daily", "weekly", "monthly", "quarterly"]
                                .contains(&value.as_str())
                            {
                                return argparse_error(
                                    QUERY_STATS_USAGE,
                                    "wrkviz query stats",
                                    &format!(
                                        "argument --kind: invalid choice: '{value}' (choose from hourly, daily, weekly, monthly, quarterly)"
                                    ),
                                );
                            }
                            filters.kinds.push(value);
                        }
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(QUERY_STATS_USAGE, "wrkviz query stats", &message)
                }
            }
        }
        if !is_option_token(arg, &["--team", "--start-time", "--end-time", "--kind"]) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    if extras.iter().any(|arg| arg != "--") {
        // Once a subcommand parser is chosen, unknown
        // arguments are reported by the root parser with
        // the top-level usage (argparse's spelling here).
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    if output_missing {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            "the following arguments are required: --output",
        );
    }
    let root = cli_path(output);
    match crate::query::archive_stats(&root, &filters) {
        Ok(stats) => match crate::query::format_stats(&stats, format) {
            Ok(text) => {
                print!("{text}");
                0
            }
            Err(error) => {
                eprintln!("wrkviz: {error}");
                2
            }
        },
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_query_usage(output: &str, format: &str, args: &[String], output_missing: bool) -> u8 {
    let mut teams: Vec<String> = Vec::new();
    let mut by = "team,model".to_string();
    let mut since: Option<String> = None;
    let mut until: Option<String> = None;
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            after_separator = true;
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        {
            let (head, explicit) = match arg.split_once('=') {
                Some((head, value)) => (head, Some(value)),
                None => (arg.as_str(), None),
            };
            let long_help = head.len() > 1 && head.starts_with("--") && "--help".starts_with(head);
            let short_help = !head.starts_with("--")
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].starts_with('h');
            if long_help || short_help {
                if let Some(value) = explicit {
                    return argparse_error(
                        QUERY_USAGE_USAGE,
                        "wrkviz query usage",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{QUERY_USAGE_HELP}");
                return 0;
            }
        }
        let mut handled = true;
        for (name, target) in [("--team", 0), ("--by", 1), ("--since", 2), ("--until", 3)] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    match target {
                        0 => teams.push(value),
                        1 => by = value,
                        2 => since = Some(value),
                        _ => until = Some(value),
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(QUERY_USAGE_USAGE, "wrkviz query usage", &message)
                }
            }
        }
        if !is_option_token(arg, &["--team", "--by", "--since", "--until"]) {
            handled = false;
        }
        if !handled {
            extras.push(arg.clone());
        }
        index += 1;
    }
    // Argparse order: required --output before unrecognized arguments
    // (missing-value and help errors in the parse loop above still win).
    if output_missing {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            "the following arguments are required: --output",
        );
    }
    if extras.iter().any(|arg| arg != "--") {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    let parse_day = |value: &Option<String>, flag: &str| -> Result<Option<chrono::NaiveDate>, u8> {
        // Exactly YYYY-MM-DD (length 10, ASCII digits and dashes), matching the
        // Python edition's strict spelling; chrono alone accepts short fields.
        let strict = |text: &str| -> bool {
            text.len() == 10
                && text.as_bytes().iter().enumerate().all(|(index, byte)| {
                    if index == 4 || index == 7 {
                        *byte == b'-'
                    } else {
                        byte.is_ascii_digit()
                    }
                })
        };
        match value {
            None => Ok(None),
            Some(text) if strict(text) && !text.starts_with("0000-") => {
                chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                    .map(Some)
                    .map_err(|_| {
                        eprintln!("wrkviz: {flag} must be a YYYY-MM-DD date");
                        2
                    })
            }
            Some(_) => {
                eprintln!("wrkviz: {flag} must be a YYYY-MM-DD date");
                Err(2)
            }
        }
    };
    // Python evaluates parse_by before the dates.
    let by_fields = match crate::usage_query::parse_by(&by) {
        Ok(fields) => fields,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    let since_day = match parse_day(&since, "--since") {
        Ok(day) => day,
        Err(code) => return code,
    };
    let until_day = match parse_day(&until, "--until") {
        Ok(day) => day,
        Err(code) => return code,
    };
    let root = cli_path(output);
    match crate::usage_query::archive_usage(&root, &teams, &by_fields, since_day, until_day) {
        Ok(report) => match crate::usage_query::format_usage(&report, format) {
            Ok(text) => {
                print!("{text}");
                0
            }
            Err(error) => {
                eprintln!("wrkviz: {error}");
                2
            }
        },
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_query_list(output: &str, format: &str, args: &[String], output_missing: bool) -> u8 {
    let mut resource: Option<String> = None;
    let mut filters = crate::query::Filters {
        teams: Vec::new(),
        start_time: None,
        end_time: None,
        kinds: Vec::new(),
        agent: None,
    };
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            if resource.is_none() {
                if !["teams", "agents", "phases", "rollups"].contains(&arg.as_str()) {
                    return argparse_error(
                        QUERY_LIST_USAGE,
                        "wrkviz query list",
                        &format!(
                            "argument resource: invalid choice: '{arg}' (choose from teams, agents, phases, rollups)"
                        ),
                    );
                }
                resource = Some(arg.clone());
            } else {
                extras.push(arg.clone());
            }
            index += 1;
            continue;
        }
        if arg == "--" {
            after_separator = true;
            index += 1;
            continue;
        }
        {
            let (head, explicit) = match arg.split_once('=') {
                Some((head, value)) => (head, Some(value)),
                None => (arg.as_str(), None),
            };
            let long_help = head.len() > 1 && head.starts_with("--") && "--help".starts_with(head);
            let short_help = !head.starts_with("--")
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].starts_with('h');
            if long_help || short_help {
                if let Some(value) = explicit {
                    return argparse_error(
                        QUERY_LIST_USAGE,
                        "wrkviz query list",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{QUERY_LIST_HELP}");
                return 0;
            }
        }
        let mut handled = true;
        for (name, target) in [
            ("--team", 0),
            ("--start-time", 1),
            ("--end-time", 2),
            ("--kind", 3),
            ("--agent", 4),
        ] {
            match named_value(args, &mut index, name) {
                Ok(Some(value)) => {
                    match target {
                        0 => filters.teams.push(value),
                        1 => filters.start_time = Some(value),
                        2 => filters.end_time = Some(value),
                        3 => {
                            if !["hourly", "daily", "weekly", "monthly", "quarterly"]
                                .contains(&value.as_str())
                            {
                                return argparse_error(
                                    QUERY_LIST_USAGE,
                                    "wrkviz query list",
                                    &format!(
                                        "argument --kind: invalid choice: '{value}' (choose from hourly, daily, weekly, monthly, quarterly)"
                                    ),
                                );
                            }
                            filters.kinds.push(value);
                        }
                        _ => filters.agent = Some(value),
                    }
                    break;
                }
                Ok(None) => {}
                Err((_, message)) => {
                    return argparse_error(QUERY_LIST_USAGE, "wrkviz query list", &message)
                }
            }
            let _ = target;
        }
        if !is_option_token(
            arg,
            &["--team", "--start-time", "--end-time", "--kind", "--agent"],
        ) {
            handled = false;
        }
        if !handled {
            let positional = !arg.starts_with('-') || arg == "-" || looks_like_negative_number(arg);
            if !positional || resource.is_some() {
                extras.push(arg.clone());
            } else if !["teams", "agents", "phases", "rollups"].contains(&arg.as_str()) {
                return argparse_error(
                    QUERY_LIST_USAGE,
                    "wrkviz query list",
                    &format!(
                        "argument resource: invalid choice: '{arg}' (choose from teams, agents, phases, rollups)"
                    ),
                );
            } else {
                resource = Some(arg.clone());
            }
        }
        index += 1;
    }
    let Some(resource) = resource else {
        return argparse_error(
            QUERY_LIST_USAGE,
            "wrkviz query list",
            "the following arguments are required: resource",
        );
    };
    if output_missing {
        return argparse_error(
            QUERY_USAGE,
            "wrkviz query",
            "the following arguments are required: --output",
        );
    }
    if !extras.is_empty() {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    let timeline = match crate::query::Timeline::open(&cli_path(output)) {
        Ok(timeline) => timeline,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    match timeline.list_records(&resource, &filters) {
        Ok(items) => {
            match crate::query::format_query(&format!("list {resource}"), &items, format) {
                Ok(text) => {
                    print!("{text}");
                    0
                }
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    2
                }
            }
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_inspect(args: &[String]) -> u8 {
    let mut output: Option<String> = None;
    let mut extras: Vec<String> = Vec::new();
    let mut after_separator = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            after_separator = true;
            extras.push(arg.clone());
            index += 1;
            continue;
        }
        {
            let (head, explicit) = match arg.split_once('=') {
                Some((head, value)) => (head, Some(value)),
                None => (arg.as_str(), None),
            };
            let long_help = head.len() > 1 && head.starts_with("--") && "--help".starts_with(head);
            let short_help = !head.starts_with("--")
                && head.len() > 1
                && head.starts_with('-')
                && head[1..].starts_with('h');
            if long_help || short_help {
                if let Some(value) = explicit {
                    return argparse_error(
                        INSPECT_USAGE,
                        "wrkviz inspect",
                        &format!("argument -h/--help: ignored explicit argument '{value}'"),
                    );
                }
                print!("{INSPECT_HELP}");
                return 0;
            }
        }
        match named_value(args, &mut index, "--output") {
            Ok(Some(value)) => output = Some(value),
            Ok(None) => {
                if !is_option_token(arg, &["--output"]) {
                    extras.push(arg.clone());
                }
            }
            Err((_, message)) => return argparse_error(INSPECT_USAGE, "wrkviz inspect", &message),
        }
        index += 1;
    }
    let Some(output) = output else {
        return argparse_error(
            INSPECT_USAGE,
            "wrkviz inspect",
            "the following arguments are required: --output",
        );
    };
    if !extras.is_empty() {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    match inspect(&cli_path(&output)) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

const SUMMARIZE_USAGE: &str = "usage: wrkviz summarize [-h] --output OUTPUT --team TEAM\n                        [--backend {muse,codex,claude,heuristic}]\n                        [--model MODEL] [--rollup-model ROLLUP_MODEL]\n                        [--reasoning-effort REASONING_EFFORT]\n                        [--service-tier SERVICE_TIER]\n                        [--summary-workers SUMMARY_WORKERS]\n                        [--summary-batch-size SUMMARY_BATCH_SIZE]\n                        [--name-batch-size NAME_BATCH_SIZE]\n                        [--phase-minutes PHASE_MINUTES]\n                        [--context-chars CONTEXT_CHARS]\n                        [--transcript-chars TRANSCRIPT_CHARS]\n                        [--codex-command CODEX_COMMAND]\n                        [--claude-command CLAUDE_COMMAND]\n                        [--muse-command MUSE_COMMAND]\n                        [--backend-timeout SECONDS]\n                        [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]\n                        [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]\n                        [--summary-timezone SUMMARY_TIMEZONE]\n                        [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]\n                        [--budget-usd USD] [--price RATES] [--plan]\n                        [--agent-scope {all,coordinator}]";

const SUMMARIZE_PROJECT_USAGE: &str = "usage: wrkviz summarize-project [-h] --output OUTPUT --name NAME --team TEAM\n                                --week WEEK [--agent-scope {all,coordinator}]\n                                [--timezone TIMEZONE]\n                                [--backend {muse,codex,claude,heuristic}]\n                                [--model MODEL] [--rollup-model ROLLUP_MODEL]\n                                [--reasoning-effort REASONING_EFFORT]\n                                [--service-tier SERVICE_TIER]\n                                [--codex-command CODEX_COMMAND]\n                                [--claude-command CLAUDE_COMMAND]\n                                [--muse-command MUSE_COMMAND]\n                                [--backend-timeout SECONDS] [--plan]";

/// Verbatim `wrkviz summarize-project --help` text.
pub const SUMMARIZE_PROJECT_HELP: &str = r##"usage: wrkviz summarize-project [-h] --output OUTPUT --name NAME --team TEAM
                                --week WEEK [--agent-scope {all,coordinator}]
                                [--timezone TIMEZONE]
                                [--backend {muse,codex,claude,heuristic}]
                                [--model MODEL] [--rollup-model ROLLUP_MODEL]
                                [--reasoning-effort REASONING_EFFORT]
                                [--service-tier SERVICE_TIER]
                                [--codex-command CODEX_COMMAND]
                                [--claude-command CLAUDE_COMMAND]
                                [--muse-command MUSE_COMMAND]
                                [--backend-timeout SECONDS] [--plan]

Write one project weekly (technical and plain-language) from the named teams' own weekly technical rollups, through the same weekly prompt. Nothing else is read, so it adds no evidence of its own; a named team without a weekly rollup for the week is refused by name. Run `summarize --rollup-kind weekly` for each team first. Output goes under summary_scopes/<scope>/project/<name>/.

options:
  -h, --help            show this help message and exit
  --output OUTPUT       archive directory holding the team rollups
  --name NAME           slug for this project rollup, for example example-
                        project
  --team TEAM           team whose weekly technical rollup is an input; repeat
                        for each team
  --week WEEK           ISO week key of the rollups to combine, e.g. 2026-W45
  --agent-scope {all,coordinator}
                        which team rollups to read: 'all' reads
                        teams/<slug>/summary_data/, 'coordinator' reads
                        teams/<slug>/summary_scopes/coordinator/ (default:
                        all)
  --timezone TIMEZONE   IANA timezone for times in the Markdown (default: UTC)
  --backend {muse,codex,claude,heuristic}
                        summary backend, as for summarize (default: muse)
  --model MODEL         backend model; with --rollup-model unset it selects
                        the rollup model as in summarize
  --rollup-model ROLLUP_MODEL
                        model that writes the project weekly (default: as for
                        summarize's calendar rollups; muse without --model
                        uses 'watermelon-full-preview')
  --reasoning-effort REASONING_EFFORT
                        backend reasoning effort, recorded in cache provenance
                        (default: medium)
  --service-tier SERVICE_TIER
                        Codex service tier, as for summarize
  --codex-command CODEX_COMMAND
                        Codex executable (primarily for testing)
  --claude-command CLAUDE_COMMAND
                        Claude executable (primarily for testing)
  --muse-command MUSE_COMMAND
                        Muse executable (primarily for testing)
  --backend-timeout SECONDS
                        stop one backend call after this many seconds
                        (default: 900.0)
  --plan                list the inputs and whether the weekly is cached, then
                        exit without a model call

example:
  wrkviz summarize-project --output ./archive --name example-project \
    --team team-a --team team-b --week 2026-W45 --agent-scope coordinator \
    --timezone America/New_York
"##;

/// Verbatim `wrkviz build --help` text.
pub const BUILD_HELP: &str = r##"usage: wrkviz build [-h] --output OUTPUT --team TEAM
                    [--phase-minutes PHASE_MINUTES]

regenerate Markdown/site from cached data; zero tokens

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --phase-minutes PHASE_MINUTES
"##;

const BUILD_USAGE: &str = "usage: wrkviz build [-h] --output OUTPUT --team TEAM\n                    [--phase-minutes PHASE_MINUTES]";

/// Verbatim `wrkviz export --help` text.
pub const EXPORT_HELP: &str = r##"usage: wrkviz export [-h] --archive ARCHIVE --output OUTPUT --team TEAM
                     [--phase-minutes PHASE_MINUTES]
                     [--start-date START_DATE | --start-time START_TIME]
                     [--end-date END_DATE | --end-time END_TIME]
                     [--timezone TIMEZONE]
                     [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]

build a zero-token website slice in a separate directory

options:
  -h, --help            show this help message and exit
  --archive ARCHIVE     durable source archive
  --output OUTPUT       website export directory
  --team TEAM           team slug to export; repeat to align multiple teams in
                        one site
  --phase-minutes PHASE_MINUTES
  --start-date START_DATE
                        first local date to export
  --start-time START_TIME
                        first RFC3339 instant to export
  --end-date END_DATE   exclusive local date boundary
  --end-time END_TIME   exclusive RFC3339 instant
  --timezone TIMEZONE   IANA timezone for date bounds (defaults to the
                        archived team timezone)
  --rollup-kind {hourly,daily,weekly,monthly,quarterly}
                        calendar summary level to include; repeat as needed
"##;

const EXPORT_USAGE: &str = "usage: wrkviz export [-h] --archive ARCHIVE --output OUTPUT --team TEAM\n                     [--phase-minutes PHASE_MINUTES]\n                     [--start-date START_DATE | --start-time START_TIME]\n                     [--end-date END_DATE | --end-time END_TIME]\n                     [--timezone TIMEZONE]\n                     [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]";

/// Verbatim `wrkviz gc --help` text.
pub const GC_HELP: &str = r##"usage: wrkviz gc [-h] --output OUTPUT [--delete] [--empty-trash]
                 [--format {text,json}]

classify every file in a built archive as live, reclaimable or held, and print
the bytes for each category. Reclaims nothing unless --delete is given, and
even then moves files into .wrkviz-trash/ rather than unlinking them, so a
mistake costs a copy back instead of an eight-hour rebuild. Emptying that
trash is a separate --empty-trash pass. Nothing is ever reclaimed on the
strength of 'the last build did not write it': a file goes only when a named
superseding artifact is present and complete, or when a manifest authoritative
over its directory disowns it

options:
  -h, --help            show this help message and exit
  --output OUTPUT       built archive directory
  --delete              move every reclaimable file into the archive's trash
                        directory
  --empty-trash         permanently delete the trash directory; this is the
                        irreversible pass
  --format {text,json}  report format (default: text)
"##;

const GC_USAGE: &str = "usage: wrkviz gc [-h] --output OUTPUT [--delete] [--empty-trash]\n                 [--format {text,json}]";

/// Verbatim `wrkviz migrate-build-state --help` text.
pub const MIGRATE_SNAPSHOTS_HELP: &str =
    "usage: wrkviz migrate-snapshots [-h] --output OUTPUT [--snapshot-root DIR]
                                [--move] [--copy] [--format {text,json}]

relocate teams/<slug>/source_snapshots/ into a store outside --output. The
snapshots are ingest input, not published output: they are typically two
thirds of an archive's bytes, they are reachable over HTTP from `make serve`,
and the tool has always gitignored them. Nothing moves unless --move is given;
without it this prints what would move, from where, to where, and what it
refuses to touch. The move is a rename when the store is on the same
filesystem, which it is by default, and the archive records the new layout
before the first byte moves so that an interrupted run is resumable rather
than ambiguous

options:
  -h, --help            show this help message and exit
  --output OUTPUT       built or ingested archive directory
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --move                actually relocate the snapshots; without this the
                        command only reports
  --copy                permit a copy-verify-delete when the store is on a
                        different filesystem; unlike a rename this is
                        interruptible and the bytes exist twice while it runs
  --format {text,json}  report format (default: text)
";

const MIGRATE_BUILD_STATE_HELP: &str = r##"usage: wrkviz migrate-build-state [-h] --output OUTPUT [--build-root DIR]
                                  [--move]

Relocate teams/*/raw and teams/*/payloads to a sibling store, so the archive
holds only what a consumer of it opens. That state is what ingestion computes
from the vendor snapshots -- the normalized team, the artifact catalogue, the
provenance manifests -- and no browser or CLI reads any of it: on the measured
archive it was 717 MiB of 1.5 GiB, shipped to every machine that served the
site. It is relocated rather than deleted because it is what makes the next
ingest incremental. Nothing moves unless --move is given; without it this
prints what would move, from where, and to where. The move is a rename when
the store is on the same filesystem, which it is by default. teams/*/summaries
and teams/*/summary_data stay: the first is output the shipped CLI reads, the
second holds the paid summary cache and the spend receipts run_stats reports
from

options:
  -h, --help        show this help message and exit
  --output OUTPUT   built or ingested archive directory
  --build-root DIR  where to keep intermediate build state -- the normalized
                    team, the artifact catalogue, the provenance manifests,
                    the payload store -- which is what a rebuild reads and
                    what nothing else does (default: <output>.build, a sibling
                    of the archive; an archive that already keeps it inside
                    itself keeps doing so until `migrate-build-state` is run)
  --move            actually relocate the build state; without this the
                    command only reports
"##;

const GITHUB_METADATA_HELP: &str = r##"usage: wrkviz github-metadata [-h] --output OUTPUT --team TEAM
                              [--phase-minutes PHASE_MINUTES]
                              [--github-timeout GITHUB_TIMEOUT]

conditionally cache GitHub pull titles, then rebuild the site

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --phase-minutes PHASE_MINUTES
  --github-timeout GITHUB_TIMEOUT
                        per-request GitHub API timeout in seconds (default:
                        15.0)
"##;

const REFRESH_HELP: &str = r##"usage: wrkviz refresh [-h] --output OUTPUT --team TEAM [--snapshot-root DIR]
                      [--sessions-root SESSIONS_ROOT] --root-session
                      ROOT_SESSION [--continuation-session UUID]
                      [--timezone TIMEZONE]
                      [--start-date START_DATE | --start-time START_TIME]
                      [--end-date END_DATE | --end-time END_TIME]
                      [--project LABEL=REPOSITORY_URL]
                      [--source-host HOSTNAME]
                      [--backend {muse,codex,claude,heuristic}]
                      [--model MODEL] [--rollup-model ROLLUP_MODEL]
                      [--reasoning-effort REASONING_EFFORT]
                      [--service-tier SERVICE_TIER]
                      [--summary-workers SUMMARY_WORKERS]
                      [--summary-batch-size SUMMARY_BATCH_SIZE]
                      [--name-batch-size NAME_BATCH_SIZE]
                      [--phase-minutes PHASE_MINUTES]
                      [--context-chars CONTEXT_CHARS]
                      [--transcript-chars TRANSCRIPT_CHARS]
                      [--codex-command CODEX_COMMAND]
                      [--claude-command CLAUDE_COMMAND]
                      [--muse-command MUSE_COMMAND]
                      [--backend-timeout SECONDS]
                      [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]
                      [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]
                      [--summary-timezone SUMMARY_TIMEZONE]
                      [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]
                      [--budget-usd USD] [--price RATES] [--github-metadata]
                      [--github-timeout GITHUB_TIMEOUT]

idempotent ingest + summarize + build

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --sessions-root SESSIONS_ROOT
                        Codex rollout tree (default: ~/.codex/sessions)
  --root-session ROOT_SESSION
                        coordinator thread UUID
  --continuation-session UUID
                        explicit successor coordinator session; repeat in
                        chronological order
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
  --backend {muse,codex,claude,heuristic}
                        summary backend (default: muse). muse runs the
                        headless 'muse exec' with every tool disabled and is
                        zero-rated (no model spend); codex and claude run
                        those CLIs; heuristic is deterministic and offline
  --model MODEL         backend model for phase summaries, agent names and the
                        project overview. Defaults: muse 'muse-
                        spark-1.4-internal'; codex 'gpt-5.5' (or
                        WRKVIZ_MODEL); required for claude
  --rollup-model ROLLUP_MODEL
                        backend model for calendar rollups (default: --model,
                        except that muse without --model uses 'watermelon-
                        full-preview', which writes better rollups). Rollups
                        are cached under the model that wrote them
  --reasoning-effort REASONING_EFFORT
                        backend reasoning effort, recorded in cache provenance
                        (default: medium). A model/provider failure aborts
                        instead of selecting another model or backend
  --service-tier SERVICE_TIER
                        Codex service tier; Fast uses 'priority', omission
                        means 'default', and the effective value is recorded
                        in cache and run provenance
  --summary-workers SUMMARY_WORKERS
  --summary-batch-size SUMMARY_BATCH_SIZE
  --name-batch-size NAME_BATCH_SIZE
                        agents per hindsight-naming model call
  --phase-minutes PHASE_MINUTES
  --context-chars CONTEXT_CHARS
  --transcript-chars TRANSCRIPT_CHARS
  --codex-command CODEX_COMMAND
                        Codex executable (primarily for testing/wrappers)
  --claude-command CLAUDE_COMMAND
                        Claude executable (primarily for testing/wrappers)
  --muse-command MUSE_COMMAND
                        Muse executable (primarily for testing/wrappers)
  --backend-timeout SECONDS
                        stop one backend call (its whole process group) after
                        this many seconds and fail its batch, so a stalled
                        call cannot hold the run (default: 900.0); finished
                        batches stay cached and a rerun retries only the
                        failed ones
  --summary-start-date SUMMARY_START_DATE
                        first local date to summarize without truncating
                        archived data
  --summary-start-time SUMMARY_START_TIME
                        first RFC3339 instant to summarize, inclusive
  --summary-end-date SUMMARY_END_DATE
                        local date boundary where summarization stops,
                        exclusive
  --summary-end-time SUMMARY_END_TIME
                        RFC3339 instant where summarization stops, exclusive
  --summary-timezone SUMMARY_TIMEZONE
                        IANA timezone for summary date bounds (defaults to the
                        archived team timezone)
  --rollup-kind {hourly,daily,weekly,monthly,quarterly}
                        calendar summary level to generate; repeat as needed
                        (default: daily, weekly, monthly, quarterly)
  --budget-usd USD      spending cap for this run in US dollars; requires
                        --price. Before any model call the whole remaining
                        tree (phase summaries, agent names, overview, every
                        rollup) is estimated, and the run refuses to start,
                        spending nothing, when the estimate is over the cap.
                        If actual spend still reaches the cap, no new model
                        call starts, calls already running finish and are
                        cached, the run exits 3, and the team's
                        summary_data/summarize_state.json marks it partial;
                        rerun to resume (default: no cap)
  --price RATES         model prices in US dollars per million tokens, as inpu
                        t=N,output=N[,cached_input=N][,cache_write_input=N]; a
                        cache rate defaults to the input rate. Used to price
                        the plan and to enforce --budget-usd, e.g. --price inp
                        ut=2,output=10,cached_input=0.2,cache_write_input=2.5
                        (default: none; the plan then shows tokens only)
  --github-metadata     conditionally cache titles for evidenced GitHub pull
                        links after the build
  --github-timeout GITHUB_TIMEOUT
                        per-request GitHub API timeout in seconds (default:
                        15.0)
"##;

const REFRESH_CLAUDE_HELP: &str = r##"usage: wrkviz refresh-claude [-h] --output OUTPUT --team TEAM
                             [--snapshot-root DIR] --session-file SESSION_FILE
                             [--timezone TIMEZONE]
                             [--start-date START_DATE | --start-time START_TIME]
                             [--end-date END_DATE | --end-time END_TIME]
                             [--project LABEL=REPOSITORY_URL]
                             [--source-host HOSTNAME]
                             [--backend {muse,codex,claude,heuristic}]
                             [--model MODEL] [--rollup-model ROLLUP_MODEL]
                             [--reasoning-effort REASONING_EFFORT]
                             [--service-tier SERVICE_TIER]
                             [--summary-workers SUMMARY_WORKERS]
                             [--summary-batch-size SUMMARY_BATCH_SIZE]
                             [--name-batch-size NAME_BATCH_SIZE]
                             [--phase-minutes PHASE_MINUTES]
                             [--context-chars CONTEXT_CHARS]
                             [--transcript-chars TRANSCRIPT_CHARS]
                             [--codex-command CODEX_COMMAND]
                             [--claude-command CLAUDE_COMMAND]
                             [--muse-command MUSE_COMMAND]
                             [--backend-timeout SECONDS]
                             [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]
                             [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]
                             [--summary-timezone SUMMARY_TIMEZONE]
                             [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]
                             [--budget-usd USD] [--price RATES]
                             [--github-metadata]
                             [--github-timeout GITHUB_TIMEOUT]

idempotent Claude ingest + summarize + build

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --session-file SESSION_FILE
                        Claude coordinator JSONL; nested subagents are
                        discovered beside it
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
  --backend {muse,codex,claude,heuristic}
                        summary backend (default: muse). muse runs the
                        headless 'muse exec' with every tool disabled and is
                        zero-rated (no model spend); codex and claude run
                        those CLIs; heuristic is deterministic and offline
  --model MODEL         backend model for phase summaries, agent names and the
                        project overview. Defaults: muse 'muse-
                        spark-1.4-internal'; codex 'gpt-5.5' (or
                        WRKVIZ_MODEL); required for claude
  --rollup-model ROLLUP_MODEL
                        backend model for calendar rollups (default: --model,
                        except that muse without --model uses 'watermelon-
                        full-preview', which writes better rollups). Rollups
                        are cached under the model that wrote them
  --reasoning-effort REASONING_EFFORT
                        backend reasoning effort, recorded in cache provenance
                        (default: medium). A model/provider failure aborts
                        instead of selecting another model or backend
  --service-tier SERVICE_TIER
                        Codex service tier; Fast uses 'priority', omission
                        means 'default', and the effective value is recorded
                        in cache and run provenance
  --summary-workers SUMMARY_WORKERS
  --summary-batch-size SUMMARY_BATCH_SIZE
  --name-batch-size NAME_BATCH_SIZE
                        agents per hindsight-naming model call
  --phase-minutes PHASE_MINUTES
  --context-chars CONTEXT_CHARS
  --transcript-chars TRANSCRIPT_CHARS
  --codex-command CODEX_COMMAND
                        Codex executable (primarily for testing/wrappers)
  --claude-command CLAUDE_COMMAND
                        Claude executable (primarily for testing/wrappers)
  --muse-command MUSE_COMMAND
                        Muse executable (primarily for testing/wrappers)
  --backend-timeout SECONDS
                        stop one backend call (its whole process group) after
                        this many seconds and fail its batch, so a stalled
                        call cannot hold the run (default: 900.0); finished
                        batches stay cached and a rerun retries only the
                        failed ones
  --summary-start-date SUMMARY_START_DATE
                        first local date to summarize without truncating
                        archived data
  --summary-start-time SUMMARY_START_TIME
                        first RFC3339 instant to summarize, inclusive
  --summary-end-date SUMMARY_END_DATE
                        local date boundary where summarization stops,
                        exclusive
  --summary-end-time SUMMARY_END_TIME
                        RFC3339 instant where summarization stops, exclusive
  --summary-timezone SUMMARY_TIMEZONE
                        IANA timezone for summary date bounds (defaults to the
                        archived team timezone)
  --rollup-kind {hourly,daily,weekly,monthly,quarterly}
                        calendar summary level to generate; repeat as needed
                        (default: daily, weekly, monthly, quarterly)
  --budget-usd USD      spending cap for this run in US dollars; requires
                        --price. Before any model call the whole remaining
                        tree (phase summaries, agent names, overview, every
                        rollup) is estimated, and the run refuses to start,
                        spending nothing, when the estimate is over the cap.
                        If actual spend still reaches the cap, no new model
                        call starts, calls already running finish and are
                        cached, the run exits 3, and the team's
                        summary_data/summarize_state.json marks it partial;
                        rerun to resume (default: no cap)
  --price RATES         model prices in US dollars per million tokens, as inpu
                        t=N,output=N[,cached_input=N][,cache_write_input=N]; a
                        cache rate defaults to the input rate. Used to price
                        the plan and to enforce --budget-usd, e.g. --price inp
                        ut=2,output=10,cached_input=0.2,cache_write_input=2.5
                        (default: none; the plan then shows tokens only)
  --github-metadata     conditionally cache titles for evidenced GitHub pull
                        links after the build
  --github-timeout GITHUB_TIMEOUT
                        per-request GitHub API timeout in seconds (default:
                        15.0)
"##;

const REFRESH_ORC_HELP: &str = r##"usage: wrkviz refresh-orc [-h] --output OUTPUT --team TEAM
                          [--snapshot-root DIR] --source-root SOURCE_ROOT
                          --root-session ROOT_SESSION
                          [--continuation-session SESSION_OR_JSON]
                          [--accept-orc-prefix-rewrite SESSION]
                          [--timezone TIMEZONE]
                          [--start-date START_DATE | --start-time START_TIME]
                          [--end-date END_DATE | --end-time END_TIME]
                          [--project LABEL=REPOSITORY_URL]
                          [--source-host HOSTNAME]
                          [--backend {muse,codex,claude,heuristic}]
                          [--model MODEL] [--rollup-model ROLLUP_MODEL]
                          [--reasoning-effort REASONING_EFFORT]
                          [--service-tier SERVICE_TIER]
                          [--summary-workers SUMMARY_WORKERS]
                          [--summary-batch-size SUMMARY_BATCH_SIZE]
                          [--name-batch-size NAME_BATCH_SIZE]
                          [--phase-minutes PHASE_MINUTES]
                          [--context-chars CONTEXT_CHARS]
                          [--transcript-chars TRANSCRIPT_CHARS]
                          [--codex-command CODEX_COMMAND]
                          [--claude-command CLAUDE_COMMAND]
                          [--muse-command MUSE_COMMAND]
                          [--backend-timeout SECONDS]
                          [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]
                          [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]
                          [--summary-timezone SUMMARY_TIMEZONE]
                          [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]
                          [--budget-usd USD] [--price RATES]
                          [--github-metadata]
                          [--github-timeout GITHUB_TIMEOUT]

idempotent Orc ingest + summarize + build

options:
  -h, --help            show this help message and exit
  --output OUTPUT       version-controllable archive directory
  --team TEAM           stable team slug, for example example-team
  --snapshot-root DIR   where to keep the vendor source snapshots, which are
                        ingest input rather than published output and are the
                        largest thing here (default: <output>.sources, a
                        sibling of the archive; an archive that already keeps
                        them inside itself keeps doing so until `migrate-
                        snapshots` is run)
  --source-root SOURCE_ROOT
                        project root containing Orc .orc/ and task .tg/
                        directories
  --root-session ROOT_SESSION
                        Orc coordinator session UUID
  --continuation-session SESSION_OR_JSON
                        explicit successor coordinator session; use a session
                        id for the whole session or compact JSON with
                        session_id and start_message_id for a reused session;
                        repeat in chronological order
  --accept-orc-prefix-rewrite SESSION
                        operator override: accept this one session's recorded
                        append prefix having been rewritten in place, re-
                        baselining its digest and marking the source degraded;
                        repeat per session; the changed rows and columns are
                        printed and recorded; a rewritten session not named
                        here still refuses, and rows that disappeared from or
                        appeared inside the prefix are refused for every
                        session
  --timezone TIMEZONE   IANA display/calendar timezone (UTC instants remain
                        canonical)
  --start-date START_DATE
                        first local calendar date to include (YYYY-MM-DD,
                        inclusive)
  --start-time START_TIME
                        first instant to include (RFC3339 with offset or Z,
                        inclusive)
  --end-date END_DATE   local calendar boundary to stop at (YYYY-MM-DD,
                        exclusive)
  --end-time END_TIME   instant to stop at (RFC3339 with offset or Z,
                        exclusive)
  --project LABEL=REPOSITORY_URL
                        project/repository identity; repeat for multi-repo
                        work (the first is primary); Codex git metadata is
                        used when omitted
  --source-host HOSTNAME
                        execution hostname captured by the source data; repeat
                        for multi-host work
  --backend {muse,codex,claude,heuristic}
                        summary backend (default: muse). muse runs the
                        headless 'muse exec' with every tool disabled and is
                        zero-rated (no model spend); codex and claude run
                        those CLIs; heuristic is deterministic and offline
  --model MODEL         backend model for phase summaries, agent names and the
                        project overview. Defaults: muse 'muse-
                        spark-1.4-internal'; codex 'gpt-5.5' (or
                        WRKVIZ_MODEL); required for claude
  --rollup-model ROLLUP_MODEL
                        backend model for calendar rollups (default: --model,
                        except that muse without --model uses 'watermelon-
                        full-preview', which writes better rollups). Rollups
                        are cached under the model that wrote them
  --reasoning-effort REASONING_EFFORT
                        backend reasoning effort, recorded in cache provenance
                        (default: medium). A model/provider failure aborts
                        instead of selecting another model or backend
  --service-tier SERVICE_TIER
                        Codex service tier; Fast uses 'priority', omission
                        means 'default', and the effective value is recorded
                        in cache and run provenance
  --summary-workers SUMMARY_WORKERS
  --summary-batch-size SUMMARY_BATCH_SIZE
  --name-batch-size NAME_BATCH_SIZE
                        agents per hindsight-naming model call
  --phase-minutes PHASE_MINUTES
  --context-chars CONTEXT_CHARS
  --transcript-chars TRANSCRIPT_CHARS
  --codex-command CODEX_COMMAND
                        Codex executable (primarily for testing/wrappers)
  --claude-command CLAUDE_COMMAND
                        Claude executable (primarily for testing/wrappers)
  --muse-command MUSE_COMMAND
                        Muse executable (primarily for testing/wrappers)
  --backend-timeout SECONDS
                        stop one backend call (its whole process group) after
                        this many seconds and fail its batch, so a stalled
                        call cannot hold the run (default: 900.0); finished
                        batches stay cached and a rerun retries only the
                        failed ones
  --summary-start-date SUMMARY_START_DATE
                        first local date to summarize without truncating
                        archived data
  --summary-start-time SUMMARY_START_TIME
                        first RFC3339 instant to summarize, inclusive
  --summary-end-date SUMMARY_END_DATE
                        local date boundary where summarization stops,
                        exclusive
  --summary-end-time SUMMARY_END_TIME
                        RFC3339 instant where summarization stops, exclusive
  --summary-timezone SUMMARY_TIMEZONE
                        IANA timezone for summary date bounds (defaults to the
                        archived team timezone)
  --rollup-kind {hourly,daily,weekly,monthly,quarterly}
                        calendar summary level to generate; repeat as needed
                        (default: daily, weekly, monthly, quarterly)
  --budget-usd USD      spending cap for this run in US dollars; requires
                        --price. Before any model call the whole remaining
                        tree (phase summaries, agent names, overview, every
                        rollup) is estimated, and the run refuses to start,
                        spending nothing, when the estimate is over the cap.
                        If actual spend still reaches the cap, no new model
                        call starts, calls already running finish and are
                        cached, the run exits 3, and the team's
                        summary_data/summarize_state.json marks it partial;
                        rerun to resume (default: no cap)
  --price RATES         model prices in US dollars per million tokens, as inpu
                        t=N,output=N[,cached_input=N][,cache_write_input=N]; a
                        cache rate defaults to the input rate. Used to price
                        the plan and to enforce --budget-usd, e.g. --price inp
                        ut=2,output=10,cached_input=0.2,cache_write_input=2.5
                        (default: none; the plan then shows tokens only)
  --github-metadata     conditionally cache titles for evidenced GitHub pull
                        links after the build
  --github-timeout GITHUB_TIMEOUT
                        per-request GitHub API timeout in seconds (default:
                        15.0)
"##;

const REFRESH_USAGE: &str = "usage: wrkviz refresh [-h] --output OUTPUT --team TEAM [--snapshot-root DIR]\n                      [--sessions-root SESSIONS_ROOT] --root-session\n                      ROOT_SESSION [--continuation-session UUID]\n                      [--timezone TIMEZONE]\n                      [--start-date START_DATE | --start-time START_TIME]\n                      [--end-date END_DATE | --end-time END_TIME]\n                      [--project LABEL=REPOSITORY_URL]\n                      [--source-host HOSTNAME]\n                      [--backend {muse,codex,claude,heuristic}]\n                      [--model MODEL] [--rollup-model ROLLUP_MODEL]\n                      [--reasoning-effort REASONING_EFFORT]\n                      [--service-tier SERVICE_TIER]\n                      [--summary-workers SUMMARY_WORKERS]\n                      [--summary-batch-size SUMMARY_BATCH_SIZE]\n                      [--name-batch-size NAME_BATCH_SIZE]\n                      [--phase-minutes PHASE_MINUTES]\n                      [--context-chars CONTEXT_CHARS]\n                      [--transcript-chars TRANSCRIPT_CHARS]\n                      [--codex-command CODEX_COMMAND]\n                      [--claude-command CLAUDE_COMMAND]\n                      [--muse-command MUSE_COMMAND]\n                      [--backend-timeout SECONDS]\n                      [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]\n                      [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]\n                      [--summary-timezone SUMMARY_TIMEZONE]\n                      [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]\n                      [--budget-usd USD] [--price RATES] [--github-metadata]\n                      [--github-timeout GITHUB_TIMEOUT]";
const REFRESH_CLAUDE_USAGE: &str = "usage: wrkviz refresh-claude [-h] --output OUTPUT --team TEAM\n                             [--snapshot-root DIR] --session-file SESSION_FILE\n                             [--timezone TIMEZONE]\n                             [--start-date START_DATE | --start-time START_TIME]\n                             [--end-date END_DATE | --end-time END_TIME]\n                             [--project LABEL=REPOSITORY_URL]\n                             [--source-host HOSTNAME]\n                             [--backend {muse,codex,claude,heuristic}]\n                             [--model MODEL] [--rollup-model ROLLUP_MODEL]\n                             [--reasoning-effort REASONING_EFFORT]\n                             [--service-tier SERVICE_TIER]\n                             [--summary-workers SUMMARY_WORKERS]\n                             [--summary-batch-size SUMMARY_BATCH_SIZE]\n                             [--name-batch-size NAME_BATCH_SIZE]\n                             [--phase-minutes PHASE_MINUTES]\n                             [--context-chars CONTEXT_CHARS]\n                             [--transcript-chars TRANSCRIPT_CHARS]\n                             [--codex-command CODEX_COMMAND]\n                             [--claude-command CLAUDE_COMMAND]\n                             [--muse-command MUSE_COMMAND]\n                             [--backend-timeout SECONDS]\n                             [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]\n                             [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]\n                             [--summary-timezone SUMMARY_TIMEZONE]\n                             [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]\n                             [--budget-usd USD] [--price RATES]\n                             [--github-metadata]\n                             [--github-timeout GITHUB_TIMEOUT]";
const REFRESH_ORC_USAGE: &str = "usage: wrkviz refresh-orc [-h] --output OUTPUT --team TEAM\n                          [--snapshot-root DIR] --source-root SOURCE_ROOT\n                          --root-session ROOT_SESSION\n                          [--continuation-session SESSION_OR_JSON]\n                          [--accept-orc-prefix-rewrite SESSION]\n                          [--timezone TIMEZONE]\n                          [--start-date START_DATE | --start-time START_TIME]\n                          [--end-date END_DATE | --end-time END_TIME]\n                          [--project LABEL=REPOSITORY_URL]\n                          [--source-host HOSTNAME]\n                          [--backend {muse,codex,claude,heuristic}]\n                          [--model MODEL] [--rollup-model ROLLUP_MODEL]\n                          [--reasoning-effort REASONING_EFFORT]\n                          [--service-tier SERVICE_TIER]\n                          [--summary-workers SUMMARY_WORKERS]\n                          [--summary-batch-size SUMMARY_BATCH_SIZE]\n                          [--name-batch-size NAME_BATCH_SIZE]\n                          [--phase-minutes PHASE_MINUTES]\n                          [--context-chars CONTEXT_CHARS]\n                          [--transcript-chars TRANSCRIPT_CHARS]\n                          [--codex-command CODEX_COMMAND]\n                          [--claude-command CLAUDE_COMMAND]\n                          [--muse-command MUSE_COMMAND]\n                          [--backend-timeout SECONDS]\n                          [--summary-start-date SUMMARY_START_DATE | --summary-start-time SUMMARY_START_TIME]\n                          [--summary-end-date SUMMARY_END_DATE | --summary-end-time SUMMARY_END_TIME]\n                          [--summary-timezone SUMMARY_TIMEZONE]\n                          [--rollup-kind {hourly,daily,weekly,monthly,quarterly}]\n                          [--budget-usd USD] [--price RATES]\n                          [--github-metadata]\n                          [--github-timeout GITHUB_TIMEOUT]";
const GITHUB_METADATA_USAGE: &str = "usage: wrkviz github-metadata [-h] --output OUTPUT --team TEAM\n                              [--phase-minutes PHASE_MINUTES]\n                              [--github-timeout GITHUB_TIMEOUT]";

const MIGRATE_SNAPSHOTS_USAGE: &str = "usage: wrkviz migrate-snapshots [-h] --output OUTPUT [--snapshot-root DIR]\n                                [--move] [--copy] [--format {text,json}]";

const MIGRATE_BUILD_STATE_USAGE: &str = "usage: wrkviz migrate-build-state [-h] --output OUTPUT [--build-root DIR]\n                                  [--move]";

fn run_migrate_build_state(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{MIGRATE_BUILD_STATE_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--build-root"];
    const FLAG_OPTIONS: &[&str] = &["--move"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut flags: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let resolve = |set: &[&str]| -> Vec<String> {
            set.iter()
                .copied()
                .filter(|name| {
                    head == *name
                        || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
                })
                .map(str::to_string)
                .collect()
        };
        let value_candidates = resolve(VALUE_OPTIONS);
        let flag_candidates = resolve(FLAG_OPTIONS);
        if explicit.is_none() && flag_candidates.len() == 1 {
            flags.insert(flag_candidates[0].clone());
            index += 1;
            continue;
        }
        if value_candidates.len() > 1 && !value_candidates.contains(&head.to_string()) {
            return argparse_error(
                MIGRATE_BUILD_STATE_USAGE,
                "wrkviz migrate-build-state",
                &format!(
                    "ambiguous option: {head} could match {}",
                    value_candidates.join(", ")
                ),
            );
        }
        let Some(name) = value_candidates.first() else {
            return argparse_error(
                MIGRATE_BUILD_STATE_USAGE,
                "wrkviz migrate-build-state",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = name.clone();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            MIGRATE_BUILD_STATE_USAGE,
                            "wrkviz migrate-build-state",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    if get("--output").is_none() {
        return argparse_error(
            MIGRATE_BUILD_STATE_USAGE,
            "wrkviz migrate-build-state",
            "the following arguments are required: --output",
        );
    }
    let archive = cli_path(&get("--output").unwrap());
    let requested = get("--build-root").map(|raw| cli_path(&raw));
    let outcome = (|| -> Result<crate::build_store::BuildMigrationResult, String> {
        let _lock = crate::pipeline::archive_writer_lock(&archive)?;
        crate::build_store::migrate_build_state(
            &archive,
            requested.as_deref(),
            flags.contains("--move"),
        )
    })();
    match outcome {
        Ok(result) => {
            print!(
                "{}",
                crate::build_store::format_build_migration_report(
                    &result,
                    flags.contains("--move"),
                )
            );
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

const AUDIT_GLOSSARY_HELP: &str = r##"usage: wrkviz audit-glossary [-h] --output OUTPUT [--team TEAM]
                             [--format {text,json}] [--details]

read retired schema-3 glossary caches without a lock or model call; classify
definite mechanical noise and candidates requiring a future semantic pass; no
retired entry receives publication authority

options:
  -h, --help            show this help message and exit
  --output OUTPUT       durable archive directory
  --team TEAM           team slug to inspect; repeat as needed (default: every
                        archive team)
  --format {text,json}  report format (default: text)
  --details             include every term and its disposition
"##;

const AUDIT_GLOSSARY_USAGE: &str = "usage: wrkviz audit-glossary [-h] --output OUTPUT [--team TEAM]\n                             [--format {text,json}] [--details]";

fn run_audit_glossary(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{AUDIT_GLOSSARY_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--team", "--format"];
    const FLAG_OPTIONS: &[&str] = &["--details"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut flags: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let resolve = |set: &[&str]| -> Vec<String> {
            set.iter()
                .copied()
                .filter(|name| {
                    head == *name
                        || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
                })
                .map(str::to_string)
                .collect()
        };
        let value_candidates = resolve(VALUE_OPTIONS);
        let flag_candidates = resolve(FLAG_OPTIONS);
        if explicit.is_none() && flag_candidates.len() == 1 {
            flags.insert(flag_candidates[0].clone());
            index += 1;
            continue;
        }
        if value_candidates.len() > 1 && !value_candidates.contains(&head.to_string()) {
            return argparse_error(
                AUDIT_GLOSSARY_USAGE,
                "wrkviz audit-glossary",
                &format!(
                    "ambiguous option: {head} could match {}",
                    value_candidates.join(", ")
                ),
            );
        }
        let Some(name) = value_candidates.first() else {
            return argparse_error(
                AUDIT_GLOSSARY_USAGE,
                "wrkviz audit-glossary",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = name.clone();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            AUDIT_GLOSSARY_USAGE,
                            "wrkviz audit-glossary",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    if get("--output").is_none() {
        return argparse_error(
            AUDIT_GLOSSARY_USAGE,
            "wrkviz audit-glossary",
            "the following arguments are required: --output",
        );
    }
    let format = get("--format").unwrap_or_else(|| "text".to_string());
    if format != "text" && format != "json" {
        return argparse_error(
            AUDIT_GLOSSARY_USAGE,
            "wrkviz audit-glossary",
            &format!("argument --format: invalid choice: '{format}' (choose from 'text', 'json')"),
        );
    }
    let teams: Vec<String> = values.get("--team").cloned().unwrap_or_default();
    let archive = cli_path(&get("--output").unwrap());
    match crate::glossary_audit::audit_legacy_glossaries(&archive, &teams) {
        Ok(report) => {
            if format == "json" {
                print!(
                    "{}",
                    crate::json::dump_canonical(&report.to_json_obj(flags.contains("--details")))
                );
            } else {
                print!(
                    "{}",
                    crate::glossary_audit::format_glossary_audit(
                        &report,
                        flags.contains("--details")
                    )
                );
            }
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

const AUDIT_LOSSLESSNESS_HELP: &str = r##"usage: wrkviz audit-losslessness [-h] --output OUTPUT [--team TEAM]
                                 [--format {text,json}] [--require-lossless]

re-enumerate each team's vendor source snapshots and require every row to fall
under a declared rule saying what became of it, then check the rule's claim
against raw/team.json and the payload store. Exits 1 when a row matches no
rule or a rule's claim is false; exits 0, and reports the remaining inventory,
when the archive's account of itself holds. Run this before deleting source
snapshots

options:
  -h, --help            show this help message and exit
  --output OUTPUT       durable archive directory
  --team TEAM           team slug to audit; repeat as needed (default: every
                        archive team)
  --format {text,json}  report format (default: text)
  --require-lossless    also exit 1 while any vendor row's content is still
                        absent from the archive; this is the check to gate an
                        actual deletion on
"##;

const AUDIT_LOSSLESSNESS_USAGE: &str = "usage: wrkviz audit-losslessness [-h] --output OUTPUT [--team TEAM]\n                                 [--format {text,json}] [--require-lossless]";

fn run_audit_losslessness(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{AUDIT_LOSSLESSNESS_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--team", "--format"];
    const FLAG_OPTIONS: &[&str] = &["--require-lossless"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut flags: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let resolve = |set: &[&str]| -> Vec<String> {
            set.iter()
                .copied()
                .filter(|name| {
                    head == *name
                        || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
                })
                .map(str::to_string)
                .collect()
        };
        let value_candidates = resolve(VALUE_OPTIONS);
        let flag_candidates = resolve(FLAG_OPTIONS);
        if explicit.is_none() && flag_candidates.len() == 1 {
            flags.insert(flag_candidates[0].clone());
            index += 1;
            continue;
        }
        if value_candidates.len() > 1 && !value_candidates.contains(&head.to_string()) {
            return argparse_error(
                AUDIT_LOSSLESSNESS_USAGE,
                "wrkviz audit-losslessness",
                &format!(
                    "ambiguous option: {head} could match {}",
                    value_candidates.join(", ")
                ),
            );
        }
        let Some(name) = value_candidates.first() else {
            return argparse_error(
                AUDIT_LOSSLESSNESS_USAGE,
                "wrkviz audit-losslessness",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = name.clone();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            AUDIT_LOSSLESSNESS_USAGE,
                            "wrkviz audit-losslessness",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    if get("--output").is_none() {
        return argparse_error(
            AUDIT_LOSSLESSNESS_USAGE,
            "wrkviz audit-losslessness",
            "the following arguments are required: --output",
        );
    }
    let format = get("--format").unwrap_or_else(|| "text".to_string());
    if format != "text" && format != "json" {
        return argparse_error(
            AUDIT_LOSSLESSNESS_USAGE,
            "wrkviz audit-losslessness",
            &format!("argument --format: invalid choice: '{format}' (choose from 'text', 'json')"),
        );
    }
    let teams: Vec<String> = values.get("--team").cloned().unwrap_or_default();
    let archive = cli_path(&get("--output").unwrap());
    match crate::losslessness::audit_archive_losslessness(&archive, &teams) {
        Ok(report) => {
            if format == "json" {
                print!("{}", crate::json::dump_canonical(&report.to_json_obj()));
            } else {
                print!(
                    "{}",
                    crate::losslessness::format_losslessness_audit(&report)
                );
            }
            // Exit 1, not 2: a finding about the archive, not a
            // failure to run.
            if !report.sound() || (flags.contains("--require-lossless") && !report.lossless()) {
                1
            } else {
                0
            }
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

const DISCOVER_AGENTS_HELP: &str = r##"usage: wrkviz discover-agents [-h] [--home LABEL=DIR]
                              [--claude-projects LABEL=DIR]
                              [--codex-sessions LABEL=DIR]
                              [--orc-root LABEL=DIR]
                              [--muse-sessions LABEL=DIR]
                              [--registry LABEL=DIR] --root PROVIDER:ID
                              [--cwd-prefix PATH] [--since SINCE]
                              [--format {markdown,json}] [--json FILE]

Rebuild a project's agent tree from its coordinator sessions: native subagents (Claude Code subagent files, Codex spawned children, Orc child sessions) and lanes started with agentctl (an `agentctl ... start NAME` in a session's log, matched to the registry record and from there to the child's own log). Every session that ran under a --cwd-prefix and that no root reaches is listed as an orphan, so gaps in the links are visible. Reads only; calls no model.

options:
  -h, --help            show this help message and exit
  --home LABEL=DIR      a host's home directory or its archived mirror;
                        expands to whichever of .claude/projects,
                        .codex/sessions, .orc and .local/share/muse/sessions
                        exist under it, labelled LABEL; repeatable
  --claude-projects LABEL=DIR
                        a Claude Code projects directory on host LABEL;
                        repeatable (default: none beyond --home)
  --codex-sessions LABEL=DIR
                        a Codex sessions directory on host LABEL; repeatable
                        (default: none beyond --home)
  --orc-root LABEL=DIR  a directory holding .orc/index.db on host LABEL;
                        repeatable (default: none beyond --home)
  --muse-sessions LABEL=DIR
                        a Muse sessions directory on host LABEL; repeatable
                        (default: none beyond --home)
  --registry LABEL=DIR  an agentctl registry directory (agent records and
                        archive/) on host LABEL; repeatable (default: none
                        beyond --home)
  --root PROVIDER:ID    a coordinator session, as claude:SESSION-UUID,
                        codex:THREAD-ID, orc:SESSION-ID or muse:SESSION-ID;
                        repeatable
  --cwd-prefix PATH     working-directory prefix, as recorded on the host,
                        whose sessions should all be in the tree; sessions
                        under it that no root reaches are orphans; repeatable
                        (default: none, so no orphans are reported)
  --since SINCE         report only orphans started or written since this RFC
                        3339 instant or date (default: all)
  --format {markdown,json}
                        report format on stdout (default: markdown)
  --json FILE           also write the full JSON report (every tree node and
                        orphan) to FILE (default: not written)

example:
  wrkviz discover-agents --home hostA=/archive/hostA --home hostB=/archive/hostB \
    --registry hostA=~/project/.agentctl --cwd-prefix /home/me/project \
    --root claude:SESSION-UUID --root codex:THREAD-ID --since 2026-10-01 \
    --json tree.json
"##;

const DISCOVER_AGENTS_USAGE: &str = "usage: wrkviz discover-agents [-h] [--home LABEL=DIR]\n                              [--claude-projects LABEL=DIR]\n                              [--codex-sessions LABEL=DIR]\n                              [--orc-root LABEL=DIR]\n                              [--muse-sessions LABEL=DIR]\n                              [--registry LABEL=DIR] --root PROVIDER:ID\n                              [--cwd-prefix PATH] [--since SINCE]\n                              [--format {markdown,json}] [--json FILE]";

fn run_discover_agents(args: &[String]) -> u8 {
    // argparse adds -h/--help first, so it shares the
    // abbreviation namespace with --home.
    const OPTIONS: &[&str] = &[
        "--help",
        "--home",
        "--claude-projects",
        "--codex-sessions",
        "--orc-root",
        "--muse-sessions",
        "--registry",
        "--root",
        "--cwd-prefix",
        "--since",
        "--format",
        "--json",
    ];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut unrecognized: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        // A bundled short flag whose first letter is h fires
        // the help action, wherever it stands.
        if !arg.starts_with("--") && arg.len() > 1 && arg[1..].starts_with('h') {
            print!("{DISCOVER_AGENTS_HELP}");
            return 0;
        }
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let candidates: Vec<String> = if head.starts_with("--") && head.len() > 2 {
            OPTIONS
                .iter()
                .copied()
                .filter(|name| *name == head || name.starts_with(head))
                .map(str::to_string)
                .collect()
        } else {
            Vec::new()
        };
        if head.starts_with("--") && candidates.len() > 1 && !candidates.contains(&head.to_string())
        {
            return argparse_error(
                DISCOVER_AGENTS_USAGE,
                "wrkviz discover-agents",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let Some(name) = candidates.first() else {
            unrecognized.push(arg.clone());
            index += 1;
            continue;
        };
        let name = name.clone();
        if name == "--help" {
            if let Some(value) = explicit {
                return argparse_error(
                    DISCOVER_AGENTS_USAGE,
                    "wrkviz discover-agents",
                    &format!("argument -h/--help: ignored explicit argument '{value}'"),
                );
            }
            print!("{DISCOVER_AGENTS_HELP}");
            return 0;
        }
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value)
                        if !(value.len() > 1
                            && value.starts_with('-')
                            && !value[1..].starts_with(|ch: char| ch.is_ascii_digit())) =>
                    {
                        value.clone()
                    }
                    _ => {
                        return argparse_error(
                            DISCOVER_AGENTS_USAGE,
                            "wrkviz discover-agents",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        if name == "--format" && value != "markdown" && value != "json" {
            return argparse_error(
                DISCOVER_AGENTS_USAGE,
                "wrkviz discover-agents",
                &format!(
                    "argument --format: invalid choice: '{value}' (choose from markdown, json)"
                ),
            );
        }
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let all = |name: &str| values.get(name).cloned().unwrap_or_default();
    if all("--root").is_empty() {
        return argparse_error(
            DISCOVER_AGENTS_USAGE,
            "wrkviz discover-agents",
            "the following arguments are required: --root",
        );
    }
    if !unrecognized.is_empty() {
        // argparse reports unrecognized arguments from the
        // top-level parser, not the subparser, after the
        // required-argument check.
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            unrecognized.join(" ")
        );
        return 2;
    }
    let labelled = |name: &str, flag: &str| crate::discover::parse_labelled(&all(name), flag);
    let mut sources = crate::discover::Sources::default();
    match labelled("--claude-projects", "--claude-projects") {
        Ok(pairs) => sources.claude_projects = pairs,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    match labelled("--codex-sessions", "--codex-sessions") {
        Ok(pairs) => sources.codex_sessions = pairs,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    match labelled("--orc-root", "--orc-root") {
        Ok(pairs) => sources.orc_roots = pairs,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    match labelled("--muse-sessions", "--muse-sessions") {
        Ok(pairs) => sources.muse_sessions = pairs,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    match labelled("--registry", "--registry") {
        Ok(pairs) => sources.registries = pairs,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    }
    let homes = match crate::discover::parse_labelled(&all("--home"), "--home") {
        Ok(pairs) => pairs,
        Err(error) => {
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    for (label, home) in &homes {
        for (slot, relative) in [
            ("claude", ".claude/projects"),
            ("codex", ".codex/sessions"),
            ("muse", ".local/share/muse/sessions"),
        ] {
            let candidate = home.join(relative);
            if candidate.is_dir() {
                match slot {
                    "claude" => sources.claude_projects.push((label.clone(), candidate)),
                    "codex" => sources.codex_sessions.push((label.clone(), candidate)),
                    _ => sources.muse_sessions.push((label.clone(), candidate)),
                }
            }
        }
        if home.join(".orc").join("index.db").is_file() {
            sources.orc_roots.push((label.clone(), home.clone()));
        }
    }
    let since = match get("--since") {
        Some(raw) => {
            let day_only = raw.len() == 10
                && raw.as_bytes().get(4) == Some(&b'-')
                && raw.as_bytes().get(7) == Some(&b'-')
                && raw
                    .chars()
                    .enumerate()
                    .all(|(at, ch)| at == 4 || at == 7 || ch.is_ascii_digit());
            let normalized = if day_only {
                format!("{raw}T00:00:00Z")
            } else {
                raw.clone()
            };
            match responsiveness_instant(&normalized, "--since") {
                Ok(at) => Some(at),
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    return 2;
                }
            }
        }
        None => None,
    };
    let discovery =
        match crate::discover::discover(&sources, &all("--root"), &all("--cwd-prefix"), since) {
            Ok(discovery) => discovery,
            Err(error) => {
                eprintln!("wrkviz: {error}");
                return 2;
            }
        };
    let report = discovery.to_json_obj();
    if let Some(file) = get("--json") {
        let path = crate::discover::expand_user(&file);
        let text = format!("{}\n", crate::discover::py_dumps2(&report));
        if let Err(error) = std::fs::write(&path, text) {
            eprintln!("wrkviz: {}", crate::json::os_error(&error, &path));
            return 2;
        }
    }
    if get("--format").as_deref() == Some("json") {
        println!("{}", crate::discover::py_dumps2(&report));
    } else {
        print!("{}", crate::discover::format_markdown(&discovery));
    }
    0
}

const RESPONSIVENESS_HELP: &str = r##"usage: wrkviz responsiveness [-h] --registry REGISTRY --coordinator-transcript
                             COORDINATOR_TRANSCRIPT
                             [--coordinator COORDINATOR]
                             [--claude-projects CLAUDE_PROJECTS]
                             [--muse-sessions MUSE_SESSIONS]
                             [--sweep-marker SWEEP_MARKER] [--exclude PATTERN]
                             [--since SINCE] [--until UNTIL]
                             [--format {markdown,json}] [--episodes EPISODES]

Rebuild a coordinator/child loop from an agentctl registry, the coordinator's Claude Code transcript, and the children's own Claude Code or Muse logs, then report how long children waited for the parent: when it was told that a child stopped, when it looked, and when it acted. Reads only; calls no model. Definitions are in `wrkviz --userguide`.

options:
  -h, --help            show this help message and exit
  --registry REGISTRY   agentctl registry directory (the one holding agent
                        records, archive/ and queues)
  --coordinator-transcript COORDINATOR_TRANSCRIPT
                        the coordinator's Claude Code session JSONL
  --coordinator COORDINATOR
                        the coordinator's registered agentctl name (default:
                        coordinator)
  --claude-projects CLAUDE_PROJECTS
                        Claude Code projects directory searched for child
                        transcripts by native session id (default:
                        ~/.claude/projects)
  --muse-sessions MUSE_SESSIONS
                        Muse sessions directory searched for child logs by
                        working directory (default: none, Muse children are
                        skipped)
  --sweep-marker SWEEP_MARKER
                        text that marks the coordinator's periodic sweep
                        prompt; scheduled-task fires and prompts containing it
                        count as sweeps (default: every scheduled-task fire is
                        a sweep)
  --exclude PATTERN     leave out children whose name matches this shell-style
                        pattern, such as a delivery test agent; repeatable
                        (default: none)
  --since SINCE         ignore child turn ends before this RFC 3339 instant
                        (default: the transcript's first turn)
  --until UNTIL         ignore child turn ends after this RFC 3339 instant
                        (default: the transcript's last turn)
  --format {markdown,json}
                        report format (default: markdown)
  --episodes EPISODES   also write one JSON row per episode to this file
                        (default: not written)

example:
  wrkviz responsiveness --registry ~/project/.agentctl \
    --coordinator-transcript ~/.claude/projects/-home-me-project/SESSION.jsonl \
    --muse-sessions ~/.local/share/muse/sessions --sweep-marker '[coordinator sweep]' \
    --format json --episodes /tmp/episodes.json
"##;

const RESPONSIVENESS_USAGE: &str = "usage: wrkviz responsiveness [-h] --registry REGISTRY --coordinator-transcript\n                             COORDINATOR_TRANSCRIPT\n                             [--coordinator COORDINATOR]\n                             [--claude-projects CLAUDE_PROJECTS]\n                             [--muse-sessions MUSE_SESSIONS]\n                             [--sweep-marker SWEEP_MARKER] [--exclude PATTERN]\n                             [--since SINCE] [--until UNTIL]\n                             [--format {markdown,json}] [--episodes EPISODES]";

fn responsiveness_instant(raw: &str, label: &str) -> Result<f64, String> {
    match crate::responsiveness::parse_iso_instant(raw) {
        Some((at, true)) => Ok(at),
        Some((_, false)) => Err(format!(
            "{label} must carry a UTC offset, not {}",
            crate::json::py_repr_str(raw)
        )),
        None => Err(format!(
            "{label} must be an RFC 3339 instant, not {}",
            crate::json::py_repr_str(raw)
        )),
    }
}

fn run_responsiveness(args: &[String]) -> u8 {
    const VALUE_OPTIONS: &[&str] = &[
        "--registry",
        "--coordinator-transcript",
        "--coordinator",
        "--claude-projects",
        "--muse-sessions",
        "--sweep-marker",
        "--exclude",
        "--since",
        "--until",
        "--format",
        "--episodes",
    ];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let candidates: Vec<String> = VALUE_OPTIONS
            .iter()
            .copied()
            .filter(|name| {
                head == *name
                    || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
            })
            .map(str::to_string)
            .collect();
        if candidates.len() > 1 && !candidates.contains(&head.to_string()) {
            return argparse_error(
                RESPONSIVENESS_USAGE,
                "wrkviz responsiveness",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let Some(name) = candidates.first() else {
            // argparse fires the help action when it reaches it.
            if head == "-h" || (head.len() > 2 && "--help".starts_with(head)) {
                print!("{RESPONSIVENESS_HELP}");
                return 0;
            }
            return argparse_error(
                RESPONSIVENESS_USAGE,
                "wrkviz responsiveness",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = name.clone();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value)
                        if !(value.len() > 1
                            && value.starts_with('-')
                            && !value[1..].starts_with(|ch: char| ch.is_ascii_digit())) =>
                    {
                        value.clone()
                    }
                    _ => {
                        return argparse_error(
                            RESPONSIVENESS_USAGE,
                            "wrkviz responsiveness",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        if name == "--format" && value != "markdown" && value != "json" {
            return argparse_error(
                RESPONSIVENESS_USAGE,
                "wrkviz responsiveness",
                &format!(
                    "argument --format: invalid choice: '{value}' (choose from 'markdown', 'json')"
                ),
            );
        }
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let missing: Vec<&str> = ["--registry", "--coordinator-transcript"]
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            RESPONSIVENESS_USAGE,
            "wrkviz responsiveness",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    let format = get("--format").unwrap_or_else(|| "markdown".to_string());
    let sources = crate::responsiveness::Sources {
        registry: cli_path(&get("--registry").unwrap()),
        coordinator_transcript: cli_path(&get("--coordinator-transcript").unwrap()),
        coordinator: get("--coordinator").unwrap_or_else(|| "coordinator".to_string()),
        claude_projects: Some(cli_path(
            &get("--claude-projects").unwrap_or_else(|| "~/.claude/projects".to_string()),
        )),
        muse_sessions: get("--muse-sessions").map(|raw| cli_path(&raw)),
        sweep_marker: get("--sweep-marker"),
        exclude: values.get("--exclude").cloned().unwrap_or_default(),
    };
    let since = match get("--since") {
        Some(raw) => match responsiveness_instant(&raw, "--since") {
            Ok(at) => Some(at),
            Err(error) => {
                eprintln!("wrkviz: {error}");
                return 2;
            }
        },
        None => None,
    };
    let until = match get("--until") {
        Some(raw) => match responsiveness_instant(&raw, "--until") {
            Ok(at) => Some(at),
            Err(error) => {
                eprintln!("wrkviz: {error}");
                return 2;
            }
        },
        None => None,
    };
    let episodes = get("--episodes").map(|raw| cli_path(&raw));
    match crate::responsiveness::run(&sources, since, until, &format, episodes.as_deref()) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RefreshKind {
    Codex,
    Claude,
    Orc,
}

fn run_refresh(args: &[String], kind: RefreshKind) -> u8 {
    crate::summarize_core::install_interrupt_handler();
    let (help, usage, prog) = match kind {
        RefreshKind::Codex => (REFRESH_HELP, REFRESH_USAGE, "wrkviz refresh"),
        RefreshKind::Claude => (
            REFRESH_CLAUDE_HELP,
            REFRESH_CLAUDE_USAGE,
            "wrkviz refresh-claude",
        ),
        RefreshKind::Orc => (REFRESH_ORC_HELP, REFRESH_ORC_USAGE, "wrkviz refresh-orc"),
    };
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{help}");
        return 0;
    }
    let mut value_options: Vec<&str> = vec![
        "--output",
        "--team",
        "--snapshot-root",
        "--timezone",
        "--start-date",
        "--start-time",
        "--end-date",
        "--end-time",
        "--project",
        "--source-host",
        "--backend",
        "--model",
        "--rollup-model",
        "--reasoning-effort",
        "--service-tier",
        "--summary-workers",
        "--summary-batch-size",
        "--name-batch-size",
        "--phase-minutes",
        "--context-chars",
        "--transcript-chars",
        "--codex-command",
        "--claude-command",
        "--muse-command",
        "--backend-timeout",
        "--summary-start-date",
        "--summary-start-time",
        "--summary-end-date",
        "--summary-end-time",
        "--summary-timezone",
        "--rollup-kind",
        "--budget-usd",
        "--price",
        "--github-timeout",
    ];
    match kind {
        RefreshKind::Codex => value_options.extend([
            "--sessions-root",
            "--root-session",
            "--continuation-session",
        ]),
        RefreshKind::Claude => value_options.push("--session-file"),
        RefreshKind::Orc => value_options.extend([
            "--source-root",
            "--root-session",
            "--continuation-session",
            "--accept-orc-prefix-rewrite",
        ]),
    }
    const FLAG_OPTIONS: &[&str] = &["--github-metadata"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut flags: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let resolve = |set: &[&str]| -> Vec<String> {
            set.iter()
                .copied()
                .filter(|name| {
                    head == *name
                        || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
                })
                .map(str::to_string)
                .collect()
        };
        let value_candidates = resolve(value_options.as_slice());
        let flag_candidates = resolve(FLAG_OPTIONS);
        if explicit.is_none() && flag_candidates.len() == 1 {
            flags.insert(flag_candidates[0].clone());
            index += 1;
            continue;
        }
        if value_candidates.len() > 1 && !value_candidates.contains(&head.to_string()) {
            return argparse_error(
                usage,
                prog,
                &format!(
                    "ambiguous option: {head} could match {}",
                    value_candidates.join(", ")
                ),
            );
        }
        // An exact name wins over longer names it prefixes (--backend vs --backend-timeout).
        let exact = value_candidates
            .iter()
            .find(|name| name.as_str() == head)
            .cloned();
        let Some(name) = exact.or_else(|| value_candidates.first().cloned()) else {
            return argparse_error(usage, prog, &format!("unrecognized arguments: {arg}"));
        };
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            usage,
                            prog,
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let all = |name: &str| values.get(name).cloned().unwrap_or_default();
    let mut required: Vec<&str> = vec!["--output", "--team"];
    match kind {
        RefreshKind::Codex => required.push("--root-session"),
        RefreshKind::Claude => required.push("--session-file"),
        RefreshKind::Orc => required.extend(["--source-root", "--root-session"]),
    }
    let missing: Vec<&str> = required
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            usage,
            prog,
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    for (later, earlier) in [
        ("--start-time", "--start-date"),
        ("--end-time", "--end-date"),
        ("--summary-start-time", "--summary-start-date"),
        ("--summary-end-time", "--summary-end-date"),
    ] {
        if get(later).is_some() && get(earlier).is_some() {
            return argparse_error(
                usage,
                prog,
                &format!("argument {later}: not allowed with argument {earlier}"),
            );
        }
    }
    let parse_int = |name: &str, default: i64| -> Result<i64, u8> {
        match get(name) {
            None => Ok(default),
            Some(raw) => raw.parse::<i64>().map_err(|_| {
                argparse_error(
                    usage,
                    prog,
                    &format!(
                        "argument {name}: invalid int value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }),
        }
    };
    let summary_workers = match parse_int("--summary-workers", 3) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let summary_batch_size = match parse_int("--summary-batch-size", 6) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let name_batch_size = match parse_int("--name-batch-size", 12) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let phase_minutes = match parse_int("--phase-minutes", 30) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let context_chars = match parse_int("--context-chars", 8000) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let transcript_chars = match parse_int("--transcript-chars", 30000) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let budget_usd: Option<f64> = match get("--budget-usd") {
        None => None,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => Some(value),
            Err(_) => {
                return argparse_error(
                    usage,
                    prog,
                    &format!(
                        "argument --budget-usd: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let github_timeout: f64 = match get("--github-timeout") {
        None => crate::github_metadata::DEFAULT_TIMEOUT_SECONDS,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    usage,
                    prog,
                    &format!(
                        "argument --github-timeout: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let backend = get("--backend").unwrap_or_else(|| "muse".to_string());
    if !matches!(backend.as_str(), "muse" | "codex" | "claude" | "heuristic") {
        return argparse_error(
            usage,
            prog,
            &format!(
                "argument --backend: invalid choice: {} (choose from 'muse', 'codex', 'claude', 'heuristic')",
                crate::json::py_repr_str(&backend)
            ),
        );
    }
    let backend_timeout: f64 = match get("--backend-timeout") {
        None => DEFAULT_BACKEND_TIMEOUT_SECONDS,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    usage,
                    prog,
                    &format!(
                        "argument --backend-timeout: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let mut rollup_kinds: Vec<String> = all("--rollup-kind");
    for kind_name in &rollup_kinds {
        if !matches!(
            kind_name.as_str(),
            "hourly" | "daily" | "weekly" | "monthly" | "quarterly"
        ) {
            return argparse_error(
                usage,
                prog,
                &format!(
                    "argument --rollup-kind: invalid choice: {} (choose from 'hourly', 'daily', 'weekly', 'monthly', 'quarterly')",
                    crate::json::py_repr_str(kind_name)
                ),
            );
        }
    }
    if rollup_kinds.is_empty() {
        rollup_kinds = ["daily", "weekly", "monthly", "quarterly"]
            .iter()
            .map(|item| item.to_string())
            .collect();
    }

    let output = get("--output").unwrap();
    let team_slug = get("--team").unwrap();
    let archive = cli_path(&output);
    let timezone = get("--timezone").unwrap_or_else(|| "America/New_York".to_string());
    let started = crate::pipeline::utc_now();
    let verb = match kind {
        RefreshKind::Codex => "refresh",
        RefreshKind::Claude => "refresh-claude",
        RefreshKind::Orc => "refresh-orc",
    };
    let mut command: Vec<String> = vec!["wrkviz".to_string(), verb.to_string()];
    command.extend(args.iter().cloned());

    let mut ingest_json: Option<serde_json::Value> = None;
    let mut summaries_json: Option<serde_json::Value> = None;
    let mut build_json: Option<serde_json::Value> = None;

    macro_rules! fail {
        ($error:expr, $code:expr) => {{
            let error: String = $error;
            if let Ok(run_path) = crate::pipeline::record_run_full(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: ingest_json.clone(),
                },
                summaries_json.clone(),
                build_json.clone(),
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return $code;
        }};
    }

    // Stage 1: ingest.
    let ingest_outcome: Result<crate::ingest::IngestReport, String> = (|| {
        let timezone_explicit = args
            .iter()
            .any(|item| item == "--timezone" || item.starts_with("--timezone="));
        let (parsed_projects, parsed_hosts) =
            crate::identity::parse_identity_overrides(&all("--project"), &all("--source-host"))?;
        let overrides = crate::identity::IdentityOverrides {
            projects: parsed_projects,
            hosts: parsed_hosts,
            display_timezone_source: if timezone_explicit {
                "explicit".to_string()
            } else {
                "default".to_string()
            },
        };
        let date_window = crate::window::parse_date_window(
            get("--start-date").as_deref(),
            get("--end-date").as_deref(),
            &timezone,
            get("--start-time").as_deref(),
            get("--end-time").as_deref(),
        )?;
        let snapshot_root = get("--snapshot-root").map(|raw| cli_path(&raw));
        let report = match kind {
            RefreshKind::Codex => {
                let sessions = match get("--sessions-root") {
                    Some(raw) => cli_path(&raw),
                    None => cli_path("~/.codex/sessions"),
                };
                let (_, report) = crate::ingest::ingest_codex(
                    &archive,
                    &sessions,
                    &get("--root-session").unwrap(),
                    &team_slug,
                    &timezone,
                    date_window.as_ref(),
                    &overrides,
                    &all("--continuation-session"),
                    snapshot_root.as_deref(),
                )?;
                report
            }
            RefreshKind::Claude => {
                let (_, report) = crate::ingest::ingest_claude(
                    &archive,
                    &cli_path(&get("--session-file").unwrap()),
                    &team_slug,
                    &timezone,
                    date_window.as_ref(),
                    &overrides,
                    snapshot_root.as_deref(),
                )?;
                report
            }
            RefreshKind::Orc => {
                let mut continuations: Vec<crate::orc::ContinuationSpec> = Vec::new();
                for raw in &all("--continuation-session") {
                    continuations.push(orc_continuation_arg(raw)?);
                }
                let (_, report) = crate::ingest::ingest_orc(
                    &archive,
                    &cli_path(&get("--source-root").unwrap()),
                    &get("--root-session").unwrap(),
                    &team_slug,
                    &timezone,
                    date_window.as_ref(),
                    &overrides,
                    &continuations,
                    &all("--accept-orc-prefix-rewrite"),
                    snapshot_root.as_deref(),
                )?;
                report
            }
        };
        Ok(report)
    })();
    let ingest_report = match ingest_outcome {
        Ok(report) => report,
        Err(error) => fail!(error, 2),
    };
    print_ingest_receipt(&ingest_report, &archive);
    ingest_json = Some(ingest_report.to_json());

    // Stage 2: summarize.
    let default_model = std::env::var("WRKVIZ_MODEL").unwrap_or_else(|_| "gpt-5.5".to_string());
    let default_effort =
        std::env::var("WRKVIZ_REASONING_EFFORT").unwrap_or_else(|_| "medium".to_string());
    let reasoning_effort = Some(get("--reasoning-effort").unwrap_or(default_effort));
    let service_tier = get("--service-tier");
    let summarize_outcome: Result<crate::summarize_pipeline::SummarizeReport, (String, bool)> =
        (|| {
            let model = match get("--model") {
                None => {
                    if backend == "claude" {
                        return Err((
                            "--model is required when --backend=claude".to_string(),
                            false,
                        ));
                    }
                    if backend == "muse" {
                        crate::muse_backend::DEFAULT_MUSE_MODEL.to_string()
                    } else {
                        default_model.clone()
                    }
                }
                Some(raw) => {
                    let model = crate::summarize_core::py_trim(&raw).to_string();
                    if model.is_empty() {
                        return Err(("--model must not be empty".to_string(), false));
                    }
                    model
                }
            };
            let rollup_model = resolve_rollup_model(
                &backend,
                get("--model").is_none(),
                get("--rollup-model").as_deref(),
                &model,
            )
            .map_err(|error| (error, false))?;
            if backend_timeout.is_nan() || backend_timeout <= 0.0 {
                return Err((
                    "--backend-timeout must be a positive number of seconds".to_string(),
                    false,
                ));
            }
            crate::summarize_core::set_backend_timeout(Some(backend_timeout));
            let has_date_bound =
                get("--summary-start-date").is_some() || get("--summary-end-date").is_some();
            let summary_timezone = match get("--summary-timezone") {
                Some(value) => value,
                None => {
                    if has_date_bound {
                        crate::pipeline::load_archived_team(&archive, &team_slug)
                            .map_err(|error| (error, false))?
                            .display_timezone
                    } else {
                        "UTC".to_string()
                    }
                }
            };
            let summary_window = crate::window::parse_date_window(
                get("--summary-start-date").as_deref(),
                get("--summary-end-date").as_deref(),
                &summary_timezone,
                get("--summary-start-time").as_deref(),
                get("--summary-end-time").as_deref(),
            )
            .map_err(|error| (error, false))?;
            if let Some(budget) = budget_usd {
                if budget.is_nan() || budget < 0.0 {
                    return Err((
                        "--budget-usd must be a non-negative number".to_string(),
                        false,
                    ));
                }
            }
            let prices = match get("--price") {
                None => None,
                Some(raw) => Some(
                    crate::summary_budget::Prices::parse(&raw).map_err(|error| (error, false))?,
                ),
            };
            if budget_usd.is_some()
                && prices.is_none()
                && backend != "heuristic"
                && !crate::summary_budget::ZERO_RATED_BACKENDS.contains(&backend.as_str())
            {
                return Err((
                    "--budget-usd needs --price to turn token estimates into dollars".to_string(),
                    false,
                ));
            }
            let options = crate::summarize_pipeline::SummarizeOptions {
                max_workers: summary_workers.max(0) as usize,
                batch_size: summary_batch_size.max(0) as usize,
                name_batch_size: name_batch_size.max(0) as usize,
                phase_minutes,
                context_chars,
                transcript_chars,
                codex_command: vec![get("--codex-command").unwrap_or_else(|| "codex".to_string())],
                claude_command: vec![
                    get("--claude-command").unwrap_or_else(|| "claude".to_string())
                ],
                muse_command: vec![get("--muse-command").unwrap_or_else(|| "muse".to_string())],
                rollup_model: Some(rollup_model.clone()),
                reasoning_effort: reasoning_effort.clone(),
                service_tier: service_tier.clone(),
                summary_window,
                rollup_kinds: rollup_kinds.clone(),
                budget_usd,
                prices,
                // Only `summarize` offers --agent-scope; refresh always
                // summarizes every agent.
                agent_scope: crate::agent_scope::ALL_AGENTS.to_string(),
            };
            crate::summarize_pipeline::summarize_archive(
                &archive,
                &team_slug,
                &backend,
                &model,
                &options,
                &|plan| {
                    for line in plan.lines() {
                        println!("{line}");
                    }
                },
            )
            .map_err(|error| {
                let is_budget = error.is_budget();
                (error.message().to_string(), is_budget)
            })
        })();
    let summary_report = match summarize_outcome {
        Ok(report) => report,
        Err((error, is_budget)) => {
            if crate::summarize_core::interrupted() {
                let interruption = "interrupted by user";
                if let Ok(run_path) = crate::pipeline::record_run_full(
                    &archive,
                    &crate::pipeline::RunReceipt {
                        command: &command,
                        started_at: &started,
                        status: "interrupted",
                        team_slug: &team_slug,
                        error: Some(interruption),
                        team_slugs: &[],
                        mechanical: None,
                        ingest: ingest_json.clone(),
                    },
                    None,
                    None,
                ) {
                    eprintln!("run metadata: {}", run_path.display());
                }
                eprintln!("wrkviz: {interruption}");
                return 130;
            }
            fail!(error, if is_budget { 3 } else { 2 })
        }
    };
    print_summaries(&summary_report);
    summaries_json = Some(summary_report.to_json_obj());

    // Stage 3: build.
    let build_outcome = crate::build_pipeline::build_archive(
        &archive,
        &team_slug,
        phase_minutes,
        None,
        &[],
        None,
        true,
        true,
    );
    let build_report = match build_outcome {
        Ok(report) => report,
        Err(error) => fail!(error, 2),
    };
    println!(
        "build: {} tracks, {} phases, {} edges, {} Markdown files; {} presentation files changed",
        build_report.agents,
        build_report.phases,
        build_report.edges,
        build_report.summary_files,
        build_report.files_changed
    );
    if let Ok(root) = crate::summarize_pipeline::summary_root(&archive, &team_slug) {
        let state = crate::summary_budget::load_state(&root);
        if let Some(warning) = crate::summary_budget::partial_warning(state.as_ref()) {
            eprintln!("wrkviz: warning: {warning}");
        }
    }
    build_json = Some(build_report.to_json_obj());

    // Stage 4: optional GitHub metadata, then rebuild.
    if flags.contains("--github-metadata") {
        let fetched_at = crate::pipeline::utc_now();
        let github_report = match crate::github_enrich::enrich_pull_request_metadata(
            &archive,
            &team_slug,
            github_timeout,
            &fetched_at,
        ) {
            Ok(report) => report,
            Err(error) => fail!(error, 2),
        };
        println!(
            "github metadata: {} evidenced references / {} distinct pulls; {} fetched, {} unchanged, {} failed; cache {}",
            github_report.references,
            github_report.distinct_pulls,
            github_report.fetched,
            github_report.not_modified,
            github_report.failures.len(),
            github_report.cache_path
        );
        let rebuild = match crate::build_pipeline::build_archive(
            &archive,
            &team_slug,
            phase_minutes,
            None,
            &[],
            None,
            true,
            true,
        ) {
            Ok(report) => report,
            Err(error) => fail!(error, 2),
        };
        println!(
            "rebuild: {} presentation files changed after GitHub metadata",
            rebuild.files_changed
        );
        build_json = Some(rebuild.to_json_obj());
        if !github_report.failures.is_empty() {
            fail!(
                format!(
                    "GitHub metadata refresh had failures (successful records were retained): {}",
                    github_report.failures.join("; ")
                ),
                2
            );
        }
    }

    match crate::pipeline::record_run_full(
        &archive,
        &crate::pipeline::RunReceipt {
            command: &command,
            started_at: &started,
            status: "completed",
            team_slug: &team_slug,
            error: None,
            team_slugs: &[],
            mechanical: None,
            ingest: ingest_json,
        },
        summaries_json,
        build_json,
    ) {
        Ok(run_path) => {
            println!("run metadata: {}", run_path.display());
            println!("open: cd {} && make serve", archive.display());
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_github_metadata(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{GITHUB_METADATA_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--team", "--phase-minutes", "--github-timeout"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let candidates: Vec<&str> = VALUE_OPTIONS
            .iter()
            .copied()
            .filter(|name| {
                head == *name
                    || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
            })
            .collect();
        if candidates.len() > 1 && !candidates.contains(&head) {
            return argparse_error(
                GITHUB_METADATA_USAGE,
                "wrkviz github-metadata",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let Some(name) = candidates.first() else {
            return argparse_error(
                GITHUB_METADATA_USAGE,
                "wrkviz github-metadata",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = *name;
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            GITHUB_METADATA_USAGE,
                            "wrkviz github-metadata",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name.to_string()).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let missing: Vec<&str> = ["--output", "--team"]
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            GITHUB_METADATA_USAGE,
            "wrkviz github-metadata",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    let phase_minutes: i64 = match get("--phase-minutes") {
        None => 30,
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    GITHUB_METADATA_USAGE,
                    "wrkviz github-metadata",
                    &format!(
                        "argument --phase-minutes: invalid int value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let github_timeout: f64 = match get("--github-timeout") {
        None => crate::github_metadata::DEFAULT_TIMEOUT_SECONDS,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    GITHUB_METADATA_USAGE,
                    "wrkviz github-metadata",
                    &format!(
                        "argument --github-timeout: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let archive = cli_path(&get("--output").unwrap());
    let team_slug = get("--team").unwrap();
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "github-metadata".to_string()];
    command.extend(args.iter().cloned());
    let fetched_at = crate::pipeline::utc_now();
    let enrich = crate::github_enrich::enrich_pull_request_metadata(
        &archive,
        &team_slug,
        github_timeout,
        &fetched_at,
    );
    let github_report = match enrich {
        Ok(report) => report,
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run_build(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                None,
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            return 2;
        }
    };
    println!(
        "github metadata: {} evidenced references / {} distinct pulls; {} fetched, {} unchanged, {} failed; cache {}",
        github_report.references,
        github_report.distinct_pulls,
        github_report.fetched,
        github_report.not_modified,
        github_report.failures.len(),
        github_report.cache_path
    );
    let outcome = crate::build_pipeline::build_archive(
        &archive,
        &team_slug,
        phase_minutes,
        None,
        &[],
        None,
        true,
        true,
    );
    let failure_error = if github_report.failures.is_empty() {
        None
    } else {
        Some(format!(
            "GitHub metadata refresh had failures (successful records were retained): {}",
            github_report.failures.join("; ")
        ))
    };
    match outcome {
        Ok(report) => {
            println!(
                "rebuild: {} presentation files changed after GitHub metadata",
                report.files_changed
            );
            let build_json = report.to_json_obj();
            if let Some(error) = &failure_error {
                if let Ok(run_path) = crate::pipeline::record_run_build(
                    &archive,
                    &crate::pipeline::RunReceipt {
                        command: &command,
                        started_at: &started,
                        status: "failed",
                        team_slug: &team_slug,
                        error: Some(error),
                        team_slugs: &[],
                        mechanical: None,
                        ingest: None,
                    },
                    Some(build_json),
                ) {
                    eprintln!("run metadata: {}", run_path.display());
                }
                eprintln!("wrkviz: {error}");
                return 2;
            }
            match crate::pipeline::record_run_build(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "completed",
                    team_slug: &team_slug,
                    error: None,
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                Some(build_json),
            ) {
                Ok(run_path) => {
                    println!("run metadata: {}", run_path.display());
                    println!("open: cd {} && make serve", archive.display());
                    0
                }
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    2
                }
            }
        }
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run_build(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                None,
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_migrate_snapshots(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{MIGRATE_SNAPSHOTS_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--snapshot-root", "--format"];
    const FLAG_OPTIONS: &[&str] = &["--move", "--copy"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut flags: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let resolve = |set: &[&str]| -> Vec<String> {
            set.iter()
                .copied()
                .filter(|name| {
                    head == *name
                        || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
                })
                .map(str::to_string)
                .collect()
        };
        let value_candidates = resolve(VALUE_OPTIONS);
        let flag_candidates = resolve(FLAG_OPTIONS);
        if explicit.is_none() && flag_candidates.len() == 1 {
            flags.insert(flag_candidates[0].clone());
            index += 1;
            continue;
        }
        if value_candidates.len() > 1 && !value_candidates.contains(&head.to_string()) {
            return argparse_error(
                MIGRATE_SNAPSHOTS_USAGE,
                "wrkviz migrate-snapshots",
                &format!(
                    "ambiguous option: {head} could match {}",
                    value_candidates.join(", ")
                ),
            );
        }
        let Some(name) = value_candidates.first() else {
            return argparse_error(
                MIGRATE_SNAPSHOTS_USAGE,
                "wrkviz migrate-snapshots",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = name.clone();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            MIGRATE_SNAPSHOTS_USAGE,
                            "wrkviz migrate-snapshots",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    if get("--output").is_none() {
        return argparse_error(
            MIGRATE_SNAPSHOTS_USAGE,
            "wrkviz migrate-snapshots",
            "the following arguments are required: --output",
        );
    }
    let format = get("--format").unwrap_or_else(|| "text".to_string());
    if format != "text" && format != "json" {
        return argparse_error(
            MIGRATE_SNAPSHOTS_USAGE,
            "wrkviz migrate-snapshots",
            &format!("argument --format: invalid choice: '{format}' (choose from 'text', 'json')"),
        );
    }
    let archive = cli_path(&get("--output").unwrap());
    let requested = get("--snapshot-root").map(|raw| cli_path(&raw));
    let outcome = (|| -> Result<crate::snapshot_store::SnapshotMigrationResult, String> {
        let _lock = crate::pipeline::archive_writer_lock(&archive)?;
        crate::snapshot_store::migrate_snapshots(
            &archive,
            requested.as_deref(),
            flags.contains("--move"),
            flags.contains("--copy"),
        )
    })();
    match outcome {
        Ok(result) => {
            if format == "json" {
                print!("{}", crate::json::dump_canonical(&result.to_json_obj()));
            } else {
                print!(
                    "{}",
                    crate::snapshot_store::format_snapshot_migration_report(
                        &result,
                        flags.contains("--move"),
                    )
                );
            }
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_gc(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{GC_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--format"];
    const FLAG_OPTIONS: &[&str] = &["--delete", "--empty-trash"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut flags: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut extras: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let resolve = |set: &[&str]| -> Vec<String> {
            set.iter()
                .copied()
                .filter(|name| {
                    head == *name
                        || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
                })
                .map(str::to_string)
                .collect()
        };
        let value_candidates = resolve(VALUE_OPTIONS);
        let flag_candidates = resolve(FLAG_OPTIONS);
        if explicit.is_some() {
            if flag_candidates.contains(&head.to_string()) {
                return argparse_error(
                    GC_USAGE,
                    "wrkviz gc",
                    &format!("argument {head}: ignored explicit argument {explicit:?}"),
                );
            }
            if value_candidates.len() > 1 {
                return argparse_error(
                    GC_USAGE,
                    "wrkviz gc",
                    &format!(
                        "ambiguous option: {head} could match {}",
                        value_candidates.join(", ")
                    ),
                );
            }
        }
        if flag_candidates.len() == 1 && head.len() > 2 {
            flags.insert(flag_candidates[0].clone());
            index += 1;
            continue;
        }
        if value_candidates.len() > 1 && !value_candidates.contains(&head.to_string()) {
            return argparse_error(
                GC_USAGE,
                "wrkviz gc",
                &format!(
                    "ambiguous option: {head} could match {}",
                    value_candidates.join(", ")
                ),
            );
        }
        let Some(name) = value_candidates.first() else {
            extras.push(arg.clone());
            index += 1;
            continue;
        };
        let name = name.clone();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            GC_USAGE,
                            "wrkviz gc",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    if get("--output").is_none() {
        return argparse_error(
            GC_USAGE,
            "wrkviz gc",
            "the following arguments are required: --output",
        );
    }
    let format = get("--format").unwrap_or_else(|| "text".to_string());
    if !matches!(format.as_str(), "text" | "json") {
        return argparse_error(
            GC_USAGE,
            "wrkviz gc",
            &format!(
                "argument --format: invalid choice: {} (choose from 'text', 'json')",
                crate::json::py_repr_str(&format)
            ),
        );
    }
    if !extras.is_empty() {
        eprintln!(
            "usage: wrkviz [-h] [--version] [--userguide]\n              {{quickstart,ingest-project,ingest,ingest-claude,ingest-claude-history,ingest-muse,ingest-orc,summarize,summarize-project,build,extract-transcripts,export,refresh,github-metadata,refresh-claude,refresh-orc,serve,inspect,gc,migrate-build-state,migrate-snapshots,audit-glossary,audit-losslessness,query,responsiveness,discover-agents}}\n              ...\nwrkviz: error: unrecognized arguments: {}",
            extras.join(" ")
        );
        return 2;
    }
    let root = cli_path(&get("--output").unwrap());
    match crate::gc::collect(
        &root,
        flags.contains("--delete"),
        flags.contains("--empty-trash"),
    ) {
        Ok(report) => match crate::gc::format_gc_report(&report, &format) {
            Ok(text) => {
                print!("{text}");
                0
            }
            Err(error) => {
                eprintln!("wrkviz: {error}");
                2
            }
        },
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_export(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{EXPORT_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &[
        "--archive",
        "--output",
        "--team",
        "--phase-minutes",
        "--start-date",
        "--start-time",
        "--end-date",
        "--end-time",
        "--timezone",
        "--rollup-kind",
    ];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let candidates: Vec<&str> = VALUE_OPTIONS
            .iter()
            .copied()
            .filter(|name| {
                head == *name
                    || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
            })
            .collect();
        if candidates.len() > 1 && !candidates.contains(&head) {
            return argparse_error(
                EXPORT_USAGE,
                "wrkviz export",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let Some(name) = candidates.first() else {
            return argparse_error(
                EXPORT_USAGE,
                "wrkviz export",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = *name;
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            EXPORT_USAGE,
                            "wrkviz export",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name.to_string()).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let get_all = |name: &str| values.get(name).cloned().unwrap_or_default();
    let missing: Vec<&str> = ["--archive", "--output", "--team"]
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            EXPORT_USAGE,
            "wrkviz export",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    if get("--start-date").is_some() && get("--start-time").is_some() {
        return argparse_error(
            EXPORT_USAGE,
            "wrkviz export",
            "argument --start-time: not allowed with argument --start-date",
        );
    }
    if get("--end-date").is_some() && get("--end-time").is_some() {
        return argparse_error(
            EXPORT_USAGE,
            "wrkviz export",
            "argument --end-time: not allowed with argument --end-date",
        );
    }
    let rollup_kinds = get_all("--rollup-kind");
    for kind in &rollup_kinds {
        if !matches!(
            kind.as_str(),
            "hourly" | "daily" | "weekly" | "monthly" | "quarterly"
        ) {
            return argparse_error(
                EXPORT_USAGE,
                "wrkviz export",
                &format!(
                    "argument --rollup-kind: invalid choice: {} (choose from 'hourly', 'daily', 'weekly', 'monthly', 'quarterly')",
                    crate::json::py_repr_str(kind)
                ),
            );
        }
    }
    let phase_minutes: i64 = match get("--phase-minutes") {
        None => 30,
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    EXPORT_USAGE,
                    "wrkviz export",
                    &format!(
                        "argument --phase-minutes: invalid int value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let archive = cli_path(&get("--archive").unwrap());
    let target = cli_path(&get("--output").unwrap());
    let team_slugs = get_all("--team");
    let team_slug = team_slugs[0].clone();
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "export".to_string()];
    command.extend(args.iter().cloned());

    let selection =
        (|| -> Result<(Option<crate::window::DateWindow>, Vec<String>, String), String> {
            let mut zones = std::collections::BTreeSet::new();
            for slug in &team_slugs {
                zones.insert(crate::pipeline::load_archived_team(&archive, slug)?.display_timezone);
            }
            let timezone_name = match get("--timezone") {
                Some(name) => name,
                None => {
                    if zones.len() != 1 {
                        return Err(
                        "teams use different display timezones; pass --timezone for one shared axis"
                            .to_string(),
                    );
                    }
                    zones.into_iter().next().unwrap_or_default()
                }
            };
            let window = crate::window::parse_date_window(
                get("--start-date").as_deref(),
                get("--end-date").as_deref(),
                &timezone_name,
                get("--start-time").as_deref(),
                get("--end-time").as_deref(),
            )?;
            let kinds = if rollup_kinds.is_empty() {
                ["daily", "weekly", "monthly", "quarterly"]
                    .iter()
                    .map(|item| item.to_string())
                    .collect()
            } else {
                rollup_kinds.clone()
            };
            Ok((window, kinds, timezone_name))
        })();

    let outcome = selection.and_then(|(window, kinds, timezone_name)| {
        if team_slugs.len() == 1 {
            crate::build_pipeline::build_archive(
                &archive,
                &team_slug,
                phase_minutes,
                window.as_ref(),
                &kinds,
                Some(&target),
                true,
                true,
            )
            .map(|report| {
                (
                    report.to_json_obj(),
                    1,
                    report.agents,
                    report.phases,
                    report.rollups,
                    report.files_changed,
                )
            })
        } else {
            crate::multi_team::build_combined_archive(
                &archive,
                &team_slugs,
                &target,
                &timezone_name,
                phase_minutes,
                window.as_ref(),
                &kinds,
            )
            .map(|report| {
                (
                    report.to_json_obj(),
                    report.teams,
                    report.agents,
                    report.phases,
                    report.rollups,
                    report.files_changed,
                )
            })
        }
    });
    match outcome {
        Ok((build_json, team_count, agents, phases, rollups, files_changed)) => {
            let mechanical = {
                let mut website = serde_json::Map::new();
                website.insert("schema_version".into(), 1.into());
                website.insert("model_calls".into(), 0.into());
                website.insert("model_tokens".into(), 0.into());
                website.insert("website_build_performed".into(), true.into());
                let mut outer = serde_json::Map::new();
                outer.insert("website_export".into(), serde_json::Value::Object(website));
                serde_json::Value::Object(outer)
            };
            println!(
                "export: {team_count} team(s), {agents} tracks, {phases} phases, {rollups} rollups; {files_changed} files changed"
            );
            match crate::pipeline::record_run_build(
                &target,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "completed",
                    team_slug: &team_slug,
                    error: None,
                    team_slugs: &team_slugs,
                    mechanical: Some(mechanical.clone()),
                    ingest: None,
                },
                Some(build_json),
            ) {
                Ok(run_path) => {
                    println!("run metadata: {}", run_path.display());
                    println!("open: cd {} && make serve", target.display());
                    0
                }
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    2
                }
            }
        }
        Err(error) => {
            let mechanical = {
                let mut website = serde_json::Map::new();
                website.insert("schema_version".into(), 1.into());
                website.insert("model_calls".into(), 0.into());
                website.insert("model_tokens".into(), 0.into());
                website.insert("website_build_performed".into(), false.into());
                let mut outer = serde_json::Map::new();
                outer.insert("website_export".into(), serde_json::Value::Object(website));
                serde_json::Value::Object(outer)
            };
            if let Ok(run_path) = crate::pipeline::record_run_build(
                &target,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &team_slugs,
                    mechanical: Some(mechanical),
                    ingest: None,
                },
                None,
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_build(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{BUILD_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &["--output", "--team", "--phase-minutes"];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let candidates: Vec<&str> = VALUE_OPTIONS
            .iter()
            .copied()
            .filter(|name| {
                head == *name
                    || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
            })
            .collect();
        if candidates.len() > 1 && !candidates.contains(&head) {
            return argparse_error(
                BUILD_USAGE,
                "wrkviz build",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let Some(name) = candidates.first() else {
            return argparse_error(
                BUILD_USAGE,
                "wrkviz build",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let name = *name;
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            BUILD_USAGE,
                            "wrkviz build",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name.to_string()).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let missing: Vec<&str> = ["--output", "--team"]
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            BUILD_USAGE,
            "wrkviz build",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    let phase_minutes: i64 = match get("--phase-minutes") {
        None => 30,
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    BUILD_USAGE,
                    "wrkviz build",
                    &format!(
                        "argument --phase-minutes: invalid int value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let output = get("--output").unwrap();
    let team_slug = get("--team").unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "build".to_string()];
    command.extend(args.iter().cloned());

    let outcome = crate::build_pipeline::build_archive(
        &archive,
        &team_slug,
        phase_minutes,
        None,
        &[],
        None,
        true,
        true,
    );
    match outcome {
        Ok(report) => {
            println!(
                "build: {} tracks, {} phases, {} edges, {} Markdown files; {} presentation files changed",
                report.agents, report.phases, report.edges, report.summary_files, report.files_changed
            );
            if let Ok(root) = crate::summarize_pipeline::summary_root(&archive, &team_slug) {
                let state = crate::summary_budget::load_state(&root);
                if let Some(warning) = crate::summary_budget::partial_warning(state.as_ref()) {
                    eprintln!("wrkviz: warning: {warning}");
                }
            }
            let build_json = report.to_json_obj();
            match crate::pipeline::record_run_build(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "completed",
                    team_slug: &team_slug,
                    error: None,
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                Some(build_json),
            ) {
                Ok(run_path) => {
                    println!("run metadata: {}", run_path.display());
                    println!("open: cd {} && make serve", archive.display());
                    0
                }
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    2
                }
            }
        }
        Err(error) => {
            if let Ok(run_path) = crate::pipeline::record_run_build(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                None,
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

/// One backend call's time limit when `--backend-timeout` is omitted, as in the Python edition.
const DEFAULT_BACKEND_TIMEOUT_SECONDS: f64 = 900.0;

/// The calendar-rollup model: `--rollup-model`, else the muse rollup default when muse runs
/// without `--model`, else the run's model.
fn resolve_rollup_model(
    backend: &str,
    model_omitted: bool,
    raw: Option<&str>,
    model: &str,
) -> Result<String, String> {
    match raw {
        None if backend == "muse" && model_omitted => {
            Ok(crate::muse_backend::DEFAULT_MUSE_ROLLUP_MODEL.to_string())
        }
        None => Ok(model.to_string()),
        Some(raw) => {
            let rollup_model = crate::summarize_core::py_trim(raw);
            if rollup_model.is_empty() {
                return Err("--rollup-model must not be empty".to_string());
            }
            Ok(rollup_model.to_string())
        }
    }
}

fn print_plan_lines(plan: &crate::summary_budget::SummaryPlan) {
    for line in plan.lines() {
        println!("{line}");
    }
    if let Some(selection) = plan
        .request
        .as_ref()
        .and_then(|request| request.get("agent_scope_selection"))
    {
        if let Ok(description) = crate::agent_scope::describe_selection(selection) {
            println!("  {description}");
        }
    }
}

fn run_summarize_project(args: &[String]) -> u8 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{SUMMARIZE_PROJECT_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &[
        "--output",
        "--name",
        "--team",
        "--week",
        "--agent-scope",
        "--timezone",
        "--backend",
        "--model",
        "--rollup-model",
        "--reasoning-effort",
        "--service-tier",
        "--codex-command",
        "--claude-command",
        "--muse-command",
        "--backend-timeout",
    ];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut plan = false;
    let mut extras: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        if head == "--plan" {
            if let Some(value) = &explicit {
                return argparse_error(
                    SUMMARIZE_PROJECT_USAGE,
                    "wrkviz summarize-project",
                    &format!("argument --plan: ignored explicit argument '{value}'"),
                );
            }
            plan = true;
            index += 1;
            continue;
        }
        let candidates: Vec<&str> = VALUE_OPTIONS
            .iter()
            .copied()
            .filter(|name| {
                head == *name
                    || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
            })
            .collect();
        if candidates.len() > 1 && !candidates.contains(&head) {
            return argparse_error(
                SUMMARIZE_PROJECT_USAGE,
                "wrkviz summarize-project",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let exact = candidates.iter().find(|name| **name == head);
        let Some(name) = exact.or_else(|| candidates.first()) else {
            extras.push(arg.clone());
            index += 1;
            continue;
        };
        let name = (*name).to_string();
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            SUMMARIZE_PROJECT_USAGE,
                            "wrkviz summarize-project",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let missing: Vec<&str> = ["--output", "--name", "--team", "--week"]
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            SUMMARIZE_PROJECT_USAGE,
            "wrkviz summarize-project",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    if !extras.is_empty() {
        return argparse_error(
            SUMMARIZE_PROJECT_USAGE,
            "wrkviz summarize-project",
            &format!("unrecognized arguments: {}", extras.join(" ")),
        );
    }
    let backend = get("--backend").unwrap_or_else(|| "muse".to_string());
    if !matches!(backend.as_str(), "muse" | "codex" | "claude" | "heuristic") {
        return argparse_error(
            SUMMARIZE_PROJECT_USAGE,
            "wrkviz summarize-project",
            &format!(
                "argument --backend: invalid choice: {} (choose from 'muse', 'codex', 'claude', 'heuristic')",
                crate::json::py_repr_str(&backend)
            ),
        );
    }
    let agent_scope = get("--agent-scope").unwrap_or_else(|| "all".to_string());
    if !matches!(agent_scope.as_str(), "all" | "coordinator") {
        return argparse_error(
            SUMMARIZE_PROJECT_USAGE,
            "wrkviz summarize-project",
            &format!(
                "argument --agent-scope: invalid choice: {} (choose from 'all', 'coordinator')",
                crate::json::py_repr_str(&agent_scope)
            ),
        );
    }
    let backend_timeout: f64 = match get("--backend-timeout") {
        None => DEFAULT_BACKEND_TIMEOUT_SECONDS,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    SUMMARIZE_PROJECT_USAGE,
                    "wrkviz summarize-project",
                    &format!(
                        "argument --backend-timeout: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let outcome = (|| -> Result<Option<crate::project_rollup::ProjectWeeklyReport>, String> {
        let model = match get("--model") {
            None => {
                if backend == "claude" {
                    return Err("--model is required when --backend=claude".to_string());
                }
                if backend == "muse" {
                    crate::muse_backend::DEFAULT_MUSE_MODEL.to_string()
                } else {
                    std::env::var("WRKVIZ_MODEL").unwrap_or_else(|_| "gpt-5.5".to_string())
                }
            }
            Some(raw) => {
                let model = crate::summarize_core::py_trim(&raw).to_string();
                if model.is_empty() {
                    return Err("--model must not be empty".to_string());
                }
                model
            }
        };
        let rollup_model = resolve_rollup_model(
            &backend,
            get("--model").is_none(),
            get("--rollup-model").as_deref(),
            &model,
        )?;
        if backend_timeout.is_nan() || backend_timeout <= 0.0 {
            return Err("--backend-timeout must be a positive number of seconds".to_string());
        }
        let archive = cli_path(&get("--output").unwrap());
        let name = get("--name").unwrap();
        let teams = values.get("--team").cloned().unwrap_or_default();
        let week = get("--week").unwrap();
        let reasoning_effort = Some(get("--reasoning-effort").unwrap_or_else(|| {
            std::env::var("WRKVIZ_REASONING_EFFORT").unwrap_or_else(|_| "medium".to_string())
        }));
        let service_tier =
            crate::token_usage::resolve_service_tier(&backend, get("--service-tier").as_deref())?;
        if plan {
            let (inputs, cached) = crate::project_rollup::plan_project_weekly(
                &archive,
                &name,
                &teams,
                &week,
                &backend,
                &rollup_model,
                &agent_scope,
                reasoning_effort.as_deref(),
                service_tier.as_deref(),
            )?;
            println!("project weekly plan for {name} {week} ({agent_scope} scope):");
            for item in &inputs {
                println!("  input {}: {}", item.team_slug, item.rollup_path);
            }
            println!(
                "  technical weekly: {}; plain-language weekly follows it; backend={backend} model={rollup_model}",
                if cached { "cached" } else { "to generate" }
            );
            return Ok(None);
        }
        let mut command: Vec<String> = vec!["wrkviz".to_string(), "summarize-project".to_string()];
        command.extend(args.iter().cloned());
        let options = crate::project_rollup::ProjectWeeklyOptions {
            display_timezone: get("--timezone").unwrap_or_else(|| "UTC".to_string()),
            reasoning_effort,
            service_tier,
            codex_command: vec![get("--codex-command").unwrap_or_else(|| "codex".to_string())],
            claude_command: vec![get("--claude-command").unwrap_or_else(|| "claude".to_string())],
            muse_command: vec![get("--muse-command").unwrap_or_else(|| "muse".to_string())],
            backend_timeout_seconds: Some(backend_timeout),
            command,
        };
        crate::project_rollup::summarize_project_weekly(
            &archive,
            &name,
            &teams,
            &week,
            &backend,
            &rollup_model,
            &agent_scope,
            &options,
        )
        .map(Some)
    })();
    match outcome {
        Ok(None) => 0,
        Ok(Some(report)) => {
            println!(
                "project weekly {} {}: {} team inputs; {} cache hits, {} misses, {} backend calls",
                report.name,
                report.week,
                report.inputs.len(),
                report.cache_hits,
                report.cache_misses,
                report.backend_batches
            );
            for path in [
                &report.rollup_path,
                &report.technical_markdown,
                &report.plain_markdown,
            ] {
                println!("wrote: {}", path.display());
            }
            println!("run metadata: {}", report.run_path.display());
            0
        }
        Err(error) => {
            eprintln!("wrkviz: {error}");
            2
        }
    }
}

fn run_summarize(args: &[String]) -> u8 {
    crate::summarize_core::install_interrupt_handler();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{SUMMARIZE_HELP}");
        return 0;
    }
    const VALUE_OPTIONS: &[&str] = &[
        "--output",
        "--team",
        "--backend",
        "--model",
        "--rollup-model",
        "--reasoning-effort",
        "--service-tier",
        "--summary-workers",
        "--summary-batch-size",
        "--name-batch-size",
        "--phase-minutes",
        "--context-chars",
        "--transcript-chars",
        "--codex-command",
        "--claude-command",
        "--muse-command",
        "--backend-timeout",
        "--summary-start-date",
        "--summary-start-time",
        "--summary-end-date",
        "--summary-end-time",
        "--summary-timezone",
        "--rollup-kind",
        "--budget-usd",
        "--price",
        "--agent-scope",
    ];
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut plan = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (head, explicit) = match arg.split_once('=') {
            Some((head, value)) => (head, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let mut candidates: Vec<&str> = VALUE_OPTIONS
            .iter()
            .copied()
            .filter(|name| {
                head == *name
                    || (head.len() > 2 && head.starts_with("--") && name.starts_with(head))
            })
            .collect();
        if head == "--plan"
            || (head.len() > 2 && head.starts_with("--") && "--plan".starts_with(head))
        {
            candidates.push("--plan");
        }
        if candidates.len() > 1 && !candidates.contains(&head) {
            return argparse_error(
                SUMMARIZE_USAGE,
                "wrkviz summarize",
                &format!(
                    "ambiguous option: {head} could match {}",
                    candidates.join(", ")
                ),
            );
        }
        let plan_selected = candidates.contains(&"--plan") && !VALUE_OPTIONS.contains(&head);
        if plan_selected {
            if let Some(value) = &explicit {
                return argparse_error(
                    SUMMARIZE_USAGE,
                    "wrkviz summarize",
                    &format!("argument --plan: ignored explicit argument '{value}'"),
                );
            }
            plan = true;
            index += 1;
            continue;
        }
        let matched: Vec<&str> = candidates
            .into_iter()
            .filter(|name| *name != "--plan")
            .collect();
        // An exact name wins over longer names it prefixes (--backend vs --backend-timeout).
        let exact = matched.iter().find(|name| **name == head);
        let Some(name) = exact.or_else(|| matched.first()) else {
            return argparse_error(
                SUMMARIZE_USAGE,
                "wrkviz summarize",
                &format!("unrecognized arguments: {arg}"),
            );
        };
        let value = match explicit {
            Some(value) => value,
            None => {
                index += 1;
                match args.get(index) {
                    Some(value) => value.clone(),
                    None => {
                        return argparse_error(
                            SUMMARIZE_USAGE,
                            "wrkviz summarize",
                            &format!("argument {name}: expected one argument"),
                        )
                    }
                }
            }
        };
        values.entry(name.to_string()).or_default().push(value);
        index += 1;
    }
    let get = |name: &str| values.get(name).and_then(|items| items.last()).cloned();
    let missing: Vec<&str> = ["--output", "--team"]
        .into_iter()
        .filter(|name| get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return argparse_error(
            SUMMARIZE_USAGE,
            "wrkviz summarize",
            &format!(
                "the following arguments are required: {}",
                missing.join(", ")
            ),
        );
    }
    if get("--summary-start-date").is_some() && get("--summary-start-time").is_some() {
        return argparse_error(
            SUMMARIZE_USAGE,
            "wrkviz summarize",
            "argument --summary-start-time: not allowed with argument --summary-start-date",
        );
    }
    if get("--summary-end-date").is_some() && get("--summary-end-time").is_some() {
        return argparse_error(
            SUMMARIZE_USAGE,
            "wrkviz summarize",
            "argument --summary-end-time: not allowed with argument --summary-end-date",
        );
    }
    let parse_int = |name: &str, default: i64| -> Result<i64, u8> {
        match get(name) {
            None => Ok(default),
            Some(raw) => raw.parse::<i64>().map_err(|_| {
                argparse_error(
                    SUMMARIZE_USAGE,
                    "wrkviz summarize",
                    &format!(
                        "argument {name}: invalid int value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }),
        }
    };
    let summary_workers = match parse_int("--summary-workers", 3) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let summary_batch_size = match parse_int("--summary-batch-size", 6) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let name_batch_size = match parse_int("--name-batch-size", 12) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let phase_minutes = match parse_int("--phase-minutes", 30) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let context_chars = match parse_int("--context-chars", 8000) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let transcript_chars = match parse_int("--transcript-chars", 30000) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let budget_usd: Option<f64> = match get("--budget-usd") {
        None => None,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => Some(value),
            Err(_) => {
                return argparse_error(
                    SUMMARIZE_USAGE,
                    "wrkviz summarize",
                    &format!(
                        "argument --budget-usd: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let backend = get("--backend").unwrap_or_else(|| "muse".to_string());
    if !matches!(backend.as_str(), "muse" | "codex" | "claude" | "heuristic") {
        return argparse_error(
            SUMMARIZE_USAGE,
            "wrkviz summarize",
            &format!(
                "argument --backend: invalid choice: {} (choose from 'muse', 'codex', 'claude', 'heuristic')",
                crate::json::py_repr_str(&backend)
            ),
        );
    }
    let backend_timeout: f64 = match get("--backend-timeout") {
        None => DEFAULT_BACKEND_TIMEOUT_SECONDS,
        Some(raw) => match raw.parse::<f64>() {
            Ok(value) => value,
            Err(_) => {
                return argparse_error(
                    SUMMARIZE_USAGE,
                    "wrkviz summarize",
                    &format!(
                        "argument --backend-timeout: invalid float value: {}",
                        crate::json::py_repr_str(&raw)
                    ),
                )
            }
        },
    };
    let agent_scope = get("--agent-scope").unwrap_or_else(|| "all".to_string());
    if !matches!(agent_scope.as_str(), "all" | "coordinator") {
        return argparse_error(
            SUMMARIZE_USAGE,
            "wrkviz summarize",
            &format!(
                "argument --agent-scope: invalid choice: {} (choose from 'all', 'coordinator')",
                crate::json::py_repr_str(&agent_scope)
            ),
        );
    }
    // The coordinator-only tree writes under summary_scopes/coordinator/
    // (see crate::agent_scope); summary_data and the website stay untouched.
    let mut rollup_kinds: Vec<String> = values.get("--rollup-kind").cloned().unwrap_or_default();
    for kind in &rollup_kinds {
        if !matches!(
            kind.as_str(),
            "hourly" | "daily" | "weekly" | "monthly" | "quarterly"
        ) {
            return argparse_error(
                SUMMARIZE_USAGE,
                "wrkviz summarize",
                &format!(
                    "argument --rollup-kind: invalid choice: {} (choose from 'hourly', 'daily', 'weekly', 'monthly', 'quarterly')",
                    crate::json::py_repr_str(kind)
                ),
            );
        }
    }
    if rollup_kinds.is_empty() {
        rollup_kinds = ["daily", "weekly", "monthly", "quarterly"]
            .iter()
            .map(|item| item.to_string())
            .collect();
    }

    let output = get("--output").unwrap();
    let team_slug = get("--team").unwrap();
    let archive = cli_path(&output);
    let started = crate::pipeline::utc_now();
    let mut command: Vec<String> = vec!["wrkviz".to_string(), "summarize".to_string()];
    command.extend(args.iter().cloned());

    let default_model = std::env::var("WRKVIZ_MODEL").unwrap_or_else(|_| "gpt-5.5".to_string());
    let default_effort =
        std::env::var("WRKVIZ_REASONING_EFFORT").unwrap_or_else(|_| "medium".to_string());
    let reasoning_effort = Some(get("--reasoning-effort").unwrap_or(default_effort));
    let service_tier = get("--service-tier");

    let outcome: Result<Option<crate::summarize_pipeline::SummarizeReport>, (String, bool)> =
        (|| {
            let model = match get("--model") {
                None => {
                    if backend == "claude" {
                        return Err((
                            "--model is required when --backend=claude".to_string(),
                            false,
                        ));
                    }
                    if backend == "muse" {
                        crate::muse_backend::DEFAULT_MUSE_MODEL.to_string()
                    } else {
                        default_model.clone()
                    }
                }
                Some(raw) => {
                    let model = crate::summarize_core::py_trim(&raw).to_string();
                    if model.is_empty() {
                        return Err(("--model must not be empty".to_string(), false));
                    }
                    model
                }
            };
            let rollup_model = resolve_rollup_model(
                &backend,
                get("--model").is_none(),
                get("--rollup-model").as_deref(),
                &model,
            )
            .map_err(|error| (error, false))?;
            if backend_timeout.is_nan() || backend_timeout <= 0.0 {
                return Err((
                    "--backend-timeout must be a positive number of seconds".to_string(),
                    false,
                ));
            }
            crate::summarize_core::set_backend_timeout(Some(backend_timeout));
            let has_date_bound =
                get("--summary-start-date").is_some() || get("--summary-end-date").is_some();
            let summary_timezone = match get("--summary-timezone") {
                Some(value) => value,
                None => {
                    if has_date_bound {
                        crate::pipeline::load_archived_team(&archive, &team_slug)
                            .map_err(|error| (error, false))?
                            .display_timezone
                    } else {
                        "UTC".to_string()
                    }
                }
            };
            let summary_window = crate::window::parse_date_window(
                get("--summary-start-date").as_deref(),
                get("--summary-end-date").as_deref(),
                &summary_timezone,
                get("--summary-start-time").as_deref(),
                get("--summary-end-time").as_deref(),
            )
            .map_err(|error| (error, false))?;
            if let Some(budget) = budget_usd {
                if budget.is_nan() || budget < 0.0 {
                    return Err((
                        "--budget-usd must be a non-negative number".to_string(),
                        false,
                    ));
                }
            }
            let prices = match get("--price") {
                None => None,
                Some(raw) => Some(
                    crate::summary_budget::Prices::parse(&raw).map_err(|error| (error, false))?,
                ),
            };
            if budget_usd.is_some()
                && prices.is_none()
                && backend != "heuristic"
                && !crate::summary_budget::ZERO_RATED_BACKENDS.contains(&backend.as_str())
            {
                return Err((
                    "--budget-usd needs --price to turn token estimates into dollars".to_string(),
                    false,
                ));
            }
            let options = crate::summarize_pipeline::SummarizeOptions {
                max_workers: summary_workers.max(0) as usize,
                batch_size: summary_batch_size.max(0) as usize,
                name_batch_size: name_batch_size.max(0) as usize,
                phase_minutes,
                context_chars,
                transcript_chars,
                codex_command: vec![get("--codex-command").unwrap_or_else(|| "codex".to_string())],
                claude_command: vec![
                    get("--claude-command").unwrap_or_else(|| "claude".to_string())
                ],
                muse_command: vec![get("--muse-command").unwrap_or_else(|| "muse".to_string())],
                rollup_model: Some(rollup_model.clone()),
                reasoning_effort: reasoning_effort.clone(),
                service_tier: service_tier.clone(),
                summary_window,
                rollup_kinds: rollup_kinds.clone(),
                budget_usd,
                prices,
                agent_scope: agent_scope.clone(),
            };
            if plan {
                let plan = crate::summarize_pipeline::plan_summaries(
                    &archive, &team_slug, &backend, &model, &options,
                )
                .map_err(|error| (error, false))?;
                print_plan_lines(&plan);
                if plan.over_budget() {
                    // _PlanOverBudget: exit 3 with no run record.
                    return Err((String::new(), true));
                }
                return Ok(None);
            }
            let report = crate::summarize_pipeline::summarize_archive(
                &archive,
                &team_slug,
                &backend,
                &model,
                &options,
                &|plan| print_plan_lines(plan),
            )
            .map_err(|error| {
                let is_budget = error.is_budget();
                (error.message().to_string(), is_budget)
            })?;
            Ok(Some(report))
        })();

    match outcome {
        Ok(None) => {
            // --plan records no run.
            0
        }
        Ok(Some(report)) => {
            print_summaries(&report);
            let summaries_json = report.to_json_obj();
            match crate::pipeline::record_run_summaries(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "completed",
                    team_slug: &team_slug,
                    error: None,
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                Some(summaries_json),
            ) {
                Ok(run_path) => {
                    println!("run metadata: {}", run_path.display());
                    0
                }
                Err(error) => {
                    eprintln!("wrkviz: {error}");
                    2
                }
            }
        }
        Err((error, is_budget)) => {
            if crate::summarize_core::interrupted() {
                let interruption = "interrupted by user";
                if let Ok(run_path) = crate::pipeline::record_run_summaries(
                    &archive,
                    &crate::pipeline::RunReceipt {
                        command: &command,
                        started_at: &started,
                        status: "interrupted",
                        team_slug: &team_slug,
                        error: Some(interruption),
                        team_slugs: &[],
                        mechanical: None,
                        ingest: None,
                    },
                    None,
                ) {
                    eprintln!("run metadata: {}", run_path.display());
                }
                eprintln!("wrkviz: {interruption}");
                return 130;
            }
            if plan && error.is_empty() && is_budget {
                return 3;
            }
            if let Ok(run_path) = crate::pipeline::record_run_summaries(
                &archive,
                &crate::pipeline::RunReceipt {
                    command: &command,
                    started_at: &started,
                    status: "failed",
                    team_slug: &team_slug,
                    error: Some(&error),
                    team_slugs: &[],
                    mechanical: None,
                    ingest: None,
                },
                None,
            ) {
                eprintln!("run metadata: {}", run_path.display());
            }
            eprintln!("wrkviz: {error}");
            if is_budget {
                3
            } else {
                2
            }
        }
    }
}

fn print_summaries(report: &crate::summarize_pipeline::SummarizeReport) {
    let tier = report.service_tier.as_deref().unwrap_or("unspecified");
    println!(
        "summarize ({} / {} / tier={tier}): {} phases + {} hindsight agent names + {} calendar periods × 2 summary audiences; cache {} hit / {} miss in {} backend batch(es); {} project overview + {} glossary definitions; catalog {} immutable artifacts",
        report.backend,
        report.model,
        report.phases,
        report.agent_names,
        report.rollups,
        report.cache_hits,
        report.cache_misses,
        report.backend_batches,
        report.project_overviews,
        report.glossary_definitions,
        report.catalog_artifacts
    );
    if let Some(selection) = &report.agent_scope_selection {
        println!("{}", selection.describe());
    }
    if report.carried_forward_rollups != 0 {
        println!(
            "rollups carried forward: {} (what they summarize is unchanged; only earlier periods they read as context changed)",
            report.carried_forward_rollups
        );
    }
    println!(
        "{}",
        usage_line(
            "tokens newly spent",
            &report.newly_spent_usage,
            report.newly_spent_unknown_receipts
        )
    );
    println!(
        "{}",
        usage_line(
            "tokens behind returned cached artifacts",
            &report.artifact_generation_usage,
            report.artifact_generation_unknown_receipts
        )
    );
    if report.unknown_legacy_artifacts != 0 {
        println!(
            "token accounting: {} legacy artifact(s) have no usage receipt",
            report.unknown_legacy_artifacts
        );
    }
}

fn usage_line(
    label: &str,
    usage: &crate::token_usage::TokenUsage,
    unknown_receipts: i64,
) -> String {
    format!(
        "{label}: input={}, cached_input={}, cache_write_input={}, output={}, reasoning_output={}, total={}; unknown_receipts={unknown_receipts}",
        usage.input_tokens,
        usage.cached_input_tokens,
        usage.cache_write_input_tokens,
        usage.output_tokens,
        usage.reasoning_output_tokens,
        usage.total_tokens()
    )
}
