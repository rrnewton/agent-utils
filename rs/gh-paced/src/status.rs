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

/// One number as status shows it, rounded at `scale` where that
/// arithmetic holds. A hand-edited state can put a bucket level at
/// `-1e307` and a recovery block at the maximum, where multiplying
/// first overflowed: JSON printed `null` for the level and the
/// wait alike, and the text called the next slot "now" for a class
/// whose paced call refuses. A value that large is already whole
/// at this grain, and a wait past the maximum itself — a level at
/// `-f64::MAX` refilling slowly — shows as the maximum rather
/// than as no wait at all.
fn shown(value: f64, scale: f64, round: fn(f64) -> f64) -> f64 {
    if !value.is_finite() {
        return f64::MAX.copysign(value);
    }
    let scaled = value * scale;
    if scaled.is_finite() {
        round(scaled) / scale
    } else {
        value
    }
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
            level: shown(b.level, 100.0, f64::round),
            burst: limits.burst,
            per_minute: limits.per_minute,
            hour_used: b.hour_used(),
            per_hour: limits.per_hour,
            halved: halve,
            blocked_until: b
                .blocked_until
                .filter(|t| *t > now)
                .map(|t| human(t, now, cfg.display_tz)),
            next_slot_secs: shown(
                b.bucket_wait(limits, 1).max(b.hour_wait(limits, 1, now)),
                10.0,
                f64::ceil,
            ),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str, state: &str, audit: &str) -> (std::path::PathBuf, Paths, Config) {
        let dir =
            std::env::temp_dir().join(format!("gh-paced-status-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let config = dir.join("c.json");
        std::fs::write(
            &config,
            r#"{"display_tz":"UTC","read":{"per_minute":0.12345678901234567}}"#,
        )
        .expect("config");
        let (cfg, warnings) = Config::load(Some(&config), true, &|_| None).expect("load");
        assert!(warnings.is_empty(), "{warnings:?}");
        let paths = Paths::new(dir.clone(), "acct");
        std::fs::write(paths.state(), state).expect("state");
        std::fs::write(paths.audit(), audit).expect("audit");
        (dir, paths, cfg)
    }

    /// Status whole, as exact bytes in both renderings.
    ///
    /// Nothing pinned this order before, since the CLI tests
    /// parse the JSON back into a `Value`, where key order can't
    /// be seen. The typed structs above were meant to fix it
    /// against preserved order, and an ulp still moved the rate
    /// inside them by build. The fixture arrives shuffled everywhere it
    /// can be — state keys, buckets, resources, an audit line —
    /// with a `per_minute` spelled to seventeen digits, so the
    /// paced class order, the field order, the sorted resources
    /// and audit keys and `0.12345678901234566` all have to stand
    /// together for this to pass in the combined run.
    #[test]
    fn status_prints_the_same_bytes_in_either_build() {
        let now = 1_790_000_000.0;
        let state = format!(
            r#"{{"calls_since_refresh":7,"rate_limit":{{"resources":{{"search":{{"reset":{},"remaining":30,"limit":30}},"core":{{"limit":5000,"remaining":4000,"reset":{}}},"graphql":{{"limit":5000,"remaining":5000,"reset":{}}},"zzz":{{"limit":1,"remaining":1,"reset":1}}}},"fetched_at":{}}},"cooldown":{{"command":"api POST x","reason":"429","set_at":{now},"until":{}}},"in_flight":[{{"since":{},"class":"write","nonce":"n","start_ticks":1,"pid":0}}],"buckets":{{"write":{{"blocked_until":{},"window":[],"updated":{now},"level":0}},"read":{{"window":[[{},3]],"updated":{now},"level":2.5}}}},"version":1}}"#,
            now + 3600.0,
            now + 3600.0,
            now + 3600.0,
            now - 60.0,
            now + 900.0,
            now - 90.0,
            now + 600.0,
            now - 60.0
        );
        let audit = "{\"z\":1,\"rc\":-0,\"et\":\"E\",\"event\":\"exit\",\"class\":\"read\",\"command\":\"api GET user\",\"a\":{\"y\":2,\"b\":0.12345678901234567}}\n";
        let (dir, paths, cfg) = fixture("bytes", &state, audit);
        let mut v = report(&paths, &cfg, now).expect("report");
        v.state_file = "STATE".into();
        assert_eq!(
            serde_json::to_string(&v).unwrap(),
            r#"{"account":"acct","state_file":"STATE","classes":{"read":{"level":2.5,"burst":10.0,"per_minute":0.12345678901234566,"hour_used":3,"per_hour":500,"halved":false,"blocked_until":null,"next_slot_secs":0.0},"search":{"level":2.0,"burst":2.0,"per_minute":5.0,"hour_used":0,"per_hour":150,"halved":false,"blocked_until":null,"next_slot_secs":0.0},"write":{"level":0.0,"burst":1.0,"per_minute":2.0,"hour_used":0,"per_hour":30,"halved":false,"blocked_until":"14:23 UTC","next_slot_secs":600.0},"git_credential":{"level":1.0,"burst":1.0,"per_minute":6.0,"hour_used":0,"per_hour":120,"halved":false,"blocked_until":null,"next_slot_secs":0.0}},"in_flight":[{"pid":0,"class":"write","since_secs":90.0,"alive":false}],"cooldown":{"remaining_secs":900.0,"until":"14:28 UTC","reason":"429","command":"api POST x"},"rate_limit":{"age_secs":60.0,"resources":{"core":{"remaining":4000,"limit":5000,"reset":"15:13 UTC"},"graphql":{"remaining":5000,"limit":5000,"reset":"15:13 UTC"},"search":{"remaining":30,"limit":30,"reset":"15:13 UTC"}}},"calls_since_refresh":7,"recent":[{"a":{"b":0.12345678901234566,"y":2},"class":"read","command":"api GET user","et":"E","event":"exit","rc":0,"z":1}]}"#
        );
        // The pretty document the command prints carries the
        // same order, since one serializer walks the same structs.
        let pretty = serde_json::to_string_pretty(&v).unwrap();
        let at = |key: &str| {
            pretty
                .find(key)
                .unwrap_or_else(|| panic!("{key} in {pretty}"))
        };
        assert!(
            at("\"account\"") < at("\"classes\"")
                && at("\"read\"") < at("\"search\"")
                && at("\"search\"") < at("\"write\"")
                && at("\"write\"") < at("\"git_credential\"")
                && at("\"level\"") < at("\"per_minute\"")
                && at("\"per_minute\"") < at("\"next_slot_secs\"")
                && at("\"in_flight\"") < at("\"cooldown\"")
                && at("\"cooldown\"") < at("\"rate_limit\"")
                && at("\"core\"") < at("\"graphql\"")
                && at("\"calls_since_refresh\"") < at("\"recent\""),
            "{pretty}"
        );
        assert_eq!(
            render(&v),
            "gh-paced status for account acct\n  state file: STATE\n  COOLDOWN: 900.0 s left (until 14:28 UTC) after 429 on `api POST x`\n  class           tokens/burst   rate        last hour  next slot\n  read               2.5/10.0    0.12345678901234566/min     3/500   now\n  search             2.0/2.0        5.0/min     0/150   now\n  write              0.0/1.0        2.0/min     0/30    in 600.0 s  (blocked after state recovery until 14:23 UTC)\n  git_credential     1.0/1.0        6.0/min     0/120   now\n  in flight: pid 0 write for 90.0 s (exited; reaped on next call)\n  GitHub snapshot: 60.0 s old\n    core     4000/5000 left, resets 15:13 UTC\n    graphql  5000/5000 left, resets 15:13 UTC\n    search   30/30 left, resets 15:13 UTC\n  calls since snapshot: 7\n  recent audit records:\n    E exit     read       api GET user rc=0\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hand-edited state at the edge of the range. Rounding the
    /// level and the wait used to overflow first, so JSON showed
    /// `null` and the text said the next slot was now for a class
    /// whose paced call refuses. A cooldown at `1e308` also keeps
    /// its own value now, where the old rewrite turned it into the
    /// maximum and therefore into no end time.
    #[test]
    fn a_huge_level_or_block_still_shows_a_wait() {
        let now = 1_790_000_000.0;
        for (tag, state) in [
            ("neg", format!(r#"{{"version":1,"buckets":{{"search":{{"level":-1e307,"updated":{now}}}}}}}"#)),
            ("max", format!(r#"{{"version":1,"buckets":{{"read":{{"level":-1.7976931348623157e308,"updated":{now}}},"git_credential":{{"level":1,"updated":{now},"blocked_until":1.7976931348623157e308}}}},"cooldown":{{"until":1e308,"set_at":1,"reason":"r","command":"c"}}}}"#)),
            ("noend", r#"{"version":1,"buckets":{},"cooldown":{"until":1.7976931348623157e308,"set_at":1,"reason":"r","command":"c"}}"#.to_string()),
        ] {
            let (dir, paths, cfg) = fixture(tag, &state, "");
            let mut v = report(&paths, &cfg, now).expect("report");
            v.state_file = "STATE".into();
            let json = serde_json::to_string(&v).unwrap();
            let text = render(&v);
            let (shown, said) = match tag {
                "neg" => (
                    r#""search":{"level":-1e+307,"burst":2.0,"per_minute":5.0,"hour_used":0,"per_hour":150,"halved":false,"blocked_until":null,"next_slot_secs":1.2000000000000001e+308}"#,
                    "search          -1e+307/2.0        5.0/min     0/150   in 1.2000000000000001e+308 s\n",
                ),
                "max" => (
                    r#""cooldown":{"remaining_secs":1e+308,"until":"a time too far off to show","reason":"r","command":"c"}"#,
                    "  COOLDOWN: 1e+308 s left (until a time too far off to show) after r on `c`\n",
                ),
                _ => (
                    r#""cooldown":{"remaining_secs":null,"until":"no end time","reason":"r","command":"c"}"#,
                    "  COOLDOWN: no end time, after r on `c`;",
                ),
            };
            assert!(json.contains(shown), "{tag}: {json}");
            assert!(text.contains(said), "{tag}: {text}");
            if tag == "max" {
                // A level at -MAX refilling slowly waits past the
                // maximum, and a recovery block there waits to it.
                // Neither is "now", in either rendering.
                assert!(
                    json.contains(
                        r#""read":{"level":-1.7976931348623157e+308,"burst":10.0,"per_minute":0.12345678901234566,"hour_used":0,"per_hour":500,"halved":false,"blocked_until":null,"next_slot_secs":1.7976931348623157e+308}"#
                    ),
                    "{json}"
                );
                assert!(
                    json.contains(
                        r#""git_credential":{"level":1.0,"burst":1.0,"per_minute":6.0,"hour_used":0,"per_hour":120,"halved":false,"blocked_until":"a time too far off to show","next_slot_secs":1.7976931348623157e+308}"#
                    ),
                    "{json}"
                );
                assert!(
                    text.contains("in 1.7976931348623157e+308 s  (blocked after state recovery"),
                    "{text}"
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
