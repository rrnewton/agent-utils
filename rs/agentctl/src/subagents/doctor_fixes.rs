//! What `doctor` says to do about each finding (#3354
//! agentctl-cli-slice3).
//!
//! Doctor named findings well and said almost nothing about the next
//! step. Each record row now carries `fixes`, one
//! `{finding, command, note}` per finding in the same order, while
//! registry, workspace, shared-terminal and duplicate entries carry
//! `command` and `note` beside the finding they already name. The
//! mapping reads the whole row rather than one finding at a time,
//! because the repairs already work that way: `--repair-labels` only
//! acts when every finding is presentation drift, and a revive beside
//! an orphaned harness or an unfinished rename is exactly the command
//! those findings warn against.
//!
//! `command` is the exact copyable command where one honestly exists,
//! rendered through [`StopContext`] so the registry and the Herdr
//! this run probed through stay pinned and properly quoted, with
//! `--term-backend=herdr` standing right after that prefix. Backend
//! selection also reads an environment variable and the registry's
//! profiles, so without the pin a command doctor printed under Herdr
//! could resolve to tmux when somebody copies it, and a headless
//! record has no backend check of its own to refuse the mismatch.
//! The pin is doctor's alone: stop recovery's printed commands keep
//! the bytes they already had. A rename journal directory doctor
//! couldn't read withholds every command too, because an empty
//! journal list there proves nothing about a rename standing. It's
//! `null` whenever no such command exists, with the note saying why.
//! Pretending otherwise is how a cleanup hurts somebody: identity
//! mismatches and duplicate claims don't have a fixing command,
//! `anchor --replace` rebinds a pane nobody has inspected, and a tmux
//! or cloud record needs a binary, socket or endpoint this manager
//! doesn't know. A command that re-proves before it acts, like
//! `revive`, still earns its place where the row doesn't already
//! prove a hard refusal.
//!
//! The other edition carries the same mapping in the same words. The
//! only wording that differs names this edition where a printed
//! command is one that edition doesn't run, because bare `agentctl`
//! will run it and the operator still deserves to know which edition
//! would act.

use serde_json::{json, Value};

use super::StopContext;

/// Every finding a record row can carry, in either edition. The
/// mapping test derives the emitted set from the emitter sources
/// themselves and requires this list to match it exactly, with a
/// remedy for each one, so a new finding fails until somebody
/// decides what doctor says about it.
pub(super) const RECORD_FINDINGS: &[&str] = &[
    "backend-mismatch",
    "cwd-mismatch",
    "duplicate-claim",
    "harness-exited",
    "harness-kind-mismatch",
    "harness-orphaned",
    "harness-replaced",
    "headless-evidence-unreadable",
    "headless-harness-not-running",
    "headless-input-quarantined",
    "headless-session-missing",
    "headless-turn-failed",
    "herdr-name-mismatch",
    "label-mismatch",
    "native-session-ambiguous",
    "native-session-missing",
    "pane-missing",
    "record-absent",
    "record-unreadable",
    "rename-incomplete",
    "session-mismatch",
    "slot-owner-bind-owed",
    "stop-requested",
    "tab-missing",
    "tab-moved",
    "takeover-needs-handback",
    "terminal-mismatch",
    "terminal-shared-across-registries",
    "unanchored",
    "viewer-missing",
    "viewer-reexecuted",
    "viewer-stale-tail",
    "viewer-unproven",
    "workspace-mismatch",
    "workspace-missing",
    "wrapper-not-running",
    "wrapper-session-mismatch",
    "wrapper-unreachable",
];

/// Every finding an entry outside the record rows can carry:
/// registry, workspace, shared terminals, and native-session
/// duplicates. The duplicate entry gains its `finding` field with
/// this change, since it was the one entry that didn't name its own.
pub(super) const ENTRY_FINDINGS: &[&str] = &[
    "chat-skill-link",
    "label-collision",
    "native-session-duplicate",
    "rename-journal-unreadable",
    "terminal-shared-across-registries",
    "unmanaged-tab",
];

const UNKNOWN_NOTE: &str = "no command: doctor doesn't know a remedy for this finding, so it \
    doesn't guess one; inspect the record and what runs it before changing anything";
const CLOUD_NOTE: &str = "no command in this slice: a cloud record needs the cloud endpoint \
    pinned, and the manager doctor runs in doesn't know it, so a bare command could reach \
    another endpoint";
const TMUX_NOTE: &str = "no command in this slice: a tmux record needs its tmux binary and \
    socket pinned, and the manager doctor runs in doesn't know them, so a bare command could \
    reach another server";
const UNPRINTABLE_PREFIX: &str = "no exact command can be printed for this registry and \
    terminal backend, so doctor doesn't print a bare approximation; ";
const SHARED_TERMINAL_NOTE: &str = "no command: the pairing is reported rather than a fault, \
    because a chat bridge records the same pane in another registry on purpose";
const JOURNALS_UNKNOWN_NOTE: &str = "no command: doctor couldn't read the rename journals, so \
    it doesn't know whether a rename is standing or which names one holds; inspect the \
    journal before changing any record";
/// The backend pin doctor puts after the printed prefix. Bare
/// `agentctl` accepts the flag in its globals, before `adv` as well
/// as before a top-level verb.
const TERM_BACKEND_PIN: &str = "--term-backend=herdr";

/// One rename journal as the remedy mapping needs it. The binding
/// action stands here because a rerun has to spell it exactly: the
/// journal's terms are authoritative, and a different flag refuses.
pub(super) struct Journal {
    pub(super) old: String,
    pub(super) new: String,
    pub(super) adapter: String,
    pub(super) bindings_action: Option<String>,
}

/// One record row as the remedy mapping reads it. Only facts the row
/// and this run proved stand here, so the mapping can't invent a
/// qualification doctor didn't establish.
pub(super) struct Row<'a> {
    pub(super) name: &'a str,
    pub(super) adapter: Option<&'a str>,
    pub(super) harness: Option<&'a str>,
    pub(super) lifecycle: Option<&'a str>,
    pub(super) paused: bool,
    pub(super) owned_native: bool,
    pub(super) findings: &'a [&'a str],
    pub(super) repaired: Option<bool>,
    pub(super) repair_labels: bool,
    pub(super) repair_native_sessions: bool,
}

impl Row<'_> {
    fn has(&self, finding: &str) -> bool {
        self.findings.contains(&finding)
    }
}

fn no_command(note: &str) -> (Option<Vec<String>>, String) {
    (None, note.to_owned())
}

fn command(argv: Vec<String>, note: &str) -> (Option<Vec<String>>, String) {
    (Some(argv), note.to_owned())
}

fn words(argv: &[&str]) -> Vec<String> {
    argv.iter().map(|word| (*word).to_owned()).collect()
}

fn label_remedy(row: &Row<'_>, journals: Option<&[Journal]>) -> (Option<Vec<String>>, String) {
    // A run that couldn't read the journals didn't try this repair
    // at all, so it mustn't claim the repair failed either.
    let Some(journals) = journals else {
        return no_command(JOURNALS_UNKNOWN_NOTE);
    };
    // Doctor's own all-findings rule, read back exactly: every
    // finding is presentation drift, the record is owned native, and
    // no rename journal stands anywhere in the registry.
    let qualifies = !row.findings.is_empty()
        && row
            .findings
            .iter()
            .all(|finding| matches!(*finding, "label-mismatch" | "herdr-name-mismatch"))
        && row.owned_native
        && journals.is_empty();
    if row.repaired == Some(true) {
        return no_command("this run already repaired the row, so there's no command left to run");
    }
    if !qualifies {
        return no_command(
            "no command: doctor --repair-labels only repairs an owned native record whose \
             every finding is a label or Herdr-name mismatch, with no rename journal \
             standing, and this row doesn't qualify",
        );
    }
    if row.repair_labels {
        return no_command(
            "this run already ran doctor --repair-labels and couldn't repair the row; \
             inspect the pane and its anchors before changing the label or name by hand",
        );
    }
    command(
        words(&["doctor", "--repair-labels"]),
        "restores the tab label and Herdr agent name; the repair re-checks every other \
         anchor first and changes nothing when one doesn't hold",
    )
}

fn native_session_remedy(
    row: &Row<'_>,
    journals: Option<&[Journal]>,
) -> (Option<Vec<String>>, String) {
    let Some(journals) = journals else {
        return no_command(JOURNALS_UNKNOWN_NOTE);
    };
    let qualifies = !row.findings.is_empty()
        && row.findings.iter().all(|finding| {
            matches!(
                *finding,
                "native-session-missing" | "native-session-ambiguous"
            )
        })
        && journals.is_empty();
    if row.repaired == Some(true) {
        return no_command("this run already repaired the row, so there's no command left to run");
    }
    if !qualifies {
        return no_command(
            "no command: doctor --repair-native-sessions only records a session when every \
             finding is a missing or ambiguous native session, with no rename journal \
             standing, and this row doesn't qualify",
        );
    }
    if row.repair_native_sessions {
        return no_command(
            "this run already ran doctor --repair-native-sessions and recorded no session; \
             an ambiguous store is never guessed between, so the session has to be named \
             by hand if it's known",
        );
    }
    command(
        words(&["doctor", "--repair-native-sessions"]),
        "records the native session the pinned process holds; an ambiguous store is never \
         guessed between, so several held sessions record nothing",
    )
}

fn anchor_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    // Doctor probes interactive records whatever their lifecycle,
    // and anchor has no lifecycle guard of its own, so a stopped or
    // launch-failed record whose pane still holds a matching harness
    // would otherwise earn a pin that makes it look revivable.
    if row.lifecycle != Some("running") {
        return no_command(
            "no command: anchor only pins a running record, and this record isn't running",
        );
    }
    // Anchor re-checks the pane itself, but a row whose pane already
    // disagrees with the record, or holds no recorded harness, can't
    // earn that trust from doctor alone. A Herdr-name mismatch belongs
    // here too, since that check refuses a name that no longer owns its
    // recorded pane, and the escape for a misdetected pane needs the
    // pinned harness an unanchored record hasn't got. A drifted tab
    // label alone doesn't block it, because the check doesn't judge
    // the label.
    if [
        "workspace-mismatch",
        "cwd-mismatch",
        "terminal-mismatch",
        "session-mismatch",
        "herdr-name-mismatch",
        "harness-exited",
        "harness-kind-mismatch",
        "harness-orphaned",
        "duplicate-claim",
        "rename-incomplete",
    ]
    .iter()
    .any(|finding| row.has(finding))
    {
        return no_command(
            "no command yet: anchor re-checks the pane and pins its foreground harness, and \
             another finding on this row means that check can't be trusted yet; resolve the \
             other findings first",
        );
    }
    command(
        words(&["adv", "session", "anchor", row.name]),
        "pins the terminal and foreground harness process after checking the pane runs the \
         intended agent; it doesn't replace anchors, because doctor hasn't inspected the \
         pane for that",
    )
}

fn revive_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    if row.lifecycle != Some("running") {
        return no_command(
            "no command: revive only relaunches a running record, and this record isn't running",
        );
    }
    // A cloud record isn't here, however much a pinned endpoint
    // sounds like the missing piece: revive refuses anything that
    // isn't a local interactive herdr or tmux record, so the cloud
    // note would promise a command no global could make real.
    if !matches!(
        row.adapter,
        Some("herdr" | "herdr-pane" | "herdr-relay" | "herdr-foreign" | "tmux" | "tmux-foreign")
    ) {
        return no_command(
            "no command: revive requires a local interactive record, and this record isn't one",
        );
    }
    if !matches!(
        row.harness,
        Some("claude" | "codex" | "muse" | "agy" | "pi")
    ) {
        return no_command(
            "no command: revive requires a Claude, Codex, Muse, agy or Pi harness, and \
             doctor can't prove a relaunch for this one",
        );
    }
    if row.has("rename-incomplete") {
        return no_command(
            "no command yet: finish the incomplete rename first, because revive refuses a \
             record whose name is still moving",
        );
    }
    if row.has("harness-orphaned") {
        return no_command(
            "no command yet: stop the orphaned process group named in orphaned_harness \
             first, because revive must not run while it lives",
        );
    }
    if row.has("duplicate-claim") {
        return no_command(
            "no command yet: two records claim the same pane or terminal, and doctor can't \
             tell which claim is the real one, so it doesn't relaunch either",
        );
    }
    command(
        words(&["revive", row.name]),
        "revive re-proves the harness dead before it relaunches anything, and refuses a \
         live or unverifiable harness; it carries the queued prompts into the new generation",
    )
}

fn wrapper_revive_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    if row.lifecycle != Some("running") {
        return no_command(
            "no command: revive only relaunches a running record, and this record isn't running",
        );
    }
    if row.has("stop-requested") {
        return no_command(
            "no command: a stop was recorded for this lane, so bringing it back is the \
             operator's decision rather than doctor's",
        );
    }
    if row.has("headless-session-missing") {
        return no_command(
            "no command: revive needs the recorded headless session, and this record \
             doesn't name a usable one",
        );
    }
    if row.has("rename-incomplete") {
        return no_command(
            "no command yet: finish the incomplete rename first, because revive refuses a \
             record whose name is still moving",
        );
    }
    if row.has("duplicate-claim") {
        return no_command(
            "no command yet: two records claim the same pane or terminal, and doctor can't \
             tell which claim is the real one, so it doesn't relaunch either",
        );
    }
    command(
        words(&["revive", row.name]),
        "revive re-proves the wrapper dead and relaunches it in place, slot included; it \
         refuses a wrapper that answers or a lane it can't verify",
    )
}

fn viewer_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    if row.lifecycle != Some("running") {
        return no_command(
            "no command: repair recreates a headless viewer only for a running record, and \
             this record isn't running",
        );
    }
    if row.paused {
        return no_command(
            "no command: the lane is paused for human input, and repair refuses a paused \
             viewer; resume it before asking for a console back",
        );
    }
    if row.has("stop-requested") {
        return no_command(
            "no command: a stop was recorded for this lane, so recreating its console is \
             the operator's decision rather than doctor's",
        );
    }
    if row.has("rename-incomplete") {
        return no_command(
            "no command yet: finish the incomplete rename first, because repair refuses a \
             record whose name is still moving",
        );
    }
    command(
        words(&["adv", "recovery", "repair", row.name]),
        "re-proves the recorded viewer and recreates the console only when the viewer is \
         proven dead or a stale tail; an unproven viewer is left alone",
    )
}

fn handback_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    if row.lifecycle != Some("running") {
        return no_command(
            "no command: handback relaunches a running lane's wrapper, and this record \
             isn't running",
        );
    }
    if row.has("stop-requested") {
        // Handback clears the recorded stop before it relaunches,
        // so printing it here would quietly undo an operator's
        // decision, exactly as a wrapper revive would.
        return no_command(
            "no command: a stop was recorded for this lane, so bringing it back is the \
             operator's decision rather than doctor's",
        );
    }
    if row.has("headless-session-missing") {
        return no_command(
            "no command: handback needs the recorded headless session, and this record \
             doesn't name a usable one",
        );
    }
    if row.has("rename-incomplete") {
        return no_command(
            "no command yet: finish the incomplete rename first, because handback refuses a \
             record whose name is still moving",
        );
    }
    command(
        words(&["adv", "recovery", "handback", row.name]),
        "ends any session writers still holding the session (SIGTERM first, then SIGKILL) \
         and relaunches the wrapper only once no writer is left; it refuses while a \
         wrapper answers",
    )
}

fn rebind_slot_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    // The worse half of a standing rename, because rebind-slot reads
    // the record without consulting the journals at all. The other
    // commands would refuse on arrival; this one would bind the slot
    // to whatever name the rename had reached, which may be the old
    // name, the new one, or a name the slot manager doesn't hold.
    if row.has("rename-incomplete") {
        return no_command(
            "no command yet: finish the incomplete rename first, because rebind-slot \
             doesn't refuse a standing rename on its own and could bind the slot to a name \
             that's still moving",
        );
    }
    command(
        words(&["adv", "session", "rebind-slot", row.name]),
        "redoes the slot-owner bind from outside the box; a bind that lands clears the \
         owed bind",
    )
}

fn failed_list_remedy(row: &Row<'_>) -> (Option<Vec<String>>, String) {
    if row.has("rename-incomplete") {
        return no_command(
            "no command yet: finish the incomplete rename first, because the failed listing \
             refuses a record whose name is still moving",
        );
    }
    command(
        words(&["adv", "delivery", "failed", "list", row.name]),
        "inspect the quarantined input; acknowledging it is the operator's decision, \
         so doctor doesn't print the acknowledgement",
    )
}

fn rename_remedy(row: &Row<'_>, journals: Option<&[Journal]>) -> (Option<Vec<String>>, String) {
    let Some(journals) = journals else {
        return no_command(JOURNALS_UNKNOWN_NOTE);
    };
    let naming = journals
        .iter()
        .filter(|journal| journal.old == row.name || journal.new == row.name)
        .collect::<Vec<_>>();
    let [journal] = naming.as_slice() else {
        return if naming.is_empty() {
            no_command(
                "no command: doctor found no rename journal naming this record, so it \
                 doesn't know which rename to finish",
            )
        } else {
            no_command(
                "no command: more than one rename journal names this record or its \
                 destination, so doctor doesn't guess which rename to finish",
            )
        };
    };
    if journals.iter().any(|other| {
        !std::ptr::eq(other, *journal)
            && [other.old.as_str(), other.new.as_str()]
                .iter()
                .any(|name| *name == journal.old || *name == journal.new)
    }) {
        return no_command(
            "no command: more than one rename journal names this record or its \
             destination, so doctor doesn't guess which rename to finish",
        );
    }
    let mut argv = vec![
        "rename".to_owned(),
        journal.old.clone(),
        journal.new.clone(),
    ];
    let note = match journal.bindings_action.as_deref() {
        Some("move") => {
            argv.push("--move-bindings".to_owned());
            "reruns exactly the rename the journal recorded, its chat-binding action \
             included, because the journal's terms are authoritative on a rerun and a \
             different flag refuses"
        }
        Some("end") => {
            argv.push("--end-bindings".to_owned());
            "reruns exactly the rename the journal recorded, its chat-binding action \
             included, because the journal's terms are authoritative on a rerun and a \
             different flag refuses"
        }
        _ => {
            "reruns exactly the rename the journal recorded, with no binding flag added, \
             because the journal's terms are authoritative on a rerun and a different flag \
             refuses"
        }
    };
    command(argv, note)
}

/// One finding's remedy before the printed prefix and the tmux and
/// cloud limits apply: the argv after the globals, or `None`, beside
/// the note doctor prints either way. An unknown finding answers
/// `None` rather than panicking, because a registry a newer build
/// wrote shouldn't take doctor down with it.
fn remedy(
    row: &Row<'_>,
    journals: Option<&[Journal]>,
    finding: &str,
) -> (Option<Vec<String>>, String) {
    if !RECORD_FINDINGS.contains(&finding) {
        return no_command(UNKNOWN_NOTE);
    }
    match finding {
        "label-mismatch" | "herdr-name-mismatch" => label_remedy(row, journals),
        "native-session-missing" | "native-session-ambiguous" => {
            native_session_remedy(row, journals)
        }
        "slot-owner-bind-owed" => rebind_slot_remedy(row),
        "unanchored" => anchor_remedy(row),
        "viewer-missing" | "viewer-stale-tail" => viewer_remedy(row),
        "takeover-needs-handback" => handback_remedy(row),
        "headless-input-quarantined" => failed_list_remedy(row),
        "pane-missing" | "tab-missing" | "workspace-missing" | "harness-exited" => {
            revive_remedy(row)
        }
        "wrapper-not-running" => wrapper_revive_remedy(row),
        "rename-incomplete" => rename_remedy(row, journals),
        "record-absent" => no_command(
            "no command: the directory holds no record to act on, and only the operator can \
             decide whether its queue is still wanted; inspect it before removing anything \
             by hand",
        ),
        "record-unreadable" => no_command(
            "no command: agentctl can't read the record, so no command can prove which \
             agent it would act on; inspect the record and restore it from a known-good \
             copy if one exists",
        ),
        "backend-mismatch" => no_command(
            "no command: this census can't see the other terminal backend's panes, and \
             doctor doesn't know that backend's binary or socket to pin; rerun doctor with \
             that backend selected",
        ),
        "workspace-mismatch" => no_command(
            "no command: the pane stands in another workspace than the record names, and \
             doctor hasn't proved which side moved; inspect the pane before rebinding \
             anything",
        ),
        "cwd-mismatch" => no_command(
            "no command: the pane's working directory differs from the record's, and \
             doctor hasn't proved which side moved; inspect the pane before rebinding \
             anything",
        ),
        "terminal-mismatch" => no_command(
            "no command: the pane holds another terminal than the record pins, so the pane \
             may hold another program; inspect it before rebinding anything",
        ),
        "tab-moved" => no_command(
            "no command: the pane stands in another tab than the record names, and tab \
             gardening and a hand move look alike here; inspect the tab before changing \
             the record",
        ),
        "session-mismatch" => no_command(
            "no command: the pane reports another native session than the record holds, so \
             no command can prove which conversation it would act on",
        ),
        "harness-kind-mismatch" => no_command(
            "no command: another harness kind runs in the pane than the record names, so \
             the pane may hold another program; inspect it before rebinding anything",
        ),
        "harness-replaced" => no_command(
            "no command: the pinned harness process isn't the one running, and anchor \
             --replace would rebind a pane that may hold another program; doctor hasn't \
             inspected it",
        ),
        "harness-orphaned" => no_command(
            "no command: stop the orphaned processes named in orphaned_harness first, as \
             its remedy says; kill-pid needs a command line and start time this row doesn't \
             carry, and revive must not run while the group lives",
        ),
        "duplicate-claim" => no_command(
            "no command: two records claim the same pane or terminal, and doctor can't \
             tell which claim is the real one",
        ),
        "terminal-shared-across-registries" => no_command(SHARED_TERMINAL_NOTE),
        "viewer-reexecuted" => no_command(
            "no command: a re-executed viewer is reported rather than a fault, and stop \
             still closes its pane",
        ),
        "headless-session-missing" => no_command(
            "no command: the record names no usable headless session, so no command can \
             prove which conversation it would resume",
        ),
        "viewer-unproven" => no_command(
            "no command: no census proved the recorded viewer dead, and an unproven viewer \
             is never recreated or closed",
        ),
        "wrapper-unreachable" => no_command(
            "no command: the wrapper didn't answer cleanly, so doctor can't tell a dead \
             wrapper from a live one it can't verify; inspect the wrapper evidence first",
        ),
        "stop-requested" => no_command(
            "no command: a stop was recorded for this lane, so stopping it or bringing it \
             back is the operator's decision",
        ),
        "headless-turn-failed" => no_command(
            "no command for the failure itself: read the headless evidence and send new \
             work only when the failure is understood",
        ),
        "headless-evidence-unreadable" => no_command(
            "no command: part of the queue or event log can't be read, and acting on a \
             partial queue could lose or replay work; inspect evidence_errors first",
        ),
        "wrapper-session-mismatch" => no_command(
            "no command: the wrapper answers for another session than the record names, so \
             no command can prove which conversation it would act on",
        ),
        "headless-harness-not-running" => no_command(
            "no command: the wrapper answers and owns its harness's relaunch, so revive \
             would refuse it as alive; inspect the wrapper evidence if it stays this way",
        ),
        _ => no_command(UNKNOWN_NOTE),
    }
}

/// One record row's `fixes`: a `{finding, command, note}` entry per
/// finding, in the findings' own order, and `[]` for a clean row.
///
/// `journals` is `None` when doctor couldn't read the rename
/// journal directory at all. That isn't an empty list, however
/// alike the two look in the report, so every command is withheld:
/// the repairs claim no journal is standing, and commands like
/// `rebind-slot` wouldn't refuse a standing rename on their own.
pub(super) fn record_fixes(
    row: &Row<'_>,
    journals: Option<&[Journal]>,
    context: Option<&StopContext>,
) -> Vec<Value> {
    row.findings
        .iter()
        .map(|finding| {
            let (argv, note) = remedy(row, journals, finding);
            let (command, note) = match argv {
                None => (None, note),
                Some(_) if journals.is_none() => (None, JOURNALS_UNKNOWN_NOTE.to_owned()),
                // The manager doesn't know a tmux binary, a tmux
                // socket or a cloud endpoint, and plumbing those
                // globals through is its own change. A finding that
                // already had no command keeps its own reason above.
                Some(_) if row.adapter == Some("agentcloud") => (None, CLOUD_NOTE.to_owned()),
                Some(_) if matches!(row.adapter, Some("tmux" | "tmux-foreign")) => {
                    (None, TMUX_NOTE.to_owned())
                }
                Some(argv) => {
                    // Doctor's own pin, after the registry and Herdr
                    // prefix and before the verb. The shared renderer
                    // doesn't add it, because stop recovery's printed
                    // bytes aren't this change's to move.
                    let mut pinned = vec![TERM_BACKEND_PIN.to_owned()];
                    pinned.extend(argv);
                    match context.and_then(|context| context.exact_argv(&pinned)) {
                        Some(command) => (Some(command), note),
                        None => (None, format!("{UNPRINTABLE_PREFIX}{note}")),
                    }
                }
            };
            json!({
                "finding": finding,
                "command": command,
                "note": note,
            })
        })
        .collect()
}

/// The `command` and `note` one registry, workspace,
/// shared-terminal or duplicate entry carries. None of these has an
/// exact command: each one either names a state only the operator
/// can decide, or reports something that isn't a fault at all.
pub(super) fn entry_fix(finding: &str) -> (Option<String>, String) {
    if !ENTRY_FINDINGS.contains(&finding) {
        return (None, UNKNOWN_NOTE.to_owned());
    }
    let note = match finding {
        "rename-journal-unreadable" => {
            "no command: doctor can't read the rename journal, so it doesn't know which \
             rename or names to finish; inspect the journal before changing any record"
        }
        "chat-skill-link" => {
            "no command: no agentctl command links the chat skill into a team; follow the \
             entry's remedy, then rerun doctor"
        }
        "label-collision" => {
            "no command: a tab carries a registered agent's name where that agent doesn't \
             stand, and doctor can't tell a hand-made tab from a drifted one"
        }
        "unmanaged-tab" => {
            "no command: an unmanaged tab is reported rather than a fault, because a \
             person may have made it on purpose"
        }
        "native-session-duplicate" => {
            "no command: one native session stands under more than one name, and doctor \
             can't tell which binding is the real conversation"
        }
        "terminal-shared-across-registries" => SHARED_TERMINAL_NOTE,
        _ => UNKNOWN_NOTE,
    };
    (None, note.to_owned())
}

/// [`entry_fix`] stamped onto one finding entry, which keeps every
/// field it already carried.
pub(super) fn stamp_entry(entry: &mut Value) {
    let finding = entry["finding"].as_str().unwrap_or_default().to_owned();
    let (command, note) = entry_fix(&finding);
    entry["command"] = json!(command);
    entry["note"] = json!(note);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    fn row<'a>(findings: &'a [&'a str]) -> Row<'a> {
        Row {
            name: "worker",
            adapter: Some("herdr"),
            harness: Some("claude"),
            lifecycle: Some("running"),
            paused: false,
            owned_native: true,
            findings,
            repaired: None,
            repair_labels: false,
            repair_native_sessions: false,
        }
    }

    fn journal(old: &str, new: &str, bindings_action: Option<&str>) -> Journal {
        Journal {
            old: old.to_owned(),
            new: new.to_owned(),
            adapter: "herdr".to_owned(),
            bindings_action: bindings_action.map(str::to_owned),
        }
    }

    /// One emitter function's body, by its signature. The brace scan
    /// skips strings, character literals and comments, because a
    /// detail sentence or a format placeholder isn't structure.
    fn emitter_body<'a>(source: &'a str, signature: &str) -> &'a str {
        assert_eq!(
            source.matches(signature).count(),
            1,
            "the emitter {signature} moved or multiplied; teach this scanner where it went"
        );
        let start = source.find(signature).unwrap();
        let open = start + source[start..].find('{').unwrap();
        let bytes = source.as_bytes();
        let mut depth = 0_usize;
        let mut at = open;
        while at < bytes.len() {
            // Bytes throughout: a comment can hold any text, and
            // slicing the source inside a character would panic.
            if bytes[at..].starts_with(b"//") {
                at = bytes[at..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(bytes.len(), |line| at + line);
                continue;
            }
            if bytes[at..].starts_with(b"/*") {
                let mut comments = 1_usize;
                at += 2;
                while comments > 0 {
                    if bytes[at..].starts_with(b"/*") {
                        comments += 1;
                        at += 2;
                    } else if bytes[at..].starts_with(b"*/") {
                        comments -= 1;
                        at += 2;
                    } else {
                        at += 1;
                    }
                }
                continue;
            }
            match bytes[at] {
                b'"' => {
                    at += 1;
                    while bytes[at] != b'"' {
                        at += if bytes[at] == b'\\' { 2 } else { 1 };
                    }
                }
                b'\'' => {
                    // A lifetime isn't a character literal, and only
                    // the literal can hold a brace.
                    let mut chars = source[at + 1..].chars();
                    let literal = match chars.next() {
                        Some('\\') => true,
                        Some(_) => chars.next() == Some('\''),
                        None => false,
                    };
                    if literal {
                        at += 1;
                        while bytes[at] != b'\'' {
                            at += if bytes[at] == b'\\' { 2 } else { 1 };
                        }
                    }
                }
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &source[open..=at];
                    }
                }
                _ => {}
            }
            at += 1;
        }
        panic!("the emitter {signature} has no closing brace");
    }

    /// Every place `needle` stands in `source`. A bare needle has to
    /// start a name, so `findings.push(` doesn't also match the tail
    /// of `registry_findings.push(`.
    fn occurrences(source: &str, needle: &str, bare: bool) -> Vec<usize> {
        let mut found = Vec::new();
        let mut at = 0;
        while let Some(next) = source[at..].find(needle) {
            let next = at + next;
            let before = next.checked_sub(1).map(|index| source.as_bytes()[index]);
            if !bare || !before.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                found.push(next);
            }
            at = next + needle.len();
        }
        found
    }

    /// The plain string literal each `marker` opens, where the marker
    /// already carries the opening quote. A finding's name never
    /// needs an escape, so one here is a form to teach the scanner
    /// rather than guess at.
    fn literals_after(source: &str, marker: &str, bare: bool) -> Vec<String> {
        occurrences(source, marker, bare)
            .into_iter()
            .map(|at| {
                let start = at + marker.len();
                let end = start + source[start..].find('"').unwrap();
                let literal = &source[start..end];
                assert!(
                    !literal.is_empty() && !literal.contains('\\'),
                    "{marker} opens {literal:?}, which this scanner can't read as a finding"
                );
                literal.to_owned()
            })
            .collect()
    }

    /// The record and entry findings this edition's doctor actually
    /// emits, read out of the emitter sources. Nothing here knows
    /// the lists above, which is the point: the first version of
    /// this test compared those lists with copies of themselves, so
    /// a new finding pushed in an emitter failed nothing.
    ///
    /// The scan is scoped to the functions that build doctor's
    /// report, and it fails closed on a form it doesn't know. A
    /// push of a variable, a `vec!` of anything but a literal or
    /// `missing_target`, a `"finding":` that's neither a literal
    /// nor the workspace match's own `finding`, a findings helper
    /// doctor didn't call before, or a push or finding key anywhere
    /// else in these files all stop the test until somebody teaches
    /// it the new shape and decides the remedy.
    fn emitted_findings() -> (BTreeSet<String>, BTreeSet<String>) {
        let subagents = include_str!("../subagents.rs");
        let headless_source = include_str!("headless.rs");
        let chat_source = include_str!("chat_skill_links.rs");
        let doctor = emitter_body(subagents, "pub fn doctor_repairing(");
        let findings_fn = emitter_body(subagents, "fn doctor_findings(");
        let shared = emitter_body(subagents, "fn shared_terminal_findings(");
        let duplicates = emitter_body(subagents, "fn native_session_duplicates(");
        let missing = emitter_body(subagents, "fn missing_target(");
        let headless = emitter_body(headless_source, "fn headless_doctor_findings(");
        let chat = emitter_body(chat_source, "pub(super) fn findings(");

        // Doctor may only gather findings from helpers this scan
        // knows, so a new emitter can't arrive by being called.
        let calls = occurrences(doctor, "findings(", false)
            .into_iter()
            .map(|at| {
                let start = doctor[..at]
                    .rfind(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == ':'))
                    .map_or(0, |index| {
                        index + doctor[index..].chars().next().unwrap().len_utf8()
                    });
                format!("{}findings", &doctor[start..at])
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            calls,
            [
                "chat_skill_links::findings",
                "doctor_findings",
                "headless_doctor_findings",
                "shared_terminal_findings",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
            "doctor calls a findings helper this scanner doesn't read"
        );

        let mut record = BTreeSet::new();
        let mut scoped_pushes = 0;
        for body in [doctor, findings_fn, headless] {
            let pushes = occurrences(body, "findings.push(", true);
            scoped_pushes += pushes.len();
            for at in pushes {
                assert!(
                    body[at..].starts_with("findings.push(\""),
                    "a finding is pushed in a form this scanner can't read: {}",
                    body[at..].chars().take(60).collect::<String>()
                );
            }
            record.extend(literals_after(body, "findings.push(\"", true));
            for at in occurrences(body, "vec![", false) {
                assert!(
                    body[at..].starts_with("vec![\"")
                        || body[at..].starts_with("vec![missing_target("),
                    "a findings vec takes a form this scanner can't read: {}",
                    body[at..].chars().take(60).collect::<String>()
                );
            }
            record.extend(literals_after(body, "vec![\"", false));
            for verb in ["findings.extend(", "findings.insert(", "findings.append("] {
                assert!(
                    occurrences(body, verb, true).is_empty(),
                    "{verb} is an emission form this scanner doesn't read"
                );
            }
        }
        // The one indirect record source: the error codes doctor
        // turns into a missing pane, tab or workspace.
        record.extend(literals_after(missing, "Some(\"", false));
        // The unreadable-record match names its finding in a tuple,
        // directly and through an if/else. Its detail sentences are
        // the only other literals there, and a finding's name is
        // the identifier-shaped one.
        let region_start = doctor.find("let unreadable = match").unwrap();
        let region_end = region_start
            + doctor[region_start..]
                .find("if let Some((finding, detail))")
                .unwrap();
        let region = &doctor[region_start..region_end];
        let bytes = region.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at..].starts_with(b"//") {
                at = bytes[at..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(bytes.len(), |line| at + line);
                continue;
            }
            if bytes[at] != b'"' {
                at += 1;
                continue;
            }
            let start = at + 1;
            let mut end = start;
            while bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let literal = &region[start..end];
            if !literal.is_empty()
                && literal
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            {
                record.insert(literal.to_owned());
            }
            at = end + 1;
        }

        let mut entry = BTreeSet::new();
        let mut scoped_keys = 0;
        for body in [doctor, shared, duplicates, chat] {
            let keys = occurrences(body, "\"finding\":", false);
            scoped_keys += keys.len();
            for at in keys {
                assert!(
                    body[at..].starts_with("\"finding\": \"")
                        || body[at..].starts_with("\"finding\": finding,"),
                    "an entry names its finding in a form this scanner can't read: {}",
                    body[at..].chars().take(60).collect::<String>()
                );
            }
            entry.extend(literals_after(body, "\"finding\": \"", false));
        }
        // The workspace entry's `finding` variable comes from this
        // match alone, and the entry lists only ever grow by a
        // document built on the spot or the chat-skill helper above.
        let match_start = doctor.find("let finding = match owner").unwrap();
        let match_end = match_start
            + doctor[match_start..]
                .find("if let Some(finding) = finding")
                .unwrap();
        entry.extend(literals_after(
            &doctor[match_start..match_end],
            "Some(\"",
            false,
        ));
        for (body, list) in [
            (doctor, "registry_findings"),
            (doctor, "workspace_findings"),
            (shared, "found"),
            (duplicates, "duplicates"),
            (chat, "rows"),
        ] {
            let push = format!("{list}.push(");
            for at in occurrences(body, &push, true) {
                assert!(
                    body[at..].starts_with(format!("{push}json!({{").as_str()),
                    "{list} grows by an entry this scanner can't read: {}",
                    body[at..].chars().take(60).collect::<String>()
                );
            }
        }
        for at in occurrences(doctor, "registry_findings.extend(", true) {
            assert!(
                doctor[at..].starts_with("registry_findings.extend(chat_skill_links::findings("),
                "the registry entries grow from a helper this scanner doesn't read"
            );
        }
        assert!(
            occurrences(doctor, "workspace_findings.extend(", true).is_empty(),
            "the workspace entries grow from a helper this scanner doesn't read"
        );

        // Nothing outside the scoped functions emits either shape,
        // apart from the peer-claims row, whose missing target is
        // the same `missing_target` read above and isn't doctor's.
        let sources = [subagents, headless_source, chat_source];
        assert_eq!(
            sources
                .iter()
                .map(|source| occurrences(source, "findings.push(", true).len())
                .sum::<usize>(),
            scoped_pushes,
            "a finding is pushed outside doctor's emitters"
        );
        assert_eq!(subagents.matches("\"finding\": missing,").count(), 1);
        assert_eq!(
            sources
                .iter()
                .map(|source| source.matches("\"finding\":").count())
                .sum::<usize>(),
            scoped_keys + 1,
            "an entry names a finding outside doctor's emitters"
        );
        (record, entry)
    }

    #[test]
    fn every_finding_either_edition_emits_has_a_remedy() {
        // The emitted sets come from the emitters, and the lists
        // have to match them in name order. This edition emits every
        // finding on both lists; the Python test derives its own
        // smaller sets the same way and holds its lists to these,
        // so a finding added on either side fails until somebody
        // decides what doctor says about it in both editions.
        let (record, entry) = emitted_findings();
        assert_eq!(
            record.into_iter().collect::<Vec<_>>(),
            RECORD_FINDINGS,
            "doctor emits a record finding the mapping doesn't know, or the reverse"
        );
        assert_eq!(
            entry.into_iter().collect::<Vec<_>>(),
            ENTRY_FINDINGS,
            "doctor emits an entry finding the mapping doesn't know, or the reverse"
        );
        for finding in RECORD_FINDINGS {
            let findings = [*finding];
            let (_, note) = remedy(&row(&findings), Some(&[]), finding);
            assert_ne!(note, UNKNOWN_NOTE, "{finding} has no remedy");
            assert!(!note.is_empty());
        }
        for finding in ENTRY_FINDINGS {
            let (command, note) = entry_fix(finding);
            assert_eq!(command, None, "{finding} must not invent a command");
            assert_ne!(note, UNKNOWN_NOTE, "{finding} has no remedy");
        }
        // A registry a newer build wrote shouldn't take doctor down.
        let findings = ["finding-from-the-future"];
        assert_eq!(
            remedy(&row(&findings), Some(&[]), findings[0]),
            (None, UNKNOWN_NOTE.to_owned())
        );
        assert_eq!(entry_fix("finding-from-the-future").1, UNKNOWN_NOTE);
    }

    #[test]
    fn every_printed_command_names_a_placed_verb() {
        let mut printed = Vec::new();
        for finding in [
            "label-mismatch",
            "native-session-ambiguous",
            "slot-owner-bind-owed",
            "unanchored",
            "pane-missing",
        ] {
            let findings = [finding];
            printed.push(remedy(&row(&findings), Some(&[]), finding).0.unwrap());
        }
        for finding in [
            "viewer-missing",
            "viewer-stale-tail",
            "takeover-needs-handback",
            "headless-input-quarantined",
            "wrapper-not-running",
        ] {
            let findings = [finding];
            let mut headless = row(&findings);
            headless.adapter = Some("harness-wrapper");
            printed.push(remedy(&headless, Some(&[]), finding).0.unwrap());
        }
        let findings = ["rename-incomplete"];
        printed.push(
            remedy(
                &row(&findings),
                Some(&[journal("worker", "reviewer", None)]),
                findings[0],
            )
            .0
            .unwrap(),
        );
        assert_eq!(printed.len(), 11);
        for argv in &printed {
            if argv[0] == "adv" {
                let group = crate::cli_tier::TIERS
                    .iter()
                    .find(|group| group.name == argv[1])
                    .unwrap_or_else(|| panic!("{argv:?} names no adv group"));
                assert!(
                    group.verbs.contains(&argv[2].as_str()),
                    "{argv:?} names no verb its group places"
                );
            } else {
                assert!(
                    crate::cli_help::GROUPS
                        .iter()
                        .any(|(_, verbs)| verbs.contains(&argv[0].as_str())),
                    "{argv:?} names no verb the top level places"
                );
            }
        }
    }

    #[test]
    fn repairs_keep_their_all_findings_rules() {
        let labels = ["label-mismatch", "herdr-name-mismatch"];
        assert_eq!(
            remedy(&row(&labels), Some(&[]), "label-mismatch").0,
            Some(words(&["doctor", "--repair-labels"]))
        );
        // One other finding, one journal anywhere, or a record doctor
        // doesn't own, and the repair wouldn't act, so doctor doesn't
        // print it.
        let mixed = ["label-mismatch", "unanchored"];
        assert_eq!(remedy(&row(&mixed), Some(&[]), "label-mismatch").0, None);
        assert_eq!(
            remedy(
                &row(&labels),
                Some(&[journal("other", "renamed", None)]),
                "label-mismatch"
            )
            .0,
            None
        );
        let mut foreign = row(&labels);
        foreign.adapter = Some("herdr-foreign");
        foreign.owned_native = false;
        assert_eq!(remedy(&foreign, Some(&[]), "label-mismatch").0, None);

        let mut repaired = row(&labels);
        repaired.repaired = Some(true);
        repaired.repair_labels = true;
        let (argv, note) = remedy(&repaired, Some(&[]), "label-mismatch");
        assert_eq!(argv, None);
        assert!(note.contains("already repaired"), "{note}");
        let mut attempted = row(&labels);
        attempted.repaired = Some(false);
        attempted.repair_labels = true;
        assert_eq!(remedy(&attempted, Some(&[]), "label-mismatch").0, None);

        let ambiguous = ["native-session-ambiguous"];
        let (argv, note) = remedy(&row(&ambiguous), Some(&[]), "native-session-ambiguous");
        assert_eq!(argv, Some(words(&["doctor", "--repair-native-sessions"])));
        assert!(note.contains("never guessed"), "{note}");
        let mixed = ["native-session-missing", "label-mismatch"];
        assert_eq!(
            remedy(&row(&mixed), Some(&[]), "native-session-missing").0,
            None
        );
        let mut attempted = row(&ambiguous);
        attempted.repair_native_sessions = true;
        assert_eq!(
            remedy(&attempted, Some(&[]), "native-session-ambiguous").0,
            None
        );
    }

    #[test]
    fn a_rename_rerun_spells_the_journal_exactly() {
        let findings = ["rename-incomplete"];
        for (action, argv) in [
            (None, words(&["rename", "worker", "reviewer"])),
            (
                Some("move"),
                words(&["rename", "worker", "reviewer", "--move-bindings"]),
            ),
            (
                Some("end"),
                words(&["rename", "worker", "reviewer", "--end-bindings"]),
            ),
        ] {
            assert_eq!(
                remedy(
                    &row(&findings),
                    Some(&[journal("worker", "reviewer", action)]),
                    findings[0]
                )
                .0,
                Some(argv)
            );
        }
        // The destination row earns the same command, while no
        // journal or two journals touching the names earn none.
        let mut destination = row(&findings);
        destination.name = "reviewer";
        assert!(remedy(
            &destination,
            Some(&[journal("worker", "reviewer", None)]),
            findings[0]
        )
        .0
        .is_some());
        assert_eq!(remedy(&row(&findings), Some(&[]), findings[0]).0, None);
        assert_eq!(
            remedy(
                &row(&findings),
                Some(&[
                    journal("worker", "reviewer", None),
                    journal("reviewer", "third", None),
                ]),
                findings[0]
            )
            .0,
            None
        );
    }

    #[test]
    fn revive_and_anchor_refuse_what_the_row_already_proves() {
        for findings in [
            &["harness-exited", "harness-orphaned"][..],
            &["pane-missing", "rename-incomplete"][..],
            // Doctor can't tell which of two claims on one pane is
            // real, so it doesn't relaunch either one.
            &["pane-missing", "duplicate-claim"][..],
        ] {
            assert_eq!(remedy(&row(findings), Some(&[]), findings[0]).0, None);
        }
        let missing = ["pane-missing"];
        let mut stopped = row(&missing);
        stopped.lifecycle = Some("stopped");
        assert_eq!(remedy(&stopped, Some(&[]), "pane-missing").0, None);
        let mut runner = row(&missing);
        runner.adapter = Some("turn-runner");
        assert_eq!(remedy(&runner, Some(&[]), "pane-missing").0, None);

        let wrapper = ["wrapper-not-running", "stop-requested"];
        let mut headless = row(&wrapper);
        headless.adapter = Some("harness-wrapper");
        assert_eq!(remedy(&headless, Some(&[]), "wrapper-not-running").0, None);
        let wrapper = ["wrapper-not-running", "duplicate-claim"];
        let mut headless = row(&wrapper);
        headless.adapter = Some("harness-wrapper");
        assert_eq!(remedy(&headless, Some(&[]), "wrapper-not-running").0, None);

        // A recorded stop is the operator's decision on every lane
        // finding that would undo it. Handback clears the stop
        // marker before it relaunches, and it ends session writers
        // rather than refusing while they run, so its note has to
        // say that plainly.
        for findings in [
            &["takeover-needs-handback", "stop-requested"][..],
            &["viewer-missing", "stop-requested"][..],
            &["viewer-stale-tail", "stop-requested"][..],
        ] {
            let mut headless = row(findings);
            headless.adapter = Some("harness-wrapper");
            assert_eq!(
                remedy(&headless, Some(&[]), findings[0]).0,
                None,
                "{findings:?} printed a command beside a recorded stop"
            );
        }
        let takeover = ["takeover-needs-handback"];
        let mut headless = row(&takeover);
        headless.adapter = Some("harness-wrapper");
        let (argv, note) = remedy(&headless, Some(&[]), "takeover-needs-handback");
        assert!(argv.is_some(), "{note}");
        assert!(note.contains("ends any session writers"), "{note}");
        assert!(note.contains("SIGTERM first, then SIGKILL"), "{note}");
        assert!(!note.contains("interactive session still runs"), "{note}");
        // A failed turn stands beside a dead wrapper often enough
        // that its note can't claim the wrapper still owns the lane.
        let failed = ["headless-turn-failed", "wrapper-not-running"];
        let mut headless = row(&failed);
        headless.adapter = Some("harness-wrapper");
        let (_, note) = remedy(&headless, Some(&[]), "headless-turn-failed");
        assert!(!note.contains("still owns"), "{note}");

        // A standing rename withholds every command that loads the
        // record, since loading refuses it, and rebind-slot besides.
        // That last one is the dangerous pairing rather than a wasted
        // step, because rebind-slot never consults the journals and
        // could bind the slot to a name that's still moving. Doctor
        // appends rename-incomplete to any record a journal names, so
        // each of these rows really occurs.
        for findings in [
            &["viewer-missing", "rename-incomplete"][..],
            &["viewer-stale-tail", "rename-incomplete"][..],
            &["takeover-needs-handback", "rename-incomplete"][..],
            &["headless-input-quarantined", "rename-incomplete"][..],
        ] {
            let mut headless = row(findings);
            headless.adapter = Some("harness-wrapper");
            let (argv, note) = remedy(&headless, Some(&[]), findings[0]);
            assert_eq!(
                argv, None,
                "{findings:?} printed a command beside a standing rename"
            );
            assert!(
                note.contains("finish the incomplete rename first"),
                "{note}"
            );
        }
        let owed = ["slot-owner-bind-owed", "rename-incomplete"];
        let (argv, note) = remedy(&row(&owed), Some(&[]), "slot-owner-bind-owed");
        assert_eq!(argv, None);
        assert!(
            note.contains("doesn't refuse a standing rename on its own"),
            "{note}"
        );
        // Each one still stands on its own, so the guard is the
        // rename rather than the finding.
        for finding in [
            "viewer-missing",
            "takeover-needs-handback",
            "headless-input-quarantined",
        ] {
            let findings = [finding];
            let mut headless = row(&findings);
            headless.adapter = Some("harness-wrapper");
            assert!(
                remedy(&headless, Some(&[]), finding).0.is_some(),
                "{finding}"
            );
        }
        let owed = ["slot-owner-bind-owed"];
        assert!(remedy(&row(&owed), Some(&[]), "slot-owner-bind-owed")
            .0
            .is_some());

        let unanchored = ["unanchored", "cwd-mismatch"];
        assert_eq!(remedy(&row(&unanchored), Some(&[]), "unanchored").0, None);
        // Another session in the pane makes anchor's own pane check
        // refuse, and the two findings really do stand together.
        let unanchored = ["unanchored", "session-mismatch"];
        assert_eq!(remedy(&row(&unanchored), Some(&[]), "unanchored").0, None);
        // Herdr's name pointing away from the recorded pane makes that
        // same check refuse, and the escape needs a pinned harness this
        // record hasn't got. The all-findings rule can't rescue it
        // either while unanchored stands, so the row gets the note. A
        // drifted label alone still earns the pin, since the check
        // doesn't judge the label.
        let unanchored = ["unanchored", "herdr-name-mismatch"];
        assert_eq!(remedy(&row(&unanchored), Some(&[]), "unanchored").0, None);
        let unanchored = ["unanchored", "label-mismatch"];
        assert_eq!(
            remedy(&row(&unanchored), Some(&[]), "unanchored").0,
            Some(words(&["adv", "session", "anchor", "worker"]))
        );
        // Doctor probes interactive records whatever their lifecycle,
        // and anchor won't guard its own, so a lane somebody stopped
        // mustn't come back looking anchored on doctor's say-so.
        let unanchored = ["unanchored"];
        for lifecycle in [
            Some("stopped"),
            Some("launch_failed"),
            Some("stopping"),
            None,
        ] {
            let mut not_running = row(&unanchored);
            not_running.lifecycle = lifecycle;
            let (argv, note) = remedy(&not_running, Some(&[]), "unanchored");
            assert_eq!(argv, None, "{lifecycle:?} earned an anchor");
            assert!(note.contains("only pins a running record"), "{note}");
        }
        // A replaced harness never earns anchor --replace.
        let replaced = ["harness-replaced"];
        let (argv, note) = remedy(&row(&replaced), Some(&[]), "harness-replaced");
        assert_eq!(argv, None);
        assert!(note.contains("anchor --replace"), "{note}");

        let viewer = ["viewer-missing"];
        let mut paused = row(&viewer);
        paused.adapter = Some("harness-wrapper");
        paused.paused = true;
        assert_eq!(remedy(&paused, Some(&[]), "viewer-missing").0, None);
    }

    #[test]
    fn printed_fixes_pin_globals_and_withhold_what_they_cant() {
        let context = StopContext::new(Path::new("/tmp/reg istry"), Path::new("/opt/herdr"));
        let findings = ["unanchored", "tab-moved"];
        let fixes = record_fixes(&row(&findings), Some(&[]), Some(&context));
        // Order stands, the globals stand before adv with doctor's
        // backend pin last among them, and the space in the registry
        // is quoted rather than split. Without the pin this command
        // could resolve to tmux from the environment or the
        // registry's profiles, which is exactly the backend doctor
        // didn't probe.
        assert_eq!(fixes[0]["finding"], "unanchored");
        assert_eq!(
            fixes[0]["command"],
            "agentctl '--registry=/tmp/reg istry' --herdr-bin=/opt/herdr --term-backend=herdr adv session anchor worker"
        );
        assert_eq!(fixes[1]["finding"], "tab-moved");
        assert_eq!(fixes[1]["command"], Value::Null);
        assert!(record_fixes(&row(&[]), Some(&[]), Some(&context)).is_empty());

        let missing = ["pane-missing"];
        let mut tmux = row(&missing);
        tmux.adapter = Some("tmux");
        let fixes = record_fixes(&tmux, Some(&[]), Some(&context));
        assert_eq!(fixes[0]["command"], Value::Null);
        assert_eq!(fixes[0]["note"], TMUX_NOTE);

        let owed = ["slot-owner-bind-owed", "terminal-shared-across-registries"];
        let mut cloud = row(&owed);
        cloud.adapter = Some("agentcloud");
        cloud.owned_native = false;
        let fixes = record_fixes(&cloud, Some(&[]), Some(&context));
        assert_eq!(fixes[0]["note"], CLOUD_NOTE);
        // A finding that already had no command keeps its own reason.
        assert_eq!(fixes[1]["note"], SHARED_TERMINAL_NOTE);
        // A cloud record's missing pane isn't that case, though. Revive
        // refuses a cloud record outright, so the endpoint note would
        // promise a command no pinned global could make real.
        let mut cloud = row(&missing);
        cloud.adapter = Some("agentcloud");
        cloud.owned_native = false;
        let fixes = record_fixes(&cloud, Some(&[]), Some(&context));
        assert_eq!(fixes[0]["command"], Value::Null);
        assert_ne!(fixes[0]["note"], CLOUD_NOTE);
        assert!(
            fixes[0]["note"]
                .as_str()
                .unwrap()
                .contains("requires a local interactive record"),
            "{fixes:?}"
        );

        // A top-level verb carries the same pin, before the verb.
        let fixes = record_fixes(&row(&missing), Some(&[]), Some(&context));
        assert_eq!(
            fixes[0]["command"],
            "agentctl '--registry=/tmp/reg istry' --herdr-bin=/opt/herdr --term-backend=herdr revive worker"
        );
        // Journals doctor couldn't read withhold every command,
        // including a repair that claims none is standing and a
        // rebind that wouldn't refuse one on its own. A finding
        // that already had no command keeps its own reason.
        let labels = ["label-mismatch"];
        let fixes = record_fixes(&row(&labels), None, Some(&context));
        assert_eq!(fixes[0]["command"], Value::Null);
        assert_eq!(fixes[0]["note"], JOURNALS_UNKNOWN_NOTE);
        // Even when this run asked for the repair: it never tried
        // one, so the note can't claim the repair failed.
        let mut asked = row(&labels);
        asked.repair_labels = true;
        let fixes = record_fixes(&asked, None, Some(&context));
        assert_eq!(fixes[0]["note"], JOURNALS_UNKNOWN_NOTE);
        let owed = ["slot-owner-bind-owed", "tab-moved"];
        let fixes = record_fixes(&row(&owed), None, Some(&context));
        assert_eq!(fixes[0]["command"], Value::Null);
        assert_eq!(fixes[0]["note"], JOURNALS_UNKNOWN_NOTE);
        assert_eq!(fixes[1]["command"], Value::Null);
        assert!(
            fixes[1]["note"].as_str().unwrap().contains("another tab"),
            "{fixes:?}"
        );

        let fixes = record_fixes(&row(&missing), Some(&[]), None);
        assert_eq!(fixes[0]["command"], Value::Null);
        assert!(
            fixes[0]["note"]
                .as_str()
                .unwrap()
                .starts_with(UNPRINTABLE_PREFIX),
            "{fixes:?}"
        );
    }
}
