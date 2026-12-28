//! The host-store boundary: only authorised content, a content-only
//! plugin protocol, and farmd's own hash check on both sides.

// Not on Windows: the host store and quarantine modules aren't built for the client.
#![cfg(not(windows))]

use farmd::host_store::*;
use farmd::manifest::OutputDecl;
use farmd::quarantine::*;
use farmd::sha256_hex;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const BYTES: &[u8] = b"large declared output, stored by the host\n";

/// A site plugin in miniature: its own directory for a store, host-side
/// configuration by environment, and modes that lie, corrupt, link, or
/// hang so farmd's checks are what the tests observe.
const PLUGIN: &str = r#"#!/usr/bin/env python3
import hashlib, json, os, subprocess, sys, time
verb = sys.argv[-1]; req = json.load(sys.stdin)
assert req["schema"] == "farmd/host-store-request/v1" and req["verb"] == verb, req
store, mode = os.environ["STORE"], os.environ.get("MODE", "honest")
os.makedirs(store, exist_ok=True)
with open(os.path.join(store, "requests.jsonl"), "a") as f: f.write(json.dumps(req) + "\n")
if verb == "manifest":
    if mode == "bad-manifest": print(json.dumps({"schema": "x", "max_object_bytes": 9, "put": True, "get": True})); sys.exit()
    print(json.dumps({"schema": "farmd/host-store-plugin/v1",
        "max_object_bytes": int(os.environ.get("MAX", "1048576")),
        "put": True, "get": mode != "no-get"})); sys.exit()
obj = req["manifest"] if verb == "put" else req["object"]
if verb == "put": assert obj["schema"] == "farmd/host-upload/v1", obj
path = os.path.join(store, obj["key"]); existed = os.path.exists(path)
if mode == "hang" and verb == "put": time.sleep(30)
if mode == "orphan" and verb == "put": subprocess.Popen(["sleep", "5"], start_new_session=True)
if verb == "put":
    data = open(req["source"], "rb").read()
    assert hashlib.sha256(data).hexdigest() == obj["sha256"] and len(data) == obj["bytes"]
    if not existed:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "wb").write(data)
    elif os.path.getsize(path) != obj["bytes"]: sys.exit("stored length differs")
else:
    if not existed: sys.exit("no such object")
    if mode == "corrupt": open(req["destination"], "wb").write(b"wrong bytes")
    elif mode == "symlink": os.symlink(path, req["destination"])
    else: open(req["destination"], "wb").write(open(path, "rb").read())
print(json.dumps({"schema": "farmd/host-store-receipt/v1", "sha256": obj["sha256"],
    "bytes": obj["bytes"] + (1 if mode == "lie" else 0), "existed": existed}))
"#;

fn decl(path: &str, large: bool) -> OutputDecl {
    OutputDecl {
        path: path.into(),
        required: true,
        large,
        max_bytes: large.then_some(1 << 30),
    }
}
fn attempt(trust: Trust, worker: &str) -> FencedAttempt {
    FencedAttempt::new(trust, "job-000007", 2, worker).unwrap()
}
fn plan() -> UploadPlan {
    plan_upload(
        &mut UploadLedger::new(),
        &attempt(Trust::Trusted, "host-1"),
        &decl("out/model.bin", true),
        UploadIntent {
            job_id: "job-000007".into(),
            generation: 2,
            worker: "host-1".into(),
            path: "out/model.bin".into(),
            sha256: sha256_hex(BYTES),
            bytes: BYTES.len() as u64,
        },
        RouteChoice::DirectCas,
        1_000_000,
        2_000_000,
    )
    .unwrap()
}
/// One verified quarantine promotion of `out/model.bin`.
fn promotion(sha256: String, bytes: u64) -> Promotion {
    let decls = vec![decl("out/model.bin", true), decl("out/summary.txt", false)];
    let files = vec![UploadFile {
        path: "out/model.bin".into(),
        sha256,
        bytes,
        executable: false,
    }];
    let mut up = UploadLedger::new()
        .issue(
            &attempt(Trust::Untrusted, "donor-1"),
            &decls,
            OneUploadIntent {
                job_id: "job-000007".into(),
                generation: 2,
                worker: "donor-1".into(),
                files: files.clone(),
                bundle_sha256: "ef".repeat(32),
                bundle_bytes: 100,
            },
            UploadQuota {
                max_bytes: 8192,
                max_files: 2,
            },
            CapabilityRoute::CoordinatorStream {
                expires_ms: 2_000_000,
            },
            1_000_000,
        )
        .unwrap();
    up.receive(QuarantineArrival {
        current_generation: 2,
        arrived_ms: 1_500_000,
        bundle_sha256: "ef".repeat(32),
        bundle_bytes: 100,
        files,
    })
    .unwrap();
    up.promote().unwrap()
}
fn read() -> AuthorisedRead {
    AuthorisedRead::for_promotion(
        &promotion(sha256_hex(BYTES), BYTES.len() as u64),
        "out/model.bin",
    )
    .unwrap()
}
fn setup(mode: &str, max: &str, timeout_ms: u64) -> (PathBuf, Result<CommandStore, String>) {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "farmd-host-store-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let plugin = dir.join("plugin");
    std::fs::write(&plugin, PLUGIN).unwrap();
    std::fs::set_permissions(&plugin, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("source"), BYTES).unwrap();
    let env = BTreeMap::from([
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("STORE".into(), dir.join("store").to_str().unwrap().into()),
        ("MODE".into(), mode.into()),
        ("MAX".into(), max.into()),
    ]);
    // Started through Python, since the kernel won't execute a file that a
    // process forked by another test may still hold open for writing.
    let argv = vec![
        "/usr/bin/env".into(),
        "python3".into(),
        plugin.to_str().unwrap().into(),
    ];
    let store = CommandStore::connect(argv, env, timeout_ms);
    (dir, store)
}
fn honest() -> (PathBuf, CommandStore) {
    let (d, s) = setup("honest", "1048576", 10_000);
    (d, s.unwrap())
}

#[test]
fn only_a_direct_plan_or_a_verified_promotion_authorises_an_upload() {
    let upload = UploadManifest::for_plan(&plan()).unwrap();
    let sha = sha256_hex(BYTES);
    assert_eq!(
        upload.object().key(),
        format!("objects/sha256/{}/{sha}", &sha[..2])
    );
    let inline = plan_upload(
        &mut UploadLedger::new(),
        &attempt(Trust::Trusted, "host-1"),
        &decl("out/summary.txt", false),
        UploadIntent {
            job_id: "job-000007".into(),
            generation: 2,
            worker: "host-1".into(),
            path: "out/summary.txt".into(),
            sha256: sha.clone(),
            bytes: BYTES.len() as u64,
        },
        RouteChoice::CoordinatorStream,
        1_000_000,
        2_000_000,
    )
    .unwrap();
    assert!(UploadManifest::for_plan(&inline)
        .unwrap_err()
        .starts_with("host-store-not-direct:"));

    // The untrusted route in: one capability, one verified arrival,
    // then the coordinator's plugin stores the large file.
    let decls = vec![decl("out/model.bin", true), decl("out/summary.txt", false)];
    let files = vec![UploadFile {
        path: "out/model.bin".into(),
        sha256: sha,
        bytes: BYTES.len() as u64,
        executable: false,
    }];
    let mut ledger = UploadLedger::new();
    let mut up = ledger
        .issue(
            &attempt(Trust::Untrusted, "donor-1"),
            &decls,
            OneUploadIntent {
                job_id: "job-000007".into(),
                generation: 2,
                worker: "donor-1".into(),
                files: files.clone(),
                bundle_sha256: "ef".repeat(32),
                bundle_bytes: 100,
            },
            UploadQuota {
                max_bytes: 8192,
                max_files: 2,
            },
            CapabilityRoute::CoordinatorStream {
                expires_ms: 2_000_000,
            },
            1_000_000,
        )
        .unwrap();
    up.receive(QuarantineArrival {
        current_generation: 2,
        arrived_ms: 1_500_000,
        bundle_sha256: "ef".repeat(32),
        bundle_bytes: 100,
        files,
    })
    .unwrap();
    let promotion = up.promote().unwrap();
    // Same content, judged against the declarations the capability
    // carried: no declaration supplied here can call the inline file
    // large, because none is taken.
    assert_eq!(
        UploadManifest::for_promotion(&promotion, "out/model.bin")
            .unwrap()
            .object(),
        upload.object()
    );
    assert!(UploadManifest::for_promotion(&promotion, "out/summary.txt")
        .unwrap_err()
        .starts_with("host-store-not-large:"));
    assert!(UploadManifest::for_promotion(&promotion, "out/other.bin")
        .unwrap_err()
        .starts_with("host-store-not-promoted:"));
}

#[test]
fn a_plugin_round_trip_sees_content_not_work() {
    let (dir, store) = honest();
    let upload = UploadManifest::for_plan(&plan()).unwrap();
    // Liveness where the bytes land: a lost lease or an expired plan
    // stores nothing, however valid the content.
    assert!(store
        .put(&upload, &dir.join("source"), 1_500_000, 3)
        .unwrap_err()
        .starts_with("stale-generation:"));
    assert!(store
        .put(&upload, &dir.join("source"), 2_000_000, 2)
        .unwrap_err()
        .starts_with("host-store-upload-expired:"));
    assert!(!store
        .put(&upload, &dir.join("source"), 1_500_000, 2)
        .unwrap()
        .existed());
    // One content key, so the repeat a crash causes is a success.
    assert!(store
        .put(&upload, &dir.join("source"), 1_500_000, 2)
        .unwrap()
        .existed());
    let dyn_store: &dyn HostStore = &store;
    dyn_store.get(&read(), &dir.join("arrival")).unwrap();
    assert_eq!(std::fs::read(dir.join("arrival")).unwrap(), BYTES);
    let requests = std::fs::read_to_string(dir.join("store/requests.jsonl")).unwrap();
    for leaked in ["job-000007", "host-1", "model.bin", "generation", "expires"] {
        assert!(!requests.contains(leaked), "{leaked} in {requests}");
    }
    assert!(requests.contains(upload.object().key()), "{requests}");
    // A missing object is the plugin's named refusal, not a receipt,
    // and no destination is left behind.
    let missing =
        AuthorisedRead::for_promotion(&promotion(sha256_hex(b"absent"), 6), "out/model.bin")
            .unwrap();
    let err = store.get(&missing, &dir.join("gone")).unwrap_err();
    assert!(err.contains("no such object"), "{err}");
    assert!(!dir.join("gone").exists());
}

#[test]
fn farmd_hashes_both_sides_whatever_the_plugin_says() {
    let upload = UploadManifest::for_plan(&plan()).unwrap();
    let (dir, store) = honest();
    std::fs::write(dir.join("swapped"), b"other bytes").unwrap();
    let err = store
        .put(&upload, &dir.join("swapped"), 1_500_000, 2)
        .unwrap_err();
    assert!(err.starts_with("host-store-source-mismatch:"), "{err}");
    std::os::unix::fs::symlink(dir.join("source"), dir.join("link")).unwrap();
    let err = store
        .put(&upload, &dir.join("link"), 1_500_000, 2)
        .unwrap_err();
    assert!(err.contains("not a regular file"), "{err}");
    // Neither refusal spawned a transfer: only the handshake is logged.
    let requests = std::fs::read_to_string(dir.join("store/requests.jsonl")).unwrap();
    assert_eq!(requests.lines().count(), 1, "{requests}");
    std::fs::write(dir.join("taken"), b"x").unwrap();
    assert!(store
        .get(&read(), &dir.join("taken"))
        .unwrap_err()
        .starts_with("host-store-destination-exists:"));

    for (mode, want) in [
        ("lie", "host-store-receipt-mismatch:"),
        ("corrupt", "host-store-arrival-mismatch:"),
        ("symlink", "not a regular file"),
    ] {
        let (dir, store) = setup(mode, "1048576", 10_000);
        let store = store.unwrap();
        if mode == "lie" {
            let err = store
                .put(&upload, &dir.join("source"), 1_500_000, 2)
                .unwrap_err();
            assert!(err.starts_with(want), "{err}");
        } else {
            store
                .put(&upload, &dir.join("source"), 1_500_000, 2)
                .unwrap();
            let err = store.get(&read(), &dir.join("arrival")).unwrap_err();
            assert!(err.contains(want), "{mode}: {err}");
            assert!(
                std::fs::symlink_metadata(dir.join("arrival")).is_err(),
                "{mode} arrival left collectable"
            );
        }
    }
    let (dir, small) = setup("honest", "8", 10_000);
    let err = small
        .unwrap()
        .put(&upload, &dir.join("source"), 1_500_000, 2)
        .unwrap_err();
    assert!(err.starts_with("host-store-too-large:"), "{err}");
    let (dir, put_only) = setup("no-get", "1048576", 10_000);
    let err = put_only
        .unwrap()
        .get(&read(), &dir.join("arrival"))
        .unwrap_err();
    assert!(err.starts_with("host-store-no-get:"), "{err}");
}

#[test]
fn configuration_handshake_and_deadline_are_refusals_by_name() {
    let err = CommandStore::connect(vec!["plugin".into()], BTreeMap::new(), 10_000).unwrap_err();
    assert!(err.starts_with("bad-host-store-config:"), "{err}");
    let (_, bad) = setup("bad-manifest", "1048576", 10_000);
    let err = bad.unwrap_err();
    assert!(err.starts_with("bad-host-store-plugin:"), "{err}");
    assert!(HostStoreManifest::new(0, true, true).is_err());
    assert!(HostStoreManifest::new(10, false, true).is_err());

    let (dir, hanging) = setup("hang", "1048576", 300);
    let upload = UploadManifest::for_plan(&plan()).unwrap();
    let started = std::time::Instant::now();
    let err = hanging
        .unwrap()
        .put(&upload, &dir.join("source"), 1_500_000, 2)
        .unwrap_err();
    assert!(err.starts_with("host-store-plugin-timeout:"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));

    // Exiting while a descendant holds stdout is a refusal, not a wait.
    let (dir, orphan) = setup("orphan", "1048576", 10_000);
    let started = std::time::Instant::now();
    let err = orphan
        .unwrap()
        .put(&upload, &dir.join("source"), 1_500_000, 2)
        .unwrap_err();
    assert!(err.contains("left its stdout open"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
