//! Command-line entry point: argument parsing, help, and dispatch.

use crate::daemon;
use crate::history;
use crate::model::{Status, PROVIDERS};
use crate::pace_config::{LanesInput, PaceConfig};
use crate::pace_report;
use crate::paths::{cache_dir, process_env, CachePaths};
use crate::poll::{step, PollOptions};
use crate::report;
use crate::timefmt::{human_duration, parse_duration, parse_iso8601, rfc3339_utc};
use std::ffi::OsString;
use std::path::PathBuf;

/// Exit status for bad arguments.
pub const EXIT_USAGE: i32 = 64;
/// Exit status when a step could not run (cache directory unusable and similar).
pub const EXIT_SOFTWARE: i32 = 70;
/// Exit status when the daemon is already running.
pub const EXIT_BUSY: i32 = 75;

/// Default `--max-age` for `status`: a sample younger than this is reused instead of polling.
pub const DEFAULT_MAX_AGE: i64 = 120;

const HELP: &str = "\
agent-usage: plan usage, reset times and burn rate for the Claude Code, Codex and Antigravity CLIs

Reads how much of each subscription's plan windows (Claude's 5-hour session and weekly
windows, Codex's 5-hour and weekly windows, Antigravity's 5-hour and weekly windows) is used
and when each resets, from the same structured sources the CLIs' own status commands use. No
model call, no session, no tokens. Every reading is appended to a history file, and each report
adds burn rates over the last 15 minutes, 1 hour, 3 hours and 24 hours, plus a projection of
when a window would fill. Local token use is reported too, from Claude Code transcripts and
Codex's thread totals, including on hosts that have no plan limits (API keys, cloud providers,
gateways).

USAGE
  agent-usage [status] [--json | --line] [--provider P] [--max-age DUR | --cached] [--no-tokens]
  agent-usage poll [--json] [--provider P]
  agent-usage daemon [--interval DUR] [--once | --detach [--json]]
  agent-usage daemon status [--json]
  agent-usage daemon stop [--dry-run] [--json]
  agent-usage history [--provider P] [--since DUR] [--json]
  agent-usage pace [--config FILE] [--lanes FILE] [--lines | --json] [--now TS] [--history FILE ...]
  agent-usage path [--json]
  agent-usage quickstart | userguide | help [COMMAND] | --help | -h
  agent-usage version [--json] | --version [--json]

SUBCOMMANDS
  status      (default) Report current meters, burn rates and local token windows. Polls a
              provider only when its newest sample is older than --max-age.
  poll        Read every selected provider now, append to the history, print the samples.
  daemon      Poll every --interval in the foreground until SIGTERM/SIGINT; one daemon per
              cache directory. `daemon status` and `daemon stop` manage a running one.
  history     Print stored samples.
  pace        Compute multi-bucket day-6 deadlines, next-agent bucket pick, no-gap ceiling,
              finish floor and ideal jog pace from sample history.
  path        Print the cache directory.
  quickstart  One-screen introduction.   userguide  Full reference.
  version     The version and the commit this binary was built from.

OPTIONS
  --json          Machine-readable output, and nothing else on stdout. A failure prints one
                  agent-usage-error/v1 document there instead, with the words on stderr.
                  The foreground daemon and the guides don't take it, since they print a
                  log and a document rather than an answer.
  --dry-run       daemon stop: say which daemon would get SIGTERM, and send nothing.
  --line          status: one line (meters, burn per hour, reset, 1 h tokens), for status
                  lines and agents that want the gist in few tokens.
  --lines         pace: print the PACE: block and triggered ACTION: lines (default for pace).
  --provider P    claude, codex, agy (alias: gemini) or all (default all). Repeatable; a
                  provider named twice, in any order, is still read once.
  --max-age DUR   status: reuse a sample younger than DUR instead of polling. Default 120s.
                  0 always polls.
  --cached        status: never poll; report from the history only.
  --no-tokens     status: skip the Claude transcript scan.
  --interval DUR  daemon: polling interval. Default 15m; at least 60s, with no top end
                  worth naming, since a huge one simply naps.
  --once          daemon: poll once and exit (for cron or systemd timers). A poll that
                  fails exits 70, because nobody reads a cron job's log.
  --detach        daemon: start in the background (new session, log in the cache
                  directory) and print its pid. The answer waits until the child holds
                  the lock and has written that pid, or fails saying why it died.
  --since DUR     history: how far back. Default 24h.
  --config FILE   pace: TOML or JSON pacing configuration (bucket caps, margin hours, default
                  lane rates, work classes, stale limit). Uses built-in 4-bucket defaults if
                  omitted.
  --lanes FILE    pace: JSON snapshot of active lanes, measured lane rates and optional lane
                  history for deriving measured points per lane-hour.
  --now TS        pace: override current time (Unix seconds or RFC 3339 timestamp). Default:
                  system clock.
  --history FILE  pace: read sample history from FILE instead of the default cache history.
                  Repeatable to merge multiple hosts sampling the same logins.
  DUR is seconds, or a number with s, m, h or d (90s, 15m, 3h, 1d).

FILES
  Cache directory: $AGENT_USAGE_DIR, else $XDG_CACHE_HOME/agent-usage, else
  ~/.cache/agent-usage. history.jsonl (samples), claude-transcripts.json (transcript index),
  daemon.pid, daemon.log. Claude's login: $CLAUDE_CONFIG_DIR/.credentials.json (default
  ~/.claude). Codex's home: $CODEX_HOME (default ~/.codex). Antigravity's config dir:
  $AGY_CONFIG_DIR (default ~/.gemini/antigravity-cli).

An option belongs to the command that reads it, so a line naming one anywhere else is bad
arguments and does no work: `poll --cached` doesn't poll, and `daemon --detach --once` doesn't
start a daemon that runs forever. The daemon always polls every provider, which is why it
doesn't take --provider.

EXIT STATUS
  0 report printed (even when a provider's usage is unknown: read the status field), 64 bad
  arguments, 70 cache or named file unusable, 75 daemon already running.

EXAMPLES
  agent-usage                       # human report, polling if older than 2 minutes
  agent-usage --json --cached       # what the daemon last saw, for scripts
  agent-usage daemon --detach       # keep a 15-minute history for burn rates
  agent-usage status --provider claude --max-age 0
  agent-usage pace --lines --config pace.toml --lanes lanes.json --history hostA.jsonl --history hostB.jsonl
";

/// Parsed command line.
#[derive(Debug, Clone, PartialEq)]
struct Args {
    command: String,
    sub: Option<String>,
    json: bool,
    line: bool,
    lines: bool,
    providers: Vec<&'static str>,
    max_age: Option<i64>,
    tokens: bool,
    interval: i64,
    once: bool,
    detach: bool,
    since: i64,
    config: Option<PathBuf>,
    lanes: Option<PathBuf>,
    now_override: Option<i64>,
    histories: Vec<PathBuf>,
    dry_run: bool,
}

fn parse_timestamp(text: &str) -> Option<i64> {
    let t = text.trim();
    if let Ok(secs) = t.parse::<i64>() {
        return Some(secs);
    }
    // The shared ISO parser also reads provider replies, where rolling a
    // strange date forward beats dropping a meter. A clock somebody pinned
    // by hand is different: February 31 isn't March 3, so it refuses here.
    let date = t.get(..10)?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day == 0 || day > days {
        return None;
    }
    // The offset gets the same judgement, for the same reason: +99:99
    // isn't a zone, and rolling a pinned clock four days for it helps
    // nobody. A leap second stays, since that one is real.
    let rest = t.get(19..)?;
    let rest = match rest.strip_prefix('.') {
        Some(frac) => &frac[frac.bytes().take_while(u8::is_ascii_digit).count()..],
        None => rest,
    };
    if let Some(body) = rest.strip_prefix(['+', '-']) {
        // Bytes, not slices: an offset carrying a multi-byte character
        // is bad arguments here rather than a slicing panic below.
        let body = body.as_bytes();
        let two = |at: usize| -> Option<u32> {
            let pair = body.get(at..at + 2)?;
            pair.iter()
                .all(u8::is_ascii_digit)
                .then(|| u32::from(pair[0] - b'0') * 10 + u32::from(pair[1] - b'0'))
        };
        let (h, m) = match body.len() {
            5 if body[2] == b':' => (two(0)?, two(3)?),
            4 => (two(0)?, two(2)?),
            2 => (two(0)?, 0),
            _ => return None,
        };
        if h > 23 || m > 59 {
            return None;
        }
    }
    parse_iso8601(t)
}

/// Options that take the next argument as their value, whatever it looks like.
const VALUE_OPTIONS: &[&str] = &[
    "--provider",
    "--max-age",
    "--interval",
    "--since",
    "--config",
    "--lanes",
    "--now",
    "--history",
];

/// The options each command reads. Anything else on the line is bad
/// arguments rather than an argument somebody named and nobody read, because
/// that's how `poll --cached` came to poll and `daemon --provider agy` came
/// to read every provider.
const COMMAND_OPTIONS: &[(&str, &[&str])] = &[
    (
        "status",
        &[
            "--json",
            "--line",
            "--provider",
            "--max-age",
            "--cached",
            "--no-tokens",
        ],
    ),
    ("poll", &["--json", "--provider"]),
    ("daemon", &["--interval", "--once", "--detach", "--json"]),
    ("daemon status", &["--json"]),
    ("daemon stop", &["--json", "--dry-run"]),
    ("history", &["--json", "--provider", "--since"]),
    (
        "pace",
        &[
            "--json",
            "--lines",
            "--config",
            "--lanes",
            "--now",
            "--history",
        ],
    ),
    ("path", &["--json"]),
    ("version", &["--json"]),
    ("quickstart", &[]),
    ("userguide", &[]),
    ("help", &[]),
];

/// Whether the exact `--json` flag stands on the line, for a failure the
/// parser itself refuses. A `--json` spelling somebody's file or provider
/// value doesn't count, because the parser would have read it as that value.
fn json_requested(args: &[OsString]) -> bool {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let Some(arg) = arg.to_str() else { continue };
        if VALUE_OPTIONS.contains(&arg) {
            let _ = it.next();
        } else if arg == "--json" {
            return true;
        }
    }
    false
}

fn parse(args: Vec<OsString>) -> Result<Args, String> {
    let mut out = Args {
        command: "status".into(),
        sub: None,
        json: false,
        line: false,
        lines: false,
        providers: Vec::new(),
        max_age: Some(DEFAULT_MAX_AGE),
        tokens: true,
        interval: daemon::DEFAULT_INTERVAL,
        once: false,
        detach: false,
        since: 86_400,
        config: None,
        lanes: None,
        now_override: None,
        histories: Vec::new(),
        dry_run: false,
    };
    let mut seen: Vec<&'static str> = Vec::new();
    let mut help_flag = false;
    let mut version_flag = false;
    let mut cached = false;
    let mut it = args.into_iter().peekable();
    let mut positional = Vec::new();
    while let Some(arg) = it.next() {
        let Some(arg) = arg.to_str().map(str::to_string) else {
            // Only a file value may carry bytes that aren't UTF-8, and those
            // are read as paths below. Lossy conversion here would turn a
            // real history file into a name that doesn't exist.
            return Err("an argument isn't valid UTF-8".into());
        };
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        let text = |name: &str, value: OsString| {
            value
                .into_string()
                .map_err(|_| format!("{name} needs a UTF-8 value"))
        };
        macro_rules! option {
            ($name:literal) => {{
                if seen.contains(&$name)
                    && VALUE_OPTIONS.contains(&$name)
                    && $name != "--provider"
                    && $name != "--history"
                {
                    return Err(format!("{} was named twice", $name));
                }
                seen.push($name);
            }};
        }
        match arg.as_str() {
            "--json" => {
                option!("--json");
                out.json = true;
            }
            "--line" => {
                option!("--line");
                out.line = true;
            }
            "--lines" => {
                option!("--lines");
                out.lines = true;
            }
            "--cached" => {
                option!("--cached");
                cached = true;
            }
            "--no-tokens" => {
                option!("--no-tokens");
                out.tokens = false;
            }
            "--once" => {
                option!("--once");
                out.once = true;
            }
            "--detach" => {
                option!("--detach");
                out.detach = true;
            }
            "--dry-run" => {
                option!("--dry-run");
                out.dry_run = true;
            }
            "--provider" => {
                option!("--provider");
                let v = text("--provider", value("--provider")?)?;
                match v.as_str() {
                    "all" => out.providers.extend(PROVIDERS),
                    "claude" => out.providers.push("claude"),
                    "codex" => out.providers.push("codex"),
                    "agy" | "gemini" => out.providers.push("agy"),
                    _ => {
                        return Err(format!(
                            "unknown provider {v:?} (claude, codex, agy or all)"
                        ))
                    }
                }
            }
            "--max-age" => {
                option!("--max-age");
                let v = text("--max-age", value("--max-age")?)?;
                out.max_age =
                    Some(parse_duration(&v).ok_or_else(|| format!("bad --max-age {v:?}"))?);
            }
            "--interval" => {
                option!("--interval");
                let v = text("--interval", value("--interval")?)?;
                out.interval = parse_duration(&v).ok_or_else(|| format!("bad --interval {v:?}"))?;
            }
            "--since" => {
                option!("--since");
                let v = text("--since", value("--since")?)?;
                out.since = parse_duration(&v).ok_or_else(|| format!("bad --since {v:?}"))?;
            }
            "--config" => {
                option!("--config");
                out.config = Some(PathBuf::from(value("--config")?));
            }
            "--lanes" => {
                option!("--lanes");
                out.lanes = Some(PathBuf::from(value("--lanes")?));
            }
            "--now" => {
                option!("--now");
                let v = text("--now", value("--now")?)?;
                out.now_override =
                    Some(parse_timestamp(&v).ok_or_else(|| format!("bad --now {v:?}"))?);
            }
            "--history" => {
                option!("--history");
                out.histories.push(PathBuf::from(value("--history")?));
            }
            "-h" | "--help" => help_flag = true,
            "--version" => version_flag = true,
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ => positional.push(arg),
        }
    }
    // One help page covers every subcommand, so `agent-usage daemon --help`
    // and `agent-usage help daemon` print it too. The page isn't a way past
    // a bad line, though: the command has to exist, and no work option may
    // ride along where nobody would read it.
    let known = |name: &str| {
        COMMAND_OPTIONS
            .iter()
            .any(|(command, _)| *command == name && !command.contains(' '))
    };
    if help_flag || positional.first().is_some_and(|a| a == "help") {
        // `help` itself is a subject somebody may name once, which is why
        // the words after it are the subject rather than every word that
        // isn't "help": `help help help` and `daemon help --help` used to
        // print the page for lines nobody could explain.
        let subject: Vec<&str> = match positional.first().map(String::as_str) {
            Some("help") => positional[1..].iter().map(String::as_str).collect(),
            _ => positional.iter().map(String::as_str).collect(),
        };
        let subject_ok = match subject.as_slice() {
            [] => true,
            [one] => known(one),
            ["daemon", "status" | "stop"] => true,
            _ => false,
        };
        if !subject_ok || !seen.is_empty() || version_flag {
            return Err("help takes at most one known command and no options".into());
        }
        out.command = "help".into();
        return Ok(out);
    }
    if version_flag {
        if !positional.is_empty() {
            return Err("--version takes no command".into());
        }
        positional.push("version".into());
    }
    let mut pos = positional.into_iter();
    if let Some(cmd) = pos.next() {
        out.command = cmd;
    }
    out.sub = pos.next();
    if let Some(extra) = pos.next() {
        return Err(format!("unexpected argument {extra:?}"));
    }
    if !known(&out.command) {
        // Judged here, before the environment: an unknown command with no
        // HOME set is still bad arguments, not an unusable cache.
        return Err(format!("unknown command {:?}", out.command));
    }
    let key = match (out.command.as_str(), out.sub.as_deref()) {
        ("daemon", None) => "daemon".to_string(),
        ("daemon", Some(sub @ ("status" | "stop"))) => format!("daemon {sub}"),
        ("daemon", Some(other)) => {
            return Err(format!("unknown daemon action {other:?} (status or stop)"))
        }
        (_, Some(other)) => return Err(format!("unexpected argument {other:?}")),
        (command, None) => command.to_string(),
    };
    let allowed = COMMAND_OPTIONS
        .iter()
        .find(|(command, _)| *command == key)
        .map(|(_, options)| *options)
        .unwrap_or(&[]);
    for name in &seen {
        if !allowed.contains(name) {
            return Err(format!("{key} doesn't take {name}"));
        }
    }
    if cached && seen.contains(&"--max-age") {
        return Err("--cached and --max-age cannot be combined".into());
    }
    if cached {
        out.max_age = None;
    }
    if out.json && out.line {
        return Err("--json and --line cannot be combined".into());
    }
    if out.json && out.lines {
        return Err("--json and --lines cannot be combined".into());
    }
    if out.once && out.detach {
        return Err("--once and --detach cannot be combined".into());
    }
    if key == "daemon" {
        if out.json && !out.detach {
            return Err(
                "the foreground daemon doesn't take --json; --detach --json names the daemon it started"
                    .into(),
            );
        }
        if out.interval < daemon::MIN_INTERVAL {
            return Err(format!(
                "--interval must be at least {}s",
                daemon::MIN_INTERVAL
            ));
        }
    }
    if out.providers.is_empty() {
        out.providers = PROVIDERS.to_vec();
    }
    // Order kept, repeats dropped wherever they stand: the polling step
    // reads each entry, so a provider named either side of another used to
    // be read and appended twice.
    let mut providers: Vec<&'static str> = Vec::new();
    for provider in out.providers {
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    out.providers = providers;
    Ok(out)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A failure's words on stderr, and for a `--json` caller one error
/// document as the whole of stdout, so nobody parses prose on the unhappy
/// path. The exit status doesn't move.
fn print_error(json: bool, error: &str, code: i32) {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "schema": "agent-usage-error/v1",
                "error": error,
                "exit_status": code,
            })
        );
    }
    eprintln!("agent-usage: {error}");
}

/// Run the CLI with these arguments (program name excluded); returns the exit status.
pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    let raw: Vec<OsString> = args.collect();
    let json = json_requested(&raw);
    let args = match parse(raw) {
        Ok(a) => a,
        Err(e) => {
            print_error(json, &e, EXIT_USAGE);
            eprintln!("Run `agent-usage --help` for usage.");
            return EXIT_USAGE;
        }
    };
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            print_error(args.json, &e, EXIT_SOFTWARE);
            EXIT_SOFTWARE
        }
    }
}

fn run(args: &Args) -> Result<i32, String> {
    let env = process_env;
    match args.command.as_str() {
        "help" => {
            print!("{HELP}");
            return Ok(0);
        }
        "version" => {
            let commit = build_stamp::commit_text(
                option_env!("AGENT_USAGE_BUILD_COMMIT"),
                option_env!("AGENT_USAGE_BUILD_DIRTY"),
            );
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "schema": "agent-usage-version/v1",
                        "version": env!("CARGO_PKG_VERSION"),
                        "commit": commit,
                    })
                );
            } else {
                println!("agent-usage {}\ncommit {commit}", env!("CARGO_PKG_VERSION"));
            }
            return Ok(0);
        }
        "quickstart" => {
            print!("{}", crate::QUICKSTART);
            return Ok(0);
        }
        "userguide" => {
            print!("{}", crate::USER_GUIDE);
            return Ok(0);
        }
        "pace" => return pace_command(args, &env),
        _ => {}
    }
    let paths = CachePaths::new(cache_dir(&env)?);
    match args.command.as_str() {
        "path" => {
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({"schema": "agent-usage-path/v1", "dir": paths.dir})
                );
            } else {
                println!("{}", paths.dir.display());
            }
            Ok(0)
        }
        "status" => {
            let t = now();
            let opts = PollOptions {
                providers: args.providers.clone(),
                max_age: args.max_age,
                scan_transcripts: args.tokens,
            };
            let result = step(&paths, &env, &opts, t)?;
            let rep = report::build(
                &result.samples,
                result.index.as_ref(),
                &args.providers,
                &result.fresh,
                result.codex_retries.as_deref(),
                t,
            );
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else if args.line {
                println!("{}", report::render_line(&rep));
            } else {
                print!("{}", report::render(&rep));
                if rep.providers.is_empty() {
                    println!("(--cached with an empty history: run `agent-usage poll`)");
                }
            }
            Ok(0)
        }
        "poll" => {
            let t = now();
            let opts = PollOptions {
                providers: args.providers.clone(),
                max_age: Some(0),
                scan_transcripts: false,
            };
            let result = step(&paths, &env, &opts, t)?;
            for s in result
                .samples
                .iter()
                .filter(|s| s.ts == t && result.fresh.contains(&s.provider.as_str()))
            {
                if args.json {
                    println!("{}", serde_json::to_string(s).map_err(|e| e.to_string())?);
                } else {
                    let what = match s.status {
                        Status::Ok => s
                            .meters
                            .iter()
                            .map(|m| format!("{} {:.0}%", m.label, m.used_pct))
                            .collect::<Vec<_>>()
                            .join(", "),
                        _ => s.detail.clone().unwrap_or_default(),
                    };
                    println!(
                        "{} {:?} in {}ms: {what}",
                        s.provider, s.status, s.elapsed_ms
                    );
                }
            }
            Ok(0)
        }
        "history" => {
            let t = now();
            let samples = history::read(&paths.history());
            for s in samples.iter().filter(|s| {
                s.ts >= t.saturating_sub(args.since)
                    && args.providers.contains(&s.provider.as_str())
            }) {
                if args.json {
                    println!("{}", serde_json::to_string(s).map_err(|e| e.to_string())?);
                } else {
                    let meters = s
                        .meters
                        .iter()
                        .map(|m| format!("{}={:.1}", m.id, m.used_pct))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let tokens = s
                        .tokens_cumulative
                        .map(|t| format!(" tokens={}", t.total))
                        .unwrap_or_default();
                    println!(
                        "{} {:6} {:11} {meters}{tokens}",
                        rfc3339_utc(s.ts),
                        s.provider,
                        format!("{:?}", s.status).to_lowercase()
                    );
                }
            }
            Ok(0)
        }
        "daemon" => daemon_command(args, &paths, &env),
        // The parser judged the command against its table before the
        // environment was read, so nothing else can stand here.
        other => Err(format!("unknown command {other:?}")),
    }
}

/// A named file has to be a readable regular file before anything loads
/// it. A directory used to read as an empty history and pace answered for
/// samples nobody gave it, a FIFO hung the read outright, and an unreadable
/// file was empty too.
fn named_file(path: &std::path::Path, what: &str) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("{what} file not found: {} ({e})", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{what} file isn't a regular file: {}",
            path.display()
        ));
    }
    std::fs::File::open(path).map_err(|e| format!("{what} file {}: {e}", path.display()))?;
    Ok(())
}

fn pace_command(args: &Args, env: crate::paths::Env) -> Result<i32, String> {
    // Every named file judged before any of them loads, so a bad one late
    // in the line doesn't leave a half-read answer behind a refusal.
    if let Some(path) = &args.config {
        named_file(path, "config")?;
    }
    if let Some(path) = &args.lanes {
        named_file(path, "lanes")?;
    }
    for path in &args.histories {
        named_file(path, "history")?;
    }
    let cfg = match &args.config {
        Some(path) => PaceConfig::load(path)?,
        None => PaceConfig::default_standard(),
    };
    let lanes = match &args.lanes {
        Some(path) => Some(LanesInput::load(path)?),
        None => None,
    };
    let streams = if args.histories.is_empty() {
        let paths = CachePaths::new(cache_dir(&env)?);
        vec![history::read(&paths.history())]
    } else {
        let mut out = Vec::with_capacity(args.histories.len());
        for path in &args.histories {
            out.push(history::read(path));
        }
        out
    };
    let t = args.now_override.unwrap_or_else(now);
    let rep = pace_report::build(&streams, &cfg, lanes.as_ref(), t);
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", pace_report::render_lines(&rep));
    }
    Ok(0)
}

fn daemon_command(args: &Args, paths: &CachePaths, env: crate::paths::Env) -> Result<i32, String> {
    match args.sub.as_deref() {
        None if args.detach => {
            let exe =
                std::env::current_exe().map_err(|e| format!("cannot find own binary: {e}"))?;
            match daemon::detach(paths, &exe, args.interval) {
                Ok(pid) => {
                    if args.json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "schema": "agent-usage-daemon-start/v1",
                                "pid": pid,
                                "interval_secs": args.interval,
                                "log": paths.daemon_log(),
                            })
                        );
                    } else {
                        println!(
                            "agent-usage daemon started: pid {pid}, every {}, log {}",
                            human_duration(args.interval),
                            paths.daemon_log().display()
                        );
                    }
                    Ok(0)
                }
                Err(e) => {
                    // Detach also refuses an unusable cache, and that isn't
                    // "already running": only the lock's answer is 75.
                    let code = if e.starts_with("already running") {
                        EXIT_BUSY
                    } else {
                        EXIT_SOFTWARE
                    };
                    print_error(args.json, &format!("daemon: {e}"), code);
                    Ok(code)
                }
            }
        }
        None => daemon::run(paths, env, args.interval, args.once),
        Some("status") => {
            let pid = daemon::running_pid(paths);
            let samples = history::read(&paths.history());
            let last = samples.last().map(|s| s.ts);
            if args.json {
                let v = serde_json::json!({
                    "running": pid.is_some(),
                    "pid": pid,
                    "dir": paths.dir,
                    "last_sample": last,
                    "samples": samples.len(),
                });
                println!("{v}");
            } else {
                match pid {
                    Some(pid) => println!("running, pid {pid}"),
                    None => println!("not running"),
                }
                match last {
                    Some(ts) => println!(
                        "{} samples, newest {} ago, in {}",
                        samples.len(),
                        human_duration(now().saturating_sub(ts)),
                        paths.history().display()
                    ),
                    None => println!("no samples in {}", paths.history().display()),
                }
            }
            Ok(0)
        }
        Some("stop") => {
            // Dry first where the caller asked: the pid the lock proves,
            // and no signal sent.
            let pid = if args.dry_run {
                match daemon::running_pid(paths) {
                    Some(0) => {
                        return Err("a daemon holds the lock but its pid file is missing".into())
                    }
                    pid => pid,
                }
            } else {
                daemon::stop(paths)?
            };
            if args.json {
                // `signalled`, not `stopped`: waiting for the lock to free
                // could mean waiting out a poll, so the document names
                // what happened here and leaves the rest to status.
                println!(
                    "{}",
                    serde_json::json!({
                        "schema": "agent-usage-daemon-stop/v1",
                        "running": pid.is_some(),
                        "pid": pid,
                        "signalled": pid.is_some() && !args.dry_run,
                        "dry_run": args.dry_run,
                    })
                );
            } else {
                match (pid, args.dry_run) {
                    (Some(pid), true) => println!("would send SIGTERM to pid {pid}"),
                    (Some(pid), false) => println!("sent SIGTERM to pid {pid}"),
                    (None, _) => println!("not running"),
                }
            }
            Ok(0)
        }
        // The parser judged the action against its table.
        Some(other) => Err(format!("unknown daemon action {other:?} (status or stop)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn defaults_and_options() {
        let a = p(&[]).unwrap();
        assert_eq!(a.command, "status");
        assert_eq!(a.providers, PROVIDERS.to_vec());
        assert_eq!(a.max_age, Some(DEFAULT_MAX_AGE));
        let a = p(&["--json", "--provider", "claude", "--max-age", "0"]).unwrap();
        assert!(a.json);
        assert_eq!(a.providers, ["claude"]);
        assert_eq!(a.max_age, Some(0));
        assert!(p(&["--line"]).unwrap().line);
        let a = p(&["status", "--cached", "--no-tokens"]).unwrap();
        assert_eq!(a.max_age, None);
        assert!(!a.tokens);
        let a = p(&["daemon", "--interval", "5m", "--once"]).unwrap();
        assert_eq!(
            (a.command.as_str(), a.interval, a.once),
            ("daemon", 300, true)
        );
        let a = p(&["daemon", "stop"]).unwrap();
        assert_eq!(a.sub.as_deref(), Some("stop"));
        let a = p(&["history", "--since", "3h"]).unwrap();
        assert_eq!(a.since, 10_800);
        let a = p(&["--provider", "agy"]).unwrap();
        assert_eq!(a.providers, ["agy"]);
        let a = p(&["--provider", "gemini", "--provider", "agy"]).unwrap();
        assert_eq!(a.providers, ["agy"]);
        assert_eq!(p(&["--help"]).unwrap().command, "help");
        assert_eq!(p(&["daemon", "--help"]).unwrap().command, "help");
        assert_eq!(p(&["help", "status"]).unwrap().command, "help");
        let a = p(&[
            "pace",
            "--config",
            "pace.toml",
            "--lanes",
            "lanes.json",
            "--lines",
            "--now",
            "2026-12-20T15:07:00Z",
            "--history",
            "a.jsonl",
            "--history",
            "b.jsonl",
        ])
        .unwrap();
        assert_eq!(a.command, "pace");
        assert!(a.lines);
        assert_eq!(a.config, Some(PathBuf::from("pace.toml")));
        assert_eq!(a.lanes, Some(PathBuf::from("lanes.json")));
        assert_eq!(a.now_override, parse_iso8601("2026-12-20T15:07:00Z"));
        assert_eq!(
            a.histories,
            vec![PathBuf::from("a.jsonl"), PathBuf::from("b.jsonl")]
        );
        let a = p(&["pace", "--now", "1797779220", "--json"]).unwrap();
        assert_eq!(a.now_override, Some(1_797_779_220));
        assert!(a.json);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(p(&["--provider", "nope"]).is_err());
        assert!(p(&["--interval", "10s", "daemon"]).is_err());
        assert!(p(&["--max-age"]).is_err());
        assert!(p(&["--frobnicate"]).is_err());
        assert!(p(&["status", "extra"]).is_err());
        assert!(p(&["daemon", "stop", "now"]).is_err());
        assert!(p(&["pace", "--json", "--lines"]).is_err());
        assert!(p(&["pace", "--now", "not-a-timestamp"]).is_err());
        // An option nobody would read refuses the whole line, so a poll
        // somebody meant to keep cached can't poll and a daemon meant to
        // run once can't run forever.
        for bad in [
            &["poll", "--cached"][..],
            &["daemon", "--provider", "agy"],
            &["daemon", "--detach", "--once"],
            &["daemon", "stop", "--once"],
            &["daemon", "status", "--interval", "10s"],
            &["path", "--detach"],
            &["quickstart", "--json"],
            &["status", "--json", "--line"],
            &["status", "--cached", "--max-age", "0"],
            &["status", "--max-age", "0", "--max-age", "5"],
            &["path", "--interval", "10s"],
            &["bogus"],
            &["daemon", "bogus"],
            &["help", "bogus"],
            &["status", "--json", "--help"],
            &["daemon", "--json"],
            &["daemon", "--once", "--json"],
            &["pace", "--now", "2026-02-31T00:00:00Z"],
            &["pace", "--now", "2025-02-29T00:00:00Z"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
        assert!(p(&["pace", "--now", "2024-02-29T00:00:00Z"]).is_ok());
        // A provider named either side of another is read once, in order.
        let a = p(&[
            "poll",
            "--provider",
            "agy",
            "--provider",
            "codex",
            "--provider",
            "agy",
            "--provider",
            "all",
        ])
        .unwrap();
        assert_eq!(a.providers, ["agy", "codex", "claude"]);
        assert!(
            p(&["daemon", "stop", "--dry-run", "--json"])
                .unwrap()
                .dry_run
        );
        assert_eq!(p(&["help", "daemon"]).unwrap().command, "help");
        assert_eq!(p(&["daemon", "stop", "--help"]).unwrap().command, "help");
        assert_eq!(p(&["--version", "--json"]).unwrap().command, "version");
    }

    #[test]
    fn json_prescan_reads_values_as_values() {
        let raw = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(json_requested(&raw(&["--provider", "nope", "--json"])));
        assert!(!json_requested(&raw(&["pace", "--config", "--json"])));
        assert!(!json_requested(&raw(&["status", "--provider", "--json"])));
    }
}
