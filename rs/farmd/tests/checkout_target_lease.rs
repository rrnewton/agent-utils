//! Checkout-plus-target leases against real git bundles and, for the
//! reuse path, real cargo. The mtime assertions are the point: a
//! lease that restamps the checkout would still pass every
//! cleanliness check here and earn none of the measured saving.

// Not on Windows: leases over checkouts belong to the worker the client hasn't got.
#![cfg(not(windows))]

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
        limits: "cgroup".into(),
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
    let a_pair = a.provenance.id.clone();
    a.finish(deadline()).unwrap();
    // Released clearly later, so recency alone would pick b. The
    // earlier version of this assertion asked for b's own commit,
    // which either rule satisfied.
    std::thread::sleep(Duration::from_millis(10));
    b.finish(deadline()).unwrap();
    // Exact beats recent: the pair already at the job's commit wins
    // even though the other one released after it.
    let lease = f.store.acquire(&id, &f.request(1, 5, 2)).unwrap();
    assert_eq!(lease.provenance.id, a_pair);
    assert_eq!(
        (lease.setup.fetch_ms, lease.setup.checkout_ms),
        (0, 0),
        "a rerun doesn't fetch or check out"
    );
    lease.finish(deadline()).unwrap();
    let pairs = f.store.pairs(&id, 2).unwrap();
    assert_eq!(pairs.len(), 2);
    // Shrinking the configured width doesn't free a higher slot's
    // disk, so admission still sees both pairs.
    assert_eq!(f.store.pairs(&id, 1).unwrap().len(), 2);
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

fn refs(lease: &CheckoutTargetLease) -> Vec<(String, String)> {
    git(
        &lease.checkout,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    )
    .lines()
    .filter(|l| !l.is_empty())
    .map(|l| {
        let (name, oid) = l.split_once(' ').unwrap();
        (name.to_string(), oid.to_string())
    })
    .collect()
}

#[test]
fn a_target_changed_between_attempts_isnt_warm() {
    let f = Fixture::new("target-proof");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 1)).unwrap();
    std::fs::create_dir_all(lease.target.join("debug")).unwrap();
    std::fs::write(lease.target.join("debug/kept"), "x".repeat(4096)).unwrap();
    let target = lease.target.clone();
    lease.finish(deadline()).unwrap();

    // An operator reclaiming build output is the ordinary version of
    // this. The journal still remembers a retained target, and the
    // lease has to judge the tree in front of it instead.
    std::fs::remove_dir_all(target.join("debug")).unwrap();
    let lease = f.store.acquire(&id, &f.request(1, 2, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert_eq!(lease.provenance.target_state, "empty");
    assert!(
        lease
            .recovered
            .iter()
            .any(|n| n.contains("unproved in its target") && n.contains("quarantined")),
        "{:?}",
        lease.recovered
    );
    let target = lease.target.clone();
    lease.finish(deadline()).unwrap();

    // The reverse: something repopulated a target the journal calls
    // empty, which must not arrive as a free retained target.
    std::fs::write(target.join("planted"), "stale").unwrap();
    let lease = f.store.acquire(&id, &f.request(1, 3, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert_eq!(lease.provenance.target_state, "empty");
    assert!(!lease.target.join("planted").exists());
    std::fs::write(lease.target.join("kept"), "x".repeat(4096)).unwrap();
    let target = lease.target.clone();
    lease.finish(deadline()).unwrap();

    // Same size, same allocation, different moment: bytes alone
    // wouldn't have caught this one.
    std::thread::sleep(Duration::from_millis(10));
    std::fs::write(target.join("kept"), "y".repeat(4096)).unwrap();
    let lease = f.store.acquire(&id, &f.request(1, 4, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert!(
        lease
            .recovered
            .iter()
            .any(|n| n.contains("unproved in its target")),
        "{:?}",
        lease.recovered
    );
    std::fs::write(lease.target.join("kept"), "z".repeat(4096)).unwrap();
    let target = lease.target.clone();
    lease.finish(deadline()).unwrap();

    // A donor gets the same judgement, or housekeeping would reflink
    // an emptied reserve wearing a retained journal.
    std::fs::remove_file(target.join("kept")).unwrap();
    let e = f.store.snapshot_reserve(&id, 2, deadline()).unwrap_err();
    assert!(e.contains("unproved"), "{e}");
}

#[test]
fn a_leased_checkout_names_only_its_own_bundle() {
    let f = Fixture::new("refs");
    let id = identity();
    let repo = f.dir.join("repo");
    let (c1, c2) = (f.jobs[0].1.clone(), f.jobs[1].1.clone());
    let bundle = |name: &str, refs: &[&str]| {
        let at = f.dir.join(name);
        let mut args = vec!["bundle", "create", at.to_str().unwrap()];
        args.extend(refs);
        git(&repo, &args);
        at
    };
    let ask = |job: usize, generation: u64, bundle: PathBuf| {
        let mut req = f.request(job, generation, 1);
        req.bundle = bundle;
        req
    };

    git(&repo, &["branch", "-f", "base", "one"]);
    git(&repo, &["tag", "-f", "-a", "-m", "pinned", "pinned", "one"]);
    let tag_a = git(&repo, &["rev-parse", "pinned"]);
    let a = bundle("refs-a.bundle", &["one", "base", "pinned"]);
    let lease = f.store.acquire(&id, &ask(0, 1, a)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert_eq!(
        refs(&lease),
        vec![
            ("refs/heads/base".into(), c1.clone()),
            ("refs/heads/one".into(), c1.clone()),
            ("refs/tags/pinned".into(), tag_a),
        ],
        "a cold pair carries its bundle's refs and no origin git guessed at"
    );
    assert_eq!(
        std::fs::read_to_string(lease.checkout.join(".git/HEAD"))
            .unwrap()
            .trim(),
        c1
    );
    // Pool history a job must never be able to read back. A container
    // mounts the checkout read-only, so this is custody damage rather
    // than a job's doing, and canonicalisation has to clear it anyway.
    git(
        &lease.checkout,
        &["update-ref", "refs/remotes/origin/main", &c1],
    );
    git(&lease.checkout, &["update-ref", "refs/notes/n", &c1]);
    git(
        &lease.checkout,
        &["config", "remote.origin.url", "/elsewhere.bundle"],
    );
    std::fs::write(lease.checkout.join(".git/FETCH_HEAD"), "stale\n").unwrap();
    std::fs::create_dir_all(lease.checkout.join(".git/logs")).unwrap();
    std::fs::write(lease.checkout.join(".git/logs/HEAD"), "stale\n").unwrap();
    std::fs::write(lease.target.join("kept"), "x".repeat(4096)).unwrap();
    lease.finish(deadline()).unwrap();

    // The next bundle moved its base and its tag, dropped `one`, and
    // added a branch. A validation-shaped job reading a base ref has
    // to get this bundle's answer, not the pool's.
    git(&repo, &["branch", "-f", "base", "docs"]);
    git(
        &repo,
        &["tag", "-f", "-a", "-m", "pinned", "pinned", "docs"],
    );
    let tag_b = git(&repo, &["rev-parse", "pinned"]);
    git(&repo, &["branch", "-f", "extra", "docs"]);
    let b = bundle("refs-b.bundle", &["docs", "base", "pinned", "extra"]);
    let lease = f.store.acquire(&id, &ask(1, 2, b)).unwrap();
    assert_eq!(lease.provenance.checkout, "reused-in-place");
    assert_eq!(
        refs(&lease),
        vec![
            ("refs/heads/base".into(), c2.clone()),
            ("refs/heads/docs".into(), c2.clone()),
            ("refs/heads/extra".into(), c2.clone()),
            ("refs/tags/pinned".into(), tag_b),
        ]
    );
    for gone in ["FETCH_HEAD", "logs"] {
        assert!(
            !lease.checkout.join(".git").join(gone).exists(),
            "{gone} survived the lease"
        );
    }
    let config = std::fs::read_to_string(lease.checkout.join(".git/config")).unwrap();
    assert!(!config.contains("remote"), "{config}");
    lease.finish(deadline()).unwrap();

    // The same commit under a different bundle is a different input,
    // so a rerun still canonicalises even though it checks out nothing.
    git(&repo, &["branch", "-f", "base", "one"]);
    let c = bundle("refs-c.bundle", &["docs", "base"]);
    let lease = f.store.acquire(&id, &ask(1, 3, c)).unwrap();
    assert_eq!(lease.setup.checkout_ms, 0);
    assert_eq!(
        refs(&lease),
        vec![
            ("refs/heads/base".into(), c1.clone()),
            ("refs/heads/docs".into(), c2.clone()),
        ]
    );
    lease.finish(deadline()).unwrap();

    // And a HEAD-only bundle, the farm's ordinary shape, leases with
    // no refs at all rather than whatever the pair saw last.
    git(&repo, &["checkout", "-q", "docs"]);
    let d = bundle("refs-d.bundle", &["HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);
    let lease = f.store.acquire(&id, &ask(1, 4, d)).unwrap();
    assert_eq!(refs(&lease), Vec::<(String, String)>::new());
    assert_eq!(
        std::fs::read_to_string(lease.checkout.join(".git/HEAD"))
            .unwrap()
            .trim(),
        c2
    );
    lease.finish(deadline()).unwrap();
}

#[test]
fn a_failed_delta_costs_the_pair_and_not_the_job() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("delta");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 1)).unwrap();
    std::fs::write(lease.target.join("kept"), "x".repeat(4096)).unwrap();
    let checkout = lease.checkout.clone();
    lease.finish(deadline()).unwrap();

    // A checkout git can verify but can't move: the delta leaves a
    // dirty tree, which the final proof catches. Another pair can
    // serve this job, so broken custody in one slot must not fail it.
    std::fs::set_permissions(
        checkout.join("README.md"),
        std::fs::Permissions::from_mode(0o400),
    )
    .unwrap();
    std::fs::set_permissions(&checkout, std::fs::Permissions::from_mode(0o500)).unwrap();
    let lease = f.store.acquire(&id, &f.request(1, 2, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert_eq!(lease.provenance.commit, f.jobs[1].1);
    assert!(
        lease
            .recovered
            .iter()
            .any(|n| n.contains("checkout-target-lease-delta")),
        "{:?}",
        lease.recovered
    );
    // A busy pool answers inside the setup bound it was given,
    // rather than paying the full lock grace past it.
    let mut req = f.request(1, 3, 1);
    req.deadline = Instant::now() + Duration::from_millis(50);
    let at = Instant::now();
    let e = f.store.acquire(&id, &req).err().unwrap();
    assert!(
        e.contains("lease-unavailable") || e.contains("setup-timeout"),
        "{e}"
    );
    assert!(
        at.elapsed() < Duration::from_millis(400),
        "a busy slot spent {:?} against a 50ms bound",
        at.elapsed()
    );
    lease.finish(deadline()).unwrap();
    for entry in std::fs::read_dir(f.dir.join("leases/quarantine")).unwrap() {
        let _ = std::fs::set_permissions(
            entry.unwrap().path().join("checkout"),
            std::fs::Permissions::from_mode(0o700),
        );
    }
}

/// A checkout whose proof can't finish inside its bound, without
/// asking the clock to be precise about it. `.git/HEAD` becomes a
/// FIFO, and the writer's open blocks until the proof opens it for
/// reading, so the writer knows the proof is in the read before it
/// holds the answer back past the deadline. What the test asserts is
/// the error's name and where the pair stands, never an elapsed time.
///
/// Callers pass a truncated commit, because the right one wouldn't
/// test the judgement: a proof that read it late would move on to git,
/// and git would name the spent bound on its own. A HEAD that
/// mismatches is the answer a proof must refuse to judge, so only a
/// deadline checked before the comparison keeps this pair out of
/// quarantine. The writer closes as soon as it has written, since the
/// pipe holds the bytes until the reader drains them and the close is
/// the end of file the read waits for.
fn stall_head(checkout: &Path, contents: &str, until: Instant) -> std::thread::JoinHandle<()> {
    use std::io::Write;
    let head = checkout.join(".git/HEAD");
    std::fs::remove_file(&head).unwrap();
    assert!(Command::new("mkfifo")
        .arg(&head)
        .status()
        .unwrap()
        .success());
    let contents = contents.to_string();
    std::thread::spawn(move || {
        let mut f = std::fs::OpenOptions::new().write(true).open(&head).unwrap();
        std::thread::sleep(
            until.saturating_duration_since(Instant::now()) + Duration::from_millis(50),
        );
        f.write_all(format!("{contents}\n").as_bytes()).unwrap();
    })
}

fn restore_head(checkout: &Path, commit: &str, writer: std::thread::JoinHandle<()>) {
    use std::os::unix::fs::OpenOptionsExt;
    let head = checkout.join(".git/HEAD");
    // A host stall before the proof would leave the writer blocked in
    // its open, with the deadline already spent at the scan. A
    // nonblocking reader lets it finish either way, so the test can't
    // wedge on the load it exists to imitate.
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&head)
        .unwrap();
    writer.join().unwrap();
    drop(reader);
    std::fs::remove_file(&head).unwrap();
    std::fs::write(&head, format!("{commit}\n")).unwrap();
}

#[test]
fn a_setup_timeout_isnt_broken_custody() {
    let f = Fixture::new("timeout");
    let id = identity();
    let lease = f.store.acquire(&id, &f.request(0, 1, 1)).unwrap();
    std::fs::write(lease.target.join("kept"), "x".repeat(4096)).unwrap();
    let (checkout, pair) = (lease.checkout.clone(), lease.provenance.id.clone());
    lease.finish(deadline()).unwrap();
    let quarantined = || {
        std::fs::read_dir(f.dir.join("leases/quarantine"))
            .unwrap()
            .count()
    };

    // Setup bounds exist because hosts run hot, and a loaded
    // `git status` missing a tight one used to cost the pool a
    // healthy pair. The initial proof times out here, before the
    // journal moves, so the pair has to stand idle at the commit it
    // was proved at, with nothing in quarantine. The delta and the
    // final proof share the classification this exercises.
    let mut req = f.request(1, 2, 1);
    req.deadline = Instant::now() + Duration::from_secs(2);
    let writer = stall_head(&checkout, &f.jobs[0].1[..32], req.deadline);
    let e = f.store.acquire(&id, &req).err().unwrap();
    assert!(e.starts_with("setup-timeout"), "{e}");
    assert_eq!(quarantined(), 0, "a timeout quarantined a healthy pair");
    let pairs = f.store.pairs(&id, 1).unwrap();
    assert_eq!(
        (
            pairs[0].state.as_str(),
            pairs[0].commit.as_str(),
            pairs[0].pair_id.as_str()
        ),
        ("idle", f.jobs[0].1.as_str(), pair.as_str())
    );
    restore_head(&checkout, &f.jobs[0].1, writer);

    // And the pair the timeout spared is the pair the next job reuses,
    // target and all.
    let lease = f.store.acquire(&id, &f.request(1, 3, 1)).unwrap();
    assert_eq!(lease.provenance.id, pair);
    assert_eq!(lease.provenance.checkout, "reused-in-place");
    assert_eq!(lease.provenance.target_state, "retained");
    assert_eq!(
        std::fs::read_to_string(lease.target.join("kept")).unwrap(),
        "x".repeat(4096)
    );
    let checkout = lease.checkout.clone();

    // Release gets the same judgement. A proof that times out there
    // isn't dirt, so the error names the timeout rather than custody,
    // and the journal stays leased: the next acquire disposes of the
    // pair through the crash path instead of trusting a checkout
    // nobody proved. That's what a delta or final-proof timeout
    // leaves behind too, since the journal went to `leased` before
    // either ran.
    let bound = Instant::now() + Duration::from_secs(1);
    let writer = stall_head(&checkout, &f.jobs[1].1[..32], bound);
    let e = lease.finish(bound).unwrap_err();
    assert!(e.starts_with("setup-timeout"), "{e}");
    assert_eq!(quarantined(), 0);
    let pairs = f.store.pairs(&id, 1).unwrap();
    assert_eq!(
        (pairs[0].state.as_str(), pairs[0].commit.as_str()),
        ("leased", f.jobs[1].1.as_str())
    );
    restore_head(&checkout, &f.jobs[1].1, writer);

    let lease = f.store.acquire(&id, &f.request(1, 4, 1)).unwrap();
    assert_eq!(lease.provenance.checkout, "cold-clone");
    assert!(
        lease.recovered.iter().any(|n| n.contains("never released")),
        "{:?}",
        lease.recovered
    );
    assert_eq!(quarantined(), 1);
    lease.finish(deadline()).unwrap();
}
