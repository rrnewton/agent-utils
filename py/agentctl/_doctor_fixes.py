"""What ``doctor`` says to do about each finding (#3354 agentctl-cli-slice3).

Doctor named findings well and said almost nothing about the next
step. Each record row now carries ``fixes``, one
``{finding, command, note}`` per finding in the same order, while
registry, workspace and shared-terminal entries carry ``command``
and ``note`` beside the finding they already name. The mapping reads
the whole row rather than one finding at a time, because the repairs
already work that way: ``--repair-labels`` only acts when every
finding is presentation drift, and a revive beside an orphaned
harness or an unfinished rename is exactly the command those
findings warn against.

``command`` is the exact copyable command where one honestly exists,
rendered through the manager's printed prefix so the registry and
the Herdr this run probed through stay pinned and properly quoted,
with ``--term-backend=herdr`` standing right after that prefix.
Backend selection also reads an environment variable and the
registry's profiles, so without the pin a command doctor printed
under Herdr could resolve to tmux when somebody copies it, and a
headless record has no backend check of its own to refuse the
mismatch, and bare ``agentctl`` accepts the flag in its globals.
The pin is doctor's alone, since dead-native
recovery's printed commands keep the bytes they already had. A
rename journal directory doctor couldn't read withholds every
command too, because an empty journal list there proves nothing
about a rename standing. It's ``None`` whenever no such command
exists, with the note saying
why. Pretending otherwise is how a cleanup hurts somebody: identity
mismatches and duplicate claims don't have a fixing command,
``anchor --replace`` rebinds a pane nobody has inspected, and a tmux
or cloud record needs a binary, socket or endpoint this manager
doesn't know. A command that re-proves before it acts, like
``revive``, still earns its place where the row doesn't already
prove a hard refusal.

The other edition carries the same mapping in the same words,
including findings only it emits, so a registry either build wrote
earns the same next step. The only wording that differs names that
edition where a printed command is one this edition doesn't run,
because bare ``agentctl`` will run it and the operator still
deserves to know which edition would act.
"""
from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass

#: Every finding a record row can carry, in either edition. The
#: mapping test derives this edition's emitted set from the emitter
#: sources themselves, holds the lists to the Rust edition's, and
#: requires a remedy for each one, so a new finding fails until
#: somebody decides what doctor says about it.
RECORD_FINDINGS = (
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
)

#: Every finding an entry outside the record rows can carry:
#: registry, workspace, shared terminals, and the Rust edition's
#: native-session duplicates.
ENTRY_FINDINGS = (
    "chat-skill-link",
    "label-collision",
    "native-session-duplicate",
    "rename-journal-unreadable",
    "terminal-shared-across-registries",
    "unmanaged-tab",
)

UNKNOWN_NOTE = ("no command: doctor doesn't know a remedy for this finding, so it "
                "doesn't guess one; inspect the record and what runs it before changing anything")
CLOUD_NOTE = ("no command in this slice: a cloud record needs the cloud endpoint "
              "pinned, and the manager doctor runs in doesn't know it, so a bare command could reach "
              "another endpoint")
TMUX_NOTE = ("no command in this slice: a tmux record needs its tmux binary and "
             "socket pinned, and the manager doctor runs in doesn't know them, so a bare command could "
             "reach another server")
UNPRINTABLE_PREFIX = ("no exact command can be printed for this registry and "
                      "terminal backend, so doctor doesn't print a bare approximation; ")
SHARED_TERMINAL_NOTE = ("no command: the pairing is reported rather than a fault, "
                        "because a chat bridge records the same pane in another registry on purpose")
JOURNALS_UNKNOWN_NOTE = ("no command: doctor couldn't read the rename journals, so "
                         "it doesn't know whether a rename is standing or which names one holds; inspect the "
                         "journal before changing any record")
#: The backend pin doctor puts after the printed prefix. Bare
#: ``agentctl`` accepts the flag in its globals, before ``adv`` as
#: well as before a top-level verb.
TERM_BACKEND_PIN = "--term-backend=herdr"


@dataclass(frozen=True)
class Journal:
    """One rename journal as the remedy mapping needs it.

    The binding action stands here because a rerun has to spell it
    exactly: the journal's terms are authoritative, and a different
    flag refuses.
    """

    old: str
    new: str
    adapter: str
    bindings_action: str | None


@dataclass(frozen=True)
class Row:
    """One record row as the remedy mapping reads it.

    Only facts the row and this run proved stand here, so the mapping
    can't invent a qualification doctor didn't establish.
    """

    name: str
    adapter: str | None
    harness: str | None
    lifecycle: str | None
    paused: bool
    owned_native: bool
    findings: tuple[str, ...]
    repaired: bool | None
    repair_labels: bool
    repair_native_sessions: bool = False


def _label_remedy(row: Row, journals: Sequence[Journal] | None) -> tuple[list[str] | None, str]:
    # A run that couldn't read the journals didn't try this repair
    # at all, so it mustn't claim the repair failed either.
    if journals is None:
        return None, JOURNALS_UNKNOWN_NOTE
    # Doctor's own all-findings rule, read back exactly: every
    # finding is presentation drift, the record is owned native, and
    # no rename journal stands anywhere in the registry.
    qualifies = (bool(row.findings)
                 and all(finding in ("label-mismatch", "herdr-name-mismatch")
                         for finding in row.findings)
                 and row.owned_native and not journals)
    if row.repaired is True:
        return None, "this run already repaired the row, so there's no command left to run"
    if not qualifies:
        return None, ("no command: doctor --repair-labels only repairs an owned native record whose "
                      "every finding is a label or Herdr-name mismatch, with no rename journal "
                      "standing, and this row doesn't qualify")
    if row.repair_labels:
        return None, ("this run already ran doctor --repair-labels and couldn't repair the row; "
                      "inspect the pane and its anchors before changing the label or name by hand")
    return ["doctor", "--repair-labels"], (
        "restores the tab label and Herdr agent name; the repair re-checks every other "
        "anchor first and changes nothing when one doesn't hold")


def _native_session_remedy(row: Row, journals: Sequence[Journal] | None) -> tuple[list[str] | None, str]:
    if journals is None:
        return None, JOURNALS_UNKNOWN_NOTE
    qualifies = (bool(row.findings)
                 and all(finding in ("native-session-missing", "native-session-ambiguous")
                         for finding in row.findings)
                 and not journals)
    if row.repaired is True:
        return None, "this run already repaired the row, so there's no command left to run"
    if not qualifies:
        return None, ("no command: doctor --repair-native-sessions only records a session when every "
                      "finding is a missing or ambiguous native session, with no rename journal "
                      "standing, and this row doesn't qualify")
    if row.repair_native_sessions:
        return None, ("this run already ran doctor --repair-native-sessions and recorded no session; "
                      "an ambiguous store is never guessed between, so the session has to be named "
                      "by hand if it's known")
    return ["doctor", "--repair-native-sessions"], (
        "records the native session the pinned process holds; an ambiguous store is never "
        "guessed between, so several held sessions record nothing. The Rust edition runs "
        "this command; this edition has no --repair-native-sessions.")


def _anchor_remedy(row: Row) -> tuple[list[str] | None, str]:
    # Doctor probes interactive records whatever their lifecycle,
    # and anchor has no lifecycle guard of its own, so a stopped or
    # launch-failed record whose pane still holds a matching harness
    # would otherwise earn a pin that makes it look revivable.
    if row.lifecycle != "running":
        return None, ("no command: anchor only pins a running record, and this record "
                      "isn't running")
    # Anchor re-checks the pane itself, but a row whose pane already
    # disagrees with the record, or holds no recorded harness, can't
    # earn that trust from doctor alone. A Herdr-name mismatch belongs
    # here too, since that check refuses a name that no longer owns its
    # recorded pane, and the escape for a misdetected pane needs the
    # pinned harness an unanchored record hasn't got. A drifted tab
    # label alone doesn't block it, because the check doesn't judge
    # the label.
    if any(finding in row.findings for finding in (
            "workspace-mismatch", "cwd-mismatch", "terminal-mismatch", "session-mismatch",
            "herdr-name-mismatch",
            "harness-exited",
            "harness-kind-mismatch", "harness-orphaned", "duplicate-claim",
            "rename-incomplete")):
        return None, ("no command yet: anchor re-checks the pane and pins its foreground harness, and "
                      "another finding on this row means that check can't be trusted yet; resolve the "
                      "other findings first")
    return ["adv", "session", "anchor", row.name], (
        "pins the terminal and foreground harness process after checking the pane runs the "
        "intended agent; it doesn't replace anchors, because doctor hasn't inspected the "
        "pane for that")


def _revive_remedy(row: Row) -> tuple[list[str] | None, str]:
    if row.lifecycle != "running":
        return None, ("no command: revive only relaunches a running record, and this record "
                      "isn't running")
    # A cloud record isn't here, however much a pinned endpoint
    # sounds like the missing piece: revive refuses anything that
    # isn't a local interactive herdr or tmux record, so the cloud
    # note would promise a command no global could make real.
    if row.adapter not in ("herdr", "herdr-pane", "herdr-relay", "herdr-foreign",
                           "tmux", "tmux-foreign"):
        return None, ("no command: revive requires a local interactive record, and this record "
                      "isn't one")
    if row.harness not in ("claude", "codex", "muse", "agy", "pi"):
        return None, ("no command: revive requires a Claude, Codex, Muse, agy or Pi harness, and "
                      "doctor can't prove a relaunch for this one")
    if "rename-incomplete" in row.findings:
        return None, ("no command yet: finish the incomplete rename first, because revive refuses a "
                      "record whose name is still moving")
    if "harness-orphaned" in row.findings:
        return None, ("no command yet: stop the orphaned process group named in orphaned_harness "
                      "first, because revive must not run while it lives")
    if "duplicate-claim" in row.findings:
        return None, ("no command yet: two records claim the same pane or terminal, and doctor can't "
                      "tell which claim is the real one, so it doesn't relaunch either")
    note = ("revive re-proves the harness dead before it relaunches anything, and refuses a "
            "live or unverifiable harness; it carries the queued prompts into the new generation")
    if row.harness in ("agy", "pi"):
        note += (". The Rust edition runs this command for this harness; this edition "
                 "revives Claude, Codex and Muse only.")
    return ["revive", row.name], note


def _wrapper_revive_remedy(row: Row) -> tuple[list[str] | None, str]:
    if row.lifecycle != "running":
        return None, ("no command: revive only relaunches a running record, and this record "
                      "isn't running")
    if "stop-requested" in row.findings:
        return None, ("no command: a stop was recorded for this lane, so bringing it back is the "
                      "operator's decision rather than doctor's")
    if "headless-session-missing" in row.findings:
        return None, ("no command: revive needs the recorded headless session, and this record "
                      "doesn't name a usable one")
    if "rename-incomplete" in row.findings:
        return None, ("no command yet: finish the incomplete rename first, because revive refuses a "
                      "record whose name is still moving")
    if "duplicate-claim" in row.findings:
        return None, ("no command yet: two records claim the same pane or terminal, and doctor can't "
                      "tell which claim is the real one, so it doesn't relaunch either")
    return ["revive", row.name], (
        "revive re-proves the wrapper dead and relaunches it in place, slot included; it "
        "refuses a wrapper that answers or a lane it can't verify. The Rust edition runs "
        "this command; this edition runs no wrapper and revives interactive records only.")


def _viewer_remedy(row: Row) -> tuple[list[str] | None, str]:
    if row.lifecycle != "running":
        return None, ("no command: repair recreates a headless viewer only for a running record, and "
                      "this record isn't running")
    if row.paused:
        return None, ("no command: the lane is paused for human input, and repair refuses a paused "
                      "viewer; resume it before asking for a console back")
    if "stop-requested" in row.findings:
        return None, ("no command: a stop was recorded for this lane, so recreating its console is "
                      "the operator's decision rather than doctor's")
    if "rename-incomplete" in row.findings:
        return None, ("no command yet: finish the incomplete rename first, because repair refuses a "
                      "record whose name is still moving")
    return ["adv", "recovery", "repair", row.name], (
        "re-proves the recorded viewer and recreates the console only when the viewer is "
        "proven dead or a stale tail; an unproven viewer is left alone. The Rust edition "
        "runs this command; this edition's repair refuses a harness-wrapper record.")


def _handback_remedy(row: Row) -> tuple[list[str] | None, str]:
    if row.lifecycle != "running":
        return None, ("no command: handback relaunches a running lane's wrapper, and this record "
                      "isn't running")
    if "stop-requested" in row.findings:
        # Handback clears the recorded stop before it relaunches,
        # so printing it here would quietly undo an operator's
        # decision, exactly as a wrapper revive would.
        return None, ("no command: a stop was recorded for this lane, so bringing it back is the "
                      "operator's decision rather than doctor's")
    if "headless-session-missing" in row.findings:
        return None, ("no command: handback needs the recorded headless session, and this record "
                      "doesn't name a usable one")
    if "rename-incomplete" in row.findings:
        return None, ("no command yet: finish the incomplete rename first, because handback refuses a "
                      "record whose name is still moving")
    return ["adv", "recovery", "handback", row.name], (
        "ends any session writers still holding the session (SIGTERM first, then SIGKILL) "
        "and relaunches the wrapper only once no writer is left; it refuses while a "
        "wrapper answers. The Rust edition runs this command; this edition doesn't "
        "register handback.")


def _rebind_slot_remedy(row: Row) -> tuple[list[str] | None, str]:
    # The worse half of a standing rename, because rebind-slot reads
    # the record without consulting the journals at all. The other
    # commands would refuse on arrival; this one would bind the slot
    # to whatever name the rename had reached, which may be the old
    # name, the new one, or a name the slot manager doesn't hold.
    if "rename-incomplete" in row.findings:
        return None, ("no command yet: finish the incomplete rename first, because rebind-slot "
                      "doesn't refuse a standing rename on its own and could bind the slot to a name "
                      "that's still moving")
    return ["adv", "session", "rebind-slot", row.name], (
        "redoes the slot-owner bind from outside the box; a bind that lands clears the "
        "owed bind. The Rust edition runs this command; this edition doesn't "
        "register rebind-slot.")


def _failed_list_remedy(row: Row) -> tuple[list[str] | None, str]:
    if "rename-incomplete" in row.findings:
        return None, ("no command yet: finish the incomplete rename first, because the failed listing "
                      "refuses a record whose name is still moving")
    return ["adv", "delivery", "failed", "list", row.name], (
        "inspect the quarantined input; acknowledging it is the operator's decision, "
        "so doctor doesn't print the acknowledgement. The Rust edition runs this "
        "command; this edition doesn't register failed.")


def _rename_remedy(row: Row, journals: Sequence[Journal] | None) -> tuple[list[str] | None, str]:
    if journals is None:
        return None, JOURNALS_UNKNOWN_NOTE
    naming = [journal for journal in journals if row.name in (journal.old, journal.new)]
    if not naming:
        return None, ("no command: doctor found no rename journal naming this record, so it "
                      "doesn't know which rename to finish")
    if len(naming) != 1:
        return None, ("no command: more than one rename journal names this record or its "
                      "destination, so doctor doesn't guess which rename to finish")
    journal = naming[0]
    if any(other is not journal and (other.old in (journal.old, journal.new)
                                     or other.new in (journal.old, journal.new))
           for other in journals):
        return None, ("no command: more than one rename journal names this record or its "
                      "destination, so doctor doesn't guess which rename to finish")
    argv = ["rename", journal.old, journal.new]
    if journal.bindings_action in ("move", "end"):
        argv.append(f"--{journal.bindings_action}-bindings")
        return argv, ("reruns exactly the rename the journal recorded, its chat-binding action "
                      "included, because the journal's terms are authoritative on a rerun and a "
                      "different flag refuses")
    return argv, ("reruns exactly the rename the journal recorded, with no binding flag added, "
                  "because the journal's terms are authoritative on a rerun and a different flag "
                  "refuses")


#: Findings no command fixes, with the reason doctor prints. A
#: command-capable finding lives in ``_remedy`` instead, because its
#: answer depends on the whole row.
_NO_COMMAND = {
    "record-absent": (
        "no command: the directory holds no record to act on, and only the operator can "
        "decide whether its queue is still wanted; inspect it before removing anything "
        "by hand"),
    "record-unreadable": (
        "no command: agentctl can't read the record, so no command can prove which "
        "agent it would act on; inspect the record and restore it from a known-good "
        "copy if one exists"),
    "backend-mismatch": (
        "no command: this census can't see the other terminal backend's panes, and "
        "doctor doesn't know that backend's binary or socket to pin; rerun doctor with "
        "that backend selected"),
    "workspace-mismatch": (
        "no command: the pane stands in another workspace than the record names, and "
        "doctor hasn't proved which side moved; inspect the pane before rebinding "
        "anything"),
    "cwd-mismatch": (
        "no command: the pane's working directory differs from the record's, and "
        "doctor hasn't proved which side moved; inspect the pane before rebinding "
        "anything"),
    "terminal-mismatch": (
        "no command: the pane holds another terminal than the record pins, so the pane "
        "may hold another program; inspect it before rebinding anything"),
    "tab-moved": (
        "no command: the pane stands in another tab than the record names, and tab "
        "gardening and a hand move look alike here; inspect the tab before changing "
        "the record"),
    "session-mismatch": (
        "no command: the pane reports another native session than the record holds, so "
        "no command can prove which conversation it would act on"),
    "harness-kind-mismatch": (
        "no command: another harness kind runs in the pane than the record names, so "
        "the pane may hold another program; inspect it before rebinding anything"),
    "harness-replaced": (
        "no command: the pinned harness process isn't the one running, and anchor "
        "--replace would rebind a pane that may hold another program; doctor hasn't "
        "inspected it"),
    "harness-orphaned": (
        "no command: stop the orphaned processes named in orphaned_harness first, as "
        "its remedy says; kill-pid needs a command line and start time this row doesn't "
        "carry, and revive must not run while the group lives"),
    "duplicate-claim": (
        "no command: two records claim the same pane or terminal, and doctor can't "
        "tell which claim is the real one"),
    "terminal-shared-across-registries": SHARED_TERMINAL_NOTE,
    "viewer-reexecuted": (
        "no command: a re-executed viewer is reported rather than a fault, and stop "
        "still closes its pane"),
    "headless-session-missing": (
        "no command: the record names no usable headless session, so no command can "
        "prove which conversation it would resume"),
    "viewer-unproven": (
        "no command: no census proved the recorded viewer dead, and an unproven viewer "
        "is never recreated or closed"),
    "wrapper-unreachable": (
        "no command: the wrapper didn't answer cleanly, so doctor can't tell a dead "
        "wrapper from a live one it can't verify; inspect the wrapper evidence first"),
    "stop-requested": (
        "no command: a stop was recorded for this lane, so stopping it or bringing it "
        "back is the operator's decision"),
    "headless-turn-failed": (
        "no command for the failure itself: read the headless evidence and send new "
        "work only when the failure is understood"),
    "headless-evidence-unreadable": (
        "no command: part of the queue or event log can't be read, and acting on a "
        "partial queue could lose or replay work; inspect evidence_errors first"),
    "wrapper-session-mismatch": (
        "no command: the wrapper answers for another session than the record names, so "
        "no command can prove which conversation it would act on"),
    "headless-harness-not-running": (
        "no command: the wrapper answers and owns its harness's relaunch, so revive "
        "would refuse it as alive; inspect the wrapper evidence if it stays this way"),
}


def _remedy(row: Row, journals: Sequence[Journal] | None,
            finding: str) -> tuple[list[str] | None, str]:
    """One finding's remedy before the printed prefix and the limits.

    The argv after the globals, or ``None``, stands beside the note
    doctor prints either way. An unknown finding answers ``None``
    rather than raising, because a registry a newer build wrote
    shouldn't take doctor down with it.
    """
    if finding not in RECORD_FINDINGS:
        return None, UNKNOWN_NOTE
    if finding in ("label-mismatch", "herdr-name-mismatch"):
        return _label_remedy(row, journals)
    if finding in ("native-session-missing", "native-session-ambiguous"):
        return _native_session_remedy(row, journals)
    if finding == "slot-owner-bind-owed":
        return _rebind_slot_remedy(row)
    if finding == "unanchored":
        return _anchor_remedy(row)
    if finding in ("viewer-missing", "viewer-stale-tail"):
        return _viewer_remedy(row)
    if finding == "takeover-needs-handback":
        return _handback_remedy(row)
    if finding == "headless-input-quarantined":
        return _failed_list_remedy(row)
    if finding in ("pane-missing", "tab-missing", "workspace-missing", "harness-exited"):
        return _revive_remedy(row)
    if finding == "wrapper-not-running":
        return _wrapper_revive_remedy(row)
    if finding == "rename-incomplete":
        return _rename_remedy(row, journals)
    return None, _NO_COMMAND.get(finding, UNKNOWN_NOTE)


def record_fixes(row: Row, journals: Sequence[Journal] | None,
                 render: Callable[[list[str]], str | None]) -> list[dict[str, object]]:
    """One record row's ``fixes``, in the findings' own order.

    A clean row answers ``[]``. The renderer pins and quotes the
    globals; it answers ``None`` when no faithful command can be
    printed for this registry and backend.

    ``journals`` is ``None`` when doctor couldn't read the rename
    journal directory at all. That isn't an empty list, however
    alike the two look in the report, so every command is withheld:
    the repairs claim no journal is standing, and commands like
    ``rebind-slot`` wouldn't refuse a standing rename on their own.
    """
    fixes: list[dict[str, object]] = []
    for finding in row.findings:
        argv, note = _remedy(row, journals, finding)
        command: str | None = None
        if argv is not None and journals is None:
            note = JOURNALS_UNKNOWN_NOTE
        elif argv is not None and row.adapter == "agentcloud":
            # The manager doesn't know a tmux binary, a tmux socket
            # or a cloud endpoint, and plumbing those globals through
            # is its own change. A finding that already had no
            # command keeps its own reason.
            note = CLOUD_NOTE
        elif argv is not None and row.adapter in ("tmux", "tmux-foreign"):
            note = TMUX_NOTE
        elif argv is not None:
            # Doctor's own pin, after the registry and Herdr prefix
            # and before the verb. The shared renderer doesn't add
            # it, because dead-native recovery's printed bytes
            # aren't this change's to move.
            command = render([TERM_BACKEND_PIN, *argv])
            if command is None:
                note = UNPRINTABLE_PREFIX + note
        fixes.append({"finding": finding, "command": command, "note": note})
    return fixes


_ENTRY_NOTES = {
    "rename-journal-unreadable": (
        "no command: doctor can't read the rename journal, so it doesn't know which "
        "rename or names to finish; inspect the journal before changing any record"),
    "chat-skill-link": (
        "no command: no agentctl command links the chat skill into a team; follow the "
        "entry's remedy, then rerun doctor"),
    "label-collision": (
        "no command: a tab carries a registered agent's name where that agent doesn't "
        "stand, and doctor can't tell a hand-made tab from a drifted one"),
    "unmanaged-tab": (
        "no command: an unmanaged tab is reported rather than a fault, because a "
        "person may have made it on purpose"),
    "native-session-duplicate": (
        "no command: one native session stands under more than one name, and doctor "
        "can't tell which binding is the real conversation"),
    "terminal-shared-across-registries": SHARED_TERMINAL_NOTE,
}


def entry_fix(finding: str) -> tuple[str | None, str]:
    """The ``command`` and ``note`` one finding entry carries.

    None of these has an exact command: each one either names a
    state only the operator can decide, or reports something that
    isn't a fault at all.
    """
    if finding not in ENTRY_FINDINGS:
        return None, UNKNOWN_NOTE
    return None, _ENTRY_NOTES.get(finding, UNKNOWN_NOTE)


def stamp_entry(entry: dict[str, object]) -> None:
    """Stamp ``command`` and ``note`` onto one finding entry."""
    finding = entry.get("finding")
    command, note = entry_fix(finding if isinstance(finding, str) else "")
    entry["command"] = command
    entry["note"] = note
