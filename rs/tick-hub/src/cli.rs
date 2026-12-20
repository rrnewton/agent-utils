//! Command-line frontend for the tick engine.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::cadence::{
    check_and_record_driver, format_driver_conflict_detail, is_valid_driver_id, load_fired_state,
    persist_fired_state, DEFAULT_DRIVER_WINDOW_SECS,
};
use crate::emit::{format_error, format_tick_header};
use crate::engine::{plan_due, run_tick_with_emit};
use crate::history::{
    advanced_reminders, append_run_log, read_run_log, render_history, render_history_json,
    TickRunRecord, DEFAULT_HISTORY_HOURS, DEFAULT_HISTORY_LIMIT, DEFAULT_RUN_LOG, RUN_LOG_ENV,
};
use crate::io::{config_from_json, config_from_yaml, config_to_json, config_to_yaml};
use crate::model::{TickConfig, EVERY_TICK};
use crate::probes::{wall_clock_now, GlobFileAgeProbe, SubprocessGateRunner};
use crate::state::{state_lines, OpsState};
use crate::{PROG, USER_GUIDE, VERSION};

/// Environment variable overriding the fired-state path.
pub const STATE_FILE_ENV: &str = "TICK_HUB_STATE";
/// Environment variable naming the scheduler/driver invoking this tick.
pub const DRIVER_ENV: &str = "TICK_HUB_DRIVER";
/// Default fired-state path, relative to the current directory.
pub const DEFAULT_FIRED_STATE: &str = ".tick-hub/state";

#[derive(Clone, Copy)]
struct Palette {
    enabled: bool,
}

impl Palette {
    fn wrap(self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(self, text: &str) -> String {
        self.wrap("1", text)
    }

    fn dim(self, text: &str) -> String {
        self.wrap("2", text)
    }

    fn yellow(self, text: &str) -> String {
        self.wrap("33", text)
    }

    fn cyan(self, text: &str) -> String {
        self.wrap("36", text)
    }
}

fn banner(c: Palette) -> String {
    format!(
        "{} {}\n\
A single scheduled tick that funnels many recurring responsibilities, each on its own\n\
cadence, and emits machine-readable HEALTH/ACTION/NOTE/ERROR lines for a coordinator or\n\
automation to dispatch. Common host checks activate by name; reminders and gates stay caller config.",
        c.bold(PROG),
        c.dim(&format!("v{VERSION}"))
    )
}

fn root_help(c: Palette) -> String {
    format!(
        "usage: {PROG} [-h] [--version] [--userguide] <command> ...\n\n\
{}\n\n\
positional arguments:\n\
  <command>\n\
    tick        run one tick (emit HEALTH/ACTION/NOTE/ERROR lines)\n\
    plan        list due reminder headers only (no gates, no state write)\n\
    history     list recent ticks from the run log\n\
    state       validate + show the ops-state's own lines\n\
    list        list the reminders + health checks\n\
    json        re-emit the config as canonical JSON\n\
    yaml        re-emit the config as YAML\n\
    catalog     list the common health checks you can activate by name\n\
    quickstart  print a self-contained getting-started guide\n\n\
options:\n\
  -h, --help    show this help message and exit\n\
  --version     show program's version number and exit\n\
  --userguide   print the full embedded user guide (the complete reference)\n\
                and exit\n\n\
{}\n\
  {}                          {}\n\
  {}              {}\n\
  {}      {}\n\
  {}              {}\n\
  {}              {}\n\
  {}             {}\n\n\
{}\n\
{}",
        banner(c),
        c.bold("examples"),
        c.cyan("tick-hub quickstart"),
        c.dim("# get started (model + runnable demo)"),
        c.cyan("tick-hub tick --config ops.yaml"),
        c.dim("# one tick (dry-run: no state write)"),
        c.cyan("tick-hub tick --config ops.yaml --flush"),
        c.dim("# ...and persist the fired-state"),
        c.cyan("tick-hub plan --config ops.yaml"),
        c.dim("# due headers only; runs no gates"),
        c.cyan("tick-hub list --config ops.yaml"),
        c.dim("# reminders + health checks"),
        c.cyan("tick-hub state --state host.yaml"),
        c.dim("# validate + show the ops-state lines"),
        c.dim("The fired-state (cadence epochs + reserved retry diagnostics) lives at ./.tick-hub/state by"),
        c.dim("default (override with --fired-state or $TICK_HUB_STATE); it is written only on --flush.")
    )
}

const CATALOG: &str = r#"Common health checks. Activate one line by name under `checks:`; the
loader expands it into an ordinary reminder, so cadence, deadlines, and
fired-state stay in tick-hub. A check that couldn't check exits 75 and
reads as NO_RESULT, never healthy. The wrappers ship inside tick-hub
itself. Only disk-nested-images needs a path, because its checker lives
with the strict-disk-usage skill.

  btrfs-metadata     hourly   mount (required) warn_pct=75
  disk-free          30m      path (required) action_gb=250 [pressure_gb] error_gb=100 [min_free_pct] [skill]
  eden-checkouts     hourly   max=5, counted from the mount table
  git-hooks-drift    30m      repo, hooks (required) ref=origin/main source_dir=scripts/git-hooks
  git-ref-sync       hourly   repo, local_ref, remote_ref (required) [fetch] [max_behind] [max_ahead] [max_lag_hours]
  home-litter        7d       allowlist and/or allowed [home=~] [dot_prefixes] [skill]
  rust-toolchain-age 7d       toolchain_file (required) max_lag_days=90 [dist_url] [skill]
  systemd-timer-health 30m    unit_glob (required) unit_dir=~/.config/systemd/user max_age_secs=3600 [require_present] [check_exec_exists]
  status-file-stall  15m      manifest and/or glob (required) threshold_secs=7200 [terminal_regex] [exempt_cmd] [skill]
  git-submodule-pin  30m      repo, submodule (required) ref=HEAD [skill]
  git-pack-count     hourly   glob and/or repos (required) warn_packs=50 error_packs=150 [skill]
  symlink-dir-sync   hourly   source_dir, target_dir (required) [ignore] severity=action [skill]
  bridge-health      5m       registry, bridge_state, agentctl=agentctl
  agent-watch        15m      registry, agentctl=agentctl
  slot-orphans       6h       project_root, wrkslots=wrkslots
  vibe-talk-ready    5m       url (readyz, never healthz)
  disk-nested-images 6h       checker, teams; reporter only (#3330)

Copy, then fill the paths:

checks:
  - {use: btrfs-metadata, mount: /data}
  - {use: disk-free, path: /data, action_gb: 250, pressure_gb: 200, error_gb: 100}
  - {use: eden-checkouts, max: 5}
  - {use: git-hooks-drift, repo: ~/work/team, ref: origin/main, hooks: [pre-push, pre-commit]}
  - {use: git-ref-sync, repo: ~/work/team, local_ref: main, remote_ref: origin/main, fetch: true}
  - {use: home-litter, allowlist: ~/.config/home-allowlist.txt, allowed: [work, Desktop]}
  - {use: rust-toolchain-age, toolchain_file: ~/work/team/rust-toolchain.toml, max_lag_days: 90}
  - {use: systemd-timer-health, unit_glob: "agentctl-tab-hygiene-*.timer", max_age_secs: 3600}
  - {use: status-file-stall, manifest: ~/work/team/ops/lanes.json, threshold_secs: 7200}
  - {use: git-submodule-pin, repo: ~/work/team, submodule: tools}
  - {use: git-pack-count, glob: "~/work/team/ci-runner/*/_work/*/*", warn_packs: 50, error_packs: 150}
  - {use: symlink-dir-sync, source_dir: ~/work/team/repo/.claude/skills, target_dir: ~/work/team/.claude/skills}
  - {use: bridge-health, registry: ~/work/team/.agentctl, bridge_state: ~/.local/state/bridge}
  - {use: agent-watch, registry: ~/work/team/.agentctl}
  - {use: slot-orphans, project_root: ~/work/team}
  - {use: vibe-talk-ready, url: "https://host.example:8422/readyz"}
  - use: disk-nested-images
    checker: ~/work/tools/skills/strict-disk-usage/scripts/check.py
    teams: {team: ~/work/team}

Any entry may override name or cadence_secs. Unknown names, unknown
parameters, and bad thresholds refuse by name. The disk check reports
gaps without enforcing; top_coordinator names the one temporary exception.
"#;

fn quickstart(c: Palette) -> String {
    format!(
        "{}\n\n\
{}  {}\n\
  A \"tick\" is one heartbeat (a cron job, a coordinator loop, or a systemd timer). On each\n\
  tick the hub checks every due reminder and prints a stable, line-oriented report. One loop\n\
  can therefore carry many recurring responsibilities with independent cadences.\n\n\
{}\n\
  cargo install tick-hub\n\n\
{}  {}\n\
  Save as ops.yaml:\n\
  reminders:\n\
    - name: git_sync\n\
      cadence_secs: 21600\n\
      emit: {{kind: action, skill: git-sync, title: \"fetch origin and reconcile\"}}\n\
    - name: backlog\n\
      gate: {{cmd: \"echo count=42\", when: always, capture: true}}\n\
      emit:\n\
        kind: action\n\
        skill: backlog-triage\n\
        fields: {{threshold: \"20\"}}\n\
        title: \"backlog has {{count}} ready items (threshold {{threshold}})\"\n\n\
{}\n\
  {}          {}\n\
  {}  {}\n\
  {}          {}\n\n\
{}  {}\n\
  HEALTH: <check> <ok|stale|missing> age_secs=<N|NA> threshold_secs=<N> detail=\"...\"\n\
  ACTION: <handler> [key=value ...] title=\"...\"\n\
  NOTE:   <free text>\n\
  ERROR:  <text>\n\n\
{}\n\
  Last-fired epochs and reserved __tick_hub_internal__.* retry diagnostics share\n\
  ./.tick-hub/state by default. The file is written\n\
  only with {}; a dry run mutates nothing. {} lists due reminder headers without\n\
  running gates or health checks and never writes state, so it refuses {}.\n\n\
{}  0 = tick or plan ran | 2 = bad usage / bad config or state file",
        banner(c),
        c.bold("The idea"),
        c.dim("- one heartbeat, many cadenced reminders, machine-readable output"),
        c.bold("1. Install"),
        c.bold("2. Write a reminder set (YAML)"),
        c.dim("- JSON works too"),
        c.bold("3. Run a tick"),
        c.cyan("tick-hub tick --config ops.yaml"),
        c.dim("# dry-run: print without persisting state"),
        c.cyan("tick-hub tick --config ops.yaml --flush"),
        c.dim("# persist per-reminder last-fired epochs"),
        c.cyan("tick-hub plan --config ops.yaml"),
        c.dim("# due headers only; no gates, no write"),
        c.bold("The output contract"),
        c.dim("(parse each independent line by its leading token)"),
        c.bold("Cadence and state"),
        c.cyan("--flush"),
        c.cyan("plan"),
        c.cyan("--flush"),
        c.bold("Exit codes")
    )
}

fn command_help(command: &str) -> String {
    match command {
        "tick" => format!(
            "usage: {PROG} tick --config FILE [--state FILE] [--fired-state FILE] [--now EPOCH]\n\
                    [--current-tick-min N] [--driver NAME] [--driver-window-secs N]\n\
                    [--run-log FILE] [--flush] [--report-pending] [--no-header]\n\n\
options:\n\
  -h, --help                 show this help message and exit\n\
  --config FILE              reminder-set config; .yaml/.yml load as YAML, else JSON\n\
  --state FILE               optional per-host ops-state YAML\n\
  --fired-state FILE         cadence and reserved retry-diagnostic state file\n\
  --now EPOCH                override the clock for deterministic runs\n\
  --current-tick-min N       actually-running tick cadence in minutes\n\
  --driver NAME              identify the scheduler driving this tick (or ${DRIVER_ENV});\n\
                             emits ERROR if another driver touched the fired-state within window\n\
  --driver-window-secs N     conflict window in seconds for --driver (default {DEFAULT_DRIVER_WINDOW_SECS})\n\
  --run-log FILE             append a JSONL run record to FILE (or ${RUN_LOG_ENV})\n\
  --flush                    persist the advanced fired-state\n\
  --report-pending           print CLEAN/SUPPRESSED verdicts for due reminders\n\
  --no-header                suppress the explanatory stderr banner"
        ),
        "history" => format!(
            "usage: {PROG} history [--run-log FILE] [--hours N] [--limit N] [--now EPOCH] [--json]\n\n\
options:\n\
  -h, --help        show this help message and exit\n\
  --run-log FILE    JSONL run log to read (default ${RUN_LOG_ENV} or {DEFAULT_RUN_LOG})\n\
  --hours N         lookback window in hours (default {DEFAULT_HISTORY_HOURS})\n\
  --limit N         maximum recent runs to print (default {DEFAULT_HISTORY_LIMIT})\n\
  --now EPOCH       override the clock for deterministic queries\n\
  --json            emit machine-readable JSON instead of text"
        ),
        "plan" => format!(
            "usage: {PROG} plan --config FILE [--state FILE] [--fired-state FILE] [--now EPOCH]\n\n\
options:\n\
  -h, --help            show this help message and exit\n\
  --config FILE         reminder-set config; .yaml/.yml load as YAML, else JSON\n\
  --state FILE          optional per-host ops-state YAML\n\
  --fired-state FILE    cadence and reserved retry-diagnostic state file (read only)\n\
  --now EPOCH           override the clock for deterministic runs\n\n\
Print the header of every reminder due and runnable at that clock, one per line, in\n\
config order, and nothing else. No gate or health check runs and no state is written;\n\
a disabled ops-state prints nothing, and a reminder whose required flags are not set\n\
is excluded. A missing fired-state means nothing has fired, so every cadence is due.\n\
--flush is refused: plan never persists."
        ),
        "state" => format!(
            "usage: {PROG} state --state FILE [--current-tick-min N]\n\n\
options:\n  -h, --help            show this help message and exit\n\
  --state FILE          ops-state YAML file\n\
  --current-tick-min N  actually-running tick cadence in minutes"
        ),
        "list" | "json" | "yaml" => format!(
            "usage: {PROG} {command} --config FILE\n\n\
options:\n  -h, --help     show this help message and exit\n\
  --config FILE  config file; .yaml/.yml load as YAML, else JSON"
        ),
        "catalog" => format!(
            "usage: {PROG} catalog [-h]\n\noptions:\n  -h, --help  show this help message and exit"
        ),
        "quickstart" => format!(
            "usage: {PROG} quickstart [-h]\n\noptions:\n  -h, --help  show this help message and exit"
        ),
        _ => String::new(),
    }
}

#[derive(Default)]
struct TickArgs {
    config: Option<String>,
    state: Option<String>,
    fired_state: Option<String>,
    now: Option<i64>,
    current_tick_min: Option<i64>,
    driver: Option<String>,
    driver_window_secs: Option<i64>,
    run_log: Option<String>,
    flush: bool,
    report_pending: bool,
    no_header: bool,
}

struct HistoryArgs {
    run_log: Option<String>,
    hours: i64,
    limit: usize,
    now: Option<i64>,
    json: bool,
}

impl Default for HistoryArgs {
    fn default() -> Self {
        Self {
            run_log: None,
            hours: DEFAULT_HISTORY_HOURS,
            limit: DEFAULT_HISTORY_LIMIT,
            now: None,
            json: false,
        }
    }
}

fn value_after(args: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    *index += 1;
    let value = args
        .get(*index)
        .ok_or_else(|| format!("argument {option}: expected one argument"))?;
    if value.starts_with('-') && !looks_like_negative_number(value) {
        return Err(format!("argument {option}: expected one argument"));
    }
    Ok(value.clone())
}

fn looks_like_negative_number(value: &str) -> bool {
    let Some(unsigned) = value.strip_prefix('-') else {
        return false;
    };
    if !unsigned.is_empty() && unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    let Some((whole, fraction)) = unsigned.split_once('.') else {
        return false;
    };
    whole.bytes().all(|byte| byte.is_ascii_digit())
        && !fraction.is_empty()
        && fraction.bytes().all(|byte| byte.is_ascii_digit())
}

fn split_option<'a>(arg: &'a str, option: &str) -> Option<Option<&'a str>> {
    if arg == option {
        Some(None)
    } else {
        arg.strip_prefix(&format!("{option}=")).map(Some)
    }
}

fn option_value(
    args: &[String],
    index: &mut usize,
    arg: &str,
    option: &str,
) -> Option<Result<String, String>> {
    split_option(arg, option).map(|inline| match inline {
        Some(value) => Ok(value.to_string()),
        None => value_after(args, index, option),
    })
}

fn parse_i64(value: String, option: &str) -> Result<i64, String> {
    value
        .parse()
        .map_err(|_| format!("argument {option}: invalid int value: '{value}'"))
}

fn parse_nonnegative_i64(value: String, option: &str) -> Result<i64, String> {
    let value = parse_i64(value, option)?;
    if value < 0 {
        return Err(format!("argument {option}: value must be non-negative"));
    }
    Ok(value)
}

fn parse_positive_i64(value: String, option: &str) -> Result<i64, String> {
    let value = parse_i64(value, option)?;
    if value <= 0 {
        return Err(format!("argument {option}: value must be positive"));
    }
    Ok(value)
}

fn parse_tick(args: &[String]) -> Result<TickArgs, String> {
    let mut out = TickArgs::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(value) = option_value(args, &mut index, arg, "--config") {
            out.config = Some(value?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--state") {
            out.state = Some(value?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--fired-state") {
            out.fired_state = Some(value?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--now") {
            out.now = Some(parse_nonnegative_i64(value?, "--now")?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--current-tick-min") {
            out.current_tick_min = Some(parse_positive_i64(value?, "--current-tick-min")?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--driver") {
            let driver = value?;
            if !is_valid_driver_id(&driver) {
                return Err(format!(
                    "argument --driver: invalid driver identity '{driver}' (must be non-empty, without whitespace, '=', or leading '.')"
                ));
            }
            out.driver = Some(driver);
        } else if let Some(value) = option_value(args, &mut index, arg, "--driver-window-secs") {
            out.driver_window_secs = Some(parse_positive_i64(value?, "--driver-window-secs")?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--run-log") {
            out.run_log = Some(value?);
        } else if arg == "--flush" {
            out.flush = true;
        } else if arg == "--report-pending" {
            out.report_pending = true;
        } else if arg == "--no-header" {
            out.no_header = true;
        } else {
            return Err(format!("unrecognized arguments: {arg}"));
        }
        index += 1;
    }
    if out.config.is_none() {
        return Err("the following arguments are required: --config".into());
    }
    Ok(out)
}

/// Parse `plan`: the tick inputs (`--config`, `--state`, `--fired-state`,
/// `--now`) through the same parser, with the tick-only options refused
/// rather than ignored. `--flush` above all: plan never persists, so
/// accepting it silently would promise a write that never happens.
/// `--current-tick-min` only feeds a state record, `--report-pending`
/// would add verdict lines, and `--no-header` has no banner to suppress.
fn parse_plan(args: &[String]) -> Result<TickArgs, String> {
    let out = parse_tick(args)?;
    if out.flush {
        return Err("--flush is not valid for plan: plan never persists fired-state".into());
    }
    if out.current_tick_min.is_some() {
        return Err("--current-tick-min is not valid for plan: it does not affect dueness".into());
    }
    if out.report_pending {
        return Err("--report-pending is not valid for plan: plan prints headers only".into());
    }
    if out.no_header {
        return Err("--no-header is not valid for plan: plan prints no banner".into());
    }
    if out.driver.is_some() || out.driver_window_secs.is_some() {
        return Err("--driver is not valid for plan: plan never records or checks drivers".into());
    }
    if out.run_log.is_some() {
        return Err("--run-log is not valid for plan: plan never writes a run log".into());
    }
    Ok(out)
}

fn parse_history(args: &[String]) -> Result<HistoryArgs, String> {
    let mut out = HistoryArgs::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(value) = option_value(args, &mut index, arg, "--run-log") {
            out.run_log = Some(value?);
        } else if let Some(value) = option_value(args, &mut index, arg, "--hours") {
            out.hours = parse_positive_i64(value?, "--hours")?;
        } else if let Some(value) = option_value(args, &mut index, arg, "--limit") {
            let parsed = parse_positive_i64(value?, "--limit")?;
            out.limit = usize::try_from(parsed)
                .map_err(|_| format!("argument --limit: invalid int value: '{parsed}'"))?;
        } else if let Some(value) = option_value(args, &mut index, arg, "--now") {
            out.now = Some(parse_nonnegative_i64(value?, "--now")?);
        } else if arg == "--json" {
            out.json = true;
        } else {
            return Err(format!("unrecognized arguments: {arg}"));
        }
        index += 1;
    }
    Ok(out)
}

fn explicit_run_log_path(argument: Option<&str>) -> Option<PathBuf> {
    argument
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os(RUN_LOG_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
}

fn history_run_log_path(argument: Option<&str>) -> PathBuf {
    explicit_run_log_path(argument).unwrap_or_else(|| PathBuf::from(DEFAULT_RUN_LOG))
}

fn parse_named_options(
    args: &[String],
    required: &str,
    allow_current_tick: bool,
) -> Result<(String, Option<i64>), String> {
    let mut path = None;
    let mut current = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some(value) = option_value(args, &mut index, arg, required) {
            path = Some(value?);
        } else if allow_current_tick {
            if let Some(value) = option_value(args, &mut index, arg, "--current-tick-min") {
                current = Some(parse_positive_i64(value?, "--current-tick-min")?);
            } else {
                return Err(format!("unrecognized arguments: {arg}"));
            }
        } else {
            return Err(format!("unrecognized arguments: {arg}"));
        }
        index += 1;
    }
    path.map(|path| (path, current))
        .ok_or_else(|| format!("the following arguments are required: {required}"))
}

fn load_config(path: &Path) -> Result<TickConfig, String> {
    let text = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let is_yaml = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml")
        });
    if is_yaml {
        config_from_yaml(&text).map_err(|error| error.to_string())
    } else {
        config_from_json(&text).map_err(|error| error.to_string())
    }
}

fn fired_path(argument: Option<&str>) -> PathBuf {
    argument
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os(STATE_FILE_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from(DEFAULT_FIRED_STATE))
}

/// Render a compact inventory of reminders and health checks.
pub fn render_list(config: &TickConfig, color: bool) -> String {
    let c = Palette { enabled: color };
    let mut lines = Vec::new();
    if config.reminders.is_empty() {
        lines.push(c.dim("(no reminders)"));
    } else {
        lines.push(c.bold("reminders:"));
        let width = config
            .reminders
            .iter()
            .map(|reminder| reminder.name.chars().count())
            .max()
            .unwrap_or(0);
        for reminder in &config.reminders {
            let cadence = if reminder.cadence_secs == EVERY_TICK {
                "every-tick".to_string()
            } else {
                format!("{}s", reminder.cadence_secs)
            };
            let gate = reminder.gate.as_ref().map_or_else(String::new, |gate| {
                c.dim(&format!(
                    " gate[{}{}{}]",
                    gate.when.as_str(),
                    if gate.capture { ",capture" } else { "" },
                    if gate.relay { ",relay" } else { "" },
                ))
            });
            let flags = if reminder.requires_flags.is_empty() {
                String::new()
            } else {
                c.dim(&format!(" needs={}", reminder.requires_flags.join(",")))
            };
            let target = if !reminder.emit.skill.is_empty() {
                reminder.emit.skill.as_str()
            } else if !reminder.emit.title.is_empty() {
                reminder.emit.title.as_str()
            } else if reminder.gate.as_ref().is_some_and(|gate| gate.relay) {
                "(relay)"
            } else {
                ""
            };
            lines.push(format!(
                "  {}  {} {} {}{}{}",
                c.bold(&format!("{:<width$}", reminder.name)),
                c.yellow(&format!("[{}]", reminder.emit.kind.as_str())),
                c.cyan(&cadence),
                target,
                gate,
                flags
            ));
        }
    }
    if !config.health_checks.is_empty() {
        lines.push(c.bold("health checks:"));
        for check in &config.health_checks {
            lines.push(format!(
                "  {}  {} {}",
                c.bold(&check.name),
                c.dim(&check.glob),
                c.cyan(&format!("threshold={}s", check.threshold_secs))
            ));
        }
    }
    lines.join("\n")
}

fn report_parse_error(stderr: &mut dyn Write, command: &str, error: &str) -> i32 {
    let _ = writeln!(stderr, "usage: {PROG} {command} ...");
    let _ = writeln!(stderr, "{PROG}: error: {error}");
    2
}

/// Load the config and ops-state a tick or a plan plans from, read only.
///
/// No `--state`, or a named file that is not there, falls back to the
/// default enabled ops-state with a note saying so, exactly as a tick has
/// always done; a present but invalid file is an error.
fn load_tick_inputs(args: &TickArgs) -> Result<(TickConfig, OpsState, Option<String>), String> {
    let config = load_config(Path::new(
        args.config.as_deref().expect("validated by parser"),
    ))?;
    let (state, note) = match args.state.as_deref() {
        None => (
            OpsState::default(),
            Some("no --state file given; using the default enabled ops-state".to_string()),
        ),
        Some(path) if !Path::new(path).is_file() => (
            OpsState::default(),
            Some(format!(
                "ops-state file {path} not found; using the default enabled ops-state"
            )),
        ),
        Some(path) => (
            OpsState::load(path).map_err(|error| format!("invalid ops-state {path}: {error}"))?,
            None,
        ),
    };
    Ok((config, state, note))
}

fn run_tick_command(
    args: TickArgs,
    c: Palette,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let (config, state, state_note) = match load_tick_inputs(&args) {
        Ok(inputs) => inputs,
        Err(error) => {
            let _ = writeln!(stderr, "{PROG}: {error}");
            return 2;
        }
    };
    let path = fired_path(args.fired_state.as_deref());
    let fired = load_fired_state(&path);
    let effective_driver = match args.driver.clone() {
        Some(driver) => Some(driver),
        None => match env::var(DRIVER_ENV) {
            Ok(value) if !value.is_empty() => {
                if !is_valid_driver_id(&value) {
                    let _ = writeln!(
                        stderr,
                        "{PROG}: invalid {DRIVER_ENV} value '{value}' (must be non-empty, without whitespace, '=', or leading '.')"
                    );
                    return 2;
                }
                Some(value)
            }
            _ => None,
        },
    };
    let driver_window = args
        .driver_window_secs
        .unwrap_or(DEFAULT_DRIVER_WINDOW_SECS);
    let now = args.now.unwrap_or_else(wall_clock_now);
    if !args.no_header {
        let _ = writeln!(stderr, "{}", banner(c));
        if let Some(note) = state_note {
            let _ = writeln!(stderr, "{PROG}: {note}");
        }
    }
    if let Some(driver) = effective_driver.as_deref() {
        let mut probe = fired.clone();
        let conflicts = check_and_record_driver(&mut probe, driver, now, driver_window);
        if !conflicts.is_empty() {
            let header = format_tick_header("tick-driver", "every tick");
            let error_line = format_error(&format_driver_conflict_detail(
                driver,
                driver_window,
                &conflicts,
            ));
            if let Err(error) = writeln!(stdout, "{header}")
                .and_then(|()| writeln!(stdout, "{error_line}"))
                .and_then(|()| stdout.flush())
            {
                let _ = writeln!(stderr, "{PROG}: could not write tick report: {error}");
                return 1;
            }
        }
    }
    let result = {
        let mut emit_line = |line: &str| {
            writeln!(stdout, "{line}")?;
            stdout.flush()
        };
        run_tick_with_emit(
            &config,
            &state,
            now,
            &fired,
            &SubprocessGateRunner::default(),
            &GlobFileAgeProbe,
            args.current_tick_min,
            args.report_pending,
            &mut emit_line,
        )
    };
    let mut result = match result {
        Ok(result) => result,
        Err(error) => {
            let _ = writeln!(stderr, "{PROG}: could not write tick report: {error}");
            return 1;
        }
    };
    if let Some(driver) = effective_driver.as_deref() {
        let _ = check_and_record_driver(&mut result.fired, driver, now, driver_window);
    }
    if let Some(log_path) = explicit_run_log_path(args.run_log.as_deref()) {
        let record = TickRunRecord {
            epoch: now,
            mode: if args.flush { "flush" } else { "dry-run" }.to_string(),
            driver: effective_driver.clone(),
            label: state.label.clone(),
            actions_emitted: result.actions_emitted,
            fired_reminders: advanced_reminders(&fired, &result.fired),
            pid: std::process::id(),
        };
        if let Err(error) = append_run_log(&log_path, &record) {
            let _ = writeln!(
                stderr,
                "{PROG}: warning: cannot append run log to {}: {error}",
                log_path.display()
            );
        }
    }
    if args.flush {
        if let Err(error) = persist_fired_state(&path, &result.fired) {
            let _ = writeln!(
                stderr,
                "{PROG}: cannot persist fired-state to {}: {error}",
                path.display()
            );
            return 2;
        }
        let _ = writeln!(
            stderr,
            "{PROG}: fired-state persisted to {}",
            path.display()
        );
    } else {
        let _ = writeln!(
            stderr,
            "{PROG}: dry-run (fired-state NOT persisted; pass --flush to persist)"
        );
    }
    0
}

/// `plan`: print due headers only. Everything is loaded read only, no
/// gate runner or file-age probe is constructed, and there is no persist
/// path at all — a missing fired-state file stays missing, and an
/// existing one keeps its exact bytes.
fn run_plan_command(args: TickArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let (config, state, state_note) = match load_tick_inputs(&args) {
        Ok(inputs) => inputs,
        Err(error) => {
            let _ = writeln!(stderr, "{PROG}: {error}");
            return 2;
        }
    };
    // A named ops-state file that was not there is worth a stderr note;
    // headers remain the only stdout. No --state at all needs none.
    if args.state.is_some() {
        if let Some(note) = state_note {
            let _ = writeln!(stderr, "{PROG}: {note}");
        }
    }
    let fired = load_fired_state(&fired_path(args.fired_state.as_deref()));
    for header in plan_due(
        &config,
        &state,
        args.now.unwrap_or_else(wall_clock_now),
        &fired,
    ) {
        if let Err(error) = writeln!(stdout, "{header}").and_then(|()| stdout.flush()) {
            let _ = writeln!(stderr, "{PROG}: could not write plan: {error}");
            return 1;
        }
    }
    0
}

fn run_history_command(args: HistoryArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let path = history_run_log_path(args.run_log.as_deref());
    let records = read_run_log(&path);
    let now = args.now.unwrap_or_else(wall_clock_now);
    let output = if args.json {
        render_history_json(&records, now, args.hours, args.limit)
    } else {
        render_history(&records, &path, now, args.hours, args.limit)
    };
    if let Err(error) = writeln!(stdout, "{output}").and_then(|()| stdout.flush()) {
        let _ = writeln!(stderr, "{PROG}: could not write history: {error}");
        return 1;
    }
    0
}

fn run_inner(args: &[String], color: bool, stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let c = Palette { enabled: color };
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        let _ = writeln!(stdout, "{}", root_help(c));
        return 0;
    }
    if args[0] == "--version" {
        let _ = writeln!(
            stdout,
            "{PROG} {VERSION}\ncommit {}",
            build_stamp::commit_text(
                option_env!("TICK_HUB_BUILD_COMMIT"),
                option_env!("TICK_HUB_BUILD_DIRTY")
            )
        );
        return 0;
    }
    if args[0] == "--userguide" {
        let _ = write!(stdout, "{USER_GUIDE}");
        return 0;
    }
    let command = args[0].as_str();
    let rest = &args[1..];
    if rest
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
        && matches!(
            command,
            "tick"
                | "plan"
                | "history"
                | "state"
                | "list"
                | "json"
                | "yaml"
                | "quickstart"
                | "catalog"
        )
    {
        let _ = writeln!(stdout, "{}", command_help(command));
        return 0;
    }
    match command {
        "catalog" => {
            if !rest.is_empty() {
                return report_parse_error(
                    stderr,
                    command,
                    &format!("unrecognized arguments: {}", rest.join(" ")),
                );
            }
            let _ = write!(stdout, "{CATALOG}");
            0
        }
        "quickstart" => {
            if !rest.is_empty() {
                return report_parse_error(
                    stderr,
                    command,
                    &format!("unrecognized arguments: {}", rest.join(" ")),
                );
            }
            let _ = writeln!(stdout, "{}", quickstart(c));
            0
        }
        "tick" => match parse_tick(rest) {
            Ok(parsed) => run_tick_command(parsed, c, stdout, stderr),
            Err(error) => report_parse_error(stderr, command, &error),
        },
        "plan" => match parse_plan(rest) {
            Ok(parsed) => run_plan_command(parsed, stdout, stderr),
            Err(error) => report_parse_error(stderr, command, &error),
        },
        "history" => match parse_history(rest) {
            Ok(parsed) => run_history_command(parsed, stdout, stderr),
            Err(error) => report_parse_error(stderr, command, &error),
        },
        "state" => match parse_named_options(rest, "--state", true) {
            Err(error) => report_parse_error(stderr, command, &error),
            Ok((path, current)) => match OpsState::load(&path) {
                Err(error) => {
                    let _ = writeln!(stderr, "{PROG}: invalid ops-state {path}: {error}");
                    2
                }
                Ok(state) => {
                    for line in state_lines(&state, current) {
                        let _ = writeln!(stdout, "{line}");
                    }
                    0
                }
            },
        },
        "list" | "json" | "yaml" => match parse_named_options(rest, "--config", false) {
            Err(error) => report_parse_error(stderr, command, &error),
            Ok((path, _)) => match load_config(Path::new(&path)) {
                Err(error) => {
                    let _ = writeln!(stderr, "{PROG}: {error}");
                    2
                }
                Ok(config) => {
                    match command {
                        "list" => {
                            let _ = writeln!(stdout, "{}", render_list(&config, color));
                        }
                        "json" => match config_to_json(&config) {
                            Ok(text) => {
                                let _ = writeln!(stdout, "{text}");
                            }
                            Err(error) => {
                                let _ = writeln!(stderr, "{PROG}: {error}");
                                return 2;
                            }
                        },
                        "yaml" => match config_to_yaml(&config) {
                            Ok(text) => {
                                let _ = write!(stdout, "{text}");
                            }
                            Err(error) => {
                                let _ = writeln!(stderr, "{PROG}: {error}");
                                return 2;
                            }
                        },
                        _ => unreachable!(),
                    }
                    0
                }
            },
        },
        _ => report_parse_error(
            stderr,
            "",
            &format!("argument <command>: invalid choice: '{command}'"),
        ),
    }
}

/// Run the CLI with explicit UTF-8 arguments and streams. Color is disabled for deterministic
/// embedding and tests.
pub fn run(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    run_inner(args, false, stdout, stderr)
}

/// Run from the current process environment, enabling ANSI styling only for an interactive stdout.
pub fn run_from_env() -> i32 {
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|argument: OsString| argument.to_string_lossy().into_owned())
        .collect();
    let color = env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal();
    run_inner(&args, color, &mut io::stdout(), &mut io::stderr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FailedWriter;

    impl Write for FailedWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "reader closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "reader closed"))
        }
    }

    fn invoke(args: &[&str]) -> (i32, String, String) {
        let args = args
            .iter()
            .map(|value| value.to_string())
            .collect::<Vec<_>>();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run(&args, &mut stdout, &mut stderr);
        (
            code,
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    fn temp_file(name: &str, text: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!(
            "tick-hub-cli-{}-{nonce}-{name}",
            std::process::id()
        ));
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn version_and_userguide_are_standalone() {
        let (_, version, _) = invoke(&["--version"]);
        assert!(version.starts_with(&format!("tick-hub {VERSION}\ncommit ")));
        // G2: literal golden so a version bump without a golden update fails.
        assert!(version.starts_with("tick-hub 0.16.0\n"));
        let (_, guide, _) = invoke(&["--userguide"]);
        assert_eq!(guide, USER_GUIDE);
        // G3: guide invariants (Rust half of compare_package_guides).
        assert!(guide.len() > 500, "guide too short: {}", guide.len());
        assert!(guide.to_lowercase().contains("tick-hub"));
        for leak in ["pip install", "pypi", "python api", "py/"] {
            assert!(
                !guide.to_lowercase().contains(leak),
                "rust guide leaks python-edition token {leak:?}"
            );
        }
    }

    #[test]
    fn help_schema_matches_differential_contract() {
        // G1: replaces schema:* — every command/flag token must appear.
        let (code, top, _) = invoke(&["--help"]);
        assert_eq!(code, 0);
        for token in [
            "tick",
            "plan",
            "state",
            "list",
            "json",
            "yaml",
            "quickstart",
            "--userguide",
        ] {
            assert!(top.contains(token), "top --help missing {token}");
        }
        let cases: &[(&str, &[&str])] = &[
            (
                "tick",
                &[
                    "--config",
                    "--state",
                    "--fired-state",
                    "--now",
                    "--current-tick-min",
                    "--flush",
                    "--report-pending",
                    "--no-header",
                ],
            ),
            (
                "plan",
                &["--config", "--state", "--fired-state", "--now", "--flush"],
            ),
            ("state", &["--state", "--current-tick-min"]),
            ("list", &["--config"]),
            ("json", &["--config"]),
            ("yaml", &["--config"]),
        ];
        for (cmd, flags) in cases {
            let (code, help, _) = invoke(&[cmd, "--help"]);
            assert_eq!(code, 0, "{cmd} --help exit");
            for flag in *flags {
                assert!(help.contains(flag), "{cmd} --help missing {flag}");
            }
        }
    }

    #[test]
    fn config_refusal_exits_two_via_cli() {
        // G4 (CLI half): one refusal shape pins parser -> exit 2 wiring.
        let path = temp_file(
            "refuse.json",
            r#"{"reminders":[{"name":"r","cadence_secs":3600,"cadence_offset_secs":3600,"emit":{"kind":"note","title":"t"}}]}"#,
        );
        let text = path.to_string_lossy();
        let (code, _, _) = invoke(&["list", "--config", &text]);
        assert_eq!(code, 2);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn cli_numeric_hostility_is_usage_error() {
        // G5: overflow, abbreviation, hostile integer syntax all exit 2.
        let path = temp_file("hostile.json", r#"{"reminders":[]}"#);
        let text = path.to_string_lossy();
        for args in [
            vec!["tick", "--config", &text, "--now", "9223372036854775808"],
            vec!["tick", "--config", &text, "--now=-9223372036854775809"],
            vec!["tick", "--conf", &text, "--now", "0"],
            vec!["tick", "--config", &text, "--now=1_0"],
            vec!["tick", "--config", &text, "--now= 10"],
            vec!["tick", "--config", &text, "--now=١٠"],
        ] {
            let (code, _, _) = invoke(&args);
            assert_eq!(code, 2, "args {args:?} must exit 2");
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn invalid_documents_exit_two_via_cli() {
        // G7: reasons stay in io.rs; this pins document -> exit 2 wiring.
        let docs: &[(&str, &str)] = &[
            ("unknown.json", r#"{"unknown": true}"#),
            ("null-list.json", r#"{"reminders": null}"#),
            (
                "duplicate-name.json",
                r#"{"reminders":[{"name":"r","emit":{"skill":"s"}},{"name":"r","emit":{"skill":"s"}}]}"#,
            ),
            ("duplicate-key.json", r#"{"reminders":[],"reminders":[]}"#),
            (
                "reserved.json",
                r#"{"reminders":[{"name":"r","emit":{"skill":"s","fields":{"<<":"x"}}}]}"#,
            ),
            (
                "negative.json",
                r#"{"reminders":[{"name":"r","cadence_secs":-1,"emit":{"skill":"s"}}]}"#,
            ),
            (
                "overflow.json",
                r#"{"reminders":[{"name":"r","cadence_secs":9223372036854775808,"emit":{"skill":"s"}}]}"#,
            ),
            (
                "unknown-dependency.json",
                r#"{"reminders":[{"name":"r","depends_on":["missing"],"emit":{"skill":"s"}}]}"#,
            ),
            (
                "dependency-cycle.json",
                r#"{"reminders":[{"name":"a","depends_on":["b"],"emit":{"skill":"s"}},{"name":"b","depends_on":["a"],"emit":{"skill":"s"}}]}"#,
            ),
            ("duplicate.yaml", "reminders: []\nreminders: []\n"),
            ("non-string.yaml", "1: value\nreminders: []\n"),
            (
                "merge.yaml",
                "base: &b {description: x}\n<<: *b\nreminders: []\n",
            ),
            (
                "nonfinite.yaml",
                "reminders:\n  - {name: r, gate: .nan, emit: {skill: s}}\n",
            ),
        ];
        for (name, body) in docs {
            let path = temp_file(name, body);
            let text = path.to_string_lossy();
            let (code, _, _) = invoke(&["json", "--config", &text]);
            assert_eq!(code, 2, "{name} must exit 2");
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn cli_rendering_goldens_match_differential_fixtures() {
        // G6a: phased config -> exact list/json bytes.
        let phased = temp_file(
            "phased.json",
            r#"{"reminders":[{"name":"phase_a","cadence_secs":3600,"cadence_offset_secs":0,"cadence_window_secs":1800,"emit":{"kind":"note","title":"a"}},{"name":"phase_b","cadence_secs":3600,"cadence_offset_secs":1800,"emit":{"kind":"note","title":"b"}},{"name":"plain","cadence_secs":3600,"emit":{"kind":"note","title":"p"}}]}"#,
        );
        let pt = phased.to_string_lossy();
        let (code, list, _) = invoke(&["list", "--config", &pt]);
        assert_eq!(code, 0);
        assert_eq!(
            list,
            "reminders:\n  phase_a  [note] 3600s a\n  phase_b  [note] 3600s b\n  plain    [note] 3600s p\n"
        );
        let (code, json, _) = invoke(&["json", "--config", &pt]);
        assert_eq!(code, 0);
        assert_eq!(
            json,
            r##"{
  "description": "",
  "health_checks": [],
  "reminders": [
    {
      "name": "phase_a",
      "cadence_secs": 3600,
      "cadence_offset_secs": 0,
      "cadence_window_secs": 1800,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "a",
        "skill": "",
        "fields": {}
      }
    },
    {
      "name": "phase_b",
      "cadence_secs": 3600,
      "cadence_offset_secs": 1800,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "b",
        "skill": "",
        "fields": {}
      }
    },
    {
      "name": "plain",
      "cadence_secs": 3600,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "p",
        "skill": "",
        "fields": {}
      }
    }
  ]
}
"##
        );
        // G6d: yaml output fed back through json equals direct json.
        let (code, yaml, _) = invoke(&["yaml", "--config", &pt]);
        assert_eq!(code, 0);
        let rt = temp_file("roundtrip.yaml", &yaml);
        let rt_t = rt.to_string_lossy();
        let (code, rt_json, _) = invoke(&["json", "--config", &rt_t]);
        assert_eq!(code, 0);
        assert_eq!(rt_json, json);
        let _ = fs::remove_file(phased);
        let _ = fs::remove_file(rt);
    }

    #[test]
    fn representative_tick_and_state_goldens() {
        // G6b/c: composite tick + ops-state exact stdout (differential fixtures).
        let watched = temp_file("snapshot.dat", "snapshot\n");
        let _ = std::process::Command::new("touch")
            .args(["-d", "@800", &watched.to_string_lossy()])
            .status();
        let watched_t = watched.to_string_lossy().replace('\\', "\\\\");
        let config_text = format!(
            r#"{{"description":"cross-check unicode ☃","reminders":[{{"name":"always","cadence_secs":0,"emit":{{"kind":"action","skill":"refresh-cache","fields":{{"z":"last","a":"first"}},"title":"refresh {{a}} {{z}}"}} }},{{"name":"gated","cadence_secs":60,"gate":{{"cmd":"printf 'count=3\\n'","when":"nonempty","capture":true,"parallel":true}},"emit":{{"kind":"action","skill":"triage","title":"triage {{count}}"}} }},{{"name":"parallel_note","gate":{{"cmd":"true","when":"success","parallel":true}},"emit":{{"kind":"note","title":"parallel gate completed"}}}},{{"name":"guarded","requires_flags":["ready"],"emit":{{"kind":"note","title":"guard is enabled"}}}},{{"name":"not_due","cadence_secs":500,"emit":{{"kind":"note","title":"must stay quiet"}}}}],"health_checks":[{{"name":"snapshot","glob":"{watched_t}","threshold_secs":100,"detail":"fixture age"}},{{"name":"absent","glob":"{watched_t}.missing-*","threshold_secs":1}}]}}"#
        );
        let config = temp_file("composite.json", &config_text);
        let state = temp_file(
            "ops-state.yaml",
            "enabled: true\ntick_frequency_min: 30\nlabel: cross-host\nflags: {ready: true, count: 2}\n_annotation: ignored\n",
        );
        let fired = temp_file("fired.state", "gated=900\nnot_due=900\n");
        let (ct, st, ft) = (
            config.to_string_lossy(),
            state.to_string_lossy(),
            fired.to_string_lossy(),
        );
        let (code, tick, err) = invoke(&[
            "tick",
            "--config",
            &ct,
            "--state",
            &st,
            "--fired-state",
            &ft,
            "--now",
            "1000",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            tick,
            "HEALTH: snapshot stale age_secs=200 threshold_secs=100 detail=\"fixture age\"\nHEALTH: absent missing age_secs=NA threshold_secs=1 detail=\"\"\nNOTE: ops-state enabled=true tick_frequency_min=30 label=cross-host flags=count=2,ready=true\n[tick-hub: always · every tick]\nACTION: refresh-cache z=last a=first title=\"refresh first last\"\n[tick-hub: gated · every 60s]\nACTION: triage count=3 title=\"triage 3\"\n[tick-hub: parallel_note · every tick]\nNOTE: parallel gate completed\n[tick-hub: guarded · every tick]\nNOTE: guard is enabled\nNOTE: emitted 2 instruction(s) this tick\n"
        );
        let (code, state_out, _) = invoke(&["state", "--state", &st, "--current-tick-min", "15"]);
        assert_eq!(code, 0);
        assert_eq!(
            state_out,
            "NOTE: ops-state enabled=true tick_frequency_min=30 label=cross-host flags=count=2,ready=true\nACTION: actualize-tick-frequency desired=30 current=15 title=\"reschedule the tick to 30 min so it matches the intended cadence (currently 15 min)\"\n"
        );
        // G6b/d: composite json/list exact (watched path normalized) + YAML round-trip.
        let watched_plain = watched.to_string_lossy().into_owned();
        let (code, composite_json, _) = invoke(&["json", "--config", &ct]);
        assert_eq!(code, 0);
        assert_eq!(
            composite_json.replace(&watched_plain, "<WATCHED>"),
            r##"{
  "description": "cross-check unicode ☃",
  "health_checks": [
    {
      "name": "snapshot",
      "glob": "<WATCHED>",
      "threshold_secs": 100,
      "detail": "fixture age"
    },
    {
      "name": "absent",
      "glob": "<WATCHED>.missing-*",
      "threshold_secs": 1,
      "detail": ""
    }
  ],
  "reminders": [
    {
      "name": "always",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "refresh {a} {z}",
        "skill": "refresh-cache",
        "fields": {
          "a": "first",
          "z": "last"
        }
      }
    },
    {
      "name": "gated",
      "cadence_secs": 60,
      "requires_flags": [],
      "gate": {
        "cmd": "printf 'count=3\\n'",
        "when": "nonempty",
        "capture": true,
        "parallel": true
      },
      "emit": {
        "kind": "action",
        "title": "triage {count}",
        "skill": "triage",
        "fields": {}
      }
    },
    {
      "name": "parallel_note",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": {
        "cmd": "true",
        "when": "success",
        "capture": false,
        "parallel": true
      },
      "emit": {
        "kind": "note",
        "title": "parallel gate completed",
        "skill": "",
        "fields": {}
      }
    },
    {
      "name": "guarded",
      "cadence_secs": 0,
      "requires_flags": [
        "ready"
      ],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "guard is enabled",
        "skill": "",
        "fields": {}
      }
    },
    {
      "name": "not_due",
      "cadence_secs": 500,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "must stay quiet",
        "skill": "",
        "fields": {}
      }
    }
  ]
}
"##
        );
        let (code, composite_list, _) = invoke(&["list", "--config", &ct]);
        assert_eq!(code, 0);
        assert_eq!(
            composite_list.replace(&watched_plain, "<WATCHED>"),
            "reminders:\n  always         [action] every-tick refresh-cache\n  gated          [action] 60s triage gate[nonempty,capture]\n  parallel_note  [note] every-tick parallel gate completed gate[success]\n  guarded        [note] every-tick guard is enabled needs=ready\n  not_due        [note] 500s must stay quiet\nhealth checks:\n  snapshot  <WATCHED> threshold=100s\n  absent  <WATCHED>.missing-* threshold=1s\n"
        );
        let (code, composite_yaml, _) = invoke(&["yaml", "--config", &ct]);
        assert_eq!(code, 0);
        let composite_rt = temp_file("composite-roundtrip.yaml", &composite_yaml);
        let composite_rt_t = composite_rt.to_string_lossy();
        let (code, rt_json, _) = invoke(&["json", "--config", &composite_rt_t]);
        assert_eq!(code, 0);
        assert_eq!(rt_json, composite_json);
        let (code, rt_list, _) = invoke(&["list", "--config", &composite_rt_t]);
        assert_eq!(code, 0);
        assert_eq!(rt_list, composite_list);
        let _ = fs::remove_file(composite_rt);
        let _ = fs::remove_file(config);
        let _ = fs::remove_file(state);
        let _ = fs::remove_file(fired);
        let _ = fs::remove_file(watched);
    }

    #[test]
    fn frozen_random_corpus_goldens() {
        // G8: seed-1234 indices 0..4 frozen as literals; json+tick stdout are goldens.
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                r#"{"description":"random fixture 0","reminders":[{"name":"r0","cadence_secs":0,"emit":{"kind":"action","title":"random 0:0 ☃","skill":"handler-0","fields":{"iteration":"0"}}},{"name":"r1","cadence_secs":0,"emit":{"kind":"action","title":"random 0:1 ☃","skill":"handler-1","fields":{"iteration":"0"}}},{"name":"r2","cadence_secs":0,"emit":{"kind":"action","title":"random 0:2 ☃","skill":"handler-2","fields":{"iteration":"0"}}},{"name":"r3","cadence_secs":30,"emit":{"kind":"action","title":"random 0:3 ☃","skill":"handler-3","fields":{"iteration":"0"}}},{"name":"r4","cadence_secs":0,"emit":{"kind":"action","title":"random 0:4 ☃","skill":"handler-4","fields":{"iteration":"0"}}},{"name":"r5","cadence_secs":0,"emit":{"kind":"note","title":"random 0:5 ☃"}}],"health_checks":[]}"#,
                "0",
                r##"{
  "description": "random fixture 0",
  "health_checks": [],
  "reminders": [
    {
      "name": "r0",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 0:0 ☃",
        "skill": "handler-0",
        "fields": {
          "iteration": "0"
        }
      }
    },
    {
      "name": "r1",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 0:1 ☃",
        "skill": "handler-1",
        "fields": {
          "iteration": "0"
        }
      }
    },
    {
      "name": "r2",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 0:2 ☃",
        "skill": "handler-2",
        "fields": {
          "iteration": "0"
        }
      }
    },
    {
      "name": "r3",
      "cadence_secs": 30,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 0:3 ☃",
        "skill": "handler-3",
        "fields": {
          "iteration": "0"
        }
      }
    },
    {
      "name": "r4",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 0:4 ☃",
        "skill": "handler-4",
        "fields": {
          "iteration": "0"
        }
      }
    },
    {
      "name": "r5",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "random 0:5 ☃",
        "skill": "",
        "fields": {}
      }
    }
  ]
}
"##,
                "NOTE: ops-state enabled=true tick_frequency_min=30\n[tick-hub: r0 · every tick]\nACTION: handler-0 iteration=0 title=\"random 0:0 ☃\"\n[tick-hub: r1 · every tick]\nACTION: handler-1 iteration=0 title=\"random 0:1 ☃\"\n[tick-hub: r2 · every tick]\nACTION: handler-2 iteration=0 title=\"random 0:2 ☃\"\n[tick-hub: r3 · every 30s]\nACTION: handler-3 iteration=0 title=\"random 0:3 ☃\"\n[tick-hub: r4 · every tick]\nACTION: handler-4 iteration=0 title=\"random 0:4 ☃\"\n[tick-hub: r5 · every tick]\nNOTE: random 0:5 ☃\nNOTE: emitted 5 instruction(s) this tick\n",
            ),
            (
                r#"{"description":"random fixture 1","reminders":[{"name":"r0","cadence_secs":3600,"emit":{"kind":"action","title":"random 1:0 ☃","skill":"handler-0","fields":{"iteration":"1"}}},{"name":"r1","cadence_secs":1,"emit":{"kind":"action","title":"random 1:1 ☃","skill":"handler-1","fields":{"iteration":"1"}}}],"health_checks":[]}"#,
                "1",
                r##"{
  "description": "random fixture 1",
  "health_checks": [],
  "reminders": [
    {
      "name": "r0",
      "cadence_secs": 3600,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 1:0 ☃",
        "skill": "handler-0",
        "fields": {
          "iteration": "1"
        }
      }
    },
    {
      "name": "r1",
      "cadence_secs": 1,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "action",
        "title": "random 1:1 ☃",
        "skill": "handler-1",
        "fields": {
          "iteration": "1"
        }
      }
    }
  ]
}
"##,
                "NOTE: ops-state enabled=true tick_frequency_min=30\n[tick-hub: r0 · every 3600s]\nACTION: handler-0 iteration=1 title=\"random 1:0 ☃\"\n[tick-hub: r1 · every 1s]\nACTION: handler-1 iteration=1 title=\"random 1:1 ☃\"\nNOTE: emitted 2 instruction(s) this tick\n",
            ),
            (
                r#"{"description":"random fixture 2","reminders":[],"health_checks":[]}"#,
                "2",
                r##"{
  "description": "random fixture 2",
  "health_checks": [],
  "reminders": []
}
"##,
                "NOTE: ops-state enabled=true tick_frequency_min=30\nNOTE: emitted 0 instruction(s) this tick\n",
            ),
            (
                r#"{"description":"random fixture 3","reminders":[{"name":"r0","cadence_secs":0,"emit":{"kind":"note","title":"random 3:0 ☃"}}],"health_checks":[]}"#,
                "3",
                r##"{
  "description": "random fixture 3",
  "health_checks": [],
  "reminders": [
    {
      "name": "r0",
      "cadence_secs": 0,
      "requires_flags": [],
      "gate": null,
      "emit": {
        "kind": "note",
        "title": "random 3:0 ☃",
        "skill": "",
        "fields": {}
      }
    }
  ]
}
"##,
                "NOTE: ops-state enabled=true tick_frequency_min=30\n[tick-hub: r0 · every tick]\nNOTE: random 3:0 ☃\nNOTE: emitted 0 instruction(s) this tick\n",
            ),
        ];
        for (fixture, now, json_golden, golden) in cases {
            let path = temp_file("random.json", fixture);
            let text = path.to_string_lossy();
            let (code, json, _) = invoke(&["json", "--config", &text]);
            assert_eq!(code, 0);
            assert_eq!(json, *json_golden);
            let (code, tick, err) =
                invoke(&["tick", "--config", &text, "--now", now, "--no-header"]);
            assert_eq!(code, 0, "{err}");
            assert_eq!(&tick, golden);
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn list_and_json_load_yaml() {
        let path = temp_file(
            "config.yaml",
            "reminders:\n- name: sync\n  emit: {skill: git-sync, title: sync now}\n",
        );
        let path = path.to_string_lossy();
        let (code, list, error) = invoke(&["list", "--config", &path]);
        assert_eq!(code, 0, "{error}");
        assert!(list.contains("sync  [action] every-tick git-sync"));
        let (code, json, error) = invoke(&["json", "--config", &path]);
        assert_eq!(code, 0, "{error}");
        assert!(json.contains("\"description\": \"\""));
        let _ = fs::remove_file(path.as_ref());
    }

    #[test]
    fn tick_is_dry_by_default_and_uses_fallback_state() {
        let path = temp_file(
            "config.json",
            r#"{"reminders":[{"name":"r","emit":{"kind":"note","title":"hello"}}]}"#,
        );
        let fired = path.with_extension("state");
        let path_text = path.to_string_lossy();
        let fired_text = fired.to_string_lossy();
        let (code, stdout, stderr) = invoke(&[
            "tick",
            "--config",
            &path_text,
            "--fired-state",
            &fired_text,
            "--now",
            "10",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("NOTE: hello\n"));
        assert!(stderr.contains("dry-run"));
        assert!(!fired.exists());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn report_pending_is_compatible_with_flush_and_cadence() {
        let config = temp_file(
            "report-pending.json",
            r#"{"reminders":[{"name":"quiet","cadence_secs":3600,"gate":{"cmd":"true","when":"failure"},"emit":{"skill":"warn","title":"problem"}}]}"#,
        );
        let fired = config.with_extension("state");
        let config_text = config.to_string_lossy();
        let fired_text = fired.to_string_lossy();
        let (code, stdout, stderr) = invoke(&[
            "tick",
            "--config",
            &config_text,
            "--fired-state",
            &fired_text,
            "--now",
            "1000",
            "--flush",
            "--report-pending",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("CLEAN: quiet ran and found nothing to report\n"));
        assert!(fs::read_to_string(&fired).unwrap().contains("quiet=1000\n"));
        assert!(stderr.contains("persisted"));

        let (code, stdout, stderr) = invoke(&[
            "tick",
            "--config",
            &config_text,
            "--fired-state",
            &fired_text,
            "--now",
            "1001",
            "--report-pending",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(!stdout.contains("CLEAN: quiet"));
        let _ = fs::remove_file(config);
        let _ = fs::remove_file(fired);
    }

    #[test]
    fn failed_report_write_returns_nonzero_without_persisting_cadence() {
        let config = temp_file(
            "failed-writer.json",
            r#"{"reminders":[{"name":"due","emit":{"skill":"warn","title":"problem"}}]}"#,
        );
        let fired = config.with_extension("state");
        let args = [
            "tick",
            "--config",
            &config.to_string_lossy(),
            "--fired-state",
            &fired.to_string_lossy(),
            "--now",
            "1000",
            "--flush",
            "--report-pending",
            "--no-header",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        let mut stdout = FailedWriter;
        let mut stderr = Vec::new();
        let code = run(&args, &mut stdout, &mut stderr);
        assert_eq!(code, 1);
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("could not write tick report"));
        assert!(!fired.exists(), "a failed report must not consume cadence");
        let _ = fs::remove_file(config);
    }

    #[test]
    fn flush_failure_is_controlled_and_cleans_temporary_file() {
        let config = temp_file("flush-error.json", r#"{"reminders":[]}"#);
        let fired = config.with_extension("state-dir");
        fs::create_dir_all(&fired).unwrap();
        let config_text = config.to_string_lossy();
        let fired_text = fired.to_string_lossy();
        let (code, _, stderr) = invoke(&[
            "tick",
            "--config",
            &config_text,
            "--fired-state",
            &fired_text,
            "--now",
            "10",
            "--flush",
            "--no-header",
        ]);
        assert_eq!(code, 2);
        assert!(stderr.contains("cannot persist fired-state"));
        assert!(!fired.with_extension("state-dir.tmp").exists());
        let _ = fs::remove_file(config);
        let _ = fs::remove_dir_all(fired);
    }

    #[test]
    fn missing_required_option_is_usage_error() {
        let (code, _, stderr) = invoke(&["tick"]);
        assert_eq!(code, 2);
        assert!(stderr.contains("required: --config"));
    }

    #[test]
    fn clock_and_tick_cadence_enforce_domain_bounds() {
        let (code, _, stderr) = invoke(&["tick", "--config", "unused", "--now", "-1"]);
        assert_eq!(code, 2);
        assert!(stderr.contains("--now: value must be non-negative"));

        let (code, _, stderr) = invoke(&["state", "--state", "unused", "--current-tick-min", "0"]);
        assert_eq!(code, 2);
        assert!(stderr.contains("--current-tick-min: value must be positive"));
    }

    // #2944 tick-hub-plan-due
    #[test]
    fn plan_prints_headers_only_without_running_gates_or_writing_state() {
        let config = temp_file("plan-placeholder.json", "{}");
        let marker = config.with_extension("marker");
        let body = r#"{"reminders":[{"name":"due","cadence_secs":3600,"gate":{"cmd":"touch __MARKER__","when":"success"},"emit":{"kind":"note","title":"d"}},{"name":"not_due","cadence_secs":3600,"emit":{"kind":"note","title":"n"}},{"name":"never","cadence_secs":7200,"emit":{"kind":"note","title":"v"}},{"name":"flagged","requires_flags":["absent"],"emit":{"kind":"note","title":"f"}}],"health_checks":[{"name":"fresh","glob":"/nonexistent/*","threshold_secs":100}]}"#
            .replace("__MARKER__", &marker.display().to_string());
        fs::write(&config, body).unwrap();
        let state = temp_file("plan-state.yaml", "enabled: true\nflags:\n  other: true\n");
        let fired = config.with_extension("state");
        // Odd bytes on purpose: a rewrite in canonical form would differ.
        fs::write(&fired, b"# keep me\ndue=0\nnot_due=1\ngarbage line").unwrap();
        let fired_before = fs::read(&fired).unwrap();
        let state_before = fs::read(&state).unwrap();
        let args = [
            "plan",
            "--config",
            &config.to_string_lossy(),
            "--state",
            &state.to_string_lossy(),
            "--fired-state",
            &fired.to_string_lossy(),
            "--now",
            "3600",
        ];
        let (code, stdout, stderr) = invoke(&args);
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(
            stdout,
            "[tick-hub: due · every 3600s]\n[tick-hub: never · every 7200s]\n"
        );
        assert_eq!(stderr, "");
        assert!(!marker.exists(), "plan must not invoke the gate runner");
        assert_eq!(fs::read(&fired).unwrap(), fired_before);
        assert_eq!(fs::read(&state).unwrap(), state_before);

        // A missing fired-state is never-fired, and stays missing.
        let missing = config.with_extension("missing-state");
        let missing_text = missing.to_string_lossy();
        let mut missing_args = args;
        missing_args[6] = &missing_text;
        let (code, stdout, stderr) = invoke(&missing_args);
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(
            stdout,
            "[tick-hub: due · every 3600s]\n[tick-hub: not_due · every 3600s]\n[tick-hub: never · every 7200s]\n"
        );
        assert!(!missing.exists());
        assert!(!marker.exists());

        // Tick-only options are refused, --flush first of all.
        for extra in [
            vec!["--flush"],
            vec!["--current-tick-min", "30"],
            vec!["--report-pending"],
            vec!["--no-header"],
        ] {
            let mut refused: Vec<&str> = args.to_vec();
            refused.extend(extra);
            let (code, stdout, stderr) = invoke(&refused);
            assert_eq!(code, 2, "{refused:?}: {stderr}");
            assert_eq!(stdout, "");
            assert!(stderr.contains("is not valid for plan"), "{stderr}");
        }
        assert_eq!(fs::read(&fired).unwrap(), fired_before);
        assert!(!marker.exists());
        let _ = fs::remove_file(config);
        let _ = fs::remove_file(state);
        let _ = fs::remove_file(fired);
    }

    #[test]
    fn plan_disabled_ops_state_prints_nothing() {
        let config = temp_file(
            "plan-disabled.json",
            r#"{"reminders":[{"name":"r","emit":{"kind":"note","title":"t"}}]}"#,
        );
        let state = temp_file("plan-disabled.yaml", "enabled: false\n");
        let fired = config.with_extension("state");
        let (code, stdout, stderr) = invoke(&[
            "plan",
            "--config",
            &config.to_string_lossy(),
            "--state",
            &state.to_string_lossy(),
            "--fired-state",
            &fired.to_string_lossy(),
            "--now",
            "10",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(stdout, "");
        assert!(!fired.exists());
        let _ = fs::remove_file(config);
        let _ = fs::remove_file(state);
    }

    #[test]
    fn tick_driver_conflict_emits_error_and_persists_only_on_flush() {
        let config = temp_file("driver-conflict.json", r#"{"reminders":[]}"#);
        let fired = config.with_extension("state");
        let cfg = config.to_string_lossy();
        let st = fired.to_string_lossy();

        // Driver A flushes at t=10000
        let (code, stdout, stderr) = invoke(&[
            "tick",
            "--config",
            &cfg,
            "--fired-state",
            &st,
            "--now",
            "10000",
            "--driver",
            "systemd-timer",
            "--flush",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(!stdout.contains("ERROR:"), "{stdout}");
        assert!(fs::read_to_string(&fired)
            .unwrap()
            .contains("__tick_hub_internal__.driver.systemd-timer=10000\n"));

        // Driver B dry-runs at t=10600 within window -> reports ERROR, does not write B
        let (code, stdout, stderr) = invoke(&[
            "tick",
            "--config",
            &cfg,
            "--fired-state",
            &st,
            "--now",
            "10600",
            "--driver",
            "cron",
            "--driver-window-secs",
            "3600",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("[tick-hub: tick-driver · every tick]\n"));
        assert!(stdout.contains("ERROR: multiple drivers on fired-state within 3600s window:"));
        assert!(stdout.contains("'cron'") && stdout.contains("'systemd-timer'"));
        assert!(!fs::read_to_string(&fired)
            .unwrap()
            .contains("__tick_hub_internal__.driver.cron="));

        // Driver B flushes after window expires (t=20000) -> no conflict, old driver pruned
        let (code, stdout, stderr) = invoke(&[
            "tick",
            "--config",
            &cfg,
            "--fired-state",
            &st,
            "--now",
            "20000",
            "--driver",
            "cron",
            "--driver-window-secs",
            "3600",
            "--flush",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(!stdout.contains("ERROR:"), "{stdout}");
        let persisted = fs::read_to_string(&fired).unwrap();
        assert!(!persisted.contains("driver.systemd-timer"));
        assert!(persisted.contains("__tick_hub_internal__.driver.cron=20000\n"));

        let _ = fs::remove_file(config);
        let _ = fs::remove_file(fired);
    }

    #[test]
    fn tick_appends_run_log_and_history_lists_recent_ticks() {
        let config = temp_file(
            "history-cfg.json",
            r#"{"reminders":[{"name":"ping","cadence_secs":3600,"emit":{"skill":"ops","title":"pong"}}]}"#,
        );
        let fired = config.with_extension("state");
        let run_log = config.with_extension("jsonl");
        let cfg = config.to_string_lossy();
        let st = fired.to_string_lossy();
        let log = run_log.to_string_lossy();

        let (code, _, stderr) = invoke(&[
            "tick",
            "--config",
            &cfg,
            "--fired-state",
            &st,
            "--run-log",
            &log,
            "--driver",
            "systemd-timer",
            "--now",
            "100000",
            "--flush",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");

        let (code, _, stderr) = invoke(&[
            "tick",
            "--config",
            &cfg,
            "--fired-state",
            &st,
            "--run-log",
            &log,
            "--now",
            "100600",
            "--no-header",
        ]);
        assert_eq!(code, 0, "{stderr}");

        let (code, stdout, stderr) = invoke(&[
            "history",
            "--run-log",
            &log,
            "--hours",
            "1",
            "--now",
            "101000",
        ]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("Tick history for last 1h"));
        assert!(stdout.contains("2 total (1 flush, 1 dry-run), 1 emitted ACTION(s)"));
        assert!(
            stdout.contains("epoch=100000: mode=flush actions=1 fired=ping driver=systemd-timer")
        );
        assert!(stdout.contains("epoch=100600: mode=dry-run actions=0 fired=none"));

        let (code, json_out, stderr) = invoke(&[
            "history",
            "--run-log",
            &log,
            "--hours",
            "1",
            "--now",
            "101000",
            "--json",
        ]);
        assert_eq!(code, 0, "{stderr}");
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed["total"], 2);
        assert_eq!(parsed["runs"][0]["epoch"], 100600);
        assert_eq!(parsed["runs"][1]["fired_reminders"][0], "ping");

        let _ = fs::remove_file(config);
        let _ = fs::remove_file(fired);
        let _ = fs::remove_file(run_log);
    }
}
