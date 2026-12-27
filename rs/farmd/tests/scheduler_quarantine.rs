//! The scheduler contract (exact client verbs, one `wait` for every
//! backend) and the upload boundary (untrusted never writes the CAS, one
//! quarantined arrival, verified before promotion).

// Not on Windows: the quarantine and manifest halves aren't built for the client.
#![cfg(not(windows))]

use farmd::manifest::OutputDecl;
use farmd::quarantine::*;
use farmd::scheduler::{QueueControl, Scheduler, CLIENT_VERBS};
use farmd::SubmitBody;
use serde_json::{json, Value};
use std::cell::Cell;
use std::path::Path;

/// A second backend in miniature, the shape an HTCondor one takes: its own
/// state and ids inside, farmd records and refusals out. It exists so the
/// trait is proven implementable by something that is not the reference
/// wire, and so `wait` is exercised through the provided method.
struct Fake {
    polls: Cell<u64>,
    terminal_after: u64,
}

impl Scheduler for Fake {
    fn submit(&self, _spec: &SubmitBody, _input_blob: &[u8]) -> Result<Value, String> {
        Ok(json!({"job": {"id": "job-000001", "state": "queued"}}))
    }
    fn status(&self, job_id: &str) -> Result<Value, String> {
        self.polls.set(self.polls.get() + 1);
        let state = if self.polls.get() >= self.terminal_after {
            "succeeded"
        } else {
            "running"
        };
        Ok(json!({"job": {"id": job_id, "state": state}, "explain": "fake"}))
    }
    fn queue(&self) -> Result<Value, String> {
        Ok(json!({"jobs": [], "workers": []}))
    }
    fn cancel(&self, job_id: &str) -> Result<Value, String> {
        Ok(json!({"job": {"id": job_id, "state": "cancelled"}}))
    }
    fn control_queue(&self, _job_id: &str, _control: QueueControl) -> Result<Value, String> {
        unreachable!("wait only calls status")
    }
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String> {
        std::fs::create_dir_all(out).unwrap();
        Ok(json!({"job": job_id, "state": "succeeded", "out": out.display().to_string()}))
    }
}

#[test]
fn client_verbs_are_exactly_the_cli_client_commands() {
    // Both listings, since tiering moved the operator rows under adv
    // and a reader of only the top level would quietly stop judging
    // them.
    let mut usage = String::new();
    for args in [["--help"].as_slice(), ["adv"].as_slice()] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_farmd"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        usage.push_str(&String::from_utf8(out.stdout).unwrap());
    }
    // Two-space command rows, first word (`token mint` is `token`).
    let commands: Vec<&str> = usage
        .lines()
        .filter_map(|l| l.strip_prefix("  "))
        .filter(|l| !l.starts_with(' ') && !l.starts_with('-'))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    let provisioning = [
        "quickstart",
        "userguide",
        "token",
        // The image catalog and distribution policy live in local server state.
        "image",
        "identity",
        "serve",
        "worker",
        "doctor",
        // Any-role connectivity, worker-local governor, print-only units:
        // provisioning/diagnosis of the reference, never a job verb.
        "ping",
        // Bounded health snapshot: diagnosis, not a seventh verb.
        "health",
        "governor",
        // Bounded read-only storage audit: diagnosis, not a job verb.
        "storage",
        "unit-templates",
        // Execute-box wrapper and startd attributes: provisioning.
        "htcondor",
        // Local proof over a custody journal: provisioning, not a job verb.
        "accept-cache",
        // GUI installer backend: provisioning, never a job verb.
        "install",
        // Stops the tray and removes the local install: provisioning's
        // other half, and it never reaches a scheduler either.
        "uninstall",
        // The listing itself: it runs no job and provisions nothing.
        "adv",
    ];
    // #3105 farmd-tray-dashboard: local read surfaces over one health
    // snapshot. The dashboard serves a read-only loopback page and
    // `tray --once` prints the state it would draw, so neither sends a
    // job verb and neither provisions anything.
    let local_read_surfaces = ["dashboard", "tray", "machine-service", "mode", "config"];
    // The reference server exposes accounting and the fleet to admins.
    // These queries don't belong to the cross-backend job interface.
    let reference_admin_queries = ["memory-loss", "fleet"];
    for verb in CLIENT_VERBS {
        assert!(commands.contains(&verb), "{verb} not in CLI {commands:?}");
    }
    for cmd in &commands {
        assert!(
            CLIENT_VERBS.contains(cmd)
                || provisioning.contains(cmd)
                || local_read_surfaces.contains(cmd)
                || reference_admin_queries.contains(cmd),
            "unclassified CLI command {cmd}: {commands:?}"
        );
    }
}

#[test]
fn wait_is_the_traits_not_the_backends() {
    let fake = Fake {
        polls: Cell::new(0),
        terminal_after: 3,
    };
    let dyn_fake: &dyn Scheduler = &fake;
    let body = dyn_fake.wait("job-000001", 10_000).unwrap();
    assert_eq!(body["job"]["state"], "succeeded");
    assert_eq!(fake.polls.get(), 3);

    let stuck = Fake {
        polls: Cell::new(0),
        terminal_after: u64::MAX,
    };
    let err = stuck.wait("job-000002", 0).unwrap_err();
    assert!(
        err.starts_with("wait-timeout: job-000002 still running"),
        "{err}"
    );
}

fn decl() -> OutputDecl {
    OutputDecl {
        path: "out/model.bin".into(),
        required: true,
        large: true,
        max_bytes: Some(1 << 30),
    }
}
fn decls() -> Vec<OutputDecl> {
    vec![
        decl(),
        OutputDecl {
            path: "out/weights.bin".into(),
            required: false,
            large: true,
            max_bytes: None,
        },
        OutputDecl {
            path: "out/summary.txt".into(),
            required: true,
            large: false,
            max_bytes: None,
        },
    ]
}
fn intent() -> UploadIntent {
    UploadIntent {
        job_id: "job-000007".into(),
        generation: 2,
        worker: "donor-1".into(),
        path: "out/model.bin".into(),
        sha256: "ab".repeat(32),
        bytes: 4096,
    }
}
fn bundle() -> OneUploadIntent {
    OneUploadIntent {
        job_id: "job-000007".into(),
        generation: 2,
        worker: "donor-1".into(),
        files: vec![
            UploadFile {
                path: "out/model.bin".into(),
                sha256: "ab".repeat(32),
                bytes: 4096,
                executable: false,
            },
            UploadFile {
                path: "out/weights.bin".into(),
                sha256: "cd".repeat(32),
                bytes: 2048,
                executable: true,
            },
        ],
        bundle_sha256: "ef".repeat(32),
        bundle_bytes: 6200,
    }
}
fn quota() -> UploadQuota {
    UploadQuota {
        max_bytes: 8192,
        max_files: 2,
    }
}
fn presigned() -> CapabilityRoute {
    CapabilityRoute::PresignedQuarantine {
        upload_id: "0123456789abcdef".repeat(2),
        expires_ms: 1_600_000,
    }
}
fn attempt(trust: Trust) -> FencedAttempt {
    FencedAttempt::new(trust, "job-000007", 2, "donor-1").unwrap()
}
fn plan(
    trust: Trust,
    decl: &OutputDecl,
    intent: UploadIntent,
    choice: RouteChoice,
) -> Result<UploadPlan, String> {
    plan_upload(
        &mut UploadLedger::new(),
        &attempt(trust),
        decl,
        intent,
        choice,
        1_000_000,
        2_000_000,
    )
}
fn issue(ledger: &mut UploadLedger) -> Result<QuarantineUpload, String> {
    ledger.issue(
        &attempt(Trust::Untrusted),
        &decls(),
        bundle(),
        quota(),
        presigned(),
        1_000_000,
    )
}
fn arrival() -> QuarantineArrival {
    QuarantineArrival {
        current_generation: 2,
        arrived_ms: 1_599_999,
        bundle_sha256: bundle().bundle_sha256,
        bundle_bytes: 6200,
        files: bundle().files,
    }
}

#[test]
fn untrusted_never_direct_cas_and_has_no_per_file_side_door() {
    let err = plan(Trust::Untrusted, &decl(), intent(), RouteChoice::DirectCas).unwrap_err();
    assert!(err.starts_with("untrusted-direct-cas:"), "{err}");
    assert_eq!(
        plan(Trust::Trusted, &decl(), intent(), RouteChoice::DirectCas)
            .unwrap()
            .route_name(),
        "direct-cas"
    );
    // A large per-file stream would bypass the one capability entirely.
    for trust in [Trust::Untrusted, Trust::Trusted] {
        assert!(
            plan(trust, &decl(), intent(), RouteChoice::CoordinatorStream)
                .unwrap_err()
                .starts_with("upload-needs-capability:")
        );
    }
    // Inline is no side door either: untrusted rides the bundle, trusted
    // streams it capped at BLOB_CAP, neither goes direct to the CAS.
    let inline = decls().pop().unwrap();
    let mut small = intent();
    small.path = inline.path.clone();
    assert!(plan(
        Trust::Untrusted,
        &inline,
        small.clone(),
        RouteChoice::CoordinatorStream
    )
    .unwrap_err()
    .starts_with("upload-needs-capability:"));
    assert!(plan(
        Trust::Trusted,
        &inline,
        small.clone(),
        RouteChoice::CoordinatorStream
    )
    .is_ok());
    assert!(plan(
        Trust::Trusted,
        &inline,
        small.clone(),
        RouteChoice::DirectCas
    )
    .unwrap_err()
    .starts_with("upload-not-large:"));
    small.bytes = farmd::BLOB_CAP + 1;
    assert!(plan(
        Trust::Trusted,
        &inline,
        small,
        RouteChoice::CoordinatorStream
    )
    .unwrap_err()
    .starts_with("upload-over-ceiling:"));
    let mut other = intent();
    other.path = "out/other.bin".into();
    assert!(plan(Trust::Trusted, &decl(), other, RouteChoice::DirectCas)
        .unwrap_err()
        .starts_with("upload-not-declared:"));
}

#[test]
fn trusted_plans_are_spent_fenced_bounded_and_expiring() {
    let mut ledger = UploadLedger::new();
    let a = attempt(Trust::Trusted);
    let p = plan_upload(
        &mut ledger,
        &a,
        &decl(),
        intent(),
        RouteChoice::DirectCas,
        1_000_000,
        2_000_000,
    )
    .unwrap();
    assert_eq!(p.expires_ms(), 2_000_000);
    // The same output under another hash: no store-fill, no dedup probe
    // a hash at a time, and no quarantined capability beside the plan.
    let mut again = intent();
    again.sha256 = "cd".repeat(32);
    assert!(plan_upload(
        &mut ledger,
        &a,
        &decl(),
        again,
        RouteChoice::DirectCas,
        1_000_000,
        2_000_000
    )
    .unwrap_err()
    .starts_with("one-upload:"));
    assert!(issue(&mut ledger).unwrap_err().starts_with("one-upload:"));
    // And the reverse: a capability spends every per-file path.
    let mut ledger = UploadLedger::new();
    issue(&mut ledger).unwrap();
    assert!(plan_upload(
        &mut ledger,
        &a,
        &decl(),
        intent(),
        RouteChoice::DirectCas,
        1_000_000,
        2_000_000
    )
    .unwrap_err()
    .starts_with("one-upload:"));
    // No declared ceiling, no direct write; a stale or foreign intent
    // is refused against the lease, not believed; no grant outlives a day.
    let mut unbounded = decl();
    unbounded.max_bytes = None;
    assert!(
        plan(Trust::Trusted, &unbounded, intent(), RouteChoice::DirectCas)
            .unwrap_err()
            .starts_with("upload-no-ceiling:")
    );
    let mut stale = intent();
    stale.generation = 1;
    assert!(plan(Trust::Trusted, &decl(), stale, RouteChoice::DirectCas)
        .unwrap_err()
        .starts_with("upload-not-fenced:"));
    let mut foreign = intent();
    foreign.worker = "donor-2".into();
    assert!(
        plan(Trust::Trusted, &decl(), foreign, RouteChoice::DirectCas)
            .unwrap_err()
            .starts_with("upload-not-fenced:")
    );
    assert!(plan_upload(
        &mut UploadLedger::new(),
        &a,
        &decl(),
        intent(),
        RouteChoice::DirectCas,
        1_000_000,
        1_000_001 + MAX_UPLOAD_TTL_MS
    )
    .unwrap_err()
    .starts_with("bad-upload-expiry:"));
}

#[test]
fn capability_binds_one_key_quota_files_and_a_short_life() {
    let mut ledger = UploadLedger::new();
    let up = issue(&mut ledger).unwrap();
    let c = up.capability();
    assert_eq!(c.route_name(), "presigned-quarantine");
    assert_eq!(c.quota(), quota());
    assert_eq!(c.intent(), &bundle());
    assert_eq!(c.expires_ms(), 1_600_000);
    let key = c.quarantine_key().unwrap();
    assert_eq!(
        key,
        "quarantine/job-000007/2/0123456789abcdef0123456789abcdef"
    );
    // Neither content nor path in the key: no dedup oracle, no squatting.
    assert!(!key.contains(&bundle().bundle_sha256) && !key.contains("model"));
    assert!(ledger.spent("job-000007", 2) && !ledger.spent("job-000007", 3));

    for (route, why) in [
        (
            CapabilityRoute::PresignedQuarantine {
                upload_id: "abc".into(),
                expires_ms: 1_600_000,
            },
            "bad-upload-id",
        ),
        (
            CapabilityRoute::PresignedQuarantine {
                upload_id: "AB".repeat(16),
                expires_ms: 1_600_000,
            },
            "bad-upload-id",
        ),
        (
            CapabilityRoute::PresignedQuarantine {
                upload_id: "ab".repeat(16),
                expires_ms: 1_000_000,
            },
            "bad-presigned-expiry",
        ),
        (
            CapabilityRoute::PresignedQuarantine {
                upload_id: "ab".repeat(16),
                expires_ms: 1_000_001 + MAX_PRESIGNED_TTL_MS,
            },
            "bad-presigned-expiry",
        ),
        (
            CapabilityRoute::CoordinatorStream {
                expires_ms: 1_000_000,
            },
            "bad-stream-expiry",
        ),
        (
            CapabilityRoute::CoordinatorStream {
                expires_ms: 1_000_001 + MAX_UPLOAD_TTL_MS,
            },
            "bad-stream-expiry",
        ),
    ] {
        // A refused issue spends nothing, so the same ledger can refuse
        // the next shape too rather than answering one-upload.
        let mut fresh = UploadLedger::new();
        let err = fresh
            .issue(
                &attempt(Trust::Untrusted),
                &decls(),
                bundle(),
                quota(),
                route,
                1_000_000,
            )
            .unwrap_err();
        assert!(err.starts_with(why), "{why}: {err}");
        assert!(!fresh.spent("job-000007", 2));
    }
}

#[test]
fn single_upload_quota_bounds_files_bundle_and_extracted_bytes() {
    let refuse = |intent: OneUploadIntent, q: UploadQuota, why: &str| {
        let err = UploadLedger::new()
            .issue(
                &attempt(Trust::Untrusted),
                &decls(),
                intent,
                q,
                presigned(),
                1_000_000,
            )
            .unwrap_err();
        assert!(err.starts_with(why), "{why}: {err}");
    };
    refuse(
        bundle(),
        UploadQuota {
            max_files: 1,
            ..quota()
        },
        "upload-over-quota:",
    );
    let mut big_bundle = bundle();
    big_bundle.bundle_bytes = 8193;
    refuse(big_bundle, quota(), "upload-over-quota:");
    // Compression is not a quota escape: a small bundle whose files
    // extract past the cap refuses before a URL exists. A file with no
    // declared ceiling is still bounded by the quota alone.
    let mut bomb = bundle();
    bomb.bundle_bytes = 100;
    bomb.files[1].bytes = 8192;
    refuse(bomb, quota(), "upload-over-quota:");
    refuse(
        bundle(),
        UploadQuota {
            max_bytes: 0,
            max_files: 2,
        },
        "bad-upload-quota:",
    );
    refuse(
        bundle(),
        UploadQuota {
            max_bytes: 8192,
            max_files: 81,
        },
        "bad-upload-quota:",
    );
    // Exactly at both caps is admitted.
    let mut exact = bundle();
    exact.bundle_bytes = 8192;
    exact.files[1].bytes = 4096;
    assert!(UploadLedger::new()
        .issue(
            &attempt(Trust::Untrusted),
            &decls(),
            exact,
            quota(),
            presigned(),
            1_000_000
        )
        .is_ok());

    let mut undeclared = bundle();
    undeclared.files[1].path = "out/zzz.bin".into();
    refuse(undeclared, quota(), "upload-not-declared:");
    // Inline rides the bundle, capped at BLOB_CAP with none declared.
    let mut with_inline = bundle();
    with_inline.files.insert(
        1,
        UploadFile {
            path: "out/summary.txt".into(),
            sha256: "12".repeat(32),
            bytes: 10,
            executable: false,
        },
    );
    assert!(UploadLedger::new()
        .issue(
            &attempt(Trust::Untrusted),
            &decls(),
            with_inline.clone(),
            UploadQuota {
                max_files: 3,
                ..quota()
            },
            presigned(),
            1_000_000
        )
        .is_ok());
    with_inline.files[1].bytes = farmd::BLOB_CAP + 1;
    refuse(
        with_inline,
        UploadQuota {
            max_bytes: 1 << 32,
            max_files: 3,
        },
        "upload-over-ceiling:",
    );
    let mut ceiling = bundle();
    ceiling.files[0].bytes = (1 << 30) + 1;
    refuse(
        ceiling,
        UploadQuota {
            max_bytes: 1 << 32,
            max_files: 2,
        },
        "upload-over-ceiling:",
    );
    let mut empty = bundle();
    empty.files.clear();
    refuse(empty, quota(), "bad-upload-intent:");
    let mut unsorted = bundle();
    unsorted.files.reverse();
    refuse(unsorted, quota(), "bad-upload-intent:");
    let mut repeated = bundle();
    repeated.files[1] = repeated.files[0].clone();
    refuse(repeated, quota(), "bad-upload-intent:");
}

#[test]
fn one_capability_per_attempt_whatever_happens_to_it() {
    let mut ledger = UploadLedger::new();
    let mut up = issue(&mut ledger).unwrap();
    // Replay under a fresh id, a route switch, and another worker name:
    // the attempt is spent, not the id.
    for (mut again, route) in [
        (
            bundle(),
            CapabilityRoute::PresignedQuarantine {
                upload_id: "ff".repeat(16),
                expires_ms: 1_600_000,
            },
        ),
        (
            bundle(),
            CapabilityRoute::CoordinatorStream {
                expires_ms: 9_000_000,
            },
        ),
    ] {
        again.worker = "donor-2".into();
        let reenrolled = FencedAttempt::new(Trust::Untrusted, "job-000007", 2, "donor-2").unwrap();
        assert!(ledger
            .issue(&reenrolled, &decls(), again, quota(), route, 1_000_000)
            .unwrap_err()
            .starts_with("one-upload:"));
    }
    // Rejection does not reopen it; a new generation is a new attempt.
    let mut late = arrival();
    late.arrived_ms = 1_600_000;
    assert!(up
        .receive(late)
        .unwrap_err()
        .starts_with("upload-not-live:"));
    assert!(issue(&mut ledger).unwrap_err().starts_with("one-upload:"));
    let mut next = bundle();
    next.generation = 3;
    assert!(ledger
        .issue(
            &FencedAttempt::new(Trust::Untrusted, "job-000007", 3, "donor-1").unwrap(),
            &decls(),
            next,
            quota(),
            presigned(),
            1_000_000
        )
        .is_ok());
}

#[test]
fn one_arrival_verified_then_promoted_once() {
    let mut ledger = UploadLedger::new();
    let mut up = issue(&mut ledger).unwrap();
    assert!(up.promote().unwrap_err().starts_with("not-verified:"));
    // Completed a millisecond before expiry; verification time is not
    // an input, so verifying it late cannot refuse it.
    up.receive(arrival()).unwrap();
    assert_eq!(up.state(), "verified");
    assert!(up
        .receive(arrival())
        .unwrap_err()
        .starts_with("one-upload:"));
    let promotion = up.promote().unwrap();
    assert_eq!(promotion.intent(), &bundle());
    assert_eq!(
        promotion.quarantine_key(),
        Some("quarantine/job-000007/2/0123456789abcdef0123456789abcdef")
    );
    assert!(up.promote().unwrap_err().starts_with("not-verified:"));
    assert!(issue(&mut ledger).unwrap_err().starts_with("one-upload:"));

    // The streamed bundle is the same capability and state machine,
    // minus the key, outliving the URL cap but never a day.
    let mut streamed = UploadLedger::new()
        .issue(
            &attempt(Trust::Untrusted),
            &decls(),
            bundle(),
            quota(),
            CapabilityRoute::CoordinatorStream {
                expires_ms: 1_000_000 + MAX_PRESIGNED_TTL_MS + 1,
            },
            1_000_000,
        )
        .unwrap();
    assert_eq!(streamed.capability().route_name(), "coordinator-stream");
    streamed.receive(arrival()).unwrap();
    assert_eq!(streamed.promote().unwrap().quarantine_key(), None);
}

#[test]
fn a_wrong_or_late_arrival_rejects_terminally() {
    let mut cases: Vec<(QuarantineArrival, &str)> = vec![];
    let mut a = arrival();
    a.current_generation = 3;
    cases.push((a, "stale-generation:"));
    let mut a = arrival();
    a.arrived_ms = 1_600_000;
    cases.push((a, "upload-not-live:"));
    let mut a = arrival();
    a.arrived_ms = 999_999;
    cases.push((a, "upload-not-live:"));
    let mut a = arrival();
    a.bundle_bytes += 1;
    cases.push((a, "quarantine-bundle-mismatch:"));
    let mut a = arrival();
    a.bundle_sha256 = "00".repeat(32);
    cases.push((a, "quarantine-bundle-mismatch:"));
    // The declared bundle, lying about its contents: an extra file, a
    // changed execute bit, and different bytes under a declared path.
    let mut a = arrival();
    a.files.push(UploadFile {
        path: "out/zzz".into(),
        sha256: "00".repeat(32),
        bytes: 1,
        executable: false,
    });
    cases.push((a, "quarantine-files-mismatch:"));
    let mut a = arrival();
    a.files[0].executable = true;
    cases.push((a, "quarantine-files-mismatch:"));
    let mut a = arrival();
    a.files[0].sha256 = "00".repeat(32);
    cases.push((a, "quarantine-files-mismatch:"));
    for (bad, why) in cases {
        let mut up = issue(&mut UploadLedger::new()).unwrap();
        let err = up.receive(bad).unwrap_err();
        assert!(err.starts_with(why), "{why}: {err}");
        assert_eq!(up.state(), "rejected");
        assert!(up
            .receive(arrival())
            .unwrap_err()
            .starts_with("one-upload:"));
        assert!(up.promote().unwrap_err().starts_with("not-verified:"));
    }
}

#[test]
fn a_crash_restores_tombstones_and_the_upload_or_nothing() {
    let mut ledger = UploadLedger::new();
    let mut up = issue(&mut ledger).unwrap();
    up.receive(arrival()).unwrap();
    // Through JSON, as the coordinator persists them.
    let snapshot: UploadLedgerSnapshot =
        serde_json::from_value(serde_json::to_value(ledger.snapshot()).unwrap()).unwrap();
    let record: QuarantineUploadRecord =
        serde_json::from_value(serde_json::to_value(up.record()).unwrap()).unwrap();
    let mut restored = UploadLedger::restore(snapshot).unwrap();
    // No remint after the crash, and the verified upload still promotes
    // exactly once under the declarations it was issued with.
    assert!(issue(&mut restored).unwrap_err().starts_with("one-upload:"));
    let mut up = restored.restore_upload(record.clone(), &decls()).unwrap();
    assert_eq!(up.state(), "verified");
    assert_eq!(up.promote().unwrap().declarations(), decls().as_slice());
    // A record without its tombstone, or one the manifest no longer fits,
    // resurrects nothing.
    assert!(UploadLedger::new()
        .restore_upload(record.clone(), &decls())
        .unwrap_err()
        .starts_with("bad-upload-record:"));
    let mut shrunk = decls();
    shrunk[0].max_bytes = Some(1);
    assert!(restored
        .restore_upload(record, &shrunk)
        .unwrap_err()
        .starts_with("upload-over-ceiling:"));
    // Trusted plan tombstones survive too, though the plan does not.
    let mut ledger = UploadLedger::new();
    let a = attempt(Trust::Trusted);
    plan_upload(
        &mut ledger,
        &a,
        &decl(),
        intent(),
        RouteChoice::DirectCas,
        1_000_000,
        2_000_000,
    )
    .unwrap();
    let mut restored = UploadLedger::restore(ledger.snapshot()).unwrap();
    assert!(plan_upload(
        &mut restored,
        &a,
        &decl(),
        intent(),
        RouteChoice::DirectCas,
        1_000_000,
        2_000_000
    )
    .unwrap_err()
    .starts_with("one-upload:"));
    // A file and its own child are not declarations a bundle can carry.
    let mut nested = decls();
    nested[1].path = "out/model.bin/child".into();
    assert!(UploadLedger::new()
        .issue(
            &attempt(Trust::Untrusted),
            &nested,
            bundle(),
            quota(),
            presigned(),
            1_000_000
        )
        .unwrap_err()
        .starts_with("bad-upload-declarations:"));
}
