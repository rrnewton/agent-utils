//! One paced gh invocation: classify, copy the files it sends, guard, wait for admission
//! (refreshing the account snapshot when due), run gh, and record the outcome.
//!
//! Every decision is made while holding the account lock and against a time read after the lock
//! was taken, so a process that waited for the lock cannot charge a slot in the past.

use crate::alias::Resolution;
use crate::audit::{self, Record};
use crate::budget::{halved, Bucket};
use crate::classify::{classify, flag_values, is_git_credential, parse_api, Class, Classification};
use crate::cli::EXIT_CONFIG;
use crate::clock::{Clock, RealClock};
use crate::config::{ClassLimits, Config};
use crate::guard::{self, Verdict};
use crate::identity;
use crate::pushback::{has_no_end, Forbidden, Pushback, Scanner};
use crate::ratelimit;
use crate::runner::{
    write_stderr_bounded, DrainCommand, Exit, Invocation, PushbackHook, Ran, Runner,
    MAX_CAPTURE_BYTES,
};
use crate::snapshot;
use crate::state::{self, Cooldown, Holder, Lease, Paths, State};
use crate::timefmt::human;
use std::io::Write;
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Whether a call that got an unknown HTTP 403 may wait before it returns: gh ran and failed
/// (exited with a non-zero status, not by a signal), the call is not a GIT_CREDENTIAL call (git
/// may hold its caller's locks), and its caller has not asked it to stop.
fn may_back_off(c: &Classification, ran: Option<Ran>) -> bool {
    c.class != Class::GitCredential
        && ran.is_some_and(|r| {
            matches!(r.exit, Exit::Code(n) if n != 0) && r.late_signal.is_none() && !r.deadline_hit
        })
}

/// Exit status when a budget, cooldown or recursion limit refuses the call.
pub const EXIT_REFUSED: i32 = 75;
/// Exit status when the content guard refuses a write body.
pub const EXIT_CONTENT: i32 = 65;
/// Exit status for a usage error or a refused command shape (fast watch).
pub const EXIT_USAGE: i32 = 64;

/// The argument that runs gh-paced as a drainer: `gh-paced --drain ACCOUNT COMMAND STREAM`
/// (see [`crate::runner::drain`]). COMMAND is the call's command for pushback cooldowns; empty
/// for a LOCAL call, whose output records no pushback.
pub const DRAIN_FLAG: &str = "--drain";
/// Exit status for an internal error (state cannot be locked, read or written).
pub const EXIT_INTERNAL: i32 = 70;
/// Exit status when the real gh cannot be run.
pub const EXIT_NO_GH: i32 = 127;

/// How often a WRITE waiting for another in-flight WRITE re-checks, seconds. Every re-check
/// prints a warning and writes a `throttle` audit record.
pub const IN_FLIGHT_POLL_SECS: f64 = 5.0;
/// After a signal arrives while gh's output is still being delivered, how long gh-paced's own
/// messages may take to reach stderr before the rest are dropped (they stay in the audit log).
pub const LATE_SIGNAL_STDERR_SECS: f64 = 2.0;
/// How often a call waiting for another process's rate-limit refresh re-checks, seconds.
pub const REFRESH_POLL_SECS: f64 = 1.0;
/// The `command` recorded on the pause set by [`recovery_state`].
pub const RECOVERY_COMMAND: &str = "(state recovery)";

/// How the invocation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Exit with this status.
    Exit(i32),
    /// gh was killed by this signal; die by it too.
    Signal(i32),
}

/// Why the identity proof didn't produce a token.
enum ProveError {
    /// A refusal to print and audit, with its exit status.
    Refuse(i32, String),
    /// The caller interrupted the capture; gh-paced dies by it.
    Signal(i32),
}

/// Why a rate-limit refresh didn't finish ordinarily.
enum RefreshError {
    Internal(String),
    Signal(i32),
}

/// Reads up to `n` bytes of stdin (until EOF or `n`), within that many
/// seconds when a bound stands.
pub type StdinReader<'a> = Box<dyn FnMut(usize, Option<f64>) -> std::io::Result<Vec<u8>> + 'a>;

/// Everything one invocation needs. Tests build it with a fake clock and runner.
pub struct Wrapper<'a> {
    /// Time source.
    pub clock: &'a dyn Clock,
    /// Process runner.
    pub runner: &'a dyn Runner,
    /// Effective configuration.
    pub cfg: Config,
    /// State file paths for the account.
    pub paths: Paths,
    /// Short host name for messages and audit.
    pub host: String,
    /// Absolute path of the real gh.
    pub real_gh: PathBuf,
    /// The GitHub host this call is configured for (`identity::DEFAULT_HOSTNAME`
    /// unless `--hostname` or `$GH_HOST` named another), normalised. The
    /// account in [`Wrapper::paths`] is a login on this host, and no other
    /// host's login may answer for it.
    pub github_host: String,
    /// `$GH_REPO` as the caller set it, when they set it. A value naming
    /// another host refuses a paced call, because gh would target that host
    /// however the command line reads.
    pub ambient_repo: Option<String>,
    /// `$GH_REPO` held bytes that aren't UTF-8. Gh would read them and
    /// gh-paced can't, so a non-local call refuses rather than treating
    /// the variable as unset; `--version` and other local calls still run.
    pub ambient_repo_unreadable: bool,
    /// Construct with `None`. The configured account's stored token, read
    /// from gh's local credential store before admission (see
    /// [`crate::identity`]). It rides only in the child's environment: no
    /// message, audit record or state file ever holds it.
    pub identity_token: Option<String>,
    /// Print messages to stderr as well as collecting them.
    pub echo: bool,
    /// Every message printed (for tests and for the caller).
    pub messages: Vec<String>,
    /// Construct with 0. How many of [`Wrapper::messages`] have been written to stderr.
    /// Messages are queued while the account lock may be held and written only at points where
    /// it is not (before a sleep, before gh starts, at the end), so a consumer that has stopped
    /// reading stderr stalls this invocation alone and never the account's other gh calls.
    pub printed: usize,
    /// gh-paced's stdin is a terminal.
    pub stdin_is_tty: bool,
    /// Reads stdin when the content guard must inspect it.
    pub stdin_reader: StdinReader<'a>,
    /// Nonces of enclosing gh-paced invocations (`GH_PACED_INFLIGHT_CHAIN`).
    pub chain: Vec<String>,
    /// Nesting depth (`GH_PACED_DEPTH`).
    pub depth: u32,
    /// Liveness test for in-flight holders and refresh claims (production:
    /// `state::holder_alive_in`, the lease lock when there is one).
    pub alive: &'a dyn Fn(&Holder) -> bool,
    /// Device and inode of every regular file this process holds through a descriptor that
    /// itself holds an exclusive `flock` (`state::inherited_locked_file_ids`). An in-flight WRITE
    /// is treated as this invocation's own ancestor, and not waited for, only when its nonce is
    /// in [`Wrapper::chain`] AND its lease file is in this list. Only a holder of that WRITE's
    /// own locked open file (its gh, or a process gh started) qualifies; opening the lease file
    /// again does not.
    pub inherited_leases: Vec<(u64, u64)>,
    /// This process's ID.
    pub pid: u32,
    /// This process's start time in clock ticks.
    pub start_ticks: u64,
    /// This invocation's random identifier.
    pub nonce: String,
    /// gh's own command aliases (`alias::GhAliases::load`). A command line that invokes one is
    /// expanded before anything else looks at it, and gh is given the expansion.
    pub gh_aliases: crate::alias::GhAliases,
    /// The gh alias this invocation expanded, named on every refusal banner (set by
    /// [`Wrapper::run`]; `None` to start).
    pub alias_note: Option<String>,
    /// Variables that make gh open its editor through `gh-paced --edit-guard`
    /// (`editor::guard_env`), added to the environment of every WRITE call while the content
    /// guard is on, so text gh composes in an editor is checked too. Empty: no editor guard.
    pub editor_guard_env: Vec<(String, String)>,
    /// Body bytes the content guard admitted from this call's arguments and stdin (set by the
    /// content guard; 0 to start), passed to the editor guard as
    /// [`crate::editor::PRIOR_BYTES_VAR`] so both share one size allowance.
    pub body_bytes_used: u64,
    /// gh-paced's own executable, run as `gh-paced --drain` to keep delivering a stream that a
    /// process gh started still holds after gh exits (see the runner module). `None`: such a
    /// stream is closed after the runner's cutoffs, and a warning says later output was lost.
    pub self_exe: Option<std::path::PathBuf>,
    /// Construct with `None`. Set once a signal arrives while gh's output is still being
    /// delivered: messages are then written to stderr only until this instant, each write given
    /// up when it would wait past it, so a consumer that has stopped reading cannot keep
    /// gh-paced from dying by the signal.
    pub stderr_deadline: Option<Instant>,
    /// Construct with `false`. Set just before gh is started, and cleared again when the runner
    /// reports that gh's program could not be executed, so the caller knows whether gh could
    /// have written to stdout: a GIT_CREDENTIAL call that ends without starting gh is
    /// answered with `quit=1` (see `cli::run_paced`).
    pub gh_started: bool,
    /// Construct with `None`. The monotonic clock reading ([`Clock::monotonic`], which setting
    /// the system time does not move) at which a GIT_CREDENTIAL call
    /// (`auth git-credential get`) was first recognised, before gh's aliases are resolved, or
    /// after that when only an alias's expansion is one. Its wait bound (`Config::max_wait`)
    /// counts from here, and covers every wait: for its budget and for the state lock, before and
    /// after gh runs. Recording pushback is the exception: it is cleared once gh's output shows
    /// pushback, so that cooldown is recorded within the whole GH_PACED_LOCK_WAIT.
    pub credential_started: Option<f64>,
    /// Told the wait being offered whenever the state lock turns out
    /// to be held, when a caller sets one. Production sets `None`;
    /// the replay tests use it as their evidence that a call waited,
    /// and for how long it meant to.
    pub on_lock_contended: Option<&'a (dyn Fn(f64) + Sync)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Cooldown,
    Block,
    InFlight,
    Refresh,
    Bucket,
    Hour,
    RefreshBudget,
}

impl WaitKind {
    /// A polled wait re-checks every few seconds instead of sleeping until a known time.
    fn polled(self) -> bool {
        matches!(self, WaitKind::InFlight | WaitKind::Refresh)
    }
}

/// What the refresh step decided for this admission pass.
enum RefreshStep {
    /// Nothing to do: proceed with the snapshot there is (possibly none).
    Skip,
    /// This process claimed the refresh and charged its READ token; run it outside the lock.
    Run,
    /// There is no snapshot and another live process is fetching one: wait for it.
    WaitForOther,
    /// A refresh is due but the READ budget has no token for it yet: wait this long (subject
    /// to `GH_PACED_MAX_WAIT`) rather than run without current account feedback.
    WaitForRead(f64),
}

/// Whether a call answers `quit=1` on stdout (the git credential protocol's "stop now"): a
/// GIT_CREDENTIAL call that ended without starting gh, refused or unable to run. git ignores a
/// helper's exit status; without `quit=1` it would try another helper or prompt on a terminal.
/// Never once gh started, since gh may already have answered.
pub fn answers_quit(credential: bool, gh_started: bool, outcome: Outcome) -> bool {
    credential && !gh_started && outcome != Outcome::Exit(0)
}

/// A call that passed admission.
struct Admitted {
    waited: f64,
    lease: Option<Lease>,
}

/// Record the cooldown `pb` calls for in the account's cooldown record, unless a longer one is
/// already recorded, as soon as gh's output shows the pushback. Prints nothing: it runs on a
/// reader thread while gh's output streams, and [`Wrapper::finish`] prints the banner and
/// records the same cooldown in the state file afterwards. True when the record was written.
pub fn publish_cooldown(
    paths: &Paths,
    lock_wait_secs: f64,
    now: f64,
    pb: &Pushback,
    command: &str,
) -> Result<bool, String> {
    let _guard = state::lock_within(paths, lock_wait_secs)?;
    let cd = Cooldown {
        until: pb.until(now),
        set_at: now,
        reason: pb.reason.clone(),
        command: command.to_string(),
    };
    state::extend_cooldown(paths, &cd)
}

/// State used in place of an unusable state file: every class blocked for the next hour
/// whatever its limits are by then (the lost history may have held a full hour of calls) and a
/// pause of `cooldown_secs`.
pub fn recovery_state(cfg: &Config, now: f64) -> State {
    let mut st = State::new();
    for class in Class::PACED {
        st.buckets
            .insert(class.name().to_string(), Bucket::saturated(now));
    }
    st.cooldown = Some(Cooldown {
        until: now + cfg.cooldown_secs,
        set_at: now,
        reason: "the pacing state file was unusable and was quarantined".to_string(),
        command: RECOVERY_COMMAND.to_string(),
    });
    st
}

#[derive(Debug, Clone)]
struct Wait {
    secs: f64,
    kind: WaitKind,
    text: String,
}

fn fmt_num(x: f64) -> String {
    if (x - x.round()).abs() < 1e-9 {
        format!("{}", x.round() as i64)
    } else {
        format!("{x:.1}")
    }
}

/// Human description of a refill rate: `1 per 30 s` for slow rates, `20/min` otherwise.
pub fn describe_rate(l: ClassLimits) -> String {
    if l.per_minute <= 0.0 {
        return "0/min".to_string();
    }
    let interval = 60.0 / l.per_minute;
    if interval >= 10.0 - 1e-9 {
        format!("1 per {} s", fmt_num(interval))
    } else {
        format!("{}/min", fmt_num(l.per_minute))
    }
}

/// The audit detail for a pushback: the reason and the cooldown the
/// scanner itself called for. The length matters as much as the
/// reason, because a late signal bounds the banner's stderr write
/// ([`LATE_SIGNAL_STDERR_SECS`]) and may drop its words whole, and
/// the state files alone can't always say whose scan set the pause:
/// a reader's hook can record a longer cooldown just before the
/// process ends. This record is written by the process that took
/// the scanner, whatever stderr did. A cooldown with no end needs
/// no length, since its reason already says so.
fn pushback_detail(pb: &Pushback) -> String {
    if pb.has_no_end() {
        pb.reason.clone()
    } else {
        format!("{}; cooldown {} s", pb.reason, fmt_num(pb.cooldown_secs))
    }
}

fn paced_api(class: Class) -> bool {
    matches!(class, Class::Read | Class::Search | Class::Write)
}

impl Wrapper<'_> {
    /// Queue one message. [`Wrapper::flush`] writes it to stderr.
    fn emit(&mut self, line: String) {
        self.messages.push(line);
    }

    /// Write the queued messages to stderr. Call only where the account lock is not held.
    fn flush(&mut self) {
        if self.printed >= self.messages.len() {
            return;
        }
        if self.echo {
            let mut text = String::new();
            for line in &self.messages[self.printed..] {
                text.push_str(line);
                text.push('\n');
            }
            match self.stderr_deadline {
                None => {
                    let _ = std::io::stderr().write_all(text.as_bytes());
                }
                Some(deadline) => {
                    write_stderr_bounded(text.into_bytes(), deadline);
                }
            }
        }
        self.printed = self.messages.len();
    }

    fn loud(&mut self, kind: &str, text: &str) {
        let line = format!("GH-PACED {kind} [{}] {text}", self.paths.account);
        self.emit(line);
    }

    fn banner(&mut self, kind: &str, lines: &[String]) {
        let rule = format!("GH-PACED {}", "*".repeat(68));
        self.emit(rule.clone());
        for l in lines {
            self.loud(kind, l);
        }
        if kind == "REFUSED" {
            if let Some(note) = self.alias_note.clone() {
                self.loud(kind, &note);
            }
        }
        self.emit(rule);
    }

    fn when(&self, at: f64) -> String {
        human(at, self.clock.now(), self.cfg.display_tz)
    }

    fn holder(&self, class: Class, since: f64, lease: Option<String>) -> Holder {
        Holder {
            pid: self.pid,
            start_ticks: self.start_ticks,
            nonce: self.nonce.clone(),
            class,
            since,
            lease,
        }
    }

    /// True when `h` is the in-flight WRITE of an enclosing gh-paced (see
    /// [`Wrapper::inherited_leases`]).
    fn is_ancestor(&self, h: &Holder) -> bool {
        self.chain.contains(&h.nonce)
            && h.lease
                .as_deref()
                .filter(|n| self.paths.is_lease_name(n))
                .and_then(|n| state::file_id(&self.paths.dir.join(n)))
                .is_some_and(|id| self.inherited_leases.contains(&id))
    }

    fn record(&self, event: &str, c: &Classification, summary: &str) -> Record {
        let mut r = Record::at(self.clock.now(), &self.host, event);
        r.class = c.class.name().to_string();
        r.cost = c.cost;
        r.command = c.command.clone();
        r.argv = summary.to_string();
        if c.class == Class::GitCredential {
            r.caller = audit::caller_identity();
        }
        r
    }

    fn write_audit(&mut self, r: &Record) {
        if let Err(e) = audit::append(&self.paths.audit(), r) {
            self.loud("WARNING", &format!("audit log not written: {e}"));
        }
    }

    /// Lock, read the clock, load and reap (removing dead holders' lease files). The time is
    /// read after the lock is held, so it is never older than the state it is applied to. The
    /// last value says whether another process held the lock at the first try.
    fn open_state(&mut self) -> Result<(state::LockGuard, State, f64, bool), String> {
        let (guard, contended) = self.lock()?;
        let now = self.clock.now();
        let cfg = self.cfg.clone();
        let loaded = state::load(&self.paths, now, &|t| recovery_state(&cfg, t));
        if let Some(w) = &loaded.warning {
            let w = w.clone();
            self.banner("WARNING", &[w]);
        }
        let mut st = loaded.state;
        for dead in st.reap(self.alive) {
            if let Some(name) = &dead.lease {
                state::remove_lease(&self.paths, name);
            }
        }
        Ok((guard, st, now, contended))
    }

    /// How long to wait for the state lock: GH_PACED_LOCK_WAIT, and for a GIT_CREDENTIAL call
    /// no longer than what is left of its wait bound (0, a single try, once that has passed).
    /// The second value names that bound when it is the shorter one.
    fn lock_wait(&self) -> (f64, Option<String>) {
        let full = self.cfg.lock_wait_secs;
        let Some(left) = self.credential_left() else {
            return (full, None);
        };
        let left = left.max(0.0);
        if left >= full {
            return (full, None);
        }
        (left, Some(self.credential_lock_note(left)))
    }

    /// Seconds left of a GIT_CREDENTIAL call's wait bound by the monotonic clock (0 or less once
    /// it has passed), or `None` for any other call.
    fn credential_left(&self) -> Option<f64> {
        let started = self.credential_started?;
        let (bound, _) = self.cfg.max_wait(Class::GitCredential);
        Some(started + bound - self.clock.monotonic())
    }

    fn credential_lock_note(&self, left: f64) -> String {
        let (bound, var) = self.cfg.max_wait(Class::GitCredential);
        format!(
            "a GIT_CREDENTIAL call waits for it only within its {var}={} s bound, which had {} s \
             left",
            fmt_num(bound),
            fmt_num(left)
        )
    }

    /// Take the state lock within [`Self::lock_wait`]. The second value says whether another
    /// process held it at the first try, so that this one waited for it.
    ///
    /// A GIT_CREDENTIAL call also stops waiting as soon as its bound passes, checked against the
    /// clock on every try: `lock_wait` turns the bound into a number of seconds before the lock
    /// is first tried, and time that passes after that (a stall, a suspend) would otherwise
    /// be added to the bound.
    fn lock(&self) -> Result<(state::LockGuard, bool), String> {
        let (wait, note) = self.lock_wait();
        let left = || self.credential_left().unwrap_or(f64::INFINITY);
        state::lock_within_noting_until_observed(&self.paths, wait, &left, self.on_lock_contended)
            .map_err(|e| {
                let note = note.or_else(|| {
                    self.credential_left()
                        .filter(|left| *left <= 0.0)
                        .map(|_| self.credential_lock_note(0.0))
                });
                match note {
                    Some(n) => format!("{e}; {n}"),
                    None => e,
                }
            })
    }

    fn child_env(&self) -> Vec<(String, String)> {
        let mut chain = self.chain.clone();
        chain.push(self.nonce.clone());
        let mut env = vec![
            ("GH_PACED_INFLIGHT_CHAIN".to_string(), chain.join(",")),
            ("GH_PACED_DEPTH".to_string(), (self.depth + 1).to_string()),
        ];
        env.extend(identity::identity_env(
            &self.paths.account,
            &self.github_host,
            self.identity_token.as_deref(),
        ));
        env
    }

    /// Variables a paced child must not inherit: the ambient tokens,
    /// and every per-call variable that can retarget a subprocess gh
    /// starts, choose its certificate authority, log its headers or
    /// name a program it runs (see
    /// [`identity::per_call_child_variable`]). The names come from this
    /// process's own environment, because the numbered
    /// `GIT_CONFIG_KEY_n` pairs can't be listed ahead of time. Every
    /// spawn gets the same removal — local, proof, refresh and paced —
    /// because no route needs a git transport or credential program
    /// chosen for it, and reasoning per route is how one gets missed.
    fn child_env_remove(&self) -> Vec<String> {
        let mut names: Vec<String> = identity::TOKEN_VARIABLES
            .iter()
            .map(|v| v.to_string())
            .collect();
        names.extend(
            std::env::vars_os()
                .filter_map(|(name, _)| name.into_string().ok())
                .filter(|name| identity::per_call_child_variable(name)),
        );
        names
    }

    /// Print and audit a refusal decided before gh starts, then answer its
    /// exit status.
    fn refuse_before_gh(
        &mut self,
        c: &Classification,
        summary: &str,
        reason: &str,
        code: i32,
    ) -> i32 {
        self.banner(
            "REFUSED",
            &[
                reason.to_string(),
                format!("not running `{}` (exit {code})", c.command),
            ],
        );
        let mut r = self.record("refuse", c, summary);
        r.rc = Some(code);
        r.detail = reason.to_string();
        if let Err(e) = self.audit_locked(&r) {
            return match self.internal_error("cannot record refusal", &e) {
                Outcome::Exit(code) => code,
                Outcome::Signal(sig) => sig,
            };
        }
        code
    }

    /// Pin `auth status` and `auth token` to the configured host and account.
    ///
    /// A hostname alone doesn't pin the status. The command has no `--user`,
    /// and its help says it tests each known account on the host, refreshing
    /// any expired token, so `--hostname` by itself is an identity probe of
    /// logins nobody configured — three connects for a store with two
    /// accounts, charged as one READ, checked against a fake store
    /// and a local proxy. With `--active` beside the configured host the
    /// same line made exactly one connect, for the environment token this
    /// wrapper proved, so that's the pin: the wrapper adds it, refuses a
    /// line that turns it off, and refuses a flag it doesn't know, since
    /// that flag may take a pin as its value. The line is read by an exact
    /// parser for the same reason. A superset scan finds a hostname in
    /// `--template --hostname=github.com` that pflag gave to `--template`,
    /// and an emptiness test built on it skips a pin gh then doesn't see.
    ///
    /// The token takes `--user` outright, matched exactly, because gh's
    /// store lookup is exact and a case-only difference is a different
    /// spelling of a login gh won't find. The names go before a real `--`,
    /// where flags still stand.
    fn pin_auth(&self, args: &mut Vec<String>, c: &Classification) -> Result<(), String> {
        let Some(sub @ ("status" | "token")) = c.sub.as_deref() else {
            return Ok(());
        };
        if c.family != "auth" {
            return Ok(());
        }
        let account = &self.paths.account;
        let (rest, parsed) = crate::classify::parse_auth(args, sub).map_err(|why| {
            format!(
                "{why}, so the configured identity can't be pinned to it; spell the call \
                 with gh's documented `auth {sub}` flags"
            )
        })?;
        // An empty or whitespace-only occurrence comes out before any
        // pin goes in. Filtering it from the judgement alone left it in
        // last place, where pflag keeps it: `auth token --user=acct
        // --user=` then ran with no user pin after the empty one, on an
        // unconfirmed reading of an empty value. The spans come from
        // the exact parser, so body or template text that looks like
        // the flag stays text, and a bundled `-ah=` keeps its `-a`.
        let mut empties: Vec<(usize, usize, String, Option<String>)> = parsed
            .value_spans("hostname")
            .into_iter()
            .chain(parsed.value_spans("user"))
            .filter(|(_, _, v, _)| v.trim().is_empty())
            .collect();
        empties.sort_by_key(|(start, _, _, _)| std::cmp::Reverse(*start));
        let mut removed = 0usize;
        for (start, end, _, keep) in empties {
            match keep {
                Some(keep) => {
                    args[rest + start] = keep;
                    args.drain(rest + start + 1..rest + end);
                    removed += end - start - 1;
                }
                None => {
                    args.drain(rest + start..rest + end);
                    removed += end - start;
                }
            }
        }
        let mut additions: Vec<String> = Vec::new();
        if sub == "status" {
            match parsed.bool_of("active") {
                Some(true) => {}
                Some(false) => {
                    return Err(format!(
                        "`gh auth status` without --active tests every known account on \
                         {}, logins this call wasn't configured for; gh-paced only runs it \
                         for the configured account, {account}",
                        self.github_host
                    ))
                }
                None => additions.push("--active".to_string()),
            }
        }
        // An empty value is absent. A same-host spelling that isn't the
        // configured one (`github.com.`, `github.com:443`) counts as
        // absent for the pin too, because gh can read a different token
        // variable for it than the one holding the proved token; the
        // pin appended after it wins in pflag, so gh only ever acts on
        // the normalized configured host.
        let hosts: Vec<&str> = parsed
            .values_of("hostname")
            .into_iter()
            .filter(|h| !h.trim().is_empty())
            .collect();
        for host in &hosts {
            if let Some(why) =
                identity::other_host_refusal("`--hostname`", host, &self.github_host, account)
            {
                return Err(why);
            }
        }
        if !hosts.iter().all(|h| *h == self.github_host) || hosts.is_empty() {
            additions.push("--hostname".to_string());
            additions.push(self.github_host.clone());
        }
        if sub == "token" {
            let users: Vec<&str> = parsed
                .values_of("user")
                .into_iter()
                .filter(|u| !u.trim().is_empty())
                .collect();
            for user in &users {
                if *user != account {
                    return Err(format!(
                        "`--user` names another account, while this call is configured for {account} \
                         on {}; gh-paced won't print or refresh another account's token, \
                         and gh's store lookup is exact, so even a case-only difference \
                         names no login it holds",
                        self.github_host
                    ));
                }
            }
            if users.is_empty() {
                additions.push("--user".to_string());
                additions.push(account.clone());
            }
        }
        let at = rest + parsed.flags_end - removed;
        for (n, word) in additions.into_iter().enumerate() {
            args.insert(at + n, word);
        }
        Ok(())
    }

    /// Strip empty `--hostname` occurrences and rewrite same-host
    /// spellings to the configured host, on the two lines whose exact
    /// parsers report where the flag stands (`api`, `attestation`).
    ///
    /// An empty value is absent, although merely skipping its judgement
    /// would lean on gh reading an empty hostname as unset, which nobody
    /// has confirmed; removing the occurrence doesn't. A same-host
    /// spelling like `github.com.` or `github.com:443` isn't absent, but
    /// gh can read a different token variable for it than the one holding
    /// the proved token, so the caller would get the fake placeholder
    /// for a host this call is configured for. Rewriting the value in
    /// place is safe here, because the spans come from parsers that know
    /// a body or template value merely looking like the flag isn't one.
    /// A URL standing in a positional or a repository value gets no such
    /// rewrite, and neither does a `--hostname` standing on any other
    /// modelled command, although the target check judges one wherever
    /// it stands: the same host spelled `github.com.` runs there and may
    /// still receive the placeholder, which fails authentication rather
    /// than sending the real token, and an empty one counts as absent
    /// while staying on the line gh rejects or ignores today. The guide
    /// names that limit. Another host is left exactly as spelled, for
    /// the target check to refuse by name.
    fn rewrite_hostname_flags(&self, args: &mut Vec<String>, c: &Classification) {
        if c.opaque {
            return;
        }
        let rest = crate::classify::command_rest(args);
        let spans: Vec<(usize, usize, String)> = match c.family.as_str() {
            "api" => parse_api(&args[rest..]).hostname_spans,
            "attestation" => guard::target_args(c, &args[rest..]).hostname_spans,
            _ => return,
        };
        for (start, end, value) in spans.into_iter().rev() {
            let (start, end) = (rest + start, rest + end);
            if value.trim().is_empty() {
                args.drain(start..end);
            } else if identity::same_hostname(&value, &self.github_host)
                && value != self.github_host
            {
                if end - start == 1 {
                    args[start] = format!("--hostname={}", self.github_host);
                } else {
                    args[start + 1] = self.github_host.clone();
                }
            }
        }
    }

    /// Why a paced call can't run under the configured identity, when a
    /// target the wrapper can read names another host or carries a
    /// credential of its own.
    ///
    /// The readable targets are `$GH_REPO`, every `--repo` value, a
    /// `gh api` hostname or endpoint in any positional, a `--hostname`
    /// or signer wherever one stands on a modelled command, a clone's
    /// git flags, and the host a git credential request names. The flag may stand before the command words, and
    /// the lead walk keeps the values it skipped, so a modelled line
    /// needs no superset scan: one used to run here, and it read a body
    /// or a title that looked like `--repo=...` as a repository, and a
    /// search query after `--` as one too, although the guide said
    /// text stayed text.
    /// An unrecognised `gh api` flag refuses too, because it may take the
    /// endpoint as its value and the target then can't be proved. The
    /// `--repo` scan stands above the opaque return, too: a repository
    /// naming another host doesn't become safe because the command carrying
    /// it wasn't modelled, which is how a built-in the command tree hadn't
    /// caught up with reached another host. The rest of an opaque command's
    /// arguments belong to another program, or to a command nobody modelled,
    /// so they aren't read as gh flags. A standalone URL or repository gh
    /// takes as a positional, a plainly URL-shaped word on any other
    /// modelled command whose positionals aren't text, an extra word
    /// past the judged places, and the named URL and repository flags
    /// are judged too, because the fake placeholder only covers the
    /// other host family. What remains is a target gh infers from a
    /// repository remote,
    /// where `GH_HOST` already makes gh refuse a remote that doesn't
    /// correspond to it, an extension's or shell alias's own arguments
    /// beyond `--repo`, the same for a gh built-in newer than the tree, and
    /// what isn't on the command line at all: an installed extension's or
    /// skill's recorded source, submodule remotes, an attestation
    /// `--tuf-url` or `oci://` image, ssh flags after a codespace's
    /// `--`, and a global git config the owner keeps. The git variables
    /// that could do the same work for one call don't reach the child
    /// at all. The guide's Limitations say so beside this comment.
    fn target_refusal(
        &self,
        args: &[String],
        c: &Classification,
        credential: Option<&[u8]>,
    ) -> Option<String> {
        let account = &self.paths.account;
        let judge = |what: &str, host: Option<String>| {
            host.and_then(|h| identity::other_host_refusal(what, &h, &self.github_host, account))
        };
        // Plain http refuses whatever host it names, the configured one
        // included: `repo clone http://github.com/o/r` ran before this,
        // and the credential helper would have been asked for a token to
        // send unencrypted. A scheme gh doesn't clone or read over
        // refuses beside it, since `file://` and `ext::` name a local
        // path or a program rather than a GitHub host. An `ssh://` or
        // `git://` target on the configured host still runs; one on
        // another host names that host, which an https-only reading
        // waved through.
        let transport = |what: &str, found: Option<String>, value: &str| -> Option<String> {
            match found.as_deref() {
                Some("http") => Some(format!(
                    "{what} uses plain http, and gh would send {account}'s stored token \
                     over it unencrypted; spell it with https, or drop the scheme and \
                     let gh choose the protocol"
                )),
                Some("https" | "ssh" | "git") | None if !value.contains("::") => None,
                _ => Some(format!(
                    "{what} names a transport gh-paced can't judge as a GitHub host, so it \
                     won't hand {account}'s credential to it; spell the target with https, \
                     ssh or git, or as a plain repository"
                )),
            }
        };
        let scheme = |what: &str, value: &str| -> Option<String> {
            // An unknown scheme with no authority comes first, since
            // the bare reading of `custom:tenant/o/r/pull/1` would
            // otherwise call `custom:tenant` a host and https its
            // scheme. `other.example.invalid:o/r` and a port keep their
            // colons, as `unknown_scheme_target` explains.
            // One separator behind the colon is a transport here too,
            // although a bare repository reads it as an empty port:
            // `custom:/tenant/o/r/pull/1` ran on a URL positional and
            // a shaped one while every repository route judged its
            // host. The configured host keeps that spelling, since
            // `github.com:/o/r/pull/1` names it plainly.
            let one_separator = value
                .split_once(':')
                .is_some_and(|(_, rest)| rest.starts_with(['/', '\\']))
                .then(|| identity::unknown_scheme_endpoint(value))
                .flatten()
                .filter(|scheme| !identity::same_hostname(scheme, &self.github_host));
            let found = identity::unknown_scheme_target(value)
                .or(one_separator)
                .or_else(|| identity::target_url_host(value).map(|(s, _)| s))
                .or_else(|| value.split_once("://").map(|(s, _)| s.to_ascii_lowercase()));
            transport(what, found, value)
        };
        // A target carrying a credential of its own refuses whatever
        // host it names, the configured one included. Judging only the
        // host ran a same-host clone, gist, checkout, extension and
        // api URL beside another real credential, and the guide
        // promises gh gets the proved one and no other.
        let held = |what: &str, value: &str| -> Option<String> {
            identity::target_credential(value, account).map(|held| {
                format!(
                    "{what} carries {held}, and gh-paced only runs a call with the stored \
                     login it proved for {account} on {}; drop the credential from the \
                     target and let the configured login answer",
                    self.github_host
                )
            })
        };
        // The narrower reading for a place that isn't a target: a
        // password or a named parameter counts, a bare user name
        // doesn't, because an email address has that shape too.
        let shaped_held = |what: &str, value: &str| -> Option<String> {
            identity::password_or_parameter_credential(value).map(|held| {
                format!(
                    "{what} carries {held}, and gh-paced only runs a call with the stored \
                     login it proved for {account} on {}; drop the credential and let the \
                     configured login answer",
                    self.github_host
                )
            })
        };
        // The reading for a place that names no target on a call
        // that does — a flag value, a clone's branch or
        // directory: a password, a named parameter or a spaced
        // item counts, a bare user name doesn't.
        let embedded = |what: &str, value: &str| -> Option<String> {
            identity::embedded_credential(value).map(|held| {
                format!(
                    "{what} carries {held}, and gh-paced only runs a call with the stored \
                     login it proved for {account} on {}; drop the credential and let the \
                     configured login answer",
                    self.github_host
                )
            })
        };
        let url = |what: &str, value: &str| -> Option<String> {
            held(what, value)
                .or_else(|| scheme(what, value))
                .or_else(|| judge(what, identity::target_url_host(value).map(|(_, host)| host)))
        };
        // A positional whose place doesn't say it's a target, judged
        // only when its shape says so plainly. An unknown scheme needs
        // a path or a dotted name beside it here, because a label
        // called `priority:high` isn't a transport. A password needs
        // nothing beside it at all: requiring a `?`, `#`, `;` or `%`
        // let a plainly shaped `user:secret@github.com/o` run on a
        // run, a release, browse, a project and a codespace alike,
        // after `--` included, while an email address or `foo@bar`
        // carries no password and still counts as a name.
        let shaped = |what: &str, value: &str| -> Option<String> {
            let found = identity::url_shaped_host(value);
            if found.is_none()
                && !((identity::unknown_scheme_target(value).is_some()
                    || (identity::unknown_scheme_endpoint(value).is_some()
                        && value
                            .split_once(':')
                            .is_some_and(|(_, rest)| rest.starts_with(['/', '\\']))))
                    && (value.contains(['/', '\\']) || value.contains('.')))
            {
                return shaped_held(what, value);
            }
            held(what, value)
                .or_else(|| scheme(what, value))
                .or_else(|| judge(what, found.map(|(_, host)| host)))
        };
        // Scheme and host from one parse. Taking the scheme from the
        // loose parser and the host from a stricter one let
        // `https:/tenant/o/r`, `https:///tenant/o/r` and
        // `//tenant/o/r` run, since each half thought the other had
        // judged it.
        let repository = |what: &str, value: &str| -> Option<String> {
            let target = identity::repository_target(value);
            let found = identity::unknown_scheme_target(value)
                .or_else(|| target.as_ref().and_then(|(s, _)| s.clone()))
                .or_else(|| identity::split_authority(value).and_then(|a| a.scheme))
                .or_else(|| {
                    value
                        .split_once(":://")
                        .map(|(s, _)| s.to_ascii_lowercase())
                })
                .or_else(|| value.split_once("://").map(|(s, _)| s.to_ascii_lowercase()));
            held(what, value)
                .or_else(|| transport(what, found, value))
                .or_else(|| judge(what, target.map(|(_, host)| host)))
        };
        // A local line answers for the target flags it names outright,
        // and for nothing else here. `$GH_REPO` and its positionals stay
        // unread, because a local call needs no login and gh doesn't
        // target one, while `alias list --hostname tenant.ghe.com` is
        // the same asymmetry as `search issues --hostname …`: a name the
        // tables know, on a command modelled as local today, which the
        // unknown-flag refusal would have caught under any other name.
        let local = c.class == Class::Local;
        if self.ambient_repo_unreadable && !local {
            return Some(format!(
                "`$GH_REPO` isn't UTF-8, so gh-paced can't tell which host gh would \
                 target with {account}'s credential; unset it or spell the repository \
                 in UTF-8. Local calls still run"
            ));
        }
        if let Some(repo) = self.ambient_repo.as_deref().filter(|_| !local) {
            if let Some(why) = repository("`$GH_REPO`", repo) {
                return Some(why);
            }
        }
        if let Some(request) = credential {
            match identity::credential_host(request, account) {
                Ok(host) => {
                    // Git asks for gist.github.com when it clones a gist,
                    // and that name belongs to the configured host.
                    let host = host.filter(|h| !identity::gist_host_of(h, &self.github_host));
                    if let Some(why) = judge("the git credential request", host) {
                        return Some(why);
                    }
                }
                Err(why) => return Some(why),
            }
        }
        // A local classification reports the end of the line as its rest,
        // so the command words are found outright there, as the auth pin
        // already does for a local token read.
        let rest = if local {
            &args[crate::classify::command_rest(args)..]
        } else {
            &args[c.rest_start.min(args.len())..]
        };
        // An opaque command's flags belong to another program, so
        // `--repo` is still a superset scan there: a repository naming
        // another host doesn't become safe because nobody modelled its
        // command. The api and auth lines left that scan, because their
        // exact parsers refuse an unknown `--repo` standing on the leaf
        // and know which words are body or template text; only the lead
        // values the walk itself skipped are judged there, so
        // `api -f --repo=tenant.ghe.com/o/r user` stays a field. Every
        // other modelled command is read the way pflag reads it, which
        // is what keeps a body, a title or a search query that merely
        // looks like `--repo=...` as text, and a query standing after
        // `--` as a query.
        let parsed = if c.opaque {
            for repo in flag_values(args, Some('R'), "--repo") {
                if let Some(why) = repository("`--repo`", repo) {
                    return Some(why);
                }
            }
            None
        } else if matches!(c.family.as_str(), "api" | "auth") {
            for repo in crate::classify::lead_repo_values(args) {
                if let Some(why) = repository("`--repo`", &repo) {
                    return Some(why);
                }
            }
            None
        } else {
            let parsed = guard::target_args(c, rest);
            for repo in crate::classify::lead_repo_values(args)
                .iter()
                .chain(&parsed.repo_flags)
            {
                if let Some(why) = repository("`--repo`", repo) {
                    return Some(why);
                }
            }
            Some(parsed)
        };
        if c.opaque {
            return None;
        }
        if c.family == "api" {
            let a = parse_api(rest);
            if let Some(flag) = &a.unknown {
                let shown = match flag.strip_prefix("--") {
                    Some(long) => format!(
                        "--{}",
                        guard::shown_flag(long.split('=').next().unwrap_or(""))
                    ),
                    None => flag.chars().take(2).collect(),
                };
                return Some(format!(
                    "gh api flag {shown} isn't one gh-paced knows, so it may take the endpoint or \
                     the hostname as its value and the target can't be proved; spell the call \
                     with gh's documented api flags"
                ));
            }
            // A value this parser consumed answers too, where
            // its meaning isn't text and no reader below judges
            // it. The exact api parser dropped a method, a cache
            // duration and a bundled token's attached template
            // on the floor, so `-https://e.com/a user:FAKE-…`
            // ran in the api seat alone while a clone, a gist
            // and a header refused the same text.
            for (what, value) in &a.judged {
                if let Some(why) = embedded(what, value) {
                    return Some(why);
                }
            }
            for header in &a.headers {
                if let Some(name) = identity::credential_header(header) {
                    return Some(format!(
                        "a `gh api` {name} header would win over the credential gh-paced \
                         proved for {account} on {}; the configured login is the only one \
                         this call may run as, so drop the header",
                        self.github_host
                    ));
                }
            }
            // Fields are the endpoint's query in another spelling,
            // and a credential-named one refuses whatever the method,
            // as `identity::api_field_credential` explains. Reading
            // only headers, endpoints and hostnames here let
            // `api -X GET user -f access_token=…` run the call the
            // endpoint spelling refuses.
            for (pair, typed) in a
                .raw_fields
                .iter()
                .map(|f| (f, false))
                .chain(a.typed_fields.iter().map(|f| (f, true)))
            {
                if let Some(what) = identity::api_field_credential(pair, typed) {
                    return Some(format!(
                        "a `gh api` field carries {what}, and gh-paced only runs a call with \
                         the stored login it proved for {account} on {}; drop the credential \
                         from the field and let the configured login answer. A call that means \
                         to send a token in a field has to happen by hand, since a credential standing \
                         where data stands refuses here",
                        self.github_host
                    ));
                }
            }
            // Every positional, as the classifier reads them: gh takes
            // one endpoint and presumably rejects a second, which nobody
            // here has confirmed, so `api "" https://tenant.ghe.com/…`
            // and a plain-http URL in second place answer as the same
            // line with the endpoint first does.
            for endpoint in &a.positionals {
                // Userinfo and a credential parameter alike, on a plain
                // endpoint as much as a full URL: `api
                // user?access_token=…` is another real credential
                // beside the proved one, whatever host answers it.
                if let Some(why) = held("the api endpoint", endpoint) {
                    return Some(why);
                }
                if identity::unknown_scheme_endpoint(endpoint).is_some() {
                    return Some(format!(
                        "the api URL uses another scheme, and gh would send {account}'s stored \
                         token over it; gh-paced accepts an https api URL or a plain \
                         endpoint path, nothing else"
                    ));
                }
                if let Some(scheme) = identity::split_authority(endpoint).and_then(|a| a.scheme) {
                    if scheme != "https" {
                        // Only a known scheme is named; an arbitrary one
                        // may itself be a credential somebody spelled there.
                        let shown =
                            if matches!(scheme.as_str(), "http" | "ssh" | "git" | "ftp" | "file") {
                                scheme.as_str()
                            } else {
                                "another scheme"
                            };
                        return Some(format!(
                            "the api URL uses {shown}, and gh would send {account}'s stored \
                             token over it; gh-paced accepts an https api URL or a plain \
                             endpoint path, nothing else"
                        ));
                    }
                }
            }
            for host in a.hostnames.iter().filter(|h| !h.trim().is_empty()) {
                if let Some(why) =
                    held("`--hostname`", host).or_else(|| judge("`--hostname`", Some(host.clone())))
                {
                    return Some(why);
                }
            }
            for endpoint in &a.positionals {
                if let Some(why) = judge("the api URL", identity::api_url_host(endpoint)) {
                    return Some(why);
                }
            }
            return None;
        }
        let parsed = parsed?;
        // A `--hostname` and a signer are judged wherever they stand on
        // a modelled command, not only on an attestation. The guard
        // captured them on every command already, so gating the
        // judgement on the family is all that let `search issues
        // --hostname tenant.ghe.com x` and `pr view --signer-repo
        // tenant.ghe.com/o/r` run. An empty hostname is absent and the
        // configured host runs, in any spelling; only the api and
        // attestation lines rewrite one, which `rewrite_hostname_flags`
        // explains.
        for (flag, value) in &parsed.named {
            let why = match *flag {
                "hostname" | "host" if value.trim().is_empty() => None,
                "hostname" | "host" => held(&format!("`--{flag}`"), value)
                    .or_else(|| judge(&format!("`--{flag}`"), Some(value.clone()))),
                // External by design, so their host isn't judged; a
                // credential standing in one still is, with the
                // target reading rather than the shaped one, since
                // the place already says a URL belongs here. The
                // shaped reading missed a token standing where the
                // user name belongs (`https://SYNTHSECRET@host/x`),
                // because no password colon stands before the `@`.
                "homepage" | "tuf-url" | "cert-oidc-issuer" => held(&format!("`--{flag}`"), value),
                // Their own reading, in `guard::cert_identity_credential`:
                // the target reading refused an email identity, and
                // the regex wasn't captured to judge at all, so a
                // password-bearing pattern ran one flag away. This
                // arm also has to exist for the regex in its own
                // right, because the default below is the signer
                // workflow and would have judged a pattern as one.
                "cert-identity" | "cert-identity-regex" => {
                    guard::cert_identity_credential(value, account, *flag == "cert-identity-regex")
                        .map(|held| {
                            format!(
                                "`--{flag}` carries {held}, and gh-paced only runs a call with \
                             the stored login it proved for {account} on {}; drop the \
                             credential and let the configured login answer",
                                self.github_host
                            )
                        })
                }
                "signer-repo" => repository("`--signer-repo`", value),
                // `[host/]owner/repo/.github/workflows/<file>@<ref>`:
                // the host is there only when `.github` stands fourth.
                // A schemeful or protocol-relative spelling goes
                // through the shared authority parser, so a
                // half-spelled one can't slip past the bare count, and
                // the bare count collapses empty parts and reads
                // backslashes the way every other bare target does.
                _ => {
                    let parts: Vec<&str> = value
                        .split(['/', '\\'])
                        .filter(|part| !part.is_empty())
                        .collect();
                    let host = identity::split_authority(value)
                        .map(|a| a.host)
                        .or_else(|| {
                            // The directory's case isn't the wrapper's to
                            // rely on: `.GITHUB/workflows/…` ran while the
                            // count wanted the exact spelling.
                            (parts.len() >= 6 && parts[3].eq_ignore_ascii_case(".github")).then(
                                || {
                                    identity::normalize_hostname(
                                        parts[0].rsplit_once('@').map_or(parts[0], |(_, h)| h),
                                    )
                                },
                            )
                        });
                    held("`--signer-workflow`", value)
                        .or_else(|| scheme("`--signer-workflow`", value))
                        .or_else(|| judge("`--signer-workflow`", host))
                }
            };
            if why.is_some() {
                return why;
            }
        }
        // A target gh takes as a positional, or as the value of a named URL
        // or repository flag. The placeholder can't cover these on its
        // own: one variable serves a whole host family and it holds the
        // real token, so a same-family URL receives the configured
        // credential before authentication fails, and "fails authentication"
        // skips the disclosure that precedes it. Body text still isn't
        // scanned, and neither are the other named text flags, so a search
        // query, a label name, project text or a Go template that happens
        // to hold a URL stays text in every spelling. Positionals are judged
        // by the place they stand in, below, because flags alone can't say
        // what a word means there either.
        let sub = c.sub.as_deref();
        let url_target = matches!(
            c.family.as_str(),
            "browse" | "pr" | "issue" | "discussion" | "gist" | "project" | "repo"
        ) || (c.family == "agent-task" && sub == Some("view"))
            || (c.family == "label" && sub == Some("clone"))
            || (c.family == "extension" && sub == Some("install"))
            || (c.family == "skill" && matches!(sub, Some("install" | "preview")));
        let repo_target = (c.family == "repo"
            && matches!(
                sub,
                Some(
                    "archive"
                        | "clone"
                        | "create"
                        | "delete"
                        | "edit"
                        | "fork"
                        | "set-default"
                        | "sync"
                        | "unarchive"
                        | "view"
                )
            ))
            || (c.family == "issue" && sub == Some("transfer"))
            || (c.family == "label" && sub == Some("clone"))
            || (c.family == "extension" && sub == Some("install"))
            || (c.family == "skill" && matches!(sub, Some("install" | "preview")));
        // An unknown flag on a modelled command refused in the
        // classifier, so nothing here guesses at the alignments one
        // could produce. Named targets stand above the no-target
        // return, and the sentence is finally true as written: an
        // unambiguous target flag is judged wherever it's named on a
        // modelled command, which is how `secret set --repos` reaches
        // judgement at all and why `pr view --url <tenant>` refuses
        // beside it. `--template` and `--source` are the two the guard
        // keeps command-scoped, since a Go template and a local path
        // share those names.
        for (flag, value) in &parsed.urls {
            // A relationship flag takes pflag's string slice, so each
            // CSV field is a reference of its own, quoted forms included.
            // A malformed list fails closed rather than guessing where
            // its references end.
            let pieces = if guard::is_slice_flag(flag) {
                match guard::parse_string_slice(value) {
                    Ok(pieces) => pieces,
                    Err(()) => {
                        return Some(format!(
                            "`--{flag}` isn't a comma-separated list gh-paced can read \
                             the way gh does, so it can't tell which hosts its references \
                             name; spell the list as plain or properly quoted CSV"
                        ));
                    }
                }
            } else {
                vec![value.clone()]
            };
            for piece in &pieces {
                // Both readings, because the flag's name already says
                // it's a reference: a bare `--parent tenant.ghe.com/o/r#1`
                // and `--url intranet/o/r` have no target path for the
                // URL reading to find, while an ordinary `o/r#1` names
                // no host in either.
                if let Some(why) = url(&format!("`--{flag}`"), piece)
                    .or_else(|| repository(&format!("`--{flag}`"), piece))
                {
                    return Some(why);
                }
            }
        }
        for (flag, repo) in &parsed.repos {
            let pieces = if guard::is_slice_flag(flag) {
                match guard::parse_string_slice(repo) {
                    Ok(pieces) => pieces,
                    Err(()) => {
                        return Some(format!(
                            "`--{flag}` isn't a comma-separated list gh-paced can read \
                             the way gh does, so it can't tell which hosts its repositories \
                             name; spell the list as plain or properly quoted CSV"
                        ));
                    }
                }
            } else {
                vec![repo.clone()]
            };
            for piece in &pieces {
                if let Some(why) = repository(&format!("`--{flag}`"), piece) {
                    return Some(why);
                }
            }
        }
        // A config line takes its key (and a set's value) and nothing
        // else. The classifier judges the first key, so `config get ""
        // oauth_token` and `config get editor oauth_token` reached gh
        // on the unconfirmed hope that gh rejects the extra word —
        // and the word in second place is exactly the one that prints
        // the active login's token. The line is read exactly here,
        // because the guard's tables don't name `--host` and would
        // leave its value standing as a positional; an unknown flag
        // already refused in the classifier.
        if matches!(c.command.as_str(), "config get" | "config set") {
            let mut words: Vec<&str> = Vec::new();
            let mut i = 0;
            let mut flags_end = false;
            while i < rest.len() {
                let t = rest[i].as_str();
                i += 1;
                if !flags_end && t == "--" {
                    flags_end = true;
                } else if !flags_end && (t == "--host" || t == "-h") {
                    i += usize::from(i < rest.len());
                } else if !flags_end
                    && (t.starts_with("--host=")
                        || t.starts_with("--help")
                        || (t.starts_with("-h") && t.len() > 2))
                {
                } else {
                    words.push(t);
                }
            }
            let allowed = if c.command == "config get" { 1 } else { 2 };
            if words.len() > allowed {
                return Some(format!(
                    "`gh {}` takes {} and no other arguments, so gh-paced won't guess \
                     which word gh would read as the key; an extra word there is how an \
                     identity key stands behind a harmless one",
                    c.command,
                    if allowed == 1 {
                        "one key"
                    } else {
                        "a key and a value"
                    }
                ));
            }
        }
        if local {
            return None;
        }
        // What stands after `--` on a clone is git's, and several of
        // its flags undo everything above. The guard reads them the
        // way git reads them, and the rest (`--depth=1` and its kin)
        // run as they stand, since they were never gh positionals.
        if let Some(why) = guard::gitflag_refusal(&parsed.gitflags) {
            return Some(format!(
                "{why}, so it won't hand {account}'s credential to a clone that carries \
                 one; clone without it and set the config afterwards"
            ));
        }
        // An allowed flag's value answers too. A URL-bearing value is
        // a target however the flag is spelled — a reference or an
        // origin naming another host, an unknown transport, a plain
        // http one — while a branch, a filter, a date or a local path
        // answers only for a password or a named credential, which is
        // what catches `--server-option=token=…` without touching
        // `--filter=blob:none` or `--branch -cfoo`.
        for (flag, value) in guard::gitflag_values(&parsed.gitflags) {
            let what = format!("the git clone flag `{flag}` after `--`");
            let why = if identity::url_bearing(&value) {
                repository(&what, &value)
            } else {
                embedded(&what, &value)
            };
            if why.is_some() {
                return why;
            }
        }
        // Positionals that really are text, a value, a path, an
        // external address or another program's arguments stay unread:
        // a search query in every family that takes one, an autolink's
        // tracker template, a variable's value, a gist's files and a
        // repository path (a file can stand under a URL-shaped path),
        // an attestation's `oci://` image (a named limit), and what a
        // codespace hands its child. An artifact create's issue is a
        // target all the same, so only its files and links are exempt
        // below. Everything else modelled
        // answers for a plainly URL- or host-shaped positional below,
        // because a run, a release, a workflow, a codespace and their
        // kin taking a URL tomorrow is the same future-gh bargain the
        // unknown-flag refusal exists for.
        if c.family == "search"
            || matches!(
                c.command.as_str(),
                "skill search"
                    | "extension search"
                    | "repo autolink create"
                    | "gist create"
                    | "repo read-file"
                    | "repo read-dir"
                    | "ssh-key add"
                    | "gpg-key add"
                    | "variable set"
                    | "attestation verify"
                    | "codespace ssh"
                    | "codespace cp"
            )
        {
            return None;
        }
        if !(url_target || repo_target) {
            for arg in &parsed.positionals {
                if let Some(why) = shaped("a positional URL", arg) {
                    return Some(why);
                }
            }
            return None;
        }
        // By position, from gh 2.104's usages. Guessing from shape
        // failed in both directions at once: a plain three-part
        // value had to look like a host before it counted, so
        // `repo view intranet/o/r` ran on a single-label Enterprise
        // host while `skill preview o/r packages/agent-skills/x@v1`
        // refused, because a skill path with a version in it has a
        // dot where a host would. A clone's directory and a gist's
        // fared no better. The place a word stands in says what it
        // is, so the repository position takes a host of any shape.
        // A command whose positional is a number, a path, an owner or
        // a filename has no target in its ordinary places, so only a
        // plainly URL- or host-shaped word answers there, as it does
        // on a command outside these families altogether. An
        // autolink's template is an
        // external tracker's address by design and an artifact
        // create's later words are files or links, a local skill
        // directory is a path, and the commands that take several
        // issues or artifacts take a URL in every position, the
        // artifact view and edit included, whose second word is a
        // number and so can't be a URL anyone meant. A gist name
        // maps back to the host beside it, which is how gh's own
        // documented `https://gist.github.com/OWNER/ID` runs on
        // github.com while a tenant's gist name still refuses.
        #[derive(Clone, Copy)]
        enum Pos {
            Url,
            Repo,
            Gist,
        }
        let no_target = matches!(
            c.command.as_str(),
            "browse"
                | "discussion create"
                | "discussion list"
                | "gist create"
                | "gist list"
                | "issue create"
                | "issue list"
                | "issue status"
                | "pr create"
                | "pr list"
                | "pr status"
                | "repo autolink create"
                | "repo gitignore list"
                | "repo gitignore view"
                | "repo license list"
                | "repo license view"
                | "repo list"
                | "repo read-dir"
                | "repo read-file"
                | "repo rename"
        ) || c.family == "project"
            || c.command.starts_with("repo autolink")
            || c.command.starts_with("repo deploy-key");
        let judged: Vec<(usize, Pos)> = if no_target {
            Vec::new()
        } else {
            match c.command.as_str() {
                "issue transfer" => vec![(0, Pos::Url), (1, Pos::Repo)],
                "issue artifact create" => vec![(0, Pos::Url)],
                "issue edit"
                | "issue artifact download"
                | "issue artifact delete"
                | "issue artifact view"
                | "issue artifact edit" => (0..parsed.positionals.len())
                    .map(|n| (n, Pos::Url))
                    .collect(),
                "skill install" if parsed.from_local => Vec::new(),
                _ if c.family == "gist" => vec![(0, Pos::Gist)],
                _ if repo_target => vec![(0, Pos::Repo)],
                _ => vec![(0, Pos::Url)],
            }
        };
        // A value the parser consumed answers too, where this
        // command has a target to judge at all. The broad arity
        // table lets a shorthand take its token on a command
        // that doesn't give it that meaning, which the priced
        // scan and the record need, and nothing then judged
        // what it took: `-b.com user:FAKE-…` and `-localhost
        // user:FAKE-…` ran in a clone and a gist while every
        // other seat refused the same text, and a real upstream
        // name or filename carrying a spaced item ran beside
        // them. Text keeps its exemption by meaning, a long
        // name wherever it stands and a shorthand only where
        // this command gives it the text, so an edit's body, a
        // view's template and a label name don't become targets
        // for standing on a command that has one. A command
        // with no judged place keeps the shaped reading its
        // positionals get, flags included.
        if !judged.is_empty() {
            for (flag, value) in &parsed.values {
                if let Some(why) = embedded(&format!("the value of `{flag}`"), value) {
                    return Some(why);
                }
            }
        }
        let check = |arg: &str, kind: Pos| -> Option<String> {
            match kind {
                Pos::Url => url("a positional URL", arg),
                Pos::Repo => repository("a positional repository", arg),
                Pos::Gist => held("a positional gist URL", arg)
                    .or_else(|| scheme("a positional gist URL", arg))
                    .or_else(|| {
                        let host = identity::target_url_host(arg)
                            .map(|(_, host)| host)
                            .or_else(|| {
                                arg.contains('@')
                                    .then(|| identity::repository_host(arg))
                                    .flatten()
                            })
                            .filter(|h| !identity::gist_host_of(h, &self.github_host));
                        judge("a positional gist URL", host)
                    }),
            }
        };
        // Both readings, for a word whose place isn't known. A gist
        // keeps its mapping in both, so the documented gist URL
        // doesn't become another host for standing second.
        let both = |arg: &str| -> Option<String> {
            if c.family == "gist" {
                check(arg, Pos::Gist).or_else(|| {
                    judge(
                        "a positional repository",
                        identity::repository_host(arg)
                            .filter(|h| !identity::gist_host_of(h, &self.github_host)),
                    )
                })
            } else {
                url("a positional URL", arg).or_else(|| repository("a positional repository", arg))
            }
        };
        // An empty positional uncounts the places, and a bare `-` on a
        // command with a target does exactly the same work. Alias
        // resolution runs before the lead refusal, so `"" pv <tenant
        // URL>` expanded to `pr view "" <tenant URL>` and ran, and `pr
        // view - <tenant URL>`, an alias expansion ending in `-`, and
        // `repo clone - <tenant>` all ran while every empty spelling
        // refused, although the argument for the empty case covers the
        // dash word for word. Real gh likely rejects the extra
        // argument, which nobody here has confirmed, and neither line
        // is one anyone meant. So every positional then answers in
        // both readings, since which place a word would have stood in
        // is exactly what's no longer known, a clone's directory and a
        // skill path included. The dash only uncounts where a target
        // stands, because `gist create -` is stdin and a path command
        // keeps its ordinary places; a search query isn't in this code
        // at all and stays text.
        let uncounted = parsed.positionals.iter().any(|p| p.trim().is_empty())
            || (!judged.is_empty() && parsed.positionals.iter().any(|p| p == "-"));
        if uncounted {
            for arg in parsed
                .positionals
                .iter()
                .filter(|p| !p.trim().is_empty() && p.as_str() != "-")
            {
                if let Some(why) = both(arg) {
                    return Some(why);
                }
            }
            return None;
        }
        if judged.is_empty() {
            // A local skill directory is a path, however dotted.
            if c.command == "skill install" && parsed.from_local {
                return None;
            }
            for arg in &parsed.positionals {
                if let Some(why) = shaped("a positional URL", arg) {
                    return Some(why);
                }
            }
            return None;
        }
        for (at, kind) in &judged {
            if let Some(arg) = parsed.positionals.get(*at) {
                if let Some(why) = check(arg, *kind) {
                    return Some(why);
                }
            }
        }
        // A non-empty extra word is the same bargain in a weaker form:
        // `pr view 1 <tenant URL>` and its issue, repository and gist
        // equivalents reached the fake, although a second api endpoint
        // and an artifact's later words already answer for themselves
        // precisely because nobody confirmed gh rejects an extra
        // argument. So a word past the judged places answers in both
        // readings too. A clone's directory, a gist's directory or new
        // name and a skill path keep their exemptions, since those
        // places really are a path or a name; a third word behind one
        // of them doesn't.
        let exempt: &[usize] = match c.command.as_str() {
            "repo clone" | "gist clone" | "gist rename" | "skill install" | "skill preview" => &[1],
            _ => &[],
        };
        for (at, arg) in parsed.positionals.iter().enumerate() {
            if judged.iter().any(|(seen, _)| *seen == at)
                || (c.command == "issue artifact create" && at >= 1)
            {
                continue;
            }
            if exempt.contains(&at) {
                // A path or a name isn't a host, and it still
                // answers for a credential standing in it, the
                // way the branch beside a clone does.
                if let Some(why) = embedded("a positional path or name", arg) {
                    return Some(why);
                }
                continue;
            }
            if let Some(why) = both(arg) {
                return Some(why);
            }
        }
        None
    }

    /// Prove the configured account locally and keep its stored token for
    /// the child. The error is the refusal text beside its exit status.
    ///
    /// This runs before admission on purpose. Admission may refresh
    /// `GET /rate_limit`, so an identity read placed after it would already
    /// have made an API call as whoever the ambient environment named. The
    /// read itself can't contact GitHub: `--no-refresh` stops gh refreshing
    /// an expired token, the update notifiers are off, and every ambient
    /// token variable is removed, so `--user` can only answer from the
    /// credential store. Nothing here asks GitHub who the caller is.
    fn prove_identity(&mut self) -> Result<(), ProveError> {
        let account = self.paths.account.clone();
        let host = self.github_host.clone();
        let args = vec![
            "auth".to_string(),
            "token".to_string(),
            "--no-refresh".to_string(),
            "--hostname".to_string(),
            host.clone(),
            "--user".to_string(),
            account.clone(),
        ];
        // The proof is the call's own work, not a wait: admission
        // admits a credential call that waited for nothing however
        // long its own work took, the gh run itself isn't bounded by
        // GH_PACED_GIT_MAX_WAIT either, and a bound of 0 is documented
        // to still run. Capping this read by what's left of the wait
        // bound needed a floor to keep that true, and the floor was
        // both an overshoot and too short for a hot machine. The
        // capture deadline itself is absolute, grace included.
        let timeout = identity::IDENTITY_TIMEOUT_SECS;
        let real_gh = self.real_gh.clone();
        let captured = self
            .runner
            .capture(
                Invocation {
                    program: &real_gh,
                    args: &args,
                    stdin: None,
                    env: identity::identity_env(&account, &host, None)
                        .into_iter()
                        .chain([
                            ("GH_NO_UPDATE_NOTIFIER".to_string(), "1".to_string()),
                            (
                                "GH_NO_EXTENSION_UPDATE_NOTIFIER".to_string(),
                                "1".to_string(),
                            ),
                            ("DO_NOT_TRACK".to_string(), "1".to_string()),
                        ])
                        .collect(),
                    env_remove: self.child_env_remove(),
                    deadline_secs: None,
                    keep_fds: Vec::new(),
                    scan_stdout: false,
                    on_pushback: None,
                    hook_wait_secs: 0.0,
                    drain: None,
                },
                timeout,
            )
            .map_err(|e| ProveError::Refuse(EXIT_NO_GH, e))?;
        let missing = |why: String| {
            ProveError::Refuse(
                EXIT_CONFIG,
                format!(
                    "no usable stored login for {account} on {host} ({why}); repair that \
                     login with the real gh directly. gh-paced won't fall back to the active \
                     account or an ambient token, and it didn't ask GitHub who either one is"
                ),
            )
        };
        if let Some(sig) = captured.interrupted {
            return Err(ProveError::Signal(sig));
        }
        if captured.timed_out {
            return Err(missing(
                "gh's credential store didn't answer in time".to_string(),
            ));
        }
        if captured.exit != Exit::Code(0) {
            // gh's own words stay out of the message: they can name other
            // logins, and the wrapper doesn't need them to refuse.
            return Err(missing("gh has no stored token for it".to_string()));
        }
        self.identity_token = Some(
            identity::parse_stored_token(&captured.stdout, captured.stdout_cut).map_err(missing)?,
        );
        Ok(())
    }

    fn internal_error(&mut self, what: &str, e: &str) -> Outcome {
        self.banner(
            "ERROR",
            &[
                format!("{what}: {e}"),
                format!("refusing to run gh without its pacing state (exit {EXIT_INTERNAL})"),
            ],
        );
        Outcome::Exit(EXIT_INTERNAL)
    }

    /// Run one gh command line (without the program name).
    pub fn run(&mut self, args: &[String]) -> Outcome {
        let outcome = self.run_inner(args);
        self.flush();
        outcome
    }

    fn run_inner(&mut self, args: &[String]) -> Outcome {
        // A GIT_CREDENTIAL call's wait bound counts from here, before anything waits for the
        // state lock: refusing an alias below is audited under that lock too. Only a line
        // naming the command is classified this early, so an ordinary endpoint isn't read
        // once here purely to learn that it isn't a credential call.
        if is_git_credential(args, &self.cfg) {
            self.credential_started = Some(self.clock.monotonic());
        }
        // Resolve gh's own aliases first, and hand gh the expanded command line, so the command
        // classified, snapshotted and guarded below is the one gh runs, provided gh's
        // configuration is not rewritten before gh reads it again (outside the threat model).
        // A configuration gh-paced cannot read refuses every command here (exit 78).
        let (mut args, via, expanded) = match self.gh_aliases.resolve(args) {
            Resolution::NotAlias => (args.to_vec(), None, None),
            Resolution::Expanded { argv, chain } => {
                // The expansion is shown the way the audit record shows
                // a line, since a caller's secret can stand in it: a
                // refused `config set oauth_token SECRET` reached the
                // banner in full while the record kept `<arg>`.
                let c = classify(&argv, &self.cfg);
                let note = format!(
                    "gh alias `{}` -> `{}`",
                    identity::strip_credentials(&chain.join("` -> `")),
                    guard::redacted_line(&c, &argv).join(" ")
                );
                // The reading that showed the expansion is the
                // pre-snapshot reading below, since nothing has
                // touched the arguments between the two.
                (argv, Some(note), Some(c))
            }
            Resolution::Shell { argv, chain } => {
                let note = format!(
                    "gh shell alias `{}`, which gh runs with `sh -c`",
                    identity::strip_credentials(&chain.join("` -> `"))
                );
                (argv, Some(note), None)
            }
            Resolution::Refused { reason, config } => {
                let code = if config { EXIT_CONFIG } else { EXIT_USAGE };
                let c = classify(args, &self.cfg);
                let shown = guard::redacted_line(&c, args);
                self.banner(
                    "REFUSED",
                    &[
                        reason.clone(),
                        format!("not running `{}` (exit {code})", shown.join(" ")),
                    ],
                );
                let mut r = self.record("refuse", &c, &audit::summarize(&shown));
                r.rc = Some(code);
                r.detail = format!("gh alias: {reason}");
                if let Err(e) = self.audit_locked(&r) {
                    return self.internal_error("cannot record refusal", &e);
                }
                return Outcome::Exit(code);
            }
        };
        self.alias_note = via.clone();
        let annotate = |mut c: Classification| {
            if let Some(v) = &via {
                c.reason = format!("{} ({v})", c.reason);
            }
            c
        };
        let c0 = annotate(expanded.unwrap_or_else(|| classify(&args, &self.cfg)));
        // `auth status` and `auth token` name the configured host and
        // account before anything else reads the line, local or not, so
        // neither can probe or print a login nobody configured.
        if let Err(why) = self.pin_auth(&mut args, &c0) {
            // The same redaction every later summary gets. A local token
            // read reports the end of the line as its rest, so the command
            // words are found outright here.
            let summary = audit::summarize(&guard::redacted_line(&c0, &args));
            return Outcome::Exit(self.refuse_before_gh(&c0, &summary, &why, EXIT_USAGE));
        }
        self.rewrite_hostname_flags(&mut args, &c0);
        let args = args.as_slice();
        if c0.class == Class::Local {
            // A credential store or erase is local, but git still
            // sends its request on stdin, password included in the
            // ordinary case. Leaving stdin inherited let both of them
            // carry another host's password to gh unread, while `get`
            // was judged whole; the operation doesn't change what a
            // clean request is, so these read, judge and replay it
            // byte for byte too.
            let credential_stdin = if matches!(
                c0.command.as_str(),
                "auth git-credential store" | "auth git-credential erase"
            ) {
                match (self.stdin_reader)(64 * 1024 + 1, None) {
                    Ok(buf) if buf.len() <= 64 * 1024 => Some(buf),
                    Ok(_) => {
                        let summary = audit::summarize(&guard::redacted_line(&c0, args));
                        let why = "the git credential request is implausibly long";
                        return Outcome::Exit(
                            self.refuse_before_gh(&c0, &summary, why, EXIT_USAGE),
                        );
                    }
                    Err(e) => {
                        let summary = audit::summarize(&guard::redacted_line(&c0, args));
                        let why = format!("cannot read the git credential request: {e}");
                        return Outcome::Exit(
                            self.refuse_before_gh(&c0, &summary, &why, EXIT_USAGE),
                        );
                    }
                }
            } else {
                None
            };
            // The target flags a local line names outright, before it
            // runs: `--hostname` on `alias list` is the same known name
            // as on a search, and only `$GH_REPO` and the positionals
            // stay unread there.
            if let Some(why) = self.target_refusal(args, &c0, credential_stdin.as_deref()) {
                let summary = audit::summarize(&guard::redacted_line(&c0, args));
                return Outcome::Exit(self.refuse_before_gh(&c0, &summary, &why, EXIT_USAGE));
            }
            return self.spawn(args, credential_stdin, &c0, Vec::new()).0;
        }
        let split = c0.rest_start.min(args.len());
        // One redactor for the whole line: this summary used to copy the
        // prefix verbatim on its own, beside the same mistake in the
        // guard, so fixing one site wouldn't have closed the record.
        let summary = audit::summarize(&guard::redacted_line(&c0, args));
        // A line the classifier already refuses needs no identity, no file
        // copies and no stdin: judging it here keeps a usage error a usage
        // error, whatever the credential store or a body file would say.
        if let Some(refusal) = c0.refusal.clone() {
            for w in c0.warnings.clone() {
                self.loud("WARNING", &w);
            }
            return Outcome::Exit(self.refuse_before_gh(&c0, &summary, &refusal, EXIT_USAGE));
        }
        self.credential_started = if c0.class == Class::GitCredential {
            self.credential_started
                .or_else(|| Some(self.clock.monotonic()))
        } else {
            None
        };
        // Git names the host it wants a credential for on stdin, so the
        // request is read, judged and replayed byte for byte — inside
        // what's left of the call's wait bound, terminal included, because
        // an unbounded read hangs the helper past that bound and a skipped
        // one lets gh answer a same-family host from the environment.
        let credential_stdin = if c0.class == Class::GitCredential {
            let within = self.credential_left().map(|left| left.max(0.0));
            match (self.stdin_reader)(64 * 1024 + 1, within) {
                Ok(buf) if buf.len() <= 64 * 1024 => Some(buf),
                Ok(_) => {
                    let why = "the git credential request is implausibly long";
                    return Outcome::Exit(self.refuse_before_gh(&c0, &summary, why, EXIT_USAGE));
                }
                Err(e) => {
                    let why = format!("cannot read the git credential request: {e}");
                    return Outcome::Exit(self.refuse_before_gh(&c0, &summary, &why, EXIT_USAGE));
                }
            }
        } else {
            None
        };
        if let Some(why) = self.target_refusal(args, &c0, credential_stdin.as_deref()) {
            return Outcome::Exit(self.refuse_before_gh(&c0, &summary, &why, EXIT_USAGE));
        }
        // The identity, locally, before admission: admission itself may call
        // `GET /rate_limit`, and that call has to run as the configured
        // account too. No budget has been charged yet, so a refusal here
        // costs the account nothing.
        match self.prove_identity() {
            Ok(()) => {}
            Err(ProveError::Signal(sig)) => return Outcome::Signal(sig),
            Err(ProveError::Refuse(code, why)) => {
                return Outcome::Exit(self.refuse_before_gh(&c0, &summary, &why, code));
            }
        }
        // Remove snapshot directories whose invocation has ended (see `snapshot::sweep`).
        snapshot::sweep(&self.paths.dir);
        // Copy every file the command sends, and inspect and send only the copies.
        let (snapshot, args) = match self.take_snapshot(&c0, args, split, &summary) {
            Ok(x) => x,
            Err(code) => return Outcome::Exit(code),
        };
        let args = args.as_slice();
        let c = annotate(classify(args, &self.cfg));
        if c.class == Class::Local {
            return self.spawn(args, None, &c, Vec::new()).0;
        }
        // The command gh will run decides: a GIT_CREDENTIAL call reached through an alias starts
        // its bound here, and any other call has none.
        self.credential_started = if c.class == Class::GitCredential {
            self.credential_started
                .or_else(|| Some(self.clock.monotonic()))
        } else {
            None
        };
        let rest = &args[c.rest_start.min(args.len())..];
        for w in c.warnings.clone() {
            self.loud("WARNING", &w);
        }
        if let Some(refusal) = c.refusal.clone() {
            self.banner(
                "REFUSED",
                &[
                    refusal.clone(),
                    format!("not running `{}` (exit {EXIT_USAGE})", c.command),
                ],
            );
            let mut r = self.record("refuse", &c, &summary);
            r.rc = Some(EXIT_USAGE);
            r.detail = refusal;
            if let Err(e) = self.audit_locked(&r) {
                return self.internal_error("cannot record refusal", &e);
            }
            return Outcome::Exit(EXIT_USAGE);
        }
        let api_stdin = match self.api_input(&c, rest, &summary) {
            Ok(s) => s,
            Err(code) => return Outcome::Exit(code),
        };
        let stdin = match self.content_guard(&c, rest, &summary, api_stdin) {
            Ok(s) => s.or(credential_stdin),
            Err(code) => return Outcome::Exit(code),
        };
        // The allow is recorded only once nothing else can refuse
        // the call. Auditing it before the body check left an
        // `admin-allow` record for a call a credential in its input
        // then stopped, which reads in the log as an admin call that
        // ran.
        if let Some(allowed) = c.admin_allow.clone() {
            let fields = if allowed.fields.is_empty() {
                "-".to_string()
            } else {
                allowed.fields.join(",")
            };
            let notice = format!(
                "{} {} fields={} via `{}`",
                allowed.method, allowed.path, fields, allowed.entry
            );
            self.loud("ADMIN-ALLOW", &notice);
            let mut r = self.record("admin-allow", &c, &summary);
            r.detail = format!(
                "{} {} fields={} entry={}",
                allowed.method, allowed.path, fields, allowed.entry
            );
            if let Err(e) = self.audit_locked(&r) {
                return self.internal_error("cannot record admin-allow", &e);
            }
            self.flush();
        }
        let admitted = match self.admit(&c, &summary) {
            Ok(a) => a,
            Err(outcome) => return outcome,
        };
        let keep_fds: Vec<RawFd> = admitted
            .lease
            .as_ref()
            .map(Lease::fd)
            .into_iter()
            .chain(snapshot.lock_fd())
            .collect();
        let (outcome, scanner, ran) = self.spawn(args, stdin, &c, keep_fds);
        if scanner.verdict(&self.cfg).is_some() {
            // The cooldown GitHub asked for must reach the state file: its bookkeeping waits
            // for the lock the whole GH_PACED_LOCK_WAIT, not what is left of a GIT_CREDENTIAL
            // call's bound. gh has run, so git is not told to quit either way.
            self.credential_started = None;
        }
        if let Err(e) = self.finish(&c, &summary, ran, &scanner, admitted) {
            self.loud("ERROR", &format!("bookkeeping after gh exited failed: {e}"));
        }
        if self.unknown_403_backoff(&c, ran, &scanner) {
            // Only this call waits, outside the lock, after saying why (#592).
            self.flush();
            if let Some(sig) = self.back_off(self.backoff_secs(&c)) {
                return Outcome::Signal(sig);
            }
        }
        if ran.is_some_and(|r| r.deadline_hit) {
            return Outcome::Exit(EXIT_REFUSED);
        }
        outcome
    }

    /// Copy the files `c0` sends (see [`snapshot`]) and return the argument list naming the
    /// copies. Nothing is created when the command sends no file.
    fn take_snapshot(
        &mut self,
        c0: &Classification,
        args: &[String],
        split: usize,
        summary: &str,
    ) -> Result<(snapshot::Snapshot, Vec<String>), i32> {
        let rest0 = &args[split..];
        let files = guard::file_sources(c0, rest0);
        if files.is_empty() {
            return Ok((snapshot::Snapshot::default(), args.to_vec()));
        }
        let taken = state::ensure_dir(&self.paths.dir)
            .and_then(|()| snapshot::take(&self.paths.dir, &self.nonce, &files, rest0));
        match taken {
            Ok((snap, new_rest)) => {
                let mut out = args[..split].to_vec();
                out.extend(new_rest);
                Ok((snap, out))
            }
            Err(e) => {
                let reason = format!("cannot copy a file the command sends for inspection: {e}");
                self.refuse_content(c0, summary, &reason);
                Err(EXIT_CONTENT)
            }
        }
    }

    fn audit_locked(&mut self, r: &Record) -> Result<(), String> {
        let _guard = self.lock()?;
        self.write_audit(r);
        Ok(())
    }

    fn spawn(
        &mut self,
        args: &[String],
        stdin: Option<Vec<u8>>,
        c: &Classification,
        keep_fds: Vec<RawFd>,
    ) -> (Outcome, Scanner, Option<Ran>) {
        // Every warning before gh's own output, and never from under the lock.
        self.flush();
        // One response (no --paginate): only the header block on its first stdout line is read.
        let mut scanner = if c.api.as_ref().is_some_and(|a| a.include && !a.paginate) {
            Scanner::single_response()
        } else {
            Scanner::new()
        };
        let local = c.class == Class::Local;
        let mut env = if local {
            // The settled identity with no token, as gh-team exports
            // it: an ambient account or host (or an unnormalised
            // spelling of one) mustn't aim a direct local call
            // somewhere the wrapper didn't settle on.
            identity::identity_env(&self.paths.account, &self.github_host, None)
        } else {
            self.child_env()
        };
        if c.class == Class::Write && !self.cfg.allow_large_body {
            env.extend(self.editor_guard_env.iter().cloned());
            env.push((
                crate::editor::PRIOR_BYTES_VAR.to_string(),
                self.body_bytes_used.to_string(),
            ));
        }
        let real_gh = self.real_gh.clone();
        // Recording a cooldown GitHub asked for is never cut short, for any class: it may wait
        // the whole GH_PACED_LOCK_WAIT, as finish() does when gh's output showed pushback.
        let hook_wait = self.cfg.lock_wait_secs;
        let on_pushback = if local {
            None
        } else {
            let (paths, cfg, command) = (self.paths.clone(), self.cfg.clone(), c.command.clone());
            Some(PushbackHook(Arc::new(move |s: &Scanner| {
                if let Some(pb) = s.verdict(&cfg) {
                    // Errors surface later: finish() records the same cooldown and reports them.
                    let _ = publish_cooldown(&paths, hook_wait, RealClock.now(), &pb, &command);
                }
            })))
        };
        // The drainer records pushback in what it delivers against this call's command; a
        // LOCAL call records none, as here.
        let drain = self.self_exe.clone().map(|program| DrainCommand {
            program,
            args: vec![
                DRAIN_FLAG.to_string(),
                self.paths.account.clone(),
                if local {
                    String::new()
                } else {
                    c.command.clone()
                },
            ],
            env: identity::identity_env(&self.paths.account, &self.github_host, None),
        });
        let inv = Invocation {
            program: &real_gh,
            args,
            stdin,
            env,
            // A local call drops every ambient token too, so a direct
            // call means what a gh-team one does; the stored login the
            // pins name is then the only thing that may answer.
            env_remove: self.child_env_remove(),
            deadline_secs: if local { None } else { c.deadline_secs },
            keep_fds,
            scan_stdout: !local && c.api.as_ref().is_some_and(|a| a.include),
            on_pushback,
            hook_wait_secs: hook_wait,
            drain,
        };
        // Taken as started unless the runner says gh's program never ran.
        self.gh_started = true;
        match self.runner.run(inv, &mut scanner) {
            Ok(ran) => {
                if ran.cut_off {
                    self.loud(
                        "WARNING",
                        "a process gh started was still holding gh's output when gh-paced \
                         stopped reading it, and no drainer could take it over: anything it \
                         wrote afterwards was lost",
                    );
                }
                if ran.late_signal.is_some() {
                    // The caller asked gh-paced to stop while gh's output was still being
                    // delivered, so stderr may be a stalled consumer. Every later message
                    // (warnings, the PUSHBACK banner, the exit line) gets a bounded write,
                    // however gh itself ended.
                    self.stderr_deadline =
                        Some(Instant::now() + Duration::from_secs_f64(LATE_SIGNAL_STDERR_SECS));
                }
                let outcome = match (ran.exit, ran.late_signal) {
                    (Exit::Signal(s), _) => Outcome::Signal(s),
                    (Exit::Code(n), Some(sig)) => {
                        self.loud(
                            "WARNING",
                            &format!(
                                "gh exited {n}; signal {sig} arrived while its output was still \
                                 being delivered, so the rest of that output was dropped"
                            ),
                        );
                        Outcome::Signal(sig)
                    }
                    (Exit::Code(n), None) => Outcome::Exit(n),
                };
                (outcome, scanner, Some(ran))
            }
            Err(e) => {
                self.gh_started = e.started;
                self.loud("ERROR", &e.message);
                (Outcome::Exit(EXIT_NO_GH), scanner, None)
            }
        }
    }

    /// Print and audit a content-guard refusal.
    fn refuse_content(&mut self, c: &Classification, summary: &str, reason: &str) {
        self.banner(
            "REFUSED",
            &[
                format!("content guard: {reason}"),
                format!("not running `{}` (exit {EXIT_CONTENT})", c.command),
                "GitHub text is for short human notes. Keep evidence on the host and post a pointer \
                 (path + sha256, a tracked file, or a commit)."
                    .to_string(),
            ],
        );
        let mut r = self.record("refuse", c, summary);
        r.rc = Some(EXIT_CONTENT);
        r.detail = format!("content guard: {reason}");
        if self.audit_locked(&r).is_err() {
            self.loud("WARNING", "audit log not written for the content refusal");
        }
    }

    /// Judge every body a `gh api` call sends from a file or stdin,
    /// and answer the stdin bytes when one stood there so the content
    /// guard and gh get the same copy. A `--input` body is the whole
    /// request and a typed `@file` or `@-` field is one value in it,
    /// so each meets its own reading in [`identity`]; reading only
    /// `--input` let `-F data=@file` carrying `{"token":"…"}` run the
    /// call the inline spelling refuses, because the key was benign
    /// and nobody opened the file. The file reading happens on the
    /// snapshot, so the bytes judged are the bytes gh sends, and one
    /// stdin read serves `--input -` and `@-` together. A body past
    /// the classifier's inspection bound can't be proved clean and
    /// refuses, which is the price of a large binary upload through
    /// either spelling; an ordinary request body is nowhere near it.
    fn api_input(
        &mut self,
        c: &Classification,
        rest: &[String],
        summary: &str,
    ) -> Result<Option<Vec<u8>>, i32> {
        if c.family != "api" {
            return Ok(None);
        }
        // Every `--input` and every typed file field, not the last
        // one pflag would keep: which copy gh sends is its habit, and
        // a first file carrying a token shouldn't escape because a
        // clean one followed it.
        let a = parse_api(rest);
        let mut sources: Vec<(Option<String>, String)> = a
            .all_inputs()
            .into_iter()
            .map(|input| (None, input.clone()))
            .collect();
        for pair in &a.typed_fields {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            if let Some(path) = value.strip_prefix('@') {
                if !path.is_empty() {
                    // `@-` is stdin, in the spelling the loop below
                    // already reads. The key travels with the file,
                    // because a query file that doesn't open like a
                    // document still holds one.
                    sources.push((Some(key.to_string()), path.to_string()));
                }
            }
        }
        let limit = usize::try_from(crate::classify::MAX_INSPECT_BYTES).unwrap_or(usize::MAX);
        let mut stdin: Option<Vec<u8>> = None;
        for (field, input) in &sources {
            let what = if field.is_some() {
                "a `gh api` field file"
            } else {
                "a `gh api --input` body"
            };
            let bytes = if input == "-" {
                match &stdin {
                    Some(bytes) => bytes.clone(),
                    None => {
                        self.flush();
                        let bytes = (self.stdin_reader)(limit + 1, None).map_err(|e| {
                            self.refuse_before_gh(
                                c,
                                summary,
                                &format!("cannot read {what}: {e}"),
                                EXIT_USAGE,
                            )
                        })?;
                        stdin = Some(bytes.clone());
                        bytes
                    }
                }
            } else {
                use std::io::Read as _;
                let mut bytes = Vec::new();
                let read = std::fs::File::open(input)
                    .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes));
                if let Err(e) = read {
                    return Err(self.refuse_before_gh(
                        c,
                        summary,
                        &format!(
                            "cannot read {what} {}: {e}",
                            identity::strip_credentials(input)
                        ),
                        EXIT_USAGE,
                    ));
                }
                bytes
            };
            if bytes.len() > limit {
                return Err(self.refuse_before_gh(
                    c,
                    summary,
                    &format!(
                        "{what} is too large to inspect for a credential of its own, so \
                         gh-paced won't send it beside the login it proved"
                    ),
                    EXIT_USAGE,
                ));
            }
            let found = if let Some(key) = field {
                identity::api_field_file_credential_for(key, &bytes)
            } else {
                identity::api_input_credential(&bytes)
            };
            if let Some(found) = found {
                let why = format!(
                    "{what} carries {found}, and gh-paced only runs a call with the stored \
                     login it proved for {} on {}; drop the credential from the body and let \
                     the configured login answer. A call that means to send a token as data \
                     in a body has to happen by hand, since a credential standing where data \
                     stands refuses here",
                    self.paths.account, self.github_host
                );
                return Err(self.refuse_before_gh(c, summary, &why, EXIT_USAGE));
            }
        }
        Ok(stdin)
    }

    fn content_guard(
        &mut self,
        c: &Classification,
        rest: &[String],
        summary: &str,
        prebuffered: Option<Vec<u8>>,
    ) -> Result<Option<Vec<u8>>, i32> {
        if c.class != Class::Write {
            return Ok(prebuffered);
        }
        if self.cfg.allow_large_body {
            self.loud(
                "WARNING",
                &format!(
                    "GH_PACED_ALLOW_LARGE_BODY=1: content guard skipped for `{}`",
                    c.command
                ),
            );
            return Ok(prebuffered);
        }
        if let Some(why) = guard::uninspectable(c, rest, self.stdin_is_tty) {
            let reason = format!(
                "{why}, after this guard would have run, so the body cannot be inspected; \
                 pass it with --body or --body-file instead"
            );
            self.refuse_content(c, summary, &reason);
            return Err(EXIT_CONTENT);
        }
        let sources = guard::body_sources(c, rest, self.stdin_is_tty);
        let mut stdin_buf = prebuffered;
        if stdin_buf.is_none() && sources.iter().any(guard::BodySource::is_stdin) {
            self.flush();
            match (self.stdin_reader)(self.cfg.max_body_bytes + 1, None) {
                Ok(buf) => stdin_buf = Some(buf),
                Err(e) => {
                    self.loud(
                        "REFUSED",
                        &format!("cannot read stdin for the content guard: {e}"),
                    );
                    return Err(EXIT_CONTENT);
                }
            }
        }
        match guard::evaluate(&sources, &self.cfg, stdin_buf.as_deref()) {
            Verdict::Refuse(reason) => {
                self.refuse_content(c, summary, &reason);
                return Err(EXIT_CONTENT);
            }
            Verdict::Allow { bytes } => self.body_bytes_used = bytes as u64,
        }
        Ok(stdin_buf)
    }

    /// Decide, under the lock, whether this pass refreshes the account-wide snapshot. A refresh
    /// is due when the snapshot is missing, older than `rate_limit_refresh_secs`, or
    /// `rate_limit_refresh_calls` paced calls old; it is never attempted during a cooldown, more
    /// often than `rate_limit_min_refresh_secs`, or while another live process holds the claim.
    /// When the READ budget has no token for it, the call waits for one (subject to
    /// `GH_PACED_MAX_WAIT`) instead of running without the feedback: after a pushback the
    /// snapshot is discarded, and WRITE or SEARCH calls must not resume unchecked just because
    /// READ is busy. Claiming charges that READ token at once.
    fn refresh_step(&mut self, c: &Classification, st: &mut State, now: f64) -> RefreshStep {
        if !paced_api(c.class) || c.api.as_ref().is_some_and(|a| a.endpoint == "rate_limit") {
            return RefreshStep::Skip;
        }
        if st.cooldown.as_ref().is_some_and(|cd| cd.until > now) {
            return RefreshStep::Skip;
        }
        let age = st.rate_limit.as_ref().map(|s| now - s.fetched_at);
        let due = age.is_none_or(|a| a >= self.cfg.rate_limit_refresh_secs)
            || st.calls_since_refresh >= self.cfg.rate_limit_refresh_calls;
        if !due {
            return RefreshStep::Skip;
        }
        if st.refresh_claim.is_some() {
            return if st.rate_limit.is_none() {
                RefreshStep::WaitForOther
            } else {
                RefreshStep::Skip
            };
        }
        if now - st.last_refresh_attempt < self.cfg.rate_limit_min_refresh_secs {
            return RefreshStep::Skip;
        }
        let base = self.cfg.read;
        let limits = match st
            .rate_limit
            .as_ref()
            .and_then(|s| s.pressure(Class::Read, now))
        {
            Some(p) if p.fraction <= self.cfg.halve_below_fraction => halved(base),
            _ => base,
        };
        let bucket = st
            .buckets
            .entry(Class::Read.name().to_string())
            .or_insert_with(|| Bucket::full(base, now));
        bucket.refresh(limits, now);
        let wait = bucket
            .bucket_wait(limits, 1)
            .max(bucket.hour_wait(limits, 1, now));
        if wait > 0.0 {
            return RefreshStep::WaitForRead(wait);
        }
        bucket.charge(1, now);
        st.refresh_claim = Some(self.holder(Class::Read, now, None));
        st.last_refresh_attempt = now;
        RefreshStep::Run
    }

    /// Run the claimed refresh (outside the lock), then record its result under the lock.
    fn run_refresh(&mut self) -> Result<(), RefreshError> {
        self.flush();
        let args = vec!["api".to_string(), "rate_limit".to_string()];
        let real_gh = self.real_gh.clone();
        let result = self.runner.capture(
            Invocation {
                program: &real_gh,
                args: &args,
                stdin: None,
                env: self.child_env(),
                env_remove: self.child_env_remove(),
                deadline_secs: None,
                keep_fds: Vec::new(),
                scan_stdout: false,
                on_pushback: None,
                hook_wait_secs: 0.0,
                drain: None,
            },
            self.cfg.rate_limit_timeout_secs,
        );
        let interrupted = result.as_ref().ok().and_then(|c| c.interrupted);
        let (_guard, mut st, now, _) = self.open_state().map_err(RefreshError::Internal)?;
        if st
            .refresh_claim
            .as_ref()
            .is_some_and(|h| h.nonce == self.nonce)
        {
            st.refresh_claim = None;
        }
        let rc_class = Classification {
            class: Class::Read,
            cost: 1,
            family: "api".into(),
            sub: None,
            command: "api GET rate_limit".into(),
            reason: "rate-limit refresh".into(),
            warnings: Vec::new(),
            refusal: None,
            api: None,
            rest_start: 1,
            deadline_secs: None,
            opaque: false,
            admin_allow: None,
        };
        let mut r = self.record("refresh", &rc_class, "api rate_limit");
        match result {
            Ok(cap) => {
                let mut sc = Scanner::new();
                sc.feed(&cap.stderr);
                if cap.stderr_cut {
                    // A Retry-After running up to the cut may have had more digits.
                    sc.stderr_cut_off();
                }
                let cut: Vec<&str> = [(cap.stdout_cut, "stdout"), (cap.stderr_cut, "stderr")]
                    .into_iter()
                    .filter_map(|(cut, name)| cut.then_some(name))
                    .collect();
                let cut_note = (!cut.is_empty()).then(|| {
                    format!(
                        "gh's {} ran past the {MAX_CAPTURE_BYTES} bytes gh-paced reads and was \
                         cut off there",
                        cut.join(" and ")
                    )
                });
                if let Some(note) = &cut_note {
                    self.loud("WARNING", &format!("rate-limit refresh: {note}"));
                }
                if let Some(sig) = cap.interrupted {
                    r.detail = format!("interrupted by signal {sig}");
                } else if let Some(pb) = sc.verdict(&self.cfg) {
                    self.apply_pushback(&mut st, &pb, "api GET rate_limit (gh-paced refresh)", now);
                    r.detail = format!("pushback: {}", pushback_detail(&pb));
                } else if cap.exit == Exit::Code(0) && !cap.timed_out {
                    match ratelimit::parse(&cap.stdout, now) {
                        Ok(snap) => {
                            if let Some(p) = snap.pressure(Class::Read, now) {
                                r.detail = format!(
                                    "{} {}/{} left ({:.0}%)",
                                    p.resource,
                                    p.remaining,
                                    p.limit,
                                    p.fraction * 100.0
                                );
                            }
                            st.rate_limit = Some(snap);
                            st.calls_since_refresh = 0;
                        }
                        Err(e) => {
                            r.detail = format!("unparseable: {e}");
                            self.loud(
                                "WARNING",
                                &format!("rate-limit refresh output unusable ({e}); pacing on local budgets only"),
                            );
                        }
                    }
                } else {
                    let why = if cap.timed_out {
                        format!(
                            "timed out after {} s",
                            fmt_num(self.cfg.rate_limit_timeout_secs)
                        )
                    } else {
                        format!("exit {:?}", cap.exit)
                    };
                    r.detail = format!("failed: {why}");
                    self.loud(
                        "WARNING",
                        &format!("rate-limit refresh failed ({why}); pacing on local budgets only"),
                    );
                }
                if let Some(note) = cut_note {
                    r.detail = if r.detail.is_empty() {
                        note
                    } else {
                        format!("{}; {note}", r.detail)
                    };
                }
            }
            Err(e) => {
                r.detail = format!("failed: {e}");
                self.loud(
                    "WARNING",
                    &format!(
                        "rate-limit refresh could not start ({e}); pacing on local budgets only"
                    ),
                );
            }
        }
        self.write_audit(&r);
        state::save(&self.paths, &st).map_err(RefreshError::Internal)?;
        // The claim is cleared and saved above, but an interrupt isn't
        // a failed refresh to pave over with local budgets: the caller
        // asked to stop, and the paced call must never start.
        match interrupted {
            Some(sig) => Err(RefreshError::Signal(sig)),
            None => Ok(()),
        }
    }

    /// Whether this call waits [`Config::unknown_403_backoff_secs`] before it returns: gh ran
    /// and got an HTTP 403 that was neither a rate limit nor a permission denial. A
    /// GIT_CREDENTIAL call never waits (git may hold its caller's locks), and neither does a
    /// call its caller has already asked to stop.
    /// How long an unknown 403 holds `c`: `unknown_403_backoff_secs`, but never longer than the
    /// caller agreed to wait (`GH_PACED_MAX_WAIT`).
    fn backoff_secs(&self, c: &Classification) -> f64 {
        self.cfg
            .unknown_403_backoff_secs
            .min(self.cfg.max_wait(c.class).0)
            .max(0.0)
    }

    /// Sleep `secs` in short steps, stopping early when the caller sends a signal (INT, TERM,
    /// HUP, QUIT): gh has exited, so there is nobody to forward it to, and gh-paced dies by it.
    fn back_off(&mut self, secs: f64) -> Option<i32> {
        let end = self.clock.monotonic() + secs;
        loop {
            if let Some(sig) = self.runner.signal_after_run() {
                return Some(sig);
            }
            let left = end - self.clock.monotonic();
            if left <= 0.0 {
                return None;
            }
            self.clock.sleep(left.min(0.1));
        }
    }

    fn unknown_403_backoff(&self, c: &Classification, ran: Option<Ran>, scanner: &Scanner) -> bool {
        may_back_off(c, ran) && scanner.forbidden(&self.cfg) == Some(Forbidden::Unknown)
    }

    /// Report an HTTP 403 that started no cooldown (see [`Scanner::forbidden`]) and audit it as
    /// a `forbidden` event. Other calls on the host are unaffected either way.
    fn report_forbidden(
        &mut self,
        kind: Forbidden,
        c: &Classification,
        summary: &str,
        ran: Option<Ran>,
    ) {
        let (detail, lines) = match kind {
            Forbidden::Permission(phrase) => (
                format!("permission denied (HTTP 403, \"{phrase}\"); no cooldown"),
                vec![
                    format!(
                        "GitHub refused `{}` because this account may not make that request \
                         (HTTP 403, \"{phrase}\"): a permission denial, not a rate limit",
                        c.command
                    ),
                    "no cooldown was started; other gh calls on this host are not affected"
                        .to_string(),
                    "Do not retry it: it fails until the account gets the access it needs \
                     (admin rights, a token scope, or an app permission). Tell your coordinator \
                     if the task needs it."
                        .to_string(),
                ],
            ),
            Forbidden::Unknown => {
                let wait = if may_back_off(c, ran) {
                    format!(
                        "this call alone waits {} s before returning, so a retry loop cannot \
                         hammer GitHub",
                        self.backoff_secs(c)
                    )
                } else {
                    "this call returns at once".to_string()
                };
                (
                    "HTTP 403 with no rate-limit signal and no recognised reason; no cooldown"
                        .to_string(),
                    vec![
                        format!(
                            "GitHub refused `{}` with HTTP 403, with no rate-limit signal and \
                             no reason gh-paced recognises",
                            c.command
                        ),
                        format!("no host-wide cooldown was started; {wait}"),
                        "Do not retry it in a loop. If it keeps happening, stop and tell your \
                         coordinator."
                            .to_string(),
                    ],
                )
            }
        };
        self.banner("FORBIDDEN", &lines);
        let mut r = self.record("forbidden", c, summary);
        r.detail = detail;
        self.write_audit(&r);
    }

    fn apply_pushback(&mut self, st: &mut State, pb: &Pushback, command: &str, now: f64) {
        let until = pb.until(now);
        let extended = match &st.cooldown {
            Some(cd) if cd.until >= until => false,
            _ => {
                st.cooldown = Some(Cooldown {
                    until,
                    set_at: now,
                    reason: pb.reason.clone(),
                    command: command.to_string(),
                });
                true
            }
        };
        st.rate_limit = None;
        if extended {
            if let Some(cd) = &st.cooldown {
                if let Err(e) = state::save_cooldown(&self.paths, cd) {
                    self.loud(
                        "WARNING",
                        &format!("cooldown record not written (the state file still has it): {e}"),
                    );
                }
            }
        }
        let effective = st.cooldown.as_ref().map(|c| c.until).unwrap_or(until);
        let pause =
            if has_no_end(effective) {
                format!(
                "every paced gh call for this account on this host is refused from now on: the \
                 cooldown has no end time. It ends only when a person removes {} and the \
                 `cooldown` entry of {}, after checking with GitHub",
                self.paths.cooldown().display(),
                self.paths.state().display()
            )
            } else {
                format!(
                "every paced gh call for this account on this host is paused for {} s, until {}{}",
                (effective - now).ceil() as i64,
                self.when(effective),
                if extended { "" } else { " (an existing longer cooldown stays)" }
            )
            };
        self.banner(
            "PUSHBACK",
            &[
                format!("GitHub refused or throttled `{command}`: {}", pb.reason),
                pause,
                "STOP making GitHub calls and tell your coordinator. Do not retry in a loop. \
                 Never switch accounts to continue."
                    .to_string(),
            ],
        );
    }

    /// Wait until the call fits every budget, then charge it. A WRITE also takes the in-flight
    /// slot and its lease. Each pass takes the lock, reads the clock, refreshes the account
    /// snapshot first when that is due, and either admits or sleeps for the longest wait.
    fn admit(&mut self, c: &Classification, summary: &str) -> Result<Admitted, Outcome> {
        let class = c.class;
        let base = self.cfg.limits(class);
        let (max_wait, max_wait_var) = self.cfg.max_wait(class);
        // A GIT_CREDENTIAL call's stay is measured on the monotonic clock, so that setting the
        // system time back cannot lengthen it; budgets and cooldowns keep using wall time.
        let started = self
            .credential_started
            .unwrap_or_else(|| self.clock.monotonic());
        let mut waited = 0.0;
        // Whether any pass found the state lock held by another process and waited for it.
        let mut lock_waited = false;
        // Whether any pass decided to sleep for a budget (even if, for a GIT_CREDENTIAL call,
        // its bound passed before the sleep began, so that it did not sleep).
        let mut throttled = false;
        let mut halve_noted = false;
        loop {
            let (guard, mut st, now, contended) = match self.open_state() {
                Ok(x) => x,
                Err(e) => {
                    self.internal_error("cannot open pacing state", &e);
                    return Err(Outcome::Exit(EXIT_INTERNAL));
                }
            };
            lock_waited |= contended;
            let stayed = self.clock.monotonic() - started;
            let mut waits: Vec<Wait> = Vec::new();
            match self.refresh_step(c, &mut st, now) {
                RefreshStep::Run => {
                    let saved = state::save(&self.paths, &st);
                    drop(guard);
                    match saved {
                        Err(e) => {
                            self.internal_error("cannot refresh the rate-limit snapshot", &e);
                            return Err(Outcome::Exit(EXIT_INTERNAL));
                        }
                        Ok(()) => match self.run_refresh() {
                            Ok(()) => {}
                            Err(RefreshError::Signal(sig)) => {
                                return Err(Outcome::Signal(sig));
                            }
                            Err(RefreshError::Internal(e)) => {
                                self.internal_error("cannot refresh the rate-limit snapshot", &e);
                                return Err(Outcome::Exit(EXIT_INTERNAL));
                            }
                        },
                    }
                    continue;
                }
                RefreshStep::WaitForOther => waits.push(Wait {
                    secs: REFRESH_POLL_SECS,
                    kind: WaitKind::Refresh,
                    text: "another gh-paced process is fetching the account-wide rate-limit \
                           snapshot and there is none yet"
                        .to_string(),
                }),
                RefreshStep::WaitForRead(secs) => waits.push(Wait {
                    secs,
                    kind: WaitKind::RefreshBudget,
                    text: "the account-wide rate-limit snapshot is due and the read budget has \
                           no token for the request that fetches it; calls do not run without \
                           current account feedback"
                        .to_string(),
                }),
                RefreshStep::Skip => {}
            }
            let pressure = if paced_api(class) {
                st.rate_limit.as_ref().and_then(|s| s.pressure(class, now))
            } else {
                None
            };
            let halve = pressure
                .as_ref()
                .is_some_and(|p| p.fraction <= self.cfg.halve_below_fraction);
            let limits = if halve { halved(base) } else { base };
            if halve && !halve_noted {
                if let Some(p) = &pressure {
                    let text = format!(
                        "account-wide {} budget at {:.0}% ({}/{} left until {}); local {} rates halved to {} and {}/hour",
                        p.resource,
                        p.fraction * 100.0,
                        p.remaining,
                        p.limit,
                        self.when(p.reset),
                        class.name(),
                        describe_rate(limits),
                        limits.per_hour
                    );
                    self.loud("WARNING", &text);
                }
                halve_noted = true;
            }
            // One gh call makes all the requests its cost stands for back to back (pages of a
            // list, --paginate), and gh-paced cannot space out requests inside one gh call. A
            // cost above the burst would therefore exceed the burst however long the call
            // waited, so it is refused. A watch is the exception: its requests are spread over
            // its poll interval, it is admitted on a full bucket, and the rest of its cost is
            // charged as debt that later calls repay.
            if c.deadline_secs.is_none() && f64::from(c.cost) > limits.burst + crate::budget::EPS {
                if let Err(e) = state::save(&self.paths, &st) {
                    drop(guard);
                    self.internal_error("cannot save pacing state", &e);
                    return Err(Outcome::Exit(EXIT_INTERNAL));
                }
                let text = format!(
                    "`{}` costs {} {} tokens, more than the {} burst of {}{}: one gh call makes \
                     those requests back to back, and gh-paced cannot space them out",
                    c.command,
                    c.cost,
                    class.name(),
                    class.name(),
                    fmt_num(limits.burst),
                    if halve {
                        " (halved because the account-wide budget is low)"
                    } else {
                        ""
                    }
                );
                self.banner(
                    "REFUSED",
                    &[
                        text.clone(),
                        format!(
                            "lower --limit, drop --paginate, split the work into smaller calls, \
                             or raise the {} burst in the config file",
                            class.name()
                        ),
                        format!("not running `{}` (exit {EXIT_REFUSED})", c.command),
                    ],
                );
                let mut r = self.record("refuse", c, summary);
                r.rc = Some(EXIT_REFUSED);
                r.waited_secs = waited;
                r.detail = text;
                self.write_audit(&r);
                return Err(Outcome::Exit(EXIT_REFUSED));
            }
            if let Some(cd) = &st.cooldown {
                if cd.until > now {
                    let text = if cd.command == RECOVERY_COMMAND {
                        format!("pause after state recovery: {}", cd.reason)
                    } else {
                        format!(
                            "cooldown after GitHub pushback ({}) on `{}`",
                            cd.reason, cd.command
                        )
                    };
                    waits.push(Wait {
                        secs: cd.until - now,
                        kind: WaitKind::Cooldown,
                        text,
                    });
                }
            }
            if let Some(p) = &pressure {
                if p.fraction <= self.cfg.block_below_fraction {
                    waits.push(Wait {
                        secs: (p.reset - now).max(1.0),
                        kind: WaitKind::Block,
                        text: format!(
                            "account-wide {} budget at {:.0}% ({}/{} left), at or below the {:.0}% floor; blocking until it resets",
                            p.resource,
                            p.fraction * 100.0,
                            p.remaining,
                            p.limit,
                            self.cfg.block_below_fraction * 100.0
                        ),
                    });
                }
            }
            if class == Class::Write {
                let others: Vec<u32> = st
                    .in_flight
                    .iter()
                    .filter(|h| h.class == Class::Write && !self.is_ancestor(h))
                    .map(|h| h.pid)
                    .collect();
                if u32::try_from(others.len()).unwrap_or(u32::MAX) >= self.cfg.write_max_in_flight {
                    let pids: Vec<String> = others.iter().map(u32::to_string).collect();
                    waits.push(Wait {
                        secs: IN_FLIGHT_POLL_SECS,
                        kind: WaitKind::InFlight,
                        text: format!(
                            "{} write(s) already in flight on this host (pid {}), limit {}",
                            others.len(),
                            pids.join(", "),
                            self.cfg.write_max_in_flight
                        ),
                    });
                }
            }
            let bucket = st
                .buckets
                .entry(class.name().to_string())
                .or_insert_with(|| Bucket::full(base, now));
            bucket.refresh(limits, now);
            let bw = bucket.bucket_wait(limits, c.cost);
            if bw > 0.0 {
                waits.push(Wait {
                    secs: bw,
                    kind: WaitKind::Bucket,
                    text: format!(
                        "{} budget {} (burst {}) per host reached",
                        class.name(),
                        describe_rate(limits),
                        fmt_num(limits.burst)
                    ),
                });
            }
            let hw = bucket.hour_wait(limits, c.cost, now);
            if hw > 0.0 {
                let blocked = bucket.blocked_wait(now);
                let text = if hw.is_finite() && blocked > 0.0 && blocked + 1e-6 >= hw {
                    format!(
                        "{} budget blocked until {} after state recovery (the lost history may \
                         have held a full hour of calls)",
                        class.name(),
                        self.when(now + blocked)
                    )
                } else {
                    format!(
                        "{} budget {}/hour per host reached ({} used in the last hour)",
                        class.name(),
                        limits.per_hour,
                        bucket.hour_used()
                    )
                };
                waits.push(Wait {
                    secs: hw,
                    kind: WaitKind::Hour,
                    text,
                });
            }
            let worst = waits
                .iter()
                .max_by(|a, b| a.secs.total_cmp(&b.secs))
                .cloned();
            let Some(w) = worst else {
                if class == Class::GitCredential && (throttled || lock_waited) && stayed > max_wait
                {
                    // It became admissible only after the bound had passed: a late wake-up, a
                    // bound that passed before a sleep began, or the state lock taken just at
                    // or after the bound. A call that has waited for nothing is admitted
                    // however long its own work took, so a bound of 0 still runs a call whose
                    // token is there and whose lock is free.
                    if let Err(e) = state::save(&self.paths, &st) {
                        drop(guard);
                        self.internal_error("cannot save pacing state", &e);
                        return Err(Outcome::Exit(EXIT_INTERNAL));
                    }
                    let text = format!(
                        "`{}` became admissible {} s after it started, beyond {max_wait_var}={} s",
                        c.command,
                        fmt_num(stayed),
                        fmt_num(max_wait)
                    );
                    self.banner(
                        "REFUSED",
                        &[
                            text.clone(),
                            format!("not running `{}` (exit {EXIT_REFUSED})", c.command),
                        ],
                    );
                    let mut r = self.record("refuse", c, summary);
                    r.rc = Some(EXIT_REFUSED);
                    r.waited_secs = waited;
                    r.detail = text;
                    self.write_audit(&r);
                    return Err(Outcome::Exit(EXIT_REFUSED));
                }
                let lease = if class == Class::Write {
                    match state::create_lease(&self.paths, &self.nonce) {
                        Ok(l) => Some(l),
                        Err(e) => {
                            drop(guard);
                            self.internal_error("cannot take the write lease", &e);
                            return Err(Outcome::Exit(EXIT_INTERNAL));
                        }
                    }
                } else {
                    None
                };
                bucket.charge(c.cost, now);
                if let Some(l) = &lease {
                    let h = self.holder(class, now, Some(l.name.clone()));
                    st.in_flight.push(h);
                }
                if class != Class::GitCredential {
                    st.calls_since_refresh = st.calls_since_refresh.saturating_add(1);
                }
                if let Err(e) = state::save(&self.paths, &st) {
                    if let Some(l) = lease {
                        state::remove_lease(&self.paths, &l.name);
                    }
                    drop(guard);
                    self.internal_error("cannot save pacing state", &e);
                    return Err(Outcome::Exit(EXIT_INTERNAL));
                }
                let mut r = self.record("admit", c, summary);
                r.waited_secs = waited;
                self.write_audit(&r);
                return Ok(Admitted { waited, lease });
            };
            if let Err(e) = state::save(&self.paths, &st) {
                drop(guard);
                self.internal_error("cannot save pacing state", &e);
                return Err(Outcome::Exit(EXIT_INTERNAL));
            }
            if class == Class::GitCredential {
                // A GIT_CREDENTIAL call never waits out a cooldown, however little of it is
                // left: git runs the helper inside a fetch or push that may hold its caller's
                // locks for as long as the helper sleeps.
                if let Some(cd) = waits.iter().find(|x| x.kind == WaitKind::Cooldown) {
                    let cd = cd.clone();
                    return Err(Outcome::Exit(
                        self.refuse_credential_in_cooldown(c, summary, &cd, now, waited),
                    ));
                }
            }
            if !w.secs.is_finite() {
                let text = format!(
                    "`{}` costs {} {} tokens, more than the whole hourly cap of {}{}; it can never be admitted",
                    c.command,
                    c.cost,
                    class.name(),
                    limits.per_hour,
                    if halve {
                        " (halved because the account-wide budget is low)"
                    } else {
                        ""
                    }
                );
                self.banner(
                    "REFUSED",
                    &[
                        text.clone(),
                        "lower --limit, drop --paginate, or split the work into smaller calls"
                            .to_string(),
                        format!("not running `{}` (exit {EXIT_REFUSED})", c.command),
                    ],
                );
                let mut r = self.record("refuse", c, summary);
                r.rc = Some(EXIT_REFUSED);
                r.waited_secs = waited;
                r.detail = text;
                self.write_audit(&r);
                return Err(Outcome::Exit(EXIT_REFUSED));
            }
            // A GIT_CREDENTIAL call also counts time spent waiting for the state lock, so the
            // helper's whole stay stays near its short bound.
            let spent = if class == Class::GitCredential {
                waited.max(stayed)
            } else {
                waited
            };
            if spent + w.secs > max_wait {
                let until = now + w.secs;
                let wait_text = if w.kind.polled() {
                    format!("waited {} s for it", waited.ceil() as i64)
                } else {
                    format!(
                        "the next slot is in {} s (at {})",
                        w.secs.ceil() as i64,
                        self.when(until)
                    )
                };
                let limit = if !w.kind.polled() && has_no_end(until) {
                    format!(
                        "the cooldown has no end time: every paced call is refused until a \
                         person removes {} and the `cooldown` entry of {}",
                        self.paths.cooldown().display(),
                        self.paths.state().display()
                    )
                } else {
                    format!("{wait_text}, beyond {max_wait_var}={} s", fmt_num(max_wait))
                };
                self.banner(
                    "REFUSED",
                    &[
                        w.text.clone(),
                        limit,
                        format!("not running `{}` (exit {EXIT_REFUSED})", c.command),
                    ],
                );
                let mut r = self.record("refuse", c, summary);
                r.rc = Some(EXIT_REFUSED);
                r.waited_secs = waited;
                r.detail = w.text.clone();
                self.write_audit(&r);
                return Err(Outcome::Exit(EXIT_REFUSED));
            }
            let text = if w.kind.polled() {
                format!(
                    "{}; waiting (re-checking every {} s, waited {} s so far)",
                    w.text,
                    fmt_num(w.secs),
                    waited.ceil() as i64
                )
            } else {
                format!(
                    "{}; sleeping {} s (next slot {})",
                    w.text,
                    w.secs.ceil() as i64,
                    self.when(now + w.secs)
                )
            };
            self.loud("WARNING", &text);
            let mut r = self.record("throttle", c, summary);
            r.waited_secs = waited;
            r.detail = w.text.clone();
            self.write_audit(&r);
            drop(guard);
            self.flush();
            throttled = true;
            if class == Class::GitCredential {
                // The sleep ends at a deadline on the clock the bound is measured on: `w.secs`
                // from this reading, taken after the state, the audit record and stderr were
                // written, and never past the bound. A deadline rather than a duration, so that
                // neither a stall or suspend after this reading nor a suspend during the sleep
                // moves the wake-up later. A call whose bound has passed does not sleep, and the
                // next pass refuses it.
                let from = self.clock.monotonic();
                let until = (from + w.secs).min(started + max_wait);
                if let Err(e) = self.clock.sleep_until_monotonic(until) {
                    self.banner(
                        "ERROR",
                        &[
                            format!("cannot wait on the clock {max_wait_var} is measured on: {e}"),
                            format!("not running `{}` (exit {EXIT_INTERNAL})", c.command),
                        ],
                    );
                    return Err(Outcome::Exit(EXIT_INTERNAL));
                }
                waited += (until - from).max(0.0);
            } else {
                self.clock.sleep(w.secs);
                waited += w.secs;
            }
        }
    }

    /// Refuse a GIT_CREDENTIAL call at once because the account is in a cooldown (or the pause
    /// after state recovery), with one loud line naming the cause and the seconds left, and
    /// record the refusal. Returns the exit status.
    fn refuse_credential_in_cooldown(
        &mut self,
        c: &Classification,
        summary: &str,
        cd: &Wait,
        now: f64,
        waited: f64,
    ) -> i32 {
        let until = now + cd.secs;
        let left = if has_no_end(until) {
            format!(
                "the cooldown has no end time: every paced call is refused until a person \
                 removes {} and the `cooldown` entry of {}",
                self.paths.cooldown().display(),
                self.paths.state().display()
            )
        } else {
            format!(
                "{} s left (ends {})",
                cd.secs.ceil() as i64,
                self.when(until)
            )
        };
        let text = format!(
            "{}; {left}; a git credential helper never waits out a cooldown, so git fails now \
             instead of holding its caller's locks; not running `{}` (exit {EXIT_REFUSED})",
            cd.text, c.command
        );
        self.loud("REFUSED", &text);
        let mut r = self.record("refuse", c, summary);
        r.rc = Some(EXIT_REFUSED);
        r.waited_secs = waited;
        r.detail = cd.text.clone();
        self.write_audit(&r);
        EXIT_REFUSED
    }

    fn finish(
        &mut self,
        c: &Classification,
        summary: &str,
        ran: Option<Ran>,
        scanner: &Scanner,
        admitted: Admitted,
    ) -> Result<(), String> {
        let (_guard, mut st, now, _) = self.open_state()?;
        let nonce = self.nonce.clone();
        // Close this process's copy of the lease first, then ask whether anyone else still holds
        // it. gh has exited, but a process it started (a backgrounded helper, an alias's shell)
        // may still hold the inherited descriptor and still be writing: its slot stays taken,
        // with the holder entry and lease file kept, until it lets go and a later call reaps it.
        let mut retained = false;
        if let Some(lease) = admitted.lease {
            let name = lease.name.clone();
            drop(lease);
            if state::lease_held(&self.paths.dir, &name) {
                retained = true;
                self.loud(
                    "WARNING",
                    &format!(
                        "gh exited but a process it started still holds this write's slot \
                         (lease {name} is locked); other writes on this host wait until that \
                         process exits"
                    ),
                );
            } else {
                state::remove_lease(&self.paths, &name);
            }
        }
        if !retained {
            st.in_flight.retain(|h| h.nonce != nonce);
        }
        if let Some(pb) = scanner.verdict(&self.cfg) {
            self.apply_pushback(&mut st, &pb, &c.command, now);
            let mut r = self.record("pushback", c, summary);
            r.detail = pushback_detail(&pb);
            self.write_audit(&r);
        } else if let Some(kind) = scanner.forbidden(&self.cfg) {
            self.report_forbidden(kind, c, summary, ran);
        }
        if let Some(limit) = c
            .deadline_secs
            .filter(|_| ran.is_some_and(|r| r.deadline_hit))
        {
            let text = format!(
                "`{}` ran past its {} s budget (its cost of {} tokens is estimated to cover \
                 that many polls at the interval given) and was stopped",
                c.command,
                limit.ceil() as i64,
                c.cost
            );
            self.banner(
                "DEADLINE",
                &[
                    text.clone(),
                    format!("exit {EXIT_REFUSED}; re-run it if it still needs watching"),
                ],
            );
            let mut r = self.record("deadline", c, summary);
            r.detail = text;
            r.rc = Some(EXIT_REFUSED);
            self.write_audit(&r);
        }
        let mut r = self.record("exit", c, summary);
        r.waited_secs = admitted.waited;
        match ran.map(|r| r.exit) {
            Some(Exit::Code(n)) => r.rc = Some(n),
            Some(Exit::Signal(s)) => r.signal = Some(s),
            None => r.rc = Some(EXIT_NO_GH),
        }
        self.write_audit(&r);
        state::save(&self.paths, &st)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::{classify_calls, reset_classify_calls};
    use crate::clock::FakeClock;
    use crate::runner::{Captured, RunError};

    /// A fake gh that answers the identity and rate-limit captures
    /// and runs everything else, so a call's classifications are
    /// the wrapper's own rather than a probe's reconstruction.
    struct FakeGh;

    impl Runner for FakeGh {
        fn run(&self, _inv: Invocation<'_>, _scanner: &mut Scanner) -> Result<Ran, RunError> {
            Ok(Ran {
                exit: Exit::Code(0),
                deadline_hit: false,
                late_signal: None,
                cut_off: false,
            })
        }

        fn capture(&self, inv: Invocation<'_>, _timeout: f64) -> Result<Captured, String> {
            let stdout = if inv.args.first().map(String::as_str) == Some("auth") {
                b"stored-token-test\n".to_vec()
            } else {
                let reset = 1_791_126_252u64 + 3_600;
                format!(
                    "{{\"resources\":{{\"core\":{{\"limit\":5000,\"used\":0,\"remaining\":5000,\"reset\":{reset}}},\"graphql\":{{\"limit\":5000,\"used\":0,\"remaining\":5000,\"reset\":{reset}}},\"search\":{{\"limit\":30,\"used\":0,\"remaining\":30,\"reset\":{reset}}}}}}}"
                )
                .into_bytes()
            };
            Ok(Captured {
                exit: Exit::Code(0),
                stdout,
                stderr: Vec::new(),
                timed_out: false,
                stdout_cut: false,
                stderr_cut: false,
                interrupted: None,
            })
        }
    }

    /// The classifications the wrapper itself pays for, counted
    /// rather than traced. The cli's early credential check stands
    /// in front of these — nothing for an ordinary line, one where
    /// `git-credential` stands as its own argument, which
    /// `an_ordinary_line_is_not_classified_to_rule_out_a_credential`
    /// pins — so a whole call costs two with a snapshot, one local
    /// or refused first, four for a credential `get` and three for
    /// a store. What no shipped test can see is that composition in
    /// one process: the cli entry builds its wrapper from the
    /// environment and a real runner, so pinning the sum outright
    /// would take production instrumentation nobody should ship
    /// for a count. The refusal before the wrapper exists is the
    /// exception, and the cli's own test pins it whole.
    #[test]
    fn the_wrapper_classifies_a_call_the_times_it_must() {
        let dir =
            std::env::temp_dir().join(format!("gh-paced-classify-counts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let clock = FakeClock::new(1_791_126_252.0);
        let fake = FakeGh;
        let alive = |_: &Holder| true;
        let run_with = |name: &str, args: &[&str], gh_aliases: crate::alias::GhAliases| {
            let state = dir.join(name);
            std::fs::create_dir_all(&state).unwrap();
            let mut w = Wrapper {
                clock: &clock,
                runner: &fake,
                cfg: Config::default(),
                paths: Paths::new(state, "testacct"),
                host: "testhost".into(),
                real_gh: PathBuf::from("/fake/gh"),
                github_host: "github.com".into(),
                ambient_repo: None,
                ambient_repo_unreadable: false,
                identity_token: None,
                echo: false,
                messages: Vec::new(),
                printed: 0,
                stdin_is_tty: false,
                stdin_reader: Box::new(|_, _| Ok(b"protocol=https\nhost=github.com\n\n".to_vec())),
                chain: Vec::new(),
                depth: 0,
                alive: &alive,
                inherited_leases: Vec::new(),
                pid: 4242,
                start_ticks: 1,
                nonce: format!("{name:0>16}"),
                gh_aliases,
                alias_note: None,
                editor_guard_env: Vec::new(),
                body_bytes_used: 0,
                self_exe: None,
                stderr_deadline: None,
                gh_started: false,
                credential_started: None,
                on_lock_contended: None,
            };
            reset_classify_calls();
            let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            (w.run(&args), classify_calls())
        };
        let run =
            |name: &str, args: &[&str]| run_with(name, args, crate::alias::GhAliases::default());
        // Synthetic aliases through the wrapper's own loader, in a
        // configuration directory of this test's making.
        let aliases = |name: &str, config: &str| {
            let cfg = dir.join(format!("{name}-cfg"));
            std::fs::create_dir_all(&cfg).unwrap();
            std::fs::write(cfg.join("config.yml"), config).unwrap();
            let cfg = cfg.to_string_lossy().into_owned();
            let data = dir
                .join(format!("{name}-data"))
                .to_string_lossy()
                .into_owned();
            let env = move |k: &str| match k {
                "GH_CONFIG_DIR" => Some(cfg.clone()),
                "XDG_DATA_HOME" => Some(data.clone()),
                _ => None,
            };
            crate::alias::GhAliases::load(&env)
        };
        // A snapshot: the pre-snapshot reading and the reading of
        // the copy gh will run, and no credential check, because
        // the word isn't on the line.
        assert_eq!(
            run("snapshot", &["api", "repos/o/r"]),
            (Outcome::Exit(0), 2)
        );
        // A local call and a call the first reading refuses pay
        // for that reading alone.
        assert_eq!(run("local", &["--version"]), (Outcome::Exit(0), 1));
        assert_eq!(
            run("refused", &["api", "repos/o/r", "--bogus-flag-xyz"]),
            (Outcome::Exit(EXIT_USAGE), 1)
        );
        // Where the word stands, the wrapper's early check joins
        // the readings: a `get` reaches its snapshot and a store
        // answers local.
        assert_eq!(
            run("get", &["auth", "git-credential", "get"]),
            (Outcome::Exit(0), 3)
        );
        assert_eq!(
            run("store", &["auth", "git-credential", "store"]),
            (Outcome::Exit(0), 2)
        );
        assert_eq!(
            run("erase", &["auth", "git-credential", "erase"]),
            (Outcome::Exit(0), 2)
        );
        // A name that merely holds the word costs no check here
        // either.
        assert_eq!(
            run("holds", &["api", "repos/o/git-credential"]),
            (Outcome::Exit(0), 2)
        );
        // An expanded alias classifies like the call it expands to,
        // because the reading that showed the expansion is the
        // pre-snapshot one: two where it reaches its snapshot, and
        // one where that first reading refuses it. A refused alias
        // classifies once, to redact its banner, whether the
        // expansion itself can't be made or the configuration
        // can't be read at all.
        let ordinary = aliases(
            "ordinary",
            "aliases:\n  up: api repos/o/r\n  bad: api repos/o/r --bogus-flag-xyz\n  \
             need: issue comment $2\n",
        );
        assert_eq!(
            run_with("alias", &["up"], ordinary.clone()),
            (Outcome::Exit(0), 2)
        );
        assert_eq!(
            run_with("aliasbad", &["bad"], ordinary.clone()),
            (Outcome::Exit(EXIT_USAGE), 1)
        );
        assert_eq!(
            run_with("aliasneed", &["need", "7"], ordinary),
            (Outcome::Exit(EXIT_USAGE), 1)
        );
        let unreadable = aliases("unreadable", "aliases:\n  up: !!str pr list\n");
        assert_eq!(
            run_with("aliascfg", &["up"], unreadable),
            (Outcome::Exit(EXIT_CONFIG), 1)
        );
    }
}
