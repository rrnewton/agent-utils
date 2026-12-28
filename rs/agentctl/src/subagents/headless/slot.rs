//! A headless lane's wrkslots slot (`#3328 headless-slot-box`).
//!
//! Only the harness child sits inside the box. The wrapper stays outside
//! it, because it owns the registry directory — the queue it's the sole
//! drainer of, the control socket, the event log, approvals — and a slot
//! box binds all of that read-only. That one seam is why the unit, the
//! console, restore, revive and turnover need no boxed command line of
//! their own: each of them relaunches `run-headless` against the same
//! record, and the record is where the slot lives, in the same five
//! fields a pane lane records.
//!
//! The harness keeps the pid the wrapper spawned, and that rests on
//! two promises wrkslots now makes rather than on agentctl hoping.
//! `shell-command` renders the whole boxed argv, real interpreter
//! included, so no forking launcher ever stands in front of it; and
//! `--require-in-place` makes `run` refuse at spawn when it can't
//! place itself in its scope, instead of falling back to a
//! `systemd-run --scope` monitor that never execs the harness. Under
//! userns and cgroup `run` then execs at every step, which is what
//! makes this safe rather than clever: the harness keeps its process
//! group too, and reads its protocol from the same stdin pipe, while
//! the box writes its own lines to stderr, where the wrapper already
//! keeps a tail. Root isolation doesn't keep the pid, so
//! [`resolve_headless_box_isolation`] refuses it by name.

use super::*;

/// A recorded slot, re-proved through the slot manager for one launch.
pub(super) struct RecordedSlot {
    /// The launch as recorded, with wrkslots filled in.
    pub(super) launch: SlotLaunch,
    /// The effective isolation, which must be the recorded one.
    pub(super) isolation: String,
    /// The wrkslots executable that answered, and that runs the box.
    pub(super) wrkslots: PathBuf,
    /// The project root the record names.
    pub(super) project: PathBuf,
    /// Where the proof landed the lane.
    pub(super) cwd: PathBuf,
    /// The slot directory the proof named.
    pub(super) slot_path: PathBuf,
}

/// The argv the slot manager rendered, checked against what was asked
/// for and where the proof landed the lane.
///
/// Agentctl doesn't rebuild or splice these words, but it does read
/// them. A manager that accepted `--require-in-place` or a
/// `--read-write` path and then dropped either one would hand back a
/// box that quietly changes the harness pid, or one a turnover can't
/// write its handoff from, and neither failure would say so. The
/// command must also stay last, behind the one separator, because the
/// wrapper appends the adapter's launch arguments after it at every
/// spawn and `run` has to hand those to the harness.
fn rendered_boxed_argv(
    slot: &RecordedSlot,
    shell: &SlotShell,
    read_write: &[PathBuf],
    command: &[String],
) -> Result<Vec<String>> {
    let same = |left: &Path, right: &Path| {
        fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf())
            == fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf())
    };
    if shell.isolation != slot.isolation
        || !same(&shell.cwd, &slot.cwd)
        || !same(&shell.slot_path, &slot.slot_path)
    {
        return Err(fail(format!(
            "the recorded slot of this lane changed between its proof and its boxed command: \
             the proof answered {} isolation working in {} (slot directory {}), and \
             shell-command now answers {} isolation working in {} (slot directory {}); \
             refusing to run the harness somewhere the record doesn't name",
            slot.isolation,
            slot.cwd.display(),
            slot.slot_path.display(),
            shell.isolation,
            shell.cwd.display(),
            shell.slot_path.display()
        )));
    }
    let argv = boxed_slot_argv(shell, &slot.launch.slot)?;
    let tail: Vec<String> = std::iter::once("--".to_owned())
        .chain(command.iter().cloned())
        .collect();
    let refused = |what: &str| {
        fail(format!(
            "wrkslots shell-command '{}' rendered an argv that {what}: {argv:?}; refusing \
             to spawn a boxed command agentctl can't account for",
            slot.launch.slot
        ))
    };
    if command.is_empty() || !argv.ends_with(&tail) {
        return Err(refused(
            "doesn't end in `--` and the harness command it was asked for",
        ));
    }
    let head = &argv[..argv.len() - tail.len()];
    if !head.iter().any(|word| word == "--require-in-place") {
        return Err(refused(
            "dropped --require-in-place, so a failed scope placement would change the \
             harness pid",
        ));
    }
    for path in read_write {
        let pair = ["--read-write".to_owned(), path.display().to_string()];
        if !head.windows(2).any(|words| words == pair) {
            return Err(refused(&format!("dropped --read-write {}", path.display())));
        }
    }
    Ok(argv)
}

/// The record key a start pins a shell-only slot manager under.
pub(super) const WRKSLOTS_BIN_KEY: &str = "wrkslots_bin";

/// The slot manager `record` pinned at start, when it pinned one.
///
/// A hand-edited or torn value refuses by name rather than falling
/// through to the configuration, because a launch that quietly asked
/// a different manager could box the lane to a slot that manager
/// happens to keep under the same name. Only an absolute UTF-8 path
/// with no NUL counts, which is the only thing start writes.
fn recorded_wrkslots(record: &AgentRecord) -> Result<Option<PathBuf>> {
    recorded_wrkslots_spec(&record.name, record.extra.get("headless"))
}

/// [`recorded_wrkslots`] on the raw wrapper spec, for restore, which
/// reads slot fields from the record file before any manager stands.
fn recorded_wrkslots_spec(name: &str, spec: Option<&Value>) -> Result<Option<PathBuf>> {
    let Some(value) = spec.and_then(|spec| spec.get(WRKSLOTS_BIN_KEY)) else {
        return Ok(None);
    };
    let Some(value) = value.as_str() else {
        return Err(fail(format!(
            "headless agent {name:?} records a {WRKSLOTS_BIN_KEY} that isn't a string ({value}); \
             refusing to guess its slot manager — fix the record or start the lane again"
        )));
    };
    let path = PathBuf::from(value);
    if !path.is_absolute() || value.contains('\0') {
        return Err(fail(format!(
            "headless agent {name:?} records {WRKSLOTS_BIN_KEY} {value:?}, which isn't an \
             absolute path without a NUL; refusing to guess its slot manager — fix the \
             record or start the lane again"
        )));
    }
    Ok(Some(path))
}

/// The slot manager one record settles on (#3328 review): a headless
/// lane takes a caller-named manager first — a nonempty
/// `AGENTCTL_WRKSLOTS_BIN` settles the question even when it resolves
/// to nothing — then the pin on its record, refusing a hand-edited
/// pin rather than asking a manager that might keep a different slot
/// under this name. Everything else takes `project`, which stays
/// uncalled while the record answers, so a bare variable isn't warned
/// about twice. Restore passes the registry-wide manager it already
/// resolved as that fallback; a record-based command resolves the
/// project itself. Either way the fallback is only a fallback, since
/// a shell-only lane's pin may be the only manager there is.
pub(crate) fn slot_manager_for_record(
    name: &str,
    headless: bool,
    spec: Option<&Value>,
    project: impl FnOnce() -> Option<PathBuf>,
) -> Result<Option<PathBuf>> {
    if headless {
        if std::env::var_os(WRKSLOTS_BIN_ENV).is_some_and(|value| !value.is_empty()) {
            return Ok(wrkslots_executable());
        }
        if let Some(pinned) = recorded_wrkslots_spec(name, spec)? {
            return Ok(Some(pinned));
        }
    }
    Ok(project())
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The shell-only slot manager a start records, when it resolved
    /// one that way (#3328 review).
    ///
    /// An explicit executable and a usable `AGENTCTL_WRKSLOTS_BIN` are
    /// the two sources nothing later can reconstruct: a timer, restore,
    /// a takeover pane and the wrapper's own unit may all run without
    /// the variable the starting shell had. A configured or team
    /// manager records nothing, since pinning one would freeze the
    /// project's own choice into every lane it started. This has to be
    /// asked before the launch fills its executable in from the
    /// configuration, or the source is already lost.
    pub(super) fn shell_only_wrkslots(&self, explicit: Option<&Path>) -> Result<Option<PathBuf>> {
        let resolved = match explicit {
            Some(executable) => explicit_wrkslots(executable)?,
            None => {
                #[cfg(test)]
                if self.revive_wrkslots_executable.is_some() {
                    // The seam stands in for configuration in a test, so
                    // a start through it pinned nothing in the shell.
                    return Ok(None);
                }
                wrkslots_executable()
            }
        };
        match resolved {
            Some(path) if path.to_str().is_none() => Err(fail(format!(
                "the slot manager {} isn't UTF-8, so the record can't carry it for a \
                 relaunch that runs without this shell; name one whose path is",
                path.display()
            ))),
            resolved => Ok(resolved),
        }
    }

    /// The wrkslots a headless launch asks: the test seam where one
    /// stands, else the manager this caller named in
    /// `AGENTCTL_WRKSLOTS_BIN`, else the pin on `record`, else the
    /// project's configured one.
    ///
    /// A nonempty variable settles the question even when it resolves
    /// to nothing, as it does for the configuration: a bare name is a
    /// caller naming a manager agentctl won't look up on `PATH`, and
    /// answering with the recorded one instead would run a manager
    /// nobody asked for. `None` then reaches `slot_shell_command`,
    /// which reads the same variable and refuses by name.
    pub(super) fn headless_wrkslots(
        &self,
        record: Option<&AgentRecord>,
    ) -> Result<Option<PathBuf>> {
        #[cfg(test)]
        if self.revive_wrkslots_executable.is_some() {
            return Ok(self.revive_wrkslots_executable.clone());
        }
        if std::env::var_os(WRKSLOTS_BIN_ENV).is_some_and(|value| !value.is_empty()) {
            return Ok(wrkslots_executable());
        }
        if let Some(record) = record {
            if let Some(pinned) = recorded_wrkslots(record)? {
                return Ok(Some(pinned));
            }
        }
        revive::configured_wrkslots(&self.registry)
    }

    /// The slot manager a record-based command asks about `record`'s
    /// slot: a stop's judgement, the live-owner plan, `rebind-slot`,
    /// and a slot recycle. Restore's slot phase settles each record
    /// through the same [`slot_manager_for_record`], with the
    /// registry-wide manager it resolved as the fallback.
    ///
    /// A headless lane answers through its recorded pin, as its
    /// launches do (#3328 review): resolving the project instead
    /// asked whatever manager the calling shell could find, which
    /// for a lane started with a shell-only `AGENTCTL_WRKSLOTS_BIN`
    /// is nobody at all. That left the remedy itself broken — a bind
    /// that failed told the operator to run `rebind-slot`, and the
    /// rebind then couldn't find the manager its own launch had
    /// pinned. A caller naming one now still settles it, while a
    /// pin a hand edited into nonsense refuses here rather than
    /// falling through to a manager that might keep a different
    /// slot under this name. There's no test seam here on purpose,
    /// since the revive seam stands in for configuration and these
    /// commands' fakes are real executables at the team folder's
    /// `bin/wrkslots`, which the unpinned path below still finds.
    pub(in crate::subagents) fn record_slot_wrkslots(
        &self,
        record: &AgentRecord,
    ) -> Result<Option<PathBuf>> {
        slot_manager_for_record(
            &record.name,
            record.is_headless(),
            record.extra.get("headless"),
            || project_wrkslots(&self.registry),
        )
    }

    /// Re-prove `record`'s slot through the slot manager, or `None` when
    /// it holds none.
    ///
    /// This runs before the wrapper exists, on every `run-headless`, so a
    /// slot that's gone, moved, unmounted or differently isolated refuses
    /// the launch by name instead of starting a harness in a bare mount
    /// point or quietly outside its box. It matters most at boot, where
    /// the headless unit has no ordering against restore and can start
    /// before any remount: asking the slot manager here is what closes
    /// that window, since a wrkslots command remounts image slots on load
    /// and `shell-command` refuses a reservation slot whose image identity
    /// fails. A recorded slot with a field missing refuses too, as revive
    /// already refuses one.
    pub(super) fn recorded_headless_slot(
        &self,
        record: &AgentRecord,
    ) -> Result<Option<RecordedSlot>> {
        let Some(slot) = record.slot.as_ref() else {
            // A coordinator box is interactive-only, and start refuses it
            // for headless; a record naming one wasn't written by a start
            // this build knows, and running it unboxed isn't an option.
            if record.extra.contains_key("project_box") {
                return Err(fail(format!(
                    "headless agent {:?} records a coordinator project box, which a headless \
                     lane doesn't support (#3328); refusing to run it unboxed",
                    record.name
                )));
            }
            return Ok(None);
        };
        let isolation = record
            .slot_isolation
            .clone()
            .ok_or_else(|| fail("recorded slot isolation is unknown"))?;
        // Judged before the slot manager is asked, so a hand-edited or
        // newer record naming root gets the reason rather than whatever
        // wrkslots says about a box agentctl won't enter.
        // A recorded isolation is a spelled one, and the record
        // carries no write_sandbox opt-in, so #3490's coercion
        // can't move a lane that already stands.
        resolve_headless_box_isolation(
            &record.harness,
            &isolation,
            Some(&isolation),
            false,
            false,
        )?;
        let project = PathBuf::from(
            record
                .slot_project
                .as_ref()
                .ok_or_else(|| fail("recorded slot project is unknown"))?,
        );
        let launch = SlotLaunch {
            slot: slot.clone(),
            isolation: Some(isolation.clone()),
            project: Some(project.clone()),
            executable: self.headless_wrkslots(Some(record))?,
            checkout_alias: record.slot_checkout_alias.clone().map(PathBuf::from),
            ..SlotLaunch::default()
        };
        let cwd = PathBuf::from(&record.cwd);
        let resolved = resolve_slot_launch(&self.registry, &launch, &cwd, &record.harness, true)?;
        // The lane lands where the record says, or not at all: a slot that
        // moved, a mount that came back elsewhere, or an isolation the
        // project changed under the record all refuse here, as revive
        // refuses them for a pane.
        let recorded_cwd = fs::canonicalize(&cwd).ok();
        if resolved.isolation != isolation
            || recorded_cwd.as_ref() != Some(&resolved.cwd)
            || record.slot_path.as_deref().is_some_and(|path| {
                fs::canonicalize(path).ok().as_ref() != Some(&resolved.slot_path)
            })
        {
            return Err(fail(format!(
                "the recorded slot of {:?} changed: the record names slot {slot:?} under \
                 {isolation} isolation working in {}, and the slot manager now answers \
                 {} isolation working in {} (slot directory {}); refusing to run the harness \
                 somewhere the record doesn't name",
                record.name,
                record.cwd,
                resolved.isolation,
                resolved.cwd.display(),
                resolved.slot_path.display()
            )));
        }
        let wrkslots = resolved
            .launch
            .executable
            .clone()
            .or_else(wrkslots_executable)
            .ok_or_else(|| {
                fail(
                    "--slot needs a wrkslots executable: AGENTCTL_WRKSLOTS_BIN, \"wrkslots\" in the project's .agentctl/profiles.json, or the team folder's bin/wrkslots (PATH is never consulted)",
                )
            })?;
        Ok(Some(RecordedSlot {
            launch: resolved.launch,
            isolation: resolved.isolation,
            wrkslots,
            project: resolved.recorded_project,
            cwd: resolved.cwd,
            slot_path: resolved.slot_path,
        }))
    }

    /// Box `command` to `slot` for one wrapper launch, creating the
    /// turnover handoffs directory the box leaves writable.
    ///
    /// The slot manager renders the whole argv in one call, with the
    /// harness command after `--` and the isolation, checkout alias
    /// and writable path this lane needs. Agentctl spawns what comes
    /// back, which carries no leading `exec` — that's a shell builtin,
    /// and the line a pane types is these same words behind it. It
    /// isn't the proof's call reused, because the proof has to run
    /// before the harness command exists: the isolation it answers
    /// for is what decides whether Muse needs its runtime form. So
    /// this call is checked against that proof, and a slot that moved
    /// in between refuses instead of launching.
    ///
    /// The handoffs directory is the one extra writable path a pane
    /// never asks for: turnover asks the agent itself to write
    /// `REGISTRY/.lineage/NAME/handoffs/N.md`, which sits outside
    /// every writable root a slot box has by default. Without it an
    /// asked turnover would time out on a file the agent couldn't
    /// write, and look exactly like a silent agent. Cgroup isolation
    /// builds no view, so it needs no extra path and gets none.
    pub(super) fn boxed_headless_command(
        &self,
        record: &AgentRecord,
        slot: &RecordedSlot,
        command: Vec<String>,
    ) -> Result<Vec<String>> {
        let read_write: Vec<PathBuf> = if slot.isolation == "cgroup" {
            Vec::new()
        } else {
            vec![crate::lineage::handoffs_directory(&self.registry, &record.name).map_err(fail)?]
        };
        let mut launch = slot.launch.clone();
        launch.isolation = Some(slot.isolation.clone());
        launch.executable = Some(slot.wrkslots.clone());
        let shell =
            slot_shell_command_request(&launch, &slot.project, &command, true, &read_write)?;
        rendered_boxed_argv(slot, &shell, &read_write, &command)
    }

    /// The harness command a namespace launch runs (#2163, #3328): Muse's
    /// runtime beside its launcher, with its own shell sandbox off, since
    /// the launcher dies setting its effective UID to root in a namespace
    /// with no inner root and the box is the sandbox.
    ///
    /// `named` is the binary as the launch named it — bare `muse` by
    /// default, or the `--claude-bin` override. A bare name resolves to
    /// its fixed install location first, because `muse.real` isn't on
    /// PATH beside the symlink that is: the masked form used to hand the
    /// wrapper a bare `muse.real` nothing could find. A missing runtime
    /// refuses by name, as a boxed pane launch refuses one, rather than
    /// falling back to a launcher that would die on every spawn.
    pub(super) fn namespace_harness_binary(&self, harness: &str, named: &str) -> Result<String> {
        if harness != "muse" {
            return Ok(named.to_owned());
        }
        let launcher = if Path::new(named).is_absolute() {
            PathBuf::from(named)
        } else if named == "muse" {
            self.client
                .harness_executable("muse")
                .map_err(|error| fail(error.to_string()))?
        } else {
            // A relative override names what it names; only the default
            // binary gets resolved for it.
            PathBuf::from(named)
        };
        let Some(runtime) = crate::harness::muse::boxed_runtime(&launcher) else {
            return Ok(named.to_owned());
        };
        if !runtime.is_file() {
            return Err(fail(format!(
                "boxed muse launch needs its runtime at {}, beside the launcher {}; \
                 the slot box replaces the harness sandbox, so no launcher fallback is safe",
                runtime.display(),
                launcher.display()
            )));
        }
        Ok(runtime.display().to_string())
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Bind one spawned harness as its slot's owner, waiting for it to
    /// actually be in the box first.
    ///
    /// At spawn the child is still `wrkslots run` itself, placing itself
    /// in the slot's scope and building the view; a transfer asked then
    /// would refuse a process that isn't in the box yet. The wait is
    /// condition-based on the child's own cgroup, with a generous
    /// backstop, because box entry under load is exactly when it takes
    /// longest (#1403). A child that never shows the slice still gets
    /// its transfer asked — wrkslots is the judge of its own box, and
    /// agentctl's reading of a cgroup path must not become a second,
    /// stricter gate — but only once the slice has had its chance, so a
    /// slow entry isn't recorded owed for arriving late.
    pub(super) fn bind_headless_slot_owner(
        &self,
        name: &str,
        token: &str,
        slot: &RecordedSlot,
        pid: u32,
        stopped: &std::sync::atomic::AtomicBool,
    ) {
        // The session this bind belongs to, read before the wait: a
        // turnover can switch it while a transfer sits behind a busy
        // registry lock, and that bind must note nothing (#3328).
        // A pending Codex lane names no thread yet, and the one its
        // first turn mints is this same bind's lane, so only a real
        // session fences the note.
        let session = self
            .load(name)
            .ok()
            .and_then(|record| record.recorded_headless_session().map(str::to_owned));
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut asked_early = false;
        let started = Instant::now();
        loop {
            if stopped.load(std::sync::atomic::Ordering::Relaxed)
                || !Path::new(&format!("/proc/{pid}")).exists()
            {
                return;
            }
            let in_box = crate::relay::slice_slot(&crate::relay::cgroup_path(pid)).as_deref()
                == Some(slot.launch.slot.as_str());
            if in_box || Instant::now() >= deadline {
                break;
            }
            if !asked_early && started.elapsed() >= Duration::from_secs(3) {
                // No slice after three seconds: ask wrkslots rather than
                // holding the bind for the whole backstop on a cgroup
                // spelling this reading doesn't recognise.
                asked_early = true;
                if self.transfer_headless_slot(name, token, session.as_deref(), slot, pid, stopped)
                {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.transfer_headless_slot(name, token, session.as_deref(), slot, pid, stopped);
    }

    /// One transfer attempt with its outcome recorded; true when the
    /// slot is bound.
    fn transfer_headless_slot(
        &self,
        name: &str,
        token: &str,
        session: Option<&str>,
        slot: &RecordedSlot,
        pid: u32,
        stopped: &std::sync::atomic::AtomicBool,
    ) -> bool {
        match crate::restore::bind_slot_owner(
            &crate::restore::SystemHost,
            &slot.wrkslots,
            &slot.project,
            &slot.launch.slot,
            name,
            u64::from(pid),
        ) {
            Ok(_) => {
                if !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    self.note_slot_owner_bind_for(name, Some(token), session, None);
                }
                true
            }
            Err(error) => {
                eprintln!(
                    "agentctl: {name}: slot {} owner bind refused for harness \
                     pid {pid}: {error}; the lane keeps running unbound - redo it with \
                     `agentctl rebind-slot {name}`",
                    slot.launch.slot
                );
                if !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    self.note_slot_owner_bind_for(
                        name,
                        Some(token),
                        session,
                        Some(&error.to_string()),
                    );
                }
                false
            }
        }
    }
}
