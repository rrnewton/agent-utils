//! The transaction's guarantees, each judged by what actually
//! happened: which processes a supervisor was asked to run, what the
//! pointer names, and which directories still stand. A refusal that
//! claims to be pre-execution has to leave the supervisor's event
//! list empty, or it isn't one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use crate::engine::upgrade_in_mode;
use crate::manifest::hex;
use crate::store::delete_version;
use crate::*;

const TARGET: &str = "x86_64-unknown-linux-gnu";

fn commit(digit: char) -> String {
    std::iter::repeat_n(digit, 40).collect()
}

fn release_key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn peer_from(signing: &SigningKey) -> AuthenticatedPeer {
    let nonce = [3u8; 32];
    let signature = signing.sign(&peer_challenge_message(&nonce));
    AuthenticatedPeer::verify(
        "release-source",
        &hex(signing.verifying_key().as_bytes()),
        &nonce,
        &hex(&signature.to_bytes()),
    )
    .expect("the fixture peer signs its own challenge")
}

/// A source that offers whatever the test put in it, and remembers
/// whether anyone asked.
struct FakeSource {
    peer: AuthenticatedPeer,
    manifest: Option<Vec<u8>>,
    files: BTreeMap<String, Vec<u8>>,
    manifest_fetches: usize,
    file_fetches: usize,
}

impl FakeSource {
    fn new() -> Self {
        Self {
            peer: peer_from(&SigningKey::from_bytes(&[9u8; 32])),
            manifest: None,
            files: BTreeMap::new(),
            manifest_fetches: 0,
            file_fetches: 0,
        }
    }
}

impl AuthenticatedSource for FakeSource {
    fn peer(&self) -> &AuthenticatedPeer {
        &self.peer
    }

    fn fetch_manifest(
        &mut self,
        _runner: &str,
        _target_triple: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        self.manifest_fetches += 1;
        Ok(self.manifest.clone())
    }

    fn fetch_file(&mut self, file: &ArtifactFile, sink: &mut dyn Write) -> Result<(), String> {
        self.file_fetches += 1;
        let bytes = self
            .files
            .get(&file.path)
            .ok_or_else(|| format!("the fixture holds no {}", file.path))?;
        sink.write_all(bytes).map_err(|error| error.to_string())
    }
}

/// A supervisor that records every execution it was asked for, and
/// can find one version directory unhealthy.
#[derive(Default)]
struct FakeSupervisor {
    events: Vec<String>,
    unhealthy: BTreeSet<String>,
    watch: Option<PathBuf>,
    watched_at_health: Option<bool>,
    probe_error: Option<String>,
}

impl FakeSupervisor {
    fn name(directory: &Path) -> String {
        directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

impl Supervisor for FakeSupervisor {
    fn probe_staged(&mut self, directory: &Path, _manifest: &Manifest) -> Result<(), String> {
        self.events.push(format!("probe:{}", Self::name(directory)));
        self.probe_error.take().map_or(Ok(()), Err)
    }

    fn drain(&mut self) -> Result<(), String> {
        self.events.push("drain".to_owned());
        Ok(())
    }

    fn handoff(&mut self, directory: &Path) -> Result<(), String> {
        self.events.push(format!("handoff:{}", Self::name(directory)));
        Ok(())
    }

    fn restart(&mut self, directory: &Path) -> Result<(), String> {
        self.events
            .push(format!("restart:{}", Self::name(directory)));
        Ok(())
    }

    fn health(&mut self, directory: &Path) -> Result<(), String> {
        self.events.push(format!("health:{}", Self::name(directory)));
        if let Some(watch) = &self.watch {
            self.watched_at_health = Some(watch.exists());
        }
        if self.unhealthy.contains(&Self::name(directory)) {
            Err("no completed pass within the bound".to_owned())
        } else {
            Ok(())
        }
    }

    fn retire_old(&mut self, directory: &Path) -> Result<(), String> {
        self.events
            .push(format!("retire:{}", Self::name(directory)));
        Ok(())
    }
}

/// One enrolled store in a scratch directory, cleaned up afterwards.
struct Fixture {
    root: PathBuf,
    store: Store,
    old_directory: String,
}

impl Fixture {
    fn new(layout: Layout) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "runner-upgrade-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = delete_version(&root);
        let store = Store::new(&root, layout);
        let old_directory = format!("6-{}", &commit('a')[..12]);
        let binary = store.version_dir(&old_directory).join("bin/runner");
        fs::create_dir_all(binary.parent().expect("a parent")).expect("fixture dirs");
        fs::write(&binary, b"the running binary").expect("fixture binary");
        store
            .initialize(InstalledRelease {
                release_sequence: 6,
                commit: commit('a'),
                version: "1.6.0".to_owned(),
                directory: old_directory.clone(),
            })
            .expect("enrollment");
        Self {
            root,
            store,
            old_directory,
        }
    }

    fn policy(&self, runner: &str) -> Policy {
        let key = ReleaseKey::from_hex(
            "release-2026",
            &hex(release_key().verifying_key().as_bytes()),
        )
        .expect("fixture key");
        Policy {
            runner: runner.to_owned(),
            target_triple: TARGET.to_owned(),
            wire: None,
            keys: ReleaseKeyring {
                active: vec![key],
                revoked: BTreeSet::new(),
            },
            max_total_bytes: 1024 * 1024,
            state_schema: None,
            allow_state_schema_change: false,
        }
    }

    fn old_dir(&self) -> PathBuf {
        self.store.version_dir(&self.old_directory)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = delete_version(&self.root);
    }
}

/// Build and sign one release, returning its manifest bytes and the
/// file bytes a source should serve.
fn offer(
    runner: &str,
    sequence: u64,
    digit: char,
) -> (Manifest, BTreeMap<String, Vec<u8>>) {
    let files: BTreeMap<String, Vec<u8>> = [
        ("bin/runner".to_owned(), format!("binary {sequence}").into_bytes()),
        ("share/data.txt".to_owned(), b"data".to_vec()),
    ]
    .into_iter()
    .collect();
    let manifest = Manifest {
        schema: MANIFEST_SCHEMA.to_owned(),
        runner: runner.to_owned(),
        target_triple: TARGET.to_owned(),
        commit: commit(digit),
        version: format!("1.{sequence}.0"),
        release_sequence: sequence,
        wire: None,
        state_schema: None,
        entrypoint: "bin/runner".to_owned(),
        files: files
            .iter()
            .map(|(path, bytes)| ArtifactFile {
                path: path.clone(),
                sha256: hex(&Sha256::digest(bytes)),
                size: bytes.len() as u64,
                executable: path.starts_with("bin/"),
            })
            .collect(),
        key_id: "release-2026".to_owned(),
        signature: String::new(),
    };
    (sign(manifest), files)
}

fn sign(mut manifest: Manifest) -> Manifest {
    manifest.signature =
        hex(&release_key().sign(&manifest.canonical_bytes()).to_bytes());
    manifest
}

fn bytes(manifest: &Manifest) -> Vec<u8> {
    serde_json::to_vec(manifest).expect("manifest JSON")
}

fn source_with(manifest: &Manifest, files: BTreeMap<String, Vec<u8>>) -> FakeSource {
    let mut source = FakeSource::new();
    source.manifest = Some(bytes(manifest));
    source.files = files;
    source
}

fn run(
    fixture: &Fixture,
    policy: &Policy,
    source: &mut FakeSource,
    supervisor: &mut FakeSupervisor,
) -> Result<Outcome, String> {
    upgrade_in_mode(
        &fixture.store,
        policy,
        Mode::DrainThenRestart,
        source,
        supervisor,
        &|_, _| Ancestry::Unknown,
    )
}

#[test]
fn tampered_artifact_bytes_refuse_before_any_execution() {
    let fixture = Fixture::new(Layout::Symlink);
    let (manifest, mut files) = offer("example-runner", 7, 'b');
    // Same length, different last byte: size alone can't catch this.
    files.get_mut("bin/runner").expect("file")[7] = b'8';
    let mut source = source_with(&manifest, files);
    let mut supervisor = FakeSupervisor::default();
    let error = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    )
    .expect_err("tampered bytes refuse");
    assert!(error.contains("SHA-256"), "{error}");
    assert!(supervisor.events.is_empty(), "{:?}", supervisor.events);
    assert_eq!(
        fixture.store.pointer().expect("pointer").as_deref(),
        Some(fixture.old_directory.as_str())
    );
    assert!(!fixture.store.version_dir(&manifest.directory_name()).exists());
    assert!(fixture.store.load().expect("state").journal.is_none());
}

#[test]
fn a_rewritten_manifest_and_a_revoked_key_refuse_before_any_file() {
    let fixture = Fixture::new(Layout::Symlink);
    let (mut manifest, files) = offer("example-runner", 7, 'b');
    // The source raises the sequence after signing. The signature
    // covers the sequence, so this is a forgery, not an edit.
    manifest.release_sequence = 99;
    let mut source = source_with(&manifest, files.clone());
    let mut supervisor = FakeSupervisor::default();
    let error = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    )
    .expect_err("a rewritten manifest refuses");
    assert!(error.contains("does not verify"), "{error}");
    assert_eq!(source.file_fetches, 0);
    assert!(supervisor.events.is_empty());

    let (manifest, _) = offer("example-runner", 7, 'b');
    let mut policy = fixture.policy("example-runner");
    policy.keys.revoked.insert("release-2026".to_owned());
    let mut source = source_with(&manifest, files);
    let error = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect_err("a revoked key refuses however valid its signature");
    assert!(error.contains("revoked"), "{error}");
    assert_eq!(source.file_fetches, 0);
    assert!(supervisor.events.is_empty());
}

#[test]
fn the_wrong_target_refuses_before_any_file() {
    let fixture = Fixture::new(Layout::Symlink);
    let (mut manifest, files) = offer("example-runner", 7, 'b');
    manifest.target_triple = "aarch64-unknown-linux-gnu".to_owned();
    let manifest = sign(manifest);
    let mut source = source_with(&manifest, files);
    let mut supervisor = FakeSupervisor::default();
    let error = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    )
    .expect_err("another target's release refuses");
    assert!(error.contains("aarch64-unknown-linux-gnu"), "{error}");
    assert_eq!(source.file_fetches, 0);
    assert!(supervisor.events.is_empty());
}

#[test]
fn semver_never_moves_a_runner_backwards() {
    let fixture = Fixture::new(Layout::Symlink);
    // A side branch can carry any version number it likes. The floor
    // is the signed sequence, so 9.9.9 at sequence 5 still refuses.
    let (mut manifest, files) = offer("example-runner", 5, 'c');
    manifest.version = "9.9.9".to_owned();
    let manifest = sign(manifest);
    let mut source = source_with(&manifest, files.clone());
    let mut supervisor = FakeSupervisor::default();
    let policy = fixture.policy("example-runner");
    let error = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect_err("a lower sequence refuses");
    assert!(error.contains("floor"), "{error}");
    assert!(supervisor.events.is_empty());

    // The floor itself, under a different commit, is a replay.
    let (manifest, _) = offer("example-runner", 6, 'c');
    let mut source = source_with(&manifest, files.clone());
    let error = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect_err("the floor under another commit refuses");
    assert!(error.contains("floor"), "{error}");

    // And a higher sequence doesn't rescue a commit the local
    // ancestry check proved isn't a successor.
    let (manifest, _) = offer("example-runner", 7, 'c');
    let mut source = source_with(&manifest, files);
    let error = upgrade_in_mode(
        &fixture.store,
        &policy,
        Mode::DrainThenRestart,
        &mut source,
        &mut supervisor,
        &|_, _| Ancestry::NotAncestor,
    )
    .expect_err("a proved side branch refuses");
    assert!(error.contains("not an ancestor"), "{error}");
    assert_eq!(source.file_fetches, 0);
    assert!(supervisor.events.is_empty());
}

#[test]
fn a_mixed_wire_refuses_in_both_directions() {
    let fixture = Fixture::new(Layout::Symlink);
    let mut policy = fixture.policy("example-runner");
    policy.wire = Some("farmd/wire/v4".to_owned());
    let mut supervisor = FakeSupervisor::default();

    let (mut manifest, files) = offer("example-runner", 7, 'b');
    manifest.wire = Some("farmd/wire/v5".to_owned());
    let mut source = source_with(&sign(manifest), files.clone());
    let error = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect_err("the next wire is a fleet move");
    assert!(error.contains("coordinated fleet upgrade"), "{error}");

    // Silence about the wire isn't agreement with it.
    let (manifest, _) = offer("example-runner", 7, 'b');
    let mut source = source_with(&manifest, files);
    let error = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect_err("no wire named refuses too");
    assert!(error.contains("exactly farmd/wire/v4"), "{error}");
    assert_eq!(source.file_fetches, 0);
    assert!(supervisor.events.is_empty());
}

#[test]
fn the_worker_and_launcher_refuse_until_adoption_exists() {
    let fixture = Fixture::new(Layout::Symlink);
    for runner in ["farmd-worker", "farmd-launcher", "vibe-talk", "nobody-surveyed-this"] {
        let (manifest, files) = offer(runner, 7, 'b');
        let mut source = source_with(&manifest, files);
        let mut supervisor = FakeSupervisor::default();
        let error = upgrade(
            &fixture.store,
            &fixture.policy(runner),
            &mut source,
            &mut supervisor,
            &|_, _| Ancestry::Unknown,
        )
        .expect_err("the inventory refuses this runner");
        assert!(error.contains("does not self-upgrade"), "{runner}: {error}");
        // The source wasn't even asked, so wiring one up can't
        // quietly enable a runner the survey judged unsafe.
        assert_eq!(source.manifest_fetches, 0, "{runner}");
        assert!(supervisor.events.is_empty(), "{runner}");
    }
    let worker = builtin_eligibility("farmd-worker");
    assert!(
        matches!(worker, Eligibility::Refuse(reason) if reason.contains("adopting")),
        "{worker:?}"
    );
}

#[test]
fn an_unhealthy_candidate_rolls_back_and_the_old_version_never_goes() {
    let fixture = Fixture::new(Layout::Symlink);
    let (manifest, files) = offer("example-runner", 7, 'b');
    let mut source = source_with(&manifest, files.clone());
    let mut supervisor = FakeSupervisor::default();
    supervisor.unhealthy.insert(manifest.directory_name());
    let policy = fixture.policy("example-runner");
    let outcome = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect("a failed candidate is an outcome, not an error");
    assert!(matches!(outcome, Outcome::RolledBack { .. }), "{outcome:?}");
    assert_eq!(
        supervisor.events,
        vec![
            format!("health:{}", fixture.old_directory),
            format!("probe:{}", manifest.directory_name()),
            "drain".to_owned(),
            format!("restart:{}", manifest.directory_name()),
            format!("health:{}", manifest.directory_name()),
            format!("restart:{}", fixture.old_directory),
            format!("health:{}", fixture.old_directory),
        ]
    );
    assert!(fixture.old_dir().is_dir());
    assert_eq!(
        fs::read(fixture.old_dir().join("bin/runner")).expect("old binary"),
        b"the running binary"
    );
    let state = fixture.store.load().expect("state");
    assert_eq!(state.current.directory, fixture.old_directory);
    assert_eq!(state.floor, 7, "the floor keeps the failed sequence");
    assert!(state.journal.is_none());
    assert!(state.pending_cleanup.is_empty());

    // Offering the same release again refuses at the floor, without
    // executing anything, which is what stops the retry loop.
    let mut source = source_with(&manifest, files);
    let before = supervisor.events.len();
    let error = run(&fixture, &policy, &mut source, &mut supervisor)
        .expect_err("a release that failed here doesn't come back");
    assert!(error.contains("floor"), "{error}");
    assert_eq!(supervisor.events.len(), before);
    assert!(fixture.old_dir().is_dir());
}

#[test]
fn the_old_version_goes_only_after_the_candidate_proves_healthy() {
    let fixture = Fixture::new(Layout::Symlink);
    let (manifest, files) = offer("example-runner", 7, 'b');
    let mut source = source_with(&manifest, files);
    let mut supervisor = FakeSupervisor {
        watch: Some(fixture.old_dir()),
        ..FakeSupervisor::default()
    };
    let outcome = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    )
    .expect("a healthy candidate upgrades");
    assert!(
        matches!(
            outcome,
            Outcome::Upgraded {
                cleanup_deferred: false,
                ..
            }
        ),
        "{outcome:?}"
    );
    // The old directory still stood while health was being judged,
    // and only the verdict let it go.
    assert_eq!(supervisor.watched_at_health, Some(true));
    assert!(!fixture.old_dir().exists());
    assert_eq!(
        fixture.store.pointer().expect("pointer").as_deref(),
        Some(manifest.directory_name().as_str())
    );
    let state = fixture.store.load().expect("state");
    assert_eq!((state.floor, state.current.release_sequence), (7, 7));
    assert!(state.pending_cleanup.is_empty() && state.journal.is_none());
    // The staged copy is sealed and carries the exact signed bytes.
    let staged = fixture.store.version_dir(&manifest.directory_name());
    assert_eq!(
        fs::read(staged.join("manifest.json")).expect("stored manifest"),
        bytes(&manifest)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(staged.join("bin/runner"))
            .expect("binary")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o500);
    }
}

#[test]
fn a_pointer_file_layout_never_overwrites_the_running_executable() {
    // The Windows shape, exercised through the layout rather than the
    // platform: versioned directories, a pointer file, and cleanup
    // deferred to the next start because the old executable is locked.
    let fixture = Fixture::new(Layout::PointerFile);
    let (manifest, files) = offer("example-runner", 7, 'b');
    let mut source = source_with(&manifest, files);
    let mut supervisor = FakeSupervisor::default();
    let outcome = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    )
    .expect("the candidate upgrades");
    assert!(
        matches!(
            outcome,
            Outcome::Upgraded {
                cleanup_deferred: true,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("current")).expect("pointer file"),
        format!("{}\n", manifest.directory_name())
    );
    assert_eq!(
        fs::read(fixture.old_dir().join("bin/runner")).expect("old binary"),
        b"the running binary",
        "the running executable wasn't written to"
    );
    assert_eq!(
        fixture.store.load().expect("state").pending_cleanup,
        vec![fixture.old_directory.clone()]
    );

    // The next start finishes what the restart couldn't.
    let remaining = retry_pending_cleanup(&fixture.store).expect("cleanup");
    assert!(remaining.is_empty());
    assert!(!fixture.old_dir().exists());
    assert!(fixture.store.version_dir(&manifest.directory_name()).is_dir());
}

#[test]
fn recovery_believes_the_pointer_about_the_flip() {
    let fixture = Fixture::new(Layout::Symlink);
    let (manifest, files) = offer("example-runner", 7, 'b');
    // Stage the candidate for real, then stop the transaction where a
    // crash would: pointer flipped, health never proved.
    let mut source = source_with(&manifest, files);
    let mut supervisor = FakeSupervisor {
        probe_error: Some("the fixture stops the transaction".to_owned()),
        ..FakeSupervisor::default()
    };
    let _ = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    );
    let mut state = fixture.store.load().expect("state");
    state.journal = Some(Journal {
        phase: Phase::HealthChecking,
        old: state.current.clone(),
        new: InstalledRelease::from(&manifest),
    });
    fixture.store.save(&state).expect("journal");
    fixture
        .store
        .flip_pointer(&manifest.directory_name())
        .expect("flip");

    let mut supervisor = FakeSupervisor::default();
    let recovery = recover(&fixture.store, &mut supervisor).expect("recovery");
    assert_eq!(recovery, Recovery::RolledBack);
    assert_eq!(
        supervisor.events,
        vec![
            format!("restart:{}", fixture.old_directory),
            format!("health:{}", fixture.old_directory),
        ]
    );
    let state = fixture.store.load().expect("state");
    assert_eq!(state.current.directory, fixture.old_directory);
    assert_eq!(state.floor, 7);
    assert!(fixture.old_dir().is_dir());
}

#[test]
fn a_handoff_candidate_is_not_restarted_out_of_its_own_handoff() {
    let fixture = Fixture::new(Layout::Symlink);
    let (manifest, files) = offer("example-runner", 7, 'b');
    let mut source = source_with(&manifest, files);
    let mut supervisor = FakeSupervisor::default();
    upgrade_in_mode(
        &fixture.store,
        &fixture.policy("example-runner"),
        Mode::ListenerHandoff,
        &mut source,
        &mut supervisor,
        &|_, _| Ancestry::Proven,
    )
    .expect("the handoff upgrades");
    assert_eq!(
        supervisor.events,
        vec![
            format!("health:{}", fixture.old_directory),
            format!("probe:{}", manifest.directory_name()),
            format!("handoff:{}", manifest.directory_name()),
            format!("health:{}", manifest.directory_name()),
            format!("retire:{}", fixture.old_directory),
        ]
    );
}

#[test]
fn the_transport_peer_and_the_release_signer_must_differ() {
    // A peer that didn't sign the challenge isn't a peer at all.
    let pinned = SigningKey::from_bytes(&[9u8; 32]);
    let impostor = SigningKey::from_bytes(&[11u8; 32]);
    let nonce = [3u8; 32];
    let signature = impostor.sign(&peer_challenge_message(&nonce));
    assert!(AuthenticatedPeer::verify(
        "release-source",
        &hex(pinned.verifying_key().as_bytes()),
        &nonce,
        &hex(&signature.to_bytes()),
    )
    .is_err());

    // And a correctly authenticated source still can't be the signer,
    // because then compromising the channel would compromise the
    // release.
    let fixture = Fixture::new(Layout::Symlink);
    let (manifest, files) = offer("example-runner", 7, 'b');
    let mut source = source_with(&manifest, files);
    source.peer = peer_from(&release_key());
    let mut supervisor = FakeSupervisor::default();
    let error = run(
        &fixture,
        &fixture.policy("example-runner"),
        &mut source,
        &mut supervisor,
    )
    .expect_err("one key for both principals refuses");
    assert!(error.contains("different principals"), "{error}");
    assert_eq!(source.manifest_fetches, 0);
}

#[test]
fn nothing_offered_and_already_current_move_nothing() {
    let fixture = Fixture::new(Layout::Symlink);
    let policy = fixture.policy("example-runner");
    let mut supervisor = FakeSupervisor::default();
    let mut source = FakeSource::new();
    assert_eq!(
        run(&fixture, &policy, &mut source, &mut supervisor).expect("nothing"),
        Outcome::NothingOffered
    );
    let (manifest, files) = offer("example-runner", 6, 'a');
    let mut source = source_with(&manifest, files);
    assert_eq!(
        run(&fixture, &policy, &mut source, &mut supervisor).expect("current"),
        Outcome::AlreadyCurrent
    );
    assert!(supervisor.events.is_empty());
    assert!(fixture.old_dir().is_dir());
}
