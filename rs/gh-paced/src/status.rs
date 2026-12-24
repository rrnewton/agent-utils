//! `gh-paced status`: a read-only view of one account's (or every account's) pacing state.
//!
//! Status takes no lock and creates nothing: it reads the state file (which is always replaced
//! whole, by rename) and the audit log, probes lease files for liveness, never saves, never
//! refreshes the GitHub snapshot, and never contacts GitHub.

use crate::audit;
use crate::budget::{halved, Bucket};
use crate::classify::Class;
use crate::config::Config;
use crate::pushback::has_no_end;
use crate::state::{self, Paths, State};
use crate::timefmt::human;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Audit records shown by `status`.
pub const RECENT: usize = 5;

// The report is typed structs rather than `json!` maps, because a
// `serde_json::Map` keeps insertion order only where another crate
// in the workspace turned `preserve_order` on. Status printed its
// classes alphabetically alone and in paced order in the build
// production ships, and every JSON key moved with them. Field
// order here is the output order in either build.

/// One class's budget as status shows it.
#[derive(Serialize)]
pub struct ClassReport {
    level: f64,
    burst: f64,
    per_minute: f64,
    hour_used: u64,
    per_hour: u32,
    halved: bool,
    blocked_until: Option<String>,
    next_slot_secs: f64,
}

/// The paced classes, in paced order.
#[derive(Serialize)]
pub struct Classes {
    read: ClassReport,
    search: ClassReport,
    write: ClassReport,
    git_credential: ClassReport,
}

impl Classes {
    fn rows(&self) -> [(&'static str, &ClassReport); 4] {
        [
            ("read", &self.read),
            ("search", &self.search),
            ("write", &self.write),
            ("git_credential", &self.git_credential),
        ]
    }
}

/// One running invocation.
#[derive(Serialize)]
pub struct HolderReport {
    pid: u32,
    class: &'static str,
    since_secs: f64,
    alive: bool,
}

/// The active cooldown.
#[derive(Serialize)]
pub struct CooldownReport {
    remaining_secs: Option<f64>,
    until: String,
    reason: String,
    command: String,
}

/// One GitHub resource.
#[derive(Serialize)]
pub struct ResourceReport {
    remaining: u64,
    limit: u64,
    reset: String,
}

/// The stored GitHub snapshot.
#[derive(Serialize)]
pub struct SnapshotReport {
    age_secs: f64,
    resources: BTreeMap<String, ResourceReport>,
}

/// One account's status.
#[derive(Serialize)]
pub struct Report {
    account: String,
    state_file: String,
    classes: Classes,
    in_flight: Vec<HolderReport>,
    cooldown: Option<CooldownReport>,
    rate_limit: Option<SnapshotReport>,
    calls_since_refresh: u32,
    recent: Vec<Value>,
}

/// Build the status report for one account at `now`.
pub fn report(paths: &Paths, cfg: &Config, now: f64) -> Result<Report, String> {
    let st: State = state::load_readonly(paths)?;
    let pressure_of = |class: Class| st.rate_limit.as_ref().and_then(|s| s.pressure(class, now));
    let class_report = |class: Class| {
        let base = cfg.limits(class);
        let halve = matches!(class, Class::Read | Class::Search | Class::Write)
            && pressure_of(class).is_some_and(|p| p.fraction <= cfg.halve_below_fraction);
        let limits = if halve { halved(base) } else { base };
        let mut b = st
            .buckets
            .get(class.name())
            .cloned()
            .unwrap_or_else(|| Bucket::full(base, now));
        b.refresh(limits, now);
        ClassReport {
            level: (b.level * 100.0).round() / 100.0,
            burst: limits.burst,
            per_minute: limits.per_minute,
            hour_used: b.hour_used(),
            per_hour: limits.per_hour,
            halved: halve,
            blocked_until: b
                .blocked_until
                .filter(|t| *t > now)
                .map(|t| human(t, now, cfg.display_tz)),
            next_slot_secs: (b.bucket_wait(limits, 1).max(b.hour_wait(limits, 1, now)) * 10.0)
                .ceil()
                / 10.0,
        }
    };
    let in_flight = st
        .in_flight
        .iter()
        .map(|h| HolderReport {
            pid: h.pid,
            class: h.class.name(),
            since_secs: (now - h.since).max(0.0).round(),
            alive: state::holder_alive_in(paths, h),
        })
        .collect();
    let cooldown = st.cooldown.as_ref().filter(|c| c.until > now).map(|c| {
        let no_end = has_no_end(c.until);
        CooldownReport {
            remaining_secs: (!no_end).then(|| (c.until - now).ceil()),
            until: if no_end {
                "no end time".to_string()
            } else {
                human(c.until, now, cfg.display_tz)
            },
            reason: c.reason.clone(),
            command: c.command.clone(),
        }
    });
    let snapshot = st.rate_limit.as_ref().map(|s| SnapshotReport {
        age_secs: (now - s.fetched_at).max(0.0).round(),
        resources: s
            .resources
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "core" | "graphql" | "search"))
            .map(|(k, r)| {
                (
                    k.clone(),
                    ResourceReport {
                        remaining: r.remaining,
                        limit: r.limit,
                        reset: human(r.reset, now, cfg.display_tz),
                    },
                )
            })
            .collect(),
    });
    Ok(Report {
        account: paths.account.clone(),
        state_file: paths.state().display().to_string(),
        classes: Classes {
            read: class_report(Class::Read),
            search: class_report(Class::Search),
            write: class_report(Class::Write),
            git_credential: class_report(Class::GitCredential),
        },
        in_flight,
        cooldown,
        rate_limit: snapshot,
        calls_since_refresh: st.calls_since_refresh,
        recent: audit::tail(&paths.audit(), RECENT),
    })
}

/// Render a report as text.
pub fn render(v: &Report) -> String {
    // Numbers print the way JSON spells them, `1.0` included,
    // because the text and `--json` show the same report.
    let n = |x: f64| Value::from(x).to_string();
    let s = |v: &Value| {
        v.as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v.to_string())
    };
    let mut out = String::new();
    out.push_str(&format!("gh-paced status for account {}\n", v.account));
    out.push_str(&format!("  state file: {}\n", v.state_file));
    if let Some(cd) = v.cooldown.as_ref().filter(|cd| cd.remaining_secs.is_none()) {
        out.push_str(&format!(
            "  COOLDOWN: no end time, after {} on `{}`; every paced call is refused until a \
             person removes the `.cooldown` file beside the state file and the state file's \
             `cooldown` entry\n",
            cd.reason, cd.command
        ));
    } else if let Some(cd) = &v.cooldown {
        out.push_str(&format!(
            "  COOLDOWN: {} s left (until {}) after {} on `{}`\n",
            n(cd.remaining_secs.unwrap_or(0.0)),
            cd.until,
            cd.reason,
            cd.command
        ));
    } else {
        out.push_str("  cooldown: none\n");
    }
    out.push_str("  class           tokens/burst   rate        last hour  next slot\n");
    for (name, c) in v.classes.rows() {
        out.push_str(&format!(
            "  {:<15} {:>6}/{:<6}  {:>6}/min  {:>4}/{:<4}  {}{}\n",
            name,
            n(c.level),
            n(c.burst),
            n(c.per_minute),
            c.hour_used,
            c.per_hour,
            if c.next_slot_secs.is_finite() && c.next_slot_secs > 0.0 {
                format!("in {} s", n(c.next_slot_secs))
            } else {
                "now".to_string()
            },
            if c.halved {
                "  (halved)".to_string()
            } else if let Some(t) = &c.blocked_until {
                format!("  (blocked after state recovery until {t})")
            } else {
                String::new()
            }
        ));
    }
    if v.in_flight.is_empty() {
        out.push_str("  in flight: none\n");
    } else {
        for h in &v.in_flight {
            out.push_str(&format!(
                "  in flight: pid {} {} for {} s{}\n",
                h.pid,
                h.class,
                n(h.since_secs),
                if h.alive {
                    ""
                } else {
                    " (exited; reaped on next call)"
                }
            ));
        }
    }
    if let Some(rl) = &v.rate_limit {
        out.push_str(&format!("  GitHub snapshot: {} s old\n", n(rl.age_secs)));
        for (k, r) in &rl.resources {
            out.push_str(&format!(
                "    {:<8} {}/{} left, resets {}\n",
                k, r.remaining, r.limit, r.reset
            ));
        }
    } else {
        out.push_str("  GitHub snapshot: none yet (fetched before the next API call)\n");
    }
    out.push_str(&format!(
        "  calls since snapshot: {}\n",
        v.calls_since_refresh
    ));
    if !v.recent.is_empty() {
        out.push_str("  recent audit records:\n");
        for r in &v.recent {
            let mut line = format!(
                "    {} {:<8} {:<10} {}",
                s(&r["et"]),
                s(&r["event"]),
                s(&r["class"]),
                s(&r["command"])
            );
            if let Some(rc) = r.get("rc") {
                line.push_str(&format!(" rc={rc}"));
            }
            if let Some(d) = r.get("detail").and_then(Value::as_str) {
                line.push_str(&format!(" ({d})"));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// Accounts with a state or cooldown file in `dir`, sorted.
///
/// A missing directory is an empty, certain answer, because status creates nothing and a host
/// where nothing has run yet has no accounts. Anything else that stops the listing — a regular
/// file standing where the directory belongs, permissions gone wrong, an entry that can't be
/// read — is an error, as it already is for the alias extensions. Answering empty there would
/// leave `--all` reporting a complete-looking `[]` from the diagnostic somebody runs when the
/// state directory is exactly what's wrong. A cooldown file alone counts too, since that record
/// is the one designed to survive a damaged state file, and hiding the account would hide the
/// pause with it.
pub fn accounts(dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // A dangling link lists as NotFound too, and it isn't a host where nothing has run.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !state::is_dangling(dir) => {
            return Ok(Vec::new())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "cannot list {}: it is a symbolic link whose target is missing",
                dir.display()
            ))
        }
        Err(e) => return Err(format!("cannot list {}: {e}", dir.display())),
    };
    let mut out = std::collections::BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().to_string();
        let account = name
            .strip_suffix(".json")
            .or_else(|| name.strip_suffix(".cooldown"));
        if let Some(account) = account.filter(|a| state::valid_account(a)) {
            out.insert(account.to_string());
        }
    }
    Ok(out.into_iter().collect())
}
