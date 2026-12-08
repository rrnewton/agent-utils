//! Antigravity (`agy`): plan usage from `agy usage --json`. Free: no model call, no session.
//!
//! `agy usage --json` reports each model group's 5-hour and weekly buckets as a remaining fraction
//! (`0.0..=1.0`) and an RFC 3339 reset timestamp. Untouched buckets carry the Unix epoch
//! (`1970-01-01T00:00:00Z`) as their reset time, which is normalized to `None`.
//!
//! To avoid spawning `agy` on hosts with no Antigravity login, the probe is skipped when
//! `$AGY_CONFIG_DIR/antigravity-oauth-token` (default `~/.gemini/antigravity-cli`) is absent or
//! empty, unless `AGENT_USAGE_AGY_PROBE=always`.

use crate::model::{valid_pct, Meter, Sample, Status};
use crate::paths::{agy_dir, Env};
use crate::timefmt::parse_iso8601;
use serde_json::Value;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long to wait for `agy usage --json`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Whether a stored Antigravity login is present on disk, and why not.
pub fn login_kind(dir: &Path) -> Result<&'static str, String> {
    let token_path = dir.join("antigravity-oauth-token");
    match std::fs::metadata(&token_path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => Ok("oauth"),
        Ok(_) => Err(format!(
            "Antigravity OAuth token file {} is empty",
            token_path.display()
        )),
        Err(_) => Err(format!("no Antigravity login in {}", token_path.display())),
    }
}

/// Convert an `agy` window identifier (`"5h"`, `"weekly"`, `"7d"`, `"<N>m"`) into minutes.
pub fn parse_window_mins(window: Option<&str>) -> Option<i64> {
    let raw = window?.trim();
    match raw {
        "5h" => return Some(300),
        "weekly" | "7d" => return Some(10_080),
        _ => {}
    }
    if let Some(d) = raw.strip_suffix('d') {
        return d.parse::<i64>().ok().and_then(|n| n.checked_mul(1_440));
    }
    if let Some(h) = raw.strip_suffix('h') {
        return h.parse::<i64>().ok().and_then(|n| n.checked_mul(60));
    }
    if let Some(m) = raw.strip_suffix('m') {
        return m.parse::<i64>().ok();
    }
    None
}

fn window_slug(window: Option<&str>, mins: Option<i64>) -> String {
    match mins {
        Some(300) => "5h".into(),
        Some(10_080) => "weekly".into(),
        Some(m) if m % 1_440 == 0 => format!("{}d", m / 1_440),
        Some(m) if m % 60 == 0 => format!("{}h", m / 60),
        Some(m) => format!("{m}m"),
        None => window
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("window")
            .to_string(),
    }
}

fn window_label(window: Option<&str>, mins: Option<i64>) -> String {
    match mins {
        Some(300) => "5-hour window".into(),
        Some(10_080) => "weekly window".into(),
        _ => format!("{} window", window_slug(window, mins)),
    }
}

fn meter_id(raw_id: Option<&str>, window: Option<&str>, mins: Option<i64>) -> String {
    let slug = window_slug(window, mins);
    match raw_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            if let Some(rest) = id.strip_prefix("gemini-") {
                let tail = if rest.is_empty() { slug.as_str() } else { rest };
                format!("agy:{tail}")
            } else if let Some((prefix, rest)) = id.split_once('-') {
                let tail = if rest.is_empty() { slug.as_str() } else { rest };
                format!("{prefix}:{tail}")
            } else {
                format!("agy:{id}")
            }
        }
        None => format!("agy:{slug}"),
    }
}

/// Convert `remaining_fraction` (typically `0.0..=1.0`) to percent used (`0.0..=200.0`), rounded to
/// two decimal places so values like `0.8613` remaining read cleanly as `13.87` used (`86.13` left).
fn used_pct_from_remaining_fraction(remaining_fraction: f64) -> Option<f64> {
    if !remaining_fraction.is_finite() || remaining_fraction > 1.0 + 1e-9 {
        return None;
    }
    let raw = (1.0 - remaining_fraction) * 100.0;
    let rounded = (raw * 100.0).round() / 100.0;
    let clamped = if rounded <= 0.0 && rounded > -1e-6 {
        0.0
    } else {
        rounded
    };
    valid_pct(clamped).then_some(clamped)
}

/// Meters from an `agy usage --json` reply.
///
/// The reply wraps groups under `command.data.groups` (a bare top-level `groups` array is also
/// accepted). Missing or out-of-range `remaining_fraction` fails the whole parse so unknown
/// headroom never reads as zero.
pub fn parse_usage(body: &str) -> Result<Vec<Meter>, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|e| format!("agy usage reply is not JSON: {e}"))?;
    if !value.is_object() {
        return Err("agy usage reply is not an object".into());
    }
    if let Some(status) = value.get("status").and_then(Value::as_str) {
        if !status.eq_ignore_ascii_case("SUCCESS") {
            let detail = value
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| value.get("response").and_then(Value::as_str))
                .unwrap_or(status);
            return Err(format!("agy usage status {status}: {detail}"));
        }
    }
    let groups = value
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .or_else(|| value.get("groups"))
        .and_then(Value::as_array)
        .ok_or("agy usage reply has no groups")?;

    let mut meters = Vec::new();
    for group in groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity");
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let mut group_meters = Vec::new();
        for bucket in buckets {
            let raw_id = bucket.get("id").and_then(Value::as_str);
            let window = bucket.get("window").and_then(Value::as_str);
            let mins = parse_window_mins(window);
            let id = meter_id(raw_id, window, mins);
            let used_pct = bucket
                .get("remaining_fraction")
                .and_then(Value::as_f64)
                .and_then(used_pct_from_remaining_fraction)
                .ok_or_else(|| format!("agy bucket {id} has no valid remaining_fraction"))?;
            let resets_at = bucket
                .get("reset_time")
                .and_then(Value::as_str)
                .and_then(parse_iso8601)
                // Untouched buckets report 1970-01-01T00:00:00Z (Unix epoch 0).
                .filter(|&ts| ts > 0);
            let label = format!("{group_name} {}", window_label(window, mins));
            if meters.iter().any(|m: &Meter| m.id == id)
                || group_meters.iter().any(|m: &Meter| m.id == id)
            {
                continue;
            }
            group_meters.push(Meter {
                id,
                label,
                used_pct,
                resets_at,
                window_mins: mins,
            });
        }
        // Order shorter windows before longer ones inside each group (5h before weekly), matching
        // Claude and Codex meter order.
        group_meters.sort_by_key(|m| m.window_mins.unwrap_or(i64::MAX));
        meters.extend(group_meters);
    }

    if meters.is_empty() {
        return Err("agy usage reply carried no buckets".into());
    }
    Ok(meters)
}

/// Failure from running `agy usage --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// No active account session (`Please sign in...`).
    Unavailable(String),
    /// Binary missing, timed out, or exited with another error.
    Error(String),
}

fn read_bounded(mut reader: impl Read, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let keep = limit.saturating_sub(out.len()).min(n);
                out.extend_from_slice(&buf[..keep]);
                if out.len() >= limit {
                    // Continue draining to avoid blocking the child on a full pipe.
                }
            }
        }
    }
    out
}

fn stop_group(child: &mut std::process::Child) {
    let pgid = child.id() as libc::pid_t;
    // SAFETY: getpgrp(2) has no preconditions.
    let own_pgid = unsafe { libc::getpgrp() };
    let can_signal = pgid > 1 && pgid != own_pgid;
    let waited = |child: &mut std::process::Child, ms: u64| {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };
    if can_signal {
        // SAFETY: pgid is verified > 1, != own_pgid, and created with process_group(0).
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        if !waited(child, 1_000) {
            // SAFETY: as above.
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
        }
    } else {
        let _ = child.kill();
    }
    let _ = child.wait();
    if can_signal {
        // SAFETY: reap stragglers in the dedicated child process group.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
}

fn first_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

/// Run `agy usage --json` and return stdout on success.
pub fn probe_cli(binary: &str, timeout: Duration) -> Result<String, ProbeError> {
    let mut child = Command::new(binary)
        .args(["usage", "--json"])
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ProbeError::Error(format!("cannot start {binary} usage: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProbeError::Error("no agy stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ProbeError::Error("no agy stderr".into()))?;

    let out_handle = std::thread::spawn(move || read_bounded(stdout, MAX_STDOUT_BYTES));
    let err_handle = std::thread::spawn(move || read_bounded(stderr, MAX_STDERR_BYTES));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                stop_group(&mut child);
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(ProbeError::Error(format!(
                    "waiting for {binary} usage: {e}"
                )));
            }
        }
    };

    let Some(status) = status else {
        stop_group(&mut child);
        let _ = out_handle.join();
        let _ = err_handle.join();
        return Err(ProbeError::Error(format!(
            "{binary} usage timed out after {}s",
            timeout.as_secs()
        )));
    };

    let out_bytes = out_handle.join().unwrap_or_default();
    let err_bytes = err_handle.join().unwrap_or_default();
    if !status.success() {
        let msg = {
            let e = first_line(&err_bytes);
            if !e.is_empty() {
                e
            } else {
                first_line(&out_bytes)
            }
        };
        let detail = if msg.is_empty() {
            format!("{binary} usage exited with status {}", status)
        } else {
            msg
        };
        if detail.to_ascii_lowercase().contains("sign in") {
            return Err(ProbeError::Unavailable(detail));
        }
        return Err(ProbeError::Error(detail));
    }

    String::from_utf8(out_bytes)
        .map_err(|e| ProbeError::Error(format!("{binary} usage stdout is not UTF-8: {e}")))
}

/// Read Antigravity's plan usage now.
pub fn read(env: Env, now: i64) -> Sample {
    let started = Instant::now();
    let mut sample = match agy_dir(env) {
        Err(e) => {
            let mut s = Sample::new("agy", now, Status::Error);
            s.detail = Some(e);
            s
        }
        Ok(dir) => read_plan(env, &dir, now),
    };
    sample.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    sample
}

fn read_plan(env: Env, dir: &Path, now: i64) -> Sample {
    let forced = env("AGENT_USAGE_AGY_PROBE").is_some_and(|v| v == "always");
    if !forced {
        if let Err(why) = login_kind(dir) {
            let mut s = Sample::new("agy", now, Status::Unavailable);
            s.source = Some("none".into());
            s.detail = Some(why);
            return s;
        }
    }
    let binary = env("AGENT_USAGE_AGY_BIN").unwrap_or_else(|| "agy".to_string());
    let probed = probe_cli(&binary, PROBE_TIMEOUT);
    if let Ok(body) = &probed {
        crate::paths::save_raw(env, "agy-usage", now, body);
    }
    match probed {
        Ok(body) => match parse_usage(&body) {
            Ok(meters) => {
                let mut s = Sample::new("agy", now, Status::Ok);
                s.source = Some("agy-usage".into());
                s.meters = meters;
                s
            }
            Err(e) => {
                let mut s = Sample::new("agy", now, Status::Error);
                s.source = Some("agy-usage".into());
                s.detail = Some(e);
                s
            }
        },
        Err(ProbeError::Unavailable(e)) => {
            let mut s = Sample::new("agy", now, Status::Unavailable);
            s.source = Some("agy-usage".into());
            s.detail = Some(e);
            s
        }
        Err(ProbeError::Error(e)) => {
            let mut s = Sample::new("agy", now, Status::Error);
            s.source = Some("agy-usage".into());
            s.detail = Some(e);
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture_groups_and_epoch_reset() {
        let body = include_str!("../tests/fixtures/agy-usage.json");
        let meters = parse_usage(body).unwrap();
        let ids: Vec<_> = meters.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["agy:5h", "agy:weekly", "3p:5h", "3p:weekly"]);

        assert_eq!(meters[0].label, "Gemini Models 5-hour window");
        assert_eq!(meters[0].used_pct, 8.0);
        assert_eq!(meters[0].window_mins, Some(300));
        assert_eq!(meters[0].resets_at, parse_iso8601("2026-12-08T18:33:36Z"));

        assert_eq!(meters[1].label, "Gemini Models weekly window");
        assert_eq!(meters[1].used_pct, 13.87);
        assert_eq!(meters[1].window_mins, Some(10_080));
        assert_eq!(meters[1].resets_at, parse_iso8601("2026-12-14T17:33:36Z"));

        // Untouched bucket reports 1970-01-01T00:00:00Z, normalized to None.
        assert_eq!(meters[2].label, "Claude and GPT models 5-hour window");
        assert_eq!(meters[2].used_pct, 0.0);
        assert_eq!(meters[2].resets_at, None);

        assert_eq!(meters[3].label, "Claude and GPT models weekly window");
        assert_eq!(meters[3].used_pct, 0.29);
        assert_eq!(meters[3].resets_at, parse_iso8601("2026-12-14T23:28:24Z"));
    }

    #[test]
    fn rejects_missing_or_invalid_buckets() {
        assert!(parse_usage("not json").is_err());
        assert!(parse_usage("{}").is_err());
        assert!(parse_usage(r#"{"status":"ERROR","response":"boom"}"#).is_err());
        assert!(parse_usage(r#"{"command":{"data":{"groups":[]}}}"#).is_err());
        assert!(parse_usage(
            r#"{"command":{"data":{"groups":[{"name":"G","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":1.5}]}]}}}"#
        )
        .is_err());
        assert!(parse_usage(
            r#"{"command":{"data":{"groups":[{"name":"G","buckets":[{"id":"gemini-weekly","window":"weekly"}]}]}}}"#
        )
        .is_err());
    }

    #[test]
    fn login_kinds() {
        let dir = std::env::temp_dir().join(format!("agent-usage-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(login_kind(&dir).is_err());
        std::fs::write(dir.join("antigravity-oauth-token"), "").unwrap();
        assert!(login_kind(&dir).unwrap_err().contains("empty"));
        std::fs::write(dir.join("antigravity-oauth-token"), "token-bytes").unwrap();
        assert_eq!(login_kind(&dir), Ok("oauth"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn window_mins_parsing() {
        assert_eq!(parse_window_mins(Some("5h")), Some(300));
        assert_eq!(parse_window_mins(Some("weekly")), Some(10_080));
        assert_eq!(parse_window_mins(Some("7d")), Some(10_080));
        assert_eq!(parse_window_mins(Some("24h")), Some(1_440));
        assert_eq!(parse_window_mins(Some("30m")), Some(30));
        assert_eq!(parse_window_mins(None), None);
    }
}
