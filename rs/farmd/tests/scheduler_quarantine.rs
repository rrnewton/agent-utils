//! The scheduler contract (exact client verbs, one `wait` for every
//! backend) and the upload boundary (untrusted never writes the CAS, one
//! quarantined arrival, verified before promotion).

use farmd::manifest::OutputDecl;
use farmd::quarantine::*;
use farmd::scheduler::{Scheduler, CLIENT_VERBS};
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
    fn collect(&self, job_id: &str, out: &Path) -> Result<Value, String> {
        std::fs::create_dir_all(out).unwrap();
        Ok(json!({"job": job_id, "state": "succeeded", "out": out.display().to_string()}))
    }
}

#[test]
fn client_verbs_are_exactly_the_cli_client_commands() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_farmd"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let usage = String::from_utf8(out.stdout).unwrap();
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
        "identity",
        "serve",
        "worker",
        "doctor",
        // Any-role connectivity, worker-local governor, print-only units:
        // provisioning/diagnosis of the reference, never a job verb.
        "ping",
        "governor",
        "unit-templates",
    ];
    for verb in CLIENT_VERBS {
        assert!(commands.contains(&verb), "{verb} not in CLI {commands:?}");
    }
    for cmd in &commands {
        assert!(
            CLIENT_VERBS.contains(cmd) || provisioning.contains(cmd),
            "CLI command {cmd} is neither a Scheduler verb nor provisioning: {commands:?}"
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
fn presigned() -> RouteChoice {
    RouteChoice::PresignedQuarantine {
        upload_id: "0123456789abcdef".repeat(2),
        expires_ms: 1_000_000 + 600_000,
    }
}
fn plan(trust: Trust, choice: RouteChoice) -> Result<UploadPlan, String> {
    plan_upload(trust, &decl(), intent(), choice, 1_000_000)
}

#[test]
fn untrusted_never_direct_cas_trusted_may() {
    let err = plan(Trust::Untrusted, RouteChoice::DirectCas).unwrap_err();
    assert!(err.starts_with("untrusted-direct-cas:"), "{err}");
    let trusted = plan(Trust::Trusted, RouteChoice::DirectCas).unwrap();
    assert_eq!(trusted.route_name(), "direct-cas");
    assert_eq!(trusted.quarantine_key(), None);
    assert!(QuarantineUpload::new(trusted)
        .unwrap_err()
        .starts_with("not-quarantined:"));
    // Both untrusted routes exist, and trusted capacity may use them too.
    for trust in [Trust::Untrusted, Trust::Trusted] {
        assert_eq!(
            plan(trust, presigned()).unwrap().route_name(),
            "presigned-quarantine"
        );
        assert_eq!(
            plan(trust, RouteChoice::CoordinatorStream)
                .unwrap()
                .route_name(),
            "coordinator-stream"
        );
    }
}

#[test]
fn presigned_grant_binds_one_quarantine_key_and_a_short_life() {
    let p = plan(Trust::Untrusted, presigned()).unwrap();
    let key = p.quarantine_key().unwrap();
    assert_eq!(
        key,
        "quarantine/job-000007/2/0123456789abcdef0123456789abcdef"
    );
    // Neither content nor path in the key: no dedup oracle, no squatting.
    assert!(!key.contains(&intent().sha256) && !key.contains("model"));
    assert_eq!(p.expires_ms(), Some(1_600_000));
    for (choice, why) in [
        (
            RouteChoice::PresignedQuarantine {
                upload_id: "abc".into(),
                expires_ms: 1_600_000,
            },
            "bad-upload-id",
        ),
        (
            RouteChoice::PresignedQuarantine {
                upload_id: "AB".repeat(16),
                expires_ms: 1_600_000,
            },
            "bad-upload-id",
        ),
        (
            RouteChoice::PresignedQuarantine {
                upload_id: "ab".repeat(16),
                expires_ms: 1_000_000,
            },
            "bad-presigned-expiry",
        ),
        (
            RouteChoice::PresignedQuarantine {
                upload_id: "ab".repeat(16),
                expires_ms: 1_000_000 + MAX_PRESIGNED_TTL_MS + 1,
            },
            "bad-presigned-expiry",
        ),
    ] {
        let err = plan(Trust::Untrusted, choice).unwrap_err();
        assert!(err.starts_with(why), "{why}: {err}");
    }
}

#[test]
fn declarations_and_ceilings_bind_before_a_grant() {
    let mut other = intent();
    other.path = "out/other.bin".into();
    assert!(
        plan_upload(Trust::Untrusted, &decl(), other, presigned(), 1_000_000)
            .unwrap_err()
            .starts_with("upload-not-declared:")
    );
    let mut big = intent();
    big.bytes = (1 << 30) + 1;
    assert!(
        plan_upload(Trust::Untrusted, &decl(), big, presigned(), 1_000_000)
            .unwrap_err()
            .starts_with("upload-over-ceiling:")
    );
    let mut stale = intent();
    stale.generation = 0;
    assert!(plan_upload(
        Trust::Trusted,
        &decl(),
        stale,
        RouteChoice::DirectCas,
        1_000_000
    )
    .unwrap_err()
    .starts_with("bad-upload-intent:"));
    // Inline outputs stream through the coordinator, whoever ran them.
    let inline = OutputDecl {
        large: false,
        ..decl()
    };
    for choice in [RouteChoice::DirectCas, presigned()] {
        assert!(
            plan_upload(Trust::Trusted, &inline, intent(), choice, 1_000_000)
                .unwrap_err()
                .starts_with("upload-not-large:")
        );
    }
    assert!(plan_upload(
        Trust::Untrusted,
        &inline,
        intent(),
        RouteChoice::CoordinatorStream,
        1_000_000
    )
    .is_ok());
}

#[test]
fn one_arrival_verified_then_promoted_once() {
    let mut up = QuarantineUpload::new(plan(Trust::Untrusted, presigned()).unwrap()).unwrap();
    assert!(up.promote().unwrap_err().starts_with("not-verified:"));
    up.receive(2, &intent().sha256, 4096).unwrap();
    assert_eq!(up.state(), "verified");
    // A replayed URL is a second arrival, however identical its bytes.
    assert!(up
        .receive(2, &intent().sha256, 4096)
        .unwrap_err()
        .starts_with("one-upload:"));
    let promotion = up.promote().unwrap();
    assert_eq!(promotion.intent(), &intent());
    assert_eq!(
        promotion.quarantine_key(),
        Some("quarantine/job-000007/2/0123456789abcdef0123456789abcdef")
    );
    assert!(up.promote().unwrap_err().starts_with("not-verified:"));

    // The streamed route is the same state machine, minus the key.
    let mut streamed =
        QuarantineUpload::new(plan(Trust::Untrusted, RouteChoice::CoordinatorStream).unwrap())
            .unwrap();
    streamed.receive(2, &intent().sha256, 4096).unwrap();
    assert_eq!(streamed.promote().unwrap().quarantine_key(), None);
}

#[test]
fn a_wrong_arrival_rejects_terminally() {
    for (generation, sha, bytes, why) in [
        (3, intent().sha256, 4096, "stale-generation:"),
        (2, intent().sha256, 4097, "quarantine-size-mismatch:"),
        (2, "cd".repeat(32), 4096, "quarantine-hash-mismatch:"),
    ] {
        let mut up = QuarantineUpload::new(plan(Trust::Untrusted, presigned()).unwrap()).unwrap();
        let err = up.receive(generation, &sha, bytes).unwrap_err();
        assert!(err.starts_with(why), "{why}: {err}");
        assert_eq!(up.state(), "rejected");
        // Not fixable by arriving again with the right bytes.
        assert!(up
            .receive(2, &intent().sha256, 4096)
            .unwrap_err()
            .starts_with("one-upload:"));
        assert!(up.promote().unwrap_err().starts_with("not-verified:"));
    }
}
