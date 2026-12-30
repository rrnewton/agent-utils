//! `farmd fleet <view> --human`: the JSON views of [`crate::fleet`] as tables
//! for a terminal. Reads the reply only, so a remote server's answer renders
//! the same as a local one, and a field an older server doesn't send is `-`.

use serde_json::Value;

const HOUR_MS: u64 = 3_600_000;

/// The view as text. `summary` has its own renderer.
pub(crate) fn text(view: &str, v: &Value) -> Result<String, String> {
    match view {
        "summary" => crate::fleet::summary_text(v),
        "now" => Ok(now(v)),
        "machines" => Ok(machines(v)),
        "load" => Ok(load(v)),
        "jobs" => Ok(jobs(v)),
        other => Err(format!("bad-view: {other} has no table form")),
    }
}

/// Text from workers and submitters must not drive the terminal.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn string(v: &Value) -> String {
    v.as_str().map_or_else(|| "-".to_string(), clean)
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn count(v: &Value) -> String {
    v.as_u64()
        .map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn gib(bytes: u64) -> String {
    let g = bytes as f64 / f64::from(1u32 << 30);
    if g < 10.0 {
        format!("{g:.1}")
    } else {
        format!("{g:.0}")
    }
}

/// `used/total GB`, or `-` when either side is unknown.
fn gib_pair(part: Option<u64>, whole: Option<u64>) -> String {
    match (part, whole) {
        (Some(p), Some(w)) => format!("{}/{} GB", gib(p), gib(w)),
        _ => "-".to_string(),
    }
}

/// `free/total GB`; the free amount alone when the total isn't reported.
fn free_of(free: &Value, total: &Value) -> String {
    match (free.as_u64(), total.as_u64()) {
        (Some(f), Some(t)) => gib_pair(Some(f), Some(t)),
        (Some(f), None) => format!("{} GB", gib(f)),
        _ => "-".to_string(),
    }
}

fn cores(millicores: u64) -> String {
    if millicores % 1000 == 0 {
        (millicores / 1000).to_string()
    } else {
        format!("{:.1}", millicores as f64 / 1000.0)
    }
}

fn percent(v: &Value) -> String {
    v.as_f64()
        .map_or_else(|| "-".to_string(), |p| format!("{p:.0}%"))
}

fn ratio(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then_some(100.0 * part as f64 / whole as f64)
}

fn span(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=119 => format!("{s}s"),
        120..=7199 => format!("{}m", s / 60),
        7200..=172_799 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn table(out: &mut String, head: &[&str], rows: &[Vec<String>]) {
    let head: Vec<String> = head.iter().map(|h| h.to_string()).collect();
    let all: Vec<&Vec<String>> = std::iter::once(&head).chain(rows).collect();
    let widths: Vec<usize> = (0..head.len())
        .map(|c| all.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    for r in all {
        let cells: Vec<String> = r
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
}

fn state(w: &Value) -> &'static str {
    let is = |key: &str| w[key].as_bool() == Some(true);
    if !is("online") {
        "offline"
    } else if is("paused") {
        "paused"
    } else if is("working") {
        "working"
    } else {
        "idle"
    }
}

/// The same things the fleet page's warning sign lists.
fn warnings(w: &Value, now: u64) -> Vec<String> {
    let mut lines = Vec::new();
    if w["online"].as_bool() != Some(true) {
        lines.push(match w["last_seen_ms"].as_u64().filter(|t| *t > 0) {
            Some(t) => format!("offline, last seen {} ago", span(now.saturating_sub(t))),
            None => "offline".to_string(),
        });
    }
    if w["paused"].as_bool() == Some(true) {
        lines.push(match w["pause_note"].as_str() {
            Some(note) => format!("paused: {note}"),
            None => "paused by a pause file or desktop policy".to_string(),
        });
    }
    if let Some(reason) = w["budget_reason"].as_str().filter(|r| *r != "desktop-idle") {
        let budget = w["budget_percent"]
            .as_u64()
            .map_or_else(String::new, |p| format!(" ({p}% budget)"));
        lines.push(format!("desktop budget policy: {reason}{budget}"));
    }
    if w["cuda_probe_status"].as_str() == Some("failed") {
        lines.push("CUDA probe failed; GPU jobs are gated off".to_string());
    }
    let image = &w["image"];
    match image["state"].as_str() {
        Some("failed") => lines.push(format!(
            "could not get a job's software: {}",
            image["reason"].as_str().unwrap_or("no reason given")
        )),
        Some(state) => lines.push(format!("job software is {state}")),
        None => {}
    }
    lines.extend(
        list(&w["next_steps"])
            .iter()
            .filter_map(Value::as_str)
            .map(String::from),
    );
    lines.iter().map(|l| clean(l)).collect()
}

fn now(v: &Value) -> String {
    let now_ms = number(&v["now_ms"]);
    let l = &v["load"];
    let workers = list(&v["workers"]);
    let in_state = |s: &str| workers.iter().filter(|w| state(w) == s).count();
    let mut out = format!(
        "{} workers online ({} working, {} idle, {} paused), {} offline.\n",
        workers.len() - in_state("offline"),
        in_state("working"),
        in_state("idle"),
        in_state("paused"),
        in_state("offline"),
    );
    out.push_str(&format!(
        "Jobs: {} running ({} foreground, {} background), {} queued ({} foreground, {} background), {} held.\n",
        number(&l["jobs_running"]),
        number(&l["jobs_running_foreground"]),
        number(&l["jobs_running_background"]),
        number(&l["jobs_queued"]),
        number(&l["jobs_queued_foreground"]),
        number(&l["jobs_queued_background"]),
        number(&l["jobs_held"]),
    ));
    out.push_str(&format!(
        "Online total: {}/{} cores allocated ({} foreground, {} background), {} RAM allocated, {} GPU workers, {} of {} declared TFLOPS in use ({} declare it).\n\n",
        cores(number(&l["cpu_allocated_millicores"])),
        cores(number(&l["cpu_millicores"])),
        cores(number(&l["cpu_allocated_foreground_millicores"])),
        cores(number(&l["cpu_allocated_background_millicores"])),
        gib_pair(l["memory_allocated_bytes"].as_u64(), l["memory_bytes"].as_u64()),
        number(&l["gpu_workers"]),
        number(&l["gpu_tflops_allocated"]),
        number(&l["gpu_tflops"]),
        number(&l["gpu_workers_with_tflops"]),
    ));

    let mut rows = Vec::new();
    let mut hardware = Vec::new();
    let mut running = Vec::new();
    for w in workers {
        let u = &w["utilization"];
        let host = &u["host"];
        let farm = &u["farm"];
        let threads = number(&host["threads"]);
        let used = |total: &str, free: &str| {
            let total_bytes = host[total].as_u64();
            gib_pair(
                total_bytes
                    .zip(host[free].as_u64())
                    .map(|(t, f)| t.saturating_sub(f)),
                total_bytes,
            )
        };
        let farm_percent = farm["cpu_millicores"]
            .as_u64()
            .and_then(|m| ratio(m, threads * 1000))
            .map_or_else(|| "-".to_string(), |p| format!("{p:.0}%"));
        let id = string(&w["id"]);
        rows.push(vec![
            id.clone(),
            state(w).to_string(),
            format!("{}/{}", count(&w["jobs_running"]), count(&w["slots"])),
            format!(
                "{}/{}",
                cores(number(&w["cpu_allocated_millicores"])),
                cores(number(&w["cpu_millicores"]))
            ),
            percent(&u["foreground"]),
            percent(&u["background"]),
            farm_percent,
            used("memory_total_bytes", "memory_free_bytes"),
            free_of(&host["memory_free_bytes"], &host["memory_total_bytes"]),
            free_of(&host["disk_free_bytes"], &host["disk_total_bytes"]),
            percent(&u["gpu"]),
            gib_pair(
                w["free_gpu_memory_bytes"].as_u64(),
                w["gpu_memory_bytes"].as_u64(),
            ),
            count(&w["gpu_tflops"]),
            string(&w["cuda_probe_status"]),
        ]);
        hardware.push(vec![
            id.clone(),
            string(&host["cpu_model"]),
            count(&host["threads"]),
            string(&w["gpu_model"]),
            string(&w["self_report"]["version"]),
        ]);
        for j in list(&w["active_jobs"]) {
            running.push(vec![
                id.clone(),
                string(&j["id"]),
                string(&j["category"]),
                string(&j["class"]),
                string(&j["profile"]),
                cores(number(&j["cpu_millicores"])),
                format!("{} GB", gib(number(&j["memory_bytes"]))),
                if j["gpu"].as_bool() == Some(true) {
                    "yes"
                } else {
                    "no"
                }
                .to_string(),
                span(now_ms.saturating_sub(number(&j["started_ms"]))),
                string(&j["label"]),
            ]);
        }
    }
    table(
        &mut out,
        &[
            "worker",
            "state",
            "jobs/slots",
            "cores used/offered",
            "FG CPU",
            "BG CPU",
            "farm CPU",
            "RAM used",
            "RAM free",
            "disk free",
            "GPU",
            "VRAM free",
            "TFLOPS",
            "CUDA",
        ],
        &rows,
    );
    out.push('\n');
    table(
        &mut out,
        &[
            "worker",
            "CPU model",
            "threads",
            "GPU model",
            "farmd version",
        ],
        &hardware,
    );
    out.push_str("\nRunning jobs:\n");
    if running.is_empty() {
        out.push_str("none\n");
    } else {
        table(
            &mut out,
            &[
                "worker", "job", "category", "class", "profile", "cores", "memory", "GPU", "for",
                "label",
            ],
            &running,
        );
    }
    out.push_str("\nWarnings and pause reasons:\n");
    let mut any = false;
    for w in workers {
        for line in warnings(w, now_ms) {
            any = true;
            out.push_str(&format!("{}: {line}\n", string(&w["id"])));
        }
    }
    if !any {
        out.push_str("none\n");
    }
    for (key, what) in [
        ("waiting_for_approval", "Waiting for approval"),
        ("registers_again", "Registers again"),
    ] {
        let names: Vec<String> = list(&v[key]).iter().map(string).collect();
        if !names.is_empty() {
            out.push_str(&format!("{what}: {}\n", names.join(", ")));
        }
    }
    out.push_str("\n24-hour utilization averages: farmd fleet machines --human\n");
    out
}

fn machines(v: &Value) -> String {
    let now_ms = number(&v["now_ms"]);
    let mut rows = Vec::new();
    for m in list(&v["machines"]) {
        // A server older than the figure still sends the samples.
        let a = match &m["average_24h"] {
            Value::Null => crate::fleet::day_average(&m["samples"]),
            sent => sent.clone(),
        };
        let latest = list(&m["samples"]).last().unwrap_or(&Value::Null);
        let alarms: Vec<&str> = ["silent", "backfill_idle", "low_foreground"]
            .into_iter()
            .filter(|k| m["alarms"][*k].as_bool() == Some(true))
            .collect();
        rows.push(vec![
            list(&m["workers"])
                .iter()
                .map(string)
                .collect::<Vec<_>>()
                .join("+"),
            span(now_ms.saturating_sub(number(&m["last_seen_ms"]))),
            format!(
                "{}/{}",
                percent(&latest["foreground"]),
                percent(&latest["background"])
            ),
            percent(&a["foreground"]),
            percent(&a["background"]),
            percent(&a["memory"]),
            percent(&a["disk"]),
            percent(&a["gpu"]),
            count(&a["samples"]),
            if alarms.is_empty() {
                "-".to_string()
            } else {
                alarms.join(",")
            },
        ]);
    }
    let mut out = String::new();
    table(
        &mut out,
        &[
            "machine",
            "seen ago",
            "latest FG/BG",
            "24h FG CPU",
            "24h BG CPU",
            "24h memory",
            "24h disk",
            "24h GPU",
            "samples",
            "alarms",
        ],
        &rows,
    );
    out.push_str("\nAverages are over the one-minute samples recorded in the last 24 hours; a machine that was off adds none.\n");
    out
}

/// What one column of the load history shows for one sample.
type Figure = fn(&Value) -> Option<f64>;

const FIGURES: [(&str, bool, Figure); 9] = [
    ("online", false, |s| s["workers_online"].as_f64()),
    ("working", false, |s| s["workers_working"].as_f64()),
    ("idle", false, |s| s["workers_idle"].as_f64()),
    ("FG cores", true, |s| {
        ratio(
            number(&s["cpu_allocated_foreground_millicores"]),
            number(&s["cpu_millicores"]),
        )
    }),
    ("BG cores", true, |s| {
        ratio(
            number(&s["cpu_allocated_background_millicores"]),
            number(&s["cpu_millicores"]),
        )
    }),
    ("RAM alloc", true, |s| {
        ratio(
            number(&s["memory_allocated_bytes"]),
            number(&s["memory_bytes"]),
        )
    }),
    ("TFLOPS used", false, |s| s["gpu_tflops_allocated"].as_f64()),
    ("running", false, |s| s["jobs_running"].as_f64()),
    ("queued", false, |s| s["jobs_queued"].as_f64()),
];

fn mean(samples: &[&Value], figure: Figure, is_percent: bool) -> String {
    let values: Vec<f64> = samples.iter().filter_map(|s| figure(s)).collect();
    if values.is_empty() {
        return "-".to_string();
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if is_percent {
        format!("{mean:.0}%")
    } else {
        format!("{mean:.1}")
    }
}

fn load(v: &Value) -> String {
    let now_ms = number(&v["now_ms"]);
    let hours = number(&v["window_hours"]);
    let step = if hours <= 24 { 1 } else { 6 };
    let samples = list(&v["samples"]);
    let mut buckets = std::collections::BTreeMap::<u64, Vec<&Value>>::new();
    for s in samples {
        let ago = now_ms.saturating_sub(number(&s["t_ms"])) / (step * HOUR_MS);
        buckets.entry(ago).or_default().push(s);
    }
    let row = |label: String, group: &[&Value]| {
        let mut row = vec![label, group.len().to_string()];
        row.extend(FIGURES.iter().map(|(_, p, f)| mean(group, *f, *p)));
        row
    };
    let mut rows: Vec<_> = buckets
        .iter()
        .rev()
        .map(|(ago, group)| {
            row(
                format!("{}-{}h ago", (ago + 1) * step, ago * step),
                group.as_slice(),
            )
        })
        .collect();
    rows.push(row(
        "whole window".into(),
        &samples.iter().collect::<Vec<_>>(),
    ));
    if let Some(latest) = samples.last() {
        rows.push(row("latest sample".into(), &[latest]));
    }
    let mut head = vec!["period", "samples"];
    head.extend(FIGURES.iter().map(|(name, ..)| *name));
    let mut out = format!(
        "Farm load over the last {hours} hours, averages per {step} h (server samples every {} s).\n",
        number(&v["sample_secs"])
    );
    table(&mut out, &head, &rows);
    out
}

fn tally(name: &Value, row: &Value) -> Vec<String> {
    let hours = |key: &str| {
        row[key]
            .as_f64()
            .map_or_else(|| "-".to_string(), |h| format!("{h:.1}"))
    };
    let took = |key: &str| {
        row["run_ms"][key]
            .as_u64()
            .map_or_else(|| "-".to_string(), span)
    };
    vec![
        string(name),
        count(&row["total"]),
        count(&row["succeeded"]),
        count(&row["failed"]),
        count(&row["cancelled"]),
        count(&row["could_not_run"]),
        count(&row["aborted"]),
        count(&row["queued"]),
        count(&row["running"]),
        hours("cpu_hours"),
        hours("cpu_hours_used"),
        hours("gpu_hours"),
        took("median"),
        took("p95"),
    ]
}

fn jobs(v: &Value) -> String {
    let now_ms = number(&v["now_ms"]);
    let head = |first: &'static str| {
        [
            first,
            "finished",
            "ok",
            "failed",
            "cancelled",
            "couldn't run",
            "aborted",
            "queued",
            "running",
            "CPU h",
            "CPU h used",
            "GPU h",
            "median",
            "p95",
        ]
    };
    let mut out = format!("Finished jobs, last {} hours", number(&v["window_hours"]));
    if let Some(c) = v["category"].as_str() {
        out.push_str(&format!(", category {}", clean(c)));
    }
    out.push_str(".\n\n");
    let groups = |key: &str, name: &str| -> Vec<Vec<String>> {
        list(&v[key]).iter().map(|r| tally(&r[name], r)).collect()
    };
    let mut categories = groups("categories", "category");
    categories.push(tally(&Value::from("overall"), &v["overall"]));
    table(&mut out, &head("category"), &categories);
    out.push('\n');
    table(
        &mut out,
        &head("priority"),
        &groups("priority_classes", "priority_class"),
    );
    let recent: Vec<Vec<String>> = list(&v["recent"])
        .iter()
        .map(|j| {
            vec![
                string(&j["id"]),
                string(&j["state"]),
                string(&j["category"]),
                string(&j["worker"]),
                cores(number(&j["cpu_millicores"])),
                j["run_ms"].as_u64().map_or_else(|| "-".to_string(), span),
                span(now_ms.saturating_sub(number(&j["finished_ms"]))),
                string(&j["label"]),
            ]
        })
        .collect();
    if !recent.is_empty() {
        out.push_str("\nNewest finished jobs:\n");
        table(
            &mut out,
            &[
                "job", "state", "category", "worker", "cores", "ran", "ago", "label",
            ],
            &recent,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_797_000_000_000;

    /// The line starting with `first`, split into words.
    fn words<'a>(out: &'a str, first: &str) -> Vec<&'a str> {
        out.lines()
            .find(|l| l.starts_with(first))
            .unwrap_or_else(|| panic!("no line {first}:\n{out}"))
            .split_whitespace()
            .collect()
    }

    #[test]
    fn now_shows_every_load_figure_and_warning() {
        let reply = json!({"now_ms": NOW, "load": {"jobs_running": 1, "jobs_queued": 2},
        "workers": [
            {"id": "box", "online": true, "working": true, "paused": false, "slots": 4,
             "jobs_running": 1, "cpu_millicores": 8000, "cpu_allocated_millicores": 2000,
             "gpu_memory_bytes": 8u64 << 30, "free_gpu_memory_bytes": 6u64 << 30,
             "gpu_tflops": 105, "gpu_model": "RTX 4080", "cuda_probe_status": "passed",
             "utilization": {"foreground": 16, "background": 40, "gpu": 9,
                "farm": {"cpu_millicores": 4000},
                "host": {"threads": 16, "cpu_model": "Ryzen", "memory_free_bytes": 48u64 << 30,
                    "memory_total_bytes": 64u64 << 30, "disk_free_bytes": 100u64 << 30,
                    "disk_total_bytes": 900u64 << 30}},
             "active_jobs": [{"id": "job-1", "category": "ci", "label": "a\u{1b}[2Jb",
                "cpu_millicores": 2000, "memory_bytes": 1u64 << 30, "started_ms": NOW - 180_000}]},
            {"id": "old", "online": false, "last_seen_ms": NOW - 3 * HOUR_MS},
            {"id": "shut", "online": true, "paused": true, "pause_note": "gaming",
             "utilization": {"host": {"memory_free_bytes": 5u64 << 30}},
             "next_steps": ["Encrypt the drive."]},
        ]});
        let out = text("now", &reply).unwrap();
        assert!(out.starts_with("2 workers online (1 working, 0 idle, 1 paused), 1 offline."));
        assert_eq!(
            words(&out, "box "),
            [
                "box", "working", "1/4", "2/8", "16%", "40%", "25%", "16/64", "GB", "48/64", "GB",
                "100/900", "GB", "9%", "6.0/8.0", "GB", "105", "passed"
            ]
        );
        for want in [
            "Ryzen",
            "RTX 4080",
            "job-1",
            "3m",
            "old: offline, last seen 3h ago",
            "shut: paused: gaming",
            "shut: Encrypt the drive.",
        ] {
            assert!(out.contains(want), "{want}:\n{out}");
        }
        assert!(words(&out, "shut ").contains(&"5.0"), "{out}");
        assert!(!out.contains('\u{1b}'));
    }

    #[test]
    fn machines_show_day_averages_and_alarms() {
        let reply = json!({"now_ms": NOW, "machines": [{"workers": ["a", "b"],
            "last_seen_ms": NOW - 5000, "samples": [{"foreground": 3, "background": 90}],
            "average_24h": {"samples": 7, "foreground": 12.4, "background": 61.0,
                "memory": 30.0, "disk": 77.0, "gpu": null},
            "alarms": {"silent": false, "backfill_idle": true}}]});
        assert_eq!(
            words(&text("machines", &reply).unwrap(), "a+b"),
            [
                "a+b",
                "5s",
                "3%/90%",
                "12%",
                "61%",
                "30%",
                "77%",
                "-",
                "7",
                "backfill_idle"
            ]
        );
    }

    #[test]
    fn an_older_servers_samples_are_averaged_here() {
        let reply = json!({"now_ms": NOW, "machines": [{"workers": ["a"], "last_seen_ms": NOW,
            "samples": [{"foreground": 10, "background": 0, "gpu": null},
                        {"foreground": 30, "background": 50, "gpu": null}]}]});
        assert_eq!(
            words(&text("machines", &reply).unwrap(), "a "),
            ["a", "0s", "30%/50%", "20%", "25%", "-", "-", "-", "2", "-"]
        );
    }

    #[test]
    fn load_averages_each_hour_and_the_window() {
        let sample = |ago: u64, running: u64| {
            json!({"t_ms": NOW - ago, "jobs_running": running, "cpu_millicores": 10_000,
                "cpu_allocated_foreground_millicores": 5000})
        };
        let reply = json!({"now_ms": NOW, "window_hours": 24, "sample_secs": 300,
            "samples": [sample(HOUR_MS + 1, 9), sample(2000, 2), sample(1000, 4)]});
        let out = text("load", &reply).unwrap();
        assert!(words(&out, "2-1h ago").contains(&"9.0"), "{out}");
        assert!(words(&out, "1-0h ago").contains(&"3.0"), "{out}");
        assert!(words(&out, "whole window").contains(&"5.0"), "{out}");
        assert!(words(&out, "latest sample").contains(&"50%"), "{out}");
        let empty = json!({"now_ms": NOW, "window_hours": 24, "samples": []});
        assert!(text("load", &empty).unwrap().contains("whole window"));
    }

    #[test]
    fn jobs_show_categories_priorities_and_recent_jobs() {
        let row = json!({"category": "ci", "priority_class": "foreground-normal", "total": 3,
            "succeeded": 2, "failed": 1, "cpu_hours": 1.25, "cpu_hours_used": null,
            "gpu_hours": 0.0, "run_ms": {"median": 60_000, "p95": 600_000}});
        let reply = json!({"now_ms": NOW, "window_hours": 168, "category": "ci",
            "overall": row, "categories": [row], "priority_classes": [row],
            "recent": [{"id": "job-9", "state": "failed", "worker": "box",
                "run_ms": 5000, "finished_ms": NOW - 60_000, "label": "validate"}]});
        let out = text("jobs", &reply).unwrap();
        assert!(out.starts_with("Finished jobs, last 168 hours, category ci."));
        for want in [
            "overall",
            "foreground-normal",
            "1.2",
            "10m",
            "job-9",
            "validate",
        ] {
            assert!(out.contains(want), "{want}:\n{out}");
        }
    }

    #[test]
    fn an_unknown_view_refuses() {
        assert!(text("nope", &json!({}))
            .unwrap_err()
            .starts_with("bad-view"));
    }
}
