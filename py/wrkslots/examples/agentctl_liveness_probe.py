#!/usr/bin/env python3
"""Running check for ``wrkslots init`` that asks an agentctl registry whether an agent is alive.

wrkslots calls this as ``PATH AGENT`` during removal and audit. The exit status is the answer:
0 verified dead, 1 alive, 2 unverifiable. Exit 1 counts as alive only when the whole output is one
line naming ``agent=AGENT`` and ``rc=1``, so every outcome prints exactly one such line. The
argument is a wire format rather than a person's line, so there are no options and no ``--help``
that exits 0 -- 0 already means dead. A line the probe can't judge prints its usage on stderr and
answers 2, and anything the probe has to say beside a verdict rides on the verdict's own line,
because a second line on either stream is enough to make wrkslots refuse the bound alive answer.

The registry is ``$AGENTCTL_REGISTRY`` when set, else ``$WRKSLOTS_PROJECT_ROOT/.agentctl``: the
registry a coordinator gets by running agentctl from the project root.

A record matches AGENT when its ``name`` is AGENT or its ``name_history`` or
``former_names`` (written by ``agentctl rename``) contains AGENT, so a renamed agent is still found under the name the slot
recorded. A later agent that reuses the name also matches; any live match counts, which errs
toward keeping the slot.

The check fails closed. It reports dead only when all of these hold:

- no rename journal names AGENT, no active record matches it, and at least one archived record
  does, which agentctl writes only after ``agentctl stop`` retired the runtime it owned;
- no archived record's pinned process identity (PID, kernel start time, and boot ID) is alive;
- no readable process of this user still carries an archived record's Herdr pane in
  ``HERDR_PANE_ID``.

A dead verdict names its evidence after the reason: ``archived=`` the newest matching archived
record's directory and ``archived_at=`` when that record was written, in UTC (#994).

An active record whose pinned process or pane is alive is alive. Anything else, including an
active record with nothing visibly alive behind it, a name agentctl never recorded, or an
unreadable record, is unverifiable: agentctl has not confirmed that the agent stopped.

Two unverifiable reasons are distinct on purpose. ``reason=no-agentctl-record`` means the registry
directory exists, every record in it was read, and none has ever carried AGENT. That is the only
answer for which ``wrkslots remove --attest-agent-stopped`` accepts a coordinator's attestation in
place of a dead verdict, and only for a slot whose recorded owner process is proven dead. It speaks
for this registry only: an agent registered in some other registry looks unregistered here. A
registry the probe couldn't read whole never earns it. A directory it can't list isn't an empty
one, and when a foreign active record was skipped as unreadable the answer is
``reason=registry-not-read-whole`` instead, because the skipped record's rename history could
have carried the name, which is why the probe reads foreign records at all.
``reason=no-agentctl-registry`` means the registry directory itself is missing, which says nothing
about AGENT, so a misconfigured location never looks like "no record".

Active records are read from both agentctl registry layouts: ``REGISTRY/agents/<name>/`` (layout 2)
and ``REGISTRY/<name>/`` (layout 1, readable until 2026-11-26), skipping the registry's own
``archive``, ``agents`` and ``locks`` directories. A probe older than layout 2 sees a migrated
registry's tripwire ``agents/agent.json`` as an unreadable record and answers unverifiable; copy
this probe again before migrating a registry (#593 registry-agents-subdir). An unreadable active
record that does not claim the queried name is skipped, with the count named as
``skipped_active=`` on the verdict line, so one foreign agent's malformed record cannot make every
verdict unverifiable (#295), as long as the verdict rests on evidence the probe did read: a live
process, or an archived record that agentctl wrote after stopping the agent. The queried name's
own record, and every archived record, stay fatal when unreadable. Evidence that is present but
unreadable as evidence -- a process identity that isn't an identity, a pane that names nothing, a
rename journal or archive that isn't the directory it should be, a directory that can't be listed,
or an entry or record that's only a dangling link or that stopped resolving after it was listed
-- is unverifiable too, rather than evidence the probe quietly does without on its way to dead.
An agent that stops or migrates in the middle of a probe therefore costs a transient
unverifiable, which a rerun settles; the probe can't tell that race from a record it never read.

This is one input to removal, not the whole decision. wrkslots still requires its own census of
processes using the slot, its time-to-live, and its Git and path checks.
"""

from __future__ import annotations

import datetime
import json
import os
import re
import stat
import sys
from collections.abc import Iterator
from pathlib import Path
from typing import cast

NAME = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
#: The registry's own directories, never agents (agentctl registry layout 2).
RESERVED = ("archive", "agents", "locks", "bridges")
IDENTITY_KEYS = (
    "custom_process_identity", "foreign_shell_identity", "terminal_identity", "harness_identity",
)
#: Linux never allocates a process ID past this, so a record naming one isn't naming a process.
PID_MAX = 2**22
#: Active records skipped as foreign and unreadable in this run, named on the verdict line.
SKIPPED_ACTIVE: list[Path] = []

USAGE = """\
usage: agentctl_liveness_probe.py AGENT  (rc=2)

wrkslots calls this probe as PATH AGENT. It asks an agentctl registry --
$AGENTCTL_REGISTRY when set, else $WRKSLOTS_PROJECT_ROOT/.agentctl -- whether
AGENT is alive, and prints exactly one line naming agent=AGENT, rc=CODE and a
reason. The exit status is the answer: 0 verified dead, 1 alive, 2
unverifiable, and a line the probe can't judge, --help included, answers 2
rather than spending the status that means dead.
"""


class Unverifiable(Exception):
    """Evidence needed for a verdict could not be read."""


def _write_all(descriptor: int, text: str) -> bool:
    """Write `text` whole to a descriptor, and say whether all of it arrived.

    The bytes go straight to the descriptor, through no buffered stream at all. A buffered stream
    keeps what a failed flush couldn't write, so interpreter shutdown retries those bytes, fails
    again and exits 120 instead of the status this probe returned -- unless the shell that launched
    it happened to export ``PYTHONUNBUFFERED``, which isn't a promise a copied example can rest on.
    An unbuffered stream isn't enough either, because a write that lands only part of a line can
    still look like a success to the code that asked for it.

    A write can also be short, or interrupted, without having failed: a disk fills part-way
    through a line, or a signal arrives while the kernel is working. So the remainder goes again
    until the text is whole, the kernel refuses it, or a write makes no progress at all, which is a
    failure rather than a reason to spin. Only the whole text counts as received.
    """

    try:
        view = memoryview(text.encode("utf-8", errors="surrogateescape"))
    except ValueError:
        return False  # text no encoding can carry hasn't reached anyone either
    while view:
        try:
            written = os.write(descriptor, view)
        except InterruptedError:
            continue
        except OSError:
            return False
        if not written:
            return False
        view = view[written:]
    return True


def verdict(agent: str, code: int, reason: str) -> int:
    """Print the one result line wrkslots parses and return its exit status.

    Skipped foreign records are counted here rather than warned about on stderr, because the
    bound alive answer only exists when the whole output is this line. A verdict
    nobody received isn't a verdict either: wrkslots trusts exit status 0 on its own, so a line
    that didn't arrive whole answers unverifiable whatever the registry said.
    """

    state = {0: "dead", 1: "alive", 2: "unverifiable"}[code]
    line = f"{state} agent={agent} rc={code} reason={reason}"
    if SKIPPED_ACTIVE:
        line += f" skipped_active={len(SKIPPED_ACTIVE)}"
    return code if _write_all(1, line + "\n") else 2


def directory_present(path: Path) -> bool:
    """Say whether an optional registry directory is there, refusing every other shape.

    Only a path nothing answers for counts as absent. A file and a dangling link are
    registries the probe can't read whole, and ``Path.exists`` and friends can't tell
    those from missing for it: they swallow some of those errors, and which ones
    depends on the Python a harness copied the probe into. Permission and link-loop
    errors propagate to the error line, here and from the listing that follows.
    """

    try:
        info = os.stat(path)
    except FileNotFoundError:
        try:
            os.lstat(path)
        except FileNotFoundError:
            return False
        raise Unverifiable(f"{path} is not a directory") from None  # a dangling link
    if not stat.S_ISDIR(info.st_mode):
        raise Unverifiable(f"{path} is not a directory")
    return True


def record_present(path: Path) -> bool:
    """Say whether a listed entry holds, or may have held, ``agent.json``.

    ``lstat`` protects only the final component, and the entry isn't the final
    component. When the entry itself dangles, or a migration moved it after its
    directory was listed, the kernel resolves it on the way through and answers
    the same ENOENT an empty directory gives; ENOTDIR likewise doesn't say
    whether the entry is the thing that isn't a directory, since a parent
    replaced by a file gives it for every entry under it. So neither error is
    taken at its word, and the entry itself is asked instead. Absence means
    the entry is still a directory with no record in it, or still the stray
    file a readable registry may carry, and everything else counts as
    present, so loading it fails in the open: fatal for the queried name and
    for the archive, skipped and counted for a foreign active record. A
    directory the probe may not look into propagates instead of reading as
    empty, which ``Path.glob`` and ``Path.exists`` both used to hide.
    """

    try:
        os.lstat(path)
    except FileNotFoundError:
        missing = True
    except NotADirectoryError:
        missing = False
    else:
        return True
    try:
        info = os.stat(path.parent)
    except (FileNotFoundError, NotADirectoryError):
        return True  # the entry dangles or is gone, or its parent stopped being a directory
    # ENOENT is absence only where the entry is still a directory to be empty,
    # and ENOTDIR only where the entry itself is what isn't a directory. An
    # entry that changed kind between the two calls is present either way.
    return not stat.S_ISDIR(info.st_mode) if missing else stat.S_ISDIR(info.st_mode)


def load_record(path: Path) -> dict[str, object]:
    """Read one agentctl ``agent.json`` record."""

    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise Unverifiable(f"cannot read {path}: {exc}") from exc
    if not isinstance(value, dict):
        raise Unverifiable(f"{path} is not a JSON object")
    return cast(dict[str, object], value)


def boot_id() -> str:
    """Return this boot's identifier."""

    try:
        value = Path("/proc/sys/kernel/random/boot_id").read_text(encoding="ascii").strip()
    except OSError as exc:
        raise Unverifiable(f"cannot read boot id: {exc}") from exc
    if not value:
        raise Unverifiable("the boot id is empty")
    return value


def start_ticks(pid: int) -> int | None:
    """Return a live process's kernel start time, or None when no such process exists."""

    try:
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="ascii", errors="replace")
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise Unverifiable(f"cannot read /proc/{pid}/stat: {exc}") from exc
    # The command name is parenthesised and may itself contain spaces or parentheses.
    fields = stat[stat.rindex(")") + 2 :].split()
    return int(fields[19])


def identity_alive(record: dict[str, object], current_boot: str) -> bool:
    """Say whether any process identity pinned in the record is still the same live process."""

    for key in IDENTITY_KEYS:
        identity = record.get(key)
        if identity is None:
            continue  # agentctl records an identity it never pinned as absent or null
        if not isinstance(identity, dict):
            raise Unverifiable(f"{key} is not a process identity")
        pid = identity.get("pid")
        ticks = identity.get("starttime_ticks")
        recorded_boot = identity.get("boot_id")
        if (
            isinstance(pid, bool) or not isinstance(pid, int) or not 1 <= pid <= PID_MAX
            or isinstance(ticks, bool) or not isinstance(ticks, int)
            or not 0 <= ticks < 2**63
            or not isinstance(recorded_boot, str) or not recorded_boot
        ):
            raise Unverifiable(f"{key} lacks a usable pid, starttime_ticks, or a boot_id")
        if recorded_boot != current_boot:
            continue  # recorded before this boot; that process cannot still exist
        if start_ticks(pid) == ticks:
            return True
    return False


def pane_of(record: dict[str, object]) -> str | None:
    """The record's Herdr pane, or None where it never had one.

    An empty pane is malformed rather than absent. Searching the process table for it finds any
    process whose environment carries an empty ``HERDR_PANE_ID``, which is how an active record
    with nothing behind it used to come back alive.
    """

    pane = record.get("pane_id")
    if pane is None:
        return None
    if not isinstance(pane, str) or not pane or "\0" in pane:
        raise Unverifiable("pane_id does not name a pane")
    return pane


def processes_with_pane(pane_id: str) -> Iterator[int]:
    """Yield this user's readable processes whose environment names the Herdr pane."""

    needle = b"\0HERDR_PANE_ID=" + pane_id.encode() + b"\0"
    uid = os.getuid()
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            if entry.stat().st_uid != uid:
                continue
            environ = (entry / "environ").read_bytes()
        except OSError:
            continue  # exited, or not readable; wrkslots' own slot census still applies
        if needle in b"\0" + environ + b"\0":
            yield int(entry.name)


def names_of(record: dict[str, object]) -> set[str]:
    """Every name a record has carried: its current name and its rename history."""

    if not isinstance(record.get("name"), str) or not record.get("name"):
        raise Unverifiable("an agentctl record has no name")
    names = {record["name"]}
    history = record.get("name_history", [])
    if not isinstance(history, list):
        raise Unverifiable("name_history is not a list")
    for entry in history:
        if (
            not isinstance(entry, dict) or not isinstance(entry.get("name"), str)
            or not entry.get("name")
        ):
            raise Unverifiable("name_history entry has no name")
        names.add(entry["name"])
    former = record.get("former_names", [])
    if not isinstance(former, list) or any(
        not isinstance(item, str) or not item for item in former
    ):
        raise Unverifiable("former_names is not a list of names")
    names.update(former)
    return cast(set[str], names)


def matching(
    paths: list[Path], agent: str, *, skip_foreign: bool = False
) -> list[dict[str, object]]:
    """The records of `matching_paths`, without their paths."""

    return [record for _path, record in matching_paths(paths, agent, skip_foreign=skip_foreign)]


def matching_paths(
    paths: list[Path], agent: str, *, skip_foreign: bool = False
) -> list[tuple[Path, dict[str, object]]]:
    """Load every record and keep those that ever carried AGENT; an unreadable one is fatal.

    An active directory named AGENT is a claim on the name whatever its content says.
    With `skip_foreign`, an unreadable record that does not claim AGENT is
    skipped and counted on the verdict line instead: one foreign agent's malformed
    record must not make every other agent unverifiable (#295). The archive
    scan stays strict, because a dead verdict is only as complete as the
    archive it was read from.
    """

    found: list[tuple[Path, dict[str, object]]] = []
    for path in paths:
        try:
            record = load_record(path)
            names = names_of(record)
        except Unverifiable:
            if skip_foreign and path.parent.name != agent:
                SKIPPED_ACTIVE.append(path)
                continue
            raise
        if agent in names or path.parent.name == agent:
            found.append((path, record))
    return found


def archive_evidence(paths: list[Path]) -> str:
    """Name the newest archived record a dead verdict rests on, and when it was written (#994).

    agentctl moves a record into the archive only after ``agentctl stop`` retired the runtime it
    owned, and writes the record before that move, so the record's modification time is when the
    agent was archived, to within the stop's own duration.
    """

    try:
        written = [(path.stat().st_mtime, path) for path in paths]
    except OSError as exc:
        raise Unverifiable(f"cannot read an archived record's time: {exc}") from exc
    seconds, newest = max(written)
    archived_at = datetime.datetime.fromtimestamp(seconds, datetime.timezone.utc)
    return f"archived={newest.parent} archived_at={archived_at.isoformat(timespec='seconds')}"


def check(agent: str, registry: Path) -> int:
    """Return the wrkslots exit status for one agent name."""

    SKIPPED_ACTIVE.clear()
    current_boot = boot_id()
    try:
        info = os.stat(registry)
    except FileNotFoundError:
        info = None
    if info is None or not stat.S_ISDIR(info.st_mode):
        # A missing registry is a location problem, not a statement that agentctl
        # never recorded AGENT; only a readable registry can say "no record". A
        # registry the probe may not look into isn't missing, so that error
        # propagates rather than reading as a misconfigured location.
        return verdict(agent, 2, "no-agentctl-registry")
    journals = registry / ".renames"
    if directory_present(journals):
        # Enumerated, never globbed: Path.glob swallows the permission error, which
        # turned a journal directory the probe couldn't list into an empty one and
        # let a dead verdict rest on rename journals nobody looked at.
        for path in sorted(p for p in journals.iterdir() if p.name.endswith(".json")):
            journal = load_record(path)
            if not all(
                isinstance(journal.get(key), str) and journal.get(key) for key in ("old", "new")
            ):
                raise Unverifiable(f"{path} does not name both ends of a rename")
            if agent in (journal.get("old"), journal.get("new")):
                return verdict(agent, 2, "rename-incomplete")
    # The top level first, then agents/. The two listings aren't a snapshot: a migration can
    # move an agent from the one to the other after agents/ was listed, leaving a top-level
    # name that no longer resolves and no agents/ name at all. record_present treats a listed
    # entry that's gone as a record nobody read rather than an empty one, so the queried agent
    # can't fall out of both listings into the bound no-record line, and a foreign one is
    # skipped and counted. Only a missing agents/ means layout 1. The registry itself
    # vanishing between the check above and its listing is a registry nobody read, so that
    # error propagates too.
    listings = [list(registry.iterdir())]
    if directory_present(registry / "agents"):
        listings.append(list((registry / "agents").iterdir()))
    active_paths: list[Path] = []
    for entries in listings:
        for path in entries:
            if not NAME.fullmatch(path.name) or path.name in RESERVED:
                continue
            try:
                present = record_present(path / "agent.json")
            except OSError:
                if path.name == agent:
                    raise
                # A foreign directory the probe may not look into is an unreadable
                # foreign record like a malformed one (#295), so it's counted rather
                # than fatal. The count still costs the registry its bound no-record
                # line below, because what's in there could have carried the name.
                SKIPPED_ACTIVE.append(path / "agent.json")
                continue
            if present:
                active_paths.append(path / "agent.json")
    active_paths.sort()
    active = matching(active_paths, agent, skip_foreign=True)
    for record in active:
        if identity_alive(record, current_boot):
            return verdict(agent, 1, "active-record-process-alive")
        pane = pane_of(record)
        if pane is not None and any(True for _ in processes_with_pane(pane)):
            return verdict(agent, 1, "active-record-pane-alive")
    if active:
        return verdict(agent, 2, "active-record-not-stopped")
    archive = registry / "archive"
    archived_paths = sorted(
        entry / "agent.json" for entry in archive.iterdir()
        if record_present(entry / "agent.json")
    ) if directory_present(archive) else []
    archived = matching_paths(archived_paths, agent)
    if not archived:
        # The bound line says the whole registry was read. A skipped foreign record
        # could have carried this name in its rename history, so a registry with
        # anything skipped hasn't earned it, however clean the rest of the read was.
        return verdict(
            agent, 2, "registry-not-read-whole" if SKIPPED_ACTIVE else "no-agentctl-record"
        )
    for _path, record in archived:
        if identity_alive(record, current_boot):
            return verdict(agent, 1, "archived-record-process-alive")
        pane = pane_of(record)
        if pane is not None and any(True for _ in processes_with_pane(pane)):
            return verdict(agent, 2, "archived-record-pane-still-occupied")
    evidence = archive_evidence([path for path, _record in archived])
    return verdict(agent, 0, f"stopped-by-agentctl {evidence}")


def main(argv: list[str]) -> int:
    """Validate the arguments and print one verdict line."""

    if len(argv) != 2 or NAME.fullmatch(argv[1]) is None:
        _write_all(2, USAGE)  # a usage nobody received still answers 2, never 1 or 120
        return 2
    agent = argv[1]
    override = os.environ.get("AGENTCTL_REGISTRY")
    root = os.environ.get("WRKSLOTS_PROJECT_ROOT")
    if override:
        registry = Path(override)
    elif root:
        registry = Path(root) / ".agentctl"
    else:
        return verdict(agent, 2, "no-registry-location")
    try:
        return check(agent, registry)
    except (Unverifiable, OSError, ValueError, IndexError) as exc:
        return verdict(agent, 2, "error:" + re.sub(r"\s+", "_", str(exc))[:200])


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
