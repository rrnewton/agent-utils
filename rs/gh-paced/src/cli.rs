//! Command-line entry point: argument parsing, help, and wiring the real clock and runner.

use crate::classify::classify;
use crate::clock::RealClock;
use crate::config::{config_path, Config};
use crate::runner::{die_by_signal, stdin_is_tty, RealRunner};
use crate::state::{self, Paths};
use crate::status;
use crate::wrapper::{answers_quit, Outcome, Wrapper, EXIT_NO_GH, EXIT_REFUSED, EXIT_USAGE};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Exit status for a configuration error (bad config file, bad environment value, bad path).
pub const EXIT_CONFIG: i32 = 78;
/// Deepest allowed nesting of gh-paced inside gh (an extension or alias that calls gh again).
pub const MAX_DEPTH: u32 = 8;
/// Real gh locations tried, in order, when neither `--real-gh` nor `GH_PACED_REAL_GH` is set.
/// `PATH` is never searched: on a paced host `gh` on `PATH` is the wrapper itself.
pub const DEFAULT_REAL_GH: [&str; 2] = ["/usr/bin/gh", "/usr/local/bin/gh"];

const HELP: &str = "\
gh-paced: client-side rate limiting for the GitHub CLI

gh-paced sits between an account shim and the real gh. Every call is classified
(READ, SEARCH, WRITE, GIT_CREDENTIAL or LOCAL), charged against per-host,
per-account budgets shared by every process on the host through a locked state
file, and delayed with a loud stderr warning when a budget is exhausted. It
also watches GitHub's own account-wide numbers (GET /rate_limit), backs off
for at least 15 minutes after a rate-limit or abuse response (an HTTP 403
counts only when it is a rate limit; see GITHUB PUSHBACK), and refuses
oversized or base64-laden write bodies. It expands gh's ordinary
aliases itself and runs gh with the expansion, so gh never sees an ordinary
alias's name; a shell alias (`!...`) is passed to gh by name and charged one
WRITE, and what its shell command sends is paced only if the gh it runs is
gh-paced. gh still reads its config.yml again when it starts, and a config.yml
rewritten during the call is not guarded against. When config.yml cannot be
read, every command is refused (exit 78). It checks bodies given as arguments,
files or stdin, and text typed in the editor gh opens for a write (gh's
editor is pointed at `gh-paced --edit-guard`, which runs your editor and then
checks the file).
Body files are copied privately so gh sends exactly what was checked; bodies
gh would compose without an editor (`pr create` prompts, --fill, templates)
are refused.

The account isn't just a budget label. Before any non-local call — the
rate-limit refresh included, since admission may make that call itself —
gh-paced reads the configured account's stored token for the configured host
from gh's local credential store, with --no-refresh so the read can't contact
GitHub, and refuses (exit 78) when there's no such login. gh then gets that
credential and no other real one: ambient token variables are removed, the
other host family's variable holds a plainly fake placeholder so a target gh
infers can't fall back to a stored login, and a hostname, repository, api URL
or git credential request naming another host refuses first (exit 64).
Identity is never discovered from GitHub, and the active account never
answers for a configured one. `auth login`, `logout`, `refresh` and `switch`
refuse, because they move shared stored state; `auth status` and `auth token`
are pinned to the configured host and account, and a token read without
--no-refresh is paced as a WRITE, since gh may refresh it over the network.
Local calls keep the caller's environment.

gh's output passes through unchanged, including anything gh prints that
contains a credential (`gh auth token`, `gh auth status --show-token`, the git
credential helper). stderr, and stdout for `gh api --include`, are scanned for
GitHub's refusals as they stream. The audit log records a short summary of
each call (class, cost, command, and arguments with inline bodies replaced by
their sizes and header values redacted); it holds no request bodies and no
environment. Output that a process started by gh writes after gh exits is
delivered by a separate `gh-paced --drain` process, so gh-paced exits when gh
does. `--edit-guard` and `--drain` are run by gh and gh-paced themselves.

USAGE
  gh-paced [--account NAME] [--hostname HOST] [--real-gh PATH] [--admin-allow-file PATH] -- <gh arguments...>
  gh-paced [--json] status [--account NAME | --all] [--json]
  gh-paced [--json] classify [--json] [--admin-allow-file PATH] -- <gh arguments...>
  gh-paced quickstart | userguide | help [status | classify] | --help | -h | --version

--json belongs to gh-paced's own reports, status and classify, and may stand
before or after the command (before `--`, in classify). A paced call refuses
it before `--`, because that call's stdout is gh's alone, credentials it
prints included; everything after `--` is gh's own argument list, its --json
included. A status or classify failure under --json prints one
gh-paced-error/v1 document on stdout, with the words still on stderr. Status
--all keeps every account it could read and puts that document where a failed
account stands. The guides are text and refuse extra arguments, while help
and --version stay text beside --json. There's no project to find: the
account and the real gh are named outright or by environment variable, since
a walk up from the current directory could let a checkout choose whose
budgets and credentials a call uses. There's no adv tier either, because two
reports beside the guides don't hide the paced call, and --drain and
--edit-guard keep the exact argv the programs that start them spell.

PASS-THROUGH OPTIONS (before the required `--`)
  --account NAME   GitHub login this call runs as, and whose budgets apply
                   (letters, digits, hyphens; at most 39). Default:
                   $GH_PACED_ACCOUNT. Required: there's no active-login
                   fallback, because whichever login happens to be active
                   isn't a configuration.
  --hostname HOST  GitHub host that login is stored for. Default: $GH_HOST,
                   else github.com. A hostname only — no scheme, path or
                   userinfo — with an optional port.
  --real-gh PATH   Absolute path of the real gh. Default: $GH_PACED_REAL_GH,
                   else /usr/bin/gh, else /usr/local/bin/gh. PATH is never
                   searched, and a path that resolves to gh-paced is refused.
  --admin-allow-file PATH
                   Host-local admin allowlist file. Default:
                   $GH_PACED_ADMIN_ALLOW_FILE, else
                   ~/.local/etc/gh-paced/admin-allow when it exists. Each line
                   is `METHOD PATH [fields=a,b]` naming one exact admin call
                   the guard may admit (see userguide); anything else stays
                   refused. The file must be mode 0600 or 0644 and owned by
                   the current user.

SUBCOMMANDS
  status           Show budgets, in-flight writes, cooldown, the cached GitHub
                   snapshot and recent audit records. Reads local state only;
                   never contacts GitHub. `gh-paced status --help` for options.
  classify         Print how a gh command line would be classified and charged.
                   Touches no state and runs nothing.
  quickstart       One-screen introduction.
  userguide        Full reference: classes, budgets with GitHub citations,
                   configuration, messages, multi-host arithmetic.

DEFAULT BUDGETS (per host, per account; four hosts assumed)
  READ             20/min, burst 10, 500/hour
  SEARCH           5/min, burst 2, 150/hour
  WRITE            1 per 30 s, burst 1, 30/hour, 1 in flight
  GIT_CREDENTIAL   1 per 10 s, burst 1, 120/hour; waits at most 30 s, and is
                   refused at once (exit 75) during a cooldown, so git fails
                   fast instead of holding its caller's locks
  LOCAL            unpaced, unaudited (help, completion, config, alias, ...)
  gh's aliases are expanded first and paced as the command they name.
  Unknown commands (extensions) are WRITE, even with --help.
  `gh api --paginate` costs 10 tokens, for writes too. A call costing more
  than its class's burst (for example a SEARCH --paginate, or a --limit that
  needs more pages than the burst) is refused at once (exit 75): one gh call
  makes its requests back to back. A cost above the hourly cap is refused too.
  Watch loops (`gh pr checks --watch`, `gh run watch`) are refused (exit 64)
  unless GH_PACED_ALLOW_WATCH=1: gh-paced cannot count a poll's requests. With
  it they cost 20, an estimate, and are stopped (exit 75) once they outlast the
  polls that estimate allows; a large or failing run can make more requests.

GITHUB PUSHBACK
  A rate-limit signal in gh's output (secondary rate limit, rate limit, abuse,
  HTTP 429, Retry-After, X-RateLimit-Remaining: 0) pauses every paced call for
  the account on this host for max(Retry-After, 900 s). An HTTP 403 without one
  starts no cooldown: a permission denial (`Must have admin rights`, `Resource
  not accessible by integration`, ...) is reported and returns at once; any
  other failed call that got a 403 waits 30 s before returning
  (unknown_403_backoff_secs, at most GH_PACED_MAX_WAIT; never a GIT_CREDENTIAL
  call; INT, TERM, HUP or QUIT ends the wait). `gh api` calls to endpoints that need admin rights
  (webhooks, Actions permissions, rulesets, branch protection and collaborator
  changes, repository or organization settings) are refused before they reach
  GitHub (exit 64) unless GH_PACED_ALLOW_ADMIN_API=1 or the exact method, path
  (and, when the entry names fields=, body fields) match the host-local admin
  allowlist. An admitted allowlisted call prints one GH-PACED ADMIN-ALLOW line
  and is recorded in the audit log.

ENVIRONMENT
  GH_PACED_ACCOUNT           default for --account
  GH_HOST                    default for --hostname (else github.com); a paced
                             child always sees the configured host here
  GH_REPO                    read only to refuse a value naming another host;
                             otherwise it passes through as gh's own variable
  GH_PACED_REAL_GH           default for --real-gh
  GH_PACED_MAX_WAIT          longest total sleep before refusing, seconds
                             (default 900); a longer wait exits 75
  GH_PACED_GIT_MAX_WAIT      longest total wait for a GIT_CREDENTIAL call,
                             seconds (default 30; the smaller of this and
                             GH_PACED_MAX_WAIT applies), including its waits
                             for the state lock; a longer wait exits 75 (70
                             when the lock was not free in time). During a
                             cooldown a GIT_CREDENTIAL call is refused without
                             waiting at all, and one that becomes admissible
                             only after its bound is refused (75). A
                             GIT_CREDENTIAL call that fails before gh starts
                             (127 included) prints `quit=1` on stdout, which
                             makes git stop at once instead of prompting
  GH_PACED_LOCK_WAIT         longest wait for the state lock, seconds
                             (default 30, 0.1 to 3600); then exit 70
  GH_PACED_{READ,SEARCH,WRITE,GIT}_{PER_MINUTE,BURST,PER_HOUR}
                             tighten a budget (a looser value is ignored with
                             a warning)
  GH_PACED_PAGINATE_COST     raise the --paginate cost (lower is ignored)
  GH_PACED_DISPLAY_TZ        US-Eastern (default) or UTC for printed times
  GH_PACED_ALLOW_LARGE_BODY  1 = skip the write content guard for this call
  GH_PACED_ALLOW_WATCH       1 = run watch loops at their estimated charge
  GH_PACED_ALLOW_FAST_WATCH  1 = allow watch intervals under 30 s
  GH_PACED_ALLOW_ADMIN_API   1 = send `gh api` calls to admin-only endpoints
                             (for an account with admin rights there)
  GH_PACED_ADMIN_ALLOW_FILE  admin allowlist file (default
                             ~/.local/etc/gh-paced/admin-allow when it exists);
                             see --admin-allow-file. Empty or whitespace counts
                             as unset, since only the flag names a file outright,
                             and an empty flag refuses
  GH_PACED_EDITOR            set by gh-paced for gh's editor guard: the
                             editor you would have had (GH_EDITOR, gh's
                             `editor` setting, GIT_EDITOR, VISUAL, EDITOR,
                             nano); refused editor text is kept in the state
                             directory as ACCOUNT.refused-edit.*.md
  GH_PACED_STATE_DIR         state directory (default
                             $XDG_STATE_HOME/gh-paced or ~/.local/state/gh-paced)
  GH_PACED_CONFIG            config file (default
                             $XDG_CONFIG_HOME/gh-paced/config.json or
                             ~/.config/gh-paced/config.json)

EXIT STATUS
  gh's own status (or gh-paced dies by the same signal), except:
  75  refused: the wait would exceed GH_PACED_MAX_WAIT (GH_PACED_GIT_MAX_WAIT
      for GIT_CREDENTIAL), a GIT_CREDENTIAL call arrived during a cooldown,
      the cost is above the class's burst or can never fit the hourly cap, a
      watch outlasted the polls its cost allows, or nesting too deep
  65  refused by the write content guard (body > 8 KiB, base64 run > 1000, a
      body gh composes itself, or a body file that cannot be copied). Text
      refused in the editor makes the editor fail, so gh itself exits non-zero
      (gh reports its own status, usually 1) and sends nothing.
  64  usage error, or a refused command shape (a watch without
      GH_PACED_ALLOW_WATCH=1, a watch interval under 30 s, or one that is not
      a plain positive whole number of seconds, or an admin-only `gh api`
      endpoint with neither GH_PACED_ALLOW_ADMIN_API=1 nor an exact
      admin-allowlist match, a shared-state `auth` command, or a target
      naming another host or account than the configured one)
  70  internal error: pacing state cannot be read or written, or its lock was
      not obtained within GH_PACED_LOCK_WAIT (within what is left of
      GH_PACED_GIT_MAX_WAIT for GIT_CREDENTIAL)
  78  configuration error, including no usable stored login for the
      configured account on the configured host (a GIT_CREDENTIAL call then
      also prints `quit=1`, as it does for every failure before gh starts)
  127 the real gh cannot be found or run

EXAMPLES
  gh-paced --account octocat -- pr view 12 --json state
  GH_PACED_MAX_WAIT=60 gh-paced --account octocat -- issue comment 7 --body-file note.md
  gh-paced status --account octocat
  gh-paced classify -- api -X POST repos/o/r/issues/1/comments -f body=hi
";

const STATUS_HELP: &str = "\
gh-paced status: show one account's pacing state (local files only)

USAGE
  gh-paced [--json] status [--account NAME | --all] [--json]

OPTIONS
  --account NAME  Account to show. Default: $GH_PACED_ACCOUNT. Exclusive
                  with --all; a line naming both refuses before any file
                  is read.
  --all           Show every account with a state or cooldown file in the
                  state directory, a cooldown on its own included, since
                  that record is the one meant to survive a damaged state
                  file. A missing directory has no accounts; one that
                  cannot be listed is an error at exit 78, not an empty
                  report.
  --json          Print JSON instead of text, before or after the command.
                  One account is the established object and --all the
                  established array. A failure is one gh-paced-error/v1
                  document (schema, command, error, exit_code), except that
                  --all keeps the accounts it could read and puts that
                  document where a failed account stands, at exit 78.

Shows, per class: tokens available and burst, refill rate, cost used in the
last hour against the hourly cap, and seconds until the next one-token call
fits. Also in-flight writes (PID, age, liveness), any active cooldown with its
reason, the cached GET /rate_limit numbers and their age, and the last 5 audit
records. Takes no lock and creates no files; never contacts GitHub, never
refreshes, never writes state.

EXAMPLES
  gh-paced status --account octocat
  gh-paced status --all --json
";

const CLASSIFY_HELP: &str = "\
gh-paced classify: show how a gh command line would be paced

USAGE
  gh-paced [--json] classify [--json] [--admin-allow-file PATH] -- <gh arguments...>

OPTIONS
  --json  Print JSON (class, cost, command, reason, warnings, refusal,
          alias, admin_allow), before or after the command and before `--`.
          A refusal the report names stays in that report at exit 0. A bad
          line or configuration prints one gh-paced-error/v1 document
          (schema, command, error, exit_code) instead, with the words still
          on stderr. Everything after `--` is gh's, its --json included.
  --admin-allow-file PATH  Admin allowlist file (default
          $GH_PACED_ADMIN_ALLOW_FILE, else
          ~/.local/etc/gh-paced/admin-allow when it exists).

Runs nothing and touches no state or network. Classification depends only on
the arguments, the configuration (for --paginate and watch costs) and gh's own
aliases (read from gh's config.yml), which are expanded first, as a real run
expands them; the expansion is shown on an `alias:` line (an `alias` key with
--json). REFUSED shows only the refusals decided from the command line, the
configuration and gh's aliases: a watch without GH_PACED_ALLOW_WATCH=1, an
unreadable or too-short --interval on a watch, an alias gh-paced cannot
resolve, and every command when gh's config.yml cannot be read (a real run
refuses that with exit 78). A real run can still refuse what classify accepts:
a body the content guard rejects (exit 65), and a cost larger than the bucket
or a wait beyond GH_PACED_MAX_WAIT (exit 75).

EXAMPLES
  gh-paced classify -- pr comment 5 --body hi
  gh-paced classify --json -- api graphql -f query='query { viewer { login } }'
";

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The variable as the operating system gives it, including a value that is not UTF-8 (which
/// [`env_var`] reports as unset).
fn env_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name)
}

fn loud_error(text: &str) {
    eprintln!("GH-PACED ERROR {text}");
}

/// One failure of gh-paced's own command line, as the document a `--json` caller asked for.
///
/// The established status and classification shapes don't gain a wrapper or a schema field,
/// because callers already read them. This document is the new surface, so it's the one that
/// carries a version. `command` is null when the line never named one of gh-paced's own
/// commands, which covers a paced line refused before gh starts: no gh output exists yet, so
/// the document can't mix with it.
fn error_document(command: Option<&str>, error: &str, exit_code: i32) -> serde_json::Value {
    serde_json::json!({
        "schema": "gh-paced-error/v1",
        "command": command,
        "error": error,
        "exit_code": exit_code,
    })
}

fn fail(json: bool, command: Option<&str>, exit_code: i32, error: &str) -> i32 {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&error_document(command, error, exit_code))
                .expect("a document of strings serializes")
        );
    }
    loud_error(error);
    exit_code
}

/// Whether argv asks for JSON, for a failure the parser raises itself.
///
/// Only the exact `--json` before the first `--` counts, because everything after the
/// separator is gh's own argument list and `--json=true` isn't a spelling gh-paced accepts.
/// A value flag's value doesn't count either, so `--account --json` judges an account named
/// `--json` rather than turning that broken line into JSON. Which flags take a value depends
/// on the command the line names, though: `--real-gh` isn't status's to spend a word on, so
/// `status --real-gh --json` still earns its document instead of losing the flag to a flag
/// that doesn't belong there, and the guides and help take no values at all. A line naming no
/// command of gh-paced's own is judged as the paced line it would be. The arguments stay
/// `OsString`s here, because a line that isn't UTF-8 is one of the failures this scan serves.
fn json_requested(argv: &[OsString], command: Option<&str>) -> bool {
    let values: &[&str] = match command {
        Some("status") => &["--account"],
        Some("classify") => &["--admin-allow-file"],
        Some(_) => &[],
        None => &["--account", "--hostname", "--real-gh", "--admin-allow-file"],
    };
    let mut i = 0;
    while i < argv.len() {
        match argv[i].to_str() {
            Some("--") => return false,
            Some("--json") => return true,
            Some(flag) if values.contains(&flag) => i += 2,
            _ => i += 1,
        }
    }
    false
}

/// The command of gh-paced's own that a line names, if it names one where commands stand.
///
/// Leading copies of `--json` are the only words that may stand before a command, so the next
/// word decides. A flag standing first blames no command instead of guessing at one further
/// down, and the protocol flags `--drain` and `--edit-guard` aren't commands a person types.
/// `--help` and `--version` name themselves alike, since a caller pinning the document
/// shouldn't have to know that one of them was once spelled as a command and the other wasn't.
fn command_in_argv(argv: &[OsString]) -> Option<&'static str> {
    match argv
        .iter()
        .find(|arg| arg.to_str() != Some("--json"))
        .and_then(|arg| arg.to_str())
    {
        Some("status") => Some("status"),
        Some("classify") => Some("classify"),
        Some("quickstart") => Some("quickstart"),
        Some("userguide") => Some("userguide"),
        Some("help" | "--help" | "-h") => Some("help"),
        Some("--version") => Some("version"),
        _ => None,
    }
}

fn to_strings(args: impl Iterator<Item = OsString>) -> Result<Vec<String>, String> {
    args.map(|a| {
        a.into_string()
            .map_err(|a| format!("argument {a:?} is not valid UTF-8; gh-paced cannot classify it"))
    })
    .collect()
}

fn load_config(admin_allow_file: Option<&str>) -> Result<Config, (i32, String)> {
    let path = config_path(&env_var);
    let (path, explicit) = match &path {
        Some((p, e)) => (Some(p.as_path()), *e),
        None => (None, false),
    };
    match Config::load(path, explicit, &env_var) {
        Ok((mut cfg, warnings)) => {
            for w in warnings {
                eprintln!("GH-PACED WARNING {w}");
            }
            if let Some(f) = admin_allow_file {
                cfg.override_admin_allow_file(Path::new(f));
            }
            Ok(cfg)
        }
        Err(e) => Err((EXIT_CONFIG, format!("configuration: {e}"))),
    }
}

fn account_from(opt: Option<String>) -> Result<String, (i32, String)> {
    let Some(account) = opt.or_else(|| env_var("GH_PACED_ACCOUNT").filter(|a| !a.is_empty()))
    else {
        return Err((
            EXIT_USAGE,
            "no account: pass --account NAME or set GH_PACED_ACCOUNT (see gh-paced --help)"
                .to_string(),
        ));
    };
    if !state::valid_account(&account) {
        return Err((
            EXIT_USAGE,
            format!(
                "account {account:?} is not a valid GitHub login (letters, digits, hyphens; at most 39)"
            ),
        ));
    }
    Ok(account)
}

/// The configured GitHub host: the flag outright, else `$GH_HOST`, else
/// github.com. An empty flag refuses rather than meaning the default, while
/// an empty variable counts as unset, as it does for the admin allowlist.
fn hostname_from(opt: Option<String>) -> Result<String, (i32, String)> {
    let host = match opt {
        Some(h) if h.trim().is_empty() => {
            return Err((
                EXIT_USAGE,
                "--hostname needs a host; an empty one doesn't name the default".to_string(),
            ));
        }
        Some(h) => h,
        None => env_var("GH_HOST")
            .filter(|h| !h.trim().is_empty())
            .unwrap_or_else(|| crate::identity::DEFAULT_HOSTNAME.to_string()),
    };
    let host = host.trim();
    if !crate::identity::valid_hostname(host) {
        return Err((
            EXIT_USAGE,
            format!(
                "hostname {host:?} isn't a hostname (a host name with an optional port, and no scheme, path or userinfo)"
            ),
        ));
    }
    Ok(crate::identity::normalize_hostname(host))
}

/// Resolve the real gh from an explicit option, the environment, then the fixed locations.
pub fn resolve_real_gh(
    opt: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    self_exe: Option<&Path>,
) -> Result<PathBuf, (i32, String)> {
    let chosen: Option<(PathBuf, &str)> = match opt {
        Some(p) => Some((PathBuf::from(p), "--real-gh")),
        None => env("GH_PACED_REAL_GH")
            .filter(|p| !p.is_empty())
            .map(|p| (PathBuf::from(p), "GH_PACED_REAL_GH")),
    };
    let path = match chosen {
        Some((p, source)) => {
            if !p.is_absolute() {
                return Err((
                    EXIT_CONFIG,
                    format!("{source} must be an absolute path, got {}", p.display()),
                ));
            }
            if !p.is_file() {
                return Err((
                    EXIT_NO_GH,
                    format!("{source} {} does not exist or is not a file", p.display()),
                ));
            }
            p
        }
        None => match DEFAULT_REAL_GH
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
        {
            Some(p) => p,
            None => {
                return Err((
                    EXIT_NO_GH,
                    format!(
                        "no real gh found at {}; pass --real-gh PATH",
                        DEFAULT_REAL_GH.join(" or ")
                    ),
                ))
            }
        },
    };
    if let (Ok(real), Some(me)) = (
        path.canonicalize(),
        self_exe.and_then(|p| p.canonicalize().ok()),
    ) {
        if real == me {
            return Err((
                EXIT_CONFIG,
                format!(
                    "real gh {} is gh-paced itself; refusing to recurse",
                    path.display()
                ),
            ));
        }
    }
    Ok(path)
}

fn short_host() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most buf.len() bytes into a valid buffer.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return "unknown".to_string();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let full = String::from_utf8_lossy(&buf[..end]).to_string();
    full.split('.').next().unwrap_or("unknown").to_string()
}

fn read_stdin_capped(limit: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    std::io::stdin()
        .lock()
        .take(u64::try_from(limit).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)?;
    Ok(buf)
}

fn run_paced(
    account: Option<String>,
    hostname: Option<String>,
    real_gh: Option<String>,
    admin_allow_file: Option<String>,
    gh_args: Vec<String>,
) -> i32 {
    // Recognised before anything can refuse it. Only a command line naming `git-credential` is
    // classified this early, so no other command is inspected twice.
    let mut credential = gh_args.iter().any(|a| a == "git-credential")
        && classify(&gh_args, &Config::default()).class == crate::classify::Class::GitCredential;
    let mut gh_started = false;
    let outcome = paced_outcome(
        account,
        hostname,
        real_gh,
        admin_allow_file,
        &gh_args,
        &mut credential,
        &mut gh_started,
    );
    if answers_quit(credential, gh_started, outcome) {
        // git then stops at once instead of trying another helper or prompting on a terminal
        // while it holds its caller's locks.
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(b"quit=1\n").and_then(|()| out.flush());
    }
    match outcome {
        Outcome::Exit(code) => code,
        Outcome::Signal(sig) => die_by_signal(sig),
    }
}

/// Run one paced command line. Sets `credential` when the wrapper classifies it as
/// GIT_CREDENTIAL (after gh alias expansion), and `gh_started` once gh was started.
fn paced_outcome(
    account: Option<String>,
    hostname: Option<String>,
    real_gh: Option<String>,
    admin_allow_file: Option<String>,
    gh_args: &[String],
    credential: &mut bool,
    gh_started: &mut bool,
) -> Outcome {
    let account = match account_from(account) {
        Ok(a) => a,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let github_host = match hostname_from(hostname) {
        Ok(h) => h,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let depth: u32 = env_var("GH_PACED_DEPTH")
        .and_then(|d| d.trim().parse().ok())
        .unwrap_or(0);
    if depth >= MAX_DEPTH {
        eprintln!(
            "GH-PACED REFUSED [{account}] gh-paced is nested {depth} deep (limit {MAX_DEPTH}); \
             an alias or extension is probably calling gh in a loop (exit {EXIT_REFUSED})"
        );
        return Outcome::Exit(EXIT_REFUSED);
    }
    let self_exe = std::env::current_exe().ok();
    let real_gh = match resolve_real_gh(real_gh.as_deref(), &env_var, self_exe.as_deref()) {
        Ok(p) => p,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let cfg = match load_config(admin_allow_file.as_deref()) {
        Ok(c) => c,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let dir = match state::state_dir(&env_var) {
        Ok(d) => d,
        Err(e) => {
            loud_error(&format!("state directory: {e}"));
            return Outcome::Exit(EXIT_CONFIG);
        }
    };
    let chain: Vec<String> = env_var("GH_PACED_INFLIGHT_CHAIN")
        .map(|c| {
            c.split(',')
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let clock = RealClock;
    let runner = RealRunner;
    let pid = std::process::id();
    let now = crate::clock::Clock::now(&clock);
    let paths = Paths::new(dir, &account);
    let probe = paths.clone();
    let alive = move |h: &state::Holder| state::holder_alive_in(&probe, h);
    let mut w = Wrapper {
        clock: &clock,
        runner: &runner,
        cfg,
        paths,
        host: short_host(),
        real_gh,
        github_host,
        ambient_repo: env_var("GH_REPO").filter(|v| !v.trim().is_empty()),
        identity_token: None,
        echo: true,
        messages: Vec::new(),
        printed: 0,
        stdin_is_tty: stdin_is_tty(),
        stdin_reader: Box::new(read_stdin_capped),
        chain,
        depth,
        alive: &alive,
        inherited_leases: state::inherited_locked_file_ids(),
        pid,
        start_ticks: state::process_start_ticks(pid).unwrap_or(0),
        nonce: state::new_nonce(now),
        gh_aliases: crate::alias::GhAliases::load_checked(&env_var, &env_os),
        alias_note: None,
        body_bytes_used: 0,
        editor_guard_env: crate::editor::guard_env(&env_var, self_exe.as_deref(), &account),
        self_exe,
        stderr_deadline: None,
        gh_started: false,
        credential_started: None,
    };
    let outcome = w.run(gh_args);
    *credential |= w.credential_started.is_some();
    *gh_started = w.gh_started;
    outcome
}

/// `gh-paced --drain ACCOUNT COMMAND STREAM`, started by gh-paced itself (see
/// [`crate::runner::drain`]). Pushback in what it delivers is recorded as a cooldown for
/// ACCOUNT and COMMAND, unless COMMAND is empty or the configuration or state directory cannot
/// be read; the bytes are delivered either way. Configuration warnings were already printed by
/// the gh-paced that started it, so they are not repeated into the stream.
fn run_drain(args: &[String]) -> i32 {
    use crate::clock::Clock;
    let (Some(account), Some(command), Some(which)) = (
        args.first(),
        args.get(1),
        args.get(2)
            .and_then(|s| crate::runner::Stream::from_name(s)),
    ) else {
        loud_error(&format!(
            "{} is started by gh-paced itself: gh-paced {} ACCOUNT COMMAND err|out",
            crate::wrapper::DRAIN_FLAG,
            crate::wrapper::DRAIN_FLAG
        ));
        return EXIT_USAGE;
    };
    let mut hook = None;
    if !command.is_empty() && state::valid_account(account) {
        let path = config_path(&env_var);
        let (path, explicit) = match &path {
            Some((p, e)) => (Some(p.as_path()), *e),
            None => (None, false),
        };
        if let (Ok((cfg, _)), Ok(dir)) = (
            Config::load(path, explicit, &env_var),
            state::state_dir(&env_var),
        ) {
            let paths = Paths::new(dir, account);
            let (account, command) = (account.clone(), command.clone());
            hook = Some(crate::runner::PushbackHook(std::sync::Arc::new(
                move |s: &crate::pushback::Scanner| {
                    let Some(pb) = s.verdict(&cfg) else {
                        return;
                    };
                    let recorded = crate::wrapper::publish_cooldown(
                        &paths,
                        cfg.lock_wait_secs,
                        RealClock.now(),
                        &pb,
                        &command,
                    );
                    let what = match recorded {
                        Ok(_) if pb.has_no_end() => {
                            "cooldown with no end time recorded".to_string()
                        }
                        Ok(_) => format!("cooldown of {:.0} s recorded", pb.cooldown_secs),
                        Err(e) => format!("the cooldown could not be recorded: {e}"),
                    };
                    let line = format!(
                        "GH-PACED PUSHBACK [{account}] {} in output written after gh exited \
                         (`{command}`): {what}. Never switch accounts to get around it.\n",
                        pb.reason
                    );
                    crate::runner::write_fd_all(2, line.as_bytes());
                },
            )));
        }
    }
    crate::runner::drain(which, hook.as_ref())
}

fn run_status(args: &[String], json: bool) -> i32 {
    let mut account = None;
    let mut all = false;
    let mut help = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => help = true,
            "--all" => all = true,
            "--json" => {}
            "--account" => {
                i += 1;
                let Some(a) = args.get(i) else {
                    return fail(json, Some("status"), EXIT_USAGE, "--account needs a value");
                };
                account = Some(a.clone());
            }
            other => {
                if let Some(a) = other.strip_prefix("--account=") {
                    account = Some(a.to_string());
                } else {
                    return fail(
                        json,
                        Some("status"),
                        EXIT_USAGE,
                        &format!("status: unknown argument {other:?} (see gh-paced status --help)"),
                    );
                }
            }
        }
        i += 1;
    }
    // Help stands alone apart from --json, which leaves it text. Printing it the moment the
    // parser met it let `status --help --bogus` succeed on half a line.
    if help {
        if all || account.is_some() {
            return fail(
                json,
                Some("status"),
                EXIT_USAGE,
                "status: --help stands alone (see gh-paced status --help)",
            );
        }
        print!("{STATUS_HELP}");
        return 0;
    }
    // The line is judged before any file is read, so a bad configuration can't turn a usage
    // error into a configuration error. The account itself may come from the environment,
    // which reading no file settles.
    if all && account.is_some() {
        return fail(
            json,
            Some("status"),
            EXIT_USAGE,
            "status: --all and --account are exclusive",
        );
    }
    let single = if all {
        None
    } else {
        match account_from(account) {
            Ok(a) => Some(a),
            Err((code, e)) => return fail(json, Some("status"), code, &e),
        }
    };
    let cfg = match load_config(None) {
        Ok(c) => c,
        Err((code, e)) => return fail(json, Some("status"), code, &e),
    };
    let dir = match state::state_dir(&env_var) {
        Ok(d) => d,
        Err(e) => {
            return fail(
                json,
                Some("status"),
                EXIT_CONFIG,
                &format!("state directory: {e}"),
            )
        }
    };
    let accounts = match single {
        Some(a) => vec![a],
        // A directory that can't be listed isn't a partial report, because there are no account
        // positions to be partial about. It's the one error, exactly as the same directory named
        // for one account already earned, instead of the empty array `--all` used to answer.
        None => match status::accounts(&dir) {
            Ok(accounts) => accounts,
            Err(e) => {
                return fail(
                    json,
                    Some("status"),
                    EXIT_CONFIG,
                    &format!("state directory: {e}"),
                )
            }
        },
    };
    let now = crate::clock::Clock::now(&RealClock);
    let mut reports = Vec::new();
    let mut rc = 0;
    for a in &accounts {
        match status::report(&Paths::new(dir.clone(), a), &cfg, now) {
            Ok(r) => reports.push(r),
            Err(e) => {
                let e = format!("status for {a}: {e}");
                loud_error(&e);
                rc = EXIT_CONFIG;
                // JSON used to answer null for one failed account and quietly drop a failed
                // one from --all, although status is the command people run when everything
                // else is stuck. The document takes the failed account's place, in account
                // order, and the accounts that could be read keep their established shape.
                if json {
                    reports.push(error_document(Some("status"), &e, EXIT_CONFIG));
                }
            }
        }
    }
    if json {
        let v = if all {
            serde_json::Value::Array(reports)
        } else {
            reports
                .into_iter()
                .next()
                .expect("one account makes a report or an error document")
        };
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else if reports.is_empty() && all && rc == 0 {
        println!("gh-paced: no account state in {}", dir.display());
    } else {
        for r in &reports {
            print!("{}", status::render(r));
        }
    }
    rc
}

fn run_classify(args: &[String], json: bool) -> i32 {
    let mut help = false;
    let mut admin_allow_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => help = true,
            "--json" => {}
            "--admin-allow-file" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return fail(
                        json,
                        Some("classify"),
                        EXIT_USAGE,
                        "--admin-allow-file needs a value",
                    );
                };
                admin_allow_file = Some(v.clone());
            }
            "--" => break,
            other => {
                if let Some(v) = other.strip_prefix("--admin-allow-file=") {
                    admin_allow_file = Some(v.to_string());
                } else {
                    return fail(
                        json,
                        Some("classify"),
                        EXIT_USAGE,
                        &format!(
                            "classify: unknown argument {other:?}; put gh arguments after `--`"
                        ),
                    );
                }
            }
        }
        i += 1;
    }
    if help {
        if admin_allow_file.is_some() || i < args.len() {
            return fail(
                json,
                Some("classify"),
                EXIT_USAGE,
                "classify: --help stands alone (see gh-paced classify --help)",
            );
        }
        print!("{CLASSIFY_HELP}");
        return 0;
    }
    if i >= args.len() {
        return fail(
            json,
            Some("classify"),
            EXIT_USAGE,
            "classify: missing `--` before the gh arguments",
        );
    }
    if admin_allow_file.as_deref() == Some("") {
        return fail(
            json,
            Some("classify"),
            EXIT_USAGE,
            "--admin-allow-file needs a path; an empty one doesn't name a file",
        );
    }
    let cfg = match load_config(admin_allow_file.as_deref()) {
        Ok(c) => c,
        Err((code, e)) => return fail(json, Some("classify"), code, &e),
    };
    let mut gh_args = args[i + 1..].to_vec();
    let mut alias_note = None;
    let mut alias_refusal = None;
    match crate::alias::GhAliases::load_checked(&env_var, &env_os).resolve(&gh_args) {
        crate::alias::Resolution::NotAlias => {}
        crate::alias::Resolution::Expanded { argv, chain } => {
            alias_note = Some(format!(
                "`{}` -> `{}`",
                chain.join("` -> `"),
                argv.join(" ")
            ));
            gh_args = argv;
        }
        crate::alias::Resolution::Shell { argv, chain } => {
            alias_note = Some(format!(
                "shell alias `{}`, which gh runs with `sh -c`",
                chain.join("` -> `")
            ));
            gh_args = argv;
        }
        crate::alias::Resolution::Refused { reason, .. } => alias_refusal = Some(reason),
    }
    let mut c = classify(&gh_args, &cfg);
    if let Some(r) = alias_refusal {
        c.refusal = Some(r);
    }
    if json {
        let v = serde_json::json!({
            "class": c.class.name(),
            "cost": c.cost,
            "command": c.command,
            "reason": c.reason,
            "warnings": c.warnings,
            "refusal": c.refusal,
            "alias": alias_note,
            "admin_allow": c.admin_allow,
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        println!("class:   {}", c.class.name());
        println!("cost:    {}", c.cost);
        println!("command: {}", c.command);
        println!("reason:  {}", c.reason);
        if let Some(a) = &alias_note {
            println!("alias:   {a}");
        }
        for w in &c.warnings {
            println!("warning: {w}");
        }
        if let Some(a) = &c.admin_allow {
            let fields = if a.fields.is_empty() {
                "-".to_string()
            } else {
                a.fields.join(",")
            };
            println!("admin-allow: {} {} fields={}", a.method, a.path, fields);
        }
        if let Some(r) = &c.refusal {
            println!("REFUSED: {r}");
        }
    }
    0
}

/// Run the command line (without the program name) and return the exit status.
pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    let argv: Vec<OsString> = args.collect();
    let command = command_in_argv(&argv);
    let json = json_requested(&argv, command);
    let args = match to_strings(argv.into_iter()) {
        Ok(a) => a,
        Err(e) => return fail(json, command, EXIT_USAGE, &e),
    };
    // Leading copies of --json may stand before one of gh-paced's own commands and nothing
    // else. A paced call's stdout belongs to gh alone, and the protocol flags keep the exact
    // argv the programs that start them spell, so neither takes the flag in that position.
    let start = args.iter().take_while(|a| a.as_str() == "--json").count();
    if start > 0
        && !matches!(
            args.get(start).map(String::as_str),
            Some(
                "status"
                    | "classify"
                    | "quickstart"
                    | "userguide"
                    | "help"
                    | "--help"
                    | "-h"
                    | "--version"
            )
        )
    {
        return fail(
            json,
            None,
            EXIT_USAGE,
            "--json goes with status or classify; a paced call's stdout belongs to gh, \
             so put gh's own --json after `--`",
        );
    }
    let own = &args[start..];
    // Help and the version stay text beside --json, because neither is a report. The guides
    // refuse extra arguments outright instead of printing over half a line: `quickstart
    // --json` and `--version --bogus` both used to succeed while dropping what followed.
    let extra = |rest: &[String]| rest.iter().find(|a| a.as_str() != "--json").cloned();
    match own.first().map(String::as_str) {
        None => {
            print!("{HELP}");
            return EXIT_USAGE;
        }
        Some("help") => {
            let topics: Vec<&String> = own[1..].iter().filter(|a| a.as_str() != "--json").collect();
            match topics.as_slice() {
                [] => print!("{HELP}"),
                [t] if t.as_str() == "status" => print!("{STATUS_HELP}"),
                [t] if t.as_str() == "classify" => print!("{CLASSIFY_HELP}"),
                _ => {
                    return fail(
                        json,
                        Some("help"),
                        EXIT_USAGE,
                        "help takes at most one topic: status or classify",
                    )
                }
            }
            return 0;
        }
        Some("--help" | "-h") => {
            if let Some(a) = extra(&own[1..]) {
                return fail(
                    json,
                    Some("help"),
                    EXIT_USAGE,
                    &format!("unknown argument {a:?} after --help; try `gh-paced help status`"),
                );
            }
            print!("{HELP}");
            return 0;
        }
        Some("--version") => {
            if let Some(a) = extra(&own[1..]) {
                return fail(
                    json,
                    Some("version"),
                    EXIT_USAGE,
                    &format!("unknown argument {a:?} after --version"),
                );
            }
            println!(
                "gh-paced {}\ncommit {}",
                env!("CARGO_PKG_VERSION"),
                build_stamp::commit_text(
                    option_env!("GH_PACED_BUILD_COMMIT"),
                    option_env!("GH_PACED_BUILD_DIRTY")
                )
            );
            return 0;
        }
        Some(name @ ("quickstart" | "userguide")) => {
            if start > 0 || !own[1..].is_empty() {
                return fail(
                    json,
                    command,
                    EXIT_USAGE,
                    &format!("{name} is text and takes no arguments"),
                );
            }
            print!(
                "{}",
                if name == "quickstart" {
                    crate::QUICKSTART
                } else {
                    crate::USER_GUIDE
                }
            );
            return 0;
        }
        Some("status") => return run_status(&own[1..], json),
        Some(crate::editor::EDIT_GUARD_FLAG) => {
            let cfg = match load_config(None) {
                Ok(c) => c,
                Err((code, e)) => {
                    loud_error(&e);
                    return code;
                }
            };
            return crate::editor::run_guard(&own[1..], &env_var, &cfg);
        }
        Some(crate::wrapper::DRAIN_FLAG) => return run_drain(&own[1..]),
        Some("classify") => return run_classify(&own[1..], json),
        _ => {}
    }
    // A paced line. Any exact --json before `--` refuses here, before gh starts, which is why
    // the error document can't mix with gh's output; a valid paced line therefore never asks
    // for JSON, and its runtime failures keep their established streams and statuses.
    let mut account = None;
    let mut hostname = None;
    let mut real_gh = None;
    let mut admin_allow_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--" => {
                if admin_allow_file.as_deref() == Some("") {
                    return fail(
                        json,
                        None,
                        EXIT_USAGE,
                        "--admin-allow-file needs a path; an empty one doesn't name a file",
                    );
                }
                return run_paced(
                    account,
                    hostname,
                    real_gh,
                    admin_allow_file,
                    args[i + 1..].to_vec(),
                );
            }
            "--json" => {
                return fail(
                    json,
                    None,
                    EXIT_USAGE,
                    "--json goes with status or classify; a paced call's stdout belongs to gh, \
                     so put gh's own --json after `--`",
                );
            }
            "--account" | "--hostname" | "--real-gh" | "--admin-allow-file" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return fail(json, None, EXIT_USAGE, &format!("{a} needs a value"));
                };
                if a == "--account" {
                    account = Some(v.clone());
                } else if a == "--hostname" {
                    hostname = Some(v.clone());
                } else if a == "--real-gh" {
                    real_gh = Some(v.clone());
                } else {
                    admin_allow_file = Some(v.clone());
                }
            }
            _ => {
                if let Some(v) = a.strip_prefix("--account=") {
                    account = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--hostname=") {
                    hostname = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--real-gh=") {
                    real_gh = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--admin-allow-file=") {
                    admin_allow_file = Some(v.to_string());
                } else {
                    return fail(
                        json,
                        None,
                        EXIT_USAGE,
                        &format!(
                            "unknown argument {a:?}; gh arguments go after `--` (gh-paced --account NAME -- <gh args>)"
                        ),
                    );
                }
            }
        }
        i += 1;
    }
    fail(
        json,
        None,
        EXIT_USAGE,
        "missing `--` before the gh arguments (gh-paced --account NAME -- <gh args>)",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// The scan as `main` runs it: the command first, then the flag it may spend words on.
    fn json(args: &[&str]) -> bool {
        let argv = argv(args);
        json_requested(&argv, command_in_argv(&argv))
    }

    #[test]
    fn only_the_exact_json_before_the_separator_counts() {
        assert!(json(&["--json", "status"]));
        assert!(json(&["status", "--bogus", "--json"]));
        assert!(json(&["classify", "--json", "--", "pr", "view"]));
        // gh's own flag, a spelling gh-paced doesn't accept, and a value flag's value.
        assert!(!json(&[
            "classify", "--", "pr", "view", "1", "--json", "state"
        ]));
        assert!(!json(&["--account", "x", "--", "pr", "view", "--json"]));
        assert!(!json(&["status", "--json=true"]));
        assert!(!json(&["status", "--account", "--json"]));
        assert!(!json(&[
            "classify",
            "--admin-allow-file",
            "--json",
            "--",
            "pr",
            "view"
        ]));
        assert!(!json(&["status", "--account=--json"]));
        // A paced line's own value flags still spend their word.
        assert!(!json(&["--real-gh", "--json", "--", "pr", "view"]));
        assert!(!json(&["--account", "--json", "--", "pr", "view"]));
        assert!(!json(&["--hostname", "--json", "--", "pr", "view"]));
        // A flag that doesn't belong to the command spends nothing, so the exact flag behind it
        // still earns the document the guide promises. The guides and help take no values.
        assert!(json(&["status", "--real-gh", "--json"]));
        assert!(json(&["status", "--admin-allow-file", "--json"]));
        assert!(json(&["classify", "--account", "--json", "--", "pr"]));
        assert!(json(&["help", "--account", "--json"]));
        assert!(json(&["--version", "--account", "--json"]));
        assert!(json(&["quickstart", "--account", "--json"]));
    }

    #[test]
    fn a_command_stands_first_or_behind_leading_json() {
        assert_eq!(command_in_argv(&argv(&["status"])), Some("status"));
        assert_eq!(
            command_in_argv(&argv(&["--json", "--json", "classify"])),
            Some("classify")
        );
        assert_eq!(command_in_argv(&argv(&["--help"])), Some("help"));
        assert_eq!(command_in_argv(&argv(&["--version"])), Some("version"));
        assert_eq!(command_in_argv(&argv(&["--bogus", "status"])), None);
        assert_eq!(
            command_in_argv(&argv(&["--account", "x", "--", "status"])),
            None
        );
        assert_eq!(command_in_argv(&argv(&["--drain"])), None);
        assert_eq!(command_in_argv(&argv(&[])), None);
    }
}
