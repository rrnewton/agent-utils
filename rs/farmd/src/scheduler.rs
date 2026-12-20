//! The one client contract every scheduler backend answers (#3008
//! job-farm-prototype; design in
//! `ai_docs/plans/2026-12-13-farmd-scheduler-trait-quarantine.md`).
//!
//! [`Scheduler`] is exactly the farmd client CLI — `submit`, `status`,
//! `queue`, `cancel`, `wait`, `collect` — and nothing else. The
//! hand-rolled pull-worker farm is allowed to exist only behind it, as the
//! dumb reference backend ([`ReferenceScheduler`], a client of the
//! loopback queue server, Unix sockets where those exist), and an
//! HTCondor backend must answer the same
//! six verbs with the same records, states, and named refusals. A caller
//! (the CLI included) may not learn which backend it has from the verbs,
//! flags, or JSON it gets back; a capability only one backend has is
//! either expressed in these records or it does not ship.
//!
//! Provisioning is deliberately outside the trait: `serve`/`worker`/
//! `token`/`identity`/`doctor`/`ping`/`governor`/`unit-templates` start,
//! provision, or diagnose the reference backend (`ping` answers any role
//! and reads no job; the governor is worker-local admission, advertised
//! in the worker record, not a client verb), and `health` is diagnosis
//! beside them, not a seventh verb — uptime, storage, and freshness
//! legitimately differ by backend — where HTCondor has its own
//! daemons, IDTOKENS, and enrollment. Pretending
//! those are one interface would hide the real operational difference.
//! Worker-internal verbs (`claim`, `renew`, `report`, log and blob
//! transfer) are likewise not here: under HTCondor they are the
//! schedd/startd protocol and a file-transfer plugin, not farmd verbs.
//!
//! Responses are the JSON the CLI prints, kept as [`serde_json::Value`]
//! because the records inside (`Job`, `WorkerRecord`, explanations) are
//! already typed and validated where they are acted on, and a second typed
//! envelope per verb would be a second place for the backends to drift.
//! [`Scheduler::collect`] is the exception that acts: it writes a
//! directory, so a backend must verify every hash it writes against the
//! record (the reference does; a CAS backend streams and verifies rather
//! than buffering a large output whole — the trait takes the directory
//! precisely so it can).

use crate::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// The client verbs, in CLI order. The trait below has these methods and
/// no others; a test pins the list against the CLI usage so a seventh
/// client verb cannot appear on one side only.
pub const CLIENT_VERBS: [&str; 6] = ["submit", "status", "queue", "cancel", "wait", "collect"];

/// One scheduler backend, as the farmd client CLI sees it.
///
/// Job ids, states (`queued|running|succeeded|failed|could_not_run|
/// cancelled|aborted`), explanations, and refusal names are farmd's, not
/// the backend's: an HTCondor backend translates cluster/proc ids,
/// `JobStatus`, hold reasons, and schedd errors into them, and keeps the
/// backend id in its own durable mapping, never in a caller-visible
/// record. Idempotent submit (same submitter and key, same body returns
/// the same job; a changed body refuses by name) is part of the contract,
/// not a reference accident — HTCondor does not provide it, so that
/// backend owns the key-to-job record.
pub trait Scheduler {
    /// `farmd submit`: a whole run plus its optional input blob (empty for
    /// `none`). CAS-sized inputs travel as content refs in the record when
    /// that slice lands, not as a bigger blob here.
    fn submit(&self, spec: &SubmitBody, input_blob: &[u8]) -> Result<Value, String>;
    /// `farmd status`: the job record plus why it waits, runs, or ended.
    fn status(&self, job_id: &str) -> Result<Value, String>;
    /// `farmd queue`: every visible job and worker, explanations included.
    /// Pagination (the reference wire's cursors, a collector query) is
    /// backend-internal; the caller gets the whole queue or an error.
    fn queue(&self) -> Result<Value, String>;
    /// `farmd cancel`: queued ends cancelled, running is tombstoned and
    /// stops; already terminal refuses by name.
    fn cancel(&self, job_id: &str) -> Result<Value, String>;
    /// `farmd wait`: poll [`Self::status`] until terminal or
    /// `timeout_ms`, returning the terminal status whatever the state —
    /// the CLI owns the exit code. Provided, not per-backend, so polling,
    /// timeout naming, and terminality cannot differ by backend.
    fn wait(&self, job_id: &str, timeout_ms: u64) -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let body = self.status(job_id)?;
            let state = body["job"]["state"].as_str().unwrap_or("").to_string();
            if !matches!(state.as_str(), "queued" | "running") {
                return Ok(body);
            }
            if Instant::now() >= deadline {
                return Err(format!("wait-timeout: {job_id} still {state}"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    /// `farmd collect`: write `job.json`, `job.log`, and each artifact at
    /// its declared path under `out`, verifying every artifact hash
    /// against the record, and return the summary the CLI prints.
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String>;
}

/// The dumb reference backend: a client of the hand-rolled loopback queue
/// server in `crate::server`, where that module is built. Dumb on purpose — one locked file-per-record
/// queue, pull workers, fenced leases, no wide area, no matchmaking beyond
/// fit and fairness. Its job is to be the executable specification the
/// HTCondor backend is diffed against and the fallback that runs with no
/// external system, not to grow the WAN features HTCondor already has
/// (CCB, encrypted daemon protocol, partitionable slots); see the design
/// note for the line and the spike evidence behind it.
pub struct ReferenceScheduler {
    addr: String,
    token: String,
    server_key: String,
}

impl ReferenceScheduler {
    /// A client of the queue server at `addr`, pinning `server_key` and
    /// authenticating with `token` (read from a private file by the CLI;
    /// tokens never ride argv).
    pub fn new(addr: String, token: String, server_key: String) -> Self {
        Self {
            addr,
            token,
            server_key,
        }
    }
    fn call(&self, verb: &str, body: Value, blob: &[u8]) -> Result<(Value, Vec<u8>), String> {
        request(
            &self.addr,
            &self.server_key,
            Some(&self.token),
            verb,
            body,
            blob,
        )
    }
}

impl Scheduler for ReferenceScheduler {
    fn submit(&self, spec: &SubmitBody, input_blob: &[u8]) -> Result<Value, String> {
        // Have/want on this backend's wire only (HTCondor reads the
        // blob locally): a bundle the server already stores for this
        // submitter is not sent again. The server re-proves the hash;
        // a missing or corrupt stored blob falls back to full bytes.
        // Only git-bundle: any other kind sends its bytes whole, so the
        // server refuses them (e.g. none takes no blob) instead of an
        // empty have/want resubmit silently dropping them.
        if spec.input.kind == "git-bundle" && !input_blob.is_empty() {
            let sha = sha256_hex(input_blob);
            if self.call("have-blob", json!({"sha256": sha}), &[])?.0["have"] == true {
                let mut stored = spec.clone();
                stored.input.blob_sha256 = Some(sha);
                match self.call("submit", serde_json::to_value(&stored).unwrap(), &[]) {
                    Ok(done) => return Ok(done.0),
                    Err(e) if e.contains("blob-missing") || e.contains("blob-hash-mismatch") => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(self
            .call("submit", serde_json::to_value(spec).unwrap(), input_blob)?
            .0)
    }
    fn status(&self, job_id: &str) -> Result<Value, String> {
        Ok(self.call("status", json!({"job_id": job_id}), &[])?.0)
    }
    fn cancel(&self, job_id: &str) -> Result<Value, String> {
        Ok(self.call("cancel", json!({"job_id": job_id}), &[])?.0)
    }
    fn queue(&self) -> Result<Value, String> {
        // The wire paginates by byte-bounded cursors; the CLI shows
        // the whole queue, skipping nothing a prune moved.
        let (mut jobs, mut workers) = (vec![], vec![]);
        let (mut after, mut after_worker) = (0u64, String::new());
        // Until one page exhausts both collections. A collection
        // exhausted earlier keeps its cursor advanced past its last
        // row (below), so later pages neither repeat it nor refuse a
        // row that registered in the meantime.
        loop {
            let (page, _) = self.call(
                "queue",
                json!({"limit": 100,
                       "after_sequence": after,
                       "after_worker": after_worker}),
                &[],
            )?;
            let (page_jobs, page_workers) = (
                page["jobs"].as_array().cloned().unwrap_or_default(),
                page["workers"].as_array().cloned().unwrap_or_default(),
            );
            if page_jobs.is_empty()
                && page_workers.is_empty()
                && (page["next_after_sequence"].is_number()
                    || page["next_after_worker"].is_string())
            {
                return Err("queue page made no progress".into());
            }
            // Rows and cursors must strictly advance: a relayed
            // endpoint repeating a page is refused, not looped on.
            // The one unchanged cursor a genuine server sends is the
            // worker cursor when job rows took the whole byte budget
            // (no worker rows, but job rows arrived).
            let sequences: Vec<u64> = page_jobs
                .iter()
                .filter_map(|j| j["job"]["sequence"].as_u64())
                .collect();
            let ids: Vec<&str> = page_workers
                .iter()
                .filter_map(|w| w["id"].as_str())
                .collect();
            if sequences.len() != page_jobs.len()
                || ids.len() != page_workers.len()
                || sequences.iter().any(|n| *n <= after)
                || sequences.windows(2).any(|w| w[1] <= w[0])
                || ids.iter().any(|id| *id <= after_worker.as_str())
                || ids.windows(2).any(|w| w[1] <= w[0])
            {
                return Err("queue page made no progress: repeated rows".into());
            }
            let (no_workers, had_jobs) = (page_workers.is_empty(), !page_jobs.is_empty());
            let (last_seq, last_id) = (
                sequences.last().copied(),
                ids.last().map(|id| id.to_string()),
            );
            jobs.extend(page_jobs);
            workers.extend(page_workers);
            // No next cursor still advances past the last row seen:
            // leaving it behind makes the server repeat an exhausted
            // collection on every page the other one still needs.
            let jobs_next = page["next_after_sequence"].as_u64();
            match jobs_next {
                Some(n) if n > after && last_seq.is_none_or(|l| n >= l) => after = n,
                Some(_) => return Err("queue page made no progress: job cursor".into()),
                None => {
                    if let Some(l) = last_seq {
                        after = l;
                    }
                }
            }
            let workers_next = page["next_after_worker"].as_str();
            match workers_next {
                Some(w)
                    if w > after_worker.as_str() && last_id.as_deref().is_none_or(|l| w >= l) =>
                {
                    after_worker = w.to_string()
                }
                Some(w) if w == after_worker && no_workers && had_jobs => {}
                Some(_) => return Err("queue page made no progress: worker cursor".into()),
                None => {
                    if let Some(l) = last_id {
                        after_worker = l;
                    }
                }
            }
            if jobs_next.is_none() && workers_next.is_none() {
                break;
            }
        }
        Ok(json!({"jobs": jobs, "workers": workers}))
    }
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String> {
        let body = self.status(job_id)?;
        let job: Job = serde_json::from_value(body["job"].clone()).map_err(|e| e.to_string())?;
        validate_job(&job)?; // record paths are about to drive writes
        if job.id != job_id {
            return Err(format!(
                "record-id-mismatch: asked {job_id}, got {}",
                job.id
            ));
        }
        #[cfg(windows)]
        if let Some(why) = windows_collect_refusal(
            &job.artifacts
                .iter()
                .map(|a| a.path.as_str())
                .collect::<Vec<_>>(),
        ) {
            return Err(why);
        }
        std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
        std::fs::write(
            out.join("job.json"),
            serde_json::to_string_pretty(&job).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        let (_, log) = self.call("get-log", json!({"job_id": job_id, "offset": 0}), &[])?;
        std::fs::write(out.join("job.log"), &log).map_err(|e| e.to_string())?;
        for a in &job.artifacts {
            let (_, bytes) = self.call(
                "get-blob",
                json!({"job_id": job_id, "sha256": a.sha256}),
                &[],
            )?;
            if sha256_hex(&bytes) != a.sha256 {
                return Err(format!(
                    "artifact-hash-mismatch: {} record {}, fetched {}",
                    a.path,
                    a.sha256,
                    sha256_hex(&bytes)
                ));
            }
            atomic_write(&out.join(&a.path), &bytes)?;
        }
        Ok(
            json!({"job": job_id, "state": job.state, "out": out.display().to_string(),
                  "log_bytes": log.len(), "artifacts": job.artifacts, "missing_outputs": job.missing_outputs}),
        )
    }
}

/// Why a declared output can't be written on Windows, when it
/// can't. `safe_output` was written against Unix paths, where a
/// colon is an ordinary character, so it happily passes
/// `C:/elsewhere` — and joining that onto the output directory
/// there doesn't nest it, it replaces the directory altogether. A
/// trailing dot or space is stripped by Windows, which turns
/// `job.json.` into the record collect just wrote, a device name
/// like `NUL` would swallow an artifact while the summary still
/// called the collect a success, and `< > " | ? *` can't appear in
/// a name at all, so meeting one partway through a collect would
/// leave the earlier artifacts standing beside a refusal. A
/// component shaped like an 8.3 short name joins them for a
/// different reason: the filesystem may already be using it as the
/// alias of a longer name, so it isn't reliably a file of its own.
/// The wire keeps its Unix vocabulary; this client refuses the
/// names it can't honour, before it writes anything.
#[cfg(any(windows, test))]
fn windows_output_refusal(path: &str) -> Option<String> {
    for part in path.split('/') {
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && matches!(&stem.as_bytes()[..3], b"COM" | b"LPT")
                && matches!(stem.as_bytes()[3], b'1'..=b'9'));
        if part.contains([':', '<', '>', '"', '|', '?', '*'])
            || part.ends_with(['.', ' '])
            || device
        {
            return Some(format!(
                "output-path-unsupported: {path:?} isn't a name Windows can \
                 hold inside the output directory; collect this job on Linux, \
                 or declare the output under another name"
            ));
        }
        if eight_dot_three_short_name(part) {
            return Some(format!(
                "output-path-unsupported: {path:?} has a component shaped \
                 like an 8.3 short name, which Windows may already be using \
                 as the alias of a longer name (JOB~1.JSO for job.json, \
                 say), so writing it could land on that file instead; \
                 collect this job on Linux, or declare the output under \
                 another name"
            ));
        }
    }
    None
}

/// Whether one path component is shaped like a generated 8.3 short
/// name: a stem of at most eight characters ending in a tilde and a
/// number, beside an extension of at most three or none at all.
///
/// The client refuses the shape rather than predicting which aliases
/// a directory holds. Whether short names exist at all, and which
/// longer name won `~1`, depends on the volume's settings and on what
/// the directory contained when each file arrived. Collect writes
/// `job.json` first, and where short names are on that file commonly
/// answers to `JOB~1.JSO` as well, so an artifact declared under the
/// alias passed the case check — it's a different string — and landed
/// on top of the record. An artifact pair has the same hole in either
/// order, and a short-shaped directory component can alias a longer
/// directory. A directory that already holds unrelated files makes
/// prediction worse, since those aliases aren't in the record at all.
///
/// Only the shape refuses, which keeps an ordinary tilde ordinary.
/// `notes~draft.txt` doesn't end in a number, `verylongname~1.txt` has
/// too long a stem to be an alias, and `backup~1.json` has too long an
/// extension, so all three collect fine. The rule errs on the refusing
/// side where it's unsure — a generated alias never carries a space,
/// say, but a short-shaped name with one still refuses — because the
/// cost is one odd declared name, where the other mistake quietly
/// overwrites a file. Installer directories aren't judged this way,
/// since a person may supply `PROGRA~1` meaning exactly that alias.
#[cfg(any(windows, test))]
fn eight_dot_three_short_name(part: &str) -> bool {
    let (stem, extension) = match part.split_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (part, None),
    };
    if extension.is_some_and(|e| e.is_empty() || e.chars().count() > 3 || e.contains('.')) {
        return false;
    }
    stem.chars().count() <= 8
        && stem.rsplit_once('~').is_some_and(|(_, number)| {
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
        })
}

/// Why a whole collect can't be written on Windows, when it can't.
/// The per-name check above isn't enough on its own, because Windows
/// folds case: `safe_output` rejects the exact strings `job.json`
/// and `job.log`, so an artifact declared as `JOB.JSON` passed every
/// check and landed on top of the record collect had just written,
/// with the summary still calling it a success. The same hole let
/// `Out/a.txt` beside `out/a.txt`, or two artifacts differing only in
/// case, quietly become one file. This is the one place where a
/// server-supplied path drives a client write, so the whole set is
/// judged together — the two names collect writes itself included,
/// ancestors included — and a collision refuses before the output
/// directory is even created. Nothing on the wire changes; this
/// stays a client refusal, as the per-name one already was.
#[cfg(any(windows, test))]
fn windows_collect_refusal(paths: &[&str]) -> Option<String> {
    for path in paths {
        if let Some(why) = windows_output_refusal(path) {
            return Some(why);
        }
    }
    // Collect's own two names first, so a collision with one of them
    // is the one the refusal names.
    let names: Vec<&str> = ["job.json", "job.log"]
        .into_iter()
        .chain(paths.iter().copied())
        .collect();
    let keys: Vec<Vec<String>> = names
        .iter()
        .map(|p| p.split('/').map(windows_case_key).collect())
        .collect();
    for (i, a) in keys.iter().enumerate() {
        for (j, b) in keys.iter().enumerate().skip(i + 1) {
            if path_keys_collide(a, b) {
                return Some(format!(
                    "output-path-unsupported: {:?} and {:?} are one path on \
                     Windows, which folds case, so collecting both would \
                     quietly keep only one of them; collect this job on \
                     Linux, or declare the outputs under names that differ \
                     by more than case",
                    names[i], names[j]
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{windows_collect_refusal, windows_output_refusal};

    #[test]
    fn a_windows_collect_cant_be_sent_outside_its_directory() {
        for path in [
            "C:/elsewhere/token",
            "C:token",
            "out/note.txt:stream",
            "job.json.",
            "job.log ",
            "NUL",
            "out/con.txt",
            "COM1",
            "lpt9.log",
            "out/a<b",
            "out/a>b",
            "out/a\"b",
            "out/a|b",
            "out/a?b",
            "out/a*b",
        ] {
            let err = windows_output_refusal(path).expect(path);
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
        }
        for path in [
            "out/result.json",
            "build/COM10",
            "notes/nulled.txt",
            "a.b/c",
        ] {
            assert_eq!(windows_output_refusal(path), None, "{path}");
        }
    }

    #[test]
    fn a_windows_collect_wont_let_case_aliases_overwrite_each_other() {
        // The record and the log collect writes itself, in every
        // spelling Windows treats as the same name, and a path that
        // needs one of them to be a directory.
        for paths in [
            vec!["JOB.JSON"],
            vec!["Job.Log"],
            vec!["job.JSON/x"],
            vec!["out/ok.txt", "JOB.log"],
        ] {
            let err = windows_collect_refusal(&paths)
                .unwrap_or_else(|| panic!("{paths:?} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(
                err.contains("job."),
                "the refusal names collect's own file: {err}"
            );
        }
        // Artifacts against each other: one file in two spellings, a
        // directory in two spellings, a file where another needs a
        // directory, and case beyond ASCII.
        for paths in [
            vec!["Out/a.txt", "out/a.txt"],
            vec!["out/Result.json", "out/result.JSON"],
            vec!["out", "Out/a.txt"],
            vec!["Out/a.txt", "out"],
            vec!["ä.txt", "Ä.txt"],
            vec!["ſ.txt", "S.txt"],
            vec!["a/b/c", "A/B"],
        ] {
            let err = windows_collect_refusal(&paths)
                .unwrap_or_else(|| panic!("{paths:?} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(err.contains(paths[0]) && err.contains(paths[1]), "{err}");
        }
        // Names that differ by more than case collect fine, a shared
        // directory spelled two ways included: Windows merges the
        // directory, which keeps both files, so refusing it would
        // turn away a collect that would have worked.
        for paths in [
            vec![],
            vec!["out/result.json", "out/build.log"],
            vec!["Out/a.txt", "out/b.txt"],
            vec!["job.json.bak", "jobs/job.log", "JOB/x"],
            vec!["a", "ab/c"],
        ] {
            assert_eq!(windows_collect_refusal(&paths), None, "{paths:?}");
        }
        // A name Windows can't hold still refuses through the set
        // check, so collect has one gate rather than two to keep.
        assert!(windows_collect_refusal(&["out/ok", "NUL"])
            .unwrap()
            .contains("NUL"));
    }

    #[test]
    fn a_windows_collect_wont_write_through_an_8_dot_3_alias() {
        // The record's own alias first, in both spellings Windows
        // treats as one name, then the shapes a generated alias
        // takes elsewhere: nested, extensionless, a number long
        // enough to shorten the prefix, an earlier tilde the prefix
        // kept, and a directory component rather than the file.
        for path in [
            "JOB~1.JSO",
            "job~1.jso",
            "out/JOB~1.JSO",
            "JOB~1",
            "ABCDE~10.TXT",
            "A~LONG~1.TXT",
            "LONGDI~1/a.txt",
        ] {
            let err =
                windows_output_refusal(path).unwrap_or_else(|| panic!("{path} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(err.contains("8.3 short name"), "{err}");
        }
        // JOB~1.JSO on its own is the sharp case, since the record
        // it can alias isn't an artifact and doesn't differ from it
        // by case. Artifact pairs refuse in either order too, as
        // does a short-shaped directory beside the longer directory
        // it can alias, so nothing here depends on which file
        // arrives first.
        for paths in [
            vec!["JOB~1.JSO"],
            vec!["longfilename.txt", "LONGFI~1.TXT"],
            vec!["LONGFI~1.TXT", "longfilename.txt"],
            vec!["longdirname/a.txt", "LONGDI~1/b.txt"],
        ] {
            let err = windows_collect_refusal(&paths)
                .unwrap_or_else(|| panic!("{paths:?} should refuse"));
            assert!(err.starts_with("output-path-unsupported:"), "{err}");
            assert!(err.contains("8.3 short name"), "{err}");
        }
        // An ordinary tilde stays ordinary. None of these can be a
        // generated alias: the tilde doesn't end the stem in a
        // number, or the stem, extension, or dotted tail is longer
        // than a short name allows.
        for path in [
            "notes~draft.txt",
            "a~b.txt",
            "~backup.txt",
            "file~.txt",
            "file~1a.txt",
            "verylongname~1.txt",
            "backup~1.json",
            "a~1.tar.gz",
            "out/notes~1.json",
        ] {
            assert_eq!(windows_output_refusal(path), None, "{path}");
            assert_eq!(windows_collect_refusal(&[path]), None, "{path}");
        }
    }
}
