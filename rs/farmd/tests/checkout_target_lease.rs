//! Checkout-plus-target leases against real git bundles and, for the
//! reuse path, real cargo. The mtime assertions are the point: a
//! lease that restamps the checkout would still pass every
//! cleanliness check here and earn none of the measured saving.

use farmd::checkout_target_lease::*;
use farmd::manifest::*;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Fixture {
    dir: PathBuf,
    store: LeaseStore,
    /// (bundle, commit, tree) for c1, a docs-only c2, a source c3.
    jobs: Vec<(PathBuf, String, String)>,
}

fn git(repo: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

impl Fixture {
    fn new(name: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "farmd-lease-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"lease-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn answer() -> u64 { 1 }\n").unwrap();
        std::fs::write(repo.join("README.md"), "one\n").unwrap();
        std::fs::write(repo.join("untouched.txt"), "same in every commit\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored/\n").unwrap();
        // A committed lockfile, so a --locked build never writes the
        // checkout the way a container's read-only mount wouldn't let it.
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let o = Command::new(cargo)
            .args(["generate-lockfile", "--offline", "--manifest-path"])
            .arg(repo.join("Cargo.toml"))
            .env("CARGO_HOME", dir.join("cargo-home"))
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "generate-lockfile: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let mut jobs = Vec::new();
        for (n, change) in [
            ("one", None),
            ("docs", Some(("README.md", "two\n"))),
            (
                "source",
                Some(("src/lib.rs", "pub fn answer() -> u64 { 2 }\n")),
            ),
        ] {
            if let Some((file, body)) = change {
                std::fs::write(repo.join(file), body).unwrap();
            }
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-qm", n]);
            git(&repo, &["branch", "-f", n]);
            let bundle = dir.join(format!("{n}.bundle"));
            git(&repo, &["bundle", "create", bundle.to_str().unwrap(), n]);
            jobs.push((
                bundle,
                git(&repo, &["rev-parse", "HEAD"]),
                git(&repo, &["rev-parse", "HEAD^{tree}"]),
            ));
        }
        let store = LeaseStore::new(dir.join("leases"));
        Self { dir, store, jobs }
    }
    fn request(&self, job: usize, generation: u64, max_pairs: u64) -> LeaseRequest {
        let (bundle, commit, tree) = &self.jobs[job];
        LeaseRequest {
            bundle: bundle.clone(),
            commit: commit.clone(),
            tree: tree.clone(),
            job_id: format!("job-{generation}"),
            generation,
            worker: "worker-1".into(),
            max_pairs,
            kache_running: false,
            deadline: Instant::now() + Duration::from_secs(120),
        }
    }
    fn build(&self, lease: &CheckoutTargetLease) -> String {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let o = Command::new(cargo)
            .args(["build", "--locked", "--offline", "--manifest-path"])
            .arg(lease.checkout.join("Cargo.toml"))
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env("CARGO_HOME", self.dir.join("cargo-home"))
            .env("CARGO_TARGET_DIR", &lease.target)
            .env("CARGO_TERM_COLOR", "never")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "cargo build: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stderr).into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn profile(max_bytes: u64, kache: bool) -> ProfileManifest {
    let mut env = vec![EnvVar {
        key: "CARGO_TARGET_DIR".into(),
        value: "/cache/target".into(),
    }];
    if kache {
        for (key, value) in [
            ("RUSTC_WRAPPER", "/usr/bin/kache"),
            ("KACHE_RUSTC_PATH_NORMALIZE", "0"),
            ("KACHE_CC_PATH_NORMALIZE", "0"),
            ("KACHE_BUILD_SCRIPT_CACHE", "0"),
            ("KACHE_CACHE_DIR", "/cache/kache"),
            ("KACHE_CONFIG", "/cache/kache/kache.toml"),
            ("KACHE_RUNTIME_DIR", "/cache/kache/run"),
        ] {
            env.push(EnvVar {
                key: key.into(),
                value: value.into(),
            });
        }
    }
    ProfileManifest {
        schema: PROFILE_SCHEMA.into(),
        sandbox_version: SANDBOX_VERSION,
        executor: "podman".into(),
        platform: "linux/amd64".into(),
        image_digest: "11".repeat(32),
        argv: ["/usr/bin/build", "/checkout", "/work"]
            .map(String::from)
            .into(),
        env,
        network: "none".into(),
        pids: 512,
        devices: vec![],
        capabilities: vec![],
        identity: None,
        build_mount: false,
        empty_mounts: vec![],
        writable_rootfs: false,
        governed: false,
        seccomp: SeccompPolicy::runtime_default(),
        unmask_proc: false,
        systempaths_unconfined: false,
        delegated_cgroup: false,
        mode: RunMode {
            kind: "cached".into(),
            kache: kache.then(|| KacheStore {
                id: "shared-a".into(),
                mount: "/cache/kache".into(),
                daemon_unit: "kache-engine.service".into(),
            }),
            target: Some(TargetCache {
                mount: "/cache/target".into(),
                max_bytes,
            }),
            gateway: None,
        },
    }
}

fn identity() -> PairIdentity {
    PairIdentity::new(&profile(50 << 30, false), "submitter-1", "repo-a").unwrap()
}

fn mtime_ns(path: &Path) -> i64 {
    let m = std::fs::symlink_metadata(path).unwrap();
    m.mtime() * 1_000_000_000 + m.mtime_nsec()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(120)
}

#[test]
fn a_reused_pair_preserves_mtimes_and_cargo_stays_fresh() {
    let f = Fixture::new("reuse");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 2)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert_eq!(lease.provenance.target_state, "empty");
    assert_eq!(lease.provenance.previous_commit, None);
    assert_eq!(lease.provenance.commit, f.jobs[0].1);
    assert!(f.build(&lease).contains("Compiling"), "a cold pair builds");
    let (untouched, source) = (
        mtime_ns(&lease.checkout.join("untouched.txt")),
        mtime_ns(&lease.checkout.join("src/lib.rs")),
    );
    let pair = lease.provenance.id.clone();
    let release = lease.finish(deadline()).unwrap();
    assert!(release.target_bytes > 0 && !release.target_discarded);

    // The docs-only commit. Only README.md changed, so only its mtime
    // may move, and cargo has to find its target fresh beside it.
    let lease = f.store.acquire(&id, &f.request(1, 2, 2)).unwrap();
    assert_eq!(
        lease.provenance.id, pair,
        "the same pair, reused where it sits"
    );
    assert_eq!(lease.provenance.checkout, "reused-in-place");
    assert_eq!(lease.provenance.target_state, "retained");
    assert_eq!(
        lease.provenance.previous_commit.as_deref(),
        Some(f.jobs[0].1.as_str())
    );
    assert_eq!(
        std::fs::read_to_string(lease.checkout.join("README.md")).unwrap(),
        "two\n"
    );
    assert_eq!(mtime_ns(&lease.checkout.join("untouched.txt")), untouched);
    assert_eq!(mtime_ns(&lease.checkout.join("src/lib.rs")), source);
    let built = f.build(&lease);
    assert!(
        !built.contains("Compiling"),
        "cargo stays fresh over a docs commit: {built}"
    );
    lease.finish(deadline()).unwrap();

    // A rerun fetches and checks out nothing at all.
    let lease = f.store.acquire(&id, &f.request(1, 3, 2)).unwrap();
    assert_eq!(
        (
            lease.setup.clone_ms,
            lease.setup.fetch_ms,
            lease.setup.checkout_ms
        ),
        (0, 0, 0)
    );
    assert_eq!(
        lease.provenance.previous_commit.as_deref(),
        Some(f.jobs[1].1.as_str())
    );
    assert_eq!(mtime_ns(&lease.checkout.join("src/lib.rs")), source);
    lease.finish(deadline()).unwrap();

    // And a source commit still recompiles: freshness here is cargo's
    // judgement over honest mtimes, not a target nothing can dirty.
    let lease = f.store.acquire(&id, &f.request(2, 4, 2)).unwrap();
    assert!(f.build(&lease).contains("Compiling"));
    lease.finish(deadline()).unwrap();
}

#[test]
fn a_reflink_reserve_lets_two_jobs_diverge() {
    let f = Fixture::new("reserve");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 2)).unwrap();
    std::fs::create_dir_all(lease.target.join("debug/deps")).unwrap();
    std::fs::write(lease.target.join("debug/deps/lib.rlib"), "artifact-bytes").unwrap();
    std::fs::hard_link(
        lease.target.join("debug/deps/lib.rlib"),
        lease.target.join("debug/lib.rlib"),
    )
    .unwrap();
    std::os::unix::fs::symlink("deps/lib.rlib", lease.target.join("debug/link")).unwrap();
    let untouched = mtime_ns(&lease.checkout.join("untouched.txt"));
    lease.finish(deadline()).unwrap();

    let reserve = match f.store.snapshot_reserve(&id, 2, deadline()) {
        Ok(Some(r)) => r,
        Ok(None) => panic!("a free slot and a retained idle pair make a reserve"),
        Err(e) if e.contains("reflink-unsupported") => {
            // The named refusal is the contract on a filesystem
            // without FICLONE; a silent copy would be the failure.
            eprintln!("skipped divergence: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    assert_eq!(reserve.commit, f.jobs[0].1);
    assert!(
        f.store
            .snapshot_reserve(&id, 2, deadline())
            .unwrap()
            .is_none(),
        "the pool is full"
    );

    // Both jobs at once, on different commits. The second pair's
    // index holds foreign inodes, so this is also the checkout -f
    // trap's test: untouched files keeping their exact mtimes is
    // what a forced checkout would have destroyed.
    let a = f.store.acquire(&id, &f.request(1, 2, 2)).unwrap();
    let b = f.store.acquire(&id, &f.request(2, 3, 2)).unwrap();
    assert_ne!(a.provenance.id, b.provenance.id);
    assert_eq!(b.provenance.checkout, "reflink-snapshot");
    assert_eq!(b.provenance.handoff, "reflink-snapshot");
    assert_eq!(
        b.provenance.previous_commit.as_deref(),
        Some(f.jobs[0].1.as_str())
    );
    assert_eq!(mtime_ns(&b.checkout.join("untouched.txt")), untouched);
    assert!(std::fs::read_to_string(a.checkout.join("src/lib.rs"))
        .unwrap()
        .contains("{ 1 }"));
    assert!(std::fs::read_to_string(b.checkout.join("src/lib.rs"))
        .unwrap()
        .contains("{ 2 }"));
    let ino = |p: PathBuf| std::fs::symlink_metadata(p).unwrap().ino();
    assert_eq!(
        ino(b.target.join("debug/deps/lib.rlib")),
        ino(b.target.join("debug/lib.rlib")),
        "hardlinks inside the target survive the reflink"
    );
    assert_eq!(
        std::fs::read_link(b.target.join("debug/link")).unwrap(),
        PathBuf::from("deps/lib.rlib")
    );
    std::fs::write(b.target.join("debug/deps/lib.rlib"), "diverged").unwrap();
    assert_eq!(
        std::fs::read_to_string(a.target.join("debug/deps/lib.rlib")).unwrap(),
        "artifact-bytes",
        "copy-on-write: writing one pair doesn't reach the other"
    );
    // A third job finds the pool busy and falls back plain by name.
    let e = f.store.acquire(&id, &f.request(0, 4, 2)).err().unwrap();
    assert!(e.contains("lease-unavailable"), "{e}");
    let b_pair = b.provenance.id.clone();
    a.finish(deadline()).unwrap();
    b.finish(deadline()).unwrap();
    // Exact beats recent: the pair already at the job's commit wins
    // even where the other one released beside it.
    let lease = f.store.acquire(&id, &f.request(2, 5, 2)).unwrap();
    assert_eq!(lease.provenance.id, b_pair);
    assert_eq!(
        (lease.setup.fetch_ms, lease.setup.checkout_ms),
        (0, 0),
        "a rerun doesn't fetch or check out"
    );
    lease.finish(deadline()).unwrap();
    let pairs = f.store.pairs(&id, 2).unwrap();
    assert_eq!(pairs.len(), 2);
    assert!(pairs
        .iter()
        .all(|p| p.state == "idle" && p.target_bytes > 0));
}

#[test]
fn broken_custody_is_quarantined_and_a_wrong_input_costs_only_the_job() {
    let f = Fixture::new("custody");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 1)).unwrap();
    std::fs::write(lease.target.join("kept"), "x".repeat(4096)).unwrap();
    let checkout = lease.checkout.clone();
    lease.finish(deadline()).unwrap();

    // A wrong declared tree refuses before anything moves, and the
    // pair stays idle at the commit it was proved at.
    let mut wrong = f.request(1, 2, 1);
    wrong.tree = "0".repeat(40);
    let e = f.store.acquire(&id, &wrong).err().unwrap();
    assert!(e.contains("checkout-verification"), "{e}");
    let pairs = f.store.pairs(&id, 1).unwrap();
    assert_eq!(
        (pairs[0].state.as_str(), pairs[0].commit.as_str()),
        ("idle", f.jobs[0].1.as_str())
    );

    // Ignored dirt counts. Plain --porcelain wouldn't see this, and
    // the .gitignore that hides it is submitter content.
    std::fs::create_dir_all(checkout.join("ignored")).unwrap();
    std::fs::write(checkout.join("ignored/planted"), "stale").unwrap();
    let lease = f.store.acquire(&id, &f.request(1, 3, 1)).unwrap();
    assert_eq!(
        lease.provenance.checkout, "cold-clone",
        "the dirty pair isn't reused"
    );
    assert!(
        lease
            .recovered
            .iter()
            .any(|n| n.contains("unproved") && n.contains("quarantined")),
        "{:?}",
        lease.recovered
    );
    assert!(!lease.checkout.join("ignored/planted").exists());
    std::fs::write(lease.target.join("kept"), "y".repeat(4096)).unwrap();

    // Dropping a lease without finishing is a crashed worker: the
    // journal stays leased, so the next job won't trust the target.
    drop(lease);
    let lease = f.store.acquire(&id, &f.request(1, 4, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert!(
        lease.recovered.iter().any(|n| n.contains("never released")),
        "{:?}",
        lease.recovered
    );
    let pair = lease.checkout.parent().unwrap().to_path_buf();
    lease.finish(deadline()).unwrap();

    // A corrupt journal quarantines the tree rather than deleting it
    // on the journal's word, and quarantine keeps the evidence.
    std::fs::write(pair.join("journal.json"), "{not json").unwrap();
    assert!(f.store.pairs(&id, 1).unwrap_err().contains("journal"));
    let lease = f.store.acquire(&id, &f.request(0, 5, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert_eq!(lease.recovered.len(), 1);
    let quarantined = std::fs::read_dir(f.dir.join("leases/quarantine"))
        .unwrap()
        .count();
    assert_eq!(
        quarantined, 3,
        "dirty, crashed, and corrupt pairs all stay for an operator"
    );
    lease.finish(deadline()).unwrap();
}

#[test]
fn identity_separates_pairs_and_the_ceiling_discards_the_target_whole() {
    let f = Fixture::new("identity");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 1)).unwrap();
    std::fs::write(lease.target.join("kept"), "x".repeat(4096)).unwrap();
    let pair = lease.provenance.id.clone();
    lease.finish(deadline()).unwrap();
    // Another submitter, another repository, and another profile
    // fingerprint each start cold rather than sharing a target built
    // from someone else's source or another toolchain's flags.
    let mut other_profile = profile(50 << 30, false);
    other_profile.image_digest = "22".repeat(32);
    for other in [
        PairIdentity::new(&profile(50 << 30, false), "submitter-2", "repo-a").unwrap(),
        PairIdentity::new(&profile(50 << 30, false), "submitter-1", "repo-b").unwrap(),
        PairIdentity::new(&other_profile, "submitter-1", "repo-a").unwrap(),
    ] {
        assert_ne!(other.pair_id(0), pair);
        let lease = f.store.acquire(&other, &f.request(0, 2, 1)).unwrap();
        assert_eq!(lease.provenance.checkout, "cold-clone");
        lease.finish(deadline()).unwrap();
    }
    // A wrapped target whose store is down gets no lease at all.
    let wrapped = PairIdentity::new(&profile(50 << 30, true), "submitter-1", "repo-a").unwrap();
    let e = f
        .store
        .acquire(&wrapped, &f.request(0, 3, 1))
        .err()
        .unwrap();
    assert!(e.contains("wrapped-target-store-down"), "{e}");
    // A hermetic or kache-only profile has no pair to key.
    let mut hermetic = profile(50 << 30, false);
    hermetic.mode = RunMode::hermetic();
    hermetic.env.retain(|e| e.key != "CARGO_TARGET_DIR");
    assert!(PairIdentity::new(&hermetic, "s", "r").is_err());

    // Over the ceiling at release, the target goes whole and the
    // checkout stays: the next lease reuses the mtimes with an empty
    // target, which is a cold build that leaves a warm pair again.
    let small = PairIdentity::new(&profile(1024, false), "submitter-1", "repo-a").unwrap();
    let lease = f.store.acquire(&small, &f.request(0, 4, 1)).unwrap();
    let untouched = mtime_ns(&lease.checkout.join("untouched.txt"));
    std::fs::write(lease.target.join("big"), "x".repeat(1 << 20)).unwrap();
    let release = lease.finish(deadline()).unwrap();
    assert!(release.target_discarded && release.target_bytes == 0);
    let lease = f.store.acquire(&small, &f.request(1, 5, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "reused-in-place");
    assert_eq!(lease.provenance.target_state, "empty");
    assert_eq!(mtime_ns(&lease.checkout.join("untouched.txt")), untouched);
    lease.finish(deadline()).unwrap();
}
