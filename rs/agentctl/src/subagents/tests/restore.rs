//! `agentctl restore` and `agentctl watch` against the fake Herdr and a scripted host.

use super::*;
use crate::restore::{
    restore, restore_exit_code, watch_once, CommandOutcome, Host, RestoreConfig, RestoreEpoch,
    RestoreOptions, TimerWatch, WatchOptions,
};
use std::cell::{Cell, RefCell};

const BOOT: &str = "11111111-2222-3333-4444-555555555555";

/// A host whose commands answer from a script and whose clock only moves when it sleeps.
struct ScriptedHost {
    boot: String,
    now: Cell<f64>,
    boot_time: u64,
    manager: RefCell<Option<String>>,
    calls: RefCell<Vec<Vec<String>>>,
    cwds: RefCell<Vec<Option<PathBuf>>>,
    timeouts: RefCell<Vec<Duration>>,
    calls_at: RefCell<Vec<f64>>,
    answers: RefCell<Vec<(String, Option<String>, CommandOutcome)>>,
    watched: RefCell<Option<PathBuf>>,
    watched_at: RefCell<Vec<bool>>,
}

impl ScriptedHost {
    fn new() -> Self {
        Self {
            boot: BOOT.to_owned(),
            now: Cell::new(2_000_000_000.0),
            boot_time: 2_000_000_000 - 3600,
            manager: RefCell::new(Some("invocation:manager-a".to_owned())),
            calls: RefCell::new(Vec::new()),
            cwds: RefCell::new(Vec::new()),
            timeouts: RefCell::new(Vec::new()),
            calls_at: RefCell::new(Vec::new()),
            answers: RefCell::new(Vec::new()),
            watched: RefCell::new(None),
            watched_at: RefCell::new(Vec::new()),
        }
    }

    /// Simulate a user-manager restart in the same boot (#1405).
    fn restart_manager(&self, identity: &str) {
        *self.manager.borrow_mut() = Some(identity.to_owned());
    }

    /// The next command whose joined argv contains `needle` gets `outcome` (first match wins,
    /// once); anything unscripted succeeds silently.
    fn answer(&self, needle: &str, status: i32, stdout: &str, stderr: &str) {
        self.answers.borrow_mut().push((
            needle.to_owned(),
            None,
            CommandOutcome {
                status: Some(status),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            },
        ));
    }

    /// Like `answer`, but only for a command run with a cwd containing `cwd_needle` (#2089).
    fn answer_in(&self, needle: &str, cwd_needle: &str, status: i32, stdout: &str, stderr: &str) {
        self.answers.borrow_mut().push((
            needle.to_owned(),
            Some(cwd_needle.to_owned()),
            CommandOutcome {
                status: Some(status),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            },
        ));
    }

    /// Like `answer`, but the command times out: no status, and the
    /// partial stdout a killed streaming producer left behind (#2758).
    fn answer_timeout(&self, needle: &str, stdout: &str) {
        self.answers.borrow_mut().push((
            needle.to_owned(),
            None,
            CommandOutcome {
                status: None,
                stdout: stdout.to_owned(),
                stderr: "wrkslots did not finish within 400s".to_owned(),
            },
        ));
    }

    fn commands(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .map(|argv| argv.join(" "))
            .collect()
    }

    /// Every recorded call as `argv [cwd=DIR]`, so a test can prove which project a call ran in.
    fn commands_with_cwd(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .zip(self.cwds.borrow().iter())
            .map(|(argv, cwd)| {
                let cwd = cwd
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |path| path.display().to_string());
                format!("{} [cwd={}]", argv.join(" "), cwd)
            })
            .collect()
    }

    /// The timeout of every recorded call, parallel to `commands`.
    fn timeouts(&self) -> Vec<Duration> {
        self.timeouts.borrow().clone()
    }

    /// Record whether `path` stands at every command, so a test can
    /// place something the host doesn't run — a wrapper launch, say —
    /// between the commands it does.
    fn watch(&self, path: PathBuf) {
        *self.watched.borrow_mut() = Some(path);
    }

    /// Whether the watched path stood at each recorded call.
    fn watched_at(&self) -> Vec<bool> {
        self.watched_at.borrow().clone()
    }

    /// Every recorded call with the scripted clock at that call.
    fn commands_at(&self) -> Vec<(String, f64)> {
        self.commands()
            .into_iter()
            .zip(self.calls_at.borrow().iter().copied())
            .collect()
    }
}

impl Host for ScriptedHost {
    fn boot_id(&self) -> crate::subagents::Result<String> {
        Ok(self.boot.clone())
    }
    fn user_manager_id(&self) -> Option<String> {
        self.manager.borrow().clone()
    }
    fn boot_time(&self) -> Option<u64> {
        Some(self.boot_time)
    }
    fn now(&self) -> f64 {
        self.now.get()
    }
    fn sleep(&self, duration: Duration) {
        self.now.set(self.now.get() + duration.as_secs_f64());
    }
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> CommandOutcome {
        // Like SystemHost::run, a timed-out scripted outcome loses
        // its stdout here; only run_partial keeps it (#2758), so a
        // caller reverting to run cannot salvage.
        let mut outcome = self.scripted_run(argv, cwd, timeout);
        if outcome.status.is_none() {
            outcome.stdout.clear();
        }
        outcome
    }

    fn run_partial(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> CommandOutcome {
        self.scripted_run(argv, cwd, timeout)
    }
}

impl ScriptedHost {
    fn scripted_run(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> CommandOutcome {
        self.calls.borrow_mut().push(argv.to_vec());
        self.watched_at.borrow_mut().push(
            self.watched
                .borrow()
                .as_deref()
                .is_some_and(|path| path.exists()),
        );
        self.cwds.borrow_mut().push(cwd.map(Path::to_path_buf));
        self.timeouts.borrow_mut().push(timeout);
        self.calls_at.borrow_mut().push(self.now.get());
        let joined = argv.join(" ");
        let cwd_text = cwd.map_or_else(String::new, |path| path.display().to_string());
        let mut answers = self.answers.borrow_mut();
        match answers.iter().position(|(needle, cwd_needle, _)| {
            joined.contains(needle.as_str())
                && cwd_needle
                    .as_deref()
                    .is_none_or(|wanted| cwd_text.contains(wanted))
        }) {
            Some(index) => answers.remove(index).2,
            None => CommandOutcome {
                status: Some(0),
                ..CommandOutcome::default()
            },
        }
    }
}

fn config(fixture: &Fixture, coordinator: Option<&str>) -> RestoreConfig {
    let mut document = json!({
        "schema": "agentctl-restore/v1",
        "units": ["bridge.service"],
        "startup_delay_seconds": 7,
        "report_dir": fixture.root.join("reports"),
    });
    if let Some(name) = coordinator {
        document["coordinator"] = json!(name);
    }
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    RestoreConfig::load(&registry).unwrap()
}

fn options(wrkslots: Option<&str>) -> RestoreOptions {
    RestoreOptions {
        startup_timeout: Duration::from_secs(30),
        wrkslots: wrkslots.map(PathBuf::from),
        ..RestoreOptions::default()
    }
}

/// One agent the reboot killed: a dead harness whose pane is an idle shell.
fn dead_agent(fixture: &Fixture) -> AgentRecord {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("lane").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    record
}

/// One more agent the reboot killed, under its own name (#1129).
fn dead_named(fixture: &Fixture, name: &str) -> AgentRecord {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some(format!("{name}-conversation")),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load(name).unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    record
}

fn agent_row<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no report row for {name}: {report}"))
}

#[test]
fn restore_remounts_first_revives_then_starts_units_and_is_idempotent() {
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    host.answer(
        "image status",
        0,
        "",
        "wrkslots: mounted lane.img at /slots/lane\n",
    );
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["boot_id"], BOOT);
    assert_eq!(report["herdr"]["ready"], true);
    assert_eq!(report["slot_images"]["action"], "ran");
    assert_eq!(
        report["slot_images"]["mounted"],
        json!(["lane.img at /slots/lane"])
    );
    assert_eq!(report["agents"][0]["name"], "lane");
    assert_eq!(report["agents"][0]["action"], "revived", "{report}");
    assert_eq!(
        report["agents"][0]["disposition"], "resumed-in-place",
        "{report}"
    );
    assert!(report["tidy"].is_array(), "{report}");
    assert_ne!(report["agents"][0]["pane_id"], json!(old.pane_id));
    assert_eq!(report["units"][0]["action"], "started");
    assert_eq!(report["complete"], true);
    // The slot manager runs before any agent, the units after every agent.
    assert_eq!(
        host.commands(),
        [
            "/opt/wrkslots image status",
            "systemctl --user reset-failed bridge.service",
            "systemctl --user start bridge.service",
        ]
    );
    // The configured delay follows each launch.
    assert_eq!(host.now(), 2_000_000_007.0);
    let path = fixture.root.join("reports").join(format!("{BOOT}.json"));
    assert_eq!(
        crate::restore::read_report(&path).unwrap()["complete"],
        true
    );

    let again = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(again["action"], "already-restored");
    // #1132: a clean rerun replays the recorded rows and completion fields,
    // labelled as a replay, never a bare already-restored stub.
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(again["complete"], true, "{again}");
    assert_eq!(again["refused"], 0, "{again}");
    assert_eq!(again["refused_lanes"], json!([]), "{again}");
    assert_eq!(again["would_complete"], true, "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert_eq!(again["coordinator"], report["coordinator"], "{again}");
    assert_eq!(again["report"], report["report"], "{again}");
    assert_eq!(
        host.commands().len(),
        3,
        "a completed boot runs nothing again"
    );

    let forced = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(forced["agents"][0]["action"], "skipped", "{forced}");
}

#[test]
fn restore_starts_early_units_before_revives_and_late_units_after() {
    // #1975 restore-boot-recovery: an early bridge does not wait for
    // each serial lane. The scripted clock moves only for the lane's
    // 7-second startup delay, so early calls at the first clock and
    // late calls after it prove the order around the revive.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    dead_named(&fixture, "alpha");
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        early_units: vec!["bridge.service".to_owned()],
        units: vec!["late.service".to_owned()],
        ..config(&fixture, Some("lead"))
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    assert_eq!(agent_row(&report, "alpha")["action"], "revived", "{report}");
    assert_eq!(report["early_units"][0]["unit"], "bridge.service");
    assert_eq!(report["early_units"][0]["action"], "started", "{report}");
    assert_eq!(report["units"][0]["unit"], "late.service");
    assert_eq!(report["units"][0]["action"], "started", "{report}");
    assert_eq!(report["complete"], true, "{report}");
    let systemctl: Vec<(String, f64)> = host
        .commands_at()
        .into_iter()
        .filter(|(command, _)| command.contains("systemctl --user"))
        .collect();
    assert_eq!(
        systemctl,
        [
            (
                "systemctl --user reset-failed bridge.service".to_owned(),
                2_000_000_000.0
            ),
            (
                "systemctl --user start bridge.service".to_owned(),
                2_000_000_000.0
            ),
            (
                "systemctl --user reset-failed late.service".to_owned(),
                2_000_000_007.0
            ),
            (
                "systemctl --user start late.service".to_owned(),
                2_000_000_007.0
            ),
        ]
    );
    let calls = host.commands().len();
    let again = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["early_units"], report["early_units"], "{again}");
    assert_eq!(
        host.commands().len(),
        calls,
        "a replay starts no unit again"
    );
}

/// Where one generation's unrestored-custody carry stands.
fn carry_at(registry: &Path, token: &str) -> PathBuf {
    registry
        .join(".restarts/custody")
        .join(format!("{token}.unrestored.json"))
}

/// The generation `name` answers to now holds no carry (#3437
/// review). The old token's path proves nothing, since the finish
/// deletes that copy when it moves the set.
fn published_carry_gone(fixture: &Fixture, name: &str, result: &Value) -> String {
    let published = fixture.manager().load(name).unwrap();
    assert!(
        !carry_at(&fixture.root.join("registry"), &published.token).exists(),
        "the finished operation left the carry it named under the published token: {result}"
    );
    published.token
}

/// Two dead lanes, the first holding a carry beside a `ready`
/// revive journal a killed attempt left, so a batch finishes that
/// journal without staging anything and only the second lane's fresh
/// launch reaches `operation-created`. That's what lets a checkpoint
/// there prove the first lane's carry still stands, with no timing;
/// the stashed token is what catches an ordering change that would
/// otherwise let the checkpoint run before the first lane's turn.
/// The old record still answers to
/// its name at `ready`, which restore needs: an archived lane isn't
/// in its name list at all.
fn pending_and_dead_lanes() -> (Fixture, AgentRecord, AgentRecord) {
    let fixture = Fixture::new();
    let alpha = dead_named(&fixture, "alpha");
    let beta = dead_named(&fixture, "beta");
    super::unrestored_carry(
        &fixture.root.join("registry"),
        "alpha",
        &alpha.token,
        &["old-1"],
    );
    super::super::revive::fail_once("ready");
    assert!(fixture
        .manager()
        .revive("alpha", false, None, Duration::from_secs(30))
        .is_err());
    assert!(fixture
        .root
        .join(format!("registry/.revives/{}.json", alpha.token))
        .is_file());
    // Not `load`, here or where the journal still stands at a
    // leg's end: the ordinary load refuses a readable pending
    // journal by design, and the journal beside this record is
    // the fixture's whole point.
    assert_eq!(
        fixture.manager().read_record("alpha").unwrap().token,
        alpha.token
    );
    (fixture, alpha, beta)
}

/// A checkpoint's stashed reading: the lane's token, and its carry
/// there when one stood.
type CarryAtLaunch = Arc<Mutex<Option<(String, Option<Value>)>>>;

/// What `name` answers to at the next fresh launch, and what its
/// carry holds there, stashed rather than asserted there, since a
/// panic inside a checkpoint would read as a crash. The published
/// token isn't known beforehand, so the action discovers it from
/// the record — and it keeps the token beside the carry (#3437
/// review), because the ids alone can't tell a finished lane whose
/// carry still stands from a lane the batch hasn't reached yet, so
/// a future ordering change could make these checks pass vacuously.
fn carry_at_next_launch(registry: &Path, name: &str) -> CarryAtLaunch {
    let seen = Arc::new(Mutex::new(None));
    let stash = seen.clone();
    let registry = registry.to_owned();
    let name = name.to_owned();
    super::super::revive::act_once("operation-created", move || {
        let record: Value = serde_json::from_slice(
            &fs::read(registry.join(format!("agents/{name}/agent.json"))).unwrap(),
        )
        .unwrap();
        let token = record["token"].as_str().unwrap().to_owned();
        let carry = fs::read(carry_at(&registry, &token))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        *stash.lock().unwrap() = Some((token, carry));
    });
    seen
}

/// The checkpoint saw the lane already published under a new token,
/// with `old-1` still standing in that generation's carry. The
/// token is the half that proves the batch had finished the lane:
/// without it, a checkpoint that ran before the lane's turn would
/// find the same ids under the old token and prove nothing.
fn assert_carry_stood_at_checkpoint(seen: &CarryAtLaunch, old_token: &str, context: &Value) {
    let (token, carry) = seen
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| panic!("no fresh launch reached the checkpoint: {context}"));
    assert_ne!(
        token, old_token,
        "the checkpoint ran before the lane was finished, so it proves nothing: {context}"
    );
    assert_eq!(
        carry
            .as_ref()
            .map(|doc| doc["orphan_custody_unrestored"].clone()),
        Some(json!(["old-1"])),
        "the finished lane's carry had already gone while a later lane was still \
         launching: {context}"
    );
    assert_eq!(
        carry.as_ref().map(|doc| doc["token"].clone()),
        Some(json!(token)),
        "the carry didn't stand under the published token: {context}"
    );
}

#[test]
fn a_restore_row_names_the_custody_its_revive_couldnt_put_back() {
    // #3437 replace-custody, the restore half. The launch-spec tests
    // settle real custody into this carry; what a restore owes is
    // getting the set from its revive into the row, because counts
    // alone call a queue clean when a later decision had settled part
    // of it. The dry-run row names it from the plan and consumes
    // nothing, a damaged carry refuses the lane by name in both
    // modes, and the finished row takes it from the result beside
    // the counts it already carried.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    let row = agent_row(&dry, "lane");
    assert_eq!(row["action"], "revive", "{dry}");
    assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{dry}");
    assert!(
        row["warnings"].to_string().contains("except old-1"),
        "{dry}"
    );
    assert!(carry.is_file(), "a dry run consumed the carry");

    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    let warnings = row["warnings"].to_string();
    assert!(warnings.contains("except old-1"), "{report}");
    assert!(
        warnings.contains("a later decision had set aside"),
        "{report}"
    );
    assert!(row.get("queued_pending").is_some(), "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert!(!carry.exists(), "the finished restore left the carry");
    assert_ne!(published_carry_gone(&fixture, "lane", &report), old.token);

    // A damaged carry is a refused lane with the carry named, and
    // restore launches nothing past it in either mode.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    fs::write(&carry, "{ not json\n").unwrap();
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    for dry_run in [true, false] {
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &restore_config,
            &RestoreOptions {
                dry_run,
                force: true,
                ..options(None)
            },
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "refused", "dry_run={dry_run}: {report}");
        assert!(
            row["reason"]
                .as_str()
                .unwrap()
                .contains("unrestored replace queue custody carry"),
            "dry_run={dry_run}: {report}"
        );
        // The refusal holds the status token its reading was bound
        // to, so its damage carries that generation's marker and
        // no consumable subset (#3437 review).
        assert_eq!(
            row["orphan_custody_generation"],
            json!(crate::subagents::token_marker(&old.token)),
            "dry_run={dry_run}: {report}"
        );
        assert!(row.get("orphan_custody_consumable").is_none(), "{report}");
        assert_eq!(
            fixture.manager().load("lane").unwrap().token,
            old.token,
            "dry_run={dry_run}: restore minted a generation past it"
        );
        assert!(carry.is_file(), "dry_run={dry_run}");
    }
}

#[test]
fn a_batch_consumes_its_custody_only_once_the_whole_report_exists() {
    // The window this change set out to close (#3437 review). Alpha
    // finishes cleanly and beta then takes a whole revive and drain,
    // and alpha's own revive used to consume its carry on the spot,
    // so a kill during beta lost alpha's report outright: the carry
    // was gone and nobody had seen the row.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let seen = carry_at_next_launch(&fixture.root.join("registry"), "alpha");
    let report = fixture
        .manager()
        .revive_all(false, Duration::from_secs(30))
        .unwrap();
    assert_carry_stood_at_checkpoint(&seen, &alpha.token, &report);
    assert_eq!(report["revived"], 2, "{report}");
    let row = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "alpha")
        .unwrap();
    assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
    assert_ne!(
        published_carry_gone(&fixture, "alpha", &report),
        alpha.token
    );

    // Restore can do better than just before it returns, and does:
    // the final report is on disk first, so a failed write can't
    // lose a set and a kill after it costs a double report at worst.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let registry = fixture.root.join("registry");
    let seen = carry_at_next_launch(&registry, "alpha");
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_carry_stood_at_checkpoint(&seen, &alpha.token, &report);
    assert_eq!(agent_row(&report, "alpha")["action"], "revived", "{report}");
    assert_eq!(agent_row(&report, "beta")["action"], "revived", "{report}");
    assert_eq!(
        agent_row(&report, "alpha")["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(
        agent_row(&recorded, "alpha")["orphan_custody_unrestored"],
        json!(["old-1"]),
        "the durable report didn't name the set it consumed: {recorded}"
    );
    assert_ne!(
        published_carry_gone(&fixture, "alpha", &report),
        alpha.token
    );

    // The coordinator comes back first and waits longest of all, so
    // its collection is the one a missing extend would lose.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let registry = fixture.root.join("registry");
    let seen = carry_at_next_launch(&registry, "alpha");
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, Some("alpha"));
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_carry_stood_at_checkpoint(&seen, &alpha.token, &report);
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    assert_eq!(
        report["coordinator"]["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    assert_eq!(agent_row(&report, "beta")["action"], "revived", "{report}");
    assert_ne!(
        published_carry_gone(&fixture, "alpha", &report),
        alpha.token
    );
}

/// Put `name` under `lead` by the creation edge production writes
/// when the lead's harness starts it. An assigned edge alone
/// creates no authority in the role-effective tree, so a team
/// restart reading one finds no descendants at all; the ancestry
/// edge in both fields is exactly the proof it does count.
fn manage_team_lane(registry: &Path, lead: &AgentRecord, name: &str) {
    let path = registry.join(format!("agents/{name}/agent.json"));
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let edge = json!({
        "agent": lead.name,
        "registry": fs::canonicalize(registry).unwrap().display().to_string(),
        "token": lead.token, "proof": "harness-ancestry",
    });
    doc["created_by"] = edge.clone();
    doc["managed_by"] = edge;
    doc.as_object_mut().unwrap().remove("unowned");
    agent::atomic_json(&path, &doc).unwrap();
}

#[test]
fn a_team_restart_consumes_at_the_end_and_names_its_failed_rows() {
    // The third batch (#3437 review), which consumed inside each
    // lane's restart and dropped a failed lane's ids into prose.
    // Alpha resumes its own revive journal, beta launches fresh and
    // proves alpha's carry still stands, and gamma has no pane to
    // restart in. Delta is finished and epsilon won't load through
    // this backend, so no restart runs for either of them.
    let fixture = Fixture::new();
    let lead = dead_named(&fixture, "lead");
    let alpha = dead_named(&fixture, "alpha");
    let _beta = dead_named(&fixture, "beta");
    let gamma = dead_named(&fixture, "gamma");
    let delta = dead_named(&fixture, "delta");
    let epsilon = dead_named(&fixture, "epsilon");
    let registry = fixture.root.join("registry");
    for name in ["alpha", "beta", "gamma", "delta", "epsilon"] {
        manage_team_lane(&registry, &lead, name);
    }
    super::unrestored_carry(&registry, "alpha", &alpha.token, &["old-1"]);
    super::unrestored_carry(&registry, "gamma", &gamma.token, &["old-7"]);
    super::unrestored_carry(&registry, "delta", &delta.token, &["old-8"]);
    super::unrestored_carry(&registry, "epsilon", &epsilon.token, &["old-9"]);
    let mut record = fixture.manager().load("gamma").unwrap();
    record.pane_id = None;
    fixture.manager().save(&record).unwrap();
    let mut record = fixture.manager().load("delta").unwrap();
    record.lifecycle = "stopped".to_owned();
    fixture.manager().save(&record).unwrap();
    // Readable, so the control tree still names it, but this
    // backend's load refuses it: the unloadable shape whose carry
    // a best-effort reading can still find.
    let path = registry.join("agents/epsilon/agent.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["backend"] = json!("tmux");
    agent::atomic_json(&path, &doc).unwrap();
    super::super::revive::fail_once("ready");
    assert!(fixture
        .manager()
        .revive("alpha", false, None, Duration::from_secs(30))
        .is_err());
    // The restart journal at `exited` is what proves this restart
    // owns the revive journal its relaunch left.
    agent::atomic_json(
        &registry.join(format!(".restarts/{}.json", alpha.token)),
        &json!({
            "schema": "agentctl-restart/v1", "name": "alpha",
            "old_token": alpha.token, "phase": "exited",
            "session": "alpha-conversation",
            "discarded_queued_input": [], "stopped_background_items": [],
        }),
    )
    .unwrap();

    let seen = carry_at_next_launch(&registry, "alpha");
    let report = fixture
        .manager()
        .restart_team(
            "lead",
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )
        .unwrap();
    assert_carry_stood_at_checkpoint(&seen, &alpha.token, &report);
    let row = |name: &str| {
        report["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no team row for {name}: {report}"))
            .clone()
    };
    assert_eq!(row("alpha")["action"], "restarted", "{report}");
    assert_eq!(
        row("alpha")["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    assert_eq!(row("beta")["action"], "restarted", "{report}");
    assert_eq!(row("gamma")["action"], "failed", "{report}");
    assert_eq!(
        row("gamma")["orphan_custody_unrestored"],
        json!(["old-7"]),
        "a failed team row kept its ids in prose alone: {report}"
    );
    assert!(
        row("gamma")["reason"]
            .as_str()
            .unwrap()
            .contains("except old-7"),
        "{report}"
    );
    // The rows no restart ever reached name their standing sets
    // too (#3437 review), and neither carry goes anywhere.
    assert_eq!(row("delta")["action"], "skipped", "{report}");
    assert_eq!(
        row("delta")["orphan_custody_unrestored"],
        json!(["old-8"]),
        "a finished lane's row named nothing: {report}"
    );
    assert_eq!(row("epsilon")["action"], "failed", "{report}");
    assert_eq!(
        row("epsilon")["orphan_custody_unrestored"],
        json!(["old-9"]),
        "an unloadable lane's row named nothing: {report}"
    );
    assert!(
        row("epsilon")["reason"]
            .as_str()
            .unwrap()
            .contains("except old-9"),
        "{report}"
    );
    assert_eq!(
        report["refused_lanes"],
        json!(["epsilon", "gamma"]),
        "{report}"
    );
    assert!(carry_at(&registry, &delta.token).is_file());
    assert!(carry_at(&registry, &epsilon.token).is_file());
    assert_ne!(
        published_carry_gone(&fixture, "alpha", &report),
        alpha.token
    );
    assert!(
        carry_at(&registry, &gamma.token).is_file(),
        "a failed lane's carry was consumed"
    );
}

/// One row of a team restart's report, by lane name.
fn team_restart_row(report: &Value, name: &str) -> Value {
    report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no team row for {name}: {report}"))
        .clone()
}

/// The journal path is gone and the quarantine file the judged
/// bytes' digest names holds those bytes whole (#3437 loser
/// retirement). The digest in the file name is half of this, since
/// [`quarantine_at`] builds the path from the bytes themselves.
fn assert_quarantined_whole(registry: &Path, token: &str, journal: &Path, bytes: &[u8]) {
    assert!(!journal.exists(), "the loser still pins its lane");
    assert_eq!(
        fs::read(quarantine_at(registry, token, bytes))
            .unwrap_or_else(|error| panic!("no quarantine for {token}: {error}"))
            .as_slice(),
        bytes,
        "the quarantined journal isn't the judged file byte for byte"
    );
}

#[test]
fn a_team_restart_carries_real_retirements_on_its_restarted_and_failed_rows() {
    // The team row had never carried a retirement (#3437 loser
    // retirement, second cold review blocker 5). `restart_team`
    // rebuilds each row from the name, action, pane and session, so
    // the retirement reaches a caller only because the loop composes
    // the custody by hand and `name_custody_in_result` writes the
    // field; an empty vector in every earlier test couldn't tell
    // that hand-built copy from a dropped one. Alpha restarts with a
    // carry beside its loser, beta restarts with an empty loser and
    // nothing else, and gamma has no pane to restart in, which
    // refuses after the early cluster and the locked judgement have
    // already retired its loser. Delta is finished, so no restart
    // runs for it at all.
    let fixture = Fixture::new();
    let lead = dead_named(&fixture, "lead");
    let alpha = dead_named(&fixture, "alpha");
    let beta = dead_named(&fixture, "beta");
    let gamma = dead_named(&fixture, "gamma");
    let delta = dead_named(&fixture, "delta");
    let registry = fixture.root.join("registry");
    // Each lane holds its own former token, and every record edit
    // comes before any journal stands: the lineage call overwrites
    // `former_tokens` through the guarded `save`, so a journal
    // planted first would make the fixture refuse itself.
    let formers = [
        ("alpha", "alpha-former-generation"),
        ("beta", "beta-former-generation"),
        ("gamma", "gamma-former-generation"),
        ("delta", "delta-former-generation"),
    ];
    for (name, former) in formers {
        former_token_named_in_lineage(&fixture, name, former);
        manage_team_lane(&registry, &lead, name);
    }
    let mut record = fixture.manager().load("gamma").unwrap();
    record.pane_id = None;
    fixture.manager().save(&record).unwrap();
    let mut record = fixture.manager().load("delta").unwrap();
    record.lifecycle = "stopped".to_owned();
    fixture.manager().save(&record).unwrap();
    let alpha_carry = super::unrestored_carry(&registry, "alpha", &alpha.token, &["old-1"]);
    let gamma_carry = super::unrestored_carry(&registry, "gamma", &gamma.token, &["old-7"]);
    let delta_carry = super::unrestored_carry(&registry, "delta", &delta.token, &["old-8"]);
    let alpha_journal = write_switch_journal(
        &registry,
        "alpha",
        "alpha-former-generation",
        "alpha-former-session",
        &["journal-1"],
    );
    let alpha_bytes = fs::read(&alpha_journal).unwrap();
    let beta_journal = write_switch_journal(
        &registry,
        "beta",
        "beta-former-generation",
        "beta-former-session",
        &[],
    );
    let beta_bytes = fs::read(&beta_journal).unwrap();
    let gamma_journal = write_switch_journal(
        &registry,
        "gamma",
        "gamma-former-generation",
        "gamma-former-session",
        &["journal-7"],
    );
    let gamma_bytes = fs::read(&gamma_journal).unwrap();
    let delta_journal = write_switch_journal(
        &registry,
        "delta",
        "delta-former-generation",
        "delta-former-session",
        &["journal-8"],
    );
    let delta_bytes = fs::read(&delta_journal).unwrap();

    let report = fixture
        .manager()
        .restart_team(
            "lead",
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )
        .unwrap();
    assert_eq!(report["agents"].as_array().unwrap().len(), 4, "{report}");
    assert_eq!(report["restarted"], 2, "{report}");
    assert_eq!(report["refused_lanes"], json!(["gamma"]), "{report}");
    for (_, former) in formers {
        assert!(
            !report.to_string().contains(former),
            "the team report quoted the raw former token {former}: {report}"
        );
    }
    // The restarted lane's row holds the whole retirement, digest
    // and masked quarantine included, beside the union of the
    // carry's prompt and the one only the journal held. Retirement
    // writes the loser's ids to the carry rather than merging them
    // into the cell, so the ids field is where a route that never
    // re-read the carry would lose journal-1.
    let row = team_restart_row(&report, "alpha");
    assert_eq!(row["action"], "restarted", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "the restarted team row dropped the loser's prompt: {report}"
    );
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "alpha-former-generation",
            &alpha_bytes,
            &["journal-1"],
            false,
        )]),
        "the team row didn't carry the real retirement exactly: {report}"
    );
    assert!(
        row["warnings"]
            .to_string()
            .contains("except old-1, journal-1")
            && row["warnings"]
                .to_string()
                .contains("retired interrupted harness switch in its exited phase"),
        "the row's warnings didn't name the union and the retirement: {report}"
    );
    assert_quarantined_whole(
        &registry,
        "alpha-former-generation",
        &alpha_journal,
        &alpha_bytes,
    );

    // An empty loser isn't a clean lane. Beta's row keeps the
    // retirement field with no custody field beside it, which is
    // the shape a row rebuilt only when ids stood would drop.
    let row = team_restart_row(&report, "beta");
    assert_eq!(row["action"], "restarted", "{report}");
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "beta-former-generation",
            &beta_bytes,
            &[],
            false,
        )]),
        "the retirement-only team row read as clean: {report}"
    );
    for field in [
        "orphan_custody_unrestored",
        "orphan_custody_damage",
        "orphan_custody_retracted",
    ] {
        assert!(
            row.get(field).is_none(),
            "an empty loser invented {field}: {report}"
        );
    }
    assert!(
        row["warnings"]
            .to_string()
            .contains("retired interrupted harness switch in its exited phase")
            && row["warnings"]
                .to_string()
                .contains("its prompts (none) now in the carry"),
        "the empty retirement went unnamed in the warnings: {report}"
    );
    assert_quarantined_whole(
        &registry,
        "beta-former-generation",
        &beta_journal,
        &beta_bytes,
    );

    // Consumption at the end spent what the restarted rows named.
    // Neither the old token's copy nor the published generation's
    // may report those prompts again, and beta's empty carry left
    // nothing standing under either token either.
    assert!(
        !alpha_carry.exists(),
        "the team restart left alpha's old carry"
    );
    assert_ne!(
        published_carry_gone(&fixture, "alpha", &report),
        alpha.token
    );
    assert!(
        !carry_at(&registry, &beta.token).exists(),
        "beta's empty carry still stands under its old token"
    );
    assert_ne!(published_carry_gone(&fixture, "beta", &report), beta.token);
    // Gamma refused after its loser had already moved, so the
    // failed row owes the mutation twice over: the structured
    // field a caller reads, and a reason that doesn't leave the
    // retirement to be discovered from a missing file. Its carry
    // stands whole for whoever judges the lane next, with the
    // loser's prompt in it rather than only in the quarantine.
    let row = team_restart_row(&report, "gamma");
    assert_eq!(row["action"], "failed", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-7", "journal-7"]),
        "the failed team row dropped the loser's prompt: {report}"
    );
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "gamma-former-generation",
            &gamma_bytes,
            &["journal-7"],
            false,
        )]),
        "the failed team row didn't carry the real retirement exactly: {report}"
    );
    let reason = row["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("has no recorded pane to restart in")
            && reason.contains("except old-7, journal-7")
            && reason.contains(
                "superseded switch journal retirement: retired interrupted harness \
                 switch in its exited phase"
            )
            && reason.contains("its prompts (journal-7) now in the carry"),
        "the failed row's reason didn't name the retirement beside the field: {report}"
    );
    assert_quarantined_whole(
        &registry,
        "gamma-former-generation",
        &gamma_journal,
        &gamma_bytes,
    );
    assert_eq!(
        carry_ids(&gamma_carry),
        json!(["old-7", "journal-7"]),
        "a failed lane's carry was consumed, or never took the loser's prompt"
    );
    assert_eq!(
        fixture.manager().read_record("gamma").unwrap().token,
        gamma.token,
        "the refused lane minted a generation"
    );

    // Delta never met a restart, and that's the leg that stops
    // somebody later retiring losers for the whole snapshot. The
    // skipped row names what stands, the journal's prompt included,
    // but it carries no retirement and the file keeps its bytes and
    // its place; adoption didn't move journal-8 into the carry
    // either, since naming a set isn't judging one.
    let row = team_restart_row(&report, "delta");
    assert_eq!(row["action"], "skipped", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("lifecycle is stopped, not running"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-8", "journal-8"]),
        "a finished lane's row didn't name its standing set: {report}"
    );
    assert!(
        row.get("retired_switch_journals").is_none(),
        "a skipped lane reported a retirement no restart made: {report}"
    );
    assert_eq!(
        fs::read(&delta_journal).unwrap(),
        delta_bytes,
        "the team restart moved or rewrote a skipped lane's journal"
    );
    assert!(
        !quarantine_at(&registry, "delta-former-generation", &delta_bytes).exists(),
        "a skipped lane's loser was quarantined anyway"
    );
    assert_eq!(
        carry_ids(&delta_carry),
        json!(["old-8"]),
        "the standing reading adopted a skipped lane's journal"
    );
    assert_eq!(
        fixture.manager().read_record("delta").unwrap().token,
        delta.token
    );
}

#[test]
fn an_unjudged_team_restart_row_unions_what_stands_beside_its_retirement() {
    // The one team row that takes a further step (#3437 loser
    // retirement, second cold review blocker 5). A failed restart
    // that never judged its lane leaves the exit window unaccounted
    // for, so the loop unions what's standing through
    // `with_standing_custody_snapshot`, and only that union's own
    // copy of `retired` keeps a retirement the early cluster
    // already made. This needs its own single-lane fixture because
    // `fail_once` is thread-local and would hit whichever lane a
    // bigger team reached first.
    //
    // `restart-inside-lock` lands after the early retirement and
    // before the strict reading, so the outcome is unjudged with an
    // error in it. The checkpoint also settles one more prompt,
    // where a caller racing the lock wait would have: old-9 stands
    // in no reading the restart took, which is what makes the union
    // itself — rather than the composed set passing through
    // untouched — the thing this row proves.
    let fixture = Fixture::new();
    let lead = dead_named(&fixture, "lead");
    let alpha = dead_named(&fixture, "alpha");
    let registry = fixture.root.join("registry");
    former_token_named_in_lineage(&fixture, "alpha", "alpha-former-generation");
    manage_team_lane(&registry, &lead, "alpha");
    let carry = super::unrestored_carry(&registry, "alpha", &alpha.token, &["old-1"]);
    let journal = write_switch_journal(
        &registry,
        "alpha",
        "alpha-former-generation",
        "alpha-former-session",
        &["journal-1"],
    );
    let journal_bytes = fs::read(&journal).unwrap();
    let settled = registry.clone();
    let token = alpha.token.clone();
    super::super::revive::act_once("restart-inside-lock", move || {
        super::unrestored_carry(&settled, "alpha", &token, &["old-9"]);
    });
    super::super::revive::fail_once("restart-inside-lock");

    let report = fixture
        .manager()
        .restart_team(
            "lead",
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )
        .unwrap();
    assert_eq!(report["agents"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["restarted"], 0, "{report}");
    assert_eq!(report["refused_lanes"], json!(["alpha"]), "{report}");
    assert!(
        !report.to_string().contains("alpha-former-generation"),
        "the team report quoted the raw former token: {report}"
    );
    let row = team_restart_row(&report, "alpha");
    assert_eq!(row["action"], "failed", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1", "old-9"]),
        "the unjudged row didn't union the prompt that settled in the window: {report}"
    );
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "alpha-former-generation",
            &journal_bytes,
            &["journal-1"],
            false,
        )]),
        "the standing union dropped the retirement it was handed: {report}"
    );
    let reason = row["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("injected interruption after revive restart-inside-lock")
            && reason.contains("except old-1, journal-1, old-9")
            && reason.contains(
                "superseded switch journal retirement: retired interrupted harness \
                 switch in its exited phase"
            )
            && reason.contains("its prompts (journal-1) now in the carry"),
        "the unjudged row's reason didn't name the union and the retirement: {report}"
    );
    // Nothing was judged, launched or spent. The journal stands in
    // quarantine whole, the carry keeps every prompt the row named,
    // and the lane still answers to the generation the snapshot saw.
    assert_quarantined_whole(
        &registry,
        "alpha-former-generation",
        &journal,
        &journal_bytes,
    );
    assert_eq!(
        carry_ids(&carry),
        json!(["old-1", "journal-1", "old-9"]),
        "an unjudged failure consumed its carry"
    );
    assert_eq!(
        fixture.manager().read_record("alpha").unwrap().token,
        alpha.token,
        "the unjudged lane minted a generation"
    );
}

#[test]
fn a_refused_restore_row_names_a_prompt_settled_after_its_plan() {
    // Restore had the `revive --all` shape without the review naming
    // it: a refused row took its ids from the plan, so anything
    // settled between the plan and the revive's locks was missing.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let settled = registry.clone();
    let token = old.token.clone();
    super::super::revive::act_once("operation-created", move || {
        super::unrestored_carry(&settled, "lane", &token, &["old-9"]);
    });
    super::super::revive::fail_once("revive-journal-removed");
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "old-9"]),
        "{report}"
    );
    let published = fixture.manager().load("lane").unwrap();
    assert_ne!(published.token, old.token);
    assert!(
        carry_at(&registry, &published.token).is_file(),
        "a refused lane's carry was consumed"
    );
}

#[test]
fn a_resumed_lanes_carry_goes_with_the_report_that_names_it() {
    // A killed restore revived lane-a, wrote its progress row and
    // died during another lane (#3437 review). The next run clones
    // that row forward, ids included, and nothing else would ever
    // consume the carry: the alive proof's token beside the row's
    // generation-bound consumable subset is the sidecar the killed
    // run couldn't spend.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let alive_named = |name: &str| {
        fixture
            .manager()
            .start(
                name,
                &fixture.root,
                StartOptions {
                    harness: "codex".to_owned(),
                    resume: Some(format!("{name}-conversation")),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        fixture.manager().load(name).unwrap()
    };
    let lane_a = alive_named("lane-a");
    let lane_b = alive_named("lane-b");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(lane_b.pane_id.clone().unwrap());
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane-a", &lane_a.token, &["old-1"]);
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")),
            "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "started_at": 1_999_999_000.0,
            "finished_at": 1_999_999_500.0,
            "dry_run": false,
            "complete": false,
            "in_progress": true,
            "coordinator": null,
            "agents": [{"name": "lane-a", "action": "revived", "pane_id": lane_a.pane_id,
                        "orphan_custody_unrestored": ["old-1"],
                        "orphan_custody_consumable": ["old-1"],
                        "orphan_custody_generation": crate::subagents::token_marker(&lane_a.token)}],
        })
        .to_string(),
    )
    .unwrap();

    // A dry run resumes nobody, so it consumes nothing either.
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    assert!(carry.is_file(), "a dry run consumed the carry: {dry}");

    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let resumed = agent_row(&report, "lane-a");
    assert_eq!(resumed["resumed"], true, "{report}");
    assert_eq!(
        resumed["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    assert_eq!(
        agent_row(&report, "lane-b")["action"],
        "revived",
        "{report}"
    );
    assert_eq!(
        fixture.manager().load("lane-a").unwrap().token,
        lane_a.token
    );
    assert!(
        !carry.exists(),
        "the resumed lane's carry stands for every later operation to report again"
    );
}

#[test]
fn a_resumed_coordinator_gets_its_row_back_and_progress_keeps_the_rest() {
    // The prior rows were collected coordinator-first, but only the
    // agents loop consulted them (#3437 review). A coordinator a
    // killed attempt revived planned as a live skip, skips don't
    // read the carry, and the report the owner reads stayed silent
    // while the carry stood for every later operation. The row here
    // is a fresh start besides, which is the shape that would keep
    // every retry incomplete if regaining it also regained its own
    // attempt's verdict. Lane-c stands unreached at the checkpoint,
    // so the progress document has to be carrying its prior row.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let alive_named = |name: &str| {
        fixture
            .manager()
            .start(
                name,
                &fixture.root,
                StartOptions {
                    harness: "codex".to_owned(),
                    resume: Some(format!("{name}-conversation")),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        fixture.manager().load(name).unwrap()
    };
    let lead = alive_named("lead");
    let lane_b = alive_named("lane-b");
    let lane_c = alive_named("lane-c");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(lane_b.pane_id.clone().unwrap());
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lead", &lead.token, &["old-1"]);
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, Some("lead"));
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")),
            "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "started_at": 1_999_999_000.0,
            "finished_at": 1_999_999_500.0,
            "dry_run": false,
            "complete": false,
            "in_progress": true,
            "coordinator": {"name": "lead", "action": "revived-fresh",
                            "pane_id": lead.pane_id, "warning": "started fresh",
                            "orphan_custody_unrestored": ["old-1"],
                            "orphan_custody_consumable": ["old-1"],
                            "orphan_custody_generation": crate::subagents::token_marker(&lead.token)},
            "agents": [{"name": "lane-c", "action": "revived", "pane_id": lane_c.pane_id}],
        })
        .to_string(),
    )
    .unwrap();
    // Lane-b's fresh launch is the one launch this run makes, and
    // lane-c hasn't been reached when it runs.
    let progress = Arc::new(Mutex::new(None));
    let stash = progress.clone();
    let path = reports.join(format!("{BOOT}.json"));
    super::super::revive::act_once("operation-created", move || {
        *stash.lock().unwrap() = crate::restore::read_report(&path);
    });

    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let progress = progress
        .lock()
        .unwrap()
        .clone()
        .expect("progress stood on disk during the launch");
    assert_eq!(progress["in_progress"], true, "{progress}");
    assert_eq!(
        agent_row(&progress, "lane-c")["action"],
        "revived",
        "progress erased the row of a lane this run hadn't reached: {progress}"
    );
    assert_eq!(report["coordinator"]["action"], "revived-fresh", "{report}");
    assert_eq!(report["coordinator"]["resumed"], true, "{report}");
    assert_eq!(
        report["coordinator"]["orphan_custody_unrestored"],
        json!(["old-1"]),
        "the resumed coordinator's set went unnamed: {report}"
    );
    assert_eq!(
        agent_row(&report, "lane-b")["action"],
        "revived",
        "{report}"
    );
    assert_eq!(agent_row(&report, "lane-c")["resumed"], true, "{report}");
    assert_eq!(
        report["resumed_lanes"],
        json!(["lead", "lane-c"]),
        "{report}"
    );
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(fixture.manager().load("lead").unwrap().token, lead.token);
    assert!(
        !carry.exists(),
        "the resumed coordinator's carry stands for every later operation"
    );
}

/// A slotted lane whose harness is plainly live, as a killed
/// attempt's revive left it.
fn live_slotted_lane(fixture: &Fixture, name: &str, slot: &str) -> AgentRecord {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some(format!("{name}-conversation")),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    fixture.client.started.store(true, Ordering::Relaxed);
    let mut record = fixture.manager().load(name).unwrap();
    record.slot = Some(slot.to_owned());
    record.slot_project = Some(fixture.root.display().to_string());
    record.slot_isolation = Some("userns".to_owned());
    record.launch_spec = None;
    fixture.manager().save(&record).unwrap();
    record
}

/// The killed attempt's partial report in this boot's epoch.
fn prior_partial_report(fixture: &Fixture, coordinator: Value, agents: Value) {
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")),
            "registry_path": fs::canonicalize(fixture.root.join("registry"))
                .unwrap_or_else(|_| fixture.root.join("registry"))
                .display()
                .to_string(),
            "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "started_at": 1_999_999_000.0,
            "finished_at": 1_999_999_500.0,
            "dry_run": false,
            "complete": false,
            "in_progress": true,
            "coordinator": coordinator,
            "agents": agents,
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn a_resumed_lane_whose_slot_bind_disappeared_is_refused_with_its_custody() {
    // The alive proof ran first and the bind check then didn't run
    // at all (#3437 review), so a slot that stopped being mounted
    // between attempts completed in silence, sidecar and all. The
    // agent's report still completes beside its refusal, which is
    // what makes the standing carry decisive here; a refused
    // coordinator keeps its boot incomplete instead.
    for coordinator in [false, true] {
        let fixture = Fixture::new();
        let boxed = live_slotted_lane(&fixture, "boxed", "boxed-slot");
        let harness = fixture
            .manager()
            .live_harness_pid("boxed")
            .expect("the pane's harness is live");
        let registry = fixture.root.join("registry");
        let carry = super::unrestored_carry(&registry, "boxed", &boxed.token, &["old-1"]);
        let prior = json!({"name": "boxed", "action": "revived", "pane_id": boxed.pane_id,
                           "orphan_custody_unrestored": ["old-1"]});
        if coordinator {
            prior_partial_report(&fixture, prior, json!([]));
        } else {
            prior_partial_report(&fixture, Value::Null, json!([prior]));
        }
        let host = ScriptedHost::new();
        let root = fixture.root.display().to_string();
        host.answer(
            "image status",
            0,
            &format!("work/boxed-slot at {root} (ready)\n"),
            "",
        );
        // The hold and the lane's own check each find no bind mount.
        host.answer("findmnt", 1, "", "");
        host.answer("findmnt", 1, "", "");
        script_slot_transfer_owned_by(&host, "boxed-slot", "boxed", Some(harness));
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config(&fixture, coordinator.then_some("boxed")),
            &options(Some("/opt/wrkslots")),
        )
        .unwrap();
        let row = if coordinator {
            &report["coordinator"]
        } else {
            agent_row(&report, "boxed")
        };
        assert_eq!(
            row["action"], "refused",
            "coordinator={coordinator}: {report}"
        );
        assert_eq!(row["slot_bind"]["action"], "refused", "{report}");
        assert!(
            row["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("boxed-slot"),
            "{report}"
        );
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-1"]),
            "the refused resumed lane lost its set: {report}"
        );
        assert!(row.get("resumed").is_none(), "{report}");
        // The bind check holds no token, but the standing reading
        // didn't move the resumed row's set, so the proof's marker
        // survives the refusal and the subset doesn't (#3437 review).
        assert_eq!(
            row["orphan_custody_generation"],
            json!(crate::subagents::token_marker(&boxed.token)),
            "coordinator={coordinator}: {report}"
        );
        assert!(row.get("orphan_custody_consumable").is_none(), "{report}");
        assert_eq!(report["resumed_lanes"], json!([]), "{report}");
        assert_eq!(report["complete"], !coordinator, "{report}");
        assert_eq!(
            restore_exit_code(&report, false),
            if coordinator { 75 } else { 74 },
            "{report}"
        );
        assert!(
            carry.is_file(),
            "coordinator={coordinator}: a refused resumed lane's carry was consumed"
        );
        assert_eq!(fixture.manager().load("boxed").unwrap().token, boxed.token);
        assert!(
            !host
                .commands()
                .iter()
                .any(|command| command.contains("transfer-owner")),
            "a lane whose slot isn't mounted got a transfer: {:?}",
            host.commands()
        );
    }
}

#[test]
fn a_resumed_lane_meets_the_slot_owner_transfer_again() {
    // A carried row used to keep whatever transfer the killed
    // attempt recorded (#3437 review), so ownership that drifted
    // between attempts stood until somebody rebound the slot by
    // hand. Asking again is safe, since wrkslots treats the
    // identity that already owns the slot as already owned, and
    // both the coordinator and an ordinary lane meet it here.
    let fixture = Fixture::new();
    let lead = live_slotted_lane(&fixture, "lead", "lead-slot");
    let lane = live_slotted_lane(&fixture, "lane-a", "lane-slot");
    let harness = |name: &str| {
        fixture
            .manager()
            .live_harness_pid(name)
            .expect("the pane's harness is live")
    };
    let (lead_harness, lane_harness) = (harness("lead"), harness("lane-a"));
    let registry = fixture.root.join("registry");
    let lead_carry = super::unrestored_carry(&registry, "lead", &lead.token, &["old-1"]);
    let lane_carry = super::unrestored_carry(&registry, "lane-a", &lane.token, &["old-2"]);
    prior_partial_report(
        &fixture,
        json!({"name": "lead", "action": "revived", "pane_id": lead.pane_id,
               "orphan_custody_unrestored": ["old-1"],
               "orphan_custody_consumable": ["old-1"],
               "orphan_custody_generation": crate::subagents::token_marker(&lead.token)}),
        json!([{"name": "lane-a", "action": "revived", "pane_id": lane.pane_id,
                "orphan_custody_unrestored": ["old-2"],
                "orphan_custody_consumable": ["old-2"],
                "orphan_custody_generation": crate::subagents::token_marker(&lane.token)}]),
    );
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/lead-slot at {root} (ready)\nwork/lane-slot at {root} (ready)\n"),
        "",
    );
    // Each hold and each lane's own check finds the bind mounted.
    for _ in 0..6 {
        host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    }
    // The hold, the bind's two reads and the release each ask for
    // the slot row, so queue the scripted row well past them.
    for _ in 0..3 {
        script_slot_transfer_owned_by(&host, "lead-slot", "lead", Some(lead_harness));
        script_slot_transfer_owned_by(&host, "lane-slot", "lane-a", Some(lane_harness));
    }
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("lead")),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    for (row, harness) in [
        (&report["coordinator"], lead_harness),
        (agent_row(&report, "lane-a"), lane_harness),
    ] {
        assert_eq!(row["action"], "revived", "{report}");
        assert_eq!(row["resumed"], true, "{report}");
        assert_eq!(row["slot_bind"]["action"], "verified", "{report}");
        assert_eq!(row["slot_owner"]["action"], "transferred", "{report}");
        assert_eq!(row["slot_owner"]["owner_pid"], harness, "{report}");
    }
    let commands = host.commands();
    for slot in ["lead-slot", "lane-slot"] {
        assert!(
            commands
                .iter()
                .any(|command| command.contains(&format!("transfer-owner {slot}"))),
            "no transfer ran for {slot}: {commands:?}"
        );
    }
    assert_eq!(
        report["resumed_lanes"],
        json!(["lead", "lane-a"]),
        "{report}"
    );
    assert_eq!(report["complete"], true, "{report}");
    assert!(
        !lead_carry.exists() && !lane_carry.exists(),
        "the complete report left a resumed lane's carry standing"
    );
}

#[test]
fn an_incomplete_final_report_summarizes_the_rows_it_seeded() {
    // The seeding ran after the summaries (#3437 review), so the
    // written document held a revived-fresh row its refusal count
    // and `fresh_starts` warnings never mentioned. A missing
    // certificate is the plainest way to leave a lane unreached:
    // no brief or notice goes to it, and the document's counts
    // still have to describe the rows it carries.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{
            "name": "lane", "action": "revived-fresh", "pane_id": old.pane_id,
            "resumed": true, "warning": "lane was started FRESH",
            "slot_owner": {"action": "refused", "slot": "lane-slot"},
            "dead_named_tabs": [{"action": "closed"}, {"action": "reused"},
                                {"action": "closed", "dry_run": true}],
            "orphan_custody_unrestored": ["old-1"],
        }]),
    );
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let restore_config = RestoreConfig {
        certificate_file: Some(fixture.root.join("missing-cert.pem")),
        certificate_wait_seconds: Some(0),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], false, "{report}");
    assert_eq!(
        agent_row(&report, "lane")["action"],
        "revived-fresh",
        "{report}"
    );
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    for document in [&report, &recorded] {
        assert_eq!(document["refused"], 1, "{document}");
        assert_eq!(document["refused_lanes"], json!(["lane"]), "{document}");
        assert_eq!(
            document["fresh_starts"],
            json!(["lane was started FRESH"]),
            "{document}"
        );
        assert_eq!(document["replaced_dead_tabs"], 2, "{document}");
        assert_eq!(document["resumed_lanes"], json!(["lane"]), "{document}");
    }
    // The prompts stay this run's own: it proved nothing about the
    // lane, so it briefed and told nobody.
    assert_eq!(report["resume_briefs"], Value::Null, "{report}");
    assert_eq!(report["notice"], Value::Null, "{report}");
    assert_eq!(report["im_back"], Value::Null, "{report}");
    assert_eq!(restore_exit_code(&report, false), 75, "{report}");
}

#[test]
fn a_lane_replaced_after_its_plan_lends_no_custody_to_the_refused_row() {
    // The refused row unioned the plan's set with what the revive
    // captured, and a plan fallback further down put it back even
    // without the union (#3437 review): a lane replaced between
    // the plan and the locked check kept the old generation's
    // prompts beside its replacement. The checkpoint replaces the
    // record where a racing caller would have, after the plan and
    // the best-effort fill and before the locks judge it. The
    // killed attempt's row names a prompt of its own besides, since
    // the prior ids unjudged rows now carry must not reach a row
    // the revive judged.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "lane", "action": "revived", "pane_id": old.pane_id,
                "orphan_custody_unrestored": ["old-2"]}]),
    );
    let path = registry.join("agents/lane/agent.json");
    let token = old.token.clone();
    super::super::revive::act_once("revive-before-locks", move || {
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace(&token, "replacement-generation")).unwrap();
    });
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("agent was replaced before revive"),
        "{report}"
    );
    assert!(
        row.get("orphan_custody_unrestored").is_none(),
        "the old generation's prompts rode beside its replacement: {report}"
    );
    assert!(
        !row.to_string().contains("old-1") && !row.to_string().contains("old-2"),
        "the refusal quoted another generation, the killed attempt's row included: {report}"
    );
    assert!(carry.is_file(), "a mismatch consumed the carry");
    assert_eq!(
        fixture.manager().load("lane").unwrap().token,
        "replacement-generation"
    );
}

#[test]
fn an_incomplete_report_keeps_the_carry_its_retry_will_name_again() {
    // A lane that dies in the survival recheck forces the report
    // incomplete, and the bounded retry doesn't resume its row, so
    // it revives the lane clean and overwrites the document that
    // named the prompts (#3437 review). Spending the carry on the
    // incomplete write would lose the set to the very retry that
    // report exists to invite.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let host = KillOnSleepHost {
        inner: ScriptedHost::new(),
        client: &fixture.client,
        killed: Cell::new(false),
    };
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "died-after-launch", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    assert_eq!(report["complete"], false, "{report}");
    let published = fixture.manager().load("lane").unwrap();
    assert_ne!(published.token, old.token);
    assert!(
        carry_at(&registry, &published.token).is_file(),
        "an incomplete report spent the carry its retry needs"
    );
    // The document on disk says the same thing, since that's the
    // one the retry reads and then replaces.
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(recorded["complete"], false, "{recorded}");
    assert_eq!(
        agent_row(&recorded, "lane")["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{recorded}"
    );

    // And the retry itself, which this test's name always promised
    // (#3437 review). The fake's closed panes don't make its
    // `process_liveness` answer dead, so the published pane is
    // marked dead and unclosed here — the shape a harness that died
    // into its shell leaves — while the host kills nothing the
    // second time and keeps the epoch, user manager included.
    let pane = published.pane_id.clone().unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(pane.clone());
    fixture.client.herdr_closed.lock().unwrap().remove(&pane);
    fixture.client.started.store(false, Ordering::Relaxed);
    let retry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&retry, "lane");
    assert_eq!(row["action"], "revived", "{retry}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "the retry revived the lane clean and named nothing: {retry}"
    );
    assert_eq!(retry["complete"], true, "{retry}");
    let overwritten =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(overwritten["complete"], true, "{overwritten}");
    assert_eq!(
        agent_row(&overwritten, "lane")["orphan_custody_unrestored"],
        json!(["old-1"]),
        "the document the retry overwrote the incomplete one with lost the set: {overwritten}"
    );
    let third = published_carry_gone(&fixture, "lane", &retry);
    assert_ne!(third, published.token, "the retry minted no generation");
    assert_ne!(third, old.token);
}

#[test]
fn a_failed_final_report_write_leaves_every_carry_standing() {
    // Restore's order, pinned (#3437 review): consuming immediately
    // before the final write would pass every other test here, since
    // they all read a report that landed. A directory standing at
    // the report path makes that write fail after the lane has
    // already revived and named its set to nobody.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let restore_config = config(&fixture, None);
    fs::create_dir_all(fixture.root.join("reports").join(format!("{BOOT}.json"))).unwrap();
    let host = ScriptedHost::new();
    let error = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap_err()
    .to_string();
    assert!(!error.is_empty());
    let published = fixture.manager().load("lane").unwrap();
    assert_ne!(
        published.token, old.token,
        "the lane never revived, so this proves nothing about the order"
    );
    assert!(
        carry_at(&registry, &published.token).is_file(),
        "a failed final write lost the set it couldn't report"
    );
}

/// One lane whose harness is plainly live, under its own name. The
/// fake answers liveness from one shared `started` flag, so a test
/// that also makes dead lanes sets it again once they're made: dead
/// panes answer dead either way.
fn alive_named_lane(fixture: &Fixture, name: &str) -> AgentRecord {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some(format!("{name}-conversation")),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    fixture.client.started.store(true, Ordering::Relaxed);
    fixture.manager().load(name).unwrap()
}

/// The ids one carry file holds now.
fn carry_ids(path: &Path) -> Value {
    let doc: Value = serde_json::from_slice(
        &fs::read(path).unwrap_or_else(|error| panic!("no carry at {}: {error}", path.display())),
    )
    .unwrap();
    doc["orphan_custody_unrestored"].clone()
}

#[test]
fn a_resumed_row_names_a_prompt_settled_between_attempts_and_spends_only_its_own() {
    // #3437 review, the resumed half. The cloned row took its ids
    // from the killed attempt alone, so a prompt settled into the
    // same token's carry between attempts stood unnamed in a
    // complete, replayed report. The row names the union now, with
    // one custody warning rather than the subset's beside it, while
    // the sidecar stays exactly the prior ids: the between-attempts
    // prompt is the carry's remainder, and a lane whose prior row
    // named nothing — promoted or revived — mints no consumable set
    // out of a standing reading. The coordinator rides along, since
    // its collection is the one a missing extend loses.
    let fixture = Fixture::new();
    let lead = alive_named_lane(&fixture, "lead");
    let lane_a = alive_named_lane(&fixture, "lane-a");
    let lane_b = alive_named_lane(&fixture, "lane-b");
    let lane_c = alive_named_lane(&fixture, "lane-c");
    let registry = fixture.root.join("registry");
    let lead_carry = super::unrestored_carry(&registry, "lead", &lead.token, &["old-1", "old-9"]);
    let lane_carry =
        super::unrestored_carry(&registry, "lane-a", &lane_a.token, &["old-2", "old-8"]);
    let promoted_carry = super::unrestored_carry(&registry, "lane-b", &lane_b.token, &["old-7"]);
    let clean_carry = super::unrestored_carry(&registry, "lane-c", &lane_c.token, &["old-6"]);
    let note = |id: &str| {
        crate::subagents::orphan_custody_note(&[id.to_owned()]).expect("one prompt is a note")
    };
    prior_partial_report(
        &fixture,
        json!({"name": "lead", "action": "revived", "pane_id": lead.pane_id,
               "orphan_custody_unrestored": ["old-1"],
               "orphan_custody_consumable": ["old-1"],
               "orphan_custody_generation": crate::subagents::token_marker(&lead.token),
               "warnings": ["something else entirely", note("old-1")]}),
        json!([
            {"name": "lane-a", "action": "revived", "pane_id": lane_a.pane_id,
             "orphan_custody_unrestored": ["old-2"],
             "orphan_custody_consumable": ["old-2"],
             "orphan_custody_generation": crate::subagents::token_marker(&lane_a.token),
             "warnings": [note("old-2")]},
            {"name": "lane-b", "action": "promoted", "pane_id": lane_b.pane_id,
             "orphan_custody_consumable": [],
             "orphan_custody_generation": crate::subagents::token_marker(&lane_b.token)},
            {"name": "lane-c", "action": "revived", "pane_id": lane_c.pane_id,
             "orphan_custody_consumable": [],
             "orphan_custody_generation": crate::subagents::token_marker(&lane_c.token)},
        ]),
    );
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, Some("lead"));
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    for (row, ids, consumable) in [
        (
            &report["coordinator"],
            json!(["old-1", "old-9"]),
            json!(["old-1"]),
        ),
        (
            agent_row(&report, "lane-a"),
            json!(["old-2", "old-8"]),
            json!(["old-2"]),
        ),
        (agent_row(&report, "lane-b"), json!(["old-7"]), json!([])),
        (agent_row(&report, "lane-c"), json!(["old-6"]), json!([])),
    ] {
        assert_eq!(row["resumed"], true, "{report}");
        assert_eq!(
            row["orphan_custody_unrestored"], ids,
            "a resumed row named only what the killed attempt held: {report}"
        );
        assert_eq!(
            row["orphan_custody_consumable"], consumable,
            "the standing union grew the consumable subset: {report}"
        );
        let custody_warnings = row["warnings"]
            .as_array()
            .map(|warnings| {
                warnings
                    .iter()
                    .filter(|warning| {
                        warning
                            .as_str()
                            .is_some_and(|warning| warning.contains("queue custody"))
                    })
                    .count()
            })
            .unwrap_or_default();
        assert_eq!(
            custody_warnings, 1,
            "the subset's note stood beside the union's: {row}"
        );
    }
    assert!(
        report["coordinator"]["warnings"]
            .to_string()
            .contains("something else entirely"),
        "naming the union dropped a warning that wasn't about custody: {report}"
    );
    assert!(
        report["coordinator"]["warnings"]
            .to_string()
            .contains("except old-1, old-9"),
        "{report}"
    );
    // The rows stay bound to the generations that answered, by
    // marker and never by token.
    for (row, token) in [
        (&report["coordinator"], &lead.token),
        (agent_row(&report, "lane-a"), &lane_a.token),
        (agent_row(&report, "lane-b"), &lane_b.token),
        (agent_row(&report, "lane-c"), &lane_c.token),
    ] {
        assert_eq!(
            row["orphan_custody_generation"],
            json!(crate::subagents::token_marker(token)),
            "{report}"
        );
        assert!(!row.to_string().contains(token.as_str()), "{row}");
    }
    // Spending didn't move: exactly the prior ids went, and the
    // lanes no sidecar answered for keep their whole carries.
    assert_eq!(carry_ids(&lead_carry), json!(["old-9"]));
    assert_eq!(carry_ids(&lane_carry), json!(["old-8"]));
    assert_eq!(carry_ids(&promoted_carry), json!(["old-7"]));
    assert_eq!(carry_ids(&clean_carry), json!(["old-6"]));

    // The report is complete, so the next run replays it — which is
    // why the union had to be in this document rather than a later
    // one nobody writes.
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(
        again["coordinator"]["orphan_custody_unrestored"],
        json!(["old-1", "old-9"]),
        "{again}"
    );
    assert_eq!(
        agent_row(&again, "lane-a")["orphan_custody_unrestored"],
        json!(["old-2", "old-8"]),
        "{again}"
    );
    assert_eq!(carry_ids(&lead_carry), json!(["old-9"]));
}

#[test]
fn every_row_no_revive_judged_names_the_custody_standing_for_it() {
    // #3437 review, the whole unjudged matrix. A skip plan names
    // nothing however much the carry holds, the loop's own
    // short-circuits never planned at all, and a refused or excluded
    // agent doesn't block `complete` — so every one of these rows
    // landed silent in a complete, replayed report. Each names the
    // standing set now, the killed attempt's ids included where it
    // left a row, and none of them spends anything: only the lane a
    // real revive finished loses its carry.
    let fixture = Fixture::new();
    let excluded = dead_named(&fixture, "excluded-lane");
    let unlisted = dead_named(&fixture, "unlisted-lane");
    let mut stopped = dead_named(&fixture, "stopped-lane");
    stopped.lifecycle = "stopped".to_owned();
    fixture.manager().save(&stopped).unwrap();
    // No pinned identity is what blocks a dead lane's plan: its
    // death can't be verified, so the plan refuses before any launch.
    let mut blocked = dead_named(&fixture, "blocked-lane");
    blocked.harness_identity = None;
    blocked.anchor_rule = None;
    blocked.custom_process_identity = None;
    fixture.manager().save(&blocked).unwrap();
    let dead = dead_named(&fixture, "dead-lane");
    let lead = alive_named_lane(&fixture, "lead");
    let alive = alive_named_lane(&fixture, "alive-lane");
    let registry = fixture.root.join("registry");
    let carries: Vec<(PathBuf, Value)> = [
        ("lead", &lead, "old-1"),
        ("excluded-lane", &excluded, "old-9"),
        ("unlisted-lane", &unlisted, "old-3"),
        ("stopped-lane", &stopped, "old-4"),
        ("alive-lane", &alive, "old-5"),
        ("blocked-lane", &blocked, "old-6"),
    ]
    .into_iter()
    .map(|(name, record, id)| {
        (
            super::unrestored_carry(&registry, name, &record.token, &[id]),
            json!([id]),
        )
    })
    .collect();
    super::unrestored_carry(&registry, "dead-lane", &dead.token, &["old-7"]);
    // The killed attempt revived the excluded lane under an earlier
    // configuration; this run replaces that row by name, so its ids
    // have to ride into the exclusion beside what stands now.
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "excluded-lane", "action": "revived",
                "pane_id": excluded.pane_id, "orphan_custody_unrestored": ["old-2"]}]),
    );
    let host = ScriptedHost::new();
    let restore_config = RestoreConfig {
        exclude: vec!["excluded-lane".to_owned()],
        agents: Some(vec![
            "stopped-lane".to_owned(),
            "alive-lane".to_owned(),
            "blocked-lane".to_owned(),
            "dead-lane".to_owned(),
        ]),
        ..config(&fixture, Some("lead"))
    };

    // A dry run resumes nobody, so the prior row isn't its to quote,
    // but every row still names what stands — the dry revive's own
    // included — and nothing is spent.
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(dry["coordinator"]["action"], "skipped", "{dry}");
    assert_eq!(
        dry["coordinator"]["orphan_custody_unrestored"],
        json!(["old-1"]),
        "a live coordinator's skip named nothing: {dry}"
    );
    for (name, action, ids) in [
        ("excluded-lane", "excluded", json!(["old-9"])),
        ("unlisted-lane", "excluded", json!(["old-3"])),
        ("stopped-lane", "skipped", json!(["old-4"])),
        ("alive-lane", "skipped", json!(["old-5"])),
        ("blocked-lane", "refused", json!(["old-6"])),
        ("dead-lane", "revive", json!(["old-7"])),
    ] {
        let row = agent_row(&dry, name);
        assert_eq!(row["action"], action, "{name}: {dry}");
        assert_eq!(
            row["orphan_custody_unrestored"], ids,
            "the dry {name} row named nothing: {dry}"
        );
    }
    for (carry, ids) in &carries {
        assert_eq!(&carry_ids(carry), ids, "a dry run spent a carry");
    }
    assert!(carry_at(&registry, &dead.token).is_file());

    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    // The blocked lane refuses and the report still completes beside
    // it, which is what made the silence permanent.
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["coordinator"]["action"], "skipped", "{report}");
    assert_eq!(
        report["coordinator"]["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    for (name, action, ids) in [
        ("excluded-lane", "excluded", json!(["old-2", "old-9"])),
        ("unlisted-lane", "excluded", json!(["old-3"])),
        ("stopped-lane", "skipped", json!(["old-4"])),
        ("alive-lane", "skipped", json!(["old-5"])),
        ("blocked-lane", "refused", json!(["old-6"])),
        ("dead-lane", "revived", json!(["old-7"])),
    ] {
        let row = agent_row(&report, name);
        assert_eq!(row["action"], action, "{name}: {report}");
        assert_eq!(
            row["orphan_custody_unrestored"], ids,
            "the {name} row named nothing it should have: {report}"
        );
    }
    assert!(
        agent_row(&report, "stopped-lane")["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("lifecycle is not running"),
        "{report}"
    );
    assert!(
        agent_row(&report, "alive-lane")["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("is alive"),
        "{report}"
    );
    // Every row whose plan documented a token carries that
    // generation's marker now (#3437 review), the coordinator's
    // live skip included, and none of them gains a consumable
    // subset: the marker only decides whose display a later row
    // may inherit. The rows nobody holds a token for stay unmarked
    // here, because the excluded lane's set moved — a settle landed
    // beside the killed attempt's ids — and the unlisted lane never
    // had a marked row to keep one from.
    assert_eq!(
        report["coordinator"]["orphan_custody_generation"],
        json!(crate::subagents::token_marker(&lead.token)),
        "{report}"
    );
    for (name, record) in [
        ("stopped-lane", &stopped),
        ("alive-lane", &alive),
        ("blocked-lane", &blocked),
    ] {
        let row = agent_row(&report, name);
        assert_eq!(
            row["orphan_custody_generation"],
            json!(crate::subagents::token_marker(&record.token)),
            "the {name} row dropped its generation: {report}"
        );
        assert!(
            row.get("orphan_custody_consumable").is_none(),
            "the unjudged {name} row looked spendable: {report}"
        );
    }
    for name in ["excluded-lane", "unlisted-lane"] {
        assert!(
            agent_row(&report, name)
                .get("orphan_custody_generation")
                .is_none(),
            "the {name} row bound prompts nobody could attribute: {report}"
        );
    }
    for (carry, ids) in &carries {
        assert_eq!(
            &carry_ids(carry),
            ids,
            "a row no revive judged spent its carry"
        );
    }
    assert_ne!(
        published_carry_gone(&fixture, "dead-lane", &report),
        dead.token
    );

    // The replay repeats the rows rather than deciding them again.
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert_eq!(again["coordinator"], report["coordinator"], "{again}");

    // Registry-derived state has two rows of its own, and an
    // unregistered coordinator is the third shape no revive judges.
    // The undecidable record offers a pending journal and nothing
    // more: its lifecycle is gone, so the journal is the only thing
    // that can still name its generations honestly.
    let fixture = Fixture::new();
    let mut stopped = dead_named(&fixture, "stopped-lane");
    stopped.lifecycle = "stopped".to_owned();
    fixture.manager().save(&stopped).unwrap();
    let broken = dead_named(&fixture, "broken");
    let registry = fixture.root.join("registry");
    let stopped_carry =
        super::unrestored_carry(&registry, "stopped-lane", &stopped.token, &["old-4"]);
    let broken_carry = super::unrestored_carry(&registry, "broken", &broken.token, &["old-8"]);
    super::super::revive::fail_once("ready");
    assert!(fixture
        .manager()
        .revive("broken", false, None, Duration::from_secs(30))
        .is_err());
    assert!(
        registry
            .join(format!(".revives/{}.json", broken.token))
            .is_file(),
        "no pending journal stands for the undecidable record"
    );
    let path = registry.join("agents/broken/agent.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc.as_object_mut().unwrap().remove("lifecycle");
    agent::atomic_json(&path, &doc).unwrap();
    let ghost_carry = super::unrestored_carry(&registry, "ghost", "ghost-token", &["old-6"]);
    prior_partial_report(
        &fixture,
        json!({"name": "ghost", "action": "revived",
               "orphan_custody_unrestored": ["old-6"]}),
        json!([]),
    );
    let host = ScriptedHost::new();
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("ghost")),
        &options(None),
    )
    .unwrap();
    let derived = agent_row(&report, "stopped-lane");
    assert_eq!(derived["action"], "skipped", "{report}");
    assert!(
        derived["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("registry-derived"),
        "{report}"
    );
    assert_eq!(
        derived["orphan_custody_unrestored"],
        json!(["old-4"]),
        "a derived skip named nothing: {report}"
    );
    let undecidable = agent_row(&report, "broken");
    assert_eq!(undecidable["action"], "refused", "{report}");
    assert!(
        undecidable["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("cannot derive"),
        "{report}"
    );
    assert_eq!(
        undecidable["orphan_custody_unrestored"],
        json!(["old-8"]),
        "the pending journal's set went unnamed: {report}"
    );
    assert_eq!(report["coordinator"]["action"], "refused", "{report}");
    assert!(
        report["coordinator"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("not registered"),
        "{report}"
    );
    assert_eq!(
        report["coordinator"]["orphan_custody_unrestored"],
        json!(["old-6"]),
        "the unregistered coordinator dropped the killed attempt's ids: {report}"
    );
    assert_eq!(report["complete"], false, "{report}");
    assert_eq!(carry_ids(&stopped_carry), json!(["old-4"]));
    assert_eq!(carry_ids(&broken_carry), json!(["old-8"]));
    assert_eq!(carry_ids(&ghost_carry), json!(["old-6"]));
}

/// A host that dies outright at the first slot transfer, as a unit
/// timeout or an OOM kill during `transfer-owner` would: no refusal
/// path runs, and the durable files stand exactly as they were
/// written. The inner host answers everything else, user manager
/// included, so the retry stays in the same epoch.
struct KillOnTransferHost {
    inner: ScriptedHost,
    killed: Cell<bool>,
}

impl Host for KillOnTransferHost {
    fn boot_id(&self) -> crate::subagents::Result<String> {
        self.inner.boot_id()
    }
    fn user_manager_id(&self) -> Option<String> {
        self.inner.user_manager_id()
    }
    fn boot_time(&self) -> Option<u64> {
        self.inner.boot_time()
    }
    fn now(&self) -> f64 {
        self.inner.now()
    }
    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> CommandOutcome {
        if argv.iter().any(|word| word == "transfer-owner") && !self.killed.replace(true) {
            panic!("injected kill during transfer-owner");
        }
        self.inner.run(argv, cwd, timeout)
    }
}

#[test]
fn a_kill_during_the_slot_transfer_leaves_a_row_the_retry_resumes() {
    // #3437 review: the row and its custody sat in memory while the
    // transfer ran up to three 120-second attempts, so a kill in
    // there left a live lane, a carry and no row at all. The retry
    // then planned a live skip, which names the standing set now but
    // transfers nothing, because a skip never meets the transfer.
    // Progress before the slow slot work is what makes the retry
    // resume the lane and ask again.
    let fixture = Fixture::new();
    let slotted = promotable_slotted(&fixture, "slotted", "slotted-slot");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "slotted", &slotted.token, &["old-1"]);
    let restore_config = config(&fixture, None);
    // The hold on the retry, each bind check and the transfer itself
    // all read the mount or the slot row, so both hosts are scripted
    // well past what one run asks.
    let script = |host: &ScriptedHost| {
        let root = fixture.root.display().to_string();
        host.answer(
            "image status",
            0,
            &format!("work/slotted-slot at {root} (ready)\n"),
            "",
        );
        for _ in 0..6 {
            host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
            script_slot_transfer(host, "slotted-slot", "slotted");
        }
    };
    let host = KillOnTransferHost {
        inner: ScriptedHost::new(),
        killed: Cell::new(false),
    };
    script(&host.inner);
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore(
            &fixture.client,
            &registry,
            &host,
            &restore_config,
            &options(Some("/opt/wrkslots")),
        )
    }));
    assert!(crashed.is_err(), "the kill didn't land in the transfer");
    let progress =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .expect("progress stood on disk when the transfer died");
    assert_eq!(progress["in_progress"], true, "{progress}");
    let row = agent_row(&progress, "slotted");
    assert_eq!(
        row["action"], "promoted",
        "the decided row wasn't on disk before the transfer: {progress}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{progress}"
    );
    assert!(
        row.get("slot_owner").is_none(),
        "the progress row claims a transfer that never answered: {progress}"
    );

    let host = ScriptedHost::new();
    script(&host);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let row = agent_row(&report, "slotted");
    assert_eq!(row["action"], "promoted", "{report}");
    assert_eq!(
        row["resumed"], true,
        "the retry met a live skip instead of the row: {report}"
    );
    assert_eq!(
        row["slot_owner"]["action"], "transferred",
        "the transfer never reran: {report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    assert!(
        host.commands()
            .iter()
            .any(|command| command.contains("transfer-owner slotted-slot")),
        "{:?}",
        host.commands()
    );
    assert_eq!(report["complete"], true, "{report}");
    // A promote publishes no generation, so the carry still stands
    // for whoever finishes the lane.
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
}

#[test]
fn a_fresh_start_refusal_names_a_prompt_settled_after_its_plan() {
    // #3437 review: the fresh mark's refusal quoted the plan, and
    // the plan predates the sweep's Herdr closes and the mark's wait
    // for the lifecycle lock. The checkpoint settles `old-9` in
    // exactly that window and then refuses the mark, so a row naming
    // the plan alone loses the prompt to a complete report.
    let fixture = Fixture::new();
    let old = dead_claude_agent(&fixture);
    let claude = fixture.root.join("claude-config");
    fs::create_dir_all(claude.join("projects")).unwrap();
    let _roots = pretend_claude_roots(vec![claude]);
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "lane", "action": "revived", "pane_id": old.pane_id,
                "orphan_custody_unrestored": ["old-2"]}]),
    );
    let settled = registry.clone();
    let token = old.token.clone();
    super::super::revive::act_once("fresh-mark-before-locks", move || {
        super::unrestored_carry(&settled, "lane", &token, &["old-9"]);
    });
    super::super::revive::fail_once("fresh-mark-before-locks");
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("a fresh start was refused"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "old-9"]),
        "the refusal quoted the plan alone: {report}"
    );
    assert!(
        row["warnings"].to_string().contains("except old-1, old-9"),
        "{report}"
    );
    assert!(
        !row.to_string().contains("old-2"),
        "the judged plan cleared the prior prompt, and the standing \
         union that caught old-9 shouldn't resurrect it: {report}"
    );
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
    assert_eq!(
        carry_ids(&carry),
        json!(["old-1", "old-9"]),
        "a refused fresh start spent the carry"
    );
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(
        agent_row(&again, "lane")["orphan_custody_unrestored"],
        json!(["old-1", "old-9"]),
        "{again}"
    );
}

#[test]
fn a_team_restart_row_for_a_replaced_lane_names_no_entry_custody() {
    // The user-visible half of the restart merge (#3437 review): the
    // locked revive clears its set when the generation moved, and
    // the restart used to merge that empty outcome into its entry
    // set and keep it, so the failed team row named the old
    // generation's prompts beside its replacement. The checkpoint
    // replaces the record where a racing caller would have, after
    // the entry reading and the best-effort fill and before the
    // locks judge it.
    let fixture = Fixture::new();
    let lead = dead_named(&fixture, "lead");
    let alpha = dead_named(&fixture, "alpha");
    let registry = fixture.root.join("registry");
    let path = registry.join("agents/alpha/agent.json");
    manage_team_lane(&registry, &lead, "alpha");
    let carry = super::unrestored_carry(&registry, "alpha", &alpha.token, &["old-1"]);
    let replaced = alpha.token.clone();
    super::super::revive::act_once("revive-before-locks", move || {
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace(&replaced, "replacement-generation")).unwrap();
    });
    let report = fixture
        .manager()
        .restart_team(
            "lead",
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
        )
        .unwrap();
    let rows = report["agents"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{report}");
    let row = &rows[0];
    assert_eq!(row["name"], "alpha", "{report}");
    assert_eq!(row["action"], "failed", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("agent was replaced before revive"),
        "{row}"
    );
    assert!(
        row.get("orphan_custody_unrestored").is_none(),
        "the old generation's prompts rode beside its replacement: {row}"
    );
    assert!(
        !row.to_string().contains("old-1"),
        "the failed row quoted another generation: {row}"
    );
    assert_eq!(report["refused_lanes"], json!(["alpha"]), "{report}");
    assert!(carry.is_file(), "a mismatch consumed the carry");
    assert_eq!(
        fixture.manager().load("alpha").unwrap().token,
        "replacement-generation"
    );
}

#[test]
fn a_revive_that_failed_before_judging_leaves_the_plan_and_the_carry_to_answer() {
    // #3437 review: an empty captured set can't say whether the
    // revive judged a clean queue or never got as far as judging.
    // A failure before the first capture judged nothing, so the row
    // names the plan's ids beside a prompt settled after the plan;
    // the replaced-lane test above pins the other direction, where
    // a cleared set stands alone.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let settled = registry.clone();
    let token = old.token.clone();
    super::super::revive::act_once("revive-before-first-capture", move || {
        super::unrestored_carry(&settled, "lane", &token, &["old-9"]);
    });
    super::super::revive::fail_once("revive-before-first-capture");
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "old-9"]),
        "an unjudged revive read as a clean queue: {report}"
    );
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
    assert_eq!(carry_ids(&carry), json!(["old-1", "old-9"]));
}

#[test]
fn prior_ids_survive_the_rows_no_revive_judged_and_a_damaged_carry_warns() {
    // #3437 review: the bind refusal only saw a successful resumed
    // row and `recover_agent` saw no prior ids at all, while the
    // standing reader discarded damage exactly as it discarded
    // absence. A lane whose alive proof failed therefore lost what
    // the killed attempt held, and a lane whose only carry copy had
    // gone bad landed silent in a report the next run replays. The
    // carries here are damaged on purpose, since a sound one would
    // answer for the prior ids itself and prove nothing about the
    // threading. An alive lane with a prior row resumes instead of
    // skipping, so its row here is the one with no earlier reading:
    // damage alone has to reach the report.
    let fixture = Fixture::new();
    let mut stopped = dead_named(&fixture, "stopped-lane");
    stopped.lifecycle = "stopped".to_owned();
    fixture.manager().save(&stopped).unwrap();
    let slotted = promotable_slotted(&fixture, "slotted", "slotted-slot");
    let alive = alive_named_lane(&fixture, "alive-lane");
    let registry = fixture.root.join("registry");
    let mut carries = Vec::new();
    for (name, record, id) in [
        ("stopped-lane", &stopped, "old-1"),
        ("slotted", &slotted, "old-2"),
        ("alive-lane", &alive, "old-3"),
    ] {
        let carry = super::unrestored_carry(&registry, name, &record.token, &[id]);
        fs::write(&carry, "{ not json\n").unwrap();
        carries.push(carry);
    }
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([
            {"name": "stopped-lane", "action": "revived", "pane_id": stopped.pane_id,
             "orphan_custody_unrestored": ["old-1"]},
            {"name": "slotted", "action": "revived", "pane_id": slotted.pane_id,
             "orphan_custody_unrestored": ["old-2"]},
        ]),
    );
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (mounted)\n"),
        "",
    );
    host.answer("findmnt", 1, "", "");
    let restore_config = RestoreConfig {
        agents: Some(vec![
            "stopped-lane".to_owned(),
            "slotted".to_owned(),
            "alive-lane".to_owned(),
        ]),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    for (name, action, ids) in [
        ("stopped-lane", "skipped", json!(["old-1"])),
        ("slotted", "refused", json!(["old-2"])),
    ] {
        let row = agent_row(&report, name);
        assert_eq!(row["action"], action, "{name}: {report}");
        assert_eq!(
            row["orphan_custody_unrestored"], ids,
            "the {name} row dropped the killed attempt's ids: {report}"
        );
        assert!(
            row["warnings"].to_string().contains("may stand unnamed"),
            "the {name} row hid the damage beside the ids it kept: {report}"
        );
    }
    assert_eq!(
        agent_row(&report, "slotted")["slot_bind"]["action"],
        "refused",
        "{report}"
    );
    // Nothing survived to name here, so the warning is the whole
    // report the lane gets — and it has to be there.
    let row = agent_row(&report, "alive-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert!(
        row.get("orphan_custody_unrestored").is_none(),
        "a damaged carry invented ids: {report}"
    );
    let warnings = row["warnings"].to_string();
    assert!(
        warnings.contains("may stand unnamed")
            && warnings.contains("unrestored replace queue custody carry"),
        "a damaged carry read as a clean queue: {report}"
    );
    for carry in &carries {
        assert!(carry.is_file(), "a damaged carry was consumed");
    }

    // Complete, so this document is the one every later run sees.
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
}

#[test]
fn custody_survives_a_row_leaving_the_revived_class_and_a_deleted_copy() {
    // #3437 review. Prior rows came only from the revived class, so
    // a lane revived beside a damaged carry and then excluded, while
    // a ghost coordinator kept the report incomplete, showed its
    // prompts once; the next attempt couldn't see that excluded row
    // at all, and the damaged carry could only contribute a warning.
    // Damage and retractions lived only as prose besides, which is
    // why deleting the damaged copy used to make the row read clean.
    // Resume still takes the revived class alone — neither lane here
    // resumes — while custody and the incomplete seeding cover every
    // row the killed attempt left.
    let fixture = Fixture::new();
    let excluded = dead_named(&fixture, "excluded-lane");
    let mut blocked = dead_named(&fixture, "blocked-lane");
    blocked.harness_identity = None;
    blocked.anchor_rule = None;
    blocked.custom_process_identity = None;
    fixture.manager().save(&blocked).unwrap();
    let registry = fixture.root.join("registry");
    let excluded_carry =
        super::unrestored_carry(&registry, "excluded-lane", &excluded.token, &["old-2"]);
    fs::write(&excluded_carry, "{ not json\n").unwrap();
    let blocked_carry =
        super::unrestored_carry(&registry, "blocked-lane", &blocked.token, &["old-6"]);
    fs::write(&blocked_carry, "{ not json\n").unwrap();
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([
            {"name": "excluded-lane", "action": "revived", "pane_id": excluded.pane_id,
             "orphan_custody_unrestored": ["old-2"], "orphan_custody_retracted": ["old-9"],
             "orphan_custody_generation": crate::subagents::token_marker(&excluded.token)},
            {"name": "blocked-lane", "action": "revived", "pane_id": blocked.pane_id,
             "orphan_custody_unrestored": ["old-6"],
             "orphan_custody_generation": crate::subagents::token_marker(&blocked.token)},
        ]),
    );
    let host = ScriptedHost::new();
    let restore_config = RestoreConfig {
        exclude: vec!["excluded-lane".to_owned()],
        agents: Some(vec!["blocked-lane".to_owned()]),
        ..config(&fixture, Some("ghost-lead"))
    };
    let first = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(first["complete"], false, "{first}");
    assert_eq!(first["coordinator"]["action"], "refused", "{first}");
    for (name, action, ids) in [
        ("excluded-lane", "excluded", json!(["old-2"])),
        ("blocked-lane", "refused", json!(["old-6"])),
    ] {
        let row = agent_row(&first, name);
        assert_eq!(row["action"], action, "{name}: {first}");
        assert_eq!(row["orphan_custody_unrestored"], ids, "{name}: {first}");
        assert_eq!(
            row["orphan_custody_damage"].as_array().map(Vec::len),
            Some(1),
            "the {name} row saved its damage only as prose: {first}"
        );
        assert!(
            row["orphan_custody_damage"]
                .to_string()
                .contains("it isn't JSON"),
            "{name}: {first}"
        );
    }
    assert_eq!(
        agent_row(&first, "excluded-lane")["orphan_custody_retracted"],
        json!(["old-9"]),
        "{first}"
    );
    // This registry has one report location, so there's no earlier
    // document for a marker to ride in from (#3437 review). The
    // excluded row keeps the revived row's marker itself, because
    // the broken carry added damage and moved no prompts, while the
    // blocked row stamps the token its plan documented. Neither
    // gains a subset.
    for (name, record) in [("excluded-lane", &excluded), ("blocked-lane", &blocked)] {
        let row = agent_row(&first, name);
        assert_eq!(
            row["orphan_custody_generation"],
            json!(crate::subagents::token_marker(&record.token)),
            "the {name} row dropped its generation: {first}"
        );
        assert!(row.get("orphan_custody_consumable").is_none(), "{first}");
    }

    // Somebody deletes the excluded lane's damaged copy between
    // attempts. That copy now reads exactly like one that was never
    // damaged, so only the structured sentences can keep the row
    // honest; the blocked lane's copy stays damaged, and its refused
    // row is the one the second attempt has to read custody from.
    fs::remove_file(&excluded_carry).unwrap();
    let second = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(second["complete"], false, "{second}");
    for (name, action, ids) in [
        ("excluded-lane", "excluded", json!(["old-2"])),
        ("blocked-lane", "refused", json!(["old-6"])),
    ] {
        let row = agent_row(&second, name);
        assert_eq!(row["action"], action, "{name}: {second}");
        assert_eq!(
            row["orphan_custody_unrestored"], ids,
            "the second attempt lost the {name} row's prompts: {second}"
        );
        assert_eq!(
            row["orphan_custody_damage"],
            agent_row(&first, name)["orphan_custody_damage"],
            "the second attempt changed the {name} damage: {second}"
        );
        let warnings = row["warnings"].to_string();
        assert_eq!(warnings.matches("may stand unnamed").count(), 1, "{second}");
        assert!(warnings.contains("it isn't JSON"), "{second}");
        assert!(
            row.get("resumed").is_none(),
            "a row outside the revived class resumed: {second}"
        );
    }
    assert_eq!(
        agent_row(&second, "excluded-lane")["orphan_custody_retracted"],
        json!(["old-9"]),
        "the retraction didn't survive the class change: {second}"
    );
    for (name, record) in [("excluded-lane", &excluded), ("blocked-lane", &blocked)] {
        assert_eq!(
            agent_row(&second, name)["orphan_custody_generation"],
            json!(crate::subagents::token_marker(&record.token)),
            "the second attempt lost the {name} marker: {second}"
        );
    }
    assert!(blocked_carry.is_file(), "a damaged carry was consumed");
    // The document on disk is the one a third attempt reads.
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(recorded["agents"], second["agents"], "{recorded}");
}

#[test]
fn a_resumed_row_unions_its_old_damage_and_a_judged_revive_supersedes_it() {
    // #3437 review. A resumed row kept its old damage warning only
    // when the new reading came back clean, because the naming
    // helper deleted every old warning whenever the new reading had
    // damage of its own. Structured sentences compose instead: the
    // unjudged standing reading unions them, while a judged revive
    // really does supersede damage from a copy it read strictly.
    let fixture = Fixture::new();
    let alive = alive_named_lane(&fixture, "alive-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "alive-lane", &alive.token, &["old-1"]);
    fs::write(&carry, "{ not json\n").unwrap();
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "alive-lane", "action": "revived", "pane_id": alive.pane_id,
                "orphan_custody_unrestored": ["old-1"],
                "orphan_custody_consumable": [],
                "orphan_custody_damage": ["an earlier copy couldn't be read"]}]),
    );
    let host = ScriptedHost::new();
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "alive-lane");
    assert_eq!(row["resumed"], true, "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    let damage = row["orphan_custody_damage"].as_array().unwrap();
    assert_eq!(
        damage.len(),
        2,
        "the resumed row dropped a reading's damage: {report}"
    );
    assert_eq!(damage[0], "an earlier copy couldn't be read", "{report}");
    let warnings = row["warnings"].to_string();
    assert_eq!(warnings.matches("may stand unnamed").count(), 1, "{report}");
    assert!(
        warnings.contains("an earlier copy couldn't be read") && warnings.contains("it isn't JSON"),
        "{report}"
    );

    // The other direction: a dead lane whose carry reads strictly
    // now doesn't keep warning about the copy its predecessor
    // couldn't use, and its prior prompts go with that judgement.
    let fixture = Fixture::new();
    let dead = dead_named(&fixture, "dead-lane");
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "dead-lane", &dead.token, &["old-7"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "dead-lane", "action": "excluded",
                "orphan_custody_unrestored": ["old-2"],
                "orphan_custody_damage": ["an earlier copy couldn't be read"]}]),
    );
    let host = ScriptedHost::new();
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "dead-lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-7"]),
        "{report}"
    );
    assert!(
        row.get("orphan_custody_damage").is_none(),
        "a judged revive kept superseded damage: {report}"
    );
    assert!(
        !row["warnings"].to_string().contains("may stand unnamed"),
        "{report}"
    );
}

/// The displayed union beside the subset a finished revive judged.
/// Keeping the pair in one assertion is the point: either field on
/// its own passes in exactly the states the subset exists to catch.
fn assert_custody(row: &Value, displayed: Value, consumable: Value, context: &Value) {
    assert_eq!(
        row["orphan_custody_unrestored"], displayed,
        "the row named the wrong union: {context}"
    );
    assert_eq!(
        row["orphan_custody_consumable"], consumable,
        "the row made the wrong subset consumable: {context}"
    );
}

#[test]
fn a_kill_during_a_resumed_transfer_keeps_the_consumable_subset_apart() {
    // #3437 review, the second interruption. The first attempt
    // judged `old-1`, a settle added `old-9` between attempts, and
    // the resumed row correctly names both — but the row used to
    // hold nothing that said which half its sidecar could spend, so
    // a kill during the transfer left the third attempt one
    // undifferentiated union to consume. Both seats meet the
    // transfer, so both run here.
    for coordinator in [false, true] {
        let fixture = Fixture::new();
        let boxed = live_slotted_lane(&fixture, "boxed", "boxed-slot");
        let harness = fixture
            .manager()
            .live_harness_pid("boxed")
            .expect("the pane's harness is live");
        let registry = fixture.root.join("registry");
        let carry = super::unrestored_carry(&registry, "boxed", &boxed.token, &["old-1", "old-9"]);
        let prior = json!({"name": "boxed", "action": "revived", "pane_id": boxed.pane_id,
                           "orphan_custody_unrestored": ["old-1"],
                           "orphan_custody_consumable": ["old-1"],
                           "orphan_custody_generation":
                               crate::subagents::token_marker(&boxed.token)});
        if coordinator {
            prior_partial_report(&fixture, prior, json!([]));
        } else {
            prior_partial_report(&fixture, Value::Null, json!([prior]));
        }
        let restore_config = config(&fixture, coordinator.then_some("boxed"));
        // The hold check, the bind check, the transfer and the hold
        // release all read the mount or the slot row, on each host.
        let script = |host: &ScriptedHost| {
            let root = fixture.root.display().to_string();
            host.answer(
                "image status",
                0,
                &format!("work/boxed-slot at {root} (ready)\n"),
                "",
            );
            for _ in 0..6 {
                host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
            }
            for _ in 0..3 {
                script_slot_transfer_owned_by(host, "boxed-slot", "boxed", Some(harness));
            }
        };
        let host = KillOnTransferHost {
            inner: ScriptedHost::new(),
            killed: Cell::new(false),
        };
        script(&host.inner);
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            restore(
                &fixture.client,
                &registry,
                &host,
                &restore_config,
                &options(Some("/opt/wrkslots")),
            )
        }));
        assert!(
            crashed.is_err(),
            "coordinator={coordinator}: the kill didn't land"
        );
        let progress =
            crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
                .expect("progress stood on disk when the transfer died");
        assert_eq!(progress["in_progress"], true, "{progress}");
        let row = if coordinator {
            &progress["coordinator"]
        } else {
            agent_row(&progress, "boxed")
        };
        assert_eq!(
            row["resumed"], true,
            "coordinator={coordinator}: {progress}"
        );
        assert_custody(row, json!(["old-1", "old-9"]), json!(["old-1"]), &progress);
        assert!(
            row.get("slot_owner").is_none(),
            "the progress row claims a transfer that never answered: {progress}"
        );
        assert_eq!(carry_ids(&carry), json!(["old-1", "old-9"]));

        // The third attempt reads only that progress row, which is
        // why the subset had to be in it.
        let host = ScriptedHost::new();
        script(&host);
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &restore_config,
            &options(Some("/opt/wrkslots")),
        )
        .unwrap();
        let row = if coordinator {
            &report["coordinator"]
        } else {
            agent_row(&report, "boxed")
        };
        assert_eq!(
            row["action"], "revived",
            "coordinator={coordinator}: {report}"
        );
        assert_eq!(row["resumed"], true, "{report}");
        assert_eq!(row["slot_owner"]["action"], "transferred", "{report}");
        assert_custody(row, json!(["old-1", "old-9"]), json!(["old-1"]), &report);
        assert_eq!(report["complete"], true, "{report}");
        assert_eq!(
            carry_ids(&carry),
            json!(["old-9"]),
            "coordinator={coordinator}: the third attempt spent a prompt nobody judged"
        );
        assert_eq!(fixture.manager().load("boxed").unwrap().token, boxed.token);
    }
}

#[test]
fn an_incomplete_final_report_carries_each_consumable_subset_to_completion() {
    // An unregistered coordinator keeps the boot incomplete while
    // the agents still resume, which gives a deterministic final
    // document without a panic (#3437 review). The clean row is the
    // sharpest case — standing custody enters the report while `[]`
    // stays `[]`. The legacy rows spend nothing in either shape,
    // since no marker says which generation judged them, and the
    // replacement lane is the one that used to lose prompts: its
    // alive proof answers under a new token, and the sidecar was
    // minted under whatever token the proof happened to find.
    let fixture = Fixture::new();
    let clean = alive_named_lane(&fixture, "clean-lane");
    let legacy = alive_named_lane(&fixture, "legacy-lane");
    let resumed = alive_named_lane(&fixture, "resumed-lane");
    let replacement = alive_named_lane(&fixture, "replacement-lane");
    let registry = fixture.root.join("registry");
    let clean_carry = super::unrestored_carry(&registry, "clean-lane", &clean.token, &["old-6"]);
    let legacy_carry =
        super::unrestored_carry(&registry, "legacy-lane", &legacy.token, &["old-2", "old-8"]);
    let resumed_carry = super::unrestored_carry(
        &registry,
        "resumed-lane",
        &resumed.token,
        &["old-1", "old-9"],
    );
    let replacement_carry = super::unrestored_carry(
        &registry,
        "replacement-lane",
        &replacement.token,
        &["new-1"],
    );
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([
            {"name": "clean-lane", "action": "revived", "pane_id": clean.pane_id,
             "orphan_custody_consumable": [],
             "orphan_custody_generation": crate::subagents::token_marker(&clean.token)},
            {"name": "legacy-lane", "action": "revived", "pane_id": legacy.pane_id,
             "orphan_custody_unrestored": ["old-2"]},
            {"name": "resumed-lane", "action": "revived", "pane_id": resumed.pane_id,
             "resumed": true, "orphan_custody_unrestored": ["old-1", "old-9"]},
            {"name": "replacement-lane", "action": "revived", "pane_id": replacement.pane_id,
             "orphan_custody_unrestored": ["old-5"],
             "orphan_custody_consumable": ["old-5"],
             "orphan_custody_damage": ["the old generation's copy couldn't be read"],
             "orphan_custody_generation":
                 crate::subagents::token_marker("the-generation-that-died")},
        ]),
    );
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, Some("ghost"));
    let incomplete = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(incomplete["complete"], false, "{incomplete}");
    assert_eq!(incomplete["in_progress"], false, "{incomplete}");
    assert_eq!(
        incomplete["coordinator"]["action"], "refused",
        "{incomplete}"
    );
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(recorded["complete"], false, "{recorded}");
    // Consumption waits for a complete report, so nothing has
    // moved yet.
    assert_eq!(carry_ids(&clean_carry), json!(["old-6"]));
    assert_eq!(carry_ids(&legacy_carry), json!(["old-2", "old-8"]));
    assert_eq!(carry_ids(&resumed_carry), json!(["old-1", "old-9"]));
    assert_eq!(carry_ids(&replacement_carry), json!(["new-1"]));

    // The configuration stops naming a coordinator nobody
    // registered, and the same epoch can finally complete.
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    for document in [&recorded, &report] {
        for (name, displayed, consumable) in [
            ("clean-lane", json!(["old-6"]), json!([])),
            // A legacy row's display stays by name, since nothing
            // proves it belongs to another generation.
            ("legacy-lane", json!(["old-2", "old-8"]), json!([])),
            ("resumed-lane", json!(["old-1", "old-9"]), json!([])),
            // A marker that provably differs drops the old display
            // with the subset, so only what this generation holds
            // stands in the row.
            ("replacement-lane", json!(["new-1"]), json!([])),
        ] {
            let row = agent_row(document, name);
            assert_eq!(row["resumed"], true, "{name}: {document}");
            assert_custody(row, displayed, consumable, document);
        }
        let row = agent_row(document, "replacement-lane");
        assert!(
            row.get("orphan_custody_damage").is_none() && !row.to_string().contains("old-5"),
            "the replacement inherited the old generation's custody: {document}"
        );
        assert_eq!(
            row["orphan_custody_generation"],
            json!(crate::subagents::token_marker(&replacement.token)),
            "{document}"
        );
    }
    assert_eq!(
        carry_ids(&clean_carry),
        json!(["old-6"]),
        "a standing reading minted a consumable set for a clean row"
    );
    // A double report, not a guess: the legacy carries stand whole.
    assert_eq!(carry_ids(&legacy_carry), json!(["old-2", "old-8"]));
    assert_eq!(
        carry_ids(&resumed_carry),
        json!(["old-1", "old-9"]),
        "an ambiguous legacy union was spent on a guess"
    );
    assert_eq!(
        carry_ids(&replacement_carry),
        json!(["new-1"]),
        "a replacement spent its predecessor's prompts"
    );
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert_eq!(carry_ids(&legacy_carry), json!(["old-2", "old-8"]));
}

#[test]
fn a_removed_lane_and_a_deconfigured_coordinator_keep_their_custody_apart() {
    // #3437 review. Seeding didn't filter by the current registry
    // or configuration, so a removed lane kept reappearing in every
    // incomplete final, a deconfigured ghost coordinator became an
    // agent row whose re-summary polluted the refusals and the
    // fresh starts, and the first complete report then dropped
    // both lanes' custody without naming it anywhere. The rows are
    // gone now and `removed_lane_custody` names each lane once,
    // across the attempt that couldn't complete and the replay.
    let fixture = Fixture::new();
    let alive = alive_named_lane(&fixture, "alive-lane");
    let registry = fixture.root.join("registry");
    prior_partial_report(
        &fixture,
        json!({"name": "ghost-lead", "action": "revived-fresh", "resumed": true,
               "warning": "ghost-lead was started FRESH",
               "orphan_custody_unrestored": ["old-6"],
               "orphan_custody_consumable": ["old-6"],
               "orphan_custody_generation":
                   crate::subagents::token_marker("the-generation-that-died")}),
        json!([
            {"name": "alive-lane", "action": "revived", "pane_id": alive.pane_id,
             "orphan_custody_consumable": [],
             "orphan_custody_generation": crate::subagents::token_marker(&alive.token)},
            {"name": "removed-lane", "action": "refused", "reason": "it refused then",
             "orphan_custody_unrestored": ["old-2"],
             "orphan_custody_damage": ["a copy couldn't be read"]},
            {"name": "quiet-lane", "action": "refused", "reason": "nothing to keep"},
        ]),
    );
    let host = ScriptedHost::new();
    // An unregistered coordinator keeps this attempt incomplete,
    // which is where the seeding and the re-summary meet. That
    // coordinator is configured, so it keeps a row of its own.
    let incomplete = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("missing-lead")),
        &options(None),
    )
    .unwrap();
    assert_eq!(incomplete["complete"], false, "{incomplete}");
    assert_eq!(
        incomplete["coordinator"]["name"], "missing-lead",
        "{incomplete}"
    );
    assert_eq!(
        incomplete["agents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["name"].as_str())
            .collect::<Vec<_>>(),
        vec!["alive-lane"],
        "a gone lane seeded as an agent: {incomplete}"
    );
    assert_eq!(incomplete["fresh_starts"], json!([]), "{incomplete}");
    assert_eq!(
        incomplete["resumed_lanes"],
        json!(["alive-lane"]),
        "{incomplete}"
    );
    assert_eq!(incomplete["refused_lanes"], json!([]), "{incomplete}");
    let removed = incomplete["removed_lane_custody"].clone();
    assert_eq!(
        removed
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>(),
        vec!["ghost-lead", "removed-lane"],
        "{incomplete}"
    );
    assert_eq!(removed[0]["orphan_custody_unrestored"], json!(["old-6"]));
    assert!(
        removed[0].get("orphan_custody_consumable").is_none()
            && removed[0].get("orphan_custody_generation").is_none(),
        "a removed entry looked spendable: {incomplete}"
    );
    assert_eq!(removed[1]["orphan_custody_unrestored"], json!(["old-2"]));
    assert_eq!(
        removed[1]["orphan_custody_damage"],
        json!(["a copy couldn't be read"])
    );
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(recorded["agents"], incomplete["agents"], "{recorded}");
    assert_eq!(recorded["removed_lane_custody"], removed, "{recorded}");

    // Nobody coordinates now. The epoch completes, the ghost
    // doesn't become an agent, and the custody the incomplete
    // attempt recorded is still named — its rows aren't there to
    // be read again, so the entries themselves have to carry it.
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    assert!(report["coordinator"].is_null(), "{report}");
    assert_eq!(
        report["agents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["name"].as_str())
            .collect::<Vec<_>>(),
        vec!["alive-lane"],
        "{report}"
    );
    assert_eq!(report["refused"], 0, "{report}");
    assert_eq!(report["fresh_starts"], json!([]), "{report}");
    assert_eq!(
        report["removed_lane_custody"], removed,
        "the complete report dropped a gone lane's custody: {report}"
    );
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["removed_lane_custody"], removed, "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
}

#[test]
fn removed_custody_survives_a_second_manager_restart_and_a_forced_run() {
    // #3437 review: rows resume only from an incomplete report
    // of this exact epoch, but a removed entry is display-only,
    // so the same filter erased it twice over. A second
    // user-manager restart before completion lost it when the
    // new epoch's first progress write replaced the boot-keyed
    // file, and a forced run after completion lost it too —
    // which is every restore the driver launches, since the
    // driver always forces. A dry run still seeds nothing.
    let fixture = Fixture::new();
    let alive = alive_named_lane(&fixture, "alive-lane");
    let registry = fixture.root.join("registry");
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([
            {"name": "alive-lane", "action": "revived", "pane_id": alive.pane_id,
             "orphan_custody_consumable": [],
             "orphan_custody_generation": crate::subagents::token_marker(&alive.token)},
            {"name": "removed-lane", "action": "refused", "reason": "it refused then",
             "orphan_custody_unrestored": ["old-2"],
             "orphan_custody_damage": ["a copy couldn't be read"]},
        ]),
    );
    let host = ScriptedHost::new();
    let incomplete = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("missing-lead")),
        &options(None),
    )
    .unwrap();
    assert_eq!(incomplete["complete"], false, "{incomplete}");
    let removed = incomplete["removed_lane_custody"].clone();
    assert_eq!(removed[0]["name"], "removed-lane", "{incomplete}");

    // The manager restarts again before anything completes. No
    // row resumes across that epoch — the alive lane is decided
    // afresh — while the entry rides into the new epoch's report.
    host.restart_manager("invocation:manager-b");
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["manager_restart_detected"], true, "{report}");
    assert_eq!(
        agent_row(&report, "alive-lane")["action"],
        "skipped",
        "a row resumed across epochs: {report}"
    );
    assert_eq!(
        report["removed_lane_custody"], removed,
        "a second manager restart erased the entry: {report}"
    );

    // A dry run resumes nobody and writes nothing, so it names
    // no entry either; the recorded report keeps it whole.
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &crate::restore::RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    assert!(
        dry.get("removed_lane_custody").is_none(),
        "a dry run seeded custody: {dry}"
    );
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(recorded["removed_lane_custody"], removed, "{recorded}");

    // The driver's ordinary path: forced, after completion, with
    // the recorded rows strictly out of reach.
    let forced = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &crate::restore::RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(forced["complete"], true, "{forced}");
    assert_ne!(forced["action"], "already-restored", "{forced}");
    assert_eq!(
        agent_row(&forced, "alive-lane")["action"],
        "skipped",
        "a completed row resumed under force: {forced}"
    );
    assert_eq!(
        forced["removed_lane_custody"], removed,
        "a forced run erased the entry: {forced}"
    );
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["removed_lane_custody"], removed, "{again}");
}

#[test]
fn a_lane_removed_after_completion_keeps_its_rows_custody() {
    // #3437 review: the wider source carried entries alone, so a
    // lane still sitting in a completed row vanished when it was
    // removed before the forced run every driver restore is, and
    // a lane returning behind a damaged carry lost the same ids.
    // The display map answers for both, while no completed row
    // resumes and nothing here spends a carry.
    let fixture = Fixture::new();
    let removed = alive_named_lane(&fixture, "removed-lane");
    let damaged = alive_named_lane(&fixture, "damaged-lane");
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "removed-lane", &removed.token, &["old-2"]);
    let damaged_carry =
        super::unrestored_carry(&registry, "damaged-lane", &damaged.token, &["old-3"]);
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let complete = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(complete["complete"], true, "{complete}");
    assert_eq!(
        agent_row(&complete, "removed-lane")["orphan_custody_unrestored"],
        json!(["old-2"]),
        "{complete}"
    );
    assert!(complete.get("removed_lane_custody").is_none(), "{complete}");

    // Nobody converts the row to an entry in between: the record
    // goes, the other carry breaks, and the next run is forced.
    fs::rename(
        registry.join("agents/removed-lane"),
        fixture.root.join("removed-lane-aside"),
    )
    .unwrap();
    fs::write(&damaged_carry, "{ not json\n").unwrap();
    let forced = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(forced["complete"], true, "{forced}");
    let entries = forced["removed_lane_custody"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{forced}");
    assert_eq!(entries[0]["name"], "removed-lane");
    assert_eq!(entries[0]["orphan_custody_unrestored"], json!(["old-2"]));
    assert!(
        entries[0].get("orphan_custody_consumable").is_none(),
        "{forced}"
    );
    let row = agent_row(&forced, "damaged-lane");
    assert_eq!(row["action"], "skipped", "{forced}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-3"]),
        "a damaged carry erased the completed row's ids: {forced}"
    );
    assert!(
        row["warnings"].to_string().contains("may stand unnamed"),
        "{forced}"
    );
    assert_eq!(fs::read(&damaged_carry).unwrap(), b"{ not json\n");
}

#[test]
fn a_gated_forced_run_keeps_a_live_lanes_custody_until_its_row_lands() {
    // #3437 review, the blocking shape. Only non-current lanes went
    // into `removed_lane_custody` and progress seeded just the
    // strict rows, so a forced run read a completed report's
    // `old-2` into the display map and overwrote the file without
    // it at the first progress write. A certificate failure then
    // left nothing behind, exactly where the carry had since
    // broken and the wider source was supposed to help.
    let fixture = Fixture::new();
    let lane = alive_named_lane(&fixture, "damaged-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "damaged-lane", &lane.token, &["old-2"]);
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let complete = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(complete["complete"], true, "{complete}");
    assert_eq!(
        agent_row(&complete, "damaged-lane")["orphan_custody_unrestored"],
        json!(["old-2"]),
        "{complete}"
    );
    fs::write(&carry, "{ not json\n").unwrap();

    // The driver's ordinary forced run, gated before any lane rows.
    let gated_config = RestoreConfig {
        certificate_file: Some(fixture.root.join("missing-cert.pem")),
        certificate_wait_seconds: Some(0),
        ..config(&fixture, None)
    };
    let gated = restore(
        &fixture.client,
        &registry,
        &host,
        &gated_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(gated["complete"], false, "{gated}");
    assert_eq!(gated["certificate"]["present"], false, "{gated}");
    assert!(
        gated["agents"]
            .as_array()
            .is_none_or(|rows| rows.is_empty()),
        "a synthetic row stood in for the lane: {gated}"
    );
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    for document in [&gated, &recorded] {
        let entries = document["unjudged_lane_custody"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{document}");
        assert_eq!(entries[0]["name"], "damaged-lane");
        assert_eq!(
            entries[0]["orphan_custody_unrestored"],
            json!(["old-2"]),
            "the gated run erased the only record of old-2: {document}"
        );
        assert!(
            entries[0].get("orphan_custody_consumable").is_none(),
            "seeded custody looked spendable: {document}"
        );
        assert!(
            document.get("removed_lane_custody").is_none(),
            "a current lane became a removed entry: {document}"
        );
    }
    assert_eq!(fs::read(&carry).unwrap(), b"{ not json\n");

    // The attempt that finally rows the lane answers for the
    // custody itself: the row names old-2 beside the damage, the
    // seeded entry goes with it, and completion spends nothing no
    // revive judged.
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "damaged-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-2"]),
        "the judged row lost what the gated run seeded: {report}"
    );
    assert!(
        row["warnings"].to_string().contains("may stand unnamed"),
        "{report}"
    );
    assert!(
        report.get("unjudged_lane_custody").is_none(),
        "a complete report kept a seeded entry: {report}"
    );
    assert_eq!(fs::read(&carry).unwrap(), b"{ not json\n");
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
}

#[test]
fn a_second_epoch_keeps_unjudged_custody_from_its_first_progress_write() {
    // #3437 review: no row resumes across a user-manager restart,
    // so the new epoch's first progress write is where a live
    // lane's custody used to go — before the slot and certificate
    // waits, with a kill in either leaving nothing. Herdr staying
    // down keeps the pane lane unrowed through the final report
    // too, and the retry rows it from the seeded entry.
    let fixture = Fixture::new();
    let lane = alive_named_lane(&fixture, "damaged-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "damaged-lane", &lane.token, &["old-2"]);
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let complete = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(complete["complete"], true, "{complete}");
    fs::write(&carry, "{ not json\n").unwrap();
    host.restart_manager("invocation:manager-b");

    // The progress document as it stood when the Herdr wait began,
    // captured through the fake's first pane query of this run.
    let progress = Arc::new(Mutex::new(None));
    let stash = progress.clone();
    let path = fixture.root.join("reports").join(format!("{BOOT}.json"));
    *fixture.client.on_panes.lock().unwrap() = Some(Box::new(move || {
        let mut stash = stash.lock().unwrap();
        if stash.is_none() {
            *stash = crate::restore::read_report(&path);
        }
    }));
    let mut down_config = config(&fixture, None);
    down_config.herdr_wait_seconds = 0;
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let down = restore(
        &fixture.client,
        &registry,
        &host,
        &down_config,
        &options(None),
    )
    .unwrap();
    *fixture.client.on_panes.lock().unwrap() = None;
    let progress = progress
        .lock()
        .unwrap()
        .clone()
        .expect("progress stood on disk during the Herdr wait");
    assert_eq!(progress["in_progress"], true, "{progress}");
    assert_eq!(
        progress["epoch"]["user_manager"], "invocation:manager-b",
        "{progress}"
    );
    assert_eq!(
        progress["unjudged_lane_custody"][0]["orphan_custody_unrestored"],
        json!(["old-2"]),
        "the second epoch's first progress write erased old-2: {progress}"
    );
    assert_eq!(down["complete"], false, "{down}");
    assert_eq!(down["herdr"]["ready"], false, "{down}");
    assert_eq!(
        down["agents"].as_array().map(|rows| rows.len()),
        Some(0),
        "the pane lane stays unrowed: {down}"
    );
    assert_eq!(
        down["unjudged_lane_custody"][0]["name"], "damaged-lane",
        "{down}"
    );
    assert_eq!(
        down["unjudged_lane_custody"][0]["orphan_custody_unrestored"],
        json!(["old-2"]),
        "Herdr staying down erased old-2: {down}"
    );
    assert!(
        down["unjudged_lane_custody"][0]
            .get("orphan_custody_consumable")
            .is_none(),
        "{down}"
    );

    fixture.client.fail_panes.store(false, Ordering::Relaxed);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "damaged-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-2"]),
        "{report}"
    );
    assert!(
        report.get("unjudged_lane_custody").is_none(),
        "a complete report kept a seeded entry: {report}"
    );
    assert_eq!(fs::read(&carry).unwrap(), b"{ not json\n");
}

#[test]
fn a_shared_explicit_report_directory_cant_resume_another_teams_lane() {
    // #3437 review, the real path: the strict rows bypassed the
    // registry filter the display reader took, so an explicit
    // report_dir two registries share could carry a lane forward
    // from the other team's revived row and spend its carry on
    // that row's consumable subset. Foreign, anonymous and
    // misfiled reports all leave the lane to be decided afresh.
    for shape in ["foreign", "anonymous", "misfiled"] {
        let fixture = Fixture::new();
        let lane = alive_named_lane(&fixture, "lane-a");
        let registry = fixture.root.join("registry");
        let carry = super::unrestored_carry(&registry, "lane-a", &lane.token, &["old-6"]);
        let reports = fixture.root.join("reports");
        fs::create_dir_all(&reports).unwrap();
        let mut document = json!({
            "schema": "agentctl-restore-report/v1",
            "boot_id": if shape == "misfiled" { "boot-b" } else { BOOT },
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "complete": false, "in_progress": true, "coordinator": null,
            "agents": [{"name": "lane-a", "action": "revived", "pane_id": lane.pane_id,
                        "orphan_custody_unrestored": ["old-6"],
                        "orphan_custody_consumable": ["old-6"],
                        "orphan_custody_generation":
                            crate::subagents::token_marker(&lane.token)}],
            "removed_lane_custody": [
                {"name": "theirs", "orphan_custody_unrestored": ["old-9"]},
            ],
        });
        if shape != "anonymous" {
            document["registry_id"] = json!(crate::restore::team_key(&fixture.root.join(
                if shape == "foreign" {
                    "other"
                } else {
                    "registry"
                }
            )));
        }
        fs::write(reports.join(format!("{BOOT}.json")), document.to_string()).unwrap();
        let host = ScriptedHost::new();
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config(&fixture, None),
            &options(None),
        )
        .unwrap();
        assert_eq!(report["complete"], true, "{shape}: {report}");
        let row = agent_row(&report, "lane-a");
        assert_eq!(
            row["action"], "skipped",
            "{shape}: another team's row resumed the lane: {report}"
        );
        assert!(row.get("resumed").is_none(), "{shape}: {report}");
        assert_eq!(
            carry_ids(&carry),
            json!(["old-6"]),
            "{shape}: completion spent a carry on an unproved row"
        );
        assert!(
            !report.to_string().contains("old-9") && !report.to_string().contains("theirs"),
            "{shape}: another team's custody rode along: {report}"
        );
    }
}

#[test]
fn a_returning_lane_keeps_its_removed_custody_beside_its_new_row() {
    // #3437 review: the attempt that found a lane gone dropped
    // its row, so the next attempt has only the removed entry —
    // and dropping that entry because the name is back lost the
    // prompts in exactly the shapes no new row can spend for. A
    // headless wrapper judges no carry, a damaged carry
    // contributes damage without ids, and a replacement holding
    // the name points at its own token's carry. Each entry stands
    // beside the new row through completion and replay, and
    // consumption spends only what a judged revive reported.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([
            {"name": "damaged-lane", "action": "refused",
             "orphan_custody_unrestored": ["old-2"]},
            {"name": "headless-lane", "action": "revived", "headless": true,
             "orphan_custody_unrestored": ["old-1"]},
            {"name": "replacement-lane", "action": "revived",
             "orphan_custody_unrestored": ["old-5"],
             "orphan_custody_consumable": ["old-5"],
             "orphan_custody_generation":
                 crate::subagents::token_marker("the-generation-that-died")},
        ]),
    );
    let host = ScriptedHost::new();
    // Nobody is registered and the coordinator is missing, so
    // this attempt removes every row and still can't complete.
    let incomplete = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("missing-lead")),
        &options(None),
    )
    .unwrap();
    assert_eq!(incomplete["complete"], false, "{incomplete}");
    let removed = incomplete["removed_lane_custody"].clone();
    assert_eq!(
        removed
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (
                entry["name"].clone(),
                entry["orphan_custody_unrestored"].clone()
            ))
            .collect::<Vec<_>>(),
        vec![
            (json!("damaged-lane"), json!(["old-2"])),
            (json!("headless-lane"), json!(["old-1"])),
            (json!("replacement-lane"), json!(["old-5"])),
        ],
        "{incomplete}"
    );

    // Every name comes back in a shape that can't spend the old
    // prompts itself. The replacement's own carry is sound, so
    // its judged revive spends that set and only that set.
    let replacement = dead_named(&fixture, "replacement-lane");
    let damaged = alive_named_lane(&fixture, "damaged-lane");
    slotless_headless_lane(&fixture, "headless-lane");
    let headless = fixture.manager().load("headless-lane").unwrap();
    super::unrestored_carry(
        &registry,
        "replacement-lane",
        &replacement.token,
        &["new-1"],
    );
    let damaged_carry =
        super::unrestored_carry(&registry, "damaged-lane", &damaged.token, &["old-2"]);
    fs::write(&damaged_carry, "{ not json\n").unwrap();
    let headless_carry =
        super::unrestored_carry(&registry, "headless-lane", &headless.token, &["old-1"]);
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(
        report["removed_lane_custody"], removed,
        "a returning lane dropped its removed entry: {report}"
    );
    let row = agent_row(&report, "headless-lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(row["headless"], true, "{report}");
    // The standing reader names a lone headless carry now, as the
    // headless revive does, so the row answers for this set itself;
    // the removed entry above is still the copy nothing can spend,
    // and the row's consumable subset stays empty either way.
    assert_custody(row, json!(["old-1"]), json!([]), &report);
    assert_eq!(launches.calls(), ["headless-lane"]);
    let row = agent_row(&report, "damaged-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert!(
        row.get("orphan_custody_unrestored").is_none(),
        "a damaged carry invented ids: {report}"
    );
    assert!(
        row["warnings"].to_string().contains("may stand unnamed"),
        "the damaged carry read as a clean queue: {report}"
    );
    let row = agent_row(&report, "replacement-lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_custody(row, json!(["new-1"]), json!(["new-1"]), &report);
    published_carry_gone(&fixture, "replacement-lane", &report);
    assert_eq!(
        fs::read(&damaged_carry).unwrap(),
        b"{ not json\n",
        "completion spent a damaged carry"
    );
    assert_eq!(
        carry_ids(&headless_carry),
        json!(["old-1"]),
        "completion spent prompts no revive judged"
    );

    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["removed_lane_custody"], removed, "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
}

#[test]
fn a_headless_unjudged_success_names_its_prior_ids_and_spends_nothing() {
    // The wrapper captures no carry, so its result names no custody
    // however much the killed attempt held (#3437 review). The
    // prior row's consumable prompt doesn't survive as consumable
    // either, because this run's revive judged nothing; without the
    // explicit `[]`, the completing run would resume the row and
    // spend the carry on the strength of a wrapper launch.
    let fixture = Fixture::new();
    slotless_headless_lane(&fixture, "headless-lane");
    let old = fixture.manager().load("headless-lane").unwrap();
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "headless-lane", &old.token, &["old-1"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "headless-lane", "action": "revived",
                "orphan_custody_unrestored": ["old-1"],
                "orphan_custody_consumable": ["old-1"],
                "orphan_custody_generation": crate::subagents::token_marker(&old.token)}]),
    );
    let host = ScriptedHost::new();
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let restore_config = config(&fixture, Some("ghost"));
    let incomplete = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(incomplete["complete"], false, "{incomplete}");
    let row = agent_row(&incomplete, "headless-lane");
    assert_eq!(row["action"], "revived", "{incomplete}");
    assert_eq!(row["headless"], true, "{incomplete}");
    assert!(
        row.get("resumed").is_none(),
        "a dead wrapper resumed: {incomplete}"
    );
    assert_custody(row, json!(["old-1"]), json!([]), &incomplete);
    let warnings = row["warnings"].to_string();
    assert!(
        warnings.contains("except old-1") && warnings.matches("except ").count() == 1,
        "the unjudged row carried contradictory custody notes: {incomplete}"
    );
    assert_eq!(launches.calls(), ["headless-lane"]);
    assert_eq!(carry_ids(&carry), json!(["old-1"]));

    // The fake wrapper's socket keeps answering, so the completing
    // run re-proves the lane alive instead of launching it again.
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "headless-lane");
    assert_eq!(row["resumed"], true, "{report}");
    assert_custody(row, json!(["old-1"]), json!([]), &report);
    assert_eq!(
        launches.calls(),
        ["headless-lane"],
        "the completing run relaunched a wrapper that was answering"
    );
    assert_eq!(
        carry_ids(&carry),
        json!(["old-1"]),
        "a resume spent prompts the wrapper never judged"
    );
    assert_eq!(
        fixture.manager().load("headless-lane").unwrap().token,
        old.token
    );
}

#[test]
fn a_judged_blocked_plan_supersedes_the_prior_row_and_a_skip_doesnt() {
    // #3437 review: the no-revive fallback always passed prior plus
    // planned, so a strict reading that had already cleared the
    // killed attempt's ids quoted them again beside its own answer.
    // Absence is the case that proves the judgement is real, since
    // a consumed carry and a deleted one look the same on disk. The
    // stopped lane's skip judged nothing, so its prior prompt rides
    // beside a standing one the skip plan never named. A pinned
    // desired set matters here, because registry derivation would
    // short-circuit the stopped lane before its plan.
    let fixture = Fixture::new();
    let blocked = |name: &str| {
        let mut record = dead_named(&fixture, name);
        record.harness_identity = None;
        record.anchor_rule = None;
        record.custom_process_identity = None;
        fixture.manager().save(&record).unwrap();
        record
    };
    let sound = blocked("blocked-sound");
    let absent = blocked("blocked-absent");
    let mut stopped = dead_named(&fixture, "stopped-lane");
    stopped.lifecycle = "stopped".to_owned();
    fixture.manager().save(&stopped).unwrap();
    let registry = fixture.root.join("registry");
    let sound_carry = super::unrestored_carry(&registry, "blocked-sound", &sound.token, &["old-6"]);
    let stopped_carry =
        super::unrestored_carry(&registry, "stopped-lane", &stopped.token, &["old-9"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([
            {"name": "blocked-sound", "action": "revived", "pane_id": sound.pane_id,
             "orphan_custody_unrestored": ["old-2"]},
            {"name": "blocked-absent", "action": "revived", "pane_id": absent.pane_id,
             "orphan_custody_unrestored": ["old-3"]},
            {"name": "stopped-lane", "action": "revived", "pane_id": stopped.pane_id,
             "orphan_custody_unrestored": ["old-4"]},
        ]),
    );
    let host = ScriptedHost::new();
    let restore_config = RestoreConfig {
        agents: Some(vec![
            "blocked-sound".to_owned(),
            "blocked-absent".to_owned(),
            "stopped-lane".to_owned(),
        ]),
        ..config(&fixture, None)
    };

    // A dry run gets no prior rows by design, so it pins the same
    // judged sets without them rather than pretending it had any.
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(
        agent_row(&dry, "blocked-sound")["action"],
        "refused",
        "{dry}"
    );
    assert_eq!(
        agent_row(&dry, "blocked-sound")["orphan_custody_unrestored"],
        json!(["old-6"]),
        "{dry}"
    );
    assert!(
        agent_row(&dry, "blocked-absent")
            .get("orphan_custody_unrestored")
            .is_none(),
        "a strict absence named something: {dry}"
    );
    assert_eq!(
        agent_row(&dry, "stopped-lane")["action"],
        "skipped",
        "{dry}"
    );
    assert_eq!(
        agent_row(&dry, "stopped-lane")["orphan_custody_unrestored"],
        json!(["old-9"]),
        "a dry skip quoted a prior row it doesn't get: {dry}"
    );
    assert_eq!(carry_ids(&sound_carry), json!(["old-6"]));
    assert_eq!(carry_ids(&stopped_carry), json!(["old-9"]));

    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "blocked-sound");
    assert_eq!(row["action"], "refused", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-6"]),
        "the judged plan's cleared prompt came back: {report}"
    );
    assert!(!row.to_string().contains("old-2"), "{report}");
    let row = agent_row(&report, "blocked-absent");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row.get("orphan_custody_unrestored").is_none() && !row.to_string().contains("old-3"),
        "a strict empty reading read as no reading at all: {report}"
    );
    let row = agent_row(&report, "stopped-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-4", "old-9"]),
        "an unjudged skip dropped an earlier reading: {report}"
    );
    for name in ["blocked-sound", "blocked-absent", "stopped-lane"] {
        assert!(
            agent_row(&report, name)
                .get("orphan_custody_consumable")
                .is_none(),
            "a row no revive finished claimed a consumable subset: {report}"
        );
    }
    assert_eq!(carry_ids(&sound_carry), json!(["old-6"]));
    assert_eq!(carry_ids(&stopped_carry), json!(["old-9"]));
    assert_eq!(
        fixture.manager().load("blocked-sound").unwrap().token,
        sound.token
    );
    assert_eq!(
        fixture.manager().load("blocked-absent").unwrap().token,
        absent.token
    );
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
}

/// The new generation a standing revive journal names.
fn pending_journal_new_token(registry: &Path, old_token: &str) -> String {
    let doc: Value = serde_json::from_slice(
        &fs::read(registry.join(format!(".revives/{old_token}.json"))).unwrap(),
    )
    .unwrap();
    doc["new_token"].as_str().unwrap().to_owned()
}

#[test]
fn partial_and_absent_readings_after_the_plan_dont_erase_it() {
    // #3437 review: one sound copy beside a damaged one used to mark
    // the cell judged, and an absent copy did the same, so a
    // best-effort reading could replace a strict plan with a subset
    // or with nothing. Each leg puts the damage at a different
    // moment, because the plan, the real revive and the row each
    // read the carry for themselves.
    let only_alpha = |fixture: &Fixture| RestoreConfig {
        agents: Some(vec!["alpha".to_owned()]),
        ..config(fixture, None)
    };

    // Both copies sound at the plan, holding different prompts, and
    // the new one goes bad before the real revive's first capture.
    // The judged plan clears the prior prompt; the unjudged error
    // shouldn't resurrect it or lose the planned union.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let registry = fixture.root.join("registry");
    let new_token = pending_journal_new_token(&registry, &alpha.token);
    let new_carry = super::unrestored_carry(&registry, "alpha", &new_token, &["old-9"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "alpha", "action": "revived", "pane_id": alpha.pane_id,
                "orphan_custody_unrestored": ["old-2"]}]),
    );
    let damaged = new_carry.clone();
    super::super::revive::act_once("revive-before-first-capture", move || {
        fs::write(&damaged, "{ not json\n").unwrap();
    });
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &only_alpha(&fixture),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "alpha");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("unrestored replace queue custody carry"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "old-9"]),
        "a partial reading replaced the strict plan: {report}"
    );
    assert!(!row.to_string().contains("old-2"), "{report}");
    let warnings = row["warnings"].to_string();
    assert!(
        warnings.contains("except old-1, old-9") && warnings.matches("except ").count() == 1,
        "the subset's note stood beside the union's: {report}"
    );
    assert_eq!(
        warnings.matches("may stand unnamed").count(),
        1,
        "the same damage wasn't deduped across readings: {report}"
    );
    // The reason is the strict refusal itself, so it doesn't quote
    // that sentence again in a damage segment (#3437 review); the
    // structured damage above is what the next attempt reads.
    let reason = row["reason"].as_str().unwrap_or_default();
    assert_eq!(reason.matches("it isn't JSON").count(), 1, "{report}");
    assert!(!reason.contains("may stand unnamed"), "{report}");
    assert!(
        registry
            .join(format!(".revives/{}.json", alpha.token))
            .is_file()
            && new_carry.is_file(),
        "a refusal consumed the journal or the damaged copy"
    );
    assert_eq!(
        fixture.manager().read_record("alpha").unwrap().token,
        alpha.token
    );

    // The copy was already bad when the plan ran, so the plan blocks
    // on a subset it couldn't judge. That row keeps the prior prompt
    // first, which is the opposite composition from the leg above.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let registry = fixture.root.join("registry");
    let new_token = pending_journal_new_token(&registry, &alpha.token);
    let new_carry = super::unrestored_carry(&registry, "alpha", &new_token, &["old-9"]);
    fs::write(&new_carry, "{ not json\n").unwrap();
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "alpha", "action": "revived", "pane_id": alpha.pane_id,
                "orphan_custody_unrestored": ["old-2"]}]),
    );
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &only_alpha(&fixture),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "alpha");
    assert_eq!(row["action"], "refused", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-2", "old-1"]),
        "a blocked subset cleared the prior row: {report}"
    );
    let warnings = row["warnings"].to_string();
    assert!(
        warnings.matches("may stand unnamed").count() == 1 && !warnings.contains("old-9"),
        "{report}"
    );
    assert_eq!(
        fixture.manager().read_record("alpha").unwrap().token,
        alpha.token
    );

    // Absence before the locks proves nothing, unlike the strict
    // absence in the blocked matrix. Failing at `revive-before-locks`
    // is essential, since a revive that reached its locked reading
    // would judge the empty set honestly and launch clean.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "lane", "action": "revived", "pane_id": old.pane_id,
                "orphan_custody_unrestored": ["old-2"]}]),
    );
    let deleted = carry.clone();
    super::super::revive::act_once("revive-before-first-capture", move || {
        fs::remove_file(&deleted).unwrap();
    });
    super::super::revive::fail_once("revive-before-locks");
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("revive-before-locks"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "best-effort absence erased a strict plan: {report}"
    );
    assert!(!row.to_string().contains("old-2"), "{report}");
    assert!(!carry.exists());
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
}

#[test]
fn a_journal_union_doesnt_lose_the_winner_when_the_journal_goes() {
    // #3437 review: restore's one-token standing reader names every
    // copy a pending journal reaches, but the row could only stamp
    // the plan's token — usually the journal's old one. That marker
    // claimed more than the row had proved, so once the journal went
    // and the winner's carry broke, the next attempt read the marker
    // against the winner's token, dropped the prior row whole, and
    // lost ids an unmarked row would have kept by name. The union
    // here is the journal old copy's `old-1`, read first, beside a
    // third-token record's `winner-1`; neither row spends anything,
    // because no revive here judged the lane.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let registry = fixture.root.join("registry");
    let path = registry.join("agents/alpha/agent.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(&alpha.token, "replacement-generation")).unwrap();
    let winner_carry =
        super::unrestored_carry(&registry, "alpha", "replacement-generation", &["winner-1"]);
    let restore_config = RestoreConfig {
        agents: Some(vec!["alpha".to_owned()]),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "alpha");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("names neither of"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "winner-1"]),
        "the journal's union didn't name both generations, old copy first: {report}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "one token's marker claimed a union no one generation proved: {report}"
    );
    assert_eq!(
        row["orphan_custody_display_unbound"], true,
        "the row didn't carry the reason it took no marker: {report}"
    );
    assert!(
        row.get("orphan_custody_consumable").is_none(),
        "a refused row claimed a consumable subset: {report}"
    );
    assert_eq!(carry_ids(&winner_carry), json!(["winner-1"]));

    // The journal goes — somebody settles the replacement by hand —
    // and the winner's carry breaks before the next attempt, so the
    // prior row is the only place either prompt is still named. This
    // attempt meets a plain single-record shape, which is exactly
    // where a stale marker used to drop the row and where a fresh
    // one mustn't now be stamped over it.
    let journal = registry.join(format!(".revives/{}.json", alpha.token));
    fs::remove_file(&journal).unwrap();
    fs::write(&winner_carry, "{ not json\n").unwrap();
    let again = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    let row = agent_row(&again, "alpha");
    assert_eq!(row["action"], "refused", "{again}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("unrestored replace queue custody carry"),
        "{again}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "winner-1"]),
        "the damaged carry's attempt lost prompts only the prior row named: {again}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "the single standing token got stamped over the old union: {again}"
    );
    assert_eq!(row["orphan_custody_display_unbound"], true, "{again}");
    assert!(
        row.get("orphan_custody_consumable").is_none(),
        "a refusal past damage claimed a consumable subset: {again}"
    );
    assert!(
        winner_carry.is_file() && fs::read_to_string(&winner_carry).unwrap() == "{ not json\n",
        "the damaged carry didn't stand as it was found"
    );
    assert!(!journal.exists(), "restore brought the journal back");
    assert_eq!(
        fixture.manager().read_record("alpha").unwrap().token,
        "replacement-generation",
        "restore minted a generation past the damage"
    );
}

/// Name `former-generation` in `name`'s lineage, so a switch
/// journal under that token belongs to the lane by token rather
/// than by the name inside it (#3437 review).
fn former_token_in_lineage(fixture: &Fixture, name: &str) {
    former_token_named_in_lineage(fixture, name, "former-generation");
}

/// [`former_token_in_lineage`] under the caller's token, so two
/// lanes in one restore can each hold their own former journal.
fn former_token_named_in_lineage(fixture: &Fixture, name: &str, token: &str) {
    let mut record = fixture.manager().read_record(name).unwrap();
    record
        .extra
        .insert("former_tokens".to_owned(), json!([token]));
    fixture.manager().save(&record).unwrap();
}

/// A sound switch journal under `former-generation` holding `ids`,
/// written wherever the caller stands so a checkpoint can land one
/// after a plan (#3437 review). No marker names its session, so
/// the lineage is its only proof: the filename and the document's
/// starting token are both the former generation the record names
/// through [`former_token_in_lineage`], no queue custody stands
/// beside either token, and there's no replace target, which is
/// the whole of the loser judgement (#3437 loser retirement).
fn write_former_switch_journal(registry: &Path, name: &str, ids: &[&str]) -> PathBuf {
    write_switch_journal(registry, name, "former-generation", "former-session", ids)
}

/// [`write_former_switch_journal`] under the caller's token and
/// session, so the same sound `exited` document can stand as the
/// owed current generation beside the loser.
fn write_switch_journal(
    registry: &Path,
    name: &str,
    token: &str,
    session: &str,
    ids: &[&str],
) -> PathBuf {
    let journal = registry.join(format!(".restarts/{token}.json"));
    agent::create_private_directory(
        journal.parent().unwrap(),
        "test restart journals",
        false,
        false,
    )
    .unwrap();
    agent::atomic_json(
        &journal,
        &json!({
            "schema": "agentctl-restart/v1", "name": name,
            "token": token, "session": session,
            "phase": "exited",
            "discarded_queued_input": [], "stopped_background_items": [],
            "harness_switch": {"from": "codex", "from_session": "codex-session",
                "harness": "codex", "profile": "codex-fast", "session": session},
            "replace": Value::Null,
            "orphan_custody_unrestored": ids,
        }),
    )
    .unwrap();
    journal
}

/// The exact `retired_switch_journals` row for the former switch
/// journal at `token`, whose judged bytes are `bytes`. The digest
/// is the journal's identity beside its masked path, and the real
/// quarantine file carries it in its name, so the masked
/// destination hashes the token and digest together.
fn expected_retirement(
    registry: &Path,
    token: &str,
    bytes: &[u8],
    ids: &[&str],
    dry_run: bool,
) -> Value {
    let digest = format!("{:x}", Sha256::digest(bytes));
    json!({
        "journal": format!(
            "{}/{}.json",
            registry.join(".restarts").display(),
            crate::subagents::token_marker(token),
        ),
        "journal_sha256": digest,
        "quarantine": format!(
            "{}/{}.json",
            registry.join(".restarts/custody/retired").display(),
            crate::subagents::token_marker(&format!("{token}.{digest}")),
        ),
        "operation": "interrupted harness switch",
        "phase": "exited",
        "unrestored": ids,
        "dry_run": dry_run,
    })
}

/// Where the real run files that journal, digest included.
fn quarantine_at(registry: &Path, token: &str, bytes: &[u8]) -> PathBuf {
    registry.join(format!(
        ".restarts/custody/retired/{token}.{:x}.json",
        Sha256::digest(bytes)
    ))
}

/// One retirement as an earlier attempt saved it: masked paths,
/// the judged bytes' digest, and the prompts only it held. The
/// same journal marker under another digest is a second journal
/// that landed at that path, never the first one again.
fn saved_retirement(journal: &str, digest: char, ids: &[&str]) -> Value {
    json!({
        "journal": format!("/registry/.restarts/sha256:{journal}.json"),
        "journal_sha256": digest.to_string().repeat(64),
        "quarantine": format!(
            "/registry/.restarts/custody/retired/sha256:{}.json",
            digest.to_string().repeat(12)
        ),
        "operation": "interrupted harness switch",
        "phase": "exited",
        "unrestored": ids,
        "dry_run": false,
    })
}

/// [`saved_retirement`] as a real restore's internal dry plan
/// wrote it into the persisted report: the same shape, with the
/// dry flag saying no file ever moved.
fn saved_planned_retirement(journal: &str, digest: char, ids: &[&str]) -> Value {
    let mut row = saved_retirement(journal, digest, ids);
    row["dry_run"] = json!(true);
    row
}

/// An incomplete attempt of this boot and epoch at one candidate
/// report location, on the identity terms every reader takes.
fn prior_attempt_at(fixture: &Fixture, directory: &Path, document: Value) {
    let registry = fixture.root.join("registry");
    let mut document = document;
    document["schema"] = json!("agentctl-restore-report/v1");
    document["registry_id"] = json!(crate::restore::team_key(&registry));
    document["registry_path"] = json!(fs::canonicalize(&registry)
        .unwrap_or_else(|_| registry.clone())
        .display()
        .to_string());
    document["boot_id"] = json!(BOOT);
    document["epoch"] = json!({"boot_id": BOOT, "user_manager": "invocation:manager-a"});
    document["complete"] = json!(false);
    document["in_progress"] = json!(true);
    if document.get("coordinator").is_none() {
        document["coordinator"] = Value::Null;
    }
    fs::create_dir_all(directory).unwrap();
    fs::write(directory.join(format!("{BOOT}.json")), document.to_string()).unwrap();
}

/// A configuration with no explicit report directory, which is
/// what makes the current and older candidate locations count.
fn config_reading_every_report_location(fixture: &Fixture) -> RestoreConfig {
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join("restore.json"),
        json!({"schema": "agentctl-restore/v1", "startup_delay_seconds": 0}).to_string(),
    )
    .unwrap();
    let config = RestoreConfig::load(&registry).unwrap();
    assert!(config.report_dir.is_none());
    config
}

/// The registry byte for byte, the restore's own lock aside: a dry
/// run legitimately creates `.restore.lock` to try-lock it, and
/// nothing else may move.
fn registry_files(registry: &Path) -> super::revive::FileSnapshot {
    super::revive::files(registry)
        .into_iter()
        .filter(|(path, _)| path != Path::new(".restore.lock") && !path.starts_with("locks"))
        .collect()
}

#[test]
fn a_restore_dry_run_names_an_owed_switch_and_plans_a_loser_without_moving_it() {
    // Restore's half of the fence call (#3437 loser retirement).
    // One dry restore meets both journals, because that's the
    // shape a boot really finds them in: the lineage-proved former
    // copy plans as a retirement on its lane's revive row, while
    // the current token's `exited` switch still fences its lane
    // outright, since adoption never made its owed launch, slot
    // rebind and notice safe to launch past. Neither row may move
    // a byte, so the whole registry answers for both at once.
    let fixture = Fixture::new();
    let loser = dead_named(&fixture, "loser-lane");
    let owed = dead_named(&fixture, "owed-lane");
    former_token_in_lineage(&fixture, "loser-lane");
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "loser-lane", &loser.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "loser-lane", &["journal-1"]);
    let journal_bytes = fs::read(&journal).unwrap();
    super::unrestored_carry(&registry, "owed-lane", &owed.token, &["old-2"]);
    let owed_journal = write_switch_journal(
        &registry,
        "owed-lane",
        &owed.token,
        "owed-session",
        &["owed-1"],
    );
    let restore_config = config(&fixture, None);
    let before = registry_files(&registry);
    let dry = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();

    // The loser doesn't block the revive it would once have pinned
    // forever. The row plans the real run's retirement with the
    // token masked in both paths, and the custody union names the
    // journal's prompt beside the carry's.
    let row = agent_row(&dry, "loser-lane");
    assert_eq!(row["action"], "revive", "{dry}");
    assert_eq!(row["dry_run"], true, "{dry}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "the dry row dropped the loser's custody: {dry}"
    );
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "former-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        )]),
        "the planned retirement wasn't the real run's, digest included: {dry}"
    );
    assert!(
        !row.to_string().contains("former-generation"),
        "the dry row quoted the raw former token: {dry}"
    );
    assert!(
        row["warnings"]
            .to_string()
            .contains("a real run would retire"),
        "{dry}"
    );

    // The owed switch is the other direction. The dry restore
    // launches nothing past it and retires nothing for it, but the
    // fence still names the operation, its phase, the rerun that
    // finishes it, and every prompt it leaves standing.
    let row = agent_row(&dry, "owed-lane");
    assert_eq!(row["action"], "refused", "{dry}");
    let reason = row["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("interrupted harness switch in its exited phase")
            && reason.contains("rerun that restart, switch, or replace"),
        "{dry}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-2", "owed-1"]),
        "the fence didn't name the owed switch's ids: {dry}"
    );
    assert!(
        row["warnings"].to_string().contains("owed-1"),
        "the refused row's warning didn't name the owed ids: {dry}"
    );
    assert!(
        row.get("retired_switch_journals").is_none(),
        "an owed current-token switch planned as a loser: {dry}"
    );
    assert_eq!(dry["would_complete"], false, "{dry}");

    assert_eq!(
        registry_files(&registry),
        before,
        "a dry restore moved, adopted or quarantined a file"
    );
    assert!(journal.is_file() && owed_journal.is_file());
    assert!(
        !registry.join(".restarts/custody/retired").exists(),
        "a dry restore created the quarantine"
    );
    assert!(
        !fixture.root.join("reports").exists(),
        "a dry restore wrote a report"
    );
}

#[test]
fn a_real_restore_retires_a_loser_revives_the_lane_and_spends_the_union_once() {
    // The remedy beside the dry plan (#3437 loser retirement,
    // review blocker 6). A dry row can't prove the journal moved,
    // the lane came back, or the prompts the journal held alone
    // reached the carry the report then spent. The empty loser
    // rides in the same restore, because its row is the one an
    // ids-only report would call clean.
    let fixture = Fixture::new();
    let loser = dead_named(&fixture, "loser-lane");
    let empty = dead_named(&fixture, "empty-lane");
    former_token_in_lineage(&fixture, "loser-lane");
    former_token_named_in_lineage(&fixture, "empty-lane", "empty-former-generation");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "loser-lane", &loser.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "loser-lane", &["journal-1"]);
    let journal_bytes = fs::read(&journal).unwrap();
    let empty_journal = write_switch_journal(
        &registry,
        "empty-lane",
        "empty-former-generation",
        "empty-former-session",
        &[],
    );
    let empty_bytes = fs::read(&empty_journal).unwrap();
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();

    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "loser-lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "the revived row dropped the journal's prompt: {report}"
    );
    assert_eq!(
        row["orphan_custody_consumable"],
        json!(["old-1", "journal-1"]),
        "the judged subset wasn't the whole union: {report}"
    );
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "former-generation",
            &journal_bytes,
            &["journal-1"],
            false,
        )]),
        "the real retirement didn't replace the plan's row exactly: {report}"
    );
    assert!(
        !row.to_string().contains("former-generation"),
        "the revived row quoted the raw former token: {report}"
    );
    assert!(
        row["warnings"].to_string().contains("retired interrupted")
            && row["warnings"].to_string().contains("journal-1"),
        "the warning didn't name the retirement and its prompt: {report}"
    );
    assert!(!journal.exists(), "the loser still pins the lane");
    assert_eq!(
        fs::read(quarantine_at(
            &registry,
            "former-generation",
            &journal_bytes
        ))
        .unwrap(),
        journal_bytes,
        "the quarantined journal isn't the judged file byte for byte"
    );
    // The durable report names the union, and only then does the
    // carry go: neither the old token's copy nor the published
    // generation's may report those prompts again.
    let recorded =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(recorded["agents"], report["agents"], "{recorded}");
    assert!(!carry.exists(), "the finished restore left the old carry");
    let published = published_carry_gone(&fixture, "loser-lane", &report);
    assert_ne!(published, loser.token);
    assert_eq!(
        row["orphan_custody_generation"],
        json!(crate::subagents::token_marker(&published)),
        "{report}"
    );
    // Ordinary work resumes on the lane the copy used to pin.
    let record = fixture.manager().load("loser-lane").unwrap();
    fixture.manager().save(&record).unwrap();

    let row = agent_row(&report, "empty-lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert!(
        row.get("orphan_custody_unrestored").is_none(),
        "an empty loser invented prompts: {report}"
    );
    assert_eq!(row["orphan_custody_consumable"], json!([]), "{report}");
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "empty-former-generation",
            &empty_bytes,
            &[],
            false,
        )]),
        "the retirement-only row read as clean: {report}"
    );
    assert!(!empty_journal.exists());
    assert_eq!(
        fs::read(quarantine_at(
            &registry,
            "empty-former-generation",
            &empty_bytes
        ))
        .unwrap(),
        empty_bytes
    );
    assert_ne!(
        fixture.manager().load("empty-lane").unwrap().token,
        empty.token
    );

    // The replay is the report the owner keeps meeting, so both
    // mutations stand in it exactly as the real run made them.
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
}

#[test]
fn an_earlier_attempts_retirements_survive_the_winner_removed_entries_and_replay() {
    // #3437 loser retirement, review blocker 5 on the real path.
    // The unit test pins the readers; this is the report the
    // owner actually meets, where a lane the current attempt
    // rows cleanly, a lane only a legacy report reached, a
    // replacement holding an old name, and lanes that left the
    // registry all have to keep mutations another location
    // recorded. Their stale ids mustn't ride along with them.
    let fixture = Fixture::new();
    for name in [
        "winner-lane",
        "clean-lane",
        "only-lane",
        "gated-lane",
        "replacement-lane",
    ] {
        alive_named_lane(&fixture, name);
    }
    let registry = fixture.root.join("registry");
    let first = saved_retirement("111111111111", 'a', &["journal-1"]);
    let recreated = saved_retirement("111111111111", 'b', &["journal-2"]);
    let third = saved_retirement("333333333333", 'c', &[]);
    let clean = saved_retirement("555555555555", 'd', &[]);
    let only = saved_retirement("666666666666", 'e', &[]);
    let gated = saved_retirement("777777777777", 'f', &[]);
    let replacement_one = saved_retirement("888888888888", '1', &["old-journal"]);
    let replacement_two = saved_retirement("999999999999", '2', &[]);
    let gone_one = saved_retirement("aaaaaaaaaaaa", '3', &["gone-journal"]);
    let gone_two = saved_retirement("bbbbbbbbbbbb", '4', &[]);
    let gone_three = saved_retirement("cccccccccccc", '5', &[]);
    let retired_gone_one = saved_retirement("dddddddddddd", '6', &[]);
    let retired_gone_two = saved_retirement("eeeeeeeeeeee", '7', &[]);
    let legacy_gone = saved_retirement("ffffffffffff", '8', &[]);
    let row_gone = saved_retirement("121212121212", '9', &[]);
    prior_attempt_at(
        &fixture,
        &registry.join("restore/reports"),
        json!({"agents": [
            {"name": "winner-lane", "action": "refused", "reason": "it refused then",
             "orphan_custody_unrestored": ["new-1"],
             "orphan_custody_retracted": ["old-2"],
             "retired_switch_journals": [first.clone()]},
            {"name": "clean-lane", "action": "skipped", "reason": "nothing then"},
            {"name": "replacement-lane", "action": "refused", "reason": "it refused then",
             "orphan_custody_unrestored": ["old-9"],
             "orphan_custody_generation":
                 crate::subagents::token_marker("the-generation-that-died"),
             "retired_switch_journals": [replacement_one.clone()]},
        ],
        "unjudged_lane_custody": [
            {"name": "gated-lane", "retired_switch_journals": [gated.clone()]},
        ],
        "removed_lane_custody": [
            {"name": "gone-lane", "orphan_custody_unrestored": ["new-gone"],
             "retired_switch_journals": [gone_one.clone()]},
            {"name": "retired-gone", "retired_switch_journals": [retired_gone_one.clone()]},
        ]}),
    );
    prior_attempt_at(
        &fixture,
        &registry.join("restore-reports"),
        json!({"agents": [
            {"name": "winner-lane", "action": "revived",
             "orphan_custody_unrestored": ["old-2", "stale-1"],
             "retired_switch_journals": [first.clone(), recreated.clone()]},
            {"name": "clean-lane", "action": "revived",
             "orphan_custody_unrestored": ["stale-clean"],
             "retired_switch_journals": [clean.clone()]},
            {"name": "only-lane", "action": "revived",
             "retired_switch_journals": [only.clone()]},
            {"name": "replacement-lane", "action": "revived",
             "orphan_custody_unrestored": ["stale-9"],
             "retired_switch_journals": [replacement_two.clone()]},
            {"name": "row-gone", "action": "revived",
             "retired_switch_journals": [row_gone.clone()]},
        ],
        "removed_lane_custody": [
            {"name": "gone-lane", "orphan_custody_unrestored": ["old-gone"],
             "retired_switch_journals": [gone_one.clone(), gone_two.clone()]},
            {"name": "retired-gone", "orphan_custody_unrestored": ["stale-gone"],
             "retired_switch_journals": [retired_gone_two.clone()]},
            {"name": "legacy-retired-gone", "retired_switch_journals": [legacy_gone.clone()]},
        ]}),
    );
    prior_attempt_at(
        &fixture,
        &registry.join("agents/restore-reports"),
        json!({"agents": [
            {"name": "winner-lane", "action": "skipped",
             "orphan_custody_unrestored": ["staler-1"],
             "retired_switch_journals": [third.clone()]},
        ],
        "removed_lane_custody": [
            {"name": "gone-lane", "orphan_custody_unrestored": ["staler-gone"],
             "retired_switch_journals": [gone_three.clone()]},
        ]}),
    );
    let host = ScriptedHost::new();
    let restore_config = config_reading_every_report_location(&fixture);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let expected_rows = [
        ("winner-lane", json!([first, recreated, third])),
        ("clean-lane", json!([clean])),
        ("only-lane", json!([only])),
        ("gated-lane", json!([gated])),
        (
            "replacement-lane",
            json!([replacement_one, replacement_two]),
        ),
    ];
    for (name, mutations) in &expected_rows {
        let row = agent_row(&report, name);
        assert_eq!(row["action"], "skipped", "{name}: {report}");
        assert_eq!(
            row["retired_switch_journals"], *mutations,
            "{name} lost a retirement another location recorded: {report}"
        );
        assert!(
            row.get("orphan_custody_consumable").is_none(),
            "{name} looked spendable: {report}"
        );
    }
    // The winner's ids stand, and every other lane's row is its
    // retirement alone. The replacement is the sharpest case:
    // its predecessor's prompts go because the marker provably
    // differs, and the retirements that predecessor's attempts
    // made still happened.
    assert_eq!(
        agent_row(&report, "winner-lane")["orphan_custody_unrestored"],
        json!(["new-1"]),
        "{report}"
    );
    assert_eq!(
        agent_row(&report, "winner-lane")["orphan_custody_retracted"],
        json!(["old-2"]),
        "{report}"
    );
    for name in ["clean-lane", "only-lane", "gated-lane", "replacement-lane"] {
        assert!(
            agent_row(&report, name)
                .get("orphan_custody_unrestored")
                .is_none(),
            "{name} kept ids nobody proved were its own: {report}"
        );
    }

    let removed = report["removed_lane_custody"].as_array().unwrap();
    assert_eq!(
        removed
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>(),
        vec![
            "gone-lane",
            "legacy-retired-gone",
            "retired-gone",
            "row-gone"
        ],
        "{report}"
    );
    let entry = |name: &str| removed.iter().find(|entry| entry["name"] == name).unwrap();
    assert_eq!(
        entry("gone-lane")["orphan_custody_unrestored"],
        json!(["new-gone"]),
        "{report}"
    );
    assert_eq!(
        entry("gone-lane")["retired_switch_journals"],
        json!([gone_one, gone_two, gone_three]),
        "the removed entry lost a location's retirement: {report}"
    );
    for (name, mutations) in [
        ("legacy-retired-gone", json!([legacy_gone])),
        ("retired-gone", json!([retired_gone_one, retired_gone_two])),
        ("row-gone", json!([row_gone])),
    ] {
        assert_eq!(
            entry(name)["retired_switch_journals"],
            mutations,
            "{name} didn't stand on its retirement alone: {report}"
        );
        assert!(
            entry(name).get("orphan_custody_unrestored").is_none(),
            "{name} gained stale ids: {report}"
        );
    }
    assert!(
        removed.iter().all(|entry| {
            entry.get("orphan_custody_consumable").is_none()
                && entry.get("orphan_custody_generation").is_none()
        }),
        "a removed entry looked spendable: {report}"
    );

    // The completed document on disk, its replay, and the forced
    // run the driver makes next all name the same mutations. A
    // forced run reads this report beside the legacy ones, so a
    // duplicate there would show up as a second retirement.
    let recorded = crate::restore::read_report(
        &registry
            .join("restore/reports")
            .join(format!("{BOOT}.json")),
    )
    .unwrap();
    assert_eq!(recorded["agents"], report["agents"], "{recorded}");
    assert_eq!(
        recorded["removed_lane_custody"], report["removed_lane_custody"],
        "{recorded}"
    );
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert_eq!(
        again["removed_lane_custody"], report["removed_lane_custody"],
        "the replay dropped a gone lane's retirement: {again}"
    );
    let forced = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(forced["complete"], true, "{forced}");
    for (name, mutations) in &expected_rows {
        assert_eq!(
            agent_row(&forced, name)["retired_switch_journals"],
            *mutations,
            "the forced run lost or duplicated {name}'s retirement: {forced}"
        );
    }
    assert_eq!(
        agent_row(&forced, "winner-lane")["orphan_custody_unrestored"],
        json!(["new-1"]),
        "{forced}"
    );
    assert_eq!(
        forced["removed_lane_custody"], report["removed_lane_custody"],
        "the forced run rewrote the removed entries: {forced}"
    );
}

#[test]
fn a_resumed_row_keeps_a_retirement_only_another_location_recorded() {
    // #3437 loser retirement, review blocker 5, the resumed
    // half. Only the strict current report resumes a lane, so
    // it's the one row a display union can still miss: the lane
    // comes back alive, its row lands in the completed report,
    // and a retirement a legacy attempt recorded has to land
    // there with it or every replay loses the mutation. The
    // clean and replacement shapes ride along, since neither
    // holds an id that could carry the retirement in.
    let fixture = Fixture::new();
    let resumed = alive_named_lane(&fixture, "resumed-lane");
    let clean = alive_named_lane(&fixture, "clean-resumed");
    let replacement = alive_named_lane(&fixture, "replacement-resumed");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "resumed-lane", &resumed.token, &["old-1"]);
    let first = saved_retirement("111111111111", 'a', &["journal-1"]);
    let legacy_only = saved_retirement("222222222222", 'b', &[]);
    let clean_mutation = saved_retirement("333333333333", 'c', &[]);
    let replacement_one = saved_retirement("444444444444", 'd', &["old-journal"]);
    let replacement_two = saved_retirement("555555555555", 'e', &[]);
    prior_attempt_at(
        &fixture,
        &registry.join("restore/reports"),
        json!({"agents": [
            {"name": "resumed-lane", "action": "revived", "pane_id": resumed.pane_id,
             "orphan_custody_unrestored": ["old-1"],
             "orphan_custody_consumable": ["old-1"],
             "orphan_custody_generation": crate::subagents::token_marker(&resumed.token),
             "retired_switch_journals": [first.clone()]},
            {"name": "clean-resumed", "action": "revived", "pane_id": clean.pane_id,
             "orphan_custody_consumable": [],
             "orphan_custody_generation": crate::subagents::token_marker(&clean.token)},
            {"name": "replacement-resumed", "action": "revived",
             "pane_id": replacement.pane_id,
             "orphan_custody_unrestored": ["old-9"],
             "orphan_custody_consumable": ["old-9"],
             "orphan_custody_generation":
                 crate::subagents::token_marker("the-generation-that-died"),
             "retired_switch_journals": [replacement_one.clone()]},
        ]}),
    );
    prior_attempt_at(
        &fixture,
        &registry.join("restore-reports"),
        json!({"agents": [
            {"name": "resumed-lane", "action": "revived",
             "orphan_custody_unrestored": ["stale-1"],
             "retired_switch_journals": [first.clone(), legacy_only.clone()]},
            {"name": "clean-resumed", "action": "revived",
             "orphan_custody_unrestored": ["stale-clean"],
             "retired_switch_journals": [clean_mutation.clone()]},
            {"name": "replacement-resumed", "action": "revived",
             "orphan_custody_unrestored": ["stale-9"],
             "retired_switch_journals": [replacement_two.clone()]},
        ]}),
    );
    let host = ScriptedHost::new();
    let restore_config = config_reading_every_report_location(&fixture);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();

    assert_eq!(report["complete"], true, "{report}");
    for (name, mutations) in [
        ("resumed-lane", json!([first, legacy_only])),
        ("clean-resumed", json!([clean_mutation])),
        (
            "replacement-resumed",
            json!([replacement_one, replacement_two]),
        ),
    ] {
        let row = agent_row(&report, name);
        assert_eq!(row["action"], "revived", "{name}: {report}");
        assert_eq!(row["resumed"], true, "{name} wasn't resumed: {report}");
        assert_eq!(
            row["retired_switch_journals"], mutations,
            "{name} lost the retirement only the legacy report recorded: {report}"
        );
    }
    assert_eq!(
        agent_row(&report, "resumed-lane")["orphan_custody_unrestored"],
        json!(["old-1"]),
        "the legacy report's stale ids rode in with its retirement: {report}"
    );
    assert_eq!(
        agent_row(&report, "resumed-lane")["orphan_custody_consumable"],
        json!(["old-1"]),
        "{report}"
    );
    assert!(
        !carry.exists(),
        "completion didn't spend the resumed lane's carry"
    );
    for name in ["clean-resumed", "replacement-resumed"] {
        let row = agent_row(&report, name);
        assert!(
            row.get("orphan_custody_unrestored").is_none(),
            "{name} kept ids nobody proved were its own: {report}"
        );
        assert_eq!(row["orphan_custody_consumable"], json!([]), "{report}");
    }

    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(
        again["agents"], report["agents"],
        "the replay lost a resumed lane's retirement: {again}"
    );
}

#[test]
fn a_prior_reports_planned_retirements_keep_nothing_standing() {
    // #3437 loser retirement, second review blocker 4, on the
    // real path. The unit test pins the readers; this is the
    // report the owner meets, where a gated attempt seeds the
    // unjudged entries, the retry rows the lanes, and the replay
    // and forced run follow. A plan beside a real retirement, two
    // plans for one journal under different digests, an empty-id
    // plan alone in a row, an unjudged entry and removed entries
    // all stand in the prior reports, because every saved
    // retirement the earlier tests planted was real.
    let fixture = Fixture::new();
    for name in ["planned-lane", "empty-planned", "gated-planned"] {
        alive_named_lane(&fixture, name);
    }
    let registry = fixture.root.join("registry");
    let real = saved_retirement("111111111111", 'a', &["journal-1"]);
    let gone_real = saved_retirement("555555555555", 'f', &[]);
    let shadow_real = saved_retirement("999999999999", '3', &[]);
    prior_attempt_at(
        &fixture,
        &registry.join("restore/reports"),
        json!({"agents": [
            {"name": "planned-lane", "action": "refused", "reason": "it refused then",
             "orphan_custody_unrestored": ["new-1"],
             "warnings": ["an unrelated warning",
                 "superseded switch journal retirement: a real run would retire a copy"],
             "retired_switch_journals": [real.clone(),
                 saved_planned_retirement("222222222222", 'b', &["planned-1"])]},
            {"name": "empty-planned", "action": "refused", "reason": "it refused then",
             "orphan_custody_display_unbound": true,
             "retired_switch_journals": [saved_planned_retirement("444444444444", 'e', &[])]},
        ],
        "unjudged_lane_custody": [
            {"name": "gated-planned",
             "retired_switch_journals": [saved_planned_retirement("666666666666", '0', &[])]},
        ],
        "removed_lane_custody": [
            {"name": "gone-lane", "orphan_custody_unrestored": ["new-gone"],
             "retired_switch_journals": [gone_real.clone(),
                 saved_planned_retirement("777777777777", '1', &[])]},
            {"name": "dry-gone",
             "retired_switch_journals": [saved_planned_retirement("888888888888", '2', &[])]},
            {"name": "shadow-gone",
             "retired_switch_journals": [saved_planned_retirement("aaaaaaaaaaaa", '4', &[])]},
        ]}),
    );
    prior_attempt_at(
        &fixture,
        &registry.join("restore-reports"),
        json!({"agents": [
            {"name": "planned-lane", "action": "refused",
             "orphan_custody_unrestored": ["stale-1"],
             "retired_switch_journals": [saved_planned_retirement("222222222222", 'c', &["planned-2"])]},
        ],
        "removed_lane_custody": [
            {"name": "gone-lane",
             "retired_switch_journals": [saved_planned_retirement("bbbbbbbbbbbb", '5', &[])]},
            {"name": "shadow-gone", "retired_switch_journals": [shadow_real.clone()]},
        ]}),
    );
    let host = ScriptedHost::new();
    let restore_config = config_reading_every_report_location(&fixture);

    // Herdr staying down is where the seeding can be seen whole:
    // the strict rows stand in the incomplete final, the unjudged
    // entries stand beside them, and no plan may be in either.
    let mut down_config = restore_config.clone();
    down_config.herdr_wait_seconds = 0;
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let down = restore(
        &fixture.client,
        &registry,
        &host,
        &down_config,
        &options(None),
    )
    .unwrap();
    fixture.client.fail_panes.store(false, Ordering::Relaxed);
    assert_eq!(down["complete"], false, "{down}");
    assert!(
        !down.to_string().contains("\"dry_run\":true")
            && !down.to_string().contains("would retire"),
        "a gated attempt seeded a plan: {down}"
    );
    assert_eq!(
        down["unjudged_lane_custody"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>(),
        vec!["planned-lane"],
        "a plan alone kept an unjudged entry standing: {down}"
    );
    assert_eq!(
        down["unjudged_lane_custody"][0]["retired_switch_journals"],
        json!([real.clone()]),
        "{down}"
    );
    let seeded = agent_row(&down, "planned-lane");
    assert_eq!(
        seeded["retired_switch_journals"],
        json!([real.clone()]),
        "{down}"
    );
    assert!(
        seeded["warnings"]
            .to_string()
            .contains("an unrelated warning"),
        "scrubbing the plan took an unrelated warning: {down}"
    );
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    assert!(
        !report.to_string().contains("\"dry_run\":true")
            && !report.to_string().contains("would retire"),
        "the completed report kept a plan: {report}"
    );
    let row = agent_row(&report, "planned-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["retired_switch_journals"],
        json!([real]),
        "two plans for one journal rode beside the real retirement: {report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["new-1"]),
        "{report}"
    );
    for name in ["empty-planned", "gated-planned"] {
        let row = agent_row(&report, name);
        assert_eq!(row["action"], "skipped", "{name}: {report}");
        assert!(
            row.get("retired_switch_journals").is_none()
                && row.get("orphan_custody_display_unbound").is_none()
                && row.get("orphan_custody_generation").is_none(),
            "{name} kept a plan or a claim over no prompt: {report}"
        );
    }
    let removed = report["removed_lane_custody"].as_array().unwrap();
    assert_eq!(
        removed
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>(),
        vec!["gone-lane", "shadow-gone"],
        "{report}"
    );
    let entry = |name: &str| removed.iter().find(|entry| entry["name"] == name).unwrap();
    assert_eq!(
        entry("gone-lane")["retired_switch_journals"],
        json!([gone_real])
    );
    assert_eq!(
        entry("shadow-gone")["retired_switch_journals"],
        json!([shadow_real]),
        "the dry entry shadowed the real one: {report}"
    );

    // The replay and the forced run the driver makes next name
    // the same real mutations and no plan at all.
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert_eq!(
        again["removed_lane_custody"],
        report["removed_lane_custody"]
    );
    let forced = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(forced["complete"], true, "{forced}");
    assert!(
        !forced.to_string().contains("\"dry_run\":true"),
        "the forced run found a plan again: {forced}"
    );
    assert_eq!(
        agent_row(&forced, "planned-lane")["retired_switch_journals"],
        report["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "planned-lane")
            .unwrap()["retired_switch_journals"]
    );
    assert_eq!(
        forced["removed_lane_custody"],
        report["removed_lane_custody"]
    );
}

#[test]
fn a_completed_reports_planned_retirements_dont_replay() {
    // #3437 loser retirement, second review blocker 4. A report
    // an older build completed already holds its internal dry
    // plans, so filtering the carry-forward readers alone would
    // leave the replay quoting them for the rest of the boot. The
    // recorded outcomes and real mutations stand exactly; entries
    // standing only on a plan drop out, and a reason's retirement
    // segment is rebuilt from the real rows that remain.
    let fixture = Fixture::new();
    alive_named_lane(&fixture, "planned-lane");
    let registry = fixture.root.join("registry");
    let real = saved_retirement("111111111111", 'a', &["journal-1"]);
    let gone_real = saved_retirement("555555555555", 'f', &[]);
    let note = "superseded switch journal retirement: a real run would retire a copy";
    let reason = format!(
        "it refused then; [superseded journal retirement {}: {note}]",
        note.len()
    );
    let reports = fixture.root.join("reports");
    prior_attempt_at(
        &fixture,
        &reports,
        json!({"agents": [
            {"name": "planned-lane", "action": "refused", "reason": reason,
             "orphan_custody_unrestored": ["new-1"],
             "warnings": ["an unrelated warning", note],
             "retired_switch_journals": [real.clone(),
                 saved_planned_retirement("222222222222", 'b', &["planned-1"])]},
            {"name": "empty-planned", "action": "refused", "reason": "it refused then",
             "orphan_custody_display_unbound": true,
             "retired_switch_journals": [saved_planned_retirement("444444444444", 'e', &[])]},
        ],
        "refused": 2, "refused_lanes": ["planned-lane", "empty-planned"],
        "removed_lane_custody": [
            {"name": "dry-gone",
             "retired_switch_journals": [saved_planned_retirement("888888888888", '2', &[])]},
            {"name": "gone-lane", "retired_switch_journals": [gone_real.clone()]},
        ],
        "unjudged_lane_custody": [
            {"name": "gated-planned",
             "retired_switch_journals": [saved_planned_retirement("666666666666", '0', &[])]},
        ]}),
    );
    let path = reports.join(format!("{BOOT}.json"));
    let mut document: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    document["complete"] = json!(true);
    document["in_progress"] = json!(false);
    fs::write(&path, document.to_string()).unwrap();

    let replayed = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    assert_eq!(replayed["action"], "already-restored", "{replayed}");
    assert!(
        !replayed.to_string().contains("\"dry_run\":true")
            && !replayed.to_string().contains("would retire"),
        "the replay quoted a plan as a mutation: {replayed}"
    );
    let row = agent_row(&replayed, "planned-lane");
    assert_eq!(row["action"], "refused", "{replayed}");
    assert_eq!(row["retired_switch_journals"], json!([real]), "{replayed}");
    assert!(
        row["reason"].to_string().contains("retired interrupted")
            && row["warnings"].to_string().contains("an unrelated warning"),
        "the reason or warnings lost the real retirement: {replayed}"
    );
    let row = agent_row(&replayed, "empty-planned");
    assert!(
        row["action"] == "refused"
            && row.get("retired_switch_journals").is_none()
            && row.get("orphan_custody_display_unbound").is_none(),
        "{replayed}"
    );
    assert_eq!(
        replayed["removed_lane_custody"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>(),
        vec!["gone-lane"],
        "{replayed}"
    );
    assert!(
        replayed.get("unjudged_lane_custody").is_none(),
        "{replayed}"
    );
}

#[test]
fn an_internal_plans_retirement_goes_once_the_loser_does() {
    // #3437 loser retirement, second review blocker 4, in the
    // sequence that needed no race at all. Restore's internal
    // plan is a dry revive, so a proved loser beside an owed
    // switch plans as a retirement and then blocks on the owed
    // journal, and that blocked row is what the persisted report
    // holds. The attempt that made the plan may quote it; once a
    // real owner route has retired the file, no replay or later
    // attempt may go on saying a real run would.
    let fixture = Fixture::new();
    let lane = dead_named(&fixture, "owed-lane");
    former_token_in_lineage(&fixture, "owed-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "owed-lane", &lane.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "owed-lane", &["journal-1"]);
    let journal_bytes = fs::read(&journal).unwrap();
    let owed = write_switch_journal(
        &registry,
        "owed-lane",
        &lane.token,
        "owed-session",
        &["owed-1"],
    );
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let blocked = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&blocked, "owed-lane");
    assert_eq!(row["action"], "refused", "{blocked}");
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "former-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        )]),
        "the blocked attempt didn't name its own plan: {blocked}"
    );
    assert!(journal.is_file() && owed.is_file(), "{blocked}");

    // A replay judged nothing, so the recorded refusal stands
    // without the plan that attempt made.
    let replayed = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(replayed["action"], "already-restored", "{replayed}");
    assert!(
        agent_row(&replayed, "owed-lane")
            .get("retired_switch_journals")
            .is_none()
            && !replayed.to_string().contains("would retire"),
        "the replay promised a retirement nobody judged: {replayed}"
    );

    // A real owner route retires the loser and still fences the
    // owed switch, which is the switch rerun's to finish. The
    // next restore therefore finds no loser to produce a real
    // row that could clear the plan on identity alone.
    let error = fixture
        .manager()
        .revive("owed-lane", false, None, Duration::from_secs(30))
        .unwrap_err()
        .to_string();
    assert!(error.contains("owed-1"), "{error}");
    assert!(!journal.exists() && owed.is_file(), "{error}");
    assert_eq!(
        fs::read(quarantine_at(
            &registry,
            "former-generation",
            &journal_bytes
        ))
        .unwrap(),
        journal_bytes
    );
    assert_eq!(carry_ids(&carry), json!(["old-1", "journal-1"]));
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    let row = agent_row(&again, "owed-lane");
    assert_eq!(row["action"], "refused", "{again}");
    assert!(
        row.get("retired_switch_journals").is_none() && !again.to_string().contains("would retire"),
        "a later attempt quoted the plan for a file already gone: {again}"
    );
    for id in ["old-1", "journal-1", "owed-1"] {
        assert!(
            row["orphan_custody_unrestored"]
                .as_array()
                .unwrap()
                .iter()
                .any(|named| named == id),
            "the refusal lost {id}: {again}"
        );
    }
}

#[test]
fn custody_landing_after_the_plan_takes_its_retirement_with_it() {
    // #3437 loser retirement, second review blocker 4. The plan
    // judges a loser, queue custody lands beside it after the
    // real revive judges it again, and the recheck proves the
    // run mustn't make that retirement. Composition used to clone
    // the plan's dry row through the outcome, so the refusal
    // promised exactly what it had just refused to do.
    let fixture = Fixture::new();
    let lane = dead_named(&fixture, "loser-lane");
    former_token_in_lineage(&fixture, "loser-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "loser-lane", &lane.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "loser-lane", &["journal-1"]);
    let journal_bytes = fs::read(&journal).unwrap();
    // `loser-judged` runs only on a real judgement, after the
    // proof and before the carry, so the dry plan ahead of it
    // really did plan this retirement.
    let custody = registry.join(".restarts/custody/former-generation.json");
    let arrived = custody.clone();
    super::super::revive::act_once("loser-judged", move || {
        agent::create_private_directory(arrived.parent().unwrap(), "test custody", false, false)
            .unwrap();
        agent::atomic_json(&arrived, &json!({"prompts": []})).unwrap();
    });
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "loser-lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("changed after it was judged"),
        "{report}"
    );
    assert!(
        row.get("retired_switch_journals").is_none()
            && !report.to_string().contains("would retire"),
        "the refusal quoted the retirement it proved it mustn't make: {report}"
    );
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert!(custody.is_file());
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert!(!registry.join(".restarts/custody/retired").exists());
    assert_eq!(
        fixture.manager().load("loser-lane").unwrap().token,
        lane.token
    );
}

#[test]
fn a_replacements_retirement_alone_unbinds_no_later_settle() {
    // #3437 loser retirement, second review blocker 4, the
    // binding half. A retirement is a record that a file moved,
    // not a prompt a generation could owe, so a replacement
    // holding only its predecessor's retirement takes neither a
    // marker nor the unbound flag. A prompt that settles later
    // under the replacement's own token therefore binds to it,
    // instead of inheriting a flag manufactured out of a mutation
    // record and being shown again beside the next lane.
    let fixture = Fixture::new();
    let lane = alive_named_lane(&fixture, "replacement-lane");
    let registry = fixture.root.join("registry");
    let retirement = saved_retirement("888888888888", '1', &["old-journal"]);
    prior_attempt_at(
        &fixture,
        &registry.join("restore/reports"),
        json!({"agents": [
            {"name": "replacement-lane", "action": "refused", "reason": "it refused then",
             "orphan_custody_unrestored": ["old-9"],
             "orphan_custody_generation":
                 crate::subagents::token_marker("the-generation-that-died"),
             "retired_switch_journals": [retirement.clone()]},
        ]}),
    );
    let host = ScriptedHost::new();
    let restore_config = config_reading_every_report_location(&fixture);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "replacement-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(row["retired_switch_journals"], json!([retirement.clone()]));
    assert!(
        row.get("orphan_custody_unrestored").is_none()
            && row.get("orphan_custody_generation").is_none()
            && row.get("orphan_custody_display_unbound").is_none(),
        "the retirement alone claimed a generation: {report}"
    );

    super::unrestored_carry(&registry, "replacement-lane", &lane.token, &["settled-1"]);
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    let row = agent_row(&again, "replacement-lane");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["settled-1"]),
        "{again}"
    );
    assert_eq!(
        row["orphan_custody_generation"],
        json!(crate::subagents::token_marker(&lane.token)),
        "a manufactured flag kept the settle from its generation: {again}"
    );
    assert!(
        row.get("orphan_custody_display_unbound").is_none(),
        "{again}"
    );
    assert_eq!(
        row["retired_switch_journals"],
        json!([retirement]),
        "{again}"
    );
}

#[test]
fn a_restore_revive_debt_retires_its_loser_before_the_settlement() {
    // #3437 loser retirement. The batch prelude narrowed to
    // debts, and restore's debt plan is the route that still has
    // to move: a settlement beside the standing copy answers
    // `journal-standing` on every attempt, so the debt would
    // never clear. The dry row plans the same retirement beside
    // the debt, and the real one retires, settles, and plans
    // again on the alive lane.
    let fixture = Fixture::new();
    let lane = alive_named_lane(&fixture, "debt-lane");
    former_token_in_lineage(&fixture, "debt-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "debt-lane", &lane.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "debt-lane", &["journal-1"]);
    let journal_bytes = fs::read(&journal).unwrap();
    let debts = registry.join(".revive-debts");
    fs::create_dir_all(&debts).unwrap();
    fs::set_permissions(&debts, fs::Permissions::from_mode(0o700)).unwrap();
    let debt = debts.join(format!("{}.json", lane.token));
    agent::atomic_json(
        &debt,
        &json!({
            "schema": "agentctl-revive-debt/v1",
            "name": "debt-lane",
            "journal": "old-generation.json",
            "published_token": lane.token,
            "archive_identity": "old-generation",
            "old_tokens": ["old-generation"],
            "owed_at": 100.0,
        }),
    )
    .unwrap();
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let before = registry_files(&registry);
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    let row = agent_row(&dry, "debt-lane");
    assert_eq!(row["action"], "revive-debt", "{dry}");
    assert_eq!(row["dry_run"], true, "{dry}");
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "former-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        )]),
        "the debt plan didn't plan the retirement: {dry}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "{dry}"
    );
    assert_eq!(
        registry_files(&registry),
        before,
        "a dry debt row moved a file"
    );

    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "debt-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(row["revive_debts"][0]["outcome"], "amended", "{report}");
    assert_eq!(
        row["retired_switch_journals"],
        json!([expected_retirement(
            &registry,
            "former-generation",
            &journal_bytes,
            &["journal-1"],
            false,
        )]),
        "the settlement lost the retirement that let it run: {report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "{report}"
    );
    assert!(
        row.get("orphan_custody_consumable").is_none(),
        "a skip looked spendable: {report}"
    );
    assert!(!debt.exists(), "the debt didn't settle");
    assert!(!journal.exists(), "the loser still pins the lane");
    assert_eq!(
        fs::read(quarantine_at(
            &registry,
            "former-generation",
            &journal_bytes
        ))
        .unwrap(),
        journal_bytes
    );
    // Nothing launched, so nothing spends the carry: the whole
    // union stands there for whoever finishes the lane.
    assert_eq!(carry_ids(&carry), json!(["old-1", "journal-1"]));
}

#[test]
fn a_blocked_journal_plan_unbinds_its_union_without_a_revive() {
    // #3437 review: the journal-union test above never exercised
    // the inference its comment describes, since its first row
    // came from a real revive error, which unbinds outright. Here
    // the candidate's copy is already damaged when the plan runs,
    // so the plan blocks with its transaction phase documented and
    // no revive reaches the row at all — the launch count pins
    // that, since a refused action alone can't tell a blocked plan
    // from a failed finish. The pure clause test in restore.rs
    // holds each signal alone; this is the row those signals build.
    let (fixture, alpha, _beta) = pending_and_dead_lanes();
    let registry = fixture.root.join("registry");
    let new_token = pending_journal_new_token(&registry, &alpha.token);
    let new_carry = super::unrestored_carry(&registry, "alpha", &new_token, &["old-9"]);
    fs::write(&new_carry, "{ not json\n").unwrap();
    let path = registry.join("agents/alpha/agent.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(&alpha.token, "replacement-generation")).unwrap();
    let winner_carry =
        super::unrestored_carry(&registry, "alpha", "replacement-generation", &["winner-1"]);
    // The plan itself first, so the row below can't be credited to
    // a shape nobody checked.
    let plan = fixture
        .manager()
        .revive("alpha", true, None, Duration::from_secs(30))
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["transaction_phase"].is_string(),
        "the blocked plan documented no journal: {plan}"
    );
    assert!(
        plan["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("unrestored replace queue custody carry"),
        "{plan}"
    );
    let launches = fixture.client.environments.lock().unwrap().len();
    let journal = registry.join(format!(".revives/{}.json", alpha.token));
    let journal_bytes = fs::read(&journal).unwrap();
    let restore_config = RestoreConfig {
        agents: Some(vec!["alpha".to_owned()]),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(
        fixture.client.environments.lock().unwrap().len(),
        launches,
        "a real revive ran past the blocked plan: {report}"
    );
    let row = agent_row(&report, "alpha");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("unrestored replace queue custody carry"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "winner-1"]),
        "the blocked union didn't name both generations: {report}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "one token's marker claimed the journal's union: {report}"
    );
    assert_eq!(row["orphan_custody_display_unbound"], true, "{report}");
    assert!(
        row.get("orphan_custody_consumable").is_none(),
        "a blocked row claimed a consumable subset: {report}"
    );
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert_eq!(carry_ids(&winner_carry), json!(["winner-1"]));

    // And the flag does its work on the next attempt, once the
    // journal goes and the winner's carry breaks: the prior row is
    // the only place either prompt is named, and a plain
    // single-record shape mustn't stamp its token over them.
    fs::remove_file(&journal).unwrap();
    fs::write(&winner_carry, "{ not json\n").unwrap();
    let again = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &restore_config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    let row = agent_row(&again, "alpha");
    assert_eq!(row["action"], "refused", "{again}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "winner-1"]),
        "the damaged carry's attempt lost the blocked union: {again}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "the single standing token got stamped over the old union: {again}"
    );
    assert_eq!(row["orphan_custody_display_unbound"], true, "{again}");
    assert!(row.get("orphan_custody_consumable").is_none(), "{again}");
    assert_eq!(
        fixture.manager().read_record("alpha").unwrap().token,
        "replacement-generation"
    );
}

#[test]
fn a_row_asks_the_disk_what_stands_past_its_token() {
    // #3437 review: a plan's shape can't answer for the windows
    // after it, a promote has no plan at all, and the sound
    // former-token switch journal the guide named as the residual
    // stood in all three unions. Each row now asks the disk what
    // stands when it reads the union. Nothing here spends
    // anything: the carries and the journal stand whole, since no
    // row below is an owner route that could retire the loser.
    //
    // A stopped lane's skip beside a former journal, where the
    // journal-free plan used to take a bound marker.
    let fixture = Fixture::new();
    let mut stopped = dead_named(&fixture, "stopped-lane");
    stopped.lifecycle = "stopped".to_owned();
    fixture.manager().save(&stopped).unwrap();
    former_token_in_lineage(&fixture, "stopped-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "stopped-lane", &stopped.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "stopped-lane", &["journal-1"]);
    let restore_config = RestoreConfig {
        agents: Some(vec!["stopped-lane".to_owned()]),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "stopped-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "{report}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "a former journal's prompts took a bound marker: {report}"
    );
    assert_eq!(row["orphan_custody_display_unbound"], true, "{report}");
    assert!(row.get("orphan_custody_consumable").is_none(), "{report}");
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert!(journal.is_file());

    // The same shape with no journal keeps the marker the skip was
    // added for, so the probe isn't unbinding every row it meets.
    // A fresh registry pins it, since the prior union above still
    // contributes unbound to any later attempt on that lane.
    let fixture = Fixture::new();
    let mut stopped = dead_named(&fixture, "stopped-lane");
    stopped.lifecycle = "stopped".to_owned();
    fixture.manager().save(&stopped).unwrap();
    former_token_in_lineage(&fixture, "stopped-lane");
    let registry = fixture.root.join("registry");
    super::unrestored_carry(&registry, "stopped-lane", &stopped.token, &["old-1"]);
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &RestoreConfig {
            agents: Some(vec!["stopped-lane".to_owned()]),
            ..config(&fixture, None)
        },
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "stopped-lane");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["orphan_custody_generation"],
        json!(crate::subagents::token_marker(&stopped.token)),
        "the probe unbound a lane nothing stands past: {report}"
    );
    assert!(
        row.get("orphan_custody_display_unbound").is_none(),
        "{report}"
    );

    // A promote beside the same proved loser, which has no plan
    // whose shape could answer. Promote isn't an owner route —
    // revive, plain restart and the switch or replace claim are
    // the routes that may judge a lineage under their locks — so
    // restore may not walk past the pin here or retire the copy
    // itself (#3437 loser retirement). The fence refuses the lane
    // and names the Rust route that clears a superseded copy,
    // while the row still asks the disk for the whole union, takes
    // no marker over it, and spends nothing.
    let fixture = Fixture::new();
    let slotted = promotable_slotted(&fixture, "slotted", "slotted-slot");
    former_token_in_lineage(&fixture, "slotted");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "slotted", &slotted.token, &["old-1"]);
    let journal = write_former_switch_journal(&registry, "slotted", &["journal-1"]);
    let journal_bytes = fs::read(&journal).unwrap();
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let row = agent_row(&report, "slotted");
    assert_eq!(row["action"], "refused", "{report}");
    let reason = row["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("promote refused")
            && reason.contains("pending restart journal")
            && reason
                .contains("a Rust revive, restart, or switch rerun of its own lane retires it"),
        "the promote fence didn't name the pin and its remedy: {report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "the refused promote's row didn't ask the disk for the union: {report}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "a refused promote claimed a former journal's prompts: {report}"
    );
    assert_eq!(row["orphan_custody_display_unbound"], true, "{report}");
    assert!(row.get("orphan_custody_consumable").is_none(), "{report}");
    assert!(
        row.get("retired_switch_journals").is_none(),
        "a promote retired a journal it doesn't own: {report}"
    );
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert!(!registry.join(".restarts/custody/retired").exists());
    assert_eq!(
        fixture.manager().read_record("slotted").unwrap().lifecycle,
        "launch_failed",
        "the fence promoted the lane anyway"
    );
    // The remedy the fence names, run rather than quoted. The
    // revive retires the loser under its locks and then refuses
    // this launch_failed lane on its own terms, since a missing
    // pane doesn't prove its harness dead; the promote that
    // couldn't run beside the pin finishes on the next restore.
    let error = fixture
        .manager()
        .revive("slotted", false, None, Duration::from_secs(30))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("retired interrupted harness switch")
            && error.contains("death is unverifiable"),
        "{error}"
    );
    assert!(!journal.exists(), "{error}");
    assert_eq!(
        fs::read(quarantine_at(
            &registry,
            "former-generation",
            &journal_bytes
        ))
        .unwrap(),
        journal_bytes
    );
    assert_eq!(carry_ids(&carry), json!(["old-1", "journal-1"]));
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &RestoreOptions {
            force: true,
            ..options(Some("/opt/wrkslots"))
        },
    )
    .unwrap();
    let row = agent_row(&report, "slotted");
    assert_eq!(
        row["action"], "promoted",
        "the named remedy didn't clear the promote: {report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "{report}"
    );
    assert_eq!(row["orphan_custody_consumable"], json!([]), "{report}");
    assert_eq!(carry_ids(&carry), json!(["old-1", "journal-1"]));

    // The same promote with no journal beside it still succeeds,
    // and its row keeps the terms the refused shape can't pin:
    // the marker of the token the promote was bound to, an
    // explicit empty subset, and no unbound flag over a carry
    // nothing stands past.
    let fixture = Fixture::new();
    let slotted = promotable_slotted(&fixture, "slotted", "slotted-slot");
    former_token_in_lineage(&fixture, "slotted");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "slotted", &slotted.token, &["old-1"]);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let row = agent_row(&report, "slotted");
    assert_eq!(row["action"], "promoted", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_generation"],
        json!(crate::subagents::token_marker(&slotted.token)),
        "a successful promote lost its generation marker: {report}"
    );
    assert!(
        row.get("orphan_custody_display_unbound").is_none(),
        "the probe unbound a promote nothing stands past: {report}"
    );
    assert_eq!(row["orphan_custody_consumable"], json!([]), "{report}");
    assert!(row.get("retired_switch_journals").is_none(), "{report}");
    assert_eq!(carry_ids(&carry), json!(["old-1"]));

    // A journal that arrives after the plan, in the sweep and lock
    // wait the fresh-start refusal's standing union exists to
    // catch. The plan agreed with the status and documented no
    // journal, so only the probe can see this one.
    let fixture = Fixture::new();
    let old = dead_claude_agent(&fixture);
    let claude = fixture.root.join("claude-config");
    fs::create_dir_all(claude.join("projects")).unwrap();
    let _roots = pretend_claude_roots(vec![claude]);
    former_token_in_lineage(&fixture, "lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let arrived = registry.clone();
    super::super::revive::act_once("fresh-mark-before-locks", move || {
        write_former_switch_journal(&arrived, "lane", &["journal-1"]);
    });
    super::super::revive::fail_once("fresh-mark-before-locks");
    let report = restore(
        &fixture.client,
        &registry,
        &ScriptedHost::new(),
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("a fresh start was refused"),
        "{report}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1", "journal-1"]),
        "the refusal missed the journal that arrived after its plan: {report}"
    );
    assert!(
        row.get("orphan_custody_generation").is_none(),
        "the plan's token claimed a journal it never saw: {report}"
    );
    assert_eq!(row["orphan_custody_display_unbound"], true, "{report}");
    assert!(row.get("orphan_custody_consumable").is_none(), "{report}");
    assert_eq!(carry_ids(&carry), json!(["old-1"]));
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
}

#[test]
fn standing_damage_beyond_the_carry_reaches_the_replayed_report() {
    // #3437 review: the standing reader fell back from a journal list
    // it couldn't read without saying so, and a record nothing could
    // load contributed silence. An excluded or refused agent doesn't
    // block completion, so both rows used to land clean-looking in a
    // report every later run replays.
    let fixture = Fixture::new();
    let excluded = dead_named(&fixture, "excluded-lane");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "excluded-lane", &excluded.token, &["old-9"]);
    let revives = registry.join(".revives");
    agent::create_private_directory(&revives, "revive journal directory", false, false).unwrap();
    fs::write(revives.join("stray"), "not a journal\n").unwrap();
    prior_partial_report(
        &fixture,
        Value::Null,
        json!([{"name": "excluded-lane", "action": "revived", "pane_id": excluded.pane_id,
                "orphan_custody_unrestored": ["old-2"]}]),
    );
    let host = ScriptedHost::new();
    let restore_config = RestoreConfig {
        exclude: vec!["excluded-lane".to_owned()],
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "excluded-lane");
    assert_eq!(row["action"], "excluded", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-2", "old-9"]),
        "the record fallback stopped naming its carry: {report}"
    );
    let warnings = row["warnings"].to_string();
    assert!(
        warnings.contains("may stand unnamed")
            && warnings.contains("unexpected entry in revive journal directory"),
        "the journal list's damage went unnamed: {report}"
    );
    assert_eq!(warnings.matches("may stand unnamed").count(), 1, "{report}");
    assert_eq!(carry_ids(&carry), json!(["old-9"]));
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");

    // No journal answers for a corrupt record, and parsing a token
    // out of it wouldn't be honest, so the warning is the whole
    // custody report this lane gets.
    let fixture = Fixture::new();
    let broken = dead_named(&fixture, "broken");
    let registry = fixture.root.join("registry");
    let carry = super::unrestored_carry(&registry, "broken", &broken.token, &["old-8"]);
    fs::write(registry.join("agents/broken/agent.json"), "{ not json\n").unwrap();
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let row = agent_row(&report, "broken");
    assert_eq!(row["action"], "refused", "{report}");
    assert!(
        row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("cannot derive"),
        "{report}"
    );
    assert!(
        row.get("orphan_custody_unrestored").is_none() && !row.to_string().contains("old-8"),
        "a corrupt record invented ids: {report}"
    );
    assert!(
        row["warnings"].to_string().contains("may stand unnamed"),
        "the record's damage read as a clean queue: {report}"
    );
    assert_eq!(carry_ids(&carry), json!(["old-8"]));
    let again = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert!(
        agent_row(&again, "broken")["warnings"]
            .to_string()
            .contains("may stand unnamed"),
        "{again}"
    );
}

#[test]
fn early_unit_failure_dry_run_and_certificate_gate_keep_todays_rules() {
    // #1975: a failed early start is a row only, a dry run starts
    // nothing, and a failed certificate still gets both attempts.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    host.answer("start bridge.service", 1, "", "bridge refused\n");
    let registry = fixture.root.join("registry");
    let restore_config = RestoreConfig {
        early_units: vec!["bridge.service".to_owned()],
        units: vec!["late.service".to_owned()],
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["early_units"][0]["action"], "failed", "{report}");
    assert_eq!(report["early_units"][0]["detail"], "bridge refused");
    assert_eq!(agent_row(&report, "lane")["action"], "revived", "{report}");
    assert_eq!(report["units"][0]["action"], "started", "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(restore_exit_code(&report, false), 0, "{report}");

    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let restore_config = RestoreConfig {
        early_units: vec!["bridge.service".to_owned()],
        units: vec!["bridge.service".to_owned(), "late.service".to_owned()],
        ..config(&fixture, None)
    };
    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    // A name in both lists is attempted in both: restore does not
    // deduplicate its start lists.
    assert_eq!(
        dry["early_units"],
        json!([{"unit": "bridge.service", "action": "start", "dry_run": true}])
    );
    assert_eq!(dry["units"][0]["unit"], "bridge.service", "{dry}");
    assert_eq!(dry["units"][1]["unit"], "late.service", "{dry}");
    assert!(dry["units"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["action"] == "start" && row["dry_run"] == true));
    assert!(
        host.commands()
            .iter()
            .all(|command| !command.contains("systemctl")),
        "{:?}",
        host.commands()
    );

    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let restore_config = RestoreConfig {
        early_units: vec!["bridge.service".to_owned()],
        units: vec!["late.service".to_owned()],
        certificate_file: Some(fixture.root.join("missing-cert.pem")),
        certificate_wait_seconds: Some(0),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["certificate"]["present"], false, "{report}");
    assert!(report["agents"]
        .as_array()
        .is_none_or(|rows| rows.is_empty()));
    assert_eq!(report["early_units"][0]["action"], "started", "{report}");
    assert_eq!(report["units"][0]["action"], "started", "{report}");
    assert_eq!(report["complete"], false, "{report}");
}

#[test]
fn write_agents_apply_preserves_early_units() {
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join("restore.json"),
        json!({
            "schema": "agentctl-restore/v1",
            "early_units": ["bridge.service"],
            "units": ["late.service"],
        })
        .to_string(),
    )
    .unwrap();
    let written = crate::restore::spec_write_agents(&fixture.client, &registry, true).unwrap();
    assert_eq!(written["action"], "written", "{written}");
    let loaded = RestoreConfig::load(&registry).unwrap();
    assert_eq!(loaded.early_units, ["bridge.service"]);
    assert_eq!(loaded.units, ["late.service"]);
}

#[test]
fn write_agents_refuses_a_config_it_cant_reread_and_keeps_a_valid_edit() {
    // #3437 review: the re-read after the census turned every
    // refusal into absence, then atomically replaced the file
    // with schema, coordinator and agents — `exclude`, units and
    // unknown keys gone, in a command whose initial load had
    // judged the file strict. The hook swaps the file at the
    // census itself, so no timing is involved. The pipe leg's
    // hang is covered on a thread beside the document helper;
    // this test is about what the command writes.
    use std::os::unix::fs::FileTypeExt;

    for shape in ["pipe", "dangling", "invalid", "gone", "edited"] {
        let fixture = Fixture::new();
        dead_agent(&fixture);
        let registry = fixture.root.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let path = registry.join("restore.json");
        fs::write(
            &path,
            json!({"schema": "agentctl-restore/v1",
                   "exclude": ["held-lane"],
                   "units": ["bridge.service"],
                   "future_key": {"kept": true}})
            .to_string(),
        )
        .unwrap();
        let swapped = path.clone();
        let done = std::sync::atomic::AtomicBool::new(false);
        *fixture.client.on_panes.lock().unwrap() = Some(Box::new(move || {
            if done.swap(true, Ordering::Relaxed) {
                return;
            }
            fs::remove_file(&swapped).unwrap();
            match shape {
                "pipe" => crate::restore::pipe_at(&swapped),
                "dangling" => {
                    std::os::unix::fs::symlink(swapped.with_file_name("gone"), &swapped).unwrap();
                }
                "invalid" => fs::write(&swapped, "{ not json").unwrap(),
                "gone" => {}
                _ => fs::write(
                    &swapped,
                    json!({"schema": "agentctl-restore/v1",
                           "exclude": ["held-lane", "other-lane"],
                           "units": ["bridge.service"],
                           "future_key": {"kept": true}})
                    .to_string(),
                )
                .unwrap(),
            }
        }));
        let result = crate::restore::spec_write_agents(&fixture.client, &registry, true);
        if shape == "edited" {
            let written = result.unwrap();
            assert_eq!(written["action"], "written", "{written}");
            let document: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(document["agents"], json!(["lane"]), "{document}");
            assert_eq!(document["exclude"], json!(["held-lane", "other-lane"]));
            assert_eq!(document["units"], json!(["bridge.service"]));
            assert_eq!(document["future_key"], json!({"kept": true}));
            continue;
        }
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("restore.json"),
            "{shape} didn't refuse by name: {error}"
        );
        match shape {
            "pipe" => assert!(
                fs::symlink_metadata(&path).unwrap().file_type().is_fifo(),
                "the pipe was overwritten"
            ),
            "dangling" => assert!(
                fs::symlink_metadata(&path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "the dangling link was overwritten"
            ),
            "invalid" => assert_eq!(fs::read(&path).unwrap(), b"{ not json"),
            _ => assert!(!path.exists(), "a disappeared file was recreated"),
        }
    }
}

#[test]
fn watch_checks_an_early_unit_once() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = RestoreConfig {
        early_units: vec!["bridge.service".to_owned()],
        units: vec!["bridge.service".to_owned()],
        ..config(&fixture, None)
    };
    script_unit_states(&host, "bridge.service", &["active"]);
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let units: Vec<&Value> = findings
        .iter()
        .filter(|row| row["check"] == "unit")
        .collect();
    assert_eq!(units.len(), 1, "{findings:?}");
    assert_eq!(units[0]["subject"], "bridge.service");
    assert_eq!(units[0]["ok"], true, "{units:?}");
}

#[test]
fn restore_carries_settings_the_profile_gained_after_launch() {
    // #1928: restore revives through the same profile rebuild as revive,
    // so a lane launched before its profile gained `--settings` comes
    // back carrying it, and the report names the flag, never its value.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    let path = directory.join("profiles.json");
    agent::atomic_json(
        &path,
        &json!({"schema":"agentctl-profiles/v1","profiles":{
            "claude-recovery": {"harness":"claude","mode":"interactive","model":"opus",
                "argv":["--dangerously-skip-permissions"], "env":{}}
        }}),
    )
    .unwrap();
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("claude-recovery".to_owned()),
                model: Some("opus".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("lane").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(old.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    let mut profiles_doc = agent::read_private_json(&path).unwrap();
    profiles_doc["profiles"]["claude-recovery"]["argv"] = json!([
        "--dangerously-skip-permissions",
        "--settings",
        "/private/lane-settings.json"
    ]);
    agent::atomic_json(&path, &profiles_doc).unwrap();
    let host = ScriptedHost::new();
    let restore_config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &restore_config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(
        row["profile_refresh"]["flags"],
        json!(["--settings"]),
        "{row}"
    );
    assert!(!row["profile_refresh"].to_string().contains("lane-settings"));
    let new = fixture.manager().load("lane").unwrap();
    assert!(new
        .arguments
        .windows(2)
        .any(|pair| pair == ["--settings", "/private/lane-settings.json"]));
}

#[test]
fn restore_default_report_lives_under_the_registry_in_its_own_subdirectory() {
    // #975 boot-restore-retry: with no report_dir configured, the per-boot
    // report defaults to a registry subdirectory, so the boot evidence
    // sits with the registry it describes and two registries on one host
    // cannot overwrite each other's same-boot report. #1359: that
    // subdirectory is REGISTRY/restore/reports/, outside agents/.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let document = json!({"schema": "agentctl-restore/v1", "startup_delay_seconds": 0});
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    let config = RestoreConfig::load(&registry).unwrap();
    assert!(config.report_dir.is_none());
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["complete"], true, "{report}");
    let path = registry
        .join("restore")
        .join("reports")
        .join(format!("{BOOT}.json"));
    assert_eq!(
        report["report"].as_str().unwrap(),
        path.to_str().unwrap(),
        "{report}"
    );
    assert_eq!(
        crate::restore::read_report(&path).unwrap()["complete"],
        true
    );
    let again = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(again["action"], "already-restored");
}

/// A stopped headless agent whose record names viewer tab `tab`
/// (#2214 fixture): stopped, so restore never tries to revive the lane
/// itself — only its viewer is in play.
fn headless_viewer_agent(fixture: &Fixture, name: &str, tab: &str) {
    fixture
        .client
        .allow_close_tab
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start_headless(
            name,
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let mut record = manager.load(name).unwrap();
    record.lifecycle = "stopped".to_owned();
    manager.save(&record).unwrap();
    manager
        .set_viewer_tab_kind(name, Some(tab.to_owned()), Some("console"))
        .unwrap();
}

fn viewer_row<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["headless_viewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no headless_viewers row for {name}: {report}"))
}

fn push_viewer_pane(fixture: &Fixture, pane: &str, tab: &str, agent: &str) {
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: pane.to_owned(),
        tab_id: tab.to_owned(),
        workspace_id: "w1".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(tab.to_owned(), agent.to_owned());
}

#[test]
fn restore_dry_run_reports_a_dead_headless_viewer_and_a_real_restore_recreates_it_in_place() {
    // #2214, the issue's reboot shape at restore level: the recorded
    // console tab holds an idle shell. The dry run reports it dead and
    // types nothing; the real restore starts the console in that same
    // tab, the record still names it, and no harness process is started.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let config = config(&fixture, None);
    headless_viewer_agent(&fixture, "viewerlane", "w1:t9");
    push_viewer_pane(&fixture, "w1:p9", "w1:t9", "viewerlane");
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let mut dry = options(None);
    dry.dry_run = true;
    let report = restore(&fixture.client, &registry, &host, &config, &dry).unwrap();
    let row = viewer_row(&report, "viewerlane");
    assert_eq!(row["state"], "dead", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t9");
    assert!(
        row["reason"].as_str().unwrap().contains("idle shell"),
        "{row}"
    );
    assert!(
        fixture.client.viewer_commands.lock().unwrap().is_empty(),
        "a dry run types nothing"
    );
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let row = viewer_row(&report, "viewerlane");
    assert_eq!(row["state"], "recreated", "{row}");
    assert_eq!(row["viewer_tab_id"], "w1:t9", "the recorded tab is reused");
    let commands = fixture.client.viewer_commands.lock().unwrap();
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert_eq!(commands[0].0, "w1:p9");
    assert!(
        commands[0].1.contains(" console viewerlane"),
        "{commands:?}"
    );
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    let record = fixture.manager().load("viewerlane").unwrap();
    assert_eq!(record.viewer_tab().as_deref(), Some("w1:t9"));
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    // The scripted host saw no unit or wrapper start for the viewer:
    // every command it ran belongs to the restore's own bookkeeping.
    assert!(
        !host
            .commands()
            .iter()
            .any(|call| call.contains("run-headless")),
        "{:?}",
        host.commands()
    );
}

#[test]
fn restore_recreates_a_missing_headless_viewer_tab_and_names_a_stale_wrapper_snapshot() {
    // #2214: the recorded tab is gone, so the ensure path creates a
    // console tab and records it; and the agent's wrapper unit provably
    // runs a pre-ensure snapshot (its binary's capabilities carry no
    // viewer marker), so the row names the refresh command.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let config = config(&fixture, None);
    headless_viewer_agent(&fixture, "viewerlane", "w1:t9");
    let host = ScriptedHost::new();
    host.answer(
        "systemctl --user show agentctl-headless-viewerlane.service",
        0,
        "/old/snapshots/0123456789ab/bin/agentctl --registry /reg run-headless viewerlane\n",
        "",
    );
    host.answer(
        "/old/snapshots/0123456789ab/bin/agentctl capabilities",
        0,
        "{\"headless\": {\"commands\": [\"run-headless\"]}}",
        "",
    );
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let row = viewer_row(&report, "viewerlane");
    assert_eq!(row["state"], "recreated", "{row}");
    assert_ne!(row["viewer_tab_id"], "w1:t9");
    assert_eq!(row["wrapper_snapshot"], "stale", "{row}");
    assert!(
        row["refresh_command"]
            .as_str()
            .unwrap()
            .contains("services refresh"),
        "{row}"
    );
    let record = fixture.manager().load("viewerlane").unwrap();
    assert_eq!(
        record.viewer_tab().as_deref(),
        row["viewer_tab_id"].as_str()
    );
    assert_eq!(record.viewer_kind().as_deref(), Some("console"));
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
}

#[test]
fn restore_reports_carry_the_registry_identity() {
    // #2218: every report restore writes records which registry it
    // belongs to, so a reader that finds the report outside the registry
    // (the legacy shared directory) can prove it is this registry's.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let document = json!({"schema": "agentctl-restore/v1", "startup_delay_seconds": 0});
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    let config = RestoreConfig::load(&registry).unwrap();
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let canonical = fs::canonicalize(&registry).unwrap();
    assert_eq!(
        report["registry_id"],
        json!(crate::restore::team_key(&registry)),
        "{report}"
    );
    assert_eq!(
        report["registry_path"],
        json!(canonical.display().to_string()),
        "{report}"
    );
    let path = registry
        .join("restore")
        .join("reports")
        .join(format!("{BOOT}.json"));
    let written = crate::restore::read_report(&path).unwrap();
    assert_eq!(written["registry_id"], report["registry_id"]);
    assert_eq!(written["registry_path"], report["registry_path"]);
}

/// Kill the revived `lane` again, as a user-manager restart would (#1405).
fn kill_lane_again(fixture: &Fixture) {
    let record = fixture.manager().load("lane").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
}

#[test]
fn restore_manager_restart_same_boot_runs_for_real_and_then_replays_the_new_epoch() {
    // #1405 restore-epoch-manager-restart: same boot id, new user-manager
    // identity, completed report from the earlier epoch. The rerun must
    // restore for real, and only a rerun in the new epoch may replay.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let first = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(first["complete"], true, "{first}");
    assert_eq!(first["epoch"]["boot_id"], BOOT, "{first}");
    assert_eq!(
        first["epoch"]["user_manager"], "invocation:manager-a",
        "{first}"
    );
    assert_eq!(agent_row(&first, "lane")["action"], "revived", "{first}");
    assert_eq!(
        first["im_back"]["catch_up"][0]["message_id"], "restore-catchup-11111111-fbf4ca933315-lane",
        "{first}"
    );

    kill_lane_again(&fixture);
    host.restart_manager("invocation:manager-b");
    let second = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_ne!(second["action"], "already-restored", "{second}");
    assert_ne!(second["replayed"], true, "{second}");
    assert_eq!(second["restart_detected"], true, "{second}");
    assert_eq!(second["manager_restart_detected"], true, "{second}");
    assert_eq!(
        second["epoch"]["user_manager"], "invocation:manager-b",
        "{second}"
    );
    assert_eq!(
        second["previous_epoch"]["user_manager"], "invocation:manager-a",
        "{second}"
    );
    assert_eq!(agent_row(&second, "lane")["action"], "revived", "{second}");
    assert_eq!(second["complete"], true, "{second}");
    // #3039: the new epoch's catch-up is its own message, queued for
    // real rather than answered by the earlier epoch's item.
    assert_eq!(
        second["im_back"]["catch_up"][0]["message_id"],
        "restore-catchup-11111111-a1b7e5850f72-lane",
        "{second}"
    );
    assert_eq!(
        second["im_back"]["catch_up"][0]["action"], "queued",
        "{second}"
    );
    assert_eq!(
        second["im_back"]["catch_up"][0]["outcome"], "pending",
        "{second}"
    );
    assert!(
        fixture
            .manager()
            .pending_prompts("lane")
            .unwrap()
            .iter()
            .any(|(id, _)| id == "restore-catchup-11111111-a1b7e5850f72-lane"),
        "{second}"
    );

    let third = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(third["action"], "already-restored", "{third}");
    assert_eq!(third["replayed"], true, "{third}");
    assert_eq!(
        third["replayed_epoch"]["user_manager"], "invocation:manager-b",
        "{third}"
    );
    assert_eq!(third["replayed_report"], second["report"], "{third}");
    assert_eq!(third["agents"], second["agents"], "{third}");
}

#[test]
fn restore_report_without_an_epoch_is_not_replayed_under_a_known_manager() {
    // #1405: a report recorded before epochs were written (the incident
    // shape) cannot prove it belongs to this manager, so it is not
    // replayed; the run restores for real and records the epoch.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let first = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(first["complete"], true, "{first}");
    let path = fixture.root.join("reports").join(format!("{BOOT}.json"));
    let mut recorded = crate::restore::read_report(&path).unwrap();
    recorded.as_object_mut().unwrap().remove("epoch");
    fs::write(&path, recorded.to_string()).unwrap();

    kill_lane_again(&fixture);
    let second = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_ne!(second["action"], "already-restored", "{second}");
    assert_eq!(second["manager_restart_detected"], true, "{second}");
    assert_eq!(agent_row(&second, "lane")["action"], "revived", "{second}");
}

#[test]
fn restore_replays_a_report_left_under_agents_and_migrates_it_out() {
    // #1359 restore-report-under-agents: a completed report at either old
    // location still counts in its epoch, and --migrate-reports moves it
    // to REGISTRY/restore/reports/ (dry run first, never overwriting).
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let document = json!({"schema": "agentctl-restore/v1", "startup_delay_seconds": 0});
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    let config = RestoreConfig::load(&registry).unwrap();
    let first = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(first["complete"], true, "{first}");
    let current = registry
        .join("restore")
        .join("reports")
        .join(format!("{BOOT}.json"));
    assert!(current.is_file(), "{first}");
    // An older build's copy of the same report, under agents/.
    let legacy = registry
        .join("agents")
        .join("restore-reports")
        .join(format!("{BOOT}.json"));
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::rename(&current, &legacy).unwrap();

    let replay = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(replay["action"], "already-restored", "{replay}");
    assert_eq!(
        replay["replayed_report"],
        json!(legacy.display().to_string()),
        "{replay}"
    );

    let dry = crate::restore::migrate_reports(&registry, &config, false).unwrap();
    assert_eq!(
        dry["would_move"],
        json!([legacy.display().to_string()]),
        "{dry}"
    );
    assert!(legacy.is_file(), "a dry run moves nothing: {dry}");
    let applied = crate::restore::migrate_reports(&registry, &config, true).unwrap();
    assert_eq!(
        applied["moved"],
        json!([legacy.display().to_string()]),
        "{applied}"
    );
    assert!(current.is_file() && !legacy.exists(), "{applied}");
    let again = crate::restore::migrate_reports(&registry, &config, true).unwrap();
    assert_eq!(again["moved"], json!([]), "{again}");
    // A same-named legacy report is kept, never overwritten.
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::write(&legacy, "{\"complete\": false}").unwrap();
    let kept = crate::restore::migrate_reports(&registry, &config, true).unwrap();
    assert_eq!(kept["moved"], json!([]), "{kept}");
    assert_eq!(
        kept["kept"][0]["path"],
        json!(legacy.display().to_string()),
        "{kept}"
    );
    assert_eq!(
        crate::restore::read_report(&current).unwrap()["complete"],
        true
    );
}

#[test]
fn restore_early_failure_still_writes_a_partial_report() {
    // #975: a restore that cannot even list the registry must still leave
    // its evidence in the report file; at boot the journal may be the only
    // other record and it may be unreadable. The partial report never
    // counts as complete, so a retry still runs the restore.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    // `agents` as a regular file makes listing the registry fail.
    fs::write(registry.join("agents"), "not a directory").unwrap();
    let document = json!({"schema": "agentctl-restore/v1"});
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    let config = RestoreConfig::load(&registry).unwrap();
    assert!(restore(&fixture.client, &registry, &host, &config, &options(None)).is_err());
    let path = registry
        .join("restore")
        .join("reports")
        .join(format!("{BOOT}.json"));
    let partial = crate::restore::read_report(&path).expect("a partial report was written");
    assert_eq!(partial["complete"], false, "{partial}");
    assert!(
        partial["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "{partial}"
    );
}

#[test]
fn restore_refuses_an_ambiguous_muse_lane_per_lane_and_carries_on() {
    // #948 conditions 1, 2 and 4: one dead Muse lane has no recorded
    // session and the store holds two for its cwd, so its row refuses
    // naming every candidate and the remedies; the other lane revives;
    // the summary names the refused lane. A dry run lists the same
    // refusal first and changes nothing.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let store = fixture.root.join("data/muse");
    crate::subagents::revive::MUSE_STORE_ROOT.with(|cell| *cell.borrow_mut() = Some(store.clone()));
    for id in [
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "cccccccc-cccc-cccc-cccc-cccccccccccc",
    ] {
        let dir = store.join("sessions/2026/11/06").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("session.jsonl"),
            format!(
                "{{\"cwd\":\"{}\",\"text\":\"fix the flaky shard\"}}\n",
                fixture.root.display()
            ),
        )
        .unwrap();
    }
    let dead = |fixture: &Fixture, name: &str, harness: &str| {
        fixture
            .manager()
            .start(
                name,
                &fixture.root,
                StartOptions {
                    harness: harness.to_owned(),
                    harness_args: match harness {
                        "claude" => vec!["--dangerously-skip-permissions".to_owned()],
                        "codex" => vec!["--yolo".to_owned()],
                        _ => vec!["--approval-mode=never".to_owned()],
                    },
                    ..StartOptions::default()
                },
            )
            .unwrap();
        let record = fixture.manager().load(name).unwrap();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(record.pane_id.clone().unwrap());
        fixture.client.started.store(false, Ordering::Relaxed);
    };
    dead(&fixture, "lane", "muse");
    // The lane that carries on is a Codex lane whose session Herdr
    // reported at start, the shape restore already revives.
    fixture.client.report_session.store(true, Ordering::Relaxed);
    dead(&fixture, "other", "codex");
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");

    let dry = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &RestoreOptions {
            dry_run: true,
            ..options(None)
        },
    )
    .unwrap();
    let dry_row = dry["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "lane")
        .unwrap_or_else(|| panic!("no dry-run row for lane: {dry}"));
    assert_eq!(dry_row["action"], "refused", "{dry}");
    assert!(
        dry_row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"),
        "{dry_row}"
    );

    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    crate::subagents::revive::MUSE_STORE_ROOT.with(|cell| *cell.borrow_mut() = None);
    let rows = report["agents"].as_array().unwrap();
    let lane = rows.iter().find(|row| row["name"] == "lane").unwrap();
    assert_eq!(lane["action"], "refused", "{report}");
    let reason = lane["reason"].as_str().unwrap_or_default();
    for needle in [
        "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
        "cccccccc-cccc-cccc-cccc-cccccccccccc",
        "last activity",
        "fix the flaky shard",
        "bind-session lane",
        "anchor lane --replace --session-id",
    ] {
        assert!(reason.contains(needle), "{needle} missing from: {reason}");
    }
    let other = rows.iter().find(|row| row["name"] == "other").unwrap();
    assert_eq!(other["action"], "revived", "{report}");
    assert_eq!(report["refused"], 1, "{report}");
    assert_eq!(report["refused_lanes"], json!(["lane"]), "{report}");
    assert_eq!(report["complete"], true, "{report}");

    // #1132: a non-force rerun in the same boot replays the recorded
    // refusal instead of reading as a fresh success.
    let again = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(again["action"], "already-restored", "{again}");
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(again["complete"], true, "{again}");
    assert_eq!(again["refused"], 1, "{again}");
    assert_eq!(again["refused_lanes"], json!(["lane"]), "{again}");
    assert_eq!(again["would_complete"], false, "{again}");
    assert_eq!(again["agents"], report["agents"], "{again}");
    assert_eq!(again["coordinator"], report["coordinator"], "{again}");
    assert_eq!(again["report"], report["report"], "{again}");
    let again_lane = again["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "lane")
        .unwrap_or_else(|| panic!("no replayed row for lane: {again}"));
    assert_eq!(again_lane["action"], "refused", "{again}");
    assert!(
        again_lane["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"),
        "{again_lane}"
    );
}

#[test]
fn restore_exit_code_follows_the_recorded_run() {
    // #1132: no already-restored shortcut to 0; the class is the recorded
    // run's (74 for a completed run with refused lanes, #948).
    for (report, dry_run, expected) in [
        (json!({"complete": true, "refused": 0}), false, 0),
        (json!({"complete": true, "refused": 2}), false, 74),
        (
            json!({"action": "already-restored", "replayed": true, "complete": true, "refused": 1}),
            false,
            74,
        ),
        (
            json!({"action": "already-restored", "replayed": true, "complete": true, "refused": 0}),
            false,
            0,
        ),
        (json!({"complete": false, "refused": 0}), false, 75),
        (json!({"complete": false, "refused": 1}), false, 75),
        (json!({}), false, 75),
        (json!({"complete": false, "refused": 1}), true, 0),
        (json!({"complete": true, "refused": 1}), true, 0),
    ] {
        assert_eq!(
            restore_exit_code(&report, dry_run),
            expected,
            "{report} dry_run={dry_run}"
        );
    }
}

#[test]
fn restore_queues_a_catch_up_for_each_revived_agent_without_blocking() {
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["action"], "revived", "{report}");
    let catch_up = &report["im_back"]["catch_up"];
    assert_eq!(catch_up.as_array().unwrap().len(), 1, "{report}");
    assert_eq!(catch_up[0]["name"], "lane");
    assert_eq!(catch_up[0]["action"], "queued");
    assert_eq!(catch_up[0]["outcome"], "pending");
    // The prompt is durable in the lane's queue under its epoch ID (#3039), and says
    // to continue.
    let queue = fixture.manager().queue("lane").unwrap();
    let prompts = agent::queued_prompts(&queue).unwrap();
    assert_eq!(
        prompts,
        ["restore-catchup-11111111-fbf4ca933315-lane"],
        "{prompts:?}"
    );
    // #1372: superseded kinds queue in inbox.v2/, which current drainers read.
    let item: Value = serde_json::from_slice(
        &fs::read(
            queue
                .join("inbox.v2")
                .join("restore-catchup-11111111-fbf4ca933315-lane.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(item["text"].as_str().unwrap().contains("continue where"));
    // No coordinator was configured, so no bridge summary was posted.
    assert_eq!(report["im_back"]["bridges"], json!([]));
}

#[test]
fn restore_reports_queued_delivered_and_archived_counts_per_agent() {
    // #1413: the restore report lists, per agent, how many queued items were delivered
    // and archived, so #1416 team-restore-verify can check nothing was archived undelivered.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let queue_root = fixture.manager().queue("lane").unwrap();
    agent::create_private_directory(&queue_root.join("inbox"), "test queue lane", true, false)
        .unwrap();
    agent::create_private_directory(&queue_root.join("inbox.v2"), "test queue lane", true, false)
        .unwrap();
    agent::atomic_json(
        &queue_root.join("inbox/queued-1.json"),
        // Queued moments ago: inside the registry's pending bound (#2874).
        &json!({"id": "queued-1", "text": "first queued",
                "queued_at": agent_queue::queue::unix_seconds() - 10.0}),
    )
    .unwrap();
    agent::atomic_json(
        &queue_root.join("inbox.v2/queued-expired.json"),
        &json!({"id": "queued-expired", "text": "too late", "queued_at": 101.0, "not_after": 1}),
    )
    .unwrap();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["action"], "revived", "{report}");
    assert_eq!(
        report["agents"][0]["queued_delivered"],
        json!(1),
        "{report}"
    );
    assert_eq!(report["agents"][0]["queued_archived"], json!(1), "{report}");
}

#[test]
fn watch_types_a_queued_prompt_and_reports_a_stale_one() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("task".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    // A queue-only prompt sits pending until a drain types it (#804).
    fixture
        .manager()
        .queue_identified(
            "lane",
            "queued while idle",
            None,
            None,
            Some("watch-drain-1"),
        )
        .unwrap();
    assert_eq!(fixture.manager().pending_prompts("lane").unwrap().len(), 1);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    // One watch pass drains with the product's bounded send
    // deadline, so under full-width contention for the pane lock a
    // pass can leave the prompt pending for the next pass to type —
    // by design. The condition is that repeated passes type it; the
    // guard only reports a hang.
    let drain_until = std::time::Instant::now() + Duration::from_secs(180);
    let findings = loop {
        let findings = watch_once(
            &fixture.client,
            &registry,
            &host,
            &config,
            &WatchOptions {
                agent_watch_state_dir: None,
                interval: Duration::from_secs(60),
                once: true,
                check_only: false,
                wrkslots: None,
                state_dir: None,
                queue_stale: Duration::from_secs(600),
            },
            &mut Default::default(),
            &mut Default::default(),
            &mut Default::default(),
        );
        if fixture
            .manager()
            .pending_prompts("lane")
            .unwrap()
            .is_empty()
            || std::time::Instant::now() >= drain_until
        {
            break findings;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let queue = findings.iter().find(|row| row["check"] == "queue").unwrap();
    assert_eq!(queue["subject"], "lane", "{findings:?}");
    assert_eq!(queue["ok"], true, "{findings:?}");
    assert!(
        fixture
            .manager()
            .pending_prompts("lane")
            .unwrap()
            .is_empty(),
        "the pass typed the queued prompt"
    );
    // Check-only reports an old prompt as stale, naming the agent, and types nothing.
    fixture
        .manager()
        .queue_identified("lane", "queued long ago", None, None, Some("watch-stale-1"))
        .unwrap();
    let findings = watch_once(
        &fixture.client,
        &registry,
        &host,
        &config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: true,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::ZERO,
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let queue = findings.iter().find(|row| row["check"] == "queue").unwrap();
    assert_eq!(queue["ok"], false, "{findings:?}");
    assert!(
        queue["detail"].as_str().unwrap().contains("oldest"),
        "{findings:?}"
    );
    assert_eq!(
        fixture.manager().pending_prompts("lane").unwrap().len(),
        1,
        "check-only typed nothing"
    );
}

#[test]
fn a_second_boots_catch_up_supersedes_the_first_boots_undelivered_one() {
    // #1372 chat-stale-prompt-wedges-inbox: a restore prompt left undelivered
    // must not stack across boots; the newer boot replaces it untyped (#1156).
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                brief: Some("task".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let registry = fixture.root.join("registry");
    let config = config(&fixture, None);
    let report = json!({"agents": [{"name": "lane", "action": "revived"}]});
    let managerless = |boot: &str| RestoreEpoch {
        boot_id: boot.to_owned(),
        user_manager: None,
    };
    let first = crate::restore_notice::after_restore(
        &fixture.client,
        &registry,
        &config,
        &report,
        None,
        &managerless("boot-aaaaaaaa"),
    );
    assert_eq!(first["catch_up"][0]["action"], "queued", "{first}");
    assert_eq!(fixture.manager().pending_prompts("lane").unwrap().len(), 1);
    let second = crate::restore_notice::after_restore(
        &fixture.client,
        &registry,
        &config,
        &report,
        None,
        &managerless("boot-bbbbbbbb"),
    );
    assert_eq!(second["catch_up"][0]["action"], "queued", "{second}");
    let pending = fixture.manager().pending_prompts("lane").unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "restore-catchup-boot-bbb-lane");
}

/// This boot under one user manager (#3039).
fn epoch_of(manager: &str) -> RestoreEpoch {
    RestoreEpoch {
        boot_id: BOOT.to_owned(),
        user_manager: Some(manager.to_owned()),
    }
}

/// One live agent in `registry`, for the after-restore queues: the
/// [`dead_named`] start, without the kill.
fn live_named(fixture: &Fixture, registry: &Path, name: &str) {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    ManagedAgents::new(&fixture.client, registry)
        .unwrap()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some(format!("{name}-conversation")),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
}

fn queued_text(queue: &Path, message_id: &str) -> String {
    let item: Value = serde_json::from_slice(
        &fs::read(queue.join("inbox.v2").join(format!("{message_id}.json"))).unwrap(),
    )
    .unwrap();
    item["text"].as_str().unwrap().to_owned()
}

/// File a queued item under `state`, with `fields` stamped on it.
fn file_queue_item(queue: &Path, message_id: &str, state: &str, fields: &Value) {
    let from = queue.join("inbox.v2").join(format!("{message_id}.json"));
    let mut item: Value = serde_json::from_slice(&fs::read(&from).unwrap()).unwrap();
    for (key, value) in fields.as_object().unwrap() {
        item[key] = value.clone();
    }
    agent::create_private_directory(&queue.join(state), "test queue lane", true, false).unwrap();
    fs::write(
        queue.join(state).join(format!("{message_id}.json")),
        item.to_string(),
    )
    .unwrap();
    fs::remove_file(&from).unwrap();
}

#[test]
fn a_manager_restart_bridge_notice_is_not_answered_by_the_earlier_epoch() {
    // #3039: the bridge queue is not archived by the coordinator's
    // revive, so a pending earlier summary is superseded by the new
    // epoch's text and a delivered one never answers for it.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let bridge = fixture.root.join("bridge-registry");
    live_named(&fixture, &bridge, "bridge-coordinator");
    let config = RestoreConfig {
        also_registered: vec![crate::restore::AlsoRegistered {
            unknown: Default::default(),
            registry: bridge.clone(),
            name: "bridge-coordinator".to_owned(),
        }],
        ..config(&fixture, None)
    };
    let report = json!({"agents": []});
    let queue = ManagedAgents::new(&fixture.client, &bridge)
        .unwrap()
        .queue("bridge-coordinator")
        .unwrap();
    let post = |manager: &str, summary: &str| {
        crate::restore_notice::after_restore(
            &fixture.client,
            &registry,
            &config,
            &report,
            Some(summary),
            &epoch_of(manager),
        )
    };
    let first = post("invocation:manager-a", "epoch a summary");
    assert_eq!(
        first["bridges"][0]["message_id"],
        "restore-imback-11111111-fbf4ca933315-bridge-coordinator",
        "{first}"
    );
    assert_eq!(first["bridges"][0]["action"], "queued", "{first}");
    let second = post("invocation:manager-b", "epoch b summary");
    let second_id = "restore-imback-11111111-a1b7e5850f72-bridge-coordinator";
    assert_eq!(second["bridges"][0]["message_id"], second_id, "{second}");
    assert_eq!(second["bridges"][0]["outcome"], "pending", "{second}");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), [second_id]);
    assert!(queued_text(&queue, second_id).contains("epoch b summary"));
    // The same epoch again queues nothing new and keeps its text.
    let again = post("invocation:manager-b", "epoch b rewritten");
    assert_eq!(again["bridges"][0]["message_id"], second_id, "{again}");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), [second_id]);
    assert!(queued_text(&queue, second_id).contains("epoch b summary"));
    // Delivered, it still cannot answer for the next epoch.
    file_queue_item(&queue, second_id, "processed", &json!({}));
    let third = post("invocation:manager-c", "epoch c summary");
    let third_id = third["bridges"][0]["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(third_id, second_id, "{third}");
    assert_eq!(third["bridges"][0]["action"], "queued", "{third}");
    assert_eq!(third["bridges"][0]["outcome"], "pending", "{third}");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), [third_id.as_str()]);
    assert!(queued_text(&queue, &third_id).contains("epoch c summary"));
}

#[test]
fn a_manager_restart_brief_and_fresh_catch_up_carry_the_new_facts() {
    // #3039: a pending brief is superseded by the new epoch's finish
    // time, a same-epoch rerun is already-queued, and a fresh lane's
    // catch-up names the user manager, not the host.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    live_named(&fixture, &registry, "lane");
    let config = RestoreConfig {
        resume_brief: Some("Brief {{  agent  }} finished {{finished_at}}".to_owned()),
        ..config(&fixture, None)
    };
    let queue = fixture.manager().queue("lane").unwrap();
    let report = |finished: u64, action: &str| {
        json!({
            "boot_id": BOOT, "boot_time": 10, "finished_at": finished,
            "report": "/reports/boot.json", "restart_detected": true,
            "manager_restart_detected": finished > 20,
            "agents": [{"name": "lane", "action": action}],
        })
    };
    let first = crate::restore_notice::resume_briefs(
        &fixture.client,
        &registry,
        &config,
        &report(20, "revived"),
        &epoch_of("invocation:manager-a"),
    );
    assert_eq!(first[0]["action"], "queued", "{first}");
    let second = crate::restore_notice::resume_briefs(
        &fixture.client,
        &registry,
        &config,
        &report(30, "revived-fresh"),
        &epoch_of("invocation:manager-b"),
    );
    let brief_id = "restore-brief-11111111-a1b7e5850f72-lane";
    assert_eq!(second[0]["message_id"], brief_id, "{second}");
    assert_eq!(second[0]["action"], "queued", "{second}");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), [brief_id]);
    assert!(queued_text(&queue, brief_id).contains("Brief lane finished 30"));
    let again = crate::restore_notice::resume_briefs(
        &fixture.client,
        &registry,
        &config,
        &report(40, "revived-fresh"),
        &epoch_of("invocation:manager-b"),
    );
    assert_eq!(again[0]["action"], "already-queued", "{again}");
    assert!(queued_text(&queue, brief_id).contains("finished 30"));
    let catch_up = crate::restore_notice::after_restore(
        &fixture.client,
        &registry,
        &config,
        &report(30, "revived-fresh"),
        None,
        &epoch_of("invocation:manager-b"),
    );
    let catch_up_id = "restore-catchup-11111111-a1b7e5850f72-lane";
    assert_eq!(
        catch_up["catch_up"][0]["message_id"], catch_up_id,
        "{catch_up}"
    );
    let text = queued_text(&queue, catch_up_id);
    assert!(text.contains("after the user manager restarted"), "{text}");
    assert!(!text.contains("host restarted"), "{text}");
    assert!(text.contains("started fresh"), "{text}");
}

#[test]
fn a_failed_or_cancelled_brief_is_refused_never_already_queued() {
    // #3039: the receipt's state decides, so the coordinator counts
    // a lane whose brief failed or was set aside as unbriefed.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    live_named(&fixture, &registry, "lane");
    live_named(&fixture, &registry, "lane-b");
    let config = RestoreConfig {
        resume_brief: Some("Brief {{agent}}".to_owned()),
        ..config(&fixture, None)
    };
    let report = json!({
        "boot_id": BOOT, "finished_at": 20, "report": "/reports/boot.json",
        "agents": [
            {"name": "lane", "action": "revived"},
            {"name": "lane-b", "action": "promoted"},
        ],
    });
    let epoch = epoch_of("invocation:manager-a");
    let first =
        crate::restore_notice::resume_briefs(&fixture.client, &registry, &config, &report, &epoch);
    assert_eq!(first[0]["action"], "queued", "{first}");
    assert_eq!(first[1]["action"], "queued", "{first}");
    file_queue_item(
        &fixture.manager().queue("lane").unwrap(),
        first[0]["message_id"].as_str().unwrap(),
        "failed",
        &json!({"delivery_error": "pane gone"}),
    );
    file_queue_item(
        &fixture.manager().queue("lane-b").unwrap(),
        first[1]["message_id"].as_str().unwrap(),
        "cancelled",
        &json!({"cancel_reason": "expired", "cancel_detail": "never typed"}),
    );
    let again =
        crate::restore_notice::resume_briefs(&fixture.client, &registry, &config, &report, &epoch);
    assert_eq!(again[0]["action"], "refused", "{again}");
    assert!(
        again[0]["reason"]
            .as_str()
            .unwrap()
            .contains("already failed: pane gone"),
        "{again}"
    );
    assert_eq!(again[1]["action"], "refused", "{again}");
    assert!(
        again[1]["reason"]
            .as_str()
            .unwrap()
            .contains("already cancelled: never typed"),
        "{again}"
    );
}

#[test]
fn restore_dry_run_changes_nothing_and_reads_slot_warnings() {
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let before = fs::read(registry.join("agents/lane/agent.json")).unwrap();
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &RestoreOptions {
            dry_run: true,
            ..options(Some("/opt/wrkslots"))
        },
    )
    .unwrap();
    assert_eq!(report["agents"][0]["action"], "revive");
    assert_eq!(report["complete"], false);
    assert_eq!(report["would_complete"], true);
    assert!(host.commands().is_empty());
    assert_eq!(
        fs::read(registry.join("agents/lane/agent.json")).unwrap(),
        before
    );
    assert!(!fixture.root.join("reports").exists());

    host.answer(
        "image status",
        0,
        "",
        "wrkslots: WARNING: slot image not mounted: lane.img: device busy\n",
    );
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["slot_images"]["action"], "failed");
    assert_eq!(
        report["slot_images"]["warnings"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn restore_refuses_an_unregistered_coordinator_and_stays_incomplete() {
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let config = config(&fixture, Some("coordinator"));
    let registry = fixture.root.join("registry");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["coordinator"]["action"], "refused");
    assert_eq!(report["complete"], false);
    assert_eq!(report["notice"], Value::Null);
    assert_eq!(report["agents"][0]["action"], "revived");
}

#[test]
fn restore_configuration_is_strict() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    for document in [
        json!({"schema": "agentctl-restore/v2"}),
        json!({"schema": "agentctl-restore/v1", "units": ["--now"]}),
        json!({"schema": "agentctl-restore/v1", "units": ["a b.service"]}),
        json!({"schema": "agentctl-restore/v1", "also_registered": [{"registry": "relative", "name": "x"}]}),
        json!({"schema": "agentctl-restore/v1", "timers": [{"unit": "tick.service", "max_age_seconds": 60}]}),
    ] {
        fs::write(registry.join("restore.json"), document.to_string()).unwrap();
        assert!(RestoreConfig::load(&registry).is_err(), "{document}");
    }
    // An unknown key, as a newer agentctl may write, is warned about and ignored, at the top and
    // inside a nested entry (#809 chat-bridge-json-forward-compat).
    for document in [
        json!({"schema": "agentctl-restore/v1", "unknown": true}),
        json!({"schema": "agentctl-restore/v1", "also_registered": [{"registry": "/r", "name": "x", "unknown": true}]}),
    ] {
        fs::write(registry.join("restore.json"), document.to_string()).unwrap();
        assert!(RestoreConfig::load(&registry).is_ok(), "{document}");
    }
    fs::remove_file(registry.join("restore.json")).unwrap();
    assert_eq!(
        RestoreConfig::load(&registry)
            .unwrap()
            .startup_delay_seconds,
        20
    );
}

#[test]
fn watch_restarts_a_timer_that_never_fires_and_starts_its_service_when_needed() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let host = ScriptedHost::new();
    let never = "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=infinity\nLastTriggerUSec=@1990000000\n";
    let fresh = "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n";
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        never,
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        never,
        "",
    );
    for _ in 0..2 {
        host.answer(
            "show observer.timer --timestamp=unix -p SubState",
            0,
            "SubState=waiting\n",
            "",
        );
    }
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        fresh,
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    // Twice: exit 78 is judged before the repair (#3094), and the
    // repaired timer's service is checked again after it.
    for _ in 0..2 {
        host.answer(
            "show observer.service",
            0,
            "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
            "",
        );
    }
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        fresh,
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=\n",
        "",
    );
    let config = RestoreConfig {
        timers: vec![
            TimerWatch {
                unknown: Default::default(),
                unit: "observer.timer".to_owned(),
                max_age_seconds: 1800,
                repair_stopped: false,
            },
            TimerWatch {
                unknown: Default::default(),
                unit: "tick.timer".to_owned(),
                max_age_seconds: 1800,
                repair_stopped: false,
            },
        ],
        ..config(&fixture, None)
    };
    let findings = watch_once(
        &fixture.client,
        &registry,
        &host,
        &RestoreConfig {
            units: Vec::new(),
            ..config
        },
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: Some(fixture.root.join("watch")),
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let timers = findings
        .iter()
        .filter(|row| row["check"] == "timer")
        .collect::<Vec<_>>();
    assert_eq!(timers.len(), 2);
    assert_eq!(timers[0]["ok"], true, "{findings:?}");
    assert_eq!(
        timers[0]["repair"]["actions"],
        json!([
            "systemctl --user restart observer.timer",
            "systemctl --user start observer.service"
        ])
    );
    assert_eq!(timers[1]["ok"], true);
    assert_eq!(timers[1]["repair"], Value::Null);
    assert!(findings
        .iter()
        .any(|row| row["check"] == "herdr" && row["ok"] == true));
}

/// One `watch_once` pass over `config` sharing a timer-repair cooldown map (#961)
/// and a stopped-timer report set (#1277).
fn timer_pass(
    fixture: &Fixture,
    host: &ScriptedHost,
    config: &RestoreConfig,
    repaired: &mut std::collections::BTreeMap<String, f64>,
    stopped_noted: &mut std::collections::BTreeSet<String>,
) -> Vec<Value> {
    watch_once(
        &fixture.client,
        &fixture.root.join("registry"),
        host,
        config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        repaired,
        stopped_noted,
        &mut Default::default(),
    )
}

fn timer_row(findings: &[Value]) -> &Value {
    findings.iter().find(|row| row["check"] == "timer").unwrap()
}

#[test]
fn watch_leaves_a_monotonic_timer_alone_when_its_service_ran_recently() {
    // #961: LastTriggerUSec is ancient, but the service succeeded a minute ago, so the
    // timer is keeping its schedule and must not be restarted or started.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1990000000\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainExitTimestamp=@1999999940\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let findings = timer_pass(
        &fixture,
        &host,
        &timer_config(&fixture, "observer.timer"),
        &mut Default::default(),
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], true, "{findings:?}");
    assert_eq!(timer["detail"], "keeps its schedule");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_starts_a_stale_monotonic_timers_service_once_then_holds_the_cooldown() {
    // #961: the stale timer gets one service start, never a timer restart, and a second
    // pass inside the window reports the cooldown instead of starting it again.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let stale_timer = "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1990000000\n";
    let stale_service = "ActiveState=inactive\nResult=success\nExecMainExitTimestamp=@1999994600\n";
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        stale_timer,
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer("show observer.service", 0, stale_service, "");
    // No second Triggers answer for the repair (#1422): the problem
    // carries the service timer_problem resolved.
    // The recheck after the start: the timer now reads fresh and its service is healthy.
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let config = timer_config(&fixture, "observer.timer");
    let mut repaired = Default::default();
    let findings = timer_pass(
        &fixture,
        &host,
        &config,
        &mut repaired,
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], true, "{findings:?}");
    assert_eq!(
        timer["repair"]["actions"],
        json!(["systemctl --user start observer.service"])
    );
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .contains("last succeeded 5400 seconds ago"),
        "{timer}"
    );
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("restart observer.timer")),
        "{:?}",
        host.commands()
    );

    // Second pass, still stale, inside the cooldown window: no second start.
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        stale_timer,
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer("show observer.service", 0, stale_service, "");
    let findings = timer_pass(
        &fixture,
        &host,
        &config,
        &mut repaired,
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], false, "{findings:?}");
    assert_eq!(timer["cooldown"], true, "{timer}");
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .contains("repair on cooldown"),
        "{timer}"
    );
    assert_eq!(
        host.commands()
            .iter()
            .filter(|command| command.contains("start observer.service"))
            .count(),
        1,
        "{:?}",
        host.commands()
    );
    // Triggers once per problem plus the fresh recheck's service
    // check (#1422): the repair re-queries nothing.
    assert_eq!(
        host.commands()
            .iter()
            .filter(|command| command.contains("-p Triggers"))
            .count(),
        3,
        "{:?}",
        host.commands()
    );
}

#[test]
fn watch_starts_a_never_run_timers_service_exactly_once() {
    // #961 add (a): no successful run on record at all still earns one service start.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=\nExecMainExitTimestamp=\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let findings = timer_pass(
        &fixture,
        &host,
        &timer_config(&fixture, "observer.timer"),
        &mut Default::default(),
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], true, "{findings:?}");
    assert_eq!(
        timer["repair"]["actions"],
        json!(["systemctl --user start observer.service"])
    );
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .contains("no successful run on record"),
        "{timer}"
    );
}

#[test]
fn watch_still_repairs_a_stale_calendar_timer() {
    // A calendar timer stale by the service clock is repaired (with a service start),
    // never silently ignored because freshness moved to the service.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=@2000001000\nNextElapseUSecMonotonic=\nLastTriggerUSec=@1990000000\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainExitTimestamp=@1999994600\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=@2000001000\nNextElapseUSecMonotonic=\nLastTriggerUSec=@1999999990\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let findings = timer_pass(
        &fixture,
        &host,
        &timer_config(&fixture, "observer.timer"),
        &mut Default::default(),
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], true, "{findings:?}");
    assert_eq!(
        timer["repair"]["actions"],
        json!(["systemctl --user start observer.service"])
    );
}

#[test]
fn watch_reports_a_failed_service_without_repairing_a_stale_timer() {
    // A stale trigger plus a failed service is a report, never a start or restart.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1990000000\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=failed\nResult=exit-code\nExecMainExitTimestamp=@1999994600\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=failed\nResult=exit-code\nExecMainStatus=1\n",
        "",
    );
    let findings = timer_pass(
        &fixture,
        &host,
        &timer_config(&fixture, "observer.timer"),
        &mut Default::default(),
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], false, "{findings:?}");
    assert_eq!(
        timer["detail"],
        "observer.service failed on its last run (Result=exit-code, exit status 1)"
    );
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_reports_a_failed_unit_it_cannot_start() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let host = ScriptedHost::new();
    host.answer("show bridge.service", 0, "ActiveState=failed\n", "");
    host.answer("show bridge.service", 0, "ActiveState=failed\n", "");
    host.answer(
        "show bridge.service",
        0,
        "Result=exit-code\nExecMainStatus=1\n",
        "",
    );
    host.answer(
        "start bridge.service",
        1,
        "",
        "Job failed: start-limit-hit\n",
    );
    host.answer("show bridge.service", 0, "ActiveState=failed\n", "");
    let findings = watch_once(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let unit = findings.iter().find(|row| row["check"] == "unit").unwrap();
    assert_eq!(unit["ok"], false);
    assert!(unit["detail"].as_str().unwrap().contains("start-limit-hit"));
    assert!(host
        .commands()
        .contains(&"systemctl --user reset-failed bridge.service".to_owned()));
}

#[test]
fn restore_revives_the_coordinator_first_re_registers_it_and_queues_one_notice() {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "coordinator",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let coordinator = fixture.manager().load("coordinator").unwrap();
    // A chat bridge keeps its own registry, where the coordinator is an adopted record.
    let bridge = fixture.root.join("bridge-registry");
    let label = fixture
        .client
        .workspace_label(coordinator.workspace_id.as_deref().unwrap())
        .unwrap();
    ManagedAgents::new(&fixture.client, &bridge)
        .unwrap()
        .adopt(
            "bridge-coordinator",
            AdoptOptions {
                pane_id: coordinator.pane_id.clone().unwrap(),
                expected_workspace: label,
                cwd: fixture.root.clone(),
                harness: "claude".to_owned(),
                session: None,
                record_edges: true,
                profile: None,
            },
        )
        .unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(coordinator.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        also_registered: vec![crate::restore::AlsoRegistered {
            unknown: Default::default(),
            registry: bridge.clone(),
            name: "bridge-coordinator".to_owned(),
        }],
        ..config(&fixture, Some("coordinator"))
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    let pane = report["coordinator"]["pane_id"].clone();
    assert_ne!(pane, json!(coordinator.pane_id));
    assert_eq!(
        report["also_registered"][0]["action"], "adopted",
        "{report}"
    );
    let bridged = ManagedAgents::new(&fixture.client, &bridge)
        .unwrap()
        .load("bridge-coordinator")
        .unwrap();
    assert_eq!(json!(bridged.pane_id), pane);
    assert_eq!(report["complete"], true);
    assert_eq!(
        report["notice"]["message_id"],
        "restore-11111111-fbf4ca933315"
    );
    let text = fixture.client.runs.lock().unwrap().join("\n");
    assert!(
        text.contains(
            "[agentctl restore] The host restarted: boot 11111111-2222-3333-4444-555555555555"
        ),
        "{text}"
    );
    assert!(text.contains("Revived: coordinator ->"), "{text}");
    assert!(
        text.contains("Session crons and background shells did not survive"),
        "{text}"
    );
    assert_eq!(report["restart_detected"], true);
}

#[test]
fn watch_tells_a_live_coordinator_once_an_hour_about_what_it_could_not_repair() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "coordinator",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let registry = fixture.root.join("registry");
    let host = ScriptedHost::new();
    for _ in 0..2 {
        host.answer("show bridge.service", 0, "ActiveState=failed\n", "");
        host.answer("show bridge.service", 0, "ActiveState=failed\n", "");
        host.answer(
            "show bridge.service",
            0,
            "Result=exit-code\nExecMainStatus=1\n",
            "",
        );
        host.answer("start bridge.service", 1, "", "Job failed\n");
        host.answer("show bridge.service", 0, "ActiveState=failed\n", "");
    }
    let config = config(&fixture, Some("coordinator"));
    let options = WatchOptions {
        agent_watch_state_dir: None,
        interval: Duration::from_secs(60),
        once: true,
        check_only: false,
        wrkslots: None,
        state_dir: Some(fixture.root.join("watch")),
        queue_stale: Duration::from_secs(600),
    };
    let first =
        crate::restore::watch(&fixture.client, &registry, &host, &config, &options, None).unwrap();
    assert_eq!(first["ok"], false);
    assert_eq!(first["notice"]["sent"], true, "{first}");
    let sent = fixture.client.runs.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].contains("[agentctl watch]") && sent[0].contains("unit bridge.service"),
        "{sent:?}"
    );
    assert!(fixture.root.join("watch/health.json").is_file());
    // #1900: a pass start is recorded for the services progress proof.
    let progress: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.root.join("watch/pass-progress.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(progress["schema"], "agentctl-watch-progress/v1");
    assert!(progress["pass_started_at"].as_f64().unwrap_or(0.0) > 0.0);
    host.sleep(Duration::from_secs(600));
    let second =
        crate::restore::watch(&fixture.client, &registry, &host, &config, &options, None).unwrap();
    assert_eq!(second["notice"]["sent"], false);
    assert_eq!(
        fixture.client.runs.lock().unwrap().len(),
        1,
        "no repeat within the hour"
    );
}

#[test]
fn watch_reports_a_timer_whose_service_fails_on_every_run_without_restarting_it() {
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let host = ScriptedHost::new();
    let fresh = "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n";
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        fresh,
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=failed\nResult=exit-code\nExecMainStatus=1\n",
        "",
    );
    let config = RestoreConfig {
        units: Vec::new(),
        timers: vec![TimerWatch {
            unknown: Default::default(),
            unit: "observer.timer".to_owned(),
            max_age_seconds: 1800,
            repair_stopped: false,
        }],
        ..config(&fixture, None)
    };
    let findings = watch_once(
        &fixture.client,
        &registry,
        &host,
        &config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], false);
    assert_eq!(
        timer["detail"],
        "observer.service failed on its last run (Result=exit-code, exit status 1)"
    );
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains(" restart ") || command.contains(" start ")),
        "{:?}",
        host.commands()
    );
}

#[test]
fn restore_leaves_excluded_records_alone_and_never_excludes_the_coordinator() {
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        exclude: vec!["lane".to_owned()],
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["action"], "excluded");
    assert_eq!(report["refused"], 0);
    assert_eq!(report["complete"], true);
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
    fs::write(
        registry.join("restore.json"),
        json!({"schema": "agentctl-restore/v1", "coordinator": "lead", "exclude": ["lead"]})
            .to_string(),
    )
    .unwrap();
    assert!(RestoreConfig::load(&registry).is_err());
}

#[test]
fn restore_reports_a_herdr_version_mismatch() {
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    host.answer("--version", 0, "herdr 9.9.9", "");
    let registry = fixture.root.join("registry");
    let mut opts = options(None);
    opts.herdr_bin = PathBuf::from("/fake/herdr");
    let config = RestoreConfig {
        herdr_version: Some("8.0.0".to_owned()),
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &opts).unwrap();
    assert_eq!(report["herdr_version"]["ok"], false);
    assert_eq!(report["herdr_version"]["expected"], "8.0.0");
    assert_eq!(report["herdr_version"]["observed"], "herdr 9.9.9");
}

#[test]
fn write_agents_keeps_a_launch_failed_record_whose_pane_is_alive_and_refuses_apply() {
    let fixture = Fixture::new();
    let mut record = dead_agent(&fixture);
    record.lifecycle = "launch_failed".to_owned();
    fixture.manager().save(&record).unwrap();
    let registry = fixture.root.join("registry");
    let _config = config(&fixture, None);
    let preview = crate::restore::spec_write_agents(&fixture.client, &registry, false).unwrap();
    assert_eq!(preview["after"], json!(["lane"]), "{preview}");
    assert_eq!(preview["mismatches"][0]["name"], "lane");
    let error = crate::restore::spec_write_agents(&fixture.client, &registry, true)
        .expect_err("apply must refuse");
    assert!(error.to_string().contains("mismatch"), "{error}");
    // Resolving the record lets apply write only the agents key.
    record.lifecycle = "running".to_owned();
    fixture.manager().save(&record).unwrap();
    let written = crate::restore::spec_write_agents(&fixture.client, &registry, true).unwrap();
    assert_eq!(written["action"], "written");
}

#[test]
fn restore_dry_run_refuses_a_busy_restore_lock_by_name() {
    // #2893: a diagnostic never parks behind a hung restore. The holder is
    // a plain file, so no held-lock registry can make the dry run's try
    // re-entrant; unfixed, this case parks by design rather than failing.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = config(&fixture, None);
    let holder = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(registry.join(".restore.lock"))
        .unwrap();
    FileExt::lock_exclusive(&holder).unwrap();
    let mut opts = options(None);
    opts.dry_run = true;
    let before = host.now();
    let error = restore(&fixture.client, &registry, &host, &config, &opts)
        .expect_err("a dry run must refuse a busy restore lock");
    assert_eq!(
        error.to_string(),
        "restore already running: restore lock is busy; a dry run never waits for it, \
         retry after the active restore finishes"
    );
    assert_eq!(error.exit_code(), 75);
    assert!(host.commands().is_empty(), "{:?}", host.commands());
    assert_eq!(host.now(), before, "the scripted clock must not move");
    let path = fixture.root.join("reports").join(format!("{BOOT}.json"));
    assert!(!path.exists(), "a refused dry run writes no report");

    // The same dry run on a free lock succeeds, so the refusal above was
    // contention, not a broken registry. Unlock explicitly, as the guard
    // in restore does, so a child between fork and exec cannot hold it.
    FileExt::unlock(&holder).unwrap();
    drop(holder);
    let report = restore(&fixture.client, &registry, &host, &config, &opts).unwrap();
    assert_eq!(report["dry_run"], true, "{report}");
    assert_eq!(report["herdr"]["ready"], true, "{report}");
    assert!(!path.exists(), "a dry run writes no report");
}

#[test]
fn restore_dry_run_samples_an_absent_herdr_once() {
    // #2893: the configured interval is a real run's wait, not a
    // diagnostic's. The scripted clock only moves when the code sleeps, so
    // an unchanged clock is the deterministic proof; unfixed, it moves by
    // the 300-second default. A configured unit shows a dry run that
    // started it in the recorded commands. Two recorded viewers, so a
    // gate that samples once but then proves each viewer against the
    // down Herdr — a pane query and a `systemctl show` per viewer —
    // cannot hide behind an empty registry.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        herdr_unit: Some("herdr-server.service".to_owned()),
        ..config(&fixture, None)
    };
    headless_viewer_agent(&fixture, "viewer-a", "w1:t9");
    headless_viewer_agent(&fixture, "viewer-b", "w1:t10");
    assert_eq!(config.herdr_wait_seconds, 300);
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let mut opts = options(None);
    opts.dry_run = true;
    let before = host.now();
    let panes_before = fixture.client.panes_calls.load(Ordering::Relaxed);
    let report = restore(&fixture.client, &registry, &host, &config, &opts).unwrap();
    assert_eq!(report["herdr"]["ready"], false, "{report}");
    assert!(
        report["herdr"]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("pane query failed")),
        "{report}"
    );
    assert_eq!(report["herdr"]["waited_seconds"], 0.0, "{report}");
    assert!(report["herdr"]["started_unit"].is_null(), "{report}");
    assert_eq!(host.now(), before, "a dry run must not sleep out the wait");
    assert_eq!(
        fixture.client.panes_calls.load(Ordering::Relaxed) - panes_before,
        1,
        "the readiness gate's sample is the only pane query, viewers included"
    );
    // No unit started, and no stale-wrapper `systemctl show` per viewer.
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("systemctl")),
        "{:?}",
        host.commands()
    );
    assert_eq!(
        report["headless_viewers"].as_array().unwrap().len(),
        2,
        "{report}"
    );
    for (name, tab) in [("viewer-a", "w1:t9"), ("viewer-b", "w1:t10")] {
        let row = viewer_row(&report, name);
        assert_eq!(row["state"], "unproven", "{row}");
        assert_eq!(row["viewer_tab_id"], tab, "{row}");
        assert_eq!(row["reason"], report["herdr"]["detail"], "{row}");
        assert!(row["wrapper_snapshot"].is_null(), "{row}");
        assert!(row["refresh_command"].is_null(), "{row}");
    }
    assert_eq!(report["complete"], false, "{report}");
    // The sampled absence, not a prediction: a real run might still start
    // the unit and succeed.
    assert_eq!(report["would_complete"], false, "{report}");
}

#[test]
fn restore_without_the_certificate_revives_nothing_and_names_the_fetch() {
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        certificate_file: Some(fixture.root.join("missing-cert.pem")),
        certificate_fetch: Some("fetch-cert --user".to_owned()),
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["certificate"]["present"], false);
    assert_eq!(report["certificate"]["remedy"], "fetch-cert --user");
    assert_eq!(report["complete"], false);
    assert!(report["agents"]
        .as_array()
        .is_none_or(|rows| rows.is_empty()));
}

/// A host that writes the certificate file on its second sleep, as a
/// renewal landing moments after the boot unit starts would.
struct CertHost {
    inner: ScriptedHost,
    certificate: PathBuf,
    sleeps: Cell<u32>,
}

impl Host for CertHost {
    fn boot_id(&self) -> crate::subagents::Result<String> {
        self.inner.boot_id()
    }
    fn boot_time(&self) -> Option<u64> {
        self.inner.boot_time()
    }
    fn now(&self) -> f64 {
        self.inner.now()
    }
    fn sleep(&self, duration: Duration) {
        self.sleeps.set(self.sleeps.get() + 1);
        if self.sleeps.get() == 2 {
            fs::write(
                &self.certificate,
                crate::credentials::fixtures::GENERALIZED_TIME_CERTIFICATE,
            )
            .unwrap();
        }
        self.inner.sleep(duration);
    }
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> CommandOutcome {
        self.inner.run(argv, cwd, timeout)
    }
}

#[test]
fn restore_waits_for_the_certificate_and_then_revives() {
    // #1137: the certificate renewed moments after boot must not burn the
    // boot's one attempt; restore waits bounded, then revives.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let certificate = fixture.root.join("user-cert.pem");
    let host = CertHost {
        inner: ScriptedHost::new(),
        certificate: certificate.clone(),
        sleeps: Cell::new(0),
    };
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        certificate_file: Some(certificate),
        certificate_fetch: Some("fetch-cert --user".to_owned()),
        certificate_wait_seconds: Some(30),
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["certificate"]["present"], true, "{report}");
    assert_eq!(report["certificate"]["valid"], true, "{report}");
    assert_eq!(report["certificate"]["waited_seconds"], 4.0, "{report}");
    assert_eq!(report["agents"][0]["action"], "revived", "{report}");
    assert_eq!(report["complete"], true, "{report}");
}

#[test]
fn restore_refuses_an_expired_certificate_and_revives_nothing() {
    // #1137: existence is not enough; an expired certificate revives
    // nothing and the report says why. The fixture certificate expired in
    // 2026, well before the scripted host's 2033 clock.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let certificate = fixture.root.join("expired-cert.pem");
    fs::write(
        &certificate,
        crate::credentials::fixtures::UTC_TIME_CERTIFICATE,
    )
    .unwrap();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        certificate_file: Some(certificate),
        certificate_wait_seconds: Some(0),
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["certificate"]["present"], true, "{report}");
    assert_eq!(report["certificate"]["valid"], false, "{report}");
    assert_eq!(
        report["certificate"]["detail"], "certificate expired",
        "{report}"
    );
    assert_eq!(report["complete"], false, "{report}");
    assert!(report["agents"]
        .as_array()
        .is_none_or(|rows| rows.is_empty()));
}

/// A host that closes every pane on its first sleep (the post-launch
/// startup delay), as a harness dying on first use would present.
/// Only the first sleep kills (#3437 review), and the user manager
/// comes from the inner host, so a retry on this same host stays in
/// the epoch the incomplete report was written under instead of
/// reading as a manager restart.
struct KillOnSleepHost<'a> {
    inner: ScriptedHost,
    client: &'a Fake,
    killed: Cell<bool>,
}

impl Host for KillOnSleepHost<'_> {
    fn boot_id(&self) -> crate::subagents::Result<String> {
        self.inner.boot_id()
    }
    fn user_manager_id(&self) -> Option<String> {
        self.inner.user_manager_id()
    }
    fn boot_time(&self) -> Option<u64> {
        self.inner.boot_time()
    }
    fn now(&self) -> f64 {
        self.inner.now()
    }
    fn sleep(&self, duration: Duration) {
        if !self.killed.replace(true) {
            let panes: Vec<String> = self
                .client
                .panes
                .lock()
                .unwrap()
                .iter()
                .map(|pane| pane.pane_id.clone())
                .collect();
            self.client.herdr_closed.lock().unwrap().extend(panes);
        }
        self.inner.sleep(duration);
    }
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> CommandOutcome {
        self.inner.run(argv, cwd, timeout)
    }
}

#[test]
fn restore_reports_a_lane_that_died_right_after_launch_and_stays_incomplete() {
    // #1137: started is judged again before the boot is called restored;
    // a lane whose runtime is already gone must not read as revived.
    let fixture = Fixture::new();
    let _old = dead_agent(&fixture);
    let host = KillOnSleepHost {
        inner: ScriptedHost::new(),
        client: &fixture.client,
        killed: Cell::new(false),
    };
    let registry = fixture.root.join("registry");
    let config = config(&fixture, None);
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(
        report["agents"][0]["action"], "died-after-launch",
        "{report}"
    );
    assert_eq!(report["agents"][0]["disposition"], "failed", "{report}");
    assert_eq!(report["complete"], false, "{report}");
    // The boot did not complete, so a rerun is a fresh attempt, never
    // already-restored. Its own outcome depends on the (closed) panes.
    let again = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_ne!(again["action"], "already-restored", "{again}");
}

#[test]
fn restore_with_a_desired_agents_list_leaves_unlisted_records_retired() {
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        agents: Some(vec!["someone-else".to_owned()]),
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["action"], "excluded");
    assert_eq!(
        report["agents"][0]["reason"],
        "not listed in restore.json agents (desired state)"
    );
    // #1129: an explicit agents list is a pin, and the report names it.
    assert_eq!(report["desired_state_source"], "pinned-list", "{report}");
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
}

#[test]
fn restore_without_an_agents_key_derives_the_records_running_at_shutdown() {
    // #1129 restore-registry-derived: no agents key means every record
    // that was running at shutdown, coordinator first; a stopped record
    // is reported skipped and never revived.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    dead_named(&fixture, "alpha");
    let mut beta = dead_named(&fixture, "beta");
    beta.lifecycle = "stopped".to_owned();
    fixture.manager().save(&beta).unwrap();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = config(&fixture, Some("lead"));
    assert!(config.agents.is_none());
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(
        report["desired_state_source"], "registry-derived",
        "{report}"
    );
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    assert_eq!(agent_row(&report, "alpha")["action"], "revived", "{report}");
    let beta_row = agent_row(&report, "beta");
    assert_eq!(beta_row["action"], "skipped", "{report}");
    assert!(
        beta_row["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("registry-derived"),
        "{beta_row}"
    );
    assert_eq!(fixture.manager().load("beta").unwrap().token, beta.token);
    assert_eq!(report["refused"], 0, "{report}");
}

#[test]
fn restore_derived_exclude_wins_over_a_running_record() {
    // #1129: exclude is the only hand-kept control in derived mode.
    let fixture = Fixture::new();
    let old = dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        exclude: vec!["lane".to_owned()],
        ..config(&fixture, None)
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(
        report["desired_state_source"], "registry-derived",
        "{report}"
    );
    assert_eq!(agent_row(&report, "lane")["action"], "excluded", "{report}");
    assert_eq!(fixture.manager().load("lane").unwrap().token, old.token);
}

/// A boxed lane whose launch timed out while its harness came up: restore
/// promotes it, which needs no slot relaunch (#1130, as the boxed test).
fn promotable_slotted(fixture: &Fixture, name: &str, slot: &str) -> AgentRecord {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some(format!("{name}-conversation")),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = fixture.manager().load(name).unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.harness_identity = None;
    record.anchor_rule = None;
    record.terminal_id = None;
    record.session_agent = None;
    record.session_value = None;
    record.slot = Some(slot.to_owned());
    record.slot_project = Some(fixture.root.display().to_string());
    record.slot_isolation = Some("userns".to_owned());
    record.launch_spec = None;
    fixture.manager().save(&record).unwrap();
    record
}

/// A slotted lane whose recorded working directory is a real slot
/// directory under the project, with an Eden state dir when `eden`.
fn slotted_with_slot_dir(fixture: &Fixture, name: &str, slot: &str, eden: bool) {
    promotable_slotted(fixture, name, slot);
    let dir = fixture.root.join("worktrees").join(slot);
    fs::create_dir_all(&dir).unwrap();
    if eden {
        fs::create_dir_all(dir.join(".eden-state")).unwrap();
    }
    let mut record = fixture.manager().load(name).unwrap();
    record.cwd = dir.display().to_string();
    fixture.manager().save(&record).unwrap();
}

fn script_slot_transfer(host: &ScriptedHost, slot: &str, agent: &str) {
    script_slot_transfer_owned_by(host, slot, agent, None);
}

/// The same row naming `owner`, queued twice: a bind reads it before
/// the transfer and again before it unholds (#3328 review), and a
/// lane that's already back is read at the hold and at the release.
fn script_slot_transfer_owned_by(host: &ScriptedHost, slot: &str, agent: &str, owner: Option<u64>) {
    let status = json!({"active": [{
        "slot": slot, "agent": agent, "generation": 3,
        "hold_reason": format!("reboot: agent {agent} waits for agentctl restore"),
        "owner": owner.map(|pid| json!({"pid": pid})),
        "owner_state": if owner.is_some() { "live" } else { "indeterminate" },
    }]})
    .to_string();
    for _ in 0..2 {
        host.answer(
            &format!("status --slot {slot} --format json"),
            0,
            &status,
            "",
        );
    }
}

#[test]
fn restore_refuses_a_slot_lane_whose_bind_is_missing_and_revives_the_rest() {
    // #1130 D3: an image-backed slot whose bind mount is gone after the
    // reboot must not revive into the bare mount-point directory; the
    // non-slot coordinator and lanes still come back.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    dead_agent(&fixture);
    let slotted = promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (mounted)\n"),
        "",
    );
    host.answer("findmnt", 1, "", "");
    let registry = fixture.root.join("registry");
    // No revive runs past the refused bind (#3437 review), so the
    // row has to name the standing set itself.
    super::unrestored_carry(&registry, "slotted", &slotted.token, &["old-1"]);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("lead")),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    assert_eq!(agent_row(&report, "lane")["action"], "revived", "{report}");
    let row = agent_row(&report, "slotted");
    assert_eq!(row["action"], "refused", "{report}");
    let reason = row["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("bind") && reason.contains("slotted-slot"),
        "{row}"
    );
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "a slot-bind refusal named nothing: {report}"
    );
    assert!(
        carry_at(&registry, &slotted.token).is_file(),
        "a refused lane's carry was consumed"
    );
    assert_eq!(
        fixture.manager().load("slotted").unwrap().token,
        slotted.token
    );
    assert_eq!(report["refused"], 1, "{report}");
    assert_eq!(restore_exit_code(&report, false), 74, "{report}");
}

#[test]
fn restore_promotes_and_transfers_a_slot_lane_whose_bind_is_present() {
    // #1130: with the bind verified, the lane revives and the slot owner
    // moves to the revived harness in the same run.
    let fixture = Fixture::new();
    let slotted = promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    // Real wrkslots reports a usable mounted image as phase `ready`.
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    // A promote runs no revive (#3437 review), so its row names the
    // standing set and its carry stays for whoever finishes it.
    super::unrestored_carry(&registry, "slotted", &slotted.token, &["old-1"]);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let row = agent_row(&report, "slotted");
    assert_eq!(row["action"], "promoted", "{report}");
    assert_eq!(row["slot_bind"]["action"], "verified", "{report}");
    assert_eq!(row["slot_owner"]["action"], "transferred", "{report}");
    assert_eq!(
        row["orphan_custody_unrestored"],
        json!(["old-1"]),
        "a promoted row named nothing: {report}"
    );
    assert_eq!(report["complete"], true, "{report}");
    assert!(
        carry_at(&registry, &slotted.token).is_file(),
        "a promotion consumed a carry no revive had published"
    );
    let commands = host.commands();
    let findmnt = commands.iter().position(|c| c.contains("findmnt")).unwrap();
    let transfer = commands
        .iter()
        .position(|c| c.contains("transfer-owner"))
        .unwrap();
    assert!(
        findmnt < transfer,
        "bind verified before transfer: {commands:?}"
    );
    assert_eq!(report["refused"], 0, "{report}");
}

/// A dead slotted lane recorded under `project`, working in `location` (#2089).
fn slotted_in_project(fixture: &Fixture, name: &str, slot: &str, project: &Path, _location: &Path) {
    // A promotable slotted lane, as in the other bind tests: its
    // recorded cwd stays the fixture root the fake pane reports, so
    // only the recorded slot project moves to `project`.
    promotable_slotted(fixture, name, slot);
    let mut record = fixture.manager().load(name).unwrap();
    record.slot_project = Some(project.display().to_string());
    fixture.manager().save(&record).unwrap();
}

/// Two lanes, one per project: script each project's image status by cwd (#2089).
fn two_project_fixture() -> (Fixture, PathBuf, PathBuf, PathBuf) {
    let fixture = Fixture::new();
    let project_a = fixture.root.clone();
    let project_b = fixture.root.join("project-b");
    fs::create_dir_all(&project_b).unwrap();
    let location_a = project_a.clone();
    let location_b = project_a.clone();
    slotted_in_project(&fixture, "alpha", "slot-a", &project_a, &location_a);
    slotted_in_project(&fixture, "beta", "slot-b", &project_b, &location_b);
    (fixture, project_a, project_b, location_b)
}

fn script_findmnt(host: &ScriptedHost, location: &Path) {
    host.answer(
        &format!("findmnt -n -o TARGET,SOURCE {}", location.display()),
        0,
        &format!("{} /dev/loop0\n", location.display()),
        "",
    );
}

#[test]
fn restore_remounts_every_project_and_revives_both_lanes() {
    // #2089: one image-status run per project, each in its own project;
    // `slot_images` is still the restore project's row alone.
    let (fixture, project_a, project_b, location_b) = two_project_fixture();
    let location_a = project_a.clone();
    let host = ScriptedHost::new();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        0,
        &format!("work/slot-b at {} (ready)\n", location_b.display()),
        "",
    );
    host.answer_in(
        "image status",
        &project_a.display().to_string(),
        0,
        &format!("work/slot-a at {} (ready)\n", location_a.display()),
        "",
    );
    script_findmnt(&host, &location_a);
    script_findmnt(&host, &location_b);
    script_slot_transfer(&host, "slot-a", "alpha");
    script_slot_transfer(&host, "slot-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let image_calls: Vec<String> = host
        .commands_with_cwd()
        .into_iter()
        .filter(|command| command.contains("image status"))
        .collect();
    assert_eq!(
        image_calls,
        [
            format!("/opt/wrkslots image status [cwd={}]", project_a.display()),
            format!("/opt/wrkslots image status [cwd={}]", project_b.display()),
        ],
        "{:?}",
        host.commands_with_cwd()
    );
    // The restore project's row keeps its exact shape and content.
    assert_eq!(report["slot_images"]["action"], "ran", "{report}");
    assert_eq!(
        report["slot_images"]["project"],
        json!(project_a.display().to_string()),
        "{report}"
    );
    assert_eq!(
        report["slot_images"]["slots"],
        json!([{"slot": "work/slot-a", "location": location_a.display().to_string(), "phase": "ready"}]),
        "{report}"
    );
    let by_project = report["slot_images_by_project"].as_array().unwrap();
    assert_eq!(by_project.len(), 2, "{report}");
    assert_eq!(by_project[0], report["slot_images"], "{report}");
    assert_eq!(
        by_project[1]["project"],
        json!(project_b.display().to_string()),
        "{report}"
    );
    assert_eq!(by_project[1]["action"], "ran", "{report}");
    assert_eq!(by_project[1]["slots"][0]["slot"], "work/slot-b", "{report}");
    assert_eq!(
        agent_row(&report, "alpha")["action"],
        "promoted",
        "{report}"
    );
    assert_eq!(agent_row(&report, "beta")["action"], "promoted", "{report}");
    assert_eq!(
        agent_row(&report, "beta")["slot_bind"]["action"],
        "verified",
        "{report}"
    );
    // The persisted report carries the additive key (#1934 progress shape).
    let path = fixture.root.join("reports").join(format!("{BOOT}.json"));
    let persisted = crate::restore::read_report(&path).unwrap();
    assert_eq!(
        persisted["slot_images_by_project"], report["slot_images_by_project"],
        "{persisted}"
    );
}

#[test]
fn restore_holds_a_lane_whose_project_image_is_not_mounted_and_revives_the_other() {
    // #2089: project B's not-mounted warning refuses only B's lane.
    let (fixture, project_a, project_b, location_b) = two_project_fixture();
    let location_a = project_a.clone();
    let host = ScriptedHost::new();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        0,
        "",
        "wrkslots: WARNING: slot image not mounted: work/slot-b: device busy\n",
    );
    host.answer_in(
        "image status",
        &project_a.display().to_string(),
        0,
        &format!("work/slot-a at {} (ready)\n", location_a.display()),
        "",
    );
    script_findmnt(&host, &location_a);
    script_slot_transfer(&host, "slot-a", "alpha");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let _ = location_b;
    assert_eq!(
        agent_row(&report, "alpha")["action"],
        "promoted",
        "{report}"
    );
    let beta = agent_row(&report, "beta");
    assert_eq!(beta["action"], "refused", "{report}");
    assert!(
        beta["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("slot-b"),
        "{beta}"
    );
    assert_eq!(report["refused"], 1, "{report}");
}

#[test]
fn restore_holds_a_lane_when_its_project_image_status_fails_and_revives_the_other() {
    // #2089: a nonzero image status in project B holds B's lane only;
    // one project's failure never blocks the others or restore itself.
    let (fixture, project_a, project_b, _) = two_project_fixture();
    let location_a = project_a.clone();
    let host = ScriptedHost::new();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        3,
        "",
        "image status exploded\n",
    );
    host.answer_in(
        "image status",
        &project_a.display().to_string(),
        0,
        &format!("work/slot-a at {} (ready)\n", location_a.display()),
        "",
    );
    script_findmnt(&host, &location_a);
    script_slot_transfer(&host, "slot-a", "alpha");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        agent_row(&report, "alpha")["action"],
        "promoted",
        "{report}"
    );
    let beta = agent_row(&report, "beta");
    assert_eq!(beta["action"], "refused", "{report}");
    assert!(
        beta["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("did not run successfully"),
        "{beta}"
    );
    assert_eq!(report["slot_images"]["action"], "ran", "{report}");
    assert_eq!(
        report["slot_images_by_project"][1]["action"], "failed",
        "{report}"
    );
}

#[test]
fn restore_revives_a_plain_worktree_lane_in_a_second_project() {
    // #2089 hold precision: a project whose status is fine and lists no
    // image-backed slot for the lane is a plain worktree; it revives.
    let (fixture, project_a, project_b, _) = two_project_fixture();
    let location_a = project_a.clone();
    let host = ScriptedHost::new();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        0,
        "no image-backed slots\n",
        "",
    );
    host.answer_in(
        "image status",
        &project_a.display().to_string(),
        0,
        &format!("work/slot-a at {} (ready)\n", location_a.display()),
        "",
    );
    script_findmnt(&host, &location_a);
    script_slot_transfer(&host, "slot-a", "alpha");
    script_slot_transfer(&host, "slot-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let beta = agent_row(&report, "beta");
    assert_eq!(beta["action"], "promoted", "{report}");
    assert_eq!(beta["slot_bind"]["action"], "verified", "{report}");
    assert!(
        beta["slot_bind"]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("not image-backed"),
        "{beta}"
    );
}

#[test]
fn restore_dry_run_lists_every_project_as_skipped() {
    // #2089: dry run keeps `slot_images` as the bare skipped row and
    // lists each discovered project as skipped/dry-run by project.
    let (fixture, project_a, project_b, _) = two_project_fixture();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &RestoreOptions {
            dry_run: true,
            ..options(Some("/opt/wrkslots"))
        },
    )
    .unwrap();
    assert!(host.commands().is_empty(), "{:?}", host.commands());
    assert_eq!(
        report["slot_images"],
        json!({"action": "skipped", "reason": "dry run"}),
        "{report}"
    );
    assert_eq!(
        report["slot_images_by_project"],
        json!([
            {"action": "skipped", "reason": "dry run", "project": project_a.display().to_string()},
            {"action": "skipped", "reason": "dry run", "project": project_b.display().to_string()},
        ]),
        "{report}"
    );
}

#[test]
fn restore_restarts_eden_daemons_for_its_own_slots_only() {
    // #1977: after the image remount and before any slot hold/transfer,
    // restore runs the wrkslots Eden verb limited to the slots bound in
    // this registry, and records the verb's per-slot rows.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer(
        "restart-slot-daemons",
        0,
        &json!({"eden_daemons": [{
            "slot": "slotted-slot", "checkout": "main",
            "mount": "/mounts/slotted-slot", "config_dir": "/slots/slotted-slot/.eden-state",
            "status": "restarted",
        }], "refused": 0})
        .to_string(),
        "",
    );
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("lead")),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        report["eden_daemons"][0]["slot"], "slotted-slot",
        "{report}"
    );
    assert_eq!(report["eden_daemons"][0]["status"], "restarted", "{report}");
    assert_eq!(
        report["eden_daemons"][0]["agents"],
        json!(["slotted"]),
        "{report}"
    );
    assert_eq!(
        report["eden_daemons"].as_array().unwrap().len(),
        1,
        "{report}"
    );
    assert_eq!(report["eden_refused"], 0, "{report}");
    let commands = host.commands();
    let eden_calls: Vec<&String> = commands
        .iter()
        .filter(|command| command.contains("restart-slot-daemons"))
        .collect();
    assert_eq!(
        eden_calls,
        [&format!(
            "/opt/wrkslots --project-root {root} eden restart-slot-daemons --slot slotted-slot --format json"
        )],
        "{commands:?}"
    );
    let eden_index = commands
        .iter()
        .position(|c| c.contains("restart-slot-daemons"))
        .unwrap();
    assert_eq!(
        host.timeouts()[eden_index],
        Duration::from_secs(200),
        "one slot in the run means a 200s outer timeout"
    );
    let image = commands
        .iter()
        .position(|c| c.contains("image status"))
        .unwrap();
    let eden = commands
        .iter()
        .position(|c| c.contains("restart-slot-daemons"))
        .unwrap();
    let transfer = commands
        .iter()
        .position(|c| c.contains("transfer-owner"))
        .unwrap();
    assert!(image < eden && eden < transfer, "{commands:?}");
    assert_eq!(
        agent_row(&report, "slotted")["action"],
        "promoted",
        "{report}"
    );
}

#[test]
fn restore_completes_when_the_eden_restart_verb_fails_or_is_absent() {
    // #1977: a failing verb, and no wrkslots at all, both degrade to a
    // refused eden_daemons row; the lane still comes back. The refusal
    // is counted in `eden_refused` and never changes the exit class.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer("restart-slot-daemons", 3, "", "eden exploded\n");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        agent_row(&report, "slotted")["action"],
        "promoted",
        "{report}"
    );
    assert_eq!(report["eden_daemons"][0]["status"], "refused", "{report}");
    assert!(
        report["eden_daemons"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("eden exploded"),
        "{report}"
    );
    // Eden refusals are summarised separately and never refuse a lane:
    // the run still completes with the clean-lane exit class.
    assert_eq!(report["eden_refused"], 1, "{report}");
    assert_eq!(report["refused"], 0, "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(restore_exit_code(&report, false), 0, "{report}");

    let fixture = Fixture::new();
    dead_agent(&fixture);
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    assert_eq!(
        agent_row(&report, "slotted")["action"],
        "promoted",
        "{report}"
    );
    assert_eq!(report["eden_daemons"][0]["status"], "refused", "{report}");
    assert!(
        report["eden_daemons"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("no wrkslots configured"),
        "{report}"
    );
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("restart-slot-daemons")),
        "{:?}",
        host.commands()
    );
    assert_eq!(report["eden_refused"], 1, "{report}");
}

#[test]
fn restore_passes_a_skipped_git_slot_through_without_an_eden_refusal() {
    // #1977 fix 1: the verb classifies a git-only slot as `skipped`;
    // restore passes the row through and synthesises no refusal for it.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    promotable_slotted(&fixture, "slotted", "git-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/git-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer(
        "restart-slot-daemons",
        0,
        &json!({"eden_daemons": [{
            "slot": "git-slot", "checkout": null, "mount": null, "config_dir": null,
            "status": "skipped",
            "reason": "slot has no Eden checkout; no Eden daemon to restart",
        }], "refused": 0})
        .to_string(),
        "",
    );
    script_slot_transfer(&host, "git-slot", "slotted");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        agent_row(&report, "slotted")["action"],
        "promoted",
        "{report}"
    );
    assert_eq!(report["eden_daemons"][0]["slot"], "git-slot", "{report}");
    assert_eq!(report["eden_daemons"][0]["status"], "skipped", "{report}");
    assert_eq!(
        report["eden_daemons"].as_array().unwrap().len(),
        1,
        "{report}"
    );
    assert_eq!(report["eden_refused"], 0, "{report}");
    assert_eq!(report["refused"], 0, "{report}");
}

#[test]
fn restore_passes_a_second_project_slot_to_wrkslots_under_its_own_project() {
    // #2089 (superseding #1977 fix 2 for recorded projects): a slot
    // recorded under a second project is now covered, so the verb runs
    // once under that project; only a project no restore covers (not
    // reachable through `restore`, whose covered set is derived from
    // the same records) would be refused without an invocation.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    promotable_slotted(&fixture, "foreign", "foreign-slot");
    let other = fixture.root.join("other-project");
    fs::create_dir_all(&other).unwrap();
    let mut record = fixture.manager().load("foreign").unwrap();
    record.slot_project = Some(other.display().to_string());
    fixture.manager().save(&record).unwrap();
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer_in(
        "image status",
        &other.display().to_string(),
        0,
        &format!("work/foreign-slot at {root} (ready)\n"),
        "",
    );
    host.answer_in("image status", &root, 0, "", "");
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer(
        &format!(
            "--project-root {} eden restart-slot-daemons",
            other.display()
        ),
        0,
        &json!({"eden_daemons": [{
            "slot": "foreign-slot", "checkout": "main",
            "mount": "/mounts/foreign-slot", "config_dir": "/slots/foreign-slot/.eden-state",
            "status": "restarted",
        }], "refused": 0})
        .to_string(),
        "",
    );
    script_slot_transfer(&host, "foreign-slot", "foreign");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let rows = report["eden_daemons"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{report}");
    assert_eq!(rows[0]["slot"], "foreign-slot", "{report}");
    assert_eq!(rows[0]["status"], "restarted", "{report}");
    assert_eq!(
        rows[0]["project"],
        json!(other.display().to_string()),
        "{report}"
    );
    assert_eq!(report["eden_refused"], 0, "{report}");
    let eden_calls: Vec<String> = host
        .commands_with_cwd()
        .into_iter()
        .filter(|command| command.contains("restart-slot-daemons"))
        .collect();
    assert_eq!(
        eden_calls,
        [format!(
            "/opt/wrkslots --project-root {} eden restart-slot-daemons --slot foreign-slot --format json [cwd={}]",
            other.display(),
            other.display()
        )],
        "{:?}",
        host.commands_with_cwd()
    );
}

fn eden_row<'a>(report: &'a Value, slot: &str) -> &'a Value {
    report["eden_daemons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["slot"] == slot)
        .unwrap_or_else(|| panic!("no eden row for {slot}: {report}"))
}

fn eden_calls(host: &ScriptedHost) -> Vec<String> {
    host.commands_with_cwd()
        .into_iter()
        .filter(|command| command.contains("restart-slot-daemons"))
        .collect()
}

/// Script one project's Eden verb run, keyed by its `--project-root` argv (#2089).
fn script_eden_restart(host: &ScriptedHost, project: &Path, slot: &str) {
    host.answer(
        &format!(
            "--project-root {} eden restart-slot-daemons",
            project.display()
        ),
        0,
        &json!({"eden_daemons": [{
            "slot": slot, "checkout": "main",
            "mount": format!("/mounts/{slot}"), "config_dir": format!("/slots/{slot}/.eden-state"),
            "status": "restarted",
        }], "refused": 0})
        .to_string(),
        "",
    );
}

#[test]
fn restore_restarts_eden_daemons_in_a_second_project_with_that_project_as_root() {
    // #2089: an Eden slot in project B restarts with B as the verb's
    // root and working directory, in its own invocation.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let (fixture, project_a, project_b, _) = {
        // Reuse the two-project lanes on this fixture's registry.
        let project_b = fixture.root.join("project-b");
        fs::create_dir_all(&project_b).unwrap();
        slotted_in_project(
            &fixture,
            "alpha",
            "slot-a",
            &fixture.root.clone(),
            &fixture.root.clone(),
        );
        slotted_in_project(
            &fixture,
            "beta",
            "slot-b",
            &project_b.clone(),
            &project_b.clone(),
        );
        let project_a = fixture.root.clone();
        (fixture, project_a, project_b, ())
    };
    let host = ScriptedHost::new();
    let root = project_a.display().to_string();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        0,
        &format!("work/slot-b at {root} (ready)\n"),
        "",
    );
    host.answer_in(
        "image status",
        &root,
        0,
        &format!("work/slot-a at {root} (ready)\n"),
        "",
    );
    script_findmnt(&host, &project_a);
    script_findmnt(&host, &project_a);
    script_eden_restart(&host, &project_b, "slot-b");
    script_eden_restart(&host, &project_a, "slot-a");
    script_slot_transfer(&host, "slot-a", "alpha");
    script_slot_transfer(&host, "slot-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        eden_row(&report, "slot-a")["status"],
        "restarted",
        "{report}"
    );
    let beta = eden_row(&report, "slot-b");
    assert_eq!(beta["status"], "restarted", "{report}");
    assert_eq!(
        beta["project"],
        json!(project_b.display().to_string()),
        "{report}"
    );
    assert_eq!(report["eden_refused"], 0, "{report}");
    assert_eq!(
        eden_calls(&host),
        [
            format!(
                "/opt/wrkslots --project-root {} eden restart-slot-daemons --slot slot-a --format json [cwd={}]",
                project_a.display(),
                project_a.display()
            ),
            format!(
                "/opt/wrkslots --project-root {} eden restart-slot-daemons --slot slot-b --format json [cwd={}]",
                project_b.display(),
                project_b.display()
            ),
        ],
        "{:?}",
        host.commands_with_cwd()
    );
}

#[test]
fn restore_refuses_second_project_eden_slots_when_its_image_failed() {
    // #2089: project B's failed image row refuses B's Eden slots
    // without any invocation for B; project A restarts normally.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let project_b = fixture.root.join("project-b");
    fs::create_dir_all(&project_b).unwrap();
    slotted_in_project(
        &fixture,
        "alpha",
        "slot-a",
        &fixture.root.clone(),
        &fixture.root.clone(),
    );
    slotted_in_project(
        &fixture,
        "beta",
        "slot-b",
        &project_b.clone(),
        &project_b.clone(),
    );
    let project_a = fixture.root.clone();
    let host = ScriptedHost::new();
    let root = project_a.display().to_string();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        3,
        "",
        "image status exploded\n",
    );
    host.answer_in(
        "image status",
        &root,
        0,
        &format!("work/slot-a at {root} (ready)\n"),
        "",
    );
    script_findmnt(&host, &project_a);
    script_eden_restart(&host, &project_a, "slot-a");
    script_slot_transfer(&host, "slot-a", "alpha");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        eden_row(&report, "slot-a")["status"],
        "restarted",
        "{report}"
    );
    let beta = eden_row(&report, "slot-b");
    assert_eq!(beta["status"], "refused", "{report}");
    assert!(
        beta["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("did not run successfully"),
        "{beta}"
    );
    assert_eq!(report["eden_refused"], 1, "{report}");
    let calls = eden_calls(&host);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].contains(&format!("--project-root {} ", project_a.display())),
        "{calls:?}"
    );
    assert_eq!(
        agent_row(&report, "alpha")["action"],
        "promoted",
        "{report}"
    );
    assert_eq!(agent_row(&report, "beta")["action"], "refused", "{report}");
}

#[test]
fn restore_makes_no_eden_invocation_for_a_git_only_second_project() {
    // #2089: a plain-worktree second project (slot directory derivable
    // under it, no `.eden-state`) produces no Eden invocation for it.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let project_b = fixture.root.join("project-b");
    let git_dir = project_b.join("worktrees/slot-b");
    fs::create_dir_all(&git_dir).unwrap();
    slotted_in_project(
        &fixture,
        "alpha",
        "slot-a",
        &fixture.root.clone(),
        &fixture.root.clone(),
    );
    promotable_slotted(&fixture, "beta", "slot-b");
    let mut record = fixture.manager().load("beta").unwrap();
    record.slot_project = Some(project_b.display().to_string());
    record.cwd = git_dir.display().to_string();
    fixture.manager().save(&record).unwrap();
    let project_a = fixture.root.clone();
    let host = ScriptedHost::new();
    let root = project_a.display().to_string();
    host.answer_in(
        "image status",
        &project_b.display().to_string(),
        0,
        "no image-backed slots\n",
        "",
    );
    host.answer_in(
        "image status",
        &root,
        0,
        &format!("work/slot-a at {root} (ready)\n"),
        "",
    );
    script_findmnt(&host, &project_a);
    script_eden_restart(&host, &project_a, "slot-a");
    script_slot_transfer(&host, "slot-a", "alpha");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(
        eden_row(&report, "slot-a")["status"],
        "restarted",
        "{report}"
    );
    assert_eq!(eden_row(&report, "slot-b")["status"], "skipped", "{report}");
    assert_eq!(report["eden_refused"], 0, "{report}");
    let calls = eden_calls(&host);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        !calls[0].contains(&project_b.display().to_string()),
        "{calls:?}"
    );
}

#[test]
fn restore_keeps_every_verb_row_for_a_slot_and_isolates_an_unreported_slot() {
    // #1977: one verb run names every Eden slot, every row it returns
    // is kept, and a slot it does not report earns a refusal of its
    // own without losing the other slot's rows.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    promotable_slotted(&fixture, "alpha", "slot-a");
    promotable_slotted(&fixture, "beta", "slot-b");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slot-a at {root} (ready)\nwork/slot-b at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    // The single run reports slot B's two checkouts; slot A is absent.
    host.answer(
        "restart-slot-daemons",
        0,
        &json!({"eden_daemons": [
            {"slot": "slot-b", "checkout": "main", "mount": "/mounts/b1",
             "config_dir": "/slots/slot-b/.eden-state", "status": "restarted"},
            {"slot": "slot-b", "checkout": "second", "mount": "/mounts/b2",
             "config_dir": "/slots/slot-b/.eden-state", "status": "already-healthy"},
        ], "refused": 0})
        .to_string(),
        "",
    );
    script_slot_transfer(&host, "slot-a", "alpha");
    script_slot_transfer(&host, "slot-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let rows = report["eden_daemons"].as_array().unwrap();
    let slot_a: Vec<&Value> = rows.iter().filter(|row| row["slot"] == "slot-a").collect();
    let slot_b: Vec<&Value> = rows.iter().filter(|row| row["slot"] == "slot-b").collect();
    assert_eq!(slot_a.len(), 1, "{report}");
    assert_eq!(slot_a[0]["status"], "refused", "{report}");
    assert_eq!(
        slot_b.len(),
        2,
        "every verb row for the slot is kept: {report}"
    );
    assert_eq!(slot_b[0]["status"], "restarted", "{report}");
    assert_eq!(slot_b[1]["status"], "already-healthy", "{report}");
    assert_eq!(report["eden_refused"], 1, "{report}");
    let commands = host.commands();
    let eden_calls: Vec<&String> = commands
        .iter()
        .filter(|command| command.contains("restart-slot-daemons"))
        .collect();
    assert_eq!(
        eden_calls,
        [&format!(
            "/opt/wrkslots --project-root {root} eden restart-slot-daemons --slot slot-a --slot slot-b --format json"
        )],
        "one verb run for every Eden slot: {commands:?}"
    );
    let eden_index = commands
        .iter()
        .position(|command| command.contains("restart-slot-daemons"))
        .unwrap();
    assert_eq!(
        host.timeouts()[eden_index],
        Duration::from_secs(400),
        "the outer timeout scales at 200s per slot in the run"
    );
}

#[test]
fn restore_skips_git_only_slots_without_any_eden_invocation() {
    // #1977: a slot whose directory restore can derive has no
    // `.eden-state`, so its skipped row is synthesised here and a
    // git-only registry never launches wrkslots for Eden at all.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    slotted_with_slot_dir(&fixture, "alpha", "git-a", false);
    slotted_with_slot_dir(&fixture, "beta", "git-b", false);
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/git-a at {root} (ready)\nwork/git-b at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    script_slot_transfer(&host, "git-a", "alpha");
    script_slot_transfer(&host, "git-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let rows = report["eden_daemons"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{report}");
    assert!(
        rows.iter().all(|row| row["status"] == "skipped"),
        "{report}"
    );
    assert_eq!(report["eden_refused"], 0, "{report}");
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("restart-slot-daemons")),
        "a git-only registry must not launch the Eden verb: {:?}",
        host.commands()
    );
}

#[test]
fn restore_runs_one_eden_invocation_naming_only_the_eden_slots() {
    // #1977: in a mixed registry the single run names only the slot
    // with an `.eden-state`; the git slot is skipped restore-side and
    // a `started-elsewhere` row passes through untouched.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    slotted_with_slot_dir(&fixture, "alpha", "git-a", false);
    slotted_with_slot_dir(&fixture, "beta", "eden-b", true);
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/git-a at {root} (ready)\nwork/eden-b at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer(
        "restart-slot-daemons",
        0,
        &json!({"eden_daemons": [{
            "slot": "eden-b", "checkout": "main",
            "mount": "/mounts/eden-b", "config_dir": "/slots/eden-b/.eden-state",
            "status": "started-elsewhere",
        }], "refused": 0})
        .to_string(),
        "",
    );
    script_slot_transfer(&host, "git-a", "alpha");
    script_slot_transfer(&host, "eden-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let rows = report["eden_daemons"].as_array().unwrap();
    let git: Vec<&Value> = rows.iter().filter(|row| row["slot"] == "git-a").collect();
    let eden: Vec<&Value> = rows.iter().filter(|row| row["slot"] == "eden-b").collect();
    assert_eq!(git.len(), 1, "{report}");
    assert_eq!(git[0]["status"], "skipped", "{report}");
    assert_eq!(eden.len(), 1, "{report}");
    assert_eq!(eden[0]["status"], "started-elsewhere", "{report}");
    assert_eq!(report["eden_refused"], 0, "{report}");
    let commands = host.commands();
    let eden_calls: Vec<&String> = commands
        .iter()
        .filter(|command| command.contains("restart-slot-daemons"))
        .collect();
    assert_eq!(
        eden_calls,
        [&format!(
            "/opt/wrkslots --project-root {root} eden restart-slot-daemons --slot eden-b --format json"
        )],
        "exactly one run naming only the Eden slot: {commands:?}"
    );
    let eden_index = commands
        .iter()
        .position(|command| command.contains("restart-slot-daemons"))
        .unwrap();
    assert_eq!(
        host.timeouts()[eden_index],
        Duration::from_secs(200),
        "one Eden slot in the run means a 200s outer timeout"
    );
}

#[test]
fn restore_salvages_finished_eden_rows_when_the_verb_times_out() {
    // #2758: the verb streams each row as its slot finishes and the
    // run keeps partial stdout, so a verb killed by restore's own
    // timeout still reports the slots it finished; the last reported
    // slot also earns an unfinished refusal, and unreported slots
    // keep their synthesised refusals.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    slotted_with_slot_dir(&fixture, "alpha", "eden-a", true);
    slotted_with_slot_dir(&fixture, "beta", "eden-b", true);
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/eden-a at {root} (ready)\nwork/eden-b at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer_timeout(
        "restart-slot-daemons",
        "{\n  \"dry_run\": false,\n  \"eden_daemons\": [\n\
         {\"slot\": \"eden-a\", \"checkout\": \"main\", \"mount\": \"/mounts/eden-a\", \"config_dir\": \"/slots/eden-a/.eden-state\", \"status\": \"restarted\"},\n\
         {\"slot\": \"eden-b\", \"checkout\": \"main\", \"status\": \"restar",
    );
    script_slot_transfer(&host, "eden-a", "alpha");
    script_slot_transfer(&host, "eden-b", "beta");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let rows = report["eden_daemons"].as_array().unwrap();
    let a: Vec<&Value> = rows.iter().filter(|row| row["slot"] == "eden-a").collect();
    let b: Vec<&Value> = rows.iter().filter(|row| row["slot"] == "eden-b").collect();
    assert_eq!(a.len(), 2, "{report}");
    assert_eq!(a[0]["status"], "restarted", "{report}");
    assert_eq!(a[1]["status"], "refused", "{report}");
    assert!(
        a[1]["reason"].as_str().unwrap().contains("did not finish"),
        "{report}"
    );
    assert_eq!(b.len(), 1, "{report}");
    assert_eq!(b[0]["status"], "refused", "{report}");
    assert!(
        b[0]["reason"].as_str().unwrap().contains("did not finish"),
        "{report}"
    );
}

#[test]
fn restore_notice_names_a_refused_eden_slot_once() {
    // #1977: a slot with several refused rows (one per checkout) is
    // named once in the coordinator notice.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer(
        "restart-slot-daemons",
        3,
        &json!({"eden_daemons": [
            {"slot": "slotted-slot", "checkout": "main", "mount": "/mounts/one",
             "config_dir": "/slots/slotted-slot/.eden-state", "status": "refused",
             "reason": "cannot query Eden daemon"},
            {"slot": "slotted-slot", "checkout": "second", "mount": "/mounts/two",
             "config_dir": "/slots/slotted-slot/.eden-state", "status": "refused",
             "reason": "cannot query Eden daemon"},
        ], "refused": 2})
        .to_string(),
        "",
    );
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("lead")),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["eden_refused"], 2, "{report}");
    let runs = fixture.client.runs.lock().unwrap().join("\n");
    assert!(
        runs.contains("Eden daemon restarts refused: 1 (slotted-slot)"),
        "{runs}"
    );
}

#[test]
fn restore_without_a_restart_does_not_restart_eden_daemons() {
    // #1977: the Eden step follows the restart-detected condition, so
    // a daemon stopped on purpose in this boot stays stopped on an
    // ordinary run; the lane itself still promotes.
    let fixture = Fixture::new();
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["restart_detected"], false, "{report}");
    assert_eq!(
        agent_row(&report, "slotted")["action"],
        "promoted",
        "{report}"
    );
    assert_eq!(report["eden_daemons"], json!([]), "{report}");
    assert_eq!(report["eden_refused"], 0, "{report}");
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("restart-slot-daemons")),
        "{:?}",
        host.commands()
    );
}

#[test]
fn restore_names_eden_refusals_in_the_coordinator_notice() {
    // #1977 fix 6: a refused daemon is named in the coordinator's
    // notice while the restore still completes cleanly.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    let root = fixture.root.display().to_string();
    host.answer(
        "image status",
        0,
        &format!("work/slotted-slot at {root} (ready)\n"),
        "",
    );
    host.answer("findmnt", 0, &format!("{root} /dev/loop0\n"), "");
    host.answer("restart-slot-daemons", 3, "", "eden exploded\n");
    script_slot_transfer(&host, "slotted-slot", "slotted");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("lead")),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["eden_refused"], 1, "{report}");
    assert_eq!(restore_exit_code(&report, false), 0, "{report}");
    let runs = fixture.client.runs.lock().unwrap().join("\n");
    assert!(
        runs.contains("Eden daemon restarts refused: 1 (slotted-slot)"),
        "{runs}"
    );
}

#[test]
fn restore_transfers_a_slotted_coordinators_slot() {
    // #1130: the coordinator's own slot moves to its revived harness too.
    let fixture = Fixture::new();
    promotable_slotted(&fixture, "lead", "lead-slot");
    let host = ScriptedHost::new();
    script_slot_transfer(&host, "lead-slot", "lead");
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("lead")),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["coordinator"]["action"], "promoted", "{report}");
    assert_eq!(
        report["coordinator"]["slot_owner"]["action"], "transferred",
        "{report}"
    );
}

#[test]
fn restore_counts_a_refused_slot_transfer_toward_74_with_its_remedy() {
    // #1130: a refused transfer never un-revives the lane, but it is a
    // named refusal for the exit class, never silent.
    let fixture = Fixture::new();
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    script_slot_transfer(&host, "slotted-slot", "slotted");
    // Permanent: refused past the bind retries (#1604).
    for _ in 0..3 {
        host.answer("transfer-owner", 1, "", "recorded owner is still alive\n");
    }
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    let row = agent_row(&report, "slotted");
    assert_eq!(row["action"], "promoted", "{report}");
    assert_eq!(row["slot_owner"]["action"], "refused", "{report}");
    assert!(
        row["slot_owner"]["remedy"]
            .as_str()
            .unwrap_or_default()
            .contains("agentctl rebind-slot slotted"),
        "{row}"
    );
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["refused"], 1, "{report}");
    assert_eq!(report["refused_lanes"], json!(["slotted"]), "{report}");
    assert_eq!(restore_exit_code(&report, false), 74, "{report}");
    // And recorded owed, so a later status or doctor still names it (#1604).
    let owed = fixture.manager().status("slotted").unwrap()["slot_owner_owed"].clone();
    assert_eq!(owed["remedy"], "agentctl rebind-slot slotted", "{owed}");
    assert!(
        owed["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("recorded owner is still alive")),
        "{owed}"
    );
}

const BRIEF_TEMPLATE: &str = "Resume {{agent}}: boot {{boot_id}} at {{boot_time}}, restored {{finished_at}}; slot {{slot}} ({{slot_outcome}}); coordinator {{coordinator}}; report {{report}}.";

fn brief_text(fixture: &Fixture, name: &str, message_id: &str) -> String {
    let queue = fixture.manager().queue(name).unwrap();
    // #1372: briefs carry a supersede key, so they queue in inbox.v2/.
    let item: Value = serde_json::from_slice(
        &fs::read(queue.join("inbox.v2").join(format!("{message_id}.json"))).unwrap(),
    )
    .unwrap();
    item["text"].as_str().unwrap().to_owned()
}

#[test]
fn restore_queues_one_resume_brief_per_revived_lane_and_never_twice() {
    // #1131 restore-resume-brief: rendered once per revived lane under a
    // per-epoch message ID (#3039); a same-epoch rerun that revives the lane again
    // reports already-queued instead of sending a second brief.
    let fixture = Fixture::new();
    dead_named(&fixture, "lead");
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        resume_brief: Some(BRIEF_TEMPLATE.to_owned()),
        ..config(&fixture, Some("lead"))
    };
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let briefs = report["resume_briefs"].as_array().unwrap();
    assert_eq!(briefs.len(), 1, "{report}");
    assert_eq!(briefs[0]["name"], "lane");
    assert_eq!(briefs[0]["action"], "queued");
    assert_eq!(
        briefs[0]["message_id"],
        "restore-brief-11111111-fbf4ca933315-lane"
    );
    assert_eq!(briefs[0]["outcome"], "pending");
    let text = brief_text(&fixture, "lane", "restore-brief-11111111-fbf4ca933315-lane");
    assert!(text.contains("Resume lane: boot 11111111"), "{text}");
    assert!(text.contains("coordinator lead"), "{text}");
    assert!(text.contains("reports/11111111"), "{text}");
    assert!(!text.contains("{{"), "{text}");
    // The coordinator's notice agrees about who was briefed.
    let runs = fixture.client.runs.lock().unwrap().join("\n");
    assert!(runs.contains("Resume briefs queued: lane"), "{runs}");
    assert!(runs.contains("Not briefed: none"), "{runs}");

    // The lane dies again in the same boot; a forced rerun revives it but
    // the brief's message identity is already queued.
    let record = fixture.manager().load("lane").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    let rerun = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &RestoreOptions {
            force: true,
            ..options(None)
        },
    )
    .unwrap();
    assert_eq!(agent_row(&rerun, "lane")["action"], "revived", "{rerun}");
    let briefs = rerun["resume_briefs"].as_array().unwrap();
    assert_eq!(briefs.len(), 1, "{rerun}");
    assert_eq!(briefs[0]["action"], "already-queued", "{rerun}");
    // No second brief waits for delivery: the rerun's revive archived the
    // first run's copy out of the inbox, and the duplicate message ID
    // stopped a new one being added.
    let queue = fixture.manager().queue("lane").unwrap();
    let prompts = agent::queued_prompts(&queue).unwrap();
    assert!(
        prompts.iter().all(|id| !id.contains("brief")),
        "{prompts:?}"
    );
}

#[test]
fn restore_brief_names_a_refused_slot_transfer_instead_of_claiming_rebind() {
    // #1131: slot_outcome carries the refusal and its remedy.
    let fixture = Fixture::new();
    promotable_slotted(&fixture, "slotted", "slotted-slot");
    let host = ScriptedHost::new();
    script_slot_transfer(&host, "slotted-slot", "slotted");
    // Permanent: refused past the bind retries (#1604).
    for _ in 0..3 {
        host.answer("transfer-owner", 1, "", "recorded owner is still alive\n");
    }
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        resume_brief: Some(BRIEF_TEMPLATE.to_owned()),
        ..config(&fixture, None)
    };
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["resume_briefs"][0]["action"], "queued", "{report}");
    let text = brief_text(
        &fixture,
        "slotted",
        "restore-brief-11111111-fbf4ca933315-slotted",
    );
    assert!(text.contains("slot slotted-slot"), "{text}");
    assert!(text.contains("REFUSED"), "{text}");
    assert!(text.contains("agentctl rebind-slot slotted"), "{text}");
}

#[test]
fn restore_without_a_resume_brief_template_queues_none() {
    // #1131: no template, no briefs; the catch-up is unchanged.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    assert_eq!(report["resume_briefs"], Value::Null, "{report}");
    let queue = fixture.manager().queue("lane").unwrap();
    assert_eq!(
        agent::queued_prompts(&queue).unwrap(),
        ["restore-catchup-11111111-fbf4ca933315-lane"]
    );
}

#[test]
fn restore_resume_brief_with_an_unknown_variable_is_refused_at_load() {
    // #1131: a template restore cannot render never reaches a lane.
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    for (template, needle) in [
        ("Resume {{bogus}} now", "bogus"),
        ("Resume {{agent now", "resume_brief"),
    ] {
        fs::write(
            registry.join("restore.json"),
            json!({"schema": "agentctl-restore/v1", "resume_brief": template}).to_string(),
        )
        .unwrap();
        let error = RestoreConfig::load(&registry).expect_err("the template must refuse");
        assert!(error.to_string().contains(needle), "{error}");
    }
}

#[test]
fn restore_derived_refuses_a_record_whose_liveness_cannot_be_decided() {
    // #1129: a corrupt record that would otherwise derive is refused
    // with its evidence and counts toward exit 74, never silently
    // excluded.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let broken = registry.join("agents/broken");
    fs::create_dir_all(&broken).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A JSON object with no lifecycle: derivation cannot decide
    // whether this record was running at shutdown.
    fs::write(broken.join("agent.json"), "{\"name\":\"broken\"}").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(broken.join("agent.json"), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let row = agent_row(&report, "broken");
    assert_eq!(row["action"], "refused", "{report}");
    let reason = row["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("cannot derive") && reason.contains("broken"),
        "{row}"
    );
    // Revive's registry-wide ownership proof loads every record, so the
    // undecidable record also blocks its decidable sibling, by name and
    // never silently: both rows refuse and count toward exit 74 until an
    // operator repairs or removes the broken record.
    let lane = agent_row(&report, "lane");
    assert_eq!(lane["action"], "refused", "{report}");
    assert!(
        lane["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("broken"),
        "{lane}"
    );
    assert_eq!(report["refused"], 2, "{report}");
    assert_eq!(
        report["refused_lanes"],
        json!(["broken", "lane"]),
        "{report}"
    );
    assert_eq!(restore_exit_code(&report, false), 74, "{report}");
}

#[test]
fn a_restore_on_the_boot_its_agents_were_pinned_on_says_no_restart_and_keeps_crons() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "coordinator",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    // The fake pins every harness under this boot id.
    let host = ScriptedHost {
        boot: "22222222-3333-4444-5555-666666666666".to_owned(),
        ..ScriptedHost::new()
    };
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("coordinator")),
        &options(None),
    )
    .unwrap();
    assert_eq!(report["restart_detected"], false);
    assert_eq!(report["coordinator"]["action"], "skipped");
    let text = fixture.client.runs.lock().unwrap().join("\n");
    assert!(
        text.contains(
            "Restore on the current boot 22222222-3333-4444-5555-666666666666; no restart detected"
        ),
        "{text}"
    );
    assert!(!text.contains("did not survive"), "{text}");
    assert!(!text.contains("The host restarted"), "{text}");
}

#[test]
fn after_a_restart_restore_holds_boxed_slots_then_hands_each_to_its_back_agent() {
    let fixture = Fixture::new();
    // A dead lane without a slot makes the anchors show an earlier boot.
    dead_agent(&fixture);
    // A boxed lane whose launch timed out while its harness came up, at pane "owned-2".
    fixture
        .manager()
        .start(
            "boxed",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some("goal-conversation".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut boxed = fixture.manager().load("boxed").unwrap();
    boxed.lifecycle = "launch_failed".to_owned();
    boxed.harness_identity = None;
    boxed.anchor_rule = None;
    boxed.terminal_id = None;
    boxed.session_agent = None;
    boxed.session_value = None;
    boxed.slot = Some("boxed-slot".to_owned());
    boxed.slot_project = Some(fixture.root.display().to_string());
    boxed.slot_isolation = Some("userns".to_owned());
    boxed.launch_spec = None;
    fixture.manager().save(&boxed).unwrap();
    let host = ScriptedHost::new();
    let status = json!({"active": [{
        "slot": "boxed-slot", "agent": "boxed", "generation": 3,
        "hold_reason": "reboot: agent boxed waits for agentctl restore",
    }]})
    .to_string();
    for _ in 0..2 {
        host.answer("status --slot boxed-slot --format json", 0, &status, "");
    }
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();
    assert_eq!(report["restart_detected"], true);
    // A launch_failed record is not running, so only running boxed agents are held.
    assert_eq!(report["slot_holds"], json!([]), "{report}");
    let boxed_row = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "boxed")
        .unwrap()
        .clone();
    assert_eq!(boxed_row["action"], "promoted", "{report}");
    assert_eq!(boxed_row["slot_owner"]["action"], "transferred", "{report}");
    assert_eq!(boxed_row["slot_owner"]["unheld"], true);
    let root = fixture.root.display().to_string();
    let pid = boxed_row["slot_owner"]["owner_pid"].as_u64().unwrap();
    let commands = host.commands();
    assert!(commands.contains(&format!(
        "/opt/wrkslots --project-root {root} --wait-lock 30 transfer-owner boxed-slot --agent boxed --owner-pid {pid} --expected-generation 3"
    )), "{commands:?}");
    assert!(commands.contains(&format!(
        "/opt/wrkslots --project-root {root} unhold boxed-slot"
    )));
}

#[test]
fn after_a_restart_restore_holds_the_slot_of_each_running_boxed_agent() {
    let fixture = Fixture::new();
    let mut lane = dead_agent(&fixture);
    lane.slot = Some("lane-slot".to_owned());
    lane.slot_project = Some(fixture.root.display().to_string());
    lane.slot_isolation = Some("userns".to_owned());
    lane.launch_spec = None;
    fixture.manager().save(&lane).unwrap();
    let host = ScriptedHost::new();
    host.answer(
        "hold lane-slot",
        1,
        "",
        "slot lane-slot is already held for a different reason: keep",
    );
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &RestoreOptions {
            dry_run: false,
            ..options(Some("/opt/wrkslots"))
        },
    )
    .unwrap();
    assert_eq!(report["slot_holds"][0]["slot"], "lane-slot", "{report}");
    assert_eq!(report["slot_holds"][0]["action"], "failed");
    let root = fixture.root.display().to_string();
    // #1977: the Eden daemon restart for this slot runs before its hold.
    assert_eq!(
        host.commands()[1],
        format!("/opt/wrkslots --project-root {root} eden restart-slot-daemons --slot lane-slot --format json")
    );
    assert_eq!(
        host.commands()[2],
        format!("/opt/wrkslots --project-root {root} hold lane-slot --reason reboot: agent lane waits for agentctl restore")
    );
}

/// The watch's `slot-images` finding for one pass against `host`.
fn slot_image_finding(fixture: &Fixture, host: &ScriptedHost) -> Value {
    let findings = watch_once(
        &fixture.client,
        &fixture.root.join("registry"),
        host,
        &RestoreConfig {
            units: Vec::new(),
            ..config(fixture, None)
        },
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: Some(PathBuf::from("/opt/wrkslots")),
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    findings
        .into_iter()
        .find(|row| row["check"] == "slot-images")
        .expect("a slot-images finding")
}

#[test]
fn watch_names_the_refusal_when_wrkslots_image_status_exits_nonzero() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "image status",
        3,
        "",
        "REFUSED: cache glob's first path component must be literal so it cannot match source broadly\nREMEDY: start the glob with a literal directory name\nmore context nobody needs in one line\n",
    );
    let finding = slot_image_finding(&fixture, &host);
    assert_eq!(finding["ok"], false);
    let project = fixture.root.display();
    assert_eq!(
        finding["detail"],
        format!(
            "`/opt/wrkslots image status` exited 3 in {project}: REFUSED: cache glob's first path component must be literal so it cannot match source broadly / REMEDY: start the glob with a literal directory name; slot images were not checked or remounted"
        ),
        "{finding}"
    );
    assert_eq!(finding["repair"]["status"], 3);
}

#[test]
fn watch_says_when_wrkslots_image_status_never_finished() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answers.borrow_mut().push((
        "image status".to_owned(),
        None,
        CommandOutcome {
            status: None,
            stdout: String::new(),
            stderr: "/opt/wrkslots did not finish within 120s".to_owned(),
        },
    ));
    let finding = slot_image_finding(&fixture, &host);
    assert_eq!(finding["ok"], false);
    let detail = finding["detail"].as_str().unwrap();
    assert!(
        detail.starts_with(
            "`/opt/wrkslots image status` did not finish (it could not start or timed out) in "
        ),
        "{detail}"
    );
    assert!(
        detail.ends_with(
            ": /opt/wrkslots did not finish within 120s; slot images were not checked or remounted"
        ),
        "{detail}"
    );
}

#[test]
fn watch_quotes_each_mount_warning_and_says_where_to_look() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "image status",
        0,
        "new slots: image\nwork/lane at /slots/lane (mounted)\n  slot  mounted=True\n",
        "wrkslots: mounted work/early at /slots/early\nwrkslots: WARNING: slot image not mounted: work/lane: device busy\n",
    );
    let finding = slot_image_finding(&fixture, &host);
    assert_eq!(finding["ok"], false);
    let project = fixture.root.display();
    assert_eq!(
        finding["detail"],
        format!(
            "1 slot image warning(s) from `/opt/wrkslots image status`: work/lane: device busy; remounted 1 first: work/early at /slots/early; run `/opt/wrkslots image status` in {project} for details"
        ),
        "{finding}"
    );
}

#[test]
fn watch_says_no_image_backed_slots_rather_than_zero_remounted() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "image status",
        0,
        "new slots: worktree\nno image-backed slots\n",
        "",
    );
    let finding = slot_image_finding(&fixture, &host);
    assert_eq!(finding["ok"], true, "{finding}");
    assert_eq!(finding["detail"], "no image-backed slots");
    assert_eq!(finding["repair"]["image_backed"], 0);

    host.answer(
        "image status",
        0,
        "new slots: image\nwork/a at /slots/a (mounted)\n  slot  mounted=True\nwork/b at /slots/b (mounted)\n  state mounted=True\n",
        "",
    );
    let finding = slot_image_finding(&fixture, &host);
    assert_eq!(finding["ok"], true, "{finding}");
    assert_eq!(
        finding["detail"],
        "all 2 image-backed slot(s) already mounted"
    );

    host.answer(
        "image status",
        0,
        "",
        "wrkslots: mounted work/a at /slots/a\n",
    );
    let finding = slot_image_finding(&fixture, &host);
    assert_eq!(finding["ok"], true, "{finding}");
    assert_eq!(
        finding["detail"],
        "remounted 1 slot image(s): work/a at /slots/a"
    );
}

const REFUSED: &str =
    "Failed to connect to user scope bus via local transport: Connection refused\n";

fn watch_pass(fixture: &Fixture, host: &ScriptedHost, config: &RestoreConfig) -> Vec<Value> {
    watch_once(
        &fixture.client,
        &fixture.root.join("registry"),
        host,
        config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    )
}

fn timer_config(fixture: &Fixture, unit: &str) -> RestoreConfig {
    RestoreConfig {
        units: Vec::new(),
        timers: vec![TimerWatch {
            unknown: Default::default(),
            unit: unit.to_owned(),
            max_age_seconds: 1800,
            repair_stopped: false,
        }],
        ..config(fixture, None)
    }
}

fn changed_anything(host: &ScriptedHost) -> bool {
    host.commands().iter().any(|command| {
        [" start ", " restart ", " reset-failed ", " stop "]
            .iter()
            .any(|verb| command.contains(verb))
    })
}

#[test]
fn watch_retries_a_refused_systemctl_once_and_believes_the_second_answer() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer("show bridge.service", 1, "", REFUSED);
    host.answer("show bridge.service", 0, "ActiveState=active\n", "");
    let before = host.now();
    let findings = watch_pass(&fixture, &host, &config(&fixture, None));
    let unit = findings.iter().find(|row| row["check"] == "unit").unwrap();
    assert_eq!(unit["ok"], true, "{unit}");
    assert_eq!(unit["detail"], "active");
    assert_eq!(host.now() - before, 5.0, "one retry after a 5 s pause");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_never_repairs_or_alerts_on_a_unit_it_could_not_check() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "coordinator",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let registry = fixture.root.join("registry");
    let host = ScriptedHost::new();
    host.answer("show bridge.service", 1, "", REFUSED);
    host.answer("show bridge.service", 1, "", REFUSED);
    let config = config(&fixture, Some("coordinator"));
    let health = crate::restore::watch(
        &fixture.client,
        &registry,
        &host,
        &config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: Some(fixture.root.join("watch")),
            queue_stale: Duration::from_secs(600),
        },
        None,
    )
    .unwrap();
    let unit = health["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["check"] == "unit")
        .unwrap();
    assert_eq!(
        unit["ok"],
        Value::Null,
        "neither healthy nor failing: {unit}"
    );
    assert_eq!(unit["warning"], "could-not-check");
    assert_eq!(unit["repair"], Value::Null);
    let detail = unit["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("could not check: systemctl --user show bridge.service: ")
            && detail.contains("Connection refused")
            && detail.contains("also 5s earlier"),
        "{detail}"
    );
    assert!(!changed_anything(&host), "{:?}", host.commands());
    assert_eq!(
        host.commands()
            .iter()
            .filter(|command| command.contains("show bridge.service"))
            .count(),
        2
    );
    assert_eq!(health["warnings"].as_array().unwrap().len(), 1, "{health}");
    // The fixture has no restore report, so the watch does alert, about that alone.
    assert!(
        health["alerted"].get("unit:bridge.service").is_none(),
        "{health}"
    );
    let sent = fixture.client.runs.lock().unwrap().clone();
    assert!(
        sent.iter().all(|text| !text.contains("bridge.service")),
        "{sent:?}"
    );
}

#[test]
fn watch_treats_a_show_without_the_asked_property_as_unchecked() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    // A cut-off answer: exit 0 but no ActiveState=, twice.
    host.answer("show bridge.service", 0, "", "");
    host.answer("show bridge.service", 0, "", "");
    let findings = watch_pass(&fixture, &host, &config(&fixture, None));
    let unit = findings.iter().find(|row| row["check"] == "unit").unwrap();
    assert_eq!(unit["ok"], Value::Null, "{unit}");
    assert!(unit["detail"]
        .as_str()
        .unwrap()
        .contains("the answer has no ActiveState="));
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_looks_twice_before_starting_a_unit_and_leaves_a_settling_one_alone() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer("show bridge.service", 0, "ActiveState=activating\n", "");
    host.answer("show bridge.service", 0, "ActiveState=active\n", "");
    let findings = watch_pass(&fixture, &host, &config(&fixture, None));
    let unit = findings.iter().find(|row| row["check"] == "unit").unwrap();
    assert_eq!(unit["ok"], true, "{unit}");
    assert_eq!(unit["detail"], "active (activating 5s earlier)");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_does_not_call_a_timer_unknown_when_systemctl_is_refused() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer("show tick.timer", 1, "", REFUSED);
    host.answer("show tick.timer", 1, "", REFUSED);
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], Value::Null, "{timer}");
    assert_eq!(timer["warning"], "could-not-check");
    assert!(!timer["detail"].as_str().unwrap().contains("unknown"));
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_rechecks_an_inactive_timer_and_leaves_one_that_was_only_reloading() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=inactive\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=\nLastTriggerUSec=\n",
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p LoadState",
        0,
        "LoadState=loaded\nActiveState=active\n",
        "",
    );
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], Value::Null, "{timer}");
    assert!(timer["detail"]
        .as_str()
        .unwrap()
        .contains("was inactive, then active 5s later"));
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_believes_a_not_found_timer_only_when_list_timers_agrees() {
    let fixture = Fixture::new();
    let inactive =
        "ActiveState=inactive\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=\nLastTriggerUSec=\n";
    let not_found = "LoadState=not-found\nActiveState=inactive\n";

    // list-timers still lists it: the two answers disagree, so it was not checked.
    let host = ScriptedHost::new();
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        inactive,
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p LoadState",
        0,
        not_found,
        "",
    );
    host.answer(
        "list-timers --all",
        0,
        "Mon 2026-10-26 09:16:55 PDT 23min Mon 2026-10-26 08:46:55 PDT 6min ago tick.timer tick.service\n",
        "",
    );
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], Value::Null, "{timer}");
    assert!(timer["detail"].as_str().unwrap().contains("lists it"));
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // list-timers is refused: still not checked.
    let host = ScriptedHost::new();
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        inactive,
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p LoadState",
        0,
        not_found,
        "",
    );
    host.answer("list-timers --all", 1, "", REFUSED);
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], Value::Null, "{timer}");
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Both agree it is gone: a confirmed problem, reported as one.
    let host = ScriptedHost::new();
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        inactive,
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p LoadState",
        0,
        not_found,
        "",
    );
    host.answer("list-timers --all", 0, "", "");
    // Real systemd answers an empty Triggers for a not-found timer, so
    // no triggered unit's pin can be checked (#1422): the confirmed
    // problem still fails and alerts, but nothing is restarted.
    host.answer(
        "show tick.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=\n",
        "",
    );
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], false, "{timer}");
    assert_eq!(
        timer["detail"],
        "timer is not loaded (LoadState=not-found) and systemctl --user list-timers --all does not list it; not restarted, Triggers names no checkable unit"
    );
    assert_eq!(timer["repair"], Value::Null, "{timer}");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

/// One stopped-timer pass's worth of systemctl answers (#1277).
fn script_stopped_timer(host: &ScriptedHost) {
    host.answer(
        "show audit.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=inactive\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=\nLastTriggerUSec=@1999990000\n",
        "",
    );
    host.answer(
        "show audit.timer --timestamp=unix -p LoadState",
        0,
        "LoadState=loaded\nActiveState=inactive\n",
        "",
    );
    host.answer(
        "show audit.timer --timestamp=unix -p UnitFileState",
        0,
        "UnitFileState=enabled\n",
        "",
    );
}

#[test]
fn watch_never_starts_a_stopped_timer_and_reports_the_stop_once() {
    // #1277: an operator stopped this timer on purpose. The watch must not start
    // it, and must report the stop once per episode, not on every pass.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    script_stopped_timer(&host);
    script_stopped_timer(&host);
    let config = timer_config(&fixture, "audit.timer");
    let mut repaired = Default::default();
    let mut noted = Default::default();
    let findings = timer_pass(&fixture, &host, &config, &mut repaired, &mut noted);
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], false, "{findings:?}");
    assert_eq!(
        timer["detail"],
        "timer is inactive (UnitFileState=enabled); stopped by operator, not started"
    );
    assert_eq!(timer["operator_stopped"], true);
    assert_eq!(timer["cooldown"], Value::Null);
    assert_eq!(timer["repair"], Value::Null);
    let findings = timer_pass(&fixture, &host, &config, &mut repaired, &mut noted);
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], false, "{findings:?}");
    assert_eq!(timer["operator_stopped"], true);
    assert_eq!(timer["cooldown"], true, "the stop is reported at most once");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_restarts_a_stopped_timer_only_when_its_entry_opts_in() {
    // #1277: with `repair_stopped` set, an inactive timer takes the old
    // schedule-broken restart path.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show audit.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=inactive\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=\nLastTriggerUSec=@1999990000\n",
        "",
    );
    host.answer(
        "show audit.timer --timestamp=unix -p LoadState",
        0,
        "LoadState=loaded\nActiveState=inactive\n",
        "",
    );
    host.answer(
        "show audit.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n",
        "",
    );
    // Triggers once before the restart, to gate its service's pin
    // (#1422), and once for the repaired timer's service check.
    for _ in 0..2 {
        host.answer(
            "show audit.timer --timestamp=unix -p Triggers",
            0,
            "Triggers=audit.service\n",
            "",
        );
    }
    // Twice, as Triggers is: exit 78 before the restart (#3094), then
    // the repaired timer's own service check.
    for _ in 0..2 {
        host.answer(
            "show audit.service",
            0,
            "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
            "",
        );
    }
    let config = RestoreConfig {
        units: Vec::new(),
        timers: vec![TimerWatch {
            unknown: Default::default(),
            unit: "audit.timer".to_owned(),
            max_age_seconds: 1800,
            repair_stopped: true,
        }],
        ..config(&fixture, None)
    };
    let findings = timer_pass(
        &fixture,
        &host,
        &config,
        &mut Default::default(),
        &mut Default::default(),
    );
    let timer = timer_row(&findings);
    assert_eq!(timer["ok"], true, "{findings:?}");
    assert!(
        host.commands()
            .contains(&"systemctl --user restart audit.timer".to_owned()),
        "{:?}",
        host.commands()
    );
}

#[test]
fn watch_does_not_repair_a_timer_whose_service_it_could_not_check() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n",
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p Triggers",
        1,
        "",
        REFUSED,
    );
    host.answer(
        "show tick.timer --timestamp=unix -p Triggers",
        1,
        "",
        REFUSED,
    );
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], Value::Null, "{timer}");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_leaves_a_timer_alone_while_the_service_it_triggered_runs() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    // Observed 2026-10-26 10:07:50: an OnCalendar=*:07 timer, 50 s into its service's run.
    host.answer(
        "show tick.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=0\nLastTriggerUSec=@1999999950\n",
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p SubState",
        0,
        "SubState=running\n",
        "",
    );
    host.answer(
        "show tick.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=tick.service\n",
        "",
    );
    host.answer(
        "show tick.service",
        0,
        "ActiveState=active\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let findings = watch_pass(&fixture, &host, &timer_config(&fixture, "tick.timer"));
    let timer = findings.iter().find(|row| row["check"] == "timer").unwrap();
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(timer["detail"], "keeps its schedule");
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

/// The watch state unit repair carries between passes (#1422).
#[derive(Default)]
struct PinState {
    repaired: std::collections::BTreeMap<String, f64>,
    stopped: std::collections::BTreeSet<String>,
    noted: std::collections::BTreeMap<String, String>,
}

fn pin_pass(
    fixture: &Fixture,
    host: &ScriptedHost,
    config: &RestoreConfig,
    state: &mut PinState,
    check_only: bool,
) -> Vec<Value> {
    watch_once(
        &fixture.client,
        &fixture.root.join("registry"),
        host,
        config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut state.repaired,
        &mut state.stopped,
        &mut state.noted,
    )
}

fn write_turnover_pin(registry: &Path, unit: &str, reason: &str) -> PathBuf {
    fs::create_dir_all(registry.join("turnover-pins")).unwrap();
    let path = registry.join("turnover-pins").join(format!("{unit}.pin"));
    fs::write(&path, reason).unwrap();
    path
}

fn script_unit_states(host: &ScriptedHost, unit: &str, states: &[&str]) {
    for state in states {
        host.answer(
            &format!("show {unit}"),
            0,
            &format!("ActiveState={state}\n"),
            "",
        );
    }
}

fn finding_for<'a>(findings: &'a [Value], check: &str, subject: &str) -> &'a Value {
    findings
        .iter()
        .find(|row| row["check"] == check && row["subject"] == subject)
        .unwrap_or_else(|| panic!("no {check} {subject} in {findings:?}"))
}

fn command_count(host: &ScriptedHost, needle: &str) -> usize {
    host.commands()
        .iter()
        .filter(|command| command.contains(needle))
        .count()
}

/// One stale-observer problem: the timer, its `Triggers`, its service.
fn script_stale_observer(host: &ScriptedHost) {
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1990000000\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainExitTimestamp=@1999994600\n",
        "",
    );
}

/// A fresh observer whose service is healthy: a repair's recheck.
fn script_fresh_observer(host: &ScriptedHost) {
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
}

#[test]
fn watch_guards_the_daily_turnover_report_only_under_unit_repair() {
    // #3072, through a whole pass: an entry with no pair is a failing
    // finding the coordinator alert carries, nothing is started or
    // enabled for it, and the duty off does not probe it at all. A
    // named source-age bound (#3083) adds its own row beside the
    // pair's; without one there is no row and no Git probe.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join("restore.json"),
        json!({
            "schema": "agentctl-restore/v1",
            "scheduled": [{
                "name": "turnover",
                "on_calendar": "*-*-* 05:30:00 America/New_York",
                "command": ["/home/me/.local/bin/agentctl", "services", "turnover"],
            }],
        })
        .to_string(),
    )
    .unwrap();
    let mut config = RestoreConfig::load(&registry).unwrap();
    host.answer(
        "show agentctl-scheduled-turnover.timer",
        0,
        "LoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\nFragmentPath=\nNextElapseUSecRealtime=\nLastTriggerUSec=\n",
        "",
    );
    host.answer(
        "show agentctl-scheduled-turnover.service",
        0,
        "LoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\nFragmentPath=\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let row = finding_for(
        &findings,
        "daily-turnover",
        "agentctl-scheduled-turnover.timer",
    );
    assert_eq!(row["ok"], false, "{row}");
    assert_eq!(row["repair"], Value::Null, "{row}");
    assert!(
        row["detail"].as_str().unwrap().contains("is not loaded"),
        "{row}"
    );
    assert!(
        host.commands()
            .iter()
            .all(|command| command.contains(" show ")),
        "shows only: {:?}",
        host.commands()
    );
    assert!(
        findings
            .iter()
            .all(|row| row["check"] != "daily-turnover-source"),
        "no bound named, no source row: {findings:?}"
    );
    // A bound in the startup configuration and a fresh entry naming
    // its mirror: the frozen candidate fails beside the absent pair,
    // with its own remedy, and only shows and one Git log run.
    config.daily_turnover_source_max_age_seconds = Some(86_400);
    fs::write(
        registry.join("restore.json"),
        json!({
            "schema": "agentctl-restore/v1",
            "scheduled": [{
                "name": "turnover",
                "on_calendar": "*-*-* 05:30:00 America/New_York",
                "command": ["/home/me/.local/bin/agentctl", "services", "turnover",
                    "--from", "/home/me/mirror.git", "--revision", "main"],
            }],
        })
        .to_string(),
    )
    .unwrap();
    host.answer(
        "show agentctl-scheduled-turnover.timer",
        0,
        "LoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\nFragmentPath=\nNextElapseUSecRealtime=\nLastTriggerUSec=\n",
        "",
    );
    host.answer(
        "show agentctl-scheduled-turnover.service",
        0,
        "LoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\nFragmentPath=\nResult=success\nExecMainStatus=0\n",
        "",
    );
    host.answer(
        "git -C /home/me/mirror.git log",
        0,
        "0123456789abcdef0123456789abcdef01234567 1999000000\n",
        "",
    );
    let before = host.commands().len();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(
            &findings,
            "daily-turnover",
            "agentctl-scheduled-turnover.timer",
        )["ok"],
        false,
        "{findings:?}"
    );
    let source = finding_for(
        &findings,
        "daily-turnover-source",
        "agentctl-scheduled-turnover.timer",
    );
    assert_eq!(source["ok"], false, "{source}");
    assert_eq!(source["repair"], Value::Null, "{source}");
    assert!(
        source["detail"]
            .as_str()
            .unwrap()
            .contains("check the host feed or pull that keeps /home/me/mirror.git current"),
        "{source}"
    );
    assert!(
        host.commands()[before..].iter().all(|command| {
            command.contains(" show ") || command.starts_with("git -C /home/me/mirror.git log ")
        }),
        "shows and one read-only log only: {:?}",
        host.commands()
    );
    assert_eq!(command_count(&host, "git -C /home/me/mirror.git log "), 1);
    config.duties.unit_repair = false;
    let commands = host.commands().len();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert!(
        findings.iter().all(|row| {
            row["check"] != "daily-turnover" && row["check"] != "daily-turnover-source"
        }),
        "{findings:?}"
    );
    assert_eq!(host.commands().len(), commands, "{:?}", host.commands());
}

/// One confirmed failed service: both active-state looks, then its
/// result and main-process status (#3094 bridge-herdr-path).
fn script_failed_service(host: &ScriptedHost, unit: &str, result: &str, status: &str) {
    script_unit_states(host, unit, &["failed", "failed"]);
    host.answer(
        &format!("show {unit}"),
        0,
        &format!("Result={result}\nExecMainStatus={status}\n"),
        "",
    );
}

#[test]
fn watch_never_repairs_a_service_that_failed_with_78() {
    // #3094 bridge-herdr-path: RestartPreventExitStatus=78 stops
    // systemd, and this stops the watch clearing the start limit on
    // every pass. A pin still decides first, an unanswered query
    // repairs nothing, and every other failure keeps its repair.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let mut state = PinState::default();

    // Both results a 78 failure sits in, twice and then check-only.
    // A real user manager reported `Result=start-limit-hit` with
    // `ExecMainStatus=78` for a transient unit exiting 78 under a
    // start limit, which is exactly where a bridge without
    // `RestartPreventExitStatus=78` lands within about a minute.
    for (result, check_only) in [
        ("exit-code", false),
        ("start-limit-hit", false),
        ("start-limit-hit", false),
        ("start-limit-hit", true),
    ] {
        script_failed_service(&host, "bridge.service", result, "78");
        let findings = pin_pass(&fixture, &host, &config, &mut state, check_only);
        let unit = finding_for(&findings, "unit", "bridge.service");
        assert_eq!(unit["ok"], false, "{result}: {unit}");
        assert_eq!(unit["repair"], Value::Null, "{result}: {unit}");
        let detail = unit["detail"].as_str().unwrap();
        assert!(
            detail.contains("permanent configuration failure")
                && detail.contains(&format!("Result={result}, exit status 78"))
                && detail.contains(
                    "systemctl --user reset-failed bridge.service and systemctl --user start bridge.service"
                ),
            "{detail}"
        );
    }
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // A pin over the same failure holds it, noticed as a pin.
    let pin = write_turnover_pin(&registry, "bridge.service", "held for the window\n");
    script_failed_service(&host, "bridge.service", "exit-code", "78");
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], true, "{unit}");
    assert_eq!(unit["pinned"], true, "{unit}");
    assert!(!changed_anything(&host), "{:?}", host.commands());
    fs::remove_file(&pin).unwrap();

    // A properties query that cannot answer is could-not-check.
    script_unit_states(&host, "bridge.service", &["failed", "failed"]);
    host.answer("show bridge.service", 1, "", REFUSED);
    host.answer("show bridge.service", 1, "", REFUSED);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], Value::Null, "{unit}");
    assert_eq!(unit["warning"], "could-not-check", "{unit}");
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Exit 1 repairs exactly as before, under either result: a start
    // limit alone is the crash loop the watch exists to clear.
    for (result, starts) in [("exit-code", 1), ("start-limit-hit", 2)] {
        script_failed_service(&host, "bridge.service", result, "1");
        script_unit_states(&host, "bridge.service", &["active"]);
        let findings = pin_pass(&fixture, &host, &config, &mut state, false);
        let unit = finding_for(&findings, "unit", "bridge.service");
        assert_eq!(unit["ok"], true, "{result}: {unit}");
        assert_eq!(command_count(&host, "reset-failed bridge.service"), starts);
        assert_eq!(command_count(&host, "start bridge.service"), starts);
    }

    // A signal is not an exit code, whatever its status says.
    script_failed_service(&host, "bridge.service", "signal", "78");
    script_unit_states(&host, "bridge.service", &["active"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(&findings, "unit", "bridge.service")["ok"],
        true,
        "{findings:?}"
    );
    assert_eq!(command_count(&host, "start bridge.service"), 3);

    // An inactive service is not asked for a main-process status.
    let before = host.commands().len();
    script_unit_states(&host, "bridge.service", &["inactive", "inactive", "active"]);
    pin_pass(&fixture, &host, &config, &mut state, false);
    assert!(
        host.commands()[before..].iter().all(|command| {
            !(command.contains("show bridge.service") && command.contains("ExecMainStatus"))
        }),
        "{:?}",
        &host.commands()[before..]
    );
    assert_eq!(command_count(&host, "start bridge.service"), 4);

    // Neither is a configured timer, which carries no such status.
    let timer_config = RestoreConfig {
        units: vec!["tick.timer".to_owned()],
        ..config.clone()
    };
    let before = host.commands().len();
    script_unit_states(&host, "tick.timer", &["failed", "failed", "active"]);
    let findings = pin_pass(&fixture, &host, &timer_config, &mut state, false);
    assert_eq!(finding_for(&findings, "unit", "tick.timer")["ok"], true);
    assert!(
        host.commands()[before..].iter().all(|command| {
            !(command.contains("show tick.timer") && command.contains("ExecMainStatus"))
        }),
        "{:?}",
        &host.commands()[before..]
    );
    assert_eq!(command_count(&host, "start tick.timer"), 1);
}

#[test]
fn watch_never_repairs_a_timer_whose_service_failed_with_78() {
    // #3094 bridge-herdr-path: a schedule-broken timer's repair can
    // start its service twice over, through a Persistent catch-up on
    // the restart and directly when the schedule stays broken. Both
    // hold while that service sits at 78, and no cooldown is spent, so
    // the timer repairs at once once an operator fixes the service.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = broken_observer_config(&fixture, "inactive");
    let mut state = PinState::default();
    let failed = |host: &ScriptedHost, result: &str, status: &str| {
        host.answer(
            "show observer.service",
            0,
            &format!("ActiveState=failed\nResult={result}\nExecMainStatus={status}\n"),
            "",
        );
    };

    for check_only in [false, true] {
        script_broken_observer(&host, "inactive");
        script_observer_triggers(&host, "observer.service");
        failed(&host, "start-limit-hit", "78");
        let findings = pin_pass(&fixture, &host, &config, &mut state, check_only);
        let timer = finding_for(&findings, "timer", "observer.timer");
        assert_eq!(timer["ok"], false, "{timer}");
        assert_eq!(timer["repair"], Value::Null, "{timer}");
        assert!(timer.get("cooldown").is_none(), "{timer}");
        let detail = timer["detail"].as_str().unwrap();
        assert!(
            detail.contains("timer is inactive")
                && detail.contains("does not restart the timer or start observer.service")
                && detail.contains("Result=start-limit-hit, exit status 78")
                && detail.contains("systemctl --user reset-failed observer.service"),
            "{detail}"
        );
    }
    assert!(state.repaired.is_empty(), "{:?}", state.repaired);
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // A pin over the same failure still decides first.
    let pin = write_turnover_pin(&registry, "observer.service", "service held");
    script_broken_observer(&host, "inactive");
    script_observer_triggers(&host, "observer.service");
    failed(&host, "exit-code", "78");
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(timer["pinned"], true, "{timer}");
    assert!(!changed_anything(&host), "{:?}", host.commands());
    fs::remove_file(&pin).unwrap();

    // A service query that cannot answer is could-not-check.
    script_broken_observer(&host, "inactive");
    script_observer_triggers(&host, "observer.service");
    host.answer("show observer.service", 1, "", REFUSED);
    host.answer("show observer.service", 1, "", REFUSED);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], Value::Null, "{timer}");
    assert_eq!(timer["warning"], "could-not-check", "{timer}");
    assert!(state.repaired.is_empty(), "{:?}", state.repaired);
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Fixed and started by hand, the same timer repairs immediately:
    // no earlier refusal spent its cooldown.
    script_broken_observer(&host, "inactive");
    script_observer_triggers(&host, "observer.service");
    host.answer(
        "show observer.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
    script_fresh_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(
        timer["repair"]["actions"],
        json!(["systemctl --user restart observer.timer"]),
        "{timer}"
    );
}

#[test]
fn watch_herdr_duty_never_starts_a_unit_that_failed_with_78() {
    // #3094 bridge-herdr-path: the herdr duty's start has no pin in
    // front of it, so it needs the 78 judgement of its own. The row
    // stays failing whatever the query answers, because the server
    // itself is confirmed down.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = RestoreConfig {
        units: Vec::new(),
        herdr_unit: Some("herdr-server.service".to_owned()),
        ..config(&fixture, None)
    };
    let mut state = PinState::default();
    fixture.client.fail_panes.store(true, Ordering::Relaxed);

    for check_only in [false, true] {
        host.answer(
            "show herdr-server.service",
            0,
            "ActiveState=failed\nResult=start-limit-hit\nExecMainStatus=78\n",
            "",
        );
        let findings = pin_pass(&fixture, &host, &config, &mut state, check_only);
        let herdr = finding_for(&findings, "herdr", "server");
        assert_eq!(herdr["ok"], false, "{herdr}");
        assert_eq!(herdr["repair"], Value::Null, "{herdr}");
        let detail = herdr["detail"].as_str().unwrap();
        assert!(
            detail.contains("does not answer")
                && detail.contains("does not start herdr-server.service")
                && detail.contains("Result=start-limit-hit, exit status 78")
                && detail.contains("systemctl --user reset-failed herdr-server.service"),
            "{detail}"
        );
    }
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Uncheckable starts nothing either, and says why.
    host.answer("show herdr-server.service", 1, "", REFUSED);
    host.answer("show herdr-server.service", 1, "", REFUSED);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let herdr = finding_for(&findings, "herdr", "server");
    assert_eq!(herdr["ok"], false, "{herdr}");
    assert_eq!(herdr["repair"], Value::Null, "{herdr}");
    assert!(
        herdr["detail"]
            .as_str()
            .unwrap()
            .contains("could not be checked"),
        "{herdr}"
    );
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // An ordinary stopped unit still gets its start.
    host.answer(
        "show herdr-server.service",
        0,
        "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        "",
    );
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let herdr = finding_for(&findings, "herdr", "server");
    assert_eq!(
        herdr["repair"]["action"], "systemctl --user start herdr-server.service",
        "{herdr}"
    );
    assert_eq!(command_count(&host, "start herdr-server.service"), 1);
}

#[test]
fn watch_unit_repair_honours_a_pin_once_per_episode() {
    // #1422 watch-unit-repair-honours-pins: a pinned inactive unit is
    // held, not restarted, and noticed once; unpinned it is repaired.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let pin = write_turnover_pin(&registry, "bridge.service", "held for the window\n");
    let mut state = PinState::default();

    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], true, "{unit}");
    assert_eq!(unit["pinned"], true, "{unit}");
    assert_eq!(unit["pin_path"], pin.display().to_string(), "{unit}");
    assert_eq!(unit["pin_notice"], true, "{unit}");
    assert_eq!(unit["repair"], Value::Null, "{unit}");
    let detail = unit["detail"].as_str().unwrap();
    assert!(
        detail.contains("not active (inactive)")
            && detail.contains(&pin.display().to_string())
            && detail.contains("held for the window"),
        "{detail}"
    );
    assert!(
        host.commands()
            .iter()
            .all(|command| command.contains(" show ")),
        "shows only: {:?}",
        host.commands()
    );
    assert_eq!(state.noted.len(), 1, "{:?}", state.noted);
    assert!(
        state.noted["unit:bridge.service"].contains("sha256:")
            && !state.noted["unit:bridge.service"].contains("held for"),
        "path plus digest, never the reason: {:?}",
        state.noted
    );

    // The same pin again: held state, no second notice.
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], true, "{unit}");
    assert!(unit.get("pin_notice").is_none(), "{unit}");
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Removing the pin repairs it, reset-failed and start.
    fs::remove_file(&pin).unwrap();
    script_unit_states(&host, "bridge.service", &["inactive", "inactive", "active"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], true, "{unit}");
    assert!(
        unit["detail"].as_str().unwrap().contains("started"),
        "{unit}"
    );
    assert_eq!(command_count(&host, "reset-failed bridge.service"), 1);
    assert_eq!(command_count(&host, "start bridge.service"), 1);
    assert!(state.noted.is_empty(), "{:?}", state.noted);

    // The same pin re-added notices again; a new reason, then the
    // registry path with that reason, are each a new pin.
    write_turnover_pin(&registry, "bridge.service", "held for the window\n");
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(&findings, "unit", "bridge.service")["pin_notice"],
        true,
        "{findings:?}"
    );
    write_turnover_pin(&registry, "bridge.service", "a later window\n");
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(&findings, "unit", "bridge.service")["pin_notice"],
        true,
        "{findings:?}"
    );
    fs::remove_file(&pin).unwrap();
    fs::write(registry.join("turnover.pin"), "a later window\n").unwrap();
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["pin_notice"], true, "{unit}");
    assert_eq!(command_count(&host, "start bridge.service"), 1);
}

#[test]
fn watch_registry_pin_holds_two_units_with_separate_notices() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        units: vec!["bridge.service".to_owned(), "other.service".to_owned()],
        ..config(&fixture, None)
    };
    fs::write(registry.join("turnover.pin"), "whole registry held\n").unwrap();
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    script_unit_states(&host, "other.service", &["failed", "failed"]);
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    for unit in ["bridge.service", "other.service"] {
        let row = finding_for(&findings, "unit", unit);
        assert_eq!(row["ok"], true, "{row}");
        assert_eq!(row["pin_notice"], true, "{row}");
        assert!(row["detail"].as_str().unwrap().contains("whole registry"));
    }
    assert_eq!(state.noted.len(), 2, "{:?}", state.noted);
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_active_pin_consumes_no_notice_and_check_only_mutates_no_pin_state() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let pin = write_turnover_pin(&registry, "bridge.service", "held for the window");
    let mut state = PinState::default();

    script_unit_states(&host, "bridge.service", &["active"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], true, "{unit}");
    assert_eq!(unit["pinned"], true, "{unit}");
    assert!(unit.get("pin_notice").is_none(), "{unit}");
    assert!(
        unit["detail"]
            .as_str()
            .unwrap()
            .starts_with("active; pinned by "),
        "{unit}"
    );
    assert!(state.noted.is_empty(), "{:?}", state.noted);

    // Check-only shows the held row and records nothing.
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, true);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], true, "{unit}");
    assert_eq!(unit["pinned"], true, "{unit}");
    assert!(unit.get("pin_notice").is_none(), "{unit}");
    assert!(state.noted.is_empty(), "{:?}", state.noted);

    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(&findings, "unit", "bridge.service")["pin_notice"],
        true,
        "{findings:?}"
    );
    // Check-only unpinned mutates nothing either.
    let noted = state.noted.clone();
    fs::remove_file(&pin).unwrap();
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, true);
    assert_eq!(
        finding_for(&findings, "unit", "bridge.service")["ok"],
        false,
        "{findings:?}"
    );
    assert_eq!(state.noted, noted);
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_invalid_pin_fails_closed_and_unchecked_or_duty_off_keeps_pin_state() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let mut config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let pin = write_turnover_pin(&registry, "bridge.service", "  \n");
    let mut state = PinState::default();

    // Empty is not a pin, and not repair-anyway: active and inactive
    // both fail, with the fact and the reader error.
    script_unit_states(&host, "bridge.service", &["active"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], false, "{unit}");
    assert!(unit.get("pinned").is_none(), "{unit}");
    assert!(
        unit["detail"].as_str().unwrap().contains("active")
            && unit["detail"].as_str().unwrap().contains("names no reason"),
        "{unit}"
    );
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], false, "{unit}");
    assert_eq!(unit["repair"], Value::Null, "{unit}");
    assert!(!changed_anything(&host), "{:?}", host.commands());
    assert!(state.noted.is_empty());

    // A valid pin held once; refused systemctl stays could-not-check
    // and leaves that state alone.
    fs::write(&pin, "held for the window").unwrap();
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    pin_pass(&fixture, &host, &config, &mut state, false);
    let noted = state.noted.clone();
    assert_eq!(noted.len(), 1);
    host.answer("show bridge.service", 1, "", REFUSED);
    host.answer("show bridge.service", 1, "", REFUSED);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let unit = finding_for(&findings, "unit", "bridge.service");
    assert_eq!(unit["ok"], Value::Null, "{unit}");
    assert_eq!(unit["warning"], "could-not-check", "{unit}");
    assert!(unit.get("pinned").is_none(), "{unit}");
    assert_eq!(state.noted, noted);

    // The duty off reads no pin -- this one is now empty -- and
    // mutates nothing.
    fs::write(&pin, "").unwrap();
    config.duties.unit_repair = false;
    let commands = host.commands().len();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(&findings, "duty", "unit_repair")["skipped"],
        "skipped-by-config",
        "{findings:?}"
    );
    assert_eq!(host.commands().len(), commands, "{:?}", host.commands());
    assert_eq!(state.noted, noted);
}

#[test]
fn watch_pin_reason_is_one_bounded_line_with_controls_shown() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    write_turnover_pin(
        &registry,
        "bridge.service",
        &format!("first \u{1b}\n{}", "x".repeat(400)),
    );
    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let detail = finding_for(&findings, "unit", "bridge.service")["detail"]
        .as_str()
        .unwrap();
    assert!(
        !detail.contains('\n') && !detail.contains('\u{1b}'),
        "{detail}"
    );
    assert!(detail.contains(r"first \u{1b} "), "{detail}");
    // 13 shown characters before the run, so 287 of the 300 remain.
    assert!(detail.ends_with(&"x".repeat(287)), "{detail}");
    assert!(!detail.ends_with(&"x".repeat(288)), "{detail}");
}

#[test]
fn watch_pinned_stopped_timer_is_held_and_consumes_no_stop_report() {
    // Opted into repair: held, never restarted, no cooldown spent.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = RestoreConfig {
        units: Vec::new(),
        timers: vec![TimerWatch {
            unknown: Default::default(),
            unit: "audit.timer".to_owned(),
            max_age_seconds: 1800,
            repair_stopped: true,
        }],
        ..config(&fixture, None)
    };
    write_turnover_pin(&registry, "audit.timer", "timer held");
    host.answer(
        "show audit.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=inactive\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=\nLastTriggerUSec=@1999990000\n",
        "",
    );
    host.answer(
        "show audit.timer --timestamp=unix -p LoadState",
        0,
        "LoadState=loaded\nActiveState=inactive\n",
        "",
    );
    host.answer(
        "show audit.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=audit.service\n",
        "",
    );
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "audit.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(timer["pin_notice"], true, "{timer}");
    assert!(timer["detail"]
        .as_str()
        .unwrap()
        .contains("timer is inactive"));
    assert!(state.stopped.is_empty(), "{:?}", state.stopped);
    assert!(state.repaired.is_empty(), "{:?}", state.repaired);
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Operator-stopped: the pin is read before the #1277 noting, so
    // that report is still owed when the pin goes.
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = timer_config(&fixture, "audit.timer");
    write_turnover_pin(&registry, "audit.timer", "timer held");
    script_stopped_timer(&host);
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "audit.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert!(timer.get("operator_stopped").is_none(), "{timer}");
    assert!(state.stopped.is_empty(), "{:?}", state.stopped);
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_healthy_timer_pin_keeps_the_service_failure_fact() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = timer_config(&fixture, "observer.timer");
    let pin = write_turnover_pin(&registry, "observer.timer", "timer held");
    let mut state = PinState::default();

    script_fresh_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .starts_with("keeps its schedule; pinned by "),
        "{timer}"
    );
    assert!(state.noted.is_empty(), "healthy consumes no notice");

    // Its service failed: still failing, pin named beside it.
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1999999990\n",
        "",
    );
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        "Triggers=observer.service\n",
        "",
    );
    host.answer(
        "show observer.service",
        0,
        "ActiveState=failed\nResult=exit-code\nExecMainStatus=1\n",
        "",
    );
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], false, "{timer}");
    assert_eq!(timer["pinned"], true, "{timer}");
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .contains("failed on its last run")
            && timer["detail"].as_str().unwrap().contains("timer held"),
        "{timer}"
    );

    // An invalid pin fails the otherwise healthy row.
    fs::write(&pin, "").unwrap();
    script_fresh_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], false, "{timer}");
    assert!(timer["detail"]
        .as_str()
        .unwrap()
        .contains("names no reason"));
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_stale_timer_honours_its_service_pin_without_spending_the_cooldown() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = timer_config(&fixture, "observer.timer");
    let pin = write_turnover_pin(&registry, "observer.service", "");
    let mut state = PinState::default();

    // Invalid first: failing, no start, no timer restart as a
    // fallback, no cooldown.
    script_stale_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], false, "{timer}");
    assert!(timer["detail"]
        .as_str()
        .unwrap()
        .contains("names no reason"));
    assert!(state.repaired.is_empty(), "{:?}", state.repaired);
    assert!(!changed_anything(&host), "{:?}", host.commands());

    fs::write(&pin, "service held").unwrap();
    script_stale_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(timer["pin_notice"], true, "{timer}");
    assert_eq!(timer["pin_path"], pin.display().to_string(), "{timer}");
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .contains("observer.service")
            && timer["detail"].as_str().unwrap().contains("service held"),
        "{timer}"
    );
    assert!(state.repaired.is_empty(), "{:?}", state.repaired);
    assert!(!changed_anything(&host), "{:?}", host.commands());

    // Removing the service pin starts the resolved service, with no
    // Triggers re-query for the repair.
    fs::remove_file(&pin).unwrap();
    script_stale_observer(&host);
    script_fresh_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(
        timer["repair"]["actions"],
        json!(["systemctl --user start observer.service"]),
        "{timer}"
    );
    assert_eq!(command_count(&host, "start observer.service"), 1);
    assert_eq!(command_count(&host, "restart observer.timer"), 0);
    // Three problems plus the fresh recheck's service check.
    assert_eq!(
        command_count(&host, "-p Triggers"),
        4,
        "{:?}",
        host.commands()
    );
}

#[test]
fn watch_pin_is_read_before_the_timer_cooldown() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let config = timer_config(&fixture, "observer.timer");
    let mut state = PinState::default();

    script_stale_observer(&host);
    script_fresh_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    assert_eq!(
        finding_for(&findings, "timer", "observer.timer")["ok"],
        true,
        "{findings:?}"
    );
    let repaired = state.repaired.clone();
    assert_eq!(repaired.len(), 1);

    // Still inside the window, now pinned: held, not cooldown.
    write_turnover_pin(&registry, "observer.service", "service held");
    script_stale_observer(&host);
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], true, "{timer}");
    assert_eq!(timer["pin_notice"], true, "{timer}");
    assert!(timer.get("cooldown").is_none(), "{timer}");
    assert_eq!(state.repaired, repaired);
    assert_eq!(command_count(&host, "start observer.service"), 1);
}

/// One schedule-broken observer problem, without its `Triggers`
/// answer: active with no next elapse, or a loaded inactive or
/// failed timer.
fn script_broken_observer(host: &ScriptedHost, active: &str) {
    if active == "active" {
        host.answer(
            "show observer.timer --timestamp=unix -p ActiveState",
            0,
            "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=infinity\nLastTriggerUSec=@1990000000\n",
            "",
        );
        host.answer(
            "show observer.timer --timestamp=unix -p SubState",
            0,
            "SubState=waiting\n",
            "",
        );
    } else {
        host.answer(
            "show observer.timer --timestamp=unix -p ActiveState",
            0,
            &format!(
                "ActiveState={active}\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=\nLastTriggerUSec=@1990000000\n"
            ),
            "",
        );
        host.answer(
            "show observer.timer --timestamp=unix -p LoadState",
            0,
            &format!("LoadState=loaded\nActiveState={active}\n"),
            "",
        );
    }
}

fn script_observer_triggers(host: &ScriptedHost, triggers: &str) {
    host.answer(
        "show observer.timer --timestamp=unix -p Triggers",
        0,
        &format!("Triggers={triggers}\n"),
        "",
    );
}

/// The observer entry that makes `active` schedule-broken: only an
/// inactive timer needs `repair_stopped` to take that path.
fn broken_observer_config(fixture: &Fixture, active: &str) -> RestoreConfig {
    let mut config = timer_config(fixture, "observer.timer");
    config.timers[0].repair_stopped = active == "inactive";
    config
}

#[test]
fn watch_schedule_broken_timer_never_restarts_around_a_service_pin() {
    // A timer restart is itself a start of its service (#1422): a
    // Persistent=true calendar timer triggers a missed service
    // immediately on activation. So in every schedule-broken form a
    // pinned service holds the whole repair, with no restart at all,
    // and an invalid service pin fails closed before any mutation.
    for active in ["active", "inactive", "failed"] {
        for (reason, pinned) in [("service held", true), ("", false)] {
            let fixture = Fixture::new();
            let host = ScriptedHost::new();
            let registry = fixture.root.join("registry");
            let config = broken_observer_config(&fixture, active);
            let pin = write_turnover_pin(&registry, "observer.service", reason);
            script_broken_observer(&host, active);
            script_observer_triggers(&host, "observer.service");
            let mut state = PinState::default();
            let findings = pin_pass(&fixture, &host, &config, &mut state, false);
            let timer = finding_for(&findings, "timer", "observer.timer");
            if pinned {
                assert_eq!(timer["ok"], true, "{active}: {timer}");
                assert_eq!(timer["pinned"], true, "{active}: {timer}");
                assert_eq!(timer["pin_notice"], true, "{active}: {timer}");
                assert_eq!(
                    timer["pin_path"],
                    pin.display().to_string(),
                    "{active}: {timer}"
                );
                assert!(
                    timer["detail"].as_str().unwrap().contains("held by")
                        && timer["detail"]
                            .as_str()
                            .unwrap()
                            .contains("for observer.service: service held"),
                    "{active}: {timer}"
                );
            } else {
                assert_eq!(timer["ok"], false, "{active}: {timer}");
                assert!(timer.get("pinned").is_none(), "{active}: {timer}");
                assert!(timer.get("pin_notice").is_none(), "{active}: {timer}");
                assert!(
                    timer["detail"]
                        .as_str()
                        .unwrap()
                        .contains("nothing repaired, invalid pin")
                        && timer["detail"]
                            .as_str()
                            .unwrap()
                            .contains("names no reason"),
                    "{active}: {timer}"
                );
            }
            assert_eq!(timer["repair"], Value::Null, "{active}: {timer}");
            assert!(timer.get("cooldown").is_none(), "{active}: {timer}");
            assert!(state.repaired.is_empty(), "{active}: {:?}", state.repaired);
            assert!(state.stopped.is_empty(), "{active}: {:?}", state.stopped);
            assert_eq!(
                command_count(&host, "restart observer.timer"),
                0,
                "{active}"
            );
            assert!(!changed_anything(&host), "{active}: {:?}", host.commands());
            assert_eq!(
                command_count(&host, "-p Triggers"),
                1,
                "{active}: {:?}",
                host.commands()
            );
        }
    }
}

#[test]
fn watch_timer_restart_needs_a_checkable_trigger() {
    // No restart on the assumption there is no service (#1422).
    // Triggers refused twice is could-not-check and keeps pin state;
    // an answer naming no one checkable unit (empty, as a not-found
    // timer answers, or several units) keeps the confirmed problem
    // failing, unrepaired and with no cooldown spent.
    let noted = |state: &mut PinState| {
        state
            .noted
            .insert("timer:observer.timer".to_owned(), "old pin".to_owned());
    };
    for timer_pinned in [false, true] {
        let fixture = Fixture::new();
        let host = ScriptedHost::new();
        let config = broken_observer_config(&fixture, "inactive");
        if timer_pinned {
            write_turnover_pin(
                &fixture.root.join("registry"),
                "observer.timer",
                "timer held",
            );
        }
        script_broken_observer(&host, "inactive");
        for _ in 0..2 {
            host.answer(
                "show observer.timer --timestamp=unix -p Triggers",
                1,
                "",
                REFUSED,
            );
        }
        let mut state = PinState::default();
        noted(&mut state);
        let findings = pin_pass(&fixture, &host, &config, &mut state, false);
        let timer = finding_for(&findings, "timer", "observer.timer");
        if timer_pinned {
            // The timer's own pin already holds every repair, so the
            // unread Triggers cannot unhold it into could-not-check.
            assert_eq!(timer["ok"], true, "{timer}");
            assert_eq!(timer["pinned"], true, "{timer}");
        } else {
            assert_eq!(timer["ok"], Value::Null, "{timer}");
            assert_eq!(timer["warning"], "could-not-check", "{timer}");
            assert!(
                timer["detail"]
                    .as_str()
                    .unwrap()
                    .contains("timer is inactive; not restarted:"),
                "{timer}"
            );
            assert_eq!(state.noted.len(), 1, "could-not-check keeps pin state");
            assert_eq!(state.noted["timer:observer.timer"], "old pin");
        }
        assert!(state.repaired.is_empty(), "{:?}", state.repaired);
        assert!(!changed_anything(&host), "{:?}", host.commands());
        assert_eq!(
            command_count(&host, "-p Triggers"),
            2,
            "{:?}",
            host.commands()
        );
    }
    // Schedule-broken and stale alike: the stale restart with no
    // resolved service was the same assumption.
    for triggers in ["", "observer.service other.service"] {
        let fixture = Fixture::new();
        let host = ScriptedHost::new();
        let config = broken_observer_config(&fixture, "failed");
        script_broken_observer(&host, "failed");
        script_observer_triggers(&host, triggers);
        let mut state = PinState::default();
        noted(&mut state);
        let findings = pin_pass(&fixture, &host, &config, &mut state, false);
        let timer = finding_for(&findings, "timer", "observer.timer");
        assert_eq!(timer["ok"], false, "{triggers:?}: {timer}");
        assert_eq!(
            timer["detail"], "timer is failed; not restarted, Triggers names no checkable unit",
            "{triggers:?}: {timer}"
        );
        assert_eq!(timer["repair"], Value::Null, "{timer}");
        assert!(state.repaired.is_empty(), "{:?}", state.repaired);
        assert!(state.noted.is_empty(), "seen unpinned forgets the notice");
        assert!(!changed_anything(&host), "{:?}", host.commands());
    }
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = timer_config(&fixture, "observer.timer");
    host.answer(
        "show observer.timer --timestamp=unix -p ActiveState",
        0,
        "ActiveState=active\nNextElapseUSecRealtime=\nNextElapseUSecMonotonic=1d 2h\nLastTriggerUSec=@1990000000\n",
        "",
    );
    script_observer_triggers(&host, "");
    let mut state = PinState::default();
    let findings = pin_pass(&fixture, &host, &config, &mut state, false);
    let timer = finding_for(&findings, "timer", "observer.timer");
    assert_eq!(timer["ok"], false, "{timer}");
    assert!(
        timer["detail"]
            .as_str()
            .unwrap()
            .ends_with("; not restarted, Triggers names no checkable unit"),
        "{timer}"
    );
    assert!(state.repaired.is_empty(), "{:?}", state.repaired);
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

#[test]
fn watch_pin_notice_survives_a_restart_through_health_json() {
    let fixture = Fixture::new();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    write_turnover_pin(&registry, "bridge.service", "held for the window");
    let options = WatchOptions {
        agent_watch_state_dir: None,
        interval: Duration::from_secs(60),
        once: true,
        check_only: false,
        wrkslots: None,
        state_dir: Some(fixture.root.join("watch")),
        queue_stale: Duration::from_secs(600),
    };
    let unit_row = |health: &Value| {
        health["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == "unit")
            .unwrap()
            .clone()
    };

    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let first =
        crate::restore::watch(&fixture.client, &registry, &host, &config, &options, None).unwrap();
    assert_eq!(unit_row(&first)["pin_notice"], true, "{first}");
    assert!(
        first["pin_noted"]["unit:bridge.service"]
            .as_str()
            .is_some_and(|value| value.contains("sha256:")),
        "{first}"
    );

    script_unit_states(&host, "bridge.service", &["inactive", "inactive"]);
    let second =
        crate::restore::watch(&fixture.client, &registry, &host, &config, &options, None).unwrap();
    let unit = unit_row(&second);
    assert_eq!(unit["ok"], true, "{unit}");
    assert!(unit.get("pin_notice").is_none(), "{unit}");
    assert_eq!(second["pin_noted"], first["pin_noted"]);
    assert!(!changed_anything(&host), "{:?}", host.commands());
}

/// A Claude Code agent the reboot killed, as `dead_agent` makes a Codex one.
fn dead_claude_agent(fixture: &Fixture) -> AgentRecord {
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("lane").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    record
}

/// Pretend these Claude Code configuration directories until the guard drops.
struct PretendClaudeRoots;

impl Drop for PretendClaudeRoots {
    fn drop(&mut self) {
        crate::subagents::revive::CLAUDE_CONFIG_ROOTS.with(|cell| *cell.borrow_mut() = None);
    }
}

#[must_use]
fn pretend_claude_roots(roots: Vec<PathBuf>) -> PretendClaudeRoots {
    crate::subagents::revive::CLAUDE_CONFIG_ROOTS.with(|cell| *cell.borrow_mut() = Some(roots));
    PretendClaudeRoots
}

#[test]
fn restore_starts_a_claude_agent_fresh_when_its_transcript_is_gone_and_says_so() {
    let fixture = Fixture::new();
    let old = dead_claude_agent(&fixture);
    let old_session = old.native_session.clone().unwrap().value;
    let claude = fixture.root.join("claude-config");
    fs::create_dir_all(claude.join("projects")).unwrap();
    let _roots = pretend_claude_roots(vec![claude]);
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    // A fresh start is its own revive site (#3437 review), so its
    // carry has to reach the report and leave with it too.
    super::unrestored_carry(&registry, "lane", &old.token, &["old-1"]);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = &report["agents"][0];
    assert_eq!(row["action"], "revived-fresh", "{report:#}");
    assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
    assert_ne!(published_carry_gone(&fixture, "lane", &report), old.token);
    let session = row["session"].as_str().unwrap().to_owned();
    assert_ne!(session, old_session);
    assert!(row["warning"].as_str().unwrap().contains("FRESH"), "{row}");
    assert!(row["reason"].as_str().unwrap().contains(&old_session));
    assert!(
        !row["first_prompt"]
            .as_str()
            .unwrap_or_default()
            .starts_with("not queued"),
        "{row}"
    );
    assert_eq!(report["fresh_starts"].as_array().unwrap().len(), 1);
    let revived = fixture.manager().load("lane").unwrap();
    assert_eq!(revived.native_session.unwrap().value, session);
    assert!(!revived.extra.contains_key("fresh_revive"));
    assert!(revived
        .arguments
        .starts_with(&["--session-id".to_owned(), session.clone()]));
    let lineage = crate::lineage::read(&registry, "lane").unwrap();
    let entry = lineage
        .entries
        .iter()
        .find(|entry| entry["relation"] == "fresh-after-restore")
        .expect("fresh-after-restore entry");
    assert_eq!(entry["session"], session.as_str());
    assert_eq!(entry["predecessor"]["session"], old_session.as_str());
    assert!(entry["reason"]
        .as_str()
        .unwrap()
        .contains("cannot be resumed"));
    let notice =
        crate::restore::read_report(&fixture.root.join("reports").join(format!("{BOOT}.json")))
            .unwrap();
    assert_eq!(notice["agents"][0]["action"], "revived-fresh");
    // Owner 358: restore rides the revive's orientation and adds no
    // second one of its own; its warning still queues behind it.
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert_eq!(
        runs.iter()
            .filter(|text| text.contains("Run agentctl orientation to read this again."))
            .count(),
        1,
        "{runs:?}"
    );
    assert_eq!(
        runs[0],
        crate::orientation::render(
            Some("lane"),
            None,
            &crate::orientation::default_markers(),
            false,
        )
    );
    // The row names the teaching's actual state, so a boot log can't
    // read clean over a lane that never got it.
    assert_eq!(row["orientation"]["state"], "delivered", "{row}");
    assert_eq!(row["orientation"]["delivered"], true, "{row}");
}

#[test]
fn a_paused_fresh_restore_queues_the_teaching_and_says_it_hasnt_landed() {
    let fixture = Fixture::new();
    let mut old = dead_claude_agent(&fixture);
    old.paused = true;
    fixture.manager().save(&old).unwrap();
    let claude = fixture.root.join("claude-config");
    fs::create_dir_all(claude.join("projects")).unwrap();
    let _roots = pretend_claude_roots(vec![claude]);
    let host = ScriptedHost::new();
    let report = restore(
        &fixture.client,
        &fixture.root.join("registry"),
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();
    let row = &report["agents"][0];
    assert_eq!(row["action"], "revived-fresh", "{report:#}");
    assert_eq!(row["orientation"]["state"], "pending", "{row}");
    assert_eq!(row["orientation"]["delivered"], false, "{row}");
    assert!(
        fixture.client.runs.lock().unwrap().is_empty(),
        "a paused lane drains nothing"
    );
    let queue = fixture.manager().queue("lane").unwrap();
    let id = row["orientation"]["message_id"].as_str().unwrap();
    assert!(
        queue.join(format!("inbox/{id}.json")).exists(),
        "queued as its barrier"
    );
    // The warning queues behind that barrier too. An ordinary send
    // refused a paused lane outright, so the lane resumed taught
    // but never told it had started fresh.
    assert!(
        row["first_prompt"]
            .as_str()
            .is_some_and(|text| { text.starts_with("queued and held") && text.contains("paused") }),
        "{row}"
    );
    let warning = fs::read_dir(queue.join("inbox"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.starts_with("restore-fresh-"))
        .unwrap_or_else(|| panic!("no fresh warning queued for the resume: {row}"));
    assert_eq!(
        agent::receipt(&queue, warning.trim_end_matches(".json"))
            .unwrap()
            .0["state"],
        "held"
    );
}

#[test]
fn restore_resumes_a_claude_agent_whose_transcript_exists_or_cannot_be_checked() {
    for with_transcript in [true, false] {
        let fixture = Fixture::new();
        let old = dead_claude_agent(&fixture);
        let session = old.native_session.clone().unwrap().value;
        let claude = fixture.root.join("claude-config");
        if with_transcript {
            let encoded: String = old
                .cwd
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let project = claude.join("projects").join(encoded);
            fs::create_dir_all(&project).unwrap();
            fs::write(project.join(format!("{session}.jsonl")), "{}\n").unwrap();
        }
        // Without a projects directory there is nowhere to look, so no verdict: resume.
        let _roots = pretend_claude_roots(vec![claude]);
        let host = ScriptedHost::new();
        let report = restore(
            &fixture.client,
            &fixture.root.join("registry"),
            &host,
            &config(&fixture, None),
            &options(None),
        )
        .unwrap();
        assert_eq!(report["agents"][0]["action"], "revived", "{report:#}");
        let revived = fixture.manager().load("lane").unwrap();
        assert_eq!(revived.native_session.unwrap().value, session);
        assert!(report["fresh_starts"].as_array().unwrap().is_empty());
        assert!(
            !fixture
                .client
                .runs
                .lock()
                .unwrap()
                .iter()
                .any(|text| text.contains("agentctl orientation")),
            "a resumed restore taught nobody"
        );
    }
}

/// A fixture whose registry is a project `.agentctl` declaring the
/// workspace policy `subagents` (the Fake's `workspace`): restore's tidy
/// acts only in a registry's own workspace (#2807).
fn policy_fixture() -> Fixture {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = Fixture::new().with_registry_name(".agentctl");
    // A project profile config must be git-ignored to be read.
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&fixture.root)
        .status()
        .expect("run git init")
        .success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let registry = fixture.root.join(".agentctl");
    fs::create_dir_all(&registry).unwrap();
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
    let profiles = registry.join("profiles.json");
    fs::write(
        &profiles,
        r#"{"schema":"agentctl-profiles/v1","workspace":"subagents","profiles":{}}"#,
    )
    .unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o600)).unwrap();
    fixture
}

/// [`config`] for a [`policy_fixture`], with the `tab_hygiene` duty set.
fn policy_config(fixture: &Fixture, tab_hygiene: bool) -> RestoreConfig {
    let document = json!({
        "schema": "agentctl-restore/v1",
        "units": ["bridge.service"],
        "startup_delay_seconds": 7,
        "report_dir": fixture.root.join("reports"),
        "duties": {"tab_hygiene": tab_hygiene},
    });
    let registry = fixture.root.join(".agentctl");
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    RestoreConfig::load(&registry).unwrap()
}

/// An auto-restored orphan shell whose tab names `lane`, in the lane's cwd.
/// The harness behind it is dead (`dead_panes`), as Herdr reports an
/// auto-restored shell: no agent in the pane.
fn orphan_lane_pane(fixture: &Fixture) {
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "orphan".to_owned(),
        tab_id: "orphan-tab".to_owned(),
        workspace_id: "workspace".to_owned(),
    });
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("orphan".to_owned());
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("orphan-tab".to_owned(), "lane".to_owned());
}

#[test]
fn restore_closes_an_orphan_duplicate_of_a_revived_lane() {
    // #2882: the orphan duplicate now closes in the pre-launch sweep,
    // before the new tab opens; the tidy backstop has nothing left.
    let fixture = policy_fixture();
    dead_agent(&fixture);
    orphan_lane_pane(&fixture);
    // The sweep closes only an empty composer (#2807 M3 re-check).
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(
        report["agents"][0]["disposition"], "resumed-in-place",
        "{report}"
    );
    let rows = report["agents"][0]["dead_named_tabs"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| row["tab_id"] == "orphan-tab"
            && row["action"] == "closed"
            && row["pane_id"] == "orphan"),
        "{report}"
    );
    assert_eq!(report["tidy"], json!([]), "{report}");
    assert!(fixture
        .client
        .closed
        .lock()
        .unwrap()
        .contains(&"orphan".to_owned()));
}

/// One more pane in a tab labelled `label`; `dead` models a harness
/// Herdr auto-restored as a bare shell (no agent reported).
fn named_pane(fixture: &Fixture, pane: &str, tab: &str, workspace: &str, label: &str, dead: bool) {
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: pane.to_owned(),
        tab_id: tab.to_owned(),
        workspace_id: workspace.to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(tab.to_owned(), label.to_owned());
    if dead {
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(pane.to_owned());
    }
}

/// The `dead_named_tabs` row for `tab` in one agent's restore row.
fn dead_row<'a>(row: &'a Value, tab: &str) -> &'a Value {
    row["dead_named_tabs"]
        .as_array()
        .unwrap_or_else(|| panic!("no dead_named_tabs rows: {row}"))
        .iter()
        .find(|dead| dead["tab_id"] == tab)
        .unwrap_or_else(|| panic!("no row for tab {tab}: {row}"))
}

/// One agent's restore row, coordinator or lane.
fn any_agent_row<'a>(report: &'a Value, name: &str) -> &'a Value {
    if report["coordinator"]["name"] == name {
        return &report["coordinator"];
    }
    agent_row(report, name)
}

/// Tabs still carrying `name`: tabs holding a pane labelled `name`,
/// plus unclosed pane-less tabs labelled `name`.
fn tabs_named(fixture: &Fixture, name: &str) -> Vec<String> {
    let labels = fixture.client.labels.lock().unwrap();
    let closed = fixture.client.closed_tabs.lock().unwrap();
    let mut tabs: Vec<String> = Vec::new();
    for pane in fixture.client.panes.lock().unwrap().iter() {
        if labels.get(&pane.tab_id).map(String::as_str) == Some(name)
            && !tabs.contains(&pane.tab_id)
        {
            tabs.push(pane.tab_id.clone());
        }
    }
    for (_, tab, label) in fixture.client.extra_tabs.lock().unwrap().iter() {
        if label == name && !closed.contains(tab) && !tabs.contains(tab) {
            tabs.push(tab.clone());
        }
    }
    tabs
}

/// The reboot lost the recorded pane itself: Herdr answers
/// `pane_not_found` for it and no listing holds it.
fn lose_recorded_pane(fixture: &Fixture, record: &AgentRecord) {
    let pane = record.pane_id.clone().unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|found| found.pane_id != pane);
    fixture.client.herdr_closed.lock().unwrap().insert(pane);
}

/// [`policy_config`] with `coordinator` designated.
fn coordinator_config(fixture: &Fixture, coordinator: &str) -> RestoreConfig {
    let mut config = policy_config(fixture, true);
    config.coordinator = Some(coordinator.to_owned());
    config
}

#[test]
fn restore_replaces_auto_restored_dead_named_tabs() {
    // #2882: Herdr auto-restored a dead shell under each agent's name
    // (the coordinator's included). Restore replaces each one before
    // launching: the recorded tab is reused, the auto-restored
    // duplicate closes pre-launch, and exactly one tab per agent
    // remains. No close touches a new pane.
    let fixture = policy_fixture();
    let names = ["coord", "lane-a", "lane-b", "lane-c"];
    let mut records = Vec::new();
    for name in names {
        records.push(dead_named(&fixture, name));
        named_pane(
            &fixture,
            &format!("{name}-orphan"),
            &format!("{name}-orphan-tab"),
            "workspace",
            name,
            true,
        );
    }
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let closed = fixture.client.closed.lock().unwrap().clone();
    for (name, record) in names.iter().zip(&records) {
        let row = any_agent_row(&report, name);
        assert_eq!(row["action"], "revived", "{name}: {report}");
        let recorded_tab = record.tab_id.as_deref().unwrap();
        assert_eq!(
            dead_row(row, recorded_tab)["action"],
            "reused",
            "{name}: {report}"
        );
        assert_eq!(
            dead_row(row, &format!("{name}-orphan-tab"))["action"],
            "closed",
            "{name}: {report}"
        );
        assert_eq!(tabs_named(&fixture, name).len(), 1, "{name}: {report}");
        // The duplicate closed before the launch: revive's cleanup
        // closed the recorded pane only after the new pane launched.
        let orphan_at = closed
            .iter()
            .position(|pane| pane == &format!("{name}-orphan"))
            .unwrap();
        let recorded_at = closed
            .iter()
            .position(|pane| pane == record.pane_id.as_deref().unwrap())
            .unwrap();
        assert!(orphan_at < recorded_at, "{name}: {closed:?}");
        let new_pane = row["pane_id"].as_str().unwrap();
        assert!(!closed.contains(&new_pane.to_owned()), "{name}: {closed:?}");
    }
    assert_eq!(report["replaced_dead_tabs"], 8, "{report}");
}

#[test]
fn restore_keeps_and_reports_a_live_same_named_pane() {
    // #2882 negative control: a live pane carrying the lane's name is
    // kept, reported kept-live in the row and the coordinator's
    // notice, and never closed, renamed or typed into. The recorded
    // pane is missing, so revive's existing missing-pane rule
    // launches the lane in a fresh tab; the live pane is not the
    // recorded seat, so no live-harness refusal applies to it and
    // it is never reused.
    let fixture = policy_fixture();
    dead_named(&fixture, "coord");
    let lane = dead_named(&fixture, "lane");
    lose_recorded_pane(&fixture, &lane);
    named_pane(&fixture, "live", "live-tab", "workspace", "lane", false);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "revived", "{report}");
    let kept = dead_row(row, "live-tab");
    assert_eq!(kept["action"], "kept", "{report}");
    assert_eq!(kept["class"], "live", "{report}");
    assert_eq!(kept["pane_id"], "live", "{report}");
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"live".to_owned()),
        "{report}"
    );
    assert!(
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .iter()
            .any(|pane| pane.pane_id == "live" && pane.tab_id == "live-tab"),
        "{report}"
    );
    assert_eq!(fixture.client.labels.lock().unwrap()["live-tab"], "lane");
    // The fresh launch went to a new pane in the own workspace,
    // and nothing was typed into the live pane: no paste, no key,
    // and no line in its scrollback.
    assert_ne!(row["pane_id"], "live", "{report}");
    assert_eq!(row["workspace_id"], "workspace", "{report}");
    assert!(
        !fixture
            .client
            .literal_pastes
            .lock()
            .unwrap()
            .iter()
            .any(|(pane, _)| pane == "live"),
        "a paste reached the live pane"
    );
    assert!(
        !fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(pane, _)| pane == "live"),
        "a key reached the live pane"
    );
    assert!(
        fixture
            .client
            .scrollback
            .lock()
            .unwrap()
            .get("live")
            .is_none_or(|lines| lines.is_empty()),
        "the live pane's content changed"
    );
    let runs = fixture.client.runs.lock().unwrap().join("\n");
    assert!(
        runs.contains("Kept live same-named panes (never touched): lane (tab live-tab, pane live)"),
        "{runs}"
    );
}

#[test]
fn restore_keeps_composer_multi_pane_viewer_and_foreign_named_tabs() {
    // #2882: each kept class survives restore and is reported; the
    // foreign tab is reported only.
    // Composer text.
    {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(&fixture, "orphan", "orphan-tab", "workspace", "lane", true);
        *fixture.client.screen.lock().unwrap() = Some("❯ half-typed message".to_owned());
        let host = ScriptedHost::new();
        let config = coordinator_config(&fixture, "coord");
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "revived", "{report}");
        let kept = dead_row(row, "orphan-tab");
        assert_eq!(kept["action"], "kept", "{report}");
        assert_eq!(kept["class"], "composer-text", "{report}");
        assert!(
            !fixture
                .client
                .closed
                .lock()
                .unwrap()
                .contains(&"orphan".to_owned()),
            "{report}"
        );
    }
    // Multi-pane tab.
    {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(&fixture, "multi-1", "multi-tab", "workspace", "lane", true);
        named_pane(&fixture, "multi-2", "multi-tab", "workspace", "lane", true);
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let host = ScriptedHost::new();
        let config = coordinator_config(&fixture, "coord");
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        )
        .unwrap();
        let kept = dead_row(agent_row(&report, "lane"), "multi-tab");
        assert_eq!(kept["action"], "kept", "{report}");
        assert_eq!(kept["class"], "unproven", "{report}");
        assert!(
            kept["reason"].as_str().unwrap().contains("multi-pane"),
            "{report}"
        );
        let closed = fixture.client.closed.lock().unwrap();
        assert!(!closed.contains(&"multi-1".to_owned()), "{report}");
        assert!(!closed.contains(&"multi-2".to_owned()), "{report}");
    }
    // Viewer tab the record names.
    {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        fixture
            .manager()
            .set_viewer_tab_kind("lane", Some("viewer-tab".to_owned()), Some("console"))
            .unwrap();
        named_pane(
            &fixture,
            "viewer-pane",
            "viewer-tab",
            "workspace",
            "lane",
            true,
        );
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let host = ScriptedHost::new();
        let config = coordinator_config(&fixture, "coord");
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        )
        .unwrap();
        let kept = dead_row(agent_row(&report, "lane"), "viewer-tab");
        assert_eq!(kept["action"], "kept", "{report}");
        assert!(
            kept["reason"].as_str().unwrap().contains("viewer"),
            "{report}"
        );
        assert!(
            !fixture
                .client
                .closed
                .lock()
                .unwrap()
                .contains(&"viewer-pane".to_owned()),
            "{report}"
        );
    }
    // Foreign same-named tab: reported only.
    {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(
            &fixture,
            "foreign",
            "foreign-tab",
            "other-workspace",
            "lane",
            true,
        );
        // Zero-pane foreign tabs, one in a workspace holding no
        // pane at all: the workspace listing still finds them.
        fixture.client.extra_tabs.lock().unwrap().push((
            "other-workspace".to_owned(),
            "foreign-empty-tab".to_owned(),
            "lane".to_owned(),
        ));
        fixture.client.extra_tabs.lock().unwrap().push((
            "empty-workspace".to_owned(),
            "empty-foreign-tab".to_owned(),
            "lane".to_owned(),
        ));
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let host = ScriptedHost::new();
        let config = coordinator_config(&fixture, "coord");
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        )
        .unwrap();
        let kept = dead_row(agent_row(&report, "lane"), "foreign-tab");
        assert_eq!(kept["action"], "kept", "{report}");
        assert_eq!(kept["class"], "foreign", "{report}");
        assert_eq!(kept["workspace_id"], "other-workspace", "{report}");
        assert!(
            !fixture
                .client
                .closed
                .lock()
                .unwrap()
                .contains(&"foreign".to_owned()),
            "{report}"
        );
        assert_eq!(fixture.client.labels.lock().unwrap()["foreign-tab"], "lane");
        for (tab, workspace) in [
            ("foreign-empty-tab", "other-workspace"),
            ("empty-foreign-tab", "empty-workspace"),
        ] {
            let kept = dead_row(agent_row(&report, "lane"), tab);
            assert_eq!(kept["action"], "kept", "{report}");
            assert_eq!(kept["class"], "foreign", "{report}");
            assert_eq!(kept["workspace_id"], workspace, "{report}");
            assert!(kept.get("pane_id").is_none(), "{report}");
        }
        assert!(
            fixture.client.closed_tabs.lock().unwrap().is_empty(),
            "{report}"
        );
    }
}

#[test]
fn restore_chooses_recorded_tab_among_two_dead_named_tabs() {
    // #2882: two dead tabs carry the lane's name and the recorded
    // pane is gone. The recorded tab's replacement shell is reused,
    // the other closes before launch, and one tab remains.
    let fixture = policy_fixture();
    dead_named(&fixture, "coord");
    let lane = dead_named(&fixture, "lane");
    lose_recorded_pane(&fixture, &lane);
    let recorded_tab = lane.tab_id.clone().unwrap();
    named_pane(&fixture, "repl", &recorded_tab, "workspace", "lane", true);
    named_pane(
        &fixture,
        "orphan2",
        "orphan2-tab",
        "workspace",
        "lane",
        true,
    );
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let report = restore(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(dead_row(row, &recorded_tab)["action"], "reused", "{report}");
    assert_eq!(dead_row(row, &recorded_tab)["pane_id"], "repl", "{report}");
    assert_eq!(dead_row(row, "orphan2-tab")["action"], "closed", "{report}");
    assert_eq!(tabs_named(&fixture, "lane").len(), 1, "{report}");
    let closed = fixture.client.closed.lock().unwrap().clone();
    let orphan_at = closed.iter().position(|pane| pane == "orphan2").unwrap();
    let repl_at = closed.iter().position(|pane| pane == "repl").unwrap();
    assert!(orphan_at < repl_at, "{closed:?}");
}

#[test]
fn restore_closes_dead_pane_and_zero_pane_tab_without_grace() {
    // #2882: a dead pane (process positively missing) and a
    // zero-pane dead tab close before launch with their proofs
    // named, with no bare-shell grace clock recorded; a tab whose
    // report does not prove it empty is unproven and kept.
    let fixture = policy_fixture();
    dead_named(&fixture, "coord");
    let lane = dead_named(&fixture, "lane");
    lose_recorded_pane(&fixture, &lane);
    named_pane(&fixture, "deadpane", "dead-tab", "workspace", "lane", true);
    // A restored entry with no process behind it (#2662): pane get
    // still answers, the process lookup answers pane_not_found.
    fixture
        .client
        .gone_entries
        .lock()
        .unwrap()
        .insert("deadpane".to_owned());
    fixture.client.extra_tabs.lock().unwrap().push((
        "workspace".to_owned(),
        "empty-tab".to_owned(),
        "lane".to_owned(),
    ));
    fixture.client.tab_infos.lock().unwrap().insert(
        "empty-tab".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("workspace".to_owned()),
            pane_count: Some(0),
            agent_status: None,
        },
    );
    fixture.client.extra_tabs.lock().unwrap().push((
        "workspace".to_owned(),
        "mystery-tab".to_owned(),
        "lane".to_owned(),
    ));
    fixture.client.tab_infos.lock().unwrap().insert(
        "mystery-tab".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("workspace".to_owned()),
            pane_count: Some(2),
            agent_status: None,
        },
    );
    fixture
        .client
        .allow_close_tab
        .store(true, Ordering::Relaxed);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let report = restore(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &options(None),
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "revived", "{report}");
    let dead = dead_row(row, "dead-tab");
    assert_eq!(dead["action"], "closed", "{report}");
    assert_eq!(dead["class"], "dead-pane", "{report}");
    assert!(
        dead["reason"]
            .as_str()
            .unwrap()
            .contains("process positively missing"),
        "{report}"
    );
    let empty = dead_row(row, "empty-tab");
    assert_eq!(empty["action"], "closed", "{report}");
    assert_eq!(empty["class"], "dead-tab", "{report}");
    let mystery = dead_row(row, "mystery-tab");
    assert_eq!(mystery["action"], "kept", "{report}");
    assert_eq!(mystery["class"], "unproven", "{report}");
    assert!(
        fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"deadpane".to_owned()),
        "{report}"
    );
    let closed_tabs = fixture.client.closed_tabs.lock().unwrap().clone();
    assert!(closed_tabs.contains(&"empty-tab".to_owned()), "{report}");
    assert!(!closed_tabs.contains(&"mystery-tab".to_owned()), "{report}");
}

#[test]
fn restore_sweep_skips_targets_changed_before_close() {
    // #2882: between classification and close, the before-act hook
    // starts a process, claims the tab in a record, types into
    // the composer, and adds a sibling pane to the tab: each target
    // is kept with the changed evidence named.
    for case in ["process", "claim", "composer", "sibling"] {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(&fixture, "orphan", "orphan-tab", "workspace", "lane", true);
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let record = fixture.root.join(".agentctl/agents/lane/agent.json");
        crate::restore::TIDY_BEFORE_ACT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |pane: &str| {
                if pane != "orphan" {
                    return;
                }
                match case {
                    "process" => {
                        super::PROCESS_STARTED_PANES.with(|panes| {
                            panes.borrow_mut().insert("orphan".to_owned());
                        });
                    }
                    "composer" => {
                        super::COMPOSER_TEXT_PANES.with(|panes| {
                            panes.borrow_mut().insert("orphan".to_owned());
                        });
                    }
                    "sibling" => {
                        super::SCOPED_SIBLING_PANES.with(|panes| {
                            panes.borrow_mut().push(Pane {
                                pane_id: "sibling".to_owned(),
                                tab_id: "orphan-tab".to_owned(),
                                workspace_id: "workspace".to_owned(),
                            });
                        });
                    }
                    _ => {
                        let mut value: Value =
                            serde_json::from_str(&fs::read_to_string(&record).unwrap()).unwrap();
                        rewrite_key(&mut value, "tab_id", &Some(json!("orphan-tab")));
                        fs::write(&record, value.to_string()).unwrap();
                    }
                }
            }));
        });
        let host = ScriptedHost::new();
        let config = coordinator_config(&fixture, "coord");
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        );
        crate::restore::TIDY_BEFORE_ACT.with(|hook| *hook.borrow_mut() = None);
        super::PROCESS_STARTED_PANES.with(|panes| panes.borrow_mut().clear());
        super::COMPOSER_TEXT_PANES.with(|panes| panes.borrow_mut().clear());
        super::SCOPED_SIBLING_PANES.with(|panes| panes.borrow_mut().clear());
        let report = report.unwrap();
        let kept = dead_row(agent_row(&report, "lane"), "orphan-tab");
        assert_eq!(kept["action"], "kept", "{case}: {report}");
        let reason = kept["reason"].as_str().unwrap();
        match case {
            "process" => assert!(reason.contains("process started"), "{case}: {report}"),
            "composer" => assert!(reason.contains("composer holds text"), "{case}: {report}"),
            "sibling" => assert!(reason.contains("only pane"), "{case}: {report}"),
            _ => assert!(reason.contains("record now names"), "{case}: {report}"),
        }
        assert!(
            !fixture
                .client
                .closed
                .lock()
                .unwrap()
                .contains(&"orphan".to_owned()),
            "{case}: {report}"
        );
    }
}

#[test]
fn restore_sweep_follows_hygiene_switches_and_dry_run_previews() {
    // #2882: with tab_hygiene off, close_bare_shells off, or a
    // snapshotting client, closes are kept with the switch named
    // and reuse still launches; a dry run previews every row and
    // changes nothing.
    for (case, reason) in [
        ("duty", "tab_hygiene duty off"),
        ("closes", "close_bare_shells is off"),
        ("snapshot", "the client snapshots reads"),
    ] {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(&fixture, "orphan", "orphan-tab", "workspace", "lane", true);
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let mut config = coordinator_config(&fixture, "coord");
        match case {
            "duty" => config.duties.tab_hygiene = false,
            "closes" => config.close_bare_shells = false,
            _ => fixture.client.snapshotting.store(true, Ordering::Relaxed),
        }
        let host = ScriptedHost::new();
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "revived", "{case}: {report}");
        let kept = dead_row(row, "orphan-tab");
        assert_eq!(kept["action"], "kept", "{case}: {report}");
        assert_eq!(kept["reason"], reason, "{case}: {report}");
        if case == "snapshot" {
            // Revive's cleanup close also refuses a snapshotting
            // client, so the candidate is left standing and its row
            // reads kept rather than reused; the launch still ran.
            assert!(
                row["dead_named_tabs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|dead| dead["action"] == "kept"
                        && dead["reason"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("left standing")),
                "{case}: {report}"
            );
        } else {
            assert!(
                row["dead_named_tabs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|dead| dead["action"] == "reused"),
                "{case}: {report}"
            );
        }
        assert!(
            !fixture
                .client
                .closed
                .lock()
                .unwrap()
                .contains(&"orphan".to_owned()),
            "{case}: {report}"
        );
    }
    // A dry run under each switch reads kept with the switch
    // named, never closed: the preview applies the same gates.
    for (case, reason) in [
        ("duty", "tab_hygiene duty off"),
        ("closes", "close_bare_shells is off"),
        ("snapshot", "the client snapshots reads"),
    ] {
        let fixture = policy_fixture();
        dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(&fixture, "orphan", "orphan-tab", "workspace", "lane", true);
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let mut config = coordinator_config(&fixture, "coord");
        match case {
            "duty" => config.duties.tab_hygiene = false,
            "closes" => config.close_bare_shells = false,
            _ => fixture.client.snapshotting.store(true, Ordering::Relaxed),
        }
        let host = ScriptedHost::new();
        let mut dry = options(None);
        dry.dry_run = true;
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &dry,
        )
        .unwrap();
        let kept = dead_row(agent_row(&report, "lane"), "orphan-tab");
        assert_eq!(kept["action"], "kept", "{case}: {report}");
        assert_eq!(kept["reason"], reason, "{case}: {report}");
        assert_eq!(kept["dry_run"], true, "{case}: {report}");
        assert_eq!(report["replaced_dead_tabs"], 0, "{case}: {report}");
        assert!(
            fixture.client.closed.lock().unwrap().is_empty(),
            "{case}: {report}"
        );
    }
    // Dry run: rows preview, nothing changes.
    let fixture = policy_fixture();
    dead_named(&fixture, "coord");
    dead_named(&fixture, "lane");
    named_pane(&fixture, "orphan", "orphan-tab", "workspace", "lane", true);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let panes_before = fixture.client.panes.lock().unwrap().len();
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let mut dry = options(None);
    dry.dry_run = true;
    let report = restore(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &dry,
    )
    .unwrap();
    let row = agent_row(&report, "lane");
    assert_eq!(row["action"], "revive", "{report}");
    assert_eq!(row["dry_run"], true, "{report}");
    let preview = dead_row(row, "orphan-tab");
    assert_eq!(preview["action"], "closed", "{report}");
    assert_eq!(preview["dry_run"], true, "{report}");
    assert_eq!(report["replaced_dead_tabs"], 0, "{report}");
    assert!(fixture.client.closed.lock().unwrap().is_empty(), "{report}");
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "{report}"
    );
    assert_eq!(fixture.client.panes.lock().unwrap().len(), panes_before);
}

#[test]
fn restore_tidy_closes_coordinators_dead_tab_when_sweep_could_not_prove_the_workspace() {
    // #2882 backstop: with every recorded pane gone, the
    // coordinator's sweep cannot prove the own workspace (no
    // verified claim yet) and skips its closes with the reason
    // reported. Revive still reuses the recorded tab's candidate;
    // the post-launch tidy then closes the coordinator's remaining
    // dead tab under the same rules as a lane's, reading the
    // coordinator's disposition beside the lanes'.
    let fixture = policy_fixture();
    let coord = dead_named(&fixture, "coord");
    lose_recorded_pane(&fixture, &coord);
    let coord_tab = coord.tab_id.clone().unwrap();
    named_pane(
        &fixture,
        "coord-repl",
        &coord_tab,
        "workspace",
        "coord",
        true,
    );
    named_pane(
        &fixture,
        "coord-orphan",
        "coord-orphan-tab",
        "workspace",
        "coord",
        true,
    );
    let lane = dead_named(&fixture, "lane");
    lose_recorded_pane(&fixture, &lane);
    let lane_tab = lane.tab_id.clone().unwrap();
    named_pane(&fixture, "lane-repl", &lane_tab, "workspace", "lane", true);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let report = restore(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &options(None),
    )
    .unwrap();
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    assert_eq!(
        report["coordinator"]["dead_named_tabs"],
        json!([]),
        "{report}"
    );
    assert!(
        report["coordinator"]["dead_named_tabs_reason"]
            .as_str()
            .unwrap()
            .contains("no verified claim"),
        "{report}"
    );
    assert_eq!(agent_row(&report, "lane")["action"], "revived", "{report}");
    let tidy = report["tidy"].as_array().unwrap();
    assert!(
        tidy.iter().any(|row| row["pane_id"] == "coord-orphan"
            && row["action"] == "closed-duplicate"
            && row["lane"] == "coord"),
        "{report}"
    );
    assert_eq!(tabs_named(&fixture, "coord").len(), 1, "{report}");
    assert_eq!(tabs_named(&fixture, "lane").len(), 1, "{report}");
}

#[test]
fn restore_labels_an_orphan_of_a_parked_lane_instead_of_closing_it() {
    let fixture = policy_fixture();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    orphan_lane_pane(&fixture);
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["disposition"], "parked", "{report}");
    assert_eq!(
        report["tidy"],
        json!([{
            "pane_id": "orphan", "tab_id": "orphan-tab",
            "cwd": fixture.root.display().to_string(),
            "action": "labelled-parked", "lane": "lane",
        }]),
        "{report}"
    );
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(
        fixture.client.labels.lock().unwrap()["orphan-tab"],
        "parked: lane"
    );
}

#[test]
fn restore_never_closes_a_matching_idle_shell_in_a_foreign_workspace() {
    // #2807 M3: another team's idle shell, in another workspace, whose tab
    // happens to carry a resumed lane's name, is never probed or closed.
    let fixture = policy_fixture();
    dead_agent(&fixture);
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "foreign".to_owned(),
        tab_id: "foreign-tab".to_owned(),
        workspace_id: "other-workspace".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("foreign-tab".to_owned(), "lane".to_owned());
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"foreign".to_owned()),
        "{report}"
    );
}

#[test]
fn restore_tidy_follows_the_tab_hygiene_duty() {
    // #2807 M3: with the tab_hygiene duty off, restore's tidy closes and
    // renames nothing, and says why; the report keeps `tidy` an array.
    let fixture = policy_fixture();
    dead_agent(&fixture);
    orphan_lane_pane(&fixture);
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, false);
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"orphan".to_owned()),
        "{report}"
    );
    assert_eq!(
        report["tidy"],
        json!([{"action": "skipped", "reason": "tab_hygiene duty off"}]),
        "{report}"
    );
}

/// Two live lanes in the policy workspace: `coord` (tab `tab`, pane `owned`)
/// and `seat` (tab `tab-2`, pane `owned-2`); whole-tab closes are recorded
/// instead of tripping the Fake's tripwire (#2807).
fn two_lanes() -> Fixture {
    let fixture = policy_fixture();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    for name in ["coord", "seat"] {
        fixture
            .manager()
            .start(
                name,
                &fixture.root,
                StartOptions {
                    harness: "codex".to_owned(),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
    }
    fixture
        .client
        .allow_close_tab
        .store(true, Ordering::Relaxed);
    fixture
}

/// A fresh standalone hygiene state with the given grace clocks.
fn hygiene_state(fixture: &Fixture, host: &ScriptedHost, bare: Value, tabs: Value) {
    let state = json!({
        "schema": "agentctl-tab-hygiene/v1", "checked_at": host.now() - 10.0,
        "boot_id": BOOT, "bare_shell_since": bare, "orphan_tab_since": tabs,
        "closed_bare_shells": [],
    });
    fs::write(
        fixture.root.join(".agentctl").join("tab-hygiene.json"),
        state.to_string(),
    )
    .unwrap();
}

/// A fake Herdr socket answering `tab.list` for `workspace` with `tabs` (and
/// accepting `tab.move`) until a `stop` request.
fn fake_herdr_socket(path: &Path, workspace: &str, tabs: &[&str]) -> std::thread::JoinHandle<()> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let workspace = workspace.to_owned();
    let tabs: Vec<String> = tabs.iter().map(|tab| (*tab).to_owned()).collect();
    std::thread::spawn(move || loop {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let result = match request["method"].as_str() {
            Some("stop") => break,
            Some("tab.list") => json!({"tabs": tabs
                .iter()
                .map(|tab| json!({"tab_id": tab, "workspace_id": workspace}))
                .collect::<Vec<_>>()}),
            _ => json!({}),
        };
        let mut reply =
            serde_json::to_vec(&json!({"id": request["id"], "result": result})).unwrap();
        reply.push(b'\n');
        (&stream).write_all(&reply).unwrap();
    })
}

fn stop_socket(path: &Path, server: std::thread::JoinHandle<()>) {
    use std::io::Write;
    let mut stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    stream
        .write_all(b"{\"method\":\"stop\",\"id\":0}\n")
        .unwrap();
    server.join().unwrap();
}

fn seams<'a>(
    probes: usize,
    before_act: &'a dyn Fn(&crate::tabs::TabAction),
) -> crate::restore::HygieneSeams<'a> {
    crate::restore::HygieneSeams {
        limit: crate::restore::CensusLimit::Probes(probes),
        seed: Some(0),
        before_act,
    }
}

fn no_hook(_action: &crate::tabs::TabAction) {}

/// Two unclaimed idle shells in the own workspace, each idle past grace.
fn idle_shells(fixture: &Fixture, host: &ScriptedHost) {
    for (pane, tab) in [("idle-a", "t-a"), ("idle-b", "t-b")] {
        fixture.client.panes.lock().unwrap().push(Pane {
            pane_id: pane.to_owned(),
            tab_id: tab.to_owned(),
            workspace_id: "workspace".to_owned(),
        });
    }
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
    // An empty composer: the screen ends in a bare prompt.
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    hygiene_state(
        fixture,
        host,
        json!({"idle-a": host.now() - 1000.0, "idle-b": host.now() - 1000.0}),
        json!({}),
    );
}

#[test]
fn a_truncated_census_closes_nothing() {
    // #2807: the probe budget allows one probe; whichever pane it probes,
    // a truncated census proposes and applies no close at all.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    idle_shells(&fixture, &host);
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let applied = crate::restore::tabs_apply_with(
        &fixture.client,
        &registry,
        &config,
        &host,
        None,
        &seams(1, &no_hook),
    )
    .unwrap();
    let closed = fixture.client.closed.lock().unwrap().clone();
    assert!(
        !closed.iter().any(|pane| pane.starts_with("idle-")),
        "{closed:?} {applied}"
    );
}

#[test]
fn a_bare_shell_that_changed_before_its_close_is_skipped() {
    // #2807: between plan and act a process starts in the idle
    // shells; the close-time re-check sees it and skips them. Without the
    // change the same pass closes them.
    let changed = |hook: &dyn Fn(&crate::tabs::TabAction)| {
        let fixture = two_lanes();
        let host = ScriptedHost::new();
        idle_shells(&fixture, &host);
        let config = policy_config(&fixture, true);
        let registry = fixture.root.join(".agentctl");
        let started = std::cell::Cell::new(false);
        let flip = |action: &crate::tabs::TabAction| {
            if !started.replace(true) {
                fixture.client.custom_alive.store(true, Ordering::Relaxed);
            }
            hook(action);
        };
        crate::restore::tabs_apply_with(
            &fixture.client,
            &registry,
            &config,
            &host,
            None,
            &seams(100, &flip),
        )
        .unwrap();
        let closed = fixture.client.closed.lock().unwrap().clone();
        closed
    };
    let closed = changed(&no_hook);
    assert!(
        !closed.iter().any(|pane| pane.starts_with("idle-")),
        "{closed:?}"
    );
    // The control: the same pass with no change closes both shells.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    idle_shells(&fixture, &host);
    let config = policy_config(&fixture, true);
    crate::restore::tabs_apply_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &config,
        &host,
        None,
        &seams(100, &no_hook),
    )
    .unwrap();
    let closed = fixture.client.closed.lock().unwrap().clone();
    assert!(closed.contains(&"idle-a".to_owned()), "{closed:?}");
}

#[test]
fn a_live_seat_missing_from_every_pane_listing_is_never_closed() {
    // #2807: the seat's live pane is in no pane listing, while the socket
    // still lists its tab, aged as an orphan. The tab is never closed.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let seat = fixture.manager().load("seat").unwrap();
    let (seat_pane, seat_tab) = (seat.pane_id.clone().unwrap(), seat.tab_id.clone().unwrap());
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != seat_pane);
    let mut tabs = serde_json::Map::new();
    tabs.insert(seat_tab.clone(), json!(host.now() - 1000.0));
    hygiene_state(&fixture, &host, json!({}), Value::Object(tabs));
    let socket = fixture.root.join("h.sock");
    let server = fake_herdr_socket(&socket, "workspace", &["tab", &seat_tab]);
    let applied = crate::restore::tabs_apply_with(
        &fixture.client,
        &registry,
        &config,
        &host,
        Some(&socket),
        &seams(100, &no_hook),
    );
    stop_socket(&socket, server);
    let applied = applied.unwrap();
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "{:?} {applied}",
        fixture.client.closed_tabs.lock().unwrap()
    );
}

/// Rewrite the project policy's `workspace` label (`None` removes it).
fn set_policy(fixture: &Fixture, label: Option<&str>) {
    let mut document = json!({"schema": "agentctl-profiles/v1", "profiles": {}});
    if let Some(label) = label {
        document["workspace"] = json!(label);
    }
    fs::write(
        fixture.root.join(".agentctl").join("profiles.json"),
        document.to_string(),
    )
    .unwrap();
}

/// Set (or, with `None`, remove) every `key` anywhere in `value`.
fn rewrite_key(value: &mut Value, key: &str, new: &Option<Value>) {
    match value {
        Value::Object(map) => {
            if map.contains_key(key) {
                match new {
                    Some(new) => {
                        map.insert(key.to_owned(), new.clone());
                    }
                    None => {
                        map.remove(key);
                    }
                }
            }
            for child in map.values_mut() {
                rewrite_key(child, key, new);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| rewrite_key(item, key, new)),
        _ => {}
    }
}

/// Rewrite fields of agent `name`'s record on disk.
fn edit_record(fixture: &Fixture, name: &str, edits: &[(&str, Option<Value>)]) {
    let path = fixture
        .root
        .join(".agentctl")
        .join("agents")
        .join(name)
        .join("agent.json");
    let mut record: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    for (key, new) in edits {
        rewrite_key(&mut record, key, new);
    }
    fs::write(&path, record.to_string()).unwrap();
}

fn apply_pass(
    fixture: &Fixture,
    host: &ScriptedHost,
    socket: Option<&Path>,
    hook: &dyn Fn(&crate::tabs::TabAction),
) -> Value {
    let config = policy_config(fixture, true);
    crate::restore::tabs_apply_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &config,
        host,
        socket,
        &seams(100, hook),
    )
    .unwrap()
}

fn idle_closed(fixture: &Fixture) -> Vec<String> {
    fixture
        .client
        .closed
        .lock()
        .unwrap()
        .iter()
        .filter(|pane| pane.starts_with("idle-"))
        .cloned()
        .collect()
}

#[test]
fn hygiene_acts_only_in_a_proven_own_workspace() {
    // #2807 S1/S5 (T7): every way the own workspace fails to resolve closes
    // nothing (checked first, so main's closes show), lists only and says
    // why. The "disagree" case keeps our claims in the policy workspace
    // and moves the coordinator's seat elsewhere, so only that check fires.
    for (label, coordinator, reason) in [
        (None, None, "no workspace policy"),
        (Some("nomatch"), None, "matches no Herdr workspace"),
        (Some("ambiguous"), None, "ambiguous"),
        (Some("project-agents"), None, "holds no verified claim"),
        (Some("subagents"), Some("seat"), "disagree"),
    ] {
        let fixture = two_lanes();
        let host = ScriptedHost::new();
        idle_shells(&fixture, &host);
        set_policy(&fixture, label);
        if coordinator.is_some() {
            // The coordinator `seat` verifiably sits in another workspace;
            // `coord` keeps our verified claim in the policy workspace.
            for pane in fixture.client.panes.lock().unwrap().iter_mut() {
                if pane.pane_id == "owned-2" {
                    pane.workspace_id = "project-workspace".to_owned();
                }
            }
            edit_record(
                &fixture,
                "seat",
                &[("workspace_id", Some(json!("project-workspace")))],
            );
        }
        let mut config = policy_config(&fixture, true);
        config.coordinator = coordinator.map(str::to_owned);
        let registry = fixture.root.join(".agentctl");
        crate::restore::tabs_apply_with(
            &fixture.client,
            &registry,
            &config,
            &host,
            None,
            &seams(100, &no_hook),
        )
        .unwrap();
        assert!(
            idle_closed(&fixture).is_empty(),
            "{label:?}: {:?}",
            idle_closed(&fixture)
        );
        let listing = crate::restore::tabs_listing_with(
            &fixture.client,
            &registry,
            &config,
            &host,
            None,
            &seams(100, &no_hook),
        )
        .unwrap();
        assert!(listing["own_workspace"].is_null(), "{label:?}: {listing}");
        assert!(
            listing["own_workspace_reason"]
                .as_str()
                .is_some_and(|text| text.contains(reason)),
            "{label:?}: {listing}"
        );
    }
    // The positive case: one workspace holding our verified claims acts.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    idle_shells(&fixture, &host);
    apply_pass(&fixture, &host, None, &no_hook);
    assert!(!idle_closed(&fixture).is_empty());
}

#[test]
fn an_incomplete_census_closes_nothing_and_names_why() {
    // #2807 (T8): each incompleteness reason, through the census, closes
    // nothing and is named; a snapshotting client refuses every close.
    type Perturb = Box<dyn Fn(&Fixture) -> Option<PathBuf>>;
    let cases: Vec<(&str, Perturb)> = vec![
        (
            "record seat unreadable",
            Box::new(|fixture| {
                let path = fixture.root.join(".agentctl/agents/seat/agent.json");
                fs::write(path, "{not json").unwrap();
                None
            }),
        ),
        (
            "the workspace and global pane listings disagree",
            Box::new(|fixture| {
                fixture.client.scoped_extra.lock().unwrap().push(Pane {
                    pane_id: "ghost".to_owned(),
                    tab_id: "ghost-tab".to_owned(),
                    workspace_id: "workspace".to_owned(),
                });
                None
            }),
        ),
        (
            "pane owned unreadable",
            Box::new(|fixture| {
                fixture
                    .client
                    .fail_pane_info_once
                    .store(true, Ordering::SeqCst);
                None
            }),
        ),
        (
            "no definite answer",
            Box::new(|fixture| {
                fixture
                    .client
                    .panes
                    .lock()
                    .unwrap()
                    .retain(|pane| pane.pane_id != "owned-2");
                None
            }),
        ),
        (
            "the socket and CLI tab listings disagree",
            Box::new(|fixture| Some(fixture.root.join("h.sock"))),
        ),
        (
            "snapshots reads",
            Box::new(|fixture| {
                fixture.client.snapshotting.store(true, Ordering::Relaxed);
                None
            }),
        ),
    ];
    for (reason, perturb) in cases {
        let fixture = two_lanes();
        let host = ScriptedHost::new();
        idle_shells(&fixture, &host);
        let socket = perturb(&fixture);
        let server = socket
            .as_deref()
            .map(|path| fake_herdr_socket(path, "workspace", &["tab", "tab-2", "ghost-tab"]));
        let applied = apply_pass(&fixture, &host, socket.as_deref(), &no_hook);
        if let (Some(path), Some(server)) = (socket.as_deref(), server) {
            stop_socket(path, server);
        }
        assert!(idle_closed(&fixture).is_empty(), "{reason}: {applied}");
        assert!(applied.to_string().contains(reason), "{reason}: {applied}");
    }
}

#[test]
fn a_seat_record_without_its_tab_still_keeps_its_tab() {
    // #2807 (T2a): the seat record has no tab field and its live pane is in
    // no pane listing; its tab, aged as an orphan, stays.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    edit_record(&fixture, "seat", &[("tab_id", None)]);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != "owned-2");
    hygiene_state(
        &fixture,
        &host,
        json!({}),
        json!({"tab-2": host.now() - 1000.0}),
    );
    let socket = fixture.root.join("h.sock");
    let server = fake_herdr_socket(&socket, "workspace", &["tab", "tab-2"]);
    let applied = apply_pass(&fixture, &host, Some(&socket), &no_hook);
    stop_socket(&socket, server);
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "{applied}"
    );
}

#[test]
fn a_legacy_record_whose_live_pane_sits_in_a_dead_seats_tab_keeps_it() {
    // #2807 M2 (T2d): `seat` is a dead seat naming `tab-2` (its pane is
    // positively gone, and Herdr even reports the tab empty). `legacy` is a
    // record with no workspace or tab field whose live pane `owned-9` no
    // listing holds: Herdr cannot place it, so the tab is kept.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    let agents = fixture.root.join(".agentctl").join("agents");
    fs::create_dir_all(agents.join("legacy")).unwrap();
    let mut legacy: Value =
        serde_json::from_str(&fs::read_to_string(agents.join("seat/agent.json")).unwrap()).unwrap();
    if let Some(top) = legacy.as_object_mut() {
        top.insert("name".to_owned(), json!("legacy"));
    }
    rewrite_key(&mut legacy, "tab_id", &None);
    rewrite_key(&mut legacy, "workspace_id", &None);
    rewrite_key(&mut legacy, "pane_id", &Some(json!("owned-9")));
    fs::write(agents.join("legacy/agent.json"), legacy.to_string()).unwrap();
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != "owned-2");
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert("owned-2".to_owned());
    fixture.client.extra_tabs.lock().unwrap().push((
        "workspace".to_owned(),
        "tab-2".to_owned(),
        "seat".to_owned(),
    ));
    fixture.client.tab_infos.lock().unwrap().insert(
        "tab-2".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("workspace".to_owned()),
            pane_count: Some(0),
            agent_status: None,
        },
    );
    hygiene_state(
        &fixture,
        &host,
        json!({}),
        json!({"tab-2": host.now() - 1000.0}),
    );
    let socket = fixture.root.join("h.sock");
    let server = fake_herdr_socket(&socket, "workspace", &["tab", "tab-2"]);
    let applied = apply_pass(&fixture, &host, Some(&socket), &no_hook);
    stop_socket(&socket, server);
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "{applied}"
    );
}

/// `seat`'s pane is positively gone and its tab `tab-2` is listed, empty
/// by Herdr's report and aged as an orphan: a provable orphan (#2807).
fn provable_orphan(fixture: &Fixture, host: &ScriptedHost) {
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != "owned-2");
    fixture
        .client
        .herdr_closed
        .lock()
        .unwrap()
        .insert("owned-2".to_owned());
    fixture.client.extra_tabs.lock().unwrap().push((
        "workspace".to_owned(),
        "tab-2".to_owned(),
        "seat".to_owned(),
    ));
    fixture.client.tab_infos.lock().unwrap().insert(
        "tab-2".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("workspace".to_owned()),
            pane_count: Some(0),
            agent_status: None,
        },
    );
    hygiene_state(
        fixture,
        host,
        json!({}),
        json!({"tab-2": host.now() - 1000.0}),
    );
}

#[test]
fn an_orphan_close_whose_tab_changed_before_it_is_skipped() {
    // #2807 (T4b): a provable orphan closes; when Herdr's report
    // shows a pane between plan and act, the close is skipped.
    for (changed, closes) in [(false, true), (true, false)] {
        let fixture = two_lanes();
        let host = ScriptedHost::new();
        provable_orphan(&fixture, &host);
        let flip = |action: &crate::tabs::TabAction| {
            if changed && matches!(action, crate::tabs::TabAction::CloseTab { .. }) {
                if let Some(info) = fixture.client.tab_infos.lock().unwrap().get_mut("tab-2") {
                    info.pane_count = Some(1);
                }
            }
        };
        let socket = fixture.root.join("h.sock");
        let server = fake_herdr_socket(&socket, "workspace", &["tab", "tab-2"]);
        let applied = apply_pass(&fixture, &host, Some(&socket), &flip);
        stop_socket(&socket, server);
        let closed = fixture.client.closed_tabs.lock().unwrap().clone();
        assert_eq!(
            closed == ["tab-2".to_owned()],
            closes,
            "changed={changed}: {closed:?} {applied}"
        );
    }
}

#[test]
fn a_duplicate_in_another_workspace_is_reported_never_touched() {
    // #2807 (T3): an idle shell in another workspace, labelled with our
    // agent's name in a related directory, is never closed or renamed;
    // the listing reports it.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "w2-dup".to_owned(),
        tab_id: "w2-tab".to_owned(),
        workspace_id: "other-workspace".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("w2-tab".to_owned(), "coord".to_owned());
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    hygiene_state(
        &fixture,
        &host,
        json!({"w2-dup": host.now() - 1000.0}),
        json!({}),
    );
    let config = policy_config(&fixture, true);
    let listing = crate::restore::tabs_listing_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &config,
        &host,
        None,
        &seams(100, &no_hook),
    )
    .unwrap();
    let applied = apply_pass(&fixture, &host, None, &no_hook);
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"w2-dup".to_owned()),
        "{applied}"
    );
    assert_eq!(fixture.client.labels.lock().unwrap()["w2-tab"], "coord");
    assert!(
        listing["outside_findings"]
            .as_array()
            .is_some_and(|rows| rows
                .iter()
                .any(|row| row["pane_id"] == "w2-dup" && row["duplicate_of"] == "coord")),
        "{listing}"
    );
}

/// A headless agent `lead` (no pane of its own) whose record names
/// `tab` as its viewer, of `kind`.
fn headless_lead(fixture: &Fixture, tab: &str, kind: &str) {
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    manager
        .set_viewer_tab_kind("lead", Some(tab.to_owned()), Some(kind))
        .unwrap();
}

#[test]
fn a_recycled_viewer_id_holding_a_live_seat_survives_a_watch_pass() {
    // #2807 M1 (T6): `lead`'s recorded tail viewer id is now `coord`'s
    // live seat tab; a watch pass never closes it.
    let fixture = two_lanes();
    headless_lead(&fixture, "tab", "tail");
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let options = WatchOptions {
        agent_watch_state_dir: None,
        interval: Duration::from_secs(60),
        once: true,
        check_only: false,
        wrkslots: None,
        state_dir: Some(fixture.root.join("watch")),
        queue_stale: Duration::from_secs(600),
    };
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &options,
        None,
    )
    .unwrap();
    assert!(
        !fixture
            .client
            .closed_tabs
            .lock()
            .unwrap()
            .contains(&"tab".to_owned()),
        "{health}"
    );
}

#[test]
fn a_bare_shell_in_a_viewer_tab_is_neither_renamed_nor_closed() {
    // #2807 S1/S8 (T6c): a recorded viewer tab now holds a bare shell (a
    // recycled id). It is not renamed to the agent's name, and the
    // bare-shell path never closes a tab a record names as its viewer.
    let fixture = two_lanes();
    headless_lead(&fixture, "tab-v", "console");
    let host = ScriptedHost::new();
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "pv".to_owned(),
        tab_id: "tab-v".to_owned(),
        workspace_id: "workspace".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab-v".to_owned(), "drifted".to_owned());
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    hygiene_state(
        &fixture,
        &host,
        json!({"pv": host.now() - 1000.0}),
        json!({}),
    );
    let applied = apply_pass(&fixture, &host, None, &no_hook);
    assert_eq!(
        fixture.client.labels.lock().unwrap()["tab-v"],
        "drifted",
        "{applied}"
    );
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"pv".to_owned()),
        "{applied}"
    );
}

#[test]
fn restore_tidy_keeps_a_duplicate_whose_composer_holds_text() {
    // #2807 M3 (T10(b)): the tidy's re-check reads the composer last; text
    // in it keeps the shell.
    let fixture = policy_fixture();
    dead_agent(&fixture);
    orphan_lane_pane(&fixture);
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"orphan".to_owned()),
        "{report}"
    );
}

#[test]
fn restore_tidy_skips_a_duplicate_a_record_claims_after_the_plan() {
    // #2807 M3 (T10(c)), on the tidy pass itself (#2882): the
    // coordinator's sweep cannot prove the own workspace (every
    // recorded pane is gone, so no verified claim stands yet), so
    // its duplicate reaches the post-launch tidy. Between the
    // tidy's plan and its close, another record starts naming the
    // duplicate's tab; the tidy's close-time re-check reloads the
    // records and keeps the shell, with the kept row to show it.
    let fixture = policy_fixture();
    let coord = dead_named(&fixture, "coord");
    lose_recorded_pane(&fixture, &coord);
    let coord_tab = coord.tab_id.clone().unwrap();
    named_pane(
        &fixture,
        "coord-repl",
        &coord_tab,
        "workspace",
        "coord",
        true,
    );
    named_pane(
        &fixture,
        "coord-orphan",
        "coord-orphan-tab",
        "workspace",
        "coord",
        true,
    );
    let lane = dead_named(&fixture, "lane");
    lose_recorded_pane(&fixture, &lane);
    let lane_tab = lane.tab_id.clone().unwrap();
    named_pane(&fixture, "lane-repl", &lane_tab, "workspace", "lane", true);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let record = fixture.root.join(".agentctl/agents/lane/agent.json");
    let claims = std::rc::Rc::new(std::cell::Cell::new(0));
    let hook_claims = claims.clone();
    crate::restore::TIDY_BEFORE_ACT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |pane: &str| {
            if pane == "coord-orphan" {
                hook_claims.set(hook_claims.get() + 1);
                let mut value: Value =
                    serde_json::from_str(&fs::read_to_string(&record).unwrap()).unwrap();
                rewrite_key(&mut value, "tab_id", &Some(json!("coord-orphan-tab")));
                fs::write(&record, value.to_string()).unwrap();
            }
        }));
    });
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None));
    crate::restore::TIDY_BEFORE_ACT.with(|hook| *hook.borrow_mut() = None);
    let report = report.unwrap();
    // The sweep never reached the duplicate: the claim fired on
    // the tidy pass, and only there.
    assert_eq!(
        report["coordinator"]["dead_named_tabs"],
        json!([]),
        "{report}"
    );
    assert_eq!(claims.get(), 1, "{report}");
    let kept = report["tidy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["pane_id"] == "coord-orphan")
        .cloned()
        .unwrap_or_default();
    assert_eq!(kept["action"], "kept", "{report}");
    assert!(
        kept["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("a record now names"),
        "{report}"
    );
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"coord-orphan".to_owned()),
        "{report}"
    );
}

#[test]
fn restore_tidy_skips_a_duplicate_whose_terminal_changed_after_the_plan() {
    // #2807 S-C: the tidy carries the plan-time terminal into its close-time
    // re-check; a pane that holds another terminal by then is kept. The
    // hook now fires before the sweep's close too (#2882), so each firing
    // swaps to a new terminal: the change is after each pass's plan.
    let fixture = policy_fixture();
    dead_agent(&fixture);
    orphan_lane_pane(&fixture);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    crate::restore::TIDY_BEFORE_ACT.with(|hook| {
        let swaps = std::cell::Cell::new(0);
        *hook.borrow_mut() = Some(Box::new(move |pane: &str| {
            if pane == "orphan" {
                swaps.set(swaps.get() + 1);
                let terminal = format!("term-swapped-{}", swaps.get());
                super::TERMINAL_SWAP.with(|swap| {
                    *swap.borrow_mut() = Some(("orphan".to_owned(), terminal));
                });
            }
        }));
    });
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let registry = fixture.root.join(".agentctl");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None));
    crate::restore::TIDY_BEFORE_ACT.with(|hook| *hook.borrow_mut() = None);
    super::TERMINAL_SWAP.with(|swap| *swap.borrow_mut() = None);
    let report = report.unwrap();
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"orphan".to_owned()),
        "{report}"
    );
    // Kept for the terminal change itself, not for some other refusal.
    let kept = report["tidy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["pane_id"] == "orphan")
        .cloned()
        .unwrap_or_default();
    assert_eq!(kept["action"], "kept", "{report}");
    assert_eq!(
        kept["reason"], "the pane holds another terminal",
        "{report}"
    );
}

/// A headless agent `lead` whose recorded TAIL viewer `w1:t9` holds one pane
/// running `agentctl tail lead` WITHOUT `--follow`, with Herdr's report of one
/// pane in `w1`. Restore's proof calls it dead (not a follow tail), so restore
/// recreates it; the ensure path proves it a tail of `lead`, so the old tab
/// may be replaced (closed) when allowed. A follow tail would be live and
/// never reach the recreate path.
fn tail_viewer_lead(fixture: &Fixture) {
    headless_viewer_agent(fixture, "lead", "w1:t9");
    fixture
        .manager()
        .set_viewer_tab_kind("lead", Some("w1:t9".to_owned()), Some("tail"))
        .unwrap();
    push_viewer_pane(fixture, "w1:p9", "w1:t9", "lead");
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.foreground_argv.lock().unwrap().insert(
        "w1:p9".to_owned(),
        vec![vec![
            "agentctl".to_owned(),
            "tail".to_owned(),
            "lead".to_owned(),
        ]],
    );
    fixture.client.tab_infos.lock().unwrap().insert(
        "w1:t9".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("w1".to_owned()),
            pane_count: Some(1),
            agent_status: None,
        },
    );
}

#[test]
fn restore_viewer_recreate_closes_only_with_both_hygiene_switches() {
    // #2807 S17 / S-B(1): restore's viewer recreate passes
    // tab_hygiene && close_bare_shells as its close permission. With either
    // switch off, the replaced viewer tab stays; with both on it is replaced
    // as before. The tab_hygiene-off row comes first: it is the stopgap
    // setting (tab hygiene off, close_bare_shells on).
    for (tab_hygiene, close_bare_shells, closes) in [
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        let fixture = Fixture::new();
        let registry = fixture.root.join("registry");
        let mut config = config(&fixture, None);
        config.duties.tab_hygiene = tab_hygiene;
        config.close_bare_shells = close_bare_shells;
        tail_viewer_lead(&fixture);
        let host = ScriptedHost::new();
        let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
        // The recreate path really ran (a live viewer would pass vacuously).
        assert_eq!(
            viewer_row(&report, "lead")["state"],
            "recreated",
            "tab_hygiene={tab_hygiene} close_bare_shells={close_bare_shells}: {}",
            report["headless_viewers"]
        );
        let closed = fixture.client.closed_tabs.lock().unwrap().clone();
        assert_eq!(
            closed.contains(&"w1:t9".to_owned()),
            closes,
            "tab_hygiene={tab_hygiene} close_bare_shells={close_bare_shells}: {closed:?} {}",
            report["headless_viewers"]
        );
    }
}

/// The #2912 tab-hygiene-after-refused-restore world: an incomplete
/// boot report whose coordinator and lanes were all refused before any
/// `tab_hygiene` step, in a recreated own workspace holding the dead
/// coordinator's seat, a live registered seat, a record whose claim
/// cannot be verified, one aged unclaimed idle shell with an empty
/// composer, an aged foreground job, aged unsent input, and an aged
/// shell in another workspace. The watch health carries this boot's
/// grace clocks from an earlier pass. Returns the stale record's pane
/// and tab.
fn refused_restore_watch_world() -> (Fixture, ScriptedHost, RestoreConfig, String, String) {
    let fixture = policy_fixture();
    fixture
        .client
        .allow_close_tab
        .store(true, Ordering::Relaxed);
    dead_named(&fixture, "coord");
    let seat = dead_named(&fixture, "seat");
    // The seat came back by hand after the refusal; hygiene must keep it.
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .remove(seat.pane_id.as_deref().unwrap());
    let stale = dead_named(&fixture, "stale");
    let (stale_pane, stale_tab) = (
        stale.pane_id.clone().unwrap(),
        stale.tab_id.clone().unwrap(),
    );
    // Neither workspace nor terminal corroborates the stale claim.
    edit_record(
        &fixture,
        "stale",
        &[
            ("workspace_id", Some(json!("gone-workspace"))),
            ("terminal_id", Some(json!("term-gone"))),
        ],
    );
    fixture.client.dead_panes.lock().unwrap().extend([
        "owned".to_owned(),
        stale_pane.clone(),
        "orphan".to_owned(),
        "draft".to_owned(),
        "foreign".to_owned(),
    ]);
    for (pane, tab, workspace, label) in [
        ("orphan", "orphan-tab", "workspace", "a-orphan"),
        ("job", "job-tab", "workspace", "b-job"),
        ("draft", "draft-tab", "workspace", "c-draft"),
        ("foreign", "foreign-tab", "other-workspace", "shell"),
    ] {
        fixture.client.panes.lock().unwrap().push(Pane {
            pane_id: pane.to_owned(),
            tab_id: tab.to_owned(),
            workspace_id: workspace.to_owned(),
        });
        fixture
            .client
            .labels
            .lock()
            .unwrap()
            .insert(tab.to_owned(), label.to_owned());
    }
    super::PROCESS_STARTED_PANES.with(|panes| panes.borrow_mut().insert("job".to_owned()));
    super::COMPOSER_TEXT_PANES.with(|panes| panes.borrow_mut().insert("draft".to_owned()));
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let host = ScriptedHost::new();
    let mut config = coordinator_config(&fixture, "coord");
    config.units.clear();
    config.duties.notify = false;
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            // `policy_fixture` registers under `.agentctl`, and the
            // identity has to name that registry: stamping a
            // `registry` directory nobody here uses made every
            // reader refuse this report as another team's.
            "registry_id": crate::restore::team_key(&fixture.root.join(".agentctl")), "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "complete": false, "in_progress": false,
            "coordinator": {"name": "coord", "action": "refused",
                "reason": "recorded idle pane reports contradictory native session identity"},
            "agents": [
                {"name": "seat", "action": "refused", "reason": "identity refused"},
                {"name": "stale", "action": "refused", "reason": "identity refused"},
            ],
            "refused": 2, "refused_lanes": ["seat", "stale"],
        })
        .to_string(),
    )
    .unwrap();
    let watch = fixture.root.join("watch");
    fs::create_dir_all(&watch).unwrap();
    let aged = host.now() - 1000.0;
    fs::write(
        watch.join("health.json"),
        json!({
            "schema": "agentctl-watch-health/v1", "checked_at": host.now() - 10.0,
            "boot_id": BOOT,
            "bare_shell_since": {"orphan": aged, "job": aged, "draft": aged,
                "foreign": aged, (stale_pane.clone()): aged},
            "orphan_tab_since": {},
        })
        .to_string(),
    )
    .unwrap();
    (fixture, host, config, stale_pane, stale_tab)
}

fn refused_watch_pass(
    fixture: &Fixture,
    host: &ScriptedHost,
    config: &RestoreConfig,
    socket: Option<&Path>,
) -> Value {
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        host,
        config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: Some(fixture.root.join("watch")),
            queue_stale: Duration::from_secs(600),
        },
        socket,
    );
    super::PROCESS_STARTED_PANES.with(|panes| panes.borrow_mut().clear());
    super::COMPOSER_TEXT_PANES.with(|panes| panes.borrow_mut().clear());
    health.unwrap()
}

/// A fake Herdr socket that applies `tab.move` to a shared shown order.
fn moving_herdr_socket(
    path: &Path,
    order: Vec<String>,
) -> (
    std::sync::Arc<Mutex<Vec<String>>>,
    std::thread::JoinHandle<()>,
) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let shown = std::sync::Arc::new(Mutex::new(order));
    let server_order = std::sync::Arc::clone(&shown);
    let server = std::thread::spawn(move || loop {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let result = match request["method"].as_str() {
            Some("stop") => break,
            Some("tab.list") => json!({"tabs": server_order.lock().unwrap().iter()
                .map(|tab| json!({"tab_id": tab, "workspace_id": "workspace"}))
                .collect::<Vec<_>>()}),
            Some("tab.move") => {
                let tab = request["params"]["tab_id"].as_str().unwrap().to_owned();
                let index = request["params"]["insert_index"].as_u64().unwrap() as usize;
                let mut shown = server_order.lock().unwrap();
                shown.retain(|candidate| *candidate != tab);
                shown.insert(index, tab);
                json!({})
            }
            _ => json!({}),
        };
        let mut reply =
            serde_json::to_vec(&json!({"id": request["id"], "result": result})).unwrap();
        reply.push(b'\n');
        (&stream).write_all(&reply).unwrap();
    });
    (shown, server)
}

#[test]
fn watcher_reconciles_tabs_after_a_refused_restore() {
    // #2912 tab-hygiene-after-refused-restore: restore completion is
    // not a hygiene precondition. The standing watch reports the
    // refused restore, still puts the recreated workspace in
    // canonical order, and closes only the verified orphan shell:
    // both registered seats, the unverifiable claim, the foreground
    // job, the unsent input and the other workspace all stay.
    let (fixture, host, config, stale_pane, stale_tab) = refused_restore_watch_world();
    let socket = fixture.root.join("h.sock");
    let (shown, server) = moving_herdr_socket(
        &socket,
        [
            "draft-tab",
            "tab-2",
            "orphan-tab",
            stale_tab.as_str(),
            "job-tab",
            "tab",
        ]
        .iter()
        .map(|tab| (*tab).to_owned())
        .collect(),
    );
    let health = refused_watch_pass(&fixture, &host, &config, Some(&socket));
    stop_socket(&socket, server);
    assert!(
        health["findings"].as_array().unwrap().iter().any(|row| {
            row["check"] == "restore"
                && row["ok"] == false
                && row["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("coordinator refused"))
        }),
        "{health}"
    );
    assert_eq!(
        shown.lock().unwrap().clone(),
        [
            "tab",
            "tab-2",
            "orphan-tab",
            "job-tab",
            "draft-tab",
            &stale_tab
        ],
        "{health}"
    );
    assert_eq!(
        fixture.client.closed.lock().unwrap().clone(),
        ["orphan".to_owned()],
        "only the verified orphan closes (stale pane {stale_pane}): {health}"
    );
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert_eq!(health["unprocessed_workspaces"], json!([]), "{health}");
    assert!(
        health["closed_bare_shells"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["pane_id"] == "orphan"),
        "{health}"
    );
}

#[test]
fn watcher_names_workspaces_it_could_not_process_after_a_refused_restore() {
    // #2912: a part of the pass that cannot run is named with its
    // workspace and reason, never a silent skip. No guarded socket
    // leaves only the order unprocessed (the verified orphan still
    // closes); a policy workspace the coordinator's seat disagrees
    // with leaves the whole pass unprocessed and closes nothing; a
    // duty switched off and a check-only pass name themselves too.
    let (fixture, host, config, _, _) = refused_restore_watch_world();
    let health = refused_watch_pass(&fixture, &host, &config, None);
    assert_eq!(
        fixture.client.closed.lock().unwrap().clone(),
        ["orphan".to_owned()],
        "{health}"
    );
    let unprocessed = health["unprocessed_workspaces"].as_array().unwrap();
    assert_eq!(unprocessed.len(), 1, "{health}");
    assert_eq!(unprocessed[0]["workspace_id"], "workspace");
    assert_eq!(unprocessed[0]["part"], "tab_order");
    assert!(
        unprocessed[0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("no guarded Herdr socket")),
        "{health}"
    );

    let (fixture, host, config, _, _) = refused_restore_watch_world();
    set_policy(&fixture, Some("project-agents"));
    let health = refused_watch_pass(&fixture, &host, &config, None);
    assert!(fixture.client.closed.lock().unwrap().is_empty(), "{health}");
    let unprocessed = health["unprocessed_workspaces"].as_array().unwrap();
    assert_eq!(unprocessed.len(), 1, "{health}");
    assert_eq!(unprocessed[0]["workspace_id"], "project-workspace");
    assert_eq!(unprocessed[0]["part"], "tab_hygiene");
    assert!(
        unprocessed[0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("disagree")),
        "{health}"
    );

    for (duty_off, check_only, reason) in [
        (true, false, "tab_hygiene duty off"),
        (false, true, "check only"),
    ] {
        let (fixture, host, mut config, _, _) = refused_restore_watch_world();
        config.duties.tab_hygiene = !duty_off;
        let health = crate::restore::watch(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &WatchOptions {
                agent_watch_state_dir: None,
                interval: Duration::from_secs(60),
                once: true,
                check_only,
                wrkslots: None,
                state_dir: Some(fixture.root.join("watch")),
                queue_stale: Duration::from_secs(600),
            },
            None,
        );
        super::PROCESS_STARTED_PANES.with(|panes| panes.borrow_mut().clear());
        super::COMPOSER_TEXT_PANES.with(|panes| panes.borrow_mut().clear());
        let health = health.unwrap();
        assert!(fixture.client.closed.lock().unwrap().is_empty(), "{health}");
        assert_eq!(
            health["unprocessed_workspaces"],
            json!([{"workspace_id": Value::Null, "part": "tab_hygiene", "reason": reason}]),
            "{health}"
        );
    }
}

#[test]
fn watcher_grace_clocks_from_another_boot_close_nothing() {
    // #2912: Herdr recreates shells under the same pane ids after a
    // restart, so the watcher's persisted grace clocks obey the
    // standalone pass's freshness rule. A previous boot's aged clock
    // restarts at this pass instead of closing the shell at once.
    let (fixture, host, config, _, _) = refused_restore_watch_world();
    let path = fixture.root.join("watch/health.json");
    let mut previous: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    previous["boot_id"] = json!("99999999-8888-7777-6666-555555555555");
    fs::write(&path, previous.to_string()).unwrap();
    let health = refused_watch_pass(&fixture, &host, &config, None);
    assert!(fixture.client.closed.lock().unwrap().is_empty(), "{health}");
    assert_eq!(health["bare_shell_since"]["orphan"], host.now(), "{health}");
}

/// One part's `unprocessed_workspaces` rows (#2912 review).
fn unprocessed_rows<'a>(document: &'a Value, part: &str) -> Vec<&'a Value> {
    document["unprocessed_workspaces"]
        .as_array()
        .map(|rows| rows.iter().filter(|row| row["part"] == part).collect())
        .unwrap_or_default()
}

fn reason_contains(rows: &[&Value], needle: &str) -> bool {
    rows.iter().any(|row| {
        row["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(needle))
    })
}

#[test]
fn unverifiable_rechecks_are_unchecked_and_unprocessed() {
    // #2912 review: a close-time re-check whose evidence could not be
    // read (registry reload, tab report) is never an `ok: true` skip;
    // it is unchecked and named unprocessed. Positively changed
    // evidence stays the healthy skip it was.
    let corrupt = |fixture: &Fixture, name: &str| {
        fs::write(
            fixture
                .root
                .join(".agentctl/agents")
                .join(name)
                .join("agent.json"),
            "not json",
        )
        .unwrap();
    };
    let unchecked_subject = |document: &Value, subject: &str| {
        document["findings"].as_array().unwrap().iter().any(|row| {
            row["check"] == "hygiene" && row["subject"] == subject && row["ok"].is_null()
        })
    };

    // Pane close, registry unreadable at the re-check.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    idle_shells(&fixture, &host);
    let hook = |action: &crate::tabs::TabAction| {
        if matches!(action, crate::tabs::TabAction::ClosePane { .. }) {
            corrupt(&fixture, "seat");
        }
    };
    let applied = apply_pass(&fixture, &host, None, &hook);
    assert!(idle_closed(&fixture).is_empty(), "{applied}");
    assert!(
        reason_contains(
            &unprocessed_rows(&applied, "closes"),
            "registry reload failed"
        ),
        "{applied}"
    );
    assert!(unchecked_subject(&applied, "idle-a"), "{applied}");

    // The control: a process starting is changed evidence, `ok` and
    // processed.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    idle_shells(&fixture, &host);
    let hook = |action: &crate::tabs::TabAction| {
        if matches!(action, crate::tabs::TabAction::ClosePane { .. }) {
            fixture.client.custom_alive.store(true, Ordering::Relaxed);
        }
    };
    let applied = apply_pass(&fixture, &host, None, &hook);
    assert!(idle_closed(&fixture).is_empty(), "{applied}");
    assert!(unprocessed_rows(&applied, "closes").is_empty(), "{applied}");
    assert!(
        applied["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["subject"] == "idle-a" && row["ok"] == true }),
        "{applied}"
    );

    // Orphan-tab close, Herdr's report unreadable at the re-check.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    provable_orphan(&fixture, &host);
    let hook = |action: &crate::tabs::TabAction| {
        if matches!(action, crate::tabs::TabAction::CloseTab { .. }) {
            fixture.client.tab_infos.lock().unwrap().remove("tab-2");
        }
    };
    let applied = apply_pass(&fixture, &host, None, &hook);
    assert!(
        fixture.client.closed_tabs.lock().unwrap().is_empty(),
        "{applied}"
    );
    assert!(
        reason_contains(
            &unprocessed_rows(&applied, "closes"),
            "tab report unreadable"
        ),
        "{applied}"
    );
    assert!(unchecked_subject(&applied, "tab-2"), "{applied}");

    // Rename, registry unreadable at the re-check.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab".to_owned(), "drifted".to_owned());
    let hook = |action: &crate::tabs::TabAction| {
        if matches!(action, crate::tabs::TabAction::RenameTab { .. }) {
            corrupt(&fixture, "seat");
        }
    };
    let applied = apply_pass(&fixture, &host, None, &hook);
    assert_eq!(fixture.client.labels.lock().unwrap()["tab"], "drifted");
    assert!(
        reason_contains(
            &unprocessed_rows(&applied, "label_sync"),
            "registry reload failed"
        ),
        "{applied}"
    );
    assert!(unchecked_subject(&applied, "tab"), "{applied}");
}

#[test]
fn viewer_and_promotion_parts_are_named_when_they_cannot_run() {
    // #2912 review: a standalone pass suppressing a viewer, an
    // incomplete census withholding viewers as well as closes, a watch
    // viewer error and a promotion error are all named, never
    // discarded.
    let fixture = two_lanes();
    headless_lead(&fixture, "gone-tab", "console");
    let host = ScriptedHost::new();
    let applied = apply_pass(&fixture, &host, None, &no_hook);
    let viewers = unprocessed_rows(&applied, "viewers");
    assert_eq!(viewers.len(), 1, "{applied}");
    assert_eq!(viewers[0]["workspace_id"], "workspace");
    assert!(
        reason_contains(&viewers, "suppressed in a standalone pass"),
        "{applied}"
    );
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    // Incomplete (truncated) census: closes and viewers alike.
    let fixture = two_lanes();
    headless_lead(&fixture, "gone-tab", "console");
    let host = ScriptedHost::new();
    idle_shells(&fixture, &host);
    let config = policy_config(&fixture, true);
    let applied = crate::restore::tabs_apply_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &config,
        &host,
        None,
        &seams(1, &no_hook),
    )
    .unwrap();
    for part in ["closes", "viewers"] {
        assert!(
            reason_contains(&unprocessed_rows(&applied, part), "census incomplete"),
            "{part}: {applied}"
        );
    }
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());

    // The watch heals viewers, so its creation error is a finding.
    let fixture = two_lanes();
    headless_lead(&fixture, "gone-tab", "console");
    fixture
        .client
        .fail_create_tab
        .store(true, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: Some(fixture.root.join("watch")),
            queue_stale: Duration::from_secs(600),
        },
        None,
    )
    .unwrap();
    assert!(
        reason_contains(
            &unprocessed_rows(&health, "viewers"),
            "viewer for lead failed"
        ),
        "{health}"
    );
    assert!(
        health["findings"].as_array().unwrap().iter().any(|row| {
            row["check"] == "headless_viewer"
                && row["subject"] == "lead"
                && row["ok"] == false
                && row["viewer"]["state"] == "failed"
        }),
        "{health}"
    );

    // A proven-live `launch_failed` record whose promotion write fails.
    let fixture = two_lanes();
    let mut record = fixture.manager().load("coord").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    fixture.manager().save(&record).unwrap();
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let hook = |action: &crate::tabs::TabAction| {
        if matches!(action, crate::tabs::TabAction::Promote { .. }) {
            fs::write(
                fixture.root.join(".agentctl/agents/coord/agent.json"),
                "not json",
            )
            .unwrap();
        }
    };
    let applied = apply_pass(&fixture, &host, None, &hook);
    assert!(
        reason_contains(
            &unprocessed_rows(&applied, "promotion"),
            "promote coord failed"
        ),
        "{applied}"
    );
    assert!(
        applied["findings"].as_array().unwrap().iter().any(|row| {
            row["check"] == "hygiene" && row["subject"] == "coord" && row["ok"] == false
        }),
        "{applied}"
    );
}

/// `lead` running headless in the own workspace, its recorded console
/// viewer tab `tab-v` fallen back to one idle shell `pv` (#2791).
fn dead_viewer_world() -> (Fixture, ScriptedHost, RestoreConfig) {
    let fixture = two_lanes();
    headless_lead(&fixture, "tab-v", "console");
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "pv".to_owned(),
        tab_id: "tab-v".to_owned(),
        workspace_id: "workspace".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert("tab-v".to_owned(), "lead".to_owned());
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    fixture
        .client
        .custom_at_idle_shell
        .store(true, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    (fixture, host, config)
}

fn viewer_watch_options(fixture: &Fixture, check_only: bool) -> WatchOptions {
    WatchOptions {
        agent_watch_state_dir: None,
        interval: Duration::from_secs(60),
        once: true,
        check_only,
        wrkslots: None,
        state_dir: Some(fixture.root.join("watch")),
        queue_stale: Duration::from_secs(600),
    }
}

fn viewer_findings(health: &Value) -> Vec<Value> {
    health["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["check"] == "headless_viewer")
        .cloned()
        .collect()
}

#[test]
fn a_watch_pass_recreates_a_dead_headless_viewer_in_its_pane() {
    // #2791 agentctl-headless-viewer-heal: the recorded viewer tab
    // exists but its pane is a bare shell. One watch pass types exactly
    // one console command into that same pane, reports `recreated`
    // with the dead reason, closes no tab, and keeps the recorded tab.
    let (fixture, host, config) = dead_viewer_world();
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
    )
    .unwrap();
    let findings = viewer_findings(&health);
    assert_eq!(findings.len(), 1, "{health}");
    assert_eq!(findings[0]["subject"], "lead", "{health}");
    assert_eq!(findings[0]["ok"], true, "{health}");
    assert_eq!(findings[0]["viewer"]["state"], "recreated", "{health}");
    assert_eq!(findings[0]["viewer"]["viewer_tab_id"], "tab-v", "{health}");
    assert!(
        findings[0]["viewer"]["reason"]
            .as_str()
            .unwrap()
            .contains("idle shell"),
        "{health}"
    );
    let commands = fixture.client.viewer_commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert_eq!(commands[0].0, "pv");
    assert!(commands[0].1.contains(" console lead"), "{commands:?}");
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert_eq!(
        fixture
            .manager()
            .load("lead")
            .unwrap()
            .viewer_tab()
            .as_deref(),
        Some("tab-v")
    );
}

#[test]
fn report_only_watch_passes_report_a_dead_viewer_and_type_nothing() {
    // #2791: --check-only, the tab-hygiene duty off, and a pin all
    // report a dead viewer report-only. Check-only never alerts; a
    // duty-off dead viewer reaches the ordinary alert path (here the
    // coordinator cannot hear, rather than nothing being due).
    for case in ["check-only", "duty-off", "pinned"] {
        let (fixture, host, mut config) = dead_viewer_world();
        if case == "duty-off" {
            config.duties.tab_hygiene = false;
        }
        if case == "pinned" {
            fs::write(fixture.root.join(".agentctl/tab-hygiene.pin"), "manual\n").unwrap();
        }
        let health = crate::restore::watch(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &viewer_watch_options(&fixture, case == "check-only"),
            None,
        )
        .unwrap();
        let findings = viewer_findings(&health);
        assert_eq!(findings.len(), 1, "{case}: {health}");
        assert_eq!(findings[0]["ok"], false, "{case}: {health}");
        assert_eq!(findings[0]["viewer"]["state"], "dead", "{case}: {health}");
        assert!(
            fixture.client.viewer_commands.lock().unwrap().is_empty(),
            "{case}: a report-only pass typed a console"
        );
        assert!(
            fixture.client.closed_tabs.lock().unwrap().is_empty(),
            "{case}"
        );
        if case == "check-only" {
            assert_eq!(health["notice"]["reason"], "check only", "{health}");
        }
        if case == "duty-off" {
            assert!(
                health["notice"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("coordinator cannot hear"),
                "the dead viewer was due an alert: {health}"
            );
        }
    }
}

#[test]
fn a_viewer_the_census_budget_never_probed_stays_unproven() {
    // #2791: no census probe at all, so the viewer is could-not-check:
    // no typed command and no failing headless_viewer finding. It is
    // not a green pass either: `ok` is null, so a `--once` pass exits
    // 1 because not every check passed.
    let (fixture, host, config) = dead_viewer_world();
    let health = crate::restore::watch_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
        &seams(0, &no_hook),
    )
    .unwrap();
    let findings = viewer_findings(&health);
    assert_eq!(findings.len(), 1, "{health}");
    assert_eq!(findings[0]["ok"], Value::Null, "{health}");
    assert_eq!(findings[0]["warning"], "could-not-check", "{health}");
    assert_eq!(findings[0]["viewer"]["state"], "unproven", "{health}");
    assert!(
        findings[0]["viewer"]["reason"]
            .as_str()
            .unwrap()
            .contains("census budget"),
        "{health}"
    );
    assert!(findings.iter().all(|row| row["ok"] != false), "{health}");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    assert_eq!(health["ok"], false, "{health}");
}

#[test]
fn a_live_console_viewer_produces_no_finding_and_a_stale_tail_heals() {
    // #2791: a pane provably running the agent's console is left
    // exactly as found; a recorded tail viewer is stale, never live,
    // so moving named viewers to the proof path loses no planner case.
    let (fixture, host, config) = dead_viewer_world();
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture.client.foreground_argv.lock().unwrap().insert(
        "pv".to_owned(),
        vec![vec![
            "agentctl".to_owned(),
            "--registry".to_owned(),
            fixture.root.join(".agentctl").display().to_string(),
            "console".to_owned(),
            "lead".to_owned(),
        ]],
    );
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
    )
    .unwrap();
    assert!(viewer_findings(&health).is_empty(), "{health}");
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());

    let (fixture, host, config) = dead_viewer_world();
    fixture
        .manager()
        .set_viewer_tab_kind("lead", Some("tab-v".to_owned()), Some("tail"))
        .unwrap();
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture
        .client
        .tail_panes
        .lock()
        .unwrap()
        .insert("pv".to_owned());
    fixture.client.tab_infos.lock().unwrap().insert(
        "tab-v".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("workspace".to_owned()),
            pane_count: Some(1),
            agent_status: None,
        },
    );
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
    )
    .unwrap();
    let findings = viewer_findings(&health);
    assert_eq!(findings.len(), 1, "{health}");
    assert_eq!(findings[0]["viewer"]["state"], "recreated", "{health}");
    assert!(
        findings[0]["viewer"]["reason"]
            .as_str()
            .unwrap()
            .contains("stale tail"),
        "{health}"
    );
    assert_eq!(fixture.client.viewer_commands.lock().unwrap().len(), 1);
    assert_ne!(
        fixture
            .manager()
            .load("lead")
            .unwrap()
            .viewer_tab()
            .as_deref(),
        Some("tab-v")
    );
}

#[test]
fn standalone_passes_leave_viewers_unhealed_and_the_planner_keeps_the_unnamed() {
    // #2791: healing is watch-only, so a timer pass names the
    // suppression and types nothing; on a watch pass the planner's
    // ensure path still creates a viewer for an agent naming none.
    let (fixture, host, config) = dead_viewer_world();
    let applied = crate::restore::tabs_apply_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &config,
        &host,
        None,
        &seams(100, &no_hook),
    )
    .unwrap();
    assert!(
        fixture.client.viewer_commands.lock().unwrap().is_empty(),
        "{applied}"
    );
    assert!(
        reason_contains(
            &unprocessed_rows(&applied, "viewers"),
            "suppressed in a standalone pass"
        ),
        "{applied}"
    );

    let fixture = two_lanes();
    headless_lead(&fixture, "tab-v", "console");
    fixture.manager().set_viewer_tab("lead", None).unwrap();
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
    )
    .unwrap();
    assert!(viewer_findings(&health).is_empty(), "{health}");
    assert_eq!(
        fixture.client.viewer_commands.lock().unwrap().len(),
        1,
        "{health}"
    );
    assert!(fixture
        .manager()
        .load("lead")
        .unwrap()
        .viewer_tab()
        .is_some());
}

#[test]
fn a_young_viewer_keeps_its_grace_in_a_dry_run_and_an_incomplete_census_proves_none() {
    // #2791: the dry run carries the viewer's creation time and a real
    // clock, so a just-created idle viewer proposes no creation; and
    // only a complete census reaches the proof.
    let (fixture, host, config) = dead_viewer_world();
    let mut record = fixture.manager().load("lead").unwrap();
    record.set_viewer_created_at(Some(host.now.get() - 30.0));
    fixture.manager().save(&record).unwrap();
    let dry = crate::restore::tabs_dry_run_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &config,
        &host,
        None,
        &seams(100, &no_hook),
    )
    .unwrap();
    assert!(
        !dry.proposed
            .iter()
            .any(|action| matches!(action, crate::tabs::TabAction::CreateViewer { .. })),
        "{:?}",
        dry.proposed
    );

    let (fixture, host, config) = dead_viewer_world();
    for index in 0..3 {
        fixture.client.panes.lock().unwrap().push(Pane {
            pane_id: format!("stray-{index}"),
            tab_id: format!("tab-stray-{index}"),
            workspace_id: "workspace".to_owned(),
        });
    }
    let health = crate::restore::watch_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
        &seams(1, &no_hook),
    )
    .unwrap();
    let findings = viewer_findings(&health);
    assert_eq!(findings.len(), 1, "{health}");
    assert_eq!(findings[0]["viewer"]["state"], "unproven", "{health}");
    assert!(
        findings[0]["viewer"]["reason"]
            .as_str()
            .unwrap()
            .contains("census incomplete"),
        "{health}"
    );
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
}

#[test]
fn a_report_only_pass_without_an_own_workspace_still_rows_the_viewer() {
    // #2791: no own workspace resolves, so the viewer is
    // could-not-check with that reason, never absent and never failed.
    let (fixture, host, config) = dead_viewer_world();
    fs::remove_file(fixture.root.join(".agentctl/profiles.json")).unwrap();
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, true),
        None,
    )
    .unwrap();
    let findings = viewer_findings(&health);
    assert_eq!(findings.len(), 1, "{health}");
    assert_eq!(findings[0]["ok"], Value::Null, "{health}");
    assert_eq!(findings[0]["viewer"]["state"], "unproven", "{health}");
    assert!(
        findings[0]["viewer"]["reason"]
            .as_str()
            .unwrap()
            .contains("no own workspace resolved"),
        "{health}"
    );
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
}

#[test]
fn an_unreadable_planner_viewer_inspection_is_could_not_check() {
    // #2791: the planner's ensure path for an agent naming no viewer
    // rows an unreadable pre-action inspection unchecked, never as a
    // failing hygiene finding, and names viewers unprocessed.
    let fixture = two_lanes();
    headless_lead(&fixture, "tab-v", "console");
    fixture.manager().set_viewer_tab("lead", None).unwrap();
    let host = ScriptedHost::new();
    let config = policy_config(&fixture, true);
    let hook = |action: &crate::tabs::TabAction| {
        if matches!(action, crate::tabs::TabAction::CreateViewer { .. }) {
            fs::write(
                fixture.root.join(".agentctl/agents/lead/agent.json"),
                "not json",
            )
            .unwrap();
        }
    };
    let health = crate::restore::watch_with(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
        &seams(100, &hook),
    )
    .unwrap();
    assert!(
        health["findings"].as_array().unwrap().iter().any(|row| {
            row["check"] == "hygiene"
                && row["subject"] == "lead"
                && row["ok"] == Value::Null
                && row["warning"] == "could-not-check"
        }),
        "{health}"
    );
    assert!(
        !health["findings"].as_array().unwrap().iter().any(|row| {
            row["check"] == "hygiene" && row["subject"] == "lead" && row["ok"] == false
        }),
        "{health}"
    );
    assert!(
        reason_contains(&unprocessed_rows(&health, "viewers"), "viewer for lead:"),
        "{health}"
    );
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
}

#[test]
fn non_observing_passes_do_not_launder_grace_clocks() {
    // #2912 review: health's `checked_at` refreshes on a pin, a duty
    // off and check only, but the clocks' own stamp does not. Each
    // stretch below ends 595s after the refreshed health (inside the
    // old 600s rule) and 605s after the last observation, so the aged
    // shell restarts its grace instead of closing at once.
    for case in ["pin", "duty-off", "check-only"] {
        let (fixture, host, config, _, _) = refused_restore_watch_world();
        let start = host.now();
        let run = |config: &RestoreConfig, check_only: bool| {
            let health = crate::restore::watch(
                &fixture.client,
                &fixture.root.join(".agentctl"),
                &host,
                config,
                &WatchOptions {
                    agent_watch_state_dir: None,
                    interval: Duration::from_secs(60),
                    once: true,
                    check_only,
                    wrkslots: None,
                    state_dir: Some(fixture.root.join("watch")),
                    queue_stale: Duration::from_secs(600),
                },
                None,
            );
            health.unwrap()
        };
        let mut off = config.clone();
        if case == "duty-off" {
            off.duties.tab_hygiene = false;
        }
        if case == "pin" {
            fs::write(fixture.root.join(".agentctl/tab-hygiene.pin"), "manual\n").unwrap();
        }
        let health = run(&off, case == "check-only");
        assert_eq!(health["checked_at"], start, "{case}: {health}");
        assert_eq!(
            health["hygiene_clocks_checked_at"],
            start - 10.0,
            "{case}: {health}"
        );
        assert_eq!(
            health["bare_shell_since"]["orphan"],
            start - 1000.0,
            "{case}: {health}"
        );
        assert!(
            fixture.client.closed.lock().unwrap().is_empty(),
            "{case}: {health}"
        );
        if case == "pin" {
            fs::remove_file(fixture.root.join(".agentctl/tab-hygiene.pin")).unwrap();
        }
        host.now.set(start + 595.0);
        let health = run(&config, false);
        super::PROCESS_STARTED_PANES.with(|panes| panes.borrow_mut().clear());
        super::COMPOSER_TEXT_PANES.with(|panes| panes.borrow_mut().clear());
        assert!(
            fixture.client.closed.lock().unwrap().is_empty(),
            "{case}: no fresh grace, no close: {health}"
        );
        assert_eq!(
            health["bare_shell_since"]["orphan"],
            start + 595.0,
            "{case}: {health}"
        );
        assert_eq!(
            health["hygiene_clocks_checked_at"],
            start + 595.0,
            "{case}: {health}"
        );
    }

    // A standalone failed census rewrites the state the same way.
    let fixture = two_lanes();
    let host = ScriptedHost::new();
    let start = host.now();
    idle_shells(&fixture, &host);
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let applied = apply_pass(&fixture, &host, None, &no_hook);
    assert!(
        reason_contains(&unprocessed_rows(&applied, "tab_hygiene"), "census failed"),
        "{applied}"
    );
    let state: Value = serde_json::from_str(
        &fs::read_to_string(fixture.root.join(".agentctl/tab-hygiene.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["checked_at"], start, "{state}");
    assert_eq!(state["hygiene_clocks_checked_at"], start - 10.0, "{state}");
    fixture.client.fail_panes.store(false, Ordering::Relaxed);
    host.now.set(start + 595.0);
    let applied = apply_pass(&fixture, &host, None, &no_hook);
    assert_eq!(applied["clocks_reset"], true, "{applied}");
    assert!(idle_closed(&fixture).is_empty(), "{applied}");
}

#[test]
fn restore_end_hygiene_names_dry_duty_off_and_errors() {
    // #2912 review: restore's final pass carries
    // `unprocessed_workspaces` on every path, not only a taken pass.
    for (case, hygiene, dry_run, needle) in [
        ("dry", true, true, "dry run"),
        ("duty-off", false, false, "tab_hygiene duty off"),
        ("error", true, false, "tab-hygiene lock"),
    ] {
        let fixture = policy_fixture();
        dead_agent(&fixture);
        if case == "error" {
            fs::create_dir(fixture.root.join(".agentctl/.tab-hygiene.lock")).unwrap();
        }
        let host = ScriptedHost::new();
        let config = policy_config(&fixture, hygiene);
        let mut opts = options(None);
        opts.dry_run = dry_run;
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &opts,
        )
        .unwrap();
        let rows = unprocessed_rows(&report["tab_hygiene"], "tab_hygiene");
        assert_eq!(rows.len(), 1, "{case}: {report}");
        assert!(rows[0]["workspace_id"].is_null(), "{case}: {report}");
        assert!(reason_contains(&rows, needle), "{case}: {report}");
    }
}

/// [`policy_config`] with the coordinator `coord` and the notify duty set.
fn notify_config(fixture: &Fixture, notify: bool) -> RestoreConfig {
    let document = json!({
        "schema": "agentctl-restore/v1",
        "units": [],
        "startup_delay_seconds": 7,
        "report_dir": fixture.root.join("reports"),
        "coordinator": "coord",
        "duties": {"tab_hygiene": true, "notify": notify},
    });
    let registry = fixture.root.join(".agentctl");
    fs::write(registry.join("restore.json"), document.to_string()).unwrap();
    RestoreConfig::load(&registry).unwrap()
}

/// A shell in another workspace labelled `coord`, in coord's directory: a
/// duplicate reported outside the own workspace.
fn foreign_duplicate(fixture: &Fixture, pane: &str) {
    let tab = format!("{pane}-tab");
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: pane.to_owned(),
        tab_id: tab.clone(),
        workspace_id: "other-workspace".to_owned(),
    });
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(tab, "coord".to_owned());
}

#[test]
fn watch_sends_duplicate_notices_only_with_the_notify_duty() {
    // #2807 S-B(2): with the notify duty off, watch sends no duplicate
    // notice; with it on, the coordinator gets one.
    for notify in [false, true] {
        let fixture = two_lanes();
        foreign_duplicate(&fixture, "w2-dup");
        let host = ScriptedHost::new();
        let config = notify_config(&fixture, notify);
        let options = WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: Some(fixture.root.join("watch")),
            queue_stale: Duration::from_secs(600),
        };
        let health = crate::restore::watch(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options,
            None,
        )
        .unwrap();
        let notices = fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|text| text.contains("duplicate of coord"))
            .count();
        assert_eq!(notices, usize::from(notify), "notify={notify}: {health}");
    }
}

#[test]
fn a_claude_transcript_verdict_needs_a_real_configuration_directory() {
    let root = std::env::temp_dir().join(format!("agentctl-verdict-{}", std::process::id()));
    let missing = root.join("nowhere");
    let empty = root.join("empty");
    let full = root.join("full");
    fs::create_dir_all(empty.join("projects")).unwrap();
    fs::create_dir_all(full.join("projects/elsewhere")).unwrap();
    fs::write(full.join("projects/elsewhere/s-1.jsonl"), "{}\n").unwrap();
    use crate::subagents::revive::claude_transcript_verdict as verdict;
    assert_eq!(verdict(std::slice::from_ref(&missing), "/w", "s-1"), None);
    assert_eq!(
        verdict(&[missing.clone(), empty.clone()], "/w", "s-1"),
        Some(false)
    );
    // Found under another project directory still counts (a moved working directory).
    assert_eq!(verdict(&[empty, full], "/w", "s-1"), Some(true));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn watch_unit_repair_off_skips_units_but_still_drains_queues() {
    // #1145 Phase 1: unit_repair off never starts/resets a unit, hygiene-adjacent
    // queue drain still runs, and the duty is skipped-by-config.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    fixture
        .manager()
        .queue_identified("lane", "queued while idle", None, None, Some("duty-1"))
        .unwrap();
    let host = ScriptedHost::new();
    host.answer("show bridge.service", 0, "ActiveState=inactive\n", "");
    let mut cfg = config(&fixture, None);
    cfg.duties.apply_override("unit_repair=off").unwrap();
    let findings = watch_pass(&fixture, &host, &cfg);
    assert!(
        findings.iter().any(|r| r["check"] == "duty"
            && r["subject"] == "unit_repair"
            && r["skipped"] == "skipped-by-config"),
        "{findings:?}"
    );
    assert!(
        findings
            .iter()
            .all(|r| r["check"] != "unit" && r["check"] != "timer"),
        "{findings:?}"
    );
    assert!(!changed_anything(&host), "{:?}", host.commands());
    assert!(
        host.commands()
            .iter()
            .all(|c| !c.contains("show bridge.service")),
        "{:?}",
        host.commands()
    );
    assert!(
        findings
            .iter()
            .any(|r| r["check"] == "herdr" && r["ok"] == true),
        "{findings:?}"
    );
    // The drain inside one watch pass runs with the product's
    // bounded ready/deadline budgets on a real clock, and on a
    // loaded host those can expire queueing for the shared pane
    // lock — by design the prompt then stays pending for the next
    // pass, as it does for the periodic watcher. So the condition
    // is that repeated passes drain it; the guard only reports a
    // hang.
    let drain_until = std::time::Instant::now() + std::time::Duration::from_secs(180);
    while !fixture
        .manager()
        .pending_prompts("lane")
        .unwrap()
        .is_empty()
        && std::time::Instant::now() < drain_until
    {
        let _ = watch_pass(&fixture, &host, &cfg);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        fixture
            .manager()
            .pending_prompts("lane")
            .unwrap()
            .is_empty(),
        "queue still drained"
    );
    // half-duty detection: notify on, unit_repair off
    assert!(
        findings.iter().any(|r| r["check"] == "duties"
            && r["warning"] == "half-duty"
            && r["detail"].as_str().unwrap().contains("unit_repair")),
        "{findings:?}"
    );
}

#[test]
fn watch_duties_each_off_skips_only_its_block() {
    // Each duty off independently: skipped row present, herdr row present unless herdr off.
    for duty in ["herdr", "slot_images", "restore_check", "queue_drain"] {
        let fixture = Fixture::new();
        let host = ScriptedHost::new();
        host.answer("show bridge.service", 0, "ActiveState=active\n", "");
        let mut cfg = config(&fixture, Some("coordinator"));
        cfg.duties.apply_override(&format!("{duty}=off")).unwrap();
        let findings = watch_pass(&fixture, &host, &cfg);
        assert!(
            findings.iter().any(|r| r["check"] == "duty"
                && r["subject"] == duty
                && r["skipped"] == "skipped-by-config"),
            "{duty}: {findings:?}"
        );
        match duty {
            "herdr" => assert!(
                findings.iter().all(|r| r["check"] != "herdr"),
                "{findings:?}"
            ),
            "restore_check" => assert!(
                findings.iter().all(|r| r["check"] != "restore"),
                "{findings:?}"
            ),
            "queue_drain" => assert!(
                findings.iter().all(|r| r["check"] != "queue"),
                "{findings:?}"
            ),
            _ => assert!(
                findings.iter().all(|r| r["check"] != "slot-images"),
                "{findings:?}"
            ),
        }
        if duty != "herdr" {
            assert!(
                findings.iter().any(|r| r["check"] == "herdr"),
                "{duty}: {findings:?}"
            );
        }
    }
}

#[test]
fn watch_notify_off_and_tab_hygiene_off_report_skipped_in_health() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "coordinator",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let host = ScriptedHost::new();
    host.answer("show bridge.service", 0, "ActiveState=active\n", "");
    let mut cfg = config(&fixture, Some("coordinator"));
    cfg.duties.apply_override("notify=off").unwrap();
    cfg.duties.apply_override("tab_hygiene=off").unwrap();
    cfg.duties.apply_override("status_requests=off").unwrap();
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join("registry"),
        &host,
        &cfg,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: true,
            wrkslots: None,
            state_dir: Some(fixture.root.join("watch")),
            queue_stale: Duration::from_secs(600),
        },
        None,
    )
    .unwrap();
    assert_eq!(health["duties"]["notify"], false, "{health}");
    assert_eq!(health["duties"]["unit_repair"], true, "{health}");
    for duty in ["notify", "tab_hygiene", "status_requests"] {
        assert!(
            health["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["check"] == "duty"
                    && r["subject"] == duty
                    && r["skipped"] == "skipped-by-config"),
            "{duty}: {health}"
        );
    }
    assert_eq!(health["notice"]["sent"], false);
    assert!(
        health["notice"]["reason"]
            .as_str()
            .unwrap()
            .contains("notify"),
        "{health}"
    );
    let sq = health["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["subject"] == "status_requests")
        .unwrap();
    assert!(sq["detail"].as_str().unwrap().contains("notifier"), "{sq}");
}

#[test]
fn restore_revives_with_the_recorded_profile_environment() {
    // #1412: restore brings a dead lane back through revive, so the relaunched
    // tab receives the recorded profile environment, not just the argv.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.report_session.store(true, Ordering::Relaxed);
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({"schema": "agentctl-profiles/v1", "profiles": {
            "muse-env": {"harness": "muse", "mode": "interactive", "argv": ["--approval-mode=never"], "env": {"RECOVERY_MODE": "on"}}
        }}),
    )
    .unwrap();
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                profile: Some("muse-env".to_owned()),
                environment: vec!["RECOVERY_MODE=on".to_owned()],
                resume: Some("lane-conversation".to_owned()),
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let old = fixture.manager().load("lane").unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(old.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["name"], "lane");
    assert_eq!(report["agents"][0]["action"], "revived", "{report}");
    let environments = fixture.client.environments.lock().unwrap();
    assert_eq!(environments.len(), 2);
    assert_eq!(environments[1], ["RECOVERY_MODE=on"]);
}

#[test]
fn watch_finds_a_headless_coordinator_alive_and_may_notify_it() {
    // #1916: agent-watch may only send notices to a coordinator it proved
    // alive. For a headless coordinator that proof is its wrapper
    // answering (#3328): a harness identity can outlive the wrapper
    // that drains the queue a notice would land in, and a wrapper in
    // backoff is a coordinator that's already coming back.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "coordinator",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let record = manager.load("coordinator").unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("coordinator").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242,
               "running_turn": null}),
    );
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let findings = watch_once(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, Some("coordinator")),
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: true,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let coordinator = findings
        .iter()
        .find(|row| row["check"] == "coordinator")
        .unwrap();
    assert_eq!(coordinator["ok"], true, "{findings:?}");
    assert_eq!(coordinator["detail"], "harness alive", "{findings:?}");
}

#[test]
fn watch_answers_a_managed_muse_hooks_dialog() {
    // #1932: one watch pass answers the exact dialog in this registry's
    // managed Muse lane and reports it as a hooks_trust finding.
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    *fixture.client.screen.lock().unwrap() = Some(
        "Review plugin hooks\n\
         39 new or changed hooks need your trust.\n\
         Hooks run commands on your machine when their event matches.\n\
         Approval follows the declaration, including after script updates.\n\
         \n\n\n\
         ⟩ 1. Review hooks\n\
         \x20 2. Trust all and continue\n\
         \x20 3. Continue without trusting\n\
         Up/Down to choose, Enter to confirm. Esc continues without trusting.\n"
            .to_owned(),
    );
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let findings = watch_once(
        &fixture.client,
        &registry,
        &host,
        &config,
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let row = findings
        .iter()
        .find(|row| row["check"] == "hooks_trust")
        .unwrap_or_else(|| panic!("no hooks_trust finding in {findings:?}"));
    assert_eq!(row["ok"], true, "{row}");
    assert!(
        row["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("declined hook trust (39 hooks)")),
        "{row}"
    );
    assert_eq!(fixture.client.hooks_answers.lock().unwrap().len(), 1);
}

#[test]
fn restore_restarted_midway_resumes_revived_lanes_and_finishes() {
    // #1934: the first boot attempt was killed by its unit timeout after
    // reviving lane-a; its partial report names that lane. The restarted
    // run carries lane-a forward (still alive, never relaunched) and
    // revives only lane-b, then completes the boot's report.
    let fixture = Fixture::new();
    let alive_named = |fixture: &Fixture, name: &str| {
        fixture
            .client
            .fresh_presentations
            .store(true, Ordering::Relaxed);
        fixture
            .manager()
            .start(
                name,
                &fixture.root,
                StartOptions {
                    harness: "codex".to_owned(),
                    resume: Some(format!("{name}-conversation")),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        fixture.manager().load(name).unwrap()
    };
    let lane_a = alive_named(&fixture, "lane-a");
    let lane_b = alive_named(&fixture, "lane-b");
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(lane_b.pane_id.clone().unwrap());
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    // The killed attempt's partial report, in this boot's epoch.
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")),
            "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "started_at": 1_999_999_000.0,
            "finished_at": 1_999_999_500.0,
            "dry_run": false,
            "complete": false,
            "in_progress": true,
            "coordinator": null,
            "agents": [{"name": "lane-a", "action": "revived", "pane_id": lane_a.pane_id}],
        })
        .to_string(),
    )
    .unwrap();
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["in_progress"], false, "{report}");
    let resumed = agent_row(&report, "lane-a");
    assert_eq!(resumed["action"], "revived", "{report}");
    assert_eq!(resumed["resumed"], true, "{report}");
    let finished = agent_row(&report, "lane-b");
    assert_eq!(finished["action"], "revived", "{report}");
    assert!(finished.get("resumed").is_none(), "{report}");
    assert_eq!(report["resumed_lanes"], json!(["lane-a"]), "{report}");
    // Carried forward, not relaunched: lane-a keeps its generation,
    // lane-b is a new one.
    assert_eq!(
        fixture.manager().load("lane-a").unwrap().token,
        lane_a.token
    );
    assert_ne!(
        fixture.manager().load("lane-b").unwrap().token,
        lane_b.token
    );
    let path = reports.join(format!("{BOOT}.json"));
    let recorded = crate::restore::read_report(&path).unwrap();
    assert_eq!(recorded["complete"], true, "{recorded}");
    assert_eq!(recorded["resumed_lanes"], json!(["lane-a"]), "{recorded}");
}

#[test]
fn restore_never_resumes_a_lane_whose_plan_only_skips_its_lifecycle() {
    // #1934 D3: a partial row claiming a launch_failed lane was
    // revived proves nothing — its revive plan skips on lifecycle, not
    // on a live harness. The restarted restore promotes it through the
    // normal recovery path instead of carrying the row forward.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane-a",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some("lane-a-conversation".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = fixture.manager().load("lane-a").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("agent start: timed out waiting for agent startup".to_owned());
    fixture.manager().save(&record).unwrap();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")),
            "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-a"},
            "started_at": 1_999_999_000.0,
            "finished_at": 1_999_999_500.0,
            "dry_run": false,
            "complete": false,
            "in_progress": true,
            "coordinator": null,
            "agents": [{"name": "lane-a", "action": "revived", "pane_id": record.pane_id}],
        })
        .to_string(),
    )
    .unwrap();
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    let row = agent_row(&report, "lane-a");
    assert_eq!(row["action"], "promoted", "{report}");
    assert!(row.get("resumed").is_none(), "{report}");
    assert_eq!(report["resumed_lanes"], json!([]), "{report}");
}

#[test]
fn watch_answers_a_lane_at_the_hooks_dialog_and_never_reads_a_hooks_directory_as_an_agent() {
    // #2237: a registry's `hooks/` directory holding only a hook script,
    // top-level (layout 1) or under `agents/` (layout 2), is no agent: the
    // watch's hooks sweep answers the real Muse lane at the dialog and
    // reports nothing about "hooks".
    for current in [false, true] {
        let fixture = Fixture::new();
        fixture
            .manager()
            .start(
                "lane",
                &fixture.root,
                StartOptions {
                    workspace_id: Some("workspace".to_owned()),
                    harness: "muse".to_owned(),
                    ..StartOptions::default()
                },
            )
            .unwrap();
        *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
        *fixture.client.screen.lock().unwrap() = Some(super::hooks_trust::DIALOG.to_owned());
        let registry = fixture.root.join("registry");
        let hooks = if current {
            registry.join("agents/hooks")
        } else {
            registry.join("hooks")
        };
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("permission-autodeny.py"), "#!/bin/sh\n").unwrap();
        let host = ScriptedHost::new();
        let findings = watch_once(
            &fixture.client,
            &registry,
            &host,
            &RestoreConfig {
                units: Vec::new(),
                ..config(&fixture, None)
            },
            &WatchOptions {
                agent_watch_state_dir: None,
                interval: Duration::from_secs(60),
                once: true,
                check_only: false,
                wrkslots: None,
                state_dir: Some(fixture.root.join("watch")),
                queue_stale: Duration::from_secs(600),
            },
            &mut Default::default(),
            &mut Default::default(),
            &mut Default::default(),
        );
        let hooks_trust: Vec<&Value> = findings
            .iter()
            .filter(|row| row["check"] == "hooks_trust")
            .collect();
        assert_eq!(hooks_trust.len(), 1, "current={current}: {findings:?}");
        assert_eq!(hooks_trust[0]["subject"], "lane", "{findings:?}");
        assert_eq!(hooks_trust[0]["ok"], true, "{findings:?}");
        assert!(
            !findings.iter().any(
                |row| row["subject"] == "hooks" || row.to_string().contains("hooks/agent.json")
            ),
            "current={current}: {findings:?}"
        );
        assert_eq!(fixture.client.hooks_answers.lock().unwrap().len(), 1);
    }
}

#[test]
fn restore_revives_with_arguments_set_after_launch() {
    // #2558: arguments changed with `agentctl set` after launch are what
    // restore's revive runs after a reboot.
    let fixture = Fixture::new();
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test launch profiles", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "profiles": {"p": {
                "harness": "claude",
                "mode": "interactive",
                "argv": ["--dangerously-skip-permissions"],
            }},
        }),
    )
    .unwrap();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("p".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("lane").unwrap();
    fixture
        .manager()
        .set_launch_args(
            "lane",
            &crate::subagents::LaunchArgsChange::Add("--strict-mcp-config".to_owned()),
        )
        .unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    let registry = fixture.root.join("registry");
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();
    assert_eq!(report["agents"][0]["action"], "revived", "{report}");
    let revived = fixture.manager().load("lane").unwrap();
    assert!(
        revived
            .arguments
            .contains(&"--strict-mcp-config".to_owned()),
        "{:?}",
        revived.arguments
    );
}

#[test]
fn a_watch_pass_reports_a_protected_stale_tail_without_healing_it() {
    // #2733: the stale tail of `a_live_console_viewer...`, with its
    // agent the configured coordinator. Health carries a healthy
    // `stale-tail-protected` finding; nothing is typed, closed or
    // re-recorded, so no alert or close-and-replace follows.
    let (fixture, host, mut config) = dead_viewer_world();
    config.coordinator = Some("lead".to_owned());
    fixture
        .manager()
        .set_viewer_tab_kind("lead", Some("tab-v".to_owned()), Some("tail"))
        .unwrap();
    fixture.client.custom_alive.store(true, Ordering::Relaxed);
    fixture
        .client
        .tail_panes
        .lock()
        .unwrap()
        .insert("pv".to_owned());
    fixture.client.tab_infos.lock().unwrap().insert(
        "tab-v".to_owned(),
        crate::client::TabInfo {
            workspace_id: Some("workspace".to_owned()),
            pane_count: Some(1),
            agent_status: None,
        },
    );
    let health = crate::restore::watch(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &viewer_watch_options(&fixture, false),
        None,
    )
    .unwrap();
    let findings = viewer_findings(&health);
    assert_eq!(findings.len(), 1, "{health}");
    assert_eq!(findings[0]["ok"], true, "{health}");
    assert_eq!(
        findings[0]["viewer"]["state"], "stale-tail-protected",
        "{health}"
    );
    assert!(fixture.client.viewer_commands.lock().unwrap().is_empty());
    assert!(fixture.client.closed_tabs.lock().unwrap().is_empty());
    assert_eq!(
        fixture
            .manager()
            .load("lead")
            .unwrap()
            .viewer_tab()
            .as_deref(),
        Some("tab-v")
    );
}

/// The coordinator's live pane, moved to `tab` and missed by every
/// pane listing (#2733); its recorded seat tab stays stale, and only
/// `pane get` places it.
fn hidden_live_coordinator(fixture: &Fixture, coord: &AgentRecord, tab: &str) {
    let pane = coord.pane_id.clone().unwrap();
    for found in fixture.client.panes.lock().unwrap().iter_mut() {
        if found.pane_id == pane {
            found.tab_id = tab.to_owned();
        }
    }
    fixture
        .client
        .unlisted_panes
        .lock()
        .unwrap()
        .insert(pane.clone());
    fixture.client.dead_panes.lock().unwrap().remove(&pane);
    fixture.client.started.store(true, Ordering::Relaxed);
}

#[test]
fn restore_keeps_a_tab_a_live_seat_fate_places_the_coordinator_in() {
    // #2733 review: the coordinator's seat tab is stale, both
    // listings miss its live pane, and `pane get` places it in a tab
    // carrying the restoring lane's label beside a sole listed idle
    // or dead sibling. The pre-launch sweep and the post-launch tidy
    // close nothing there.
    for dead in [false, true] {
        let fixture = policy_fixture();
        let coord = dead_named(&fixture, "coord");
        dead_named(&fixture, "lane");
        named_pane(&fixture, "sibling", "shared-tab", "workspace", "lane", true);
        if dead {
            fixture
                .client
                .gone_entries
                .lock()
                .unwrap()
                .insert("sibling".to_owned());
        }
        hidden_live_coordinator(&fixture, &coord, "shared-tab");
        *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
        let host = ScriptedHost::new();
        let config = coordinator_config(&fixture, "coord");
        let report = restore(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &options(None),
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "revived", "dead={dead}: {report}");
        let kept = dead_row(row, "shared-tab");
        assert_eq!(kept["action"], "kept", "dead={dead}: {report}");
        assert_eq!(kept["class"], "live", "dead={dead}: {report}");
        assert!(
            kept["reason"].as_str().unwrap().contains("listing missed"),
            "dead={dead}: {report}"
        );
        let closed = fixture.client.closed.lock().unwrap().clone();
        assert!(
            !closed.contains(&"sibling".to_owned()),
            "dead={dead}: {closed:?}"
        );
        assert!(
            !closed.contains(coord.pane_id.as_ref().unwrap()),
            "dead={dead}: {closed:?}"
        );
        assert!(
            !report["tidy"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["pane_id"] == "sibling" && row["action"] == "closed-duplicate"),
            "dead={dead}: {report}"
        );
    }
}

#[test]
fn revive_never_relaunches_the_sibling_of_a_missed_live_pane() {
    // #2733 review: the lane's recorded pane is gone and the only
    // same-named idle shell shares its tab with the coordinator's
    // live pane, which the census missed. Revive launches afresh
    // instead of relaunching into that sibling.
    let fixture = policy_fixture();
    let coord = dead_named(&fixture, "coord");
    let lane = dead_named(&fixture, "lane");
    lose_recorded_pane(&fixture, &lane);
    named_pane(&fixture, "sibling", "shared-tab", "workspace", "lane", true);
    hidden_live_coordinator(&fixture, &coord, "shared-tab");
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let revived = fixture
        .manager()
        .revive("lane", false, None, Duration::from_secs(30))
        .unwrap();
    assert_ne!(revived["pane_id"], "sibling", "{revived}");
    assert!(
        fixture
            .client
            .panes
            .lock()
            .unwrap()
            .iter()
            .any(|pane| pane.pane_id == "sibling" && pane.tab_id == "shared-tab"),
        "{revived}"
    );
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"sibling".to_owned()),
        "{revived}"
    );
}

#[test]
fn restore_sweep_rechecks_a_live_seat_fate_before_closing() {
    // #2733 review: between classification and close, another
    // record comes to name a live pane every listing misses in the
    // duplicate's tab. The fresh claimed check probes its fate, so
    // the scoped listing still missing it cannot close the sibling.
    let fixture = policy_fixture();
    dead_named(&fixture, "coord");
    dead_named(&fixture, "lane");
    named_pane(&fixture, "orphan", "orphan-tab", "workspace", "lane", true);
    named_pane(&fixture, "hidden", "orphan-tab", "workspace", "lane", false);
    fixture
        .client
        .unlisted_panes
        .lock()
        .unwrap()
        .insert("hidden".to_owned());
    *fixture.client.screen.lock().unwrap() = Some("$ ".to_owned());
    let record = fixture.root.join(".agentctl/agents/coord/agent.json");
    crate::restore::TIDY_BEFORE_ACT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |pane: &str| {
            if pane == "orphan" {
                let mut value: Value =
                    serde_json::from_str(&fs::read_to_string(&record).unwrap()).unwrap();
                rewrite_key(&mut value, "pane_id", &Some(json!("hidden")));
                fs::write(&record, value.to_string()).unwrap();
            }
        }));
    });
    let host = ScriptedHost::new();
    let config = coordinator_config(&fixture, "coord");
    let report = restore(
        &fixture.client,
        &fixture.root.join(".agentctl"),
        &host,
        &config,
        &options(None),
    );
    crate::restore::TIDY_BEFORE_ACT.with(|hook| *hook.borrow_mut() = None);
    let report = report.unwrap();
    let kept = dead_row(agent_row(&report, "lane"), "orphan-tab");
    assert_eq!(kept["action"], "kept", "{report}");
    assert!(
        kept["reason"]
            .as_str()
            .unwrap()
            .contains("record now names"),
        "{report}"
    );
    assert!(
        !fixture
            .client
            .closed
            .lock()
            .unwrap()
            .contains(&"orphan".to_owned()),
        "{report}"
    );
}

#[test]
fn a_watch_pass_never_heals_a_protected_tail_the_listing_missed() {
    // #2733 review: every listing persistently misses the protected
    // coordinator's tail, or lists only an idle sibling while
    // Herdr's tab report counts the tail beside it. The census proof
    // is unproven either way: nothing is typed, created, closed or
    // re-recorded.
    for (case, count) in [("empty", 1), ("count-disagreeing", 2)] {
        let (fixture, host, mut config) = dead_viewer_world();
        config.coordinator = Some("lead".to_owned());
        fixture
            .manager()
            .set_viewer_tab_kind("lead", Some("tab-v".to_owned()), Some("tail"))
            .unwrap();
        if case == "empty" {
            fixture
                .client
                .unlisted_panes
                .lock()
                .unwrap()
                .insert("pv".to_owned());
        }
        fixture.client.tab_infos.lock().unwrap().insert(
            "tab-v".to_owned(),
            crate::client::TabInfo {
                workspace_id: Some("workspace".to_owned()),
                pane_count: Some(count),
                agent_status: None,
            },
        );
        let health = crate::restore::watch(
            &fixture.client,
            &fixture.root.join(".agentctl"),
            &host,
            &config,
            &viewer_watch_options(&fixture, false),
            None,
        )
        .unwrap();
        let findings = viewer_findings(&health);
        assert_eq!(findings.len(), 1, "{case}: {health}");
        assert_eq!(
            findings[0]["viewer"]["state"], "unproven",
            "{case}: {health}"
        );
        assert!(
            findings[0]["viewer"]["reason"]
                .as_str()
                .unwrap()
                .contains("tab report counts"),
            "{case}: {health}"
        );
        assert!(
            fixture.client.viewer_commands.lock().unwrap().is_empty(),
            "{case}"
        );
        assert!(
            fixture.client.closed_tabs.lock().unwrap().is_empty(),
            "{case}"
        );
        let record = fixture.manager().load("lead").unwrap();
        assert_eq!(record.viewer_tab().as_deref(), Some("tab-v"), "{case}");
        assert_eq!(record.viewer_kind().as_deref(), Some("tail"), "{case}");
    }
}

// --- Slotted headless lanes through a restore (#3328 headless-slot-box) -------------------
//
// Restore picked a slotted headless lane up whole before a revive
// existed for it: it remounted the slot, held it, verified the bind,
// and then refused the lane, which stranded the reboot hold because
// the transfer was the hold's only exit. These tests run the whole
// restore, with the slot manager scripted on the host and a fake one
// at the team folder's `bin/wrkslots` for the proof revive itself
// asks for. The wrapper launch is the seam in `headless.rs`, since a
// scripted host scripts `host.run` alone and a launch reaches
// systemctl, this binary and the filesystem.

const HEADLESS_OLD_BOOT: &str = "99999999-8888-7777-6666-555555555555";

fn headless_restore_identity(boot: &str, pid: u64) -> CustomProcessIdentity {
    CustomProcessIdentity {
        version: 1,
        boot_id: boot.to_owned(),
        pid,
        starttime_ticks: pid + 10,
        executable_device: 5,
        executable_inode: 6,
    }
}

/// One slotted headless lane a reboot killed: a running record pinning
/// the previous boot's harness, which is also what makes the restore
/// detect the restart. Returns the slot directory.
fn slotted_headless_lane(fixture: &Fixture, name: &str) -> PathBuf {
    slotted_headless_lane_with(
        fixture,
        name,
        "lane1",
        &fixture.root.join("bin/wrkslots"),
        true,
    )
}

/// The same lane in `slot`, proved by the fake manager at `script`.
/// An explicit manager is what start pins on the record, so a script
/// anywhere but the team folder is a shell-only lane; an unexplicit
/// one has to stand at `bin/wrkslots`, where the configuration finds
/// it and no pin is written.
fn slotted_headless_lane_with(
    fixture: &Fixture,
    name: &str,
    slot: &str,
    script: &Path,
    explicit: bool,
) -> PathBuf {
    let project = fixture.root.join("project");
    let slot_path = project.join("worktrees/slots").join(slot);
    fs::create_dir_all(&slot_path).unwrap();
    fs::write(project.join(".wrkslots.yml"), "schema: 2\n").unwrap();
    let owner = fixture.root.join("headless-slot-owner");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    if !script.exists() {
        write_executable(
            script,
            &format!(
                r#"#!/usr/bin/env python3
import json, os, shlex, sys
argv = sys.argv[1:]
def value(flag, default=None):
    return argv[argv.index(flag) + 1] if flag in argv else default
if "shell-command" in argv:
    head = argv[:argv.index("--")] if "--" in argv else argv
    command = argv[argv.index("--") + 1:] if "--" in argv else ["/bin/bash", "-i"]
    rendered = [sys.executable, "-I", os.path.abspath(__file__),
                "--project-root", value("--project-root"), "run", {slot_name:?},
                "--slot-type", "agent", "--cwd", {slot:?}]
    for flag in ("--checkout-alias", "--isolation"):
        if flag in head: rendered += [flag, head[head.index(flag) + 1]]
    if "--require-in-place" in head: rendered.append("--require-in-place")
    for at, word in enumerate(head):
        if word == "--read-write": rendered += [word, head[at + 1]]
    rendered += ["--", *command]
    print(json.dumps({{"command": "exec " + shlex.join(rendered), "argv": rendered,
                       "slot_path": {slot:?}, "slot_type": "agent", "cwd": {slot:?}, "isolation": value("--isolation", "cgroup")}}))
elif "status" in argv:
    owner = int(open({owner:?}).read()) if os.path.exists({owner:?}) else None
    print(json.dumps({{"active": [{{"slot": {slot_name:?}, "generation": 3, "agent": {slot_name:?},
                                    "owner": {{"pid": owner}} if owner else None,
                                    "owner_state": "live" if owner else "indeterminate"}}]}}))
elif "transfer-owner" in argv:
    print("transferred")
elif "run" in argv:
    command = argv[argv.index("--") + 1:]
    os.chdir(value("--cwd"))
    os.environ["WRKSLOTS_SLOT"] = {slot_name:?}
    os.environ["WRKSLOTS_SANDBOX"] = value("--isolation", "cgroup")
    os.execvp(command[0], command)
else:
    print("unknown", file=sys.stderr); sys.exit(3)
"#,
                slot = slot_path.display().to_string(),
                slot_name = slot,
                owner = owner.display().to_string(),
            ),
        );
    }
    let manager = fixture.manager();
    manager
        .start_headless(
            name,
            &project,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                brief: Some("do the thing".to_owned()),
                slot: Some(SlotLaunch {
                    slot: slot.to_owned(),
                    project: Some(project.clone()),
                    executable: explicit.then(|| script.to_path_buf()),
                    ..SlotLaunch::default()
                }),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let mut record = manager.load(name).unwrap();
    record.harness_identity = Some(headless_restore_identity(HEADLESS_OLD_BOOT, 111));
    manager.save(&record).unwrap();
    slot_path
}

fn slotless_headless_lane(fixture: &Fixture, name: &str) {
    let manager = fixture.manager();
    manager
        .start_headless(
            name,
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let mut record = manager.load(name).unwrap();
    record.harness_identity = Some(headless_restore_identity(HEADLESS_OLD_BOOT, 111));
    manager.save(&record).unwrap();
}

/// The wrapper launch these tests pretend: a wrapper whose harness
/// spawned on this boot as pid 222.
fn spawned_on_this_boot() -> super::headless::FakeWrapperLaunch {
    super::headless::FakeWrapperLaunch {
        status: json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
                       "running_turn": null}),
        harness_identity: Some(headless_restore_identity(BOOT, 222)),
        ..super::headless::FakeWrapperLaunch::default()
    }
}

/// Script the slot's status row, with restore's reboot hold standing
/// on it and the previous boot's harness still its owner. Queued
/// twice, as `script_slot_transfer_owned_by` documents.
fn script_held_slot(host: &ScriptedHost, name: &str) {
    // The previous boot's harness: a generation wrkslots judges dead,
    // whatever process holds pid 111 now.
    script_held_slot_with_owner_state(host, name, 111, "dead");
}

fn script_held_slot_owned_by(host: &ScriptedHost, name: &str, owner: u64) {
    script_held_slot_with_owner_state(host, name, owner, "live");
}

fn script_held_slot_with_owner_state(host: &ScriptedHost, name: &str, owner: u64, state: &str) {
    script_held_named_slot(host, name, "lane1", owner, state);
}

fn script_held_named_slot(host: &ScriptedHost, name: &str, slot: &str, owner: u64, state: &str) {
    let status = json!({"active": [{
        "slot": slot, "agent": slot, "generation": 3,
        "hold_reason": format!("reboot: agent {name} waits for agentctl restore"),
        "owner": {"pid": owner}, "owner_state": state,
    }]})
    .to_string();
    for _ in 0..2 {
        host.answer(
            &format!("status --slot {slot} --format json"),
            0,
            &status,
            "",
        );
    }
}

#[test]
fn restore_brings_a_slotted_headless_lane_back_and_the_recheck_asks_its_wrapper() {
    let fixture = Fixture::new();
    let slot_path = slotted_headless_lane(&fixture, "lead");
    let old = fixture.manager().load("lead").unwrap();
    let session = old.headless_session().unwrap();
    let host = ScriptedHost::new();
    // An image-backed slot, so the bind proof runs a command of its
    // own rather than verifying a plain worktree in memory, and the
    // host watches the wrapper's socket at every command. The fake
    // launch serves that socket, which places the launch itself
    // between the commands around it. Restore asks every project, so
    // the lane's own is named by its working directory.
    host.answer_in(
        "image status",
        &fixture.root.join("project").display().to_string(),
        0,
        &format!("work/lane1 at {} (ready)\n", slot_path.display()),
        "",
    );
    host.answer(
        "findmnt",
        0,
        &format!("{} /dev/loop0\n", slot_path.display()),
        "",
    );
    host.watch(crate::headless::control::socket_path(
        &fixture.manager().directory("lead").unwrap(),
    ));
    script_held_slot(&host, "lead");
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let registry = fixture.root.join("registry");
    let bin = fixture.root.join("bin/wrkslots");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some(&bin.display().to_string())),
    )
    .unwrap();

    assert_eq!(report["restart_detected"], true, "{report}");
    let row = agent_row(&report, "lead");
    // Revived, and still revived after the survival recheck: the
    // record has no pane, so a recheck that asked `pane_info` read
    // every good headless relaunch as died-after-launch.
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(row["headless"], true, "{report}");
    assert_eq!(row["slot_bind"]["action"], "verified", "{report}");
    assert_eq!(row["slot_owner"]["action"], "transferred", "{report}");
    assert_eq!(row["slot_owner"]["owner_pid"], 222, "{report}");
    assert_eq!(row["slot_owner"]["unheld"], true, "{report}");
    // No viewer tab was swept and no fresh conversation was offered: a
    // Claude lane with no transcript anywhere still comes back on its
    // own session, because the wrapper owns that judgement.
    assert!(row.get("dead_named_tabs").is_none(), "{report}");
    assert_eq!(report["fresh_starts"], json!([]), "{report}");
    assert_eq!(report["slot_holds"][0]["action"], "held", "{report}");
    assert_eq!(report["refused"], 0, "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(launches.calls(), ["lead"]);

    let new = fixture.manager().load("lead").unwrap();
    assert_eq!(new.token, old.token);
    assert_eq!(new.headless_session().unwrap(), session);
    assert_eq!(new.slot.as_deref(), Some("lane1"));

    // Remount, then the hold, then the transfer and its unhold: the
    // wrapper launch sits between the bind proof and the transfer, so
    // the lane never starts in a slot nobody checked.
    let commands = host.commands();
    let at = |needle: &str| {
        commands
            .iter()
            .position(|command| command.contains(needle))
            .unwrap_or_else(|| panic!("no {needle} in {commands:?}"))
    };
    assert!(
        at("image status") < at("hold lane1 --reason"),
        "{commands:?}"
    );
    assert!(
        at("hold lane1 --reason") < at("transfer-owner lane1"),
        "{commands:?}"
    );
    assert!(
        at("transfer-owner lane1") < at("unhold lane1"),
        "{commands:?}"
    );
    assert!(
        commands[at("transfer-owner lane1")].contains("--owner-pid 222"),
        "the transfer names this boot's harness, not the pin the reboot left: {commands:?}"
    );
    // The launch itself, placed by its socket: nothing answered when
    // the remount, the hold or the bind proof ran, and the wrapper
    // stood by the time its harness was transferred. Without this the
    // test only ordered the commands around a launch it couldn't see.
    let serving = host.watched_at();
    for needle in ["image status", "hold lane1 --reason", "findmnt"] {
        assert!(
            !serving[at(needle)],
            "no wrapper stood at {needle}: {commands:?} {serving:?}"
        );
    }
    assert!(
        at("findmnt") < at("transfer-owner lane1") && serving[at("transfer-owner lane1")],
        "the wrapper launched between the bind proof and the transfer: {commands:?} {serving:?}"
    );
}

#[test]
fn restore_does_not_strand_a_reboot_hold_on_a_live_headless_lane() {
    // A headless unit has no ordering against restore, so its wrapper
    // is regularly back before restore reaches it — and a hold from an
    // earlier attempt can be standing on the slot meanwhile. This run
    // places no second hold and drops the one that's there, which is
    // the exit the hold never had.
    let fixture = Fixture::new();
    slotted_headless_lane(&fixture, "lead");
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(headless_restore_identity(BOOT, 777));
    manager.save(&record).unwrap();
    fs::write(fixture.root.join("headless-slot-owner"), "777").unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 777,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242,
               "running_turn": null}),
    );
    // The restart is a user-manager restart, which leaves wrappers
    // standing: the recorded report names an earlier epoch of this
    // boot, and this lane's pin is from this boot.
    let host = ScriptedHost::new();
    // The live harness owns the slot: that, not the wrapper answering,
    // is what lets this run skip the hold and drop the standing one.
    script_held_slot_owned_by(&host, "lead", 777);
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let registry = fixture.root.join("registry");
    let bin = fixture.root.join("bin/wrkslots");
    let config = config(&fixture, None);
    let earlier = json!({
        "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")), "boot_id": BOOT, "complete": true,
        "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-0"},
        "agents": [],
    });
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(reports.join(format!("{BOOT}.json")), earlier.to_string()).unwrap();
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &options(Some(&bin.display().to_string())),
    )
    .unwrap();

    assert_eq!(report["restart_detected"], true, "{report}");
    assert_eq!(report["slot_holds"][0]["action"], "not-held", "{report}");
    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(
        row["reason"], "recorded harness process is alive",
        "{report}"
    );
    // The plan's slot answer reaches the report instead of being
    // dropped on the way to a skipped row.
    assert_eq!(row["slot_owner"], "already-owned", "{report}");
    assert_eq!(row["slot_hold"]["action"], "unheld", "{report}");
    assert!(launches.calls().is_empty());
    let commands = host.commands();
    assert!(
        !commands
            .iter()
            .any(|command| command.contains("hold lane1 --reason")),
        "no hold was placed on a live lane: {commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|command| command.contains("unhold lane1")),
        "the standing reboot hold was dropped: {commands:?}"
    );
}

#[test]
fn a_wrapper_still_starting_leaves_the_bind_owed_and_the_hold_standing() {
    // The socket serves before the first harness spawns, and this
    // record still pins the previous boot's pid 111. Transferring that
    // pid would be asking about a ghost, so the row says the lane is
    // starting, the bind stands owed on the record, and the hold stays.
    let fixture = Fixture::new();
    slotted_headless_lane(&fixture, "lead");
    let host = ScriptedHost::new();
    script_held_slot(&host, "lead");
    let launches = super::headless::pretend_wrapper_launch(super::headless::FakeWrapperLaunch {
        status: json!({"ok": true, "status": "starting", "busy": false, "harness_pid": null,
                       "running_turn": null}),
        harness_identity: None,
        ..super::headless::FakeWrapperLaunch::default()
    });
    let registry = fixture.root.join("registry");
    let bin = fixture.root.join("bin/wrkslots");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &RestoreOptions {
            startup_timeout: Duration::from_secs(2),
            ..options(Some(&bin.display().to_string()))
        },
    )
    .unwrap();

    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "revived", "the wrapper is up: {report}");
    assert_eq!(row["slot_owner"]["action"], "refused", "{report}");
    assert!(
        row["slot_owner"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("still starting") && reason.contains("owed")),
        "{report}"
    );
    assert_eq!(
        row["slot_owner"]["remedy"], "agentctl rebind-slot lead",
        "{report}"
    );
    assert_eq!(launches.calls(), ["lead"]);
    assert!(
        fixture
            .manager()
            .load("lead")
            .unwrap()
            .slot_owner_owed()
            .is_some(),
        "status and doctor keep naming the owed bind"
    );
    let commands = host.commands();
    assert!(
        !commands
            .iter()
            .any(|command| command.contains("transfer-owner")),
        "no transfer was asked for the previous boot's pid: {commands:?}"
    );
    assert!(
        !commands
            .iter()
            .any(|command| command.contains("unhold lane1")),
        "the hold stands until the wrapper binds a harness: {commands:?}"
    );
    // And that promise has an exit (#3328). The report completes
    // despite the refused transfer, so no later restore re-runs this
    // lane; the wrapper's own bind of the harness it finally spawns
    // is the only thing left that can drop the hold, and it does,
    // through the same `bind_slot_owner` the spawn thread calls.
    assert_eq!(report["complete"], true, "{report}");
    script_held_slot(&host, "lead");
    let project = fixture.root.join("project");
    let row = crate::restore::bind_slot_owner(&host, &bin, &project, "lane1", "lead", 222).unwrap();
    assert_eq!(row["agentctl_reboot_hold_unheld"], true, "{row}");
    let commands = host.commands();
    let transfer = commands
        .iter()
        .position(|command| command.contains("transfer-owner lane1"))
        .unwrap();
    assert!(
        commands[transfer..]
            .iter()
            .any(|command| command.contains("unhold lane1")),
        "the late bind dropped the hold: {commands:?}"
    );
}

#[test]
fn a_down_herdr_still_brings_the_headless_lanes_back() {
    // The certificate gates every lane and Herdr gates the lanes that
    // live in it. The boot doesn't complete, so the bounded retry
    // comes back for the pane lane once Herdr answers.
    let fixture = Fixture::new();
    dead_agent(&fixture);
    slotless_headless_lane(&fixture, "lead");
    let host = ScriptedHost::new();
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let registry = fixture.root.join("registry");
    let mut config = config(&fixture, Some("lead"));
    config.herdr_wait_seconds = 0;
    config.also_registered = vec![crate::restore::AlsoRegistered {
        registry: fixture.root.join("elsewhere"),
        name: "lead".to_owned(),
        unknown: Default::default(),
    }];
    fixture.client.fail_panes.store(true, Ordering::Relaxed);
    let report = restore(&fixture.client, &registry, &host, &config, &options(None)).unwrap();

    assert_eq!(report["herdr"]["ready"], false, "{report}");
    assert_eq!(report["coordinator"]["action"], "revived", "{report}");
    assert_eq!(report["coordinator"]["headless"], true, "{report}");
    assert!(
        report["also_registered"].is_null(),
        "a headless coordinator has no pane to register elsewhere: {report}"
    );
    assert_eq!(
        report["agents"].as_array().map(|rows| rows.len()),
        Some(0),
        "the pane lane stays unrowed, as a down Herdr always left it: {report}"
    );
    assert_eq!(report["complete"], false, "{report}");
    assert_eq!(launches.calls(), ["lead"]);
}

#[test]
fn restore_holds_no_slot_for_a_lane_outside_the_pinned_desired_set() {
    // The hold had no exit for a lane the lane loop was never going to
    // reach, pane or headless alike.
    let fixture = Fixture::new();
    slotted_headless_lane(&fixture, "lead");
    let host = ScriptedHost::new();
    let registry = fixture.root.join("registry");
    let bin = fixture.root.join("bin/wrkslots");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &RestoreConfig {
            agents: Some(vec!["someone-else".to_owned()]),
            ..config(&fixture, None)
        },
        &options(Some(&bin.display().to_string())),
    )
    .unwrap();
    assert_eq!(agent_row(&report, "lead")["action"], "excluded", "{report}");
    assert_eq!(report["slot_holds"], json!([]), "{report}");
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("lane1")),
        "no slot work ran for an undesired lane: {:?}",
        host.commands()
    );
}

#[test]
fn a_live_lane_the_bind_check_refuses_still_loses_its_reboot_hold() {
    // The bind check short-circuits the lane loop, so a wrapper that's
    // already back never reaches the release its skipped row would
    // have met — and it won't spawn again on restore's account, which
    // makes the bind that drops holds no help here. The coordinator's
    // seat and an ordinary lane both have to come out unheld.
    for coordinator in [None, Some("lead")] {
        let fixture = Fixture::new();
        let slot_path = slotted_headless_lane(&fixture, "lead");
        let manager = fixture.manager();
        let mut record = manager.load("lead").unwrap();
        record.harness_identity = Some(headless_restore_identity(BOOT, 777));
        manager.save(&record).unwrap();
        super::headless::serve_fake_wrapper(
            &manager.directory("lead").unwrap(),
            json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 777,
                   "session": record.headless_session().unwrap(), "wrapper_pid": 4242,
                   "running_turn": null}),
        );
        let host = ScriptedHost::new();
        host.answer_in(
            "image status",
            &fixture.root.join("project").display().to_string(),
            0,
            &format!("work/lane1 at {} (ready)\n", slot_path.display()),
            "",
        );
        // The hold and the lane loop each check the bind.
        host.answer("findmnt", 1, "", "");
        host.answer("findmnt", 1, "", "");
        script_held_slot_owned_by(&host, "lead", 777);
        let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
        let reports = fixture.root.join("reports");
        fs::create_dir_all(&reports).unwrap();
        fs::write(
            reports.join(format!("{BOOT}.json")),
            json!({
                "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")), "boot_id": BOOT, "complete": true,
                "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-0"},
                "agents": [],
            })
            .to_string(),
        )
        .unwrap();
        let registry = fixture.root.join("registry");
        let bin = fixture.root.join("bin/wrkslots");
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config(&fixture, coordinator),
            &options(Some(&bin.display().to_string())),
        )
        .unwrap();

        let row = if coordinator.is_some() {
            &report["coordinator"]
        } else {
            agent_row(&report, "lead")
        };
        assert_eq!(row["action"], "refused", "{coordinator:?}: {report}");
        assert_eq!(row["slot_bind"]["action"], "refused", "{report}");
        assert_eq!(row["slot_hold"]["action"], "unheld", "{report}");
        assert!(launches.calls().is_empty());
        assert!(
            host.commands()
                .iter()
                .any(|command| command.contains("unhold lane1")),
            "{:?}",
            host.commands()
        );
    }
}

#[test]
fn a_live_pane_lane_the_bind_check_refuses_still_loses_its_reboot_hold() {
    // A pane that survived the restart has no later bind coming at
    // all: revive won't touch it and nothing respawns its harness. The
    // hold restore placed on it this run has to go here or nowhere —
    // but only when that harness is the slot's owner (#3328 review).
    // Somebody else's pid on the row means the lane hasn't proved it's
    // back, however alive the pane looks.
    for owner_matches in [true, false] {
        let fixture = Fixture::new();
        fixture
            .client
            .fresh_presentations
            .store(true, Ordering::Relaxed);
        fixture
            .manager()
            .start(
                "boxed",
                &fixture.root,
                StartOptions {
                    harness: "codex".to_owned(),
                    resume: Some("goal-conversation".to_owned()),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        fixture.client.started.store(true, Ordering::Relaxed);
        let mut record = fixture.manager().load("boxed").unwrap();
        record.slot = Some("boxed-slot".to_owned());
        record.slot_project = Some(fixture.root.display().to_string());
        record.slot_isolation = Some("userns".to_owned());
        record.launch_spec = None;
        fixture.manager().save(&record).unwrap();
        let harness = fixture
            .manager()
            .live_harness_pid("boxed")
            .expect("the pane's harness is live");
        let host = ScriptedHost::new();
        let root = fixture.root.display().to_string();
        host.answer(
            "image status",
            0,
            &format!("work/boxed-slot at {root} (ready)\n"),
            "",
        );
        // The hold and the lane loop each check the bind.
        host.answer("findmnt", 1, "", "");
        host.answer("findmnt", 1, "", "");
        script_slot_transfer_owned_by(
            &host,
            "boxed-slot",
            "boxed",
            Some(if owner_matches { harness } else { harness + 1 }),
        );
        let registry = fixture.root.join("registry");
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config(&fixture, None),
            &options(Some("/opt/wrkslots")),
        )
        .unwrap();

        assert_eq!(report["slot_holds"][0]["action"], "held", "{report}");
        let row = agent_row(&report, "boxed");
        assert_eq!(row["action"], "refused", "{report}");
        let unheld = host
            .commands()
            .iter()
            .any(|command| command.contains("unhold boxed-slot"));
        if owner_matches {
            assert_eq!(row["slot_hold"]["action"], "unheld", "{report}");
            assert_eq!(row["slot_hold"]["owner_pid"], harness, "{report}");
            assert!(unheld, "{:?}", host.commands());
        } else {
            assert_eq!(row["slot_hold"]["action"], "kept", "{report}");
            assert_eq!(row["slot_hold"]["harness_pid"], harness, "{report}");
            assert_eq!(
                row["slot_hold"]["remedy"], "agentctl rebind-slot boxed",
                "{report}"
            );
            assert!(!unheld, "no unhold ran: {:?}", host.commands());
        }
    }
}

/// One restore of a slotted headless lane whose wrapper already
/// answers, naming `harness` as its child when it has one, in a slot
/// whose bind mount is present exactly when `mounted` and whose row
/// names `owner` in `owner_state`. The restart is a user-manager
/// restart, which leaves wrappers standing.
fn answering_headless_hold(
    coordinator: Option<&str>,
    harness: Option<u64>,
    mounted: bool,
    owner: u64,
    owner_state: &str,
) -> (ScriptedHost, Value, Vec<String>) {
    let fixture = Fixture::new();
    let slot_path = slotted_headless_lane(&fixture, "lead");
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(headless_restore_identity(BOOT, 777));
    manager.save(&record).unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": if harness.is_some() { "idle" } else { "starting" },
               "busy": false, "harness_pid": harness,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242,
               "running_turn": null}),
    );
    let host = ScriptedHost::new();
    host.answer_in(
        "image status",
        &fixture.root.join("project").display().to_string(),
        0,
        &format!("work/lane1 at {} (ready)\n", slot_path.display()),
        "",
    );
    // The hold and the lane loop can each check the bind.
    for _ in 0..2 {
        if mounted {
            host.answer(
                "findmnt",
                0,
                &format!("{} /dev/loop0\n", slot_path.display()),
                "",
            );
        } else {
            host.answer("findmnt", 1, "", "");
        }
    }
    script_held_slot_with_owner_state(&host, "lead", owner, owner_state);
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")), "boot_id": BOOT, "complete": true,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-0"},
            "agents": [],
        })
        .to_string(),
    )
    .unwrap();
    let registry = fixture.root.join("registry");
    let bin = fixture.root.join("bin/wrkslots");
    let config = config(&fixture, coordinator);
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config,
        &options(Some(&bin.display().to_string())),
    )
    .unwrap();
    let calls = launches.calls();
    // The fixture's directories go with it; the host's script and the
    // report are what the assertions read.
    (host, report, calls)
}

#[test]
fn a_wrapper_in_backoff_keeps_the_reboot_hold_that_protects_its_slot() {
    // #3328 review, blocker 6. A wrapper whose harness died into
    // restart backoff answers its socket fine, so asking only whether
    // something answered dropped the hold on a lane whose slot hadn't
    // even mounted, while the report claimed it was alive in there.
    // The coordinator's seat and an ordinary lane both keep it, and a
    // verified bind doesn't change the answer: there's still no
    // harness that owns anything.
    for coordinator in [None, Some("lead")] {
        let (host, report, calls) = answering_headless_hold(coordinator, None, false, 777, "dead");
        assert_eq!(report["slot_holds"][0]["action"], "held", "{report}");
        let row = if coordinator.is_some() {
            &report["coordinator"]
        } else {
            agent_row(&report, "lead")
        };
        assert_eq!(row["action"], "refused", "{coordinator:?}: {report}");
        assert_eq!(row["slot_bind"]["action"], "refused", "{report}");
        assert_eq!(row["slot_hold"]["action"], "kept", "{report}");
        assert_eq!(row["slot_hold"]["owner_pid"], 777, "{report}");
        assert_eq!(row["slot_hold"]["harness_pid"], Value::Null, "{report}");
        assert!(
            row["slot_hold"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("binds the harness it spawns next")),
            "{report}"
        );
        assert!(calls.is_empty());
        assert!(
            !host
                .commands()
                .iter()
                .any(|command| command.contains("unhold lane1")),
            "no unhold ran: {:?}",
            host.commands()
        );
    }

    // Mounted and verified, still in backoff: the lane skips as alive,
    // because its wrapper is, and the hold stands all the same.
    let (host, report, calls) = answering_headless_hold(None, None, true, 777, "dead");
    assert_eq!(report["slot_holds"][0]["action"], "held", "{report}");
    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(row["slot_bind"]["action"], "verified", "{report}");
    assert_eq!(row["slot_hold"]["action"], "kept", "{report}");
    assert!(calls.is_empty());
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("unhold lane1")),
        "no unhold ran: {:?}",
        host.commands()
    );
}

#[test]
fn a_live_harness_that_does_not_own_its_slot_keeps_the_reboot_hold() {
    // The other half of blocker 6: the harness is back and the slot
    // mounted, but the row still names somebody else, so nothing has
    // proved this lane is the one standing in there. The hold stands
    // with the remedy that makes it the owner.
    let (host, report, calls) = answering_headless_hold(None, Some(777), true, 111, "dead");
    assert_eq!(report["slot_holds"][0]["action"], "held", "{report}");
    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(row["slot_hold"]["action"], "kept", "{report}");
    assert_eq!(row["slot_hold"]["owner_pid"], 111, "{report}");
    assert_eq!(row["slot_hold"]["harness_pid"], 777, "{report}");
    assert_eq!(
        row["slot_hold"]["remedy"], "agentctl rebind-slot lead",
        "{report}"
    );
    assert!(calls.is_empty());
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("unhold lane1")),
        "no unhold ran: {:?}",
        host.commands()
    );
}

#[test]
fn a_harness_that_reused_a_dead_owners_pid_neither_skips_nor_loses_the_hold() {
    // #3328 review: restore compared pids alone, at the release and
    // again where it decides a lane needs no hold at all. A harness
    // that reuses the previous boot's owner pid before its bind
    // thread lands therefore looked like the owner while wrkslots
    // still judged the recorded generation dead, and cleanup was
    // free to retire the slot under it. The row has to judge that
    // generation live; an unjudged one proves no more than a dead one.
    for state in ["dead", "indeterminate"] {
        let (host, report, calls) = answering_headless_hold(None, Some(777), true, 777, state);
        assert_eq!(
            report["slot_holds"][0]["action"], "held",
            "{state}: the slot wasn't held: {report}"
        );
        let row = agent_row(&report, "lead");
        assert_eq!(row["action"], "skipped", "{state}: {report}");
        assert_eq!(row["slot_hold"]["action"], "kept", "{state}: {report}");
        assert_eq!(row["slot_hold"]["owner_pid"], 777, "{state}: {report}");
        assert_eq!(row["slot_hold"]["harness_pid"], 777, "{state}: {report}");
        assert!(
            row["slot_hold"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains(&format!("owner_state {state}"))),
            "{state}: {report}"
        );
        assert_eq!(
            row["slot_hold"]["remedy"], "agentctl rebind-slot lead",
            "{state}: {report}"
        );
        assert!(calls.is_empty(), "{state}");
        assert!(
            !host
                .commands()
                .iter()
                .any(|command| command.contains("unhold lane1")),
            "{state}: no unhold ran: {:?}",
            host.commands()
        );
    }
}

/// Script one manager's Eden verb restarting `slot` in `project`.
fn script_manager_eden_restart(host: &ScriptedHost, manager: &Path, project: &Path, slot: &str) {
    host.answer(
        &format!(
            "{} --project-root {} eden restart-slot-daemons --slot {slot}",
            manager.display(),
            project.display()
        ),
        0,
        &json!({"eden_daemons": [{
            "slot": slot, "checkout": "main",
            "mount": format!("/mounts/{slot}"),
            "config_dir": format!("/slots/{slot}/.eden-state"),
            "status": "restarted",
        }], "refused": 0})
        .to_string(),
        "",
    );
}

#[test]
fn restore_remounts_holds_and_transfers_a_shell_only_lane() {
    // #3328 review: restore took one registry-wide manager, so a lane
    // whose record pinned the only manager there is got no remount,
    // no reboot hold and no transfer — `slot_holds` was simply empty,
    // in exactly the window where cleanup can retire a dead lane's
    // slot. There's no variable, seam, team copy or registry manager
    // here, so only the pin can answer any of these calls.
    let fixture = Fixture::new();
    let script = fixture.root.join("shell-only/wrkslots");
    let slot_path = slotted_headless_lane_with(&fixture, "lead", "lane1", &script, true);
    fs::create_dir_all(slot_path.join(".eden-state")).unwrap();
    assert_eq!(
        fixture.manager().load("lead").unwrap().extra["headless"]["wrkslots_bin"],
        json!(script.display().to_string())
    );
    assert!(!fixture.root.join("bin/wrkslots").exists());
    let project = fixture.root.join("project");
    let host = ScriptedHost::new();
    host.answer(
        &format!("{} image status", script.display()),
        0,
        &format!("work/lane1 at {} (ready)\n", slot_path.display()),
        "",
    );
    script_manager_eden_restart(&host, &script, &project, "lane1");
    host.answer(
        "findmnt",
        0,
        &format!("{} /dev/loop0\n", slot_path.display()),
        "",
    );
    script_held_slot(&host, "lead");
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();

    // The restore project still has nobody to ask, and says so; the
    // lane's own project remounted through its pin.
    let checks = report["slot_images_by_project"].as_array().unwrap();
    assert_eq!(checks.len(), 2, "{report}");
    assert_eq!(checks[0]["action"], "skipped", "{report}");
    assert_eq!(checks[1]["action"], "ran", "{report}");
    assert_eq!(checks[1]["project"], json!(project.display().to_string()));
    assert_eq!(checks[1]["wrkslots"], json!(script.display().to_string()));
    assert_eq!(report["eden_daemons"][0]["status"], "restarted", "{report}");
    assert_eq!(report["eden_refused"], 0, "{report}");
    assert_eq!(report["slot_holds"][0]["action"], "held", "{report}");
    assert_eq!(report["slot_holds"][0]["agent"], "lead", "{report}");
    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "revived", "{report}");
    assert_eq!(row["slot_bind"]["action"], "verified", "{report}");
    assert_eq!(row["slot_owner"]["action"], "transferred", "{report}");
    assert_eq!(row["slot_owner"]["owner_pid"], 222, "{report}");
    assert_eq!(row["slot_owner"]["unheld"], true, "{report}");
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(launches.calls(), ["lead"]);

    let commands = host.commands();
    let manager_calls: Vec<&String> = commands
        .iter()
        .filter(|command| command.contains("wrkslots"))
        .collect();
    assert!(
        manager_calls
            .iter()
            .all(|command| command.starts_with(&script.display().to_string())),
        "every slot call asked the pin: {commands:?}"
    );
    let at = |needle: &str| {
        commands
            .iter()
            .position(|command| command.contains(needle))
            .unwrap_or_else(|| panic!("no {needle} in {commands:?}"))
    };
    assert!(
        at("image status") < at("restart-slot-daemons"),
        "{commands:?}"
    );
    assert!(
        at("restart-slot-daemons") < at("hold lane1 --reason"),
        "{commands:?}"
    );
    assert!(
        at("hold lane1 --reason") < at("transfer-owner lane1"),
        "{commands:?}"
    );
    assert!(
        at("transfer-owner lane1") < at("unhold lane1"),
        "{commands:?}"
    );
}

#[test]
fn restore_releases_a_shell_only_lanes_standing_hold_through_its_pin() {
    // The other exit: a wrapper its unit restarted first is back in
    // its slot with an earlier attempt's hold standing, and there's
    // no transfer coming to drop it. The release has to reach the
    // pin too, or the hold the fix above places would strand there.
    let fixture = Fixture::new();
    let script = fixture.root.join("shell-only/wrkslots");
    slotted_headless_lane_with(&fixture, "lead", "lane1", &script, true);
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.harness_identity = Some(headless_restore_identity(BOOT, 777));
    manager.save(&record).unwrap();
    fs::write(fixture.root.join("headless-slot-owner"), "777").unwrap();
    super::headless::serve_fake_wrapper(
        &manager.directory("lead").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 777,
               "session": record.headless_session().unwrap(), "wrapper_pid": 4242,
               "running_turn": null}),
    );
    let host = ScriptedHost::new();
    script_held_slot_owned_by(&host, "lead", 777);
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let reports = fixture.root.join("reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(
        reports.join(format!("{BOOT}.json")),
        json!({
            "schema": "agentctl-restore-report/v1",
            "registry_id": crate::restore::team_key(&fixture.root.join("registry")), "boot_id": BOOT, "complete": true,
            "epoch": {"boot_id": BOOT, "user_manager": "invocation:manager-0"},
            "agents": [],
        })
        .to_string(),
    )
    .unwrap();
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(None),
    )
    .unwrap();

    assert_eq!(report["restart_detected"], true, "{report}");
    assert_eq!(report["slot_holds"][0]["action"], "not-held", "{report}");
    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "skipped", "{report}");
    assert_eq!(row["slot_hold"]["action"], "unheld", "{report}");
    assert!(launches.calls().is_empty());
    let commands = host.commands();
    assert!(
        commands.iter().any(|command| command
            .starts_with(&format!("{} --project-root", script.display()))
            && command.contains("unhold lane1")),
        "the pin dropped the hold: {commands:?}"
    );
    assert!(
        !commands
            .iter()
            .any(|command| command.contains("hold lane1 --reason")),
        "no hold was placed on a live lane: {commands:?}"
    );
}

#[test]
fn a_mixed_registry_asks_each_lanes_own_manager() {
    // #3328 review, the case a per-project fix would still miss: one
    // project, two lanes, and only one of them pinned. The pinned
    // lane's remount, Eden restart, hold, bind check and transfer go
    // to its pin, while its peer takes the team manager the registry
    // resolved, in a run of its own. Each manager lists only its own
    // slot as image-backed, so evidence matched by project alone
    // would verify one lane from the other manager's answer.
    let fixture = Fixture::new();
    let script = fixture.root.join("shell-only/wrkslots");
    let team = fixture.root.join("bin/wrkslots");
    let pinned_slot = slotted_headless_lane_with(&fixture, "lead", "lane1", &script, true);
    let peer_slot = slotted_headless_lane_with(&fixture, "peer", "lane2", &team, false);
    for slot in [&pinned_slot, &peer_slot] {
        fs::create_dir_all(slot.join(".eden-state")).unwrap();
    }
    assert_eq!(
        fixture.manager().load("lead").unwrap().extra["headless"]["wrkslots_bin"],
        json!(script.display().to_string())
    );
    assert!(
        fixture.manager().load("peer").unwrap().extra["headless"]
            .get("wrkslots_bin")
            .is_none(),
        "a team manager isn't pinned"
    );
    let project = fixture.root.join("project");
    let host = ScriptedHost::new();
    host.answer_in(
        &format!("{} image status", script.display()),
        &project.display().to_string(),
        0,
        &format!("work/lane1 at {} (ready)\n", pinned_slot.display()),
        "",
    );
    host.answer_in(
        &format!("{} image status", team.display()),
        &project.display().to_string(),
        0,
        &format!("work/lane2 at {} (ready)\n", peer_slot.display()),
        "",
    );
    script_manager_eden_restart(&host, &script, &project, "lane1");
    script_manager_eden_restart(&host, &team, &project, "lane2");
    for slot in [&pinned_slot, &peer_slot] {
        host.answer(
            &format!("findmnt -n -o TARGET,SOURCE {}", slot.display()),
            0,
            &format!("{} /dev/loop0\n", slot.display()),
            "",
        );
    }
    script_held_slot(&host, "lead");
    script_held_named_slot(&host, "peer", "lane2", 111, "dead");
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some(&team.display().to_string())),
    )
    .unwrap();

    // The restore project through the registry manager, then the
    // lanes' project once per manager its lanes settled on.
    let checks = report["slot_images_by_project"].as_array().unwrap();
    assert_eq!(checks.len(), 3, "{report}");
    assert_eq!(
        checks
            .iter()
            .map(|check| check["wrkslots"].as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>(),
        [
            team.display().to_string(),
            script.display().to_string(),
            team.display().to_string()
        ],
        "{report}"
    );
    assert!(
        checks.iter().all(|check| check["action"] == "ran"),
        "{report}"
    );
    assert_eq!(checks[1]["slots"][0]["slot"], "work/lane1", "{report}");
    assert_eq!(checks[2]["slots"][0]["slot"], "work/lane2", "{report}");
    let image_calls: Vec<String> = host
        .commands_with_cwd()
        .into_iter()
        .filter(|command| command.contains("image status"))
        .collect();
    assert_eq!(
        image_calls,
        [
            format!(
                "{} image status [cwd={}]",
                team.display(),
                fixture.root.display()
            ),
            format!(
                "{} image status [cwd={}]",
                script.display(),
                project.display()
            ),
            format!(
                "{} image status [cwd={}]",
                team.display(),
                project.display()
            ),
        ]
    );
    for (name, slot, manager, slot_path) in [
        ("lead", "lane1", &script, &pinned_slot),
        ("peer", "lane2", &team, &peer_slot),
    ] {
        let hold = report["slot_holds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent"] == name)
            .unwrap_or_else(|| panic!("no hold for {name}: {report}"));
        assert_eq!(hold["action"], "held", "{report}");
        let eden = report["eden_daemons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["slot"] == slot)
            .unwrap_or_else(|| panic!("no Eden row for {slot}: {report}"));
        assert_eq!(eden["status"], "restarted", "{report}");
        let row = agent_row(&report, name);
        assert_eq!(row["action"], "revived", "{report}");
        assert_eq!(row["slot_bind"]["action"], "verified", "{report}");
        // The mounted location, not a plain-worktree verdict from the
        // other manager's check, which doesn't list this slot at all.
        assert_eq!(
            row["slot_bind"]["location"],
            json!(slot_path.display().to_string()),
            "{report}"
        );
        assert_eq!(row["slot_owner"]["action"], "transferred", "{report}");
        assert_eq!(row["slot_owner"]["unheld"], true, "{report}");
        // Every call naming this slot asked this lane's manager, and
        // the other manager was never asked about it.
        let calls: Vec<String> = host
            .commands()
            .into_iter()
            .filter(|command| command.contains("wrkslots") && command.contains(slot))
            .collect();
        assert!(!calls.is_empty(), "{slot}");
        assert!(
            calls
                .iter()
                .all(|command| command.starts_with(&manager.display().to_string())),
            "{slot} asked only {}: {calls:?}",
            manager.display()
        );
        for verb in [
            "restart-slot-daemons".to_owned(),
            format!("hold {slot} --reason"),
            format!("transfer-owner {slot}"),
            format!("unhold {slot}"),
        ] {
            assert!(
                calls.iter().any(|command| command.contains(&verb)),
                "{slot} met no {verb}: {calls:?}"
            );
        }
    }
    assert_eq!(report["eden_refused"], 0, "{report}");
    assert_eq!(report["complete"], true, "{report}");
    let mut calls = launches.calls();
    calls.sort();
    assert_eq!(calls, ["lead", "peer"]);
}

#[test]
fn a_hand_edited_pin_refuses_its_lane_instead_of_asking_the_registry_manager() {
    // A pin that isn't a manager can't fall through to the registry's,
    // which might keep a different slot under this name. The lane's
    // rows name the pin, the registry manager remounts only the
    // restore project, and nothing starts the lane.
    let fixture = Fixture::new();
    let script = fixture.root.join("shell-only/wrkslots");
    slotted_headless_lane_with(&fixture, "lead", "lane1", &script, true);
    let manager = fixture.manager();
    let mut record = manager.load("lead").unwrap();
    record.extra.get_mut("headless").unwrap()["wrkslots_bin"] = json!("relative/wrkslots");
    manager.save(&record).unwrap();
    let host = ScriptedHost::new();
    let launches = super::headless::pretend_wrapper_launch(spawned_on_this_boot());
    let registry = fixture.root.join("registry");
    let report = restore(
        &fixture.client,
        &registry,
        &host,
        &config(&fixture, None),
        &options(Some("/opt/wrkslots")),
    )
    .unwrap();

    let checks = report["slot_images_by_project"].as_array().unwrap();
    assert_eq!(checks[1]["action"], "failed", "{report}");
    assert!(
        checks[1]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("wrkslots_bin")),
        "{report}"
    );
    assert_eq!(report["slot_holds"][0]["action"], "failed", "{report}");
    assert!(
        report["slot_holds"][0]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("wrkslots_bin")),
        "{report}"
    );
    let row = agent_row(&report, "lead");
    assert_eq!(row["action"], "refused", "{report}");
    assert_eq!(row["slot_bind"]["action"], "refused", "{report}");
    assert!(launches.calls().is_empty());
    assert!(
        !host
            .commands()
            .iter()
            .any(|command| command.contains("lane1")),
        "nobody asked any manager about the slot: {:?}",
        host.commands()
    );
}

#[test]
fn the_watch_remounts_a_shell_only_lane_with_no_registry_manager() {
    // The watch cleared its manager between slot-image passes, which
    // made the cadence and a missing registry manager one `None`. A
    // pin that's the only manager there is has to be reachable on the
    // passes that do check, or an unmounted slot waits for a restore.
    let fixture = Fixture::new();
    let script = fixture.root.join("shell-only/wrkslots");
    let slot_path = slotted_headless_lane_with(&fixture, "lead", "lane1", &script, true);
    let host = ScriptedHost::new();
    host.answer(
        &format!("{} image status", script.display()),
        0,
        &format!("work/lane1 at {} (ready)\n", slot_path.display()),
        &format!("wrkslots: mounted work/lane1 at {}\n", slot_path.display()),
    );
    let findings = watch_once(
        &fixture.client,
        &fixture.root.join("registry"),
        &host,
        &RestoreConfig {
            units: Vec::new(),
            ..config(&fixture, None)
        },
        &WatchOptions {
            agent_watch_state_dir: None,
            interval: Duration::from_secs(60),
            once: true,
            check_only: false,
            wrkslots: None,
            state_dir: None,
            queue_stale: Duration::from_secs(600),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let images: Vec<&Value> = findings
        .iter()
        .filter(|row| row["check"] == "slot-images")
        .collect();
    assert_eq!(images.len(), 1, "{findings:?}");
    assert_eq!(images[0]["ok"], true, "{findings:?}");
    assert_eq!(images[0]["subject"], "wrkslots", "{findings:?}");
    assert_eq!(
        images[0]["repair"]["wrkslots"],
        json!(script.display().to_string()),
        "{findings:?}"
    );
    assert!(
        host.commands_with_cwd().iter().any(|command| command
            == &format!(
                "{} image status [cwd={}]",
                script.display(),
                fixture.root.join("project").display()
            )),
        "{:?}",
        host.commands_with_cwd()
    );
}

#[test]
fn restore_refuses_a_lane_whose_switch_handoff_is_still_owed() {
    // Restore acts on the dry revive plan, so a plan that called
    // this dead lane revivable would let a boot restore revive it
    // past its owed handoff, or mark it fresh first when its
    // conversation looked unresumable. The row names the rerun
    // that works instead, in a dry run and a real one alike.
    let fixture = Fixture::new();
    let record = dead_agent(&fixture);
    let registry = fixture.root.join("registry");
    let restarts = registry.join(".restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let journal = restarts.join(format!("{}.json", record.token));
    agent::atomic_json(
        &journal,
        &json!({
            "schema": "agentctl-restart/v1", "name": "lane",
            "token": record.token, "phase": "handoff", "session": "fresh",
            "harness_switch": {"from": "muse", "harness": "codex",
                               "profile": "codex-fast", "session": "fresh"},
        }),
    )
    .unwrap();
    let owed = fs::read(&journal).unwrap();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    for dry_run in [true, false] {
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config,
            &RestoreOptions {
                dry_run,
                ..options(None)
            },
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "refused", "dry_run={dry_run}: {report}");
        let reason = row["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("interrupted harness switch"), "{reason}");
        assert!(reason.contains("--orientation-inspected"), "{reason}");
        assert_eq!(fs::read(&journal).unwrap(), owed);
        let record = fixture.manager().load("lane").unwrap();
        assert!(
            !record.extra.contains_key("fresh_revive"),
            "a restore marked the lane fresh behind its journal"
        );
    }
}

#[test]
fn restore_refuses_to_promote_a_launch_failed_lane_whose_handoff_is_owed() {
    // A launch_failed row is the one restore judges before the
    // revive plan, so the journal fence in that plan never saw it:
    // a harness promote could prove live came back promoted, with
    // nothing in the row about the handoff it still owed. Only
    // finishing a pending revive earns an owed note instead of a
    // refusal, because it honours the teaching the journal
    // decided; promote honours nothing, so this row refuses like
    // every other one, in a dry run and a real one alike.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "lane",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some("lane-conversation".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = fixture.manager().load("lane").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("agent start: timed out waiting for agent startup".to_owned());
    fixture.manager().save(&record).unwrap();
    let registry = fixture.root.join("registry");
    let restarts = registry.join(".restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let journal = restarts.join(format!("{}.json", record.token));
    agent::atomic_json(
        &journal,
        &json!({
            "schema": "agentctl-restart/v1", "name": "lane",
            "token": record.token, "phase": "handoff", "session": "fresh",
            "harness_switch": {"from": "muse", "harness": "codex",
                               "profile": "codex-fast", "session": "fresh"},
        }),
    )
    .unwrap();
    let owed = fs::read(&journal).unwrap();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    for dry_run in [true, false] {
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config,
            &RestoreOptions {
                dry_run,
                ..options(None)
            },
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "refused", "dry_run={dry_run}: {report}");
        let reason = row["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("interrupted harness switch"), "{reason}");
        assert!(reason.contains("--orientation-inspected"), "{reason}");
        assert_eq!(fs::read(&journal).unwrap(), owed);
        let after = fixture.manager().load("lane").unwrap();
        assert_eq!(
            after.lifecycle, "launch_failed",
            "a restore promoted the lane behind its journal"
        );
        assert_eq!(after.token, record.token);
    }
}

#[test]
fn restore_refuses_a_dead_candidate_it_would_have_to_abandon() {
    // Restore acts on the dry revive plan, and that plan used to
    // answer `revive` for a dead candidate beside a switch
    // journal, with the handoff merely noted as owed. The real
    // run then abandoned the attempt before it met the fence on
    // the relaunch. Abandon-and-relaunch isn't finishing the
    // pending revive, so the row refuses in a dry run and a real
    // one alike, with both journals where they stood.
    let fixture = Fixture::new();
    let record = dead_agent(&fixture);
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .revive("lane", false, None, Duration::from_secs(30))
        .is_err());
    let registry = fixture.root.join("registry");
    let candidate = agent::read_private_json(
        &registry
            .join(".revives")
            .join(&record.token)
            .join("new/agent.json"),
    )
    .unwrap();
    let pane = candidate["pane_id"].as_str().unwrap().to_owned();
    fixture.client.dead_panes.lock().unwrap().insert(pane);
    fixture.client.started.store(false, Ordering::Relaxed);
    let restarts = registry.join(".restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let journal = restarts.join(format!("{}.json", record.token));
    agent::atomic_json(
        &journal,
        &json!({
            "schema": "agentctl-restart/v1", "name": "lane",
            "token": record.token, "phase": "exited", "session": "fresh",
            "harness_switch": {"from": "muse", "harness": "codex",
                               "profile": "codex-fast", "session": "fresh"},
        }),
    )
    .unwrap();
    let revive_journal = registry
        .join(".revives")
        .join(format!("{}.json", record.token));
    let owed = fs::read(&journal).unwrap();
    let pending = fs::read(&revive_journal).unwrap();
    let closed = fixture.client.closed.lock().unwrap().clone();
    let environments = fixture.client.environments.lock().unwrap().len();
    let host = ScriptedHost::new();
    let config = config(&fixture, None);
    for dry_run in [true, false] {
        let report = restore(
            &fixture.client,
            &registry,
            &host,
            &config,
            &RestoreOptions {
                dry_run,
                ..options(None)
            },
        )
        .unwrap();
        let row = agent_row(&report, "lane");
        assert_eq!(row["action"], "refused", "dry_run={dry_run}: {report}");
        let reason = row["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("interrupted harness switch"), "{reason}");
        assert!(
            reason.contains("abandoning the interrupted revive's candidate"),
            "{reason}"
        );
        assert_eq!(fs::read(&journal).unwrap(), owed);
        assert_eq!(fs::read(&revive_journal).unwrap(), pending);
        assert!(!registry.join(".revives/.abandoned").exists());
        assert_eq!(*fixture.client.closed.lock().unwrap(), closed);
        assert_eq!(
            fixture.client.environments.lock().unwrap().len(),
            environments
        );
    }
}
