"""Unit-proof teardown of validate slots: kill, prove, delete, each step bounded.

The owner's directive of 2026-11-27: reclamation of validate slots must be
prompt and deterministic, with no check that a busy host can hold up. This
module holds the steps of ``wrkslots remove --validate-complete --unit-proof``
(and of ``sweep-validate-teardowns``) that do not need the registry. Each
function here checks its own deadline between bounded operations and returns a
named result, and nothing loops until the process table settles. That alone
cannot bound a call the kernel blocks, so the command runs each step in a
killable child under :mod:`wrkslots.supervise` (#2392 seat B6), which returns
by the step's deadline and abandons, by pid and start time, a child it
cannot reap.

1. **Kill** the validation's slice (``validate-<slot>.slice``) through
   ``cgroup.kill``, then wait, driven by ``cgroup.events`` and bounded, for
   ``populated 0``. The cgroup's removal counts as empty, because the kernel
   refuses to remove a populated cgroup. An absent or already-empty slice
   goes through the same later steps: the proof is never skipped.
2. **Unmount** the host binds once, never lazily. ``EBUSY`` is the kernel's
   own answer that some process in the host namespace still has a file,
   directory or root under the checkout; the caller turns it into
   ``checkout-in-use-through-host-path``.
3. **Scan mount namespaces once.** One ascending pass over the same-UID
   ``/proc/<pid>/ns/mnt`` links, deduplicated by namespace inode. Each
   namespace's ``mountinfo`` is read once, vanished processes are ignored,
   and the pass checks its deadline per entry (its supervisor bounds it in
   wall time). Any other mount of the checkout's
   subvolume is ``checkout-mounted-in-another-namespace``, and an exceeded
   bound is ``namespace-scan-incomplete``. Both delete nothing, and neither
   triggers a rescan. ``listns(2)`` exists on current kernels, but reading
   a foreign namespace's mounts (``listmount`` with ``mnt_ns_id``) needs
   ``CAP_SYS_ADMIN`` over it, and wrkslots runs unprivileged.
4. **Delete** the subvolume with the existing O(1) privileged
   ``btrfs subvolume delete`` (a supervised helper with the privileged-command
   timeout: ``delete-timeout``; a timed-out one is abandoned and may still
   complete).

The residual is stated in the user guide. Two cases are out of scope. One is
a same-UID process that holds the subvolume through the image root's own
path, which only wrkslots uses. The other is a same-UID process whose
namespace link cannot be read (non-dumpable daemons such as the user's
service manager). They are listed in the result, never silently passed.
"""

from __future__ import annotations

import dataclasses
import errno
import hashlib
import json
import os
import re
import select
import time
from collections.abc import Callable, Sequence
from collections.abc import Set as AbstractSet
from pathlib import Path

# Named results.  These names are an interface: callers (a consumer's
# launcher, the sweep, operators' scripts) match on them.  Never rename
# one; add new names only after telling the consumers.
RETIRED = "retired"
CGROUP_NOT_EMPTY = "cgroup-not-empty"
CHECKOUT_IN_USE = "checkout-in-use-through-host-path"
MOUNTED_ELSEWHERE = "checkout-mounted-in-another-namespace"
SCAN_INCOMPLETE = "namespace-scan-incomplete"
NAMESPACE_UNREADABLE = "namespace-unreadable"
DELETE_TIMEOUT = "delete-timeout"
DELETE_REFUSED = "delete-refused"
NOT_PLACED = "slot-not-unit-proof-placed"
#: A refusal from a check outside the unit-proof steps (a lock, a journal, a
#: preflight); transient, so the sweep re-attempts and counts it (#2392 F6).
REFUSED_BEFORE_PROOF = "refused-before-proof"
TEARDOWN_STUCK = "teardown-stuck"
#: A state outside the unit-proof teardown's proof (a checkout whose Git
#: registration is gone, unexpected entries in the fenced slot, a leftover
#: fenced path it cannot prove to be an empty mount point): everything is
#: kept for a person; never swept (#2392 seat P1-2).
OUTSIDE_PROOF = "outside-proof-retained"
#: A supervised step's helper did not finish within its deadline (#2392 seat
#: B6; told to consumers with the seat diff): the kill step, and the unmount or
#: any mount operation. The namespace pass and the delete keep their names
#: (namespace-scan-incomplete, delete-timeout).
KILL_TIMEOUT = "kill-timeout"
UNMOUNT_TIMEOUT = "unmount-timeout"
#: Bound on the whole unmount step (each privileged call and mount-table read in it).
UNMOUNT_STEP_SECONDS = 30.0
#: Margin a supervised step adds to its own bound before its child is killed.
STEP_MARGIN_SECONDS = 5.0

RESULT_NAMES = (
    RETIRED,
    CGROUP_NOT_EMPTY,
    CHECKOUT_IN_USE,
    MOUNTED_ELSEWHERE,
    SCAN_INCOMPLETE,
    NAMESPACE_UNREADABLE,
    DELETE_TIMEOUT,
    DELETE_REFUSED,
    NOT_PLACED,
    TEARDOWN_STUCK,
    REFUSED_BEFORE_PROOF,
    OUTSIDE_PROOF,
    KILL_TIMEOUT,
    UNMOUNT_TIMEOUT,
)

#: Results the sweep re-attempts.  ``slot-not-unit-proof-placed`` is not
#: transient (the slot needs the ordinary removal path), so it is never
#: swept.
SWEEPABLE_RESULTS = frozenset(
    {
        CGROUP_NOT_EMPTY,
        CHECKOUT_IN_USE,
        MOUNTED_ELSEWHERE,
        SCAN_INCOMPLETE,
        NAMESPACE_UNREADABLE,
        DELETE_TIMEOUT,
        DELETE_REFUSED,
        REFUSED_BEFORE_PROOF,
        KILL_TIMEOUT,
        UNMOUNT_TIMEOUT,
    }
)

#: Text every result carries while validation boxes do not yet run under
#: ``validate-<slot>.slice`` (the consumer's ``--slice`` adoption is the named
#: dependency): the reports then show how often the kill was skipped.
SLICE_ABSENT_NOTE = "slice-absent: kill skipped"

#: Same-UID processes whose namespace link the kernel refuses to show (they
#: made themselves non-dumpable) are REFUSED by default (#2392 seat F5,
#: the lead 2026-11-28 4:02 AM ET: option (a)): nothing positively shows that
#: such a namespace lacks the checkout, and a name alone (``comm``, settable
#: with prctl PR_SET_NAME) proves nothing. An operator may accept, by name on
#: the command line, only these processes, and each accepted one must ALSO
#: sit in its expected cgroup role and have started before the slot was
#: created; every accepted one is echoed on the result line. Any other
#: unreadable process is ``namespace-unreadable:<comm>`` and deletes nothing.
#: An accepted process is an operator-accepted exception within these bounds,
#: never proved absence (#2392 seat S5).
ACCEPTABLE_UNREADABLE_ROLES: dict[str, re.Pattern[str]] = {
    # The user's service manager and its PAM helper: the manager's init.scope.
    "systemd": re.compile(r"/user@\d+\.service/init\.scope$"),
    "(sd-pam)": re.compile(r"/user@\d+\.service/init\.scope$"),
    # A login's privilege-separated sshd: its session scope.
    "sshd": re.compile(r"/session-[^/]+\.scope$"),
    "sshd-session": re.compile(r"/session-[^/]+\.scope$"),
    # gnome-keyring-daemon (its 15-character comm; the lead, 2026-11-28 9:48 AM
    # ET): a login's session scope (started by PAM), or its own service under
    # the user manager's app.slice -- the gnome-keyring-daemon unit, or the
    # D-Bus activation of org.freedesktop.secrets. Like every entry here, this
    # is an OPERATOR-ACCEPTED exception (#2392 seat S5): the bounds (named on
    # the command line, this cgroup role, started before the slot was
    # created, echoed on the result line) narrow it, but they do not prove
    # that the process's namespace lacks the checkout -- a process older than
    # the slot can still copy a namespace after the bind exists and make that
    # copy private. Accepting it is the operator's assumption, not a proof.
    "gnome-keyring-d": re.compile(
        r"(?:/session-[^/]+\.scope"
        r"|/user@\d+\.service/app\.slice/(?:[^/]+\.slice/)*"
        r"(?:gnome-keyring-daemon\.service|dbus-[^/]*org\.freedesktop\.secrets@\d+\.service))$"
    ),
}


def _unified_cgroup(pid_dir: Path) -> str | None:
    """The process's cgroup v2 path (``0::/...``), or None when unreadable."""

    try:
        text = (pid_dir / "cgroup").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    for line in text.splitlines():
        if line.startswith("0::"):
            return line[3:]
    return None


def _start_epoch(pid_dir: Path, proc_root: Path) -> float | None:
    """The process's start time in epoch seconds (``stat`` field 22 + ``btime``)."""

    try:
        stat_text = (pid_dir / "stat").read_text(encoding="utf-8", errors="replace")
        fields = stat_text[stat_text.rindex(")") + 2 :].split()
        ticks = int(fields[19])
        btime = next(
            int(line.split()[1])
            for line in (proc_root / "stat").read_text(encoding="ascii").splitlines()
            if line.startswith("btime ")
        )
    except (OSError, ValueError, IndexError, StopIteration):
        return None
    return btime + ticks / os.sysconf("SC_CLK_TCK")


def unreadable_acceptance(
    pid_dir: Path,
    comm: str,
    accept: AbstractSet[str],
    slot_created_epoch: float | None,
    proc_root: Path,
) -> tuple[bool, str]:
    """``(accepted, cgroup-or-reason)`` for one unreadable process (#2392 F5)."""

    if comm not in accept:
        return False, "not accepted on the command line"
    pattern = ACCEPTABLE_UNREADABLE_ROLES.get(comm)
    if pattern is None:
        return False, "no cgroup role is known for it"
    cgroup = _unified_cgroup(pid_dir)
    if cgroup is None or not pattern.search(cgroup):
        return False, f"cgroup {cgroup!r} is not its expected role"
    started = _start_epoch(pid_dir, proc_root)
    if started is None or slot_created_epoch is None or started >= slot_created_epoch:
        return False, "it did not provably start before the slot was created"
    return True, cgroup


#: Bound on the wait for an empty slice after ``cgroup.kill``.  SIGKILL is
#: delivered at once; only a task in uninterruptible sleep (``D``) outlives
#: it, and that is what ``cgroup-not-empty`` names.
EMPTY_WAIT_SECONDS = 60.0
#: Re-read ``cgroup.events`` at least this often while waiting: kernfs does
#: not always wake a poller when the service manager removes the cgroup
#: right after it empties (measured on the 2026-11-27 probes).
EMPTY_WAIT_BACKSTOP_SECONDS = 0.5
#: Hard bound on the one namespace pass.  Measured 0.64 s for 5,941
#: processes, 1,605 same-UID, 141 namespaces at load1 182 (2026-11-27).
NAMESPACE_SCAN_SECONDS = 10.0
#: A slot whose sweep fails this many times in a row is ``teardown-stuck``
#: and left for a person.
SWEEP_ATTEMPT_LIMIT = 3

_SLICE_UNIT_RE = re.compile(r"^[A-Za-z0-9_.:]+(?:-[A-Za-z0-9_.:]+)*\.slice$")


class UnitProofError(Exception):
    """A unit-proof step ended in a named result other than ``retired``."""

    def __init__(self, result: str, detail: str) -> None:
        super().__init__(f"{result}: {detail}")
        self.result = result
        self.detail = detail


def slice_relative_path(slice_name: str) -> Path:
    """The cgroup path of a systemd slice below its manager's root.

    systemd nests slices by dash: ``a-b-c.slice`` lives at
    ``a.slice/a-b.slice/a-b-c.slice``.  Derived, never searched, so the
    lookup costs a constant number of path operations whatever the size of
    the cgroup tree.
    """

    if not _SLICE_UNIT_RE.match(slice_name):
        raise UnitProofError(NOT_PLACED, f"not a plain systemd slice name: {slice_name!r}")
    stem = slice_name[: -len(".slice")]
    parts = stem.split("-")
    return Path(*(f"{'-'.join(parts[: index + 1])}.slice" for index in range(len(parts))))


def slice_cgroup_dir(
    slice_name: str,
    *,
    uid: int | None = None,
    cgroup_root: Path = Path("/sys/fs/cgroup"),
) -> Path:
    """The slice's cgroup directory under the user's service manager.

    Validation boxes are user units (``systemd-run --user --slice=...``), so
    the slice lives below ``user@<uid>.service``.
    """

    owner = os.getuid() if uid is None else uid
    manager = cgroup_root / "user.slice" / f"user-{owner}.slice" / f"user@{owner}.service"
    return manager / slice_relative_path(slice_name)


@dataclasses.dataclass
class KillResult:
    """What step 1 found and did; ``state`` is never ``"not-empty"`` on return."""

    state: str  # "absent", "empty" or "killed"
    seconds: float


def _populated(events_text: str) -> str | None:
    for line in events_text.splitlines():
        fields = line.split()
        if len(fields) >= 2 and fields[0] == "populated":
            return fields[1]
    return None


#: Bounds on the diagnostic listing of remaining tasks (#2392 F4): it runs
#: after the wait's deadline, so it visits at most this many cgroups and
#: tasks, within this many seconds, and says when it stopped early.
REMAINING_TASKS_CGROUPS = 256
REMAINING_TASKS_LIMIT = 32
REMAINING_TASKS_SECONDS = 2.0
#: Bytes of one cgroup.procs read for the listing (#2392 seat F4).
REMAINING_TASKS_PROCS_BYTES = 64 * 1024
#: Entries read from one cgroup directory listing (#2392 seat F4).
REMAINING_TASKS_ENTRIES = 4096


def _remaining_tasks(
    cgroup_dir: Path, clock: Callable[[], float] = time.monotonic
) -> list[str]:
    """``pid:state:comm`` of tasks still in the subtree, bounded, for the result text."""

    found: list[str] = []
    started = clock()
    pending = [cgroup_dir]
    visited = 0

    def spent() -> bool:
        return visited >= REMAINING_TASKS_CGROUPS or clock() - started > REMAINING_TASKS_SECONDS

    # #2392 seat F4: every loop below checks the cap and the deadline per
    # entry (directory entries streamed, cgroup.procs read to a byte bound),
    # never after consuming a whole listing. A blocking read itself is not
    # interruptible in-process: the wall bound is the supervisor's (seat B6),
    # which runs this step in a killable child.
    while pending:
        if spent():
            found.append("(listing stopped at its bound)")
            return found
        directory = pending.pop()
        visited += 1
        try:
            with os.scandir(directory) as entries:
                for scanned, entry in enumerate(entries):
                    # A count bound per listing (no clock read per entry):
                    # the work is bounded even in a huge cgroup directory.
                    if len(pending) >= REMAINING_TASKS_CGROUPS or scanned >= REMAINING_TASKS_ENTRIES:
                        break
                    if entry.is_dir(follow_symlinks=False):
                        pending.append(Path(entry.path))
        except OSError:
            pass
        try:
            with open(directory / "cgroup.procs", "rb") as handle:
                pids = handle.read(REMAINING_TASKS_PROCS_BYTES).decode("ascii", "replace").split()
        except OSError:
            continue
        for pid in pids:
            if spent():
                found.append("(listing stopped at its bound)")
                return found
            if len(found) >= REMAINING_TASKS_LIMIT:
                found.append("(more tasks not listed)")
                return found
            try:
                stat_text = Path(f"/proc/{pid}/stat").read_text(
                    encoding="utf-8", errors="replace"
                )
                comm = stat_text[stat_text.index("(") + 1 : stat_text.rindex(")")]
                state = stat_text[stat_text.rindex(")") + 2 :].split(" ", 1)[0]
            except (OSError, ValueError):
                comm, state = "?", "?"
            found.append(f"{pid}:{state}:{comm}")
    return found


def kill_and_wait_empty(
    cgroup_dir: Path,
    *,
    bound_seconds: float = EMPTY_WAIT_SECONDS,
    backstop_seconds: float = EMPTY_WAIT_BACKSTOP_SECONDS,
    clock: Callable[[], float] = time.monotonic,
    unified: bool | None = None,
) -> KillResult:
    """Step 1: kill the slice and wait, bounded, until it is empty.

    Raises ``UnitProofError(cgroup-not-empty)`` when the bound passes with
    tasks left (listed with their states), or when the hierarchy is not a
    unified cgroup2 one, where an absent directory proves nothing.
    """

    start = clock()
    if unified is None:
        unified = Path("/sys/fs/cgroup/cgroup.controllers").is_file()
    try:
        events_fd = os.open(cgroup_dir / "cgroup.events", os.O_RDONLY | os.O_CLOEXEC)
    except FileNotFoundError:
        if not unified:
            raise UnitProofError(
                CGROUP_NOT_EMPTY,
                f"{cgroup_dir} is absent and the host is not on a unified cgroup2 "
                "hierarchy, so its absence proves nothing",
            ) from None
        return KillResult("absent", round(clock() - start, 3))
    except OSError as exc:
        raise UnitProofError(CGROUP_NOT_EMPTY, f"cannot open {cgroup_dir}/cgroup.events: {exc}") from exc
    try:
        try:
            text = os.pread(events_fd, 4096, 0).decode("ascii", errors="replace")
        except OSError as exc:
            if exc.errno in (errno.ENODEV, errno.ENOENT):
                return KillResult("absent", round(clock() - start, 3))
            raise UnitProofError(CGROUP_NOT_EMPTY, f"cannot read {cgroup_dir}/cgroup.events: {exc}") from exc
        if _populated(text) == "0":
            return KillResult("empty", round(clock() - start, 3))
        try:
            with open(cgroup_dir / "cgroup.kill", "w", encoding="ascii") as handle:
                handle.write("1")
        except OSError as exc:
            if exc.errno in (errno.ENOENT, errno.ENODEV) and not cgroup_dir.exists():
                # Removed between the read and the kill: a populated cgroup
                # cannot be removed, so it emptied first.
                return KillResult("absent", round(clock() - start, 3))
            raise UnitProofError(CGROUP_NOT_EMPTY, f"cannot write {cgroup_dir}/cgroup.kill: {exc}") from exc
        poller = select.poll()
        poller.register(events_fd, select.POLLPRI | select.POLLERR)
        while True:
            try:
                text = os.pread(events_fd, 4096, 0).decode("ascii", errors="replace")
            except OSError as exc:
                if exc.errno in (errno.ENODEV, errno.ENOENT):
                    # Removed after emptying: a populated cgroup cannot be
                    # removed, so removal is proof of empty.
                    return KillResult("killed", round(clock() - start, 3))
                raise UnitProofError(CGROUP_NOT_EMPTY, f"cannot read {cgroup_dir}/cgroup.events: {exc}") from exc
            if _populated(text) == "0":
                return KillResult("killed", round(clock() - start, 3))
            if not (cgroup_dir / "cgroup.events").exists():
                return KillResult("killed", round(clock() - start, 3))
            left = bound_seconds - (clock() - start)
            if left <= 0:
                tasks = _remaining_tasks(cgroup_dir, clock)
                raise UnitProofError(
                    CGROUP_NOT_EMPTY,
                    f"{cgroup_dir} still populated {bound_seconds:g}s after cgroup.kill; "
                    f"remaining tasks (pid:state:comm): {', '.join(tasks) or 'unlisted'}",
                )
            poller.poll(max(1, int(min(left, backstop_seconds) * 1000)))
    finally:
        os.close(events_fd)


# --------------------------------------------------------------- namespaces


def _escape_mountinfo(path: str) -> str:
    """Escape ``path`` the way the kernel renders mountinfo fields."""

    return (
        path.replace("\\", "\\134")
        .replace(" ", "\\040")
        .replace("\t", "\\011")
        .replace("\n", "\\012")
    )


@dataclasses.dataclass
class NamespaceScan:
    """Outcome of the one namespace pass (step 3)."""

    complete: bool
    seconds: float
    processes_seen: int
    same_uid: int
    namespaces: int
    holders: list[str]
    #: Every same-UID process whose namespace link was refused, as
    #: ``pid:comm:argv0``; always reported.
    unreadable: list[str]
    #: The unreadable processes NOT accepted: ``(pid, comm, why)`` (#2392 F5).
    unreadable_refused: list[tuple[str, str, str]] = dataclasses.field(default_factory=list)
    #: Evidence that could not be read for a reason other than exit (#2392
    #: F5); any entry makes the pass incomplete.
    unknown: list[str] = dataclasses.field(default_factory=list)
    #: The unreadable processes the operator accepted, as ``pid:comm:cgroup``.
    accepted: list[str] = dataclasses.field(default_factory=list)

    def describe(self) -> str:
        """One line for a refusal: namespaces, processes, time, unreadable PIDs."""

        unknown = f"; unknown evidence: {'; '.join(self.unknown[:8])}" if self.unknown else ""
        return (
            f"{self.namespaces} namespaces of {self.same_uid} same-UID processes "
            f"({self.processes_seen} seen) in {self.seconds:.3f}s; "
            f"unreadable: {', '.join(self.unreadable) or 'none'}{unknown}"
        )


def _comm_and_argv0(pid_dir: Path) -> tuple[str, str]:
    try:
        comm = (pid_dir / "comm").read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        comm = "?"
    try:
        raw = (pid_dir / "cmdline").read_bytes()
    except OSError:
        raw = b""
    argv0 = raw.split(b"\0", 1)[0].decode("utf-8", errors="replace")
    return comm, argv0


def _matching_mounts(data: bytes, device: bytes, root: bytes) -> list[str]:
    """Mount points in one ``mountinfo`` text that show ``root`` of ``device``.

    A mount of the subvolume itself or of any directory inside it counts.
    The byte filter keeps the common case (no match) to one substring
    search per namespace.
    """

    if root not in data:
        return []
    found: list[str] = []
    for line in data.split(b"\n"):
        fields = line.split(b" ", 5)
        if len(fields) < 5 or fields[2] != device:
            continue
        shown = fields[3]
        if shown == root or shown.startswith(root + b"/"):
            found.append(fields[4].decode("utf-8", errors="replace"))
    return found


#: Bound on one namespace's mount table (#2392 F4); larger is incomplete.
MOUNTINFO_BYTES_LIMIT = 64 * 1024 * 1024


def _process_gone_or_zombie(pid_dir: Path) -> bool:
    """True when the process left no namespaces: gone, or a zombie (state Z or X)."""

    try:
        text = (pid_dir / "stat").read_text(encoding="utf-8", errors="replace")
    except FileNotFoundError:
        return True
    except OSError:
        return False
    try:
        return text[text.rindex(")") + 2 :].split(" ", 1)[0] in {"Z", "X"}
    except ValueError:
        return False


def scan_namespaces_for_mount(
    device: str,
    root: str,
    *,
    uid: int | None = None,
    proc_root: Path = Path("/proc"),
    bound_seconds: float = NAMESPACE_SCAN_SECONDS,
    clock: Callable[[], float] = time.monotonic,
    accept: AbstractSet[str] = frozenset(),
    slot_created_epoch: float | None = None,
) -> NamespaceScan:
    """Step 3: one bounded pass over the same-UID mount namespaces.

    ``device`` is the ``MAJOR:MINOR`` and ``root`` the subvolume path that
    the checkout's host bind showed (fields 3 and 4 of its mountinfo line).
    The pass streams /proc, visits each process once, reads each
    distinct namespace's mount table once (bounded in size), and stops at
    the bound with ``complete=False``.  It never repeats.

    Unknown evidence is never read as absence (#2392 F5): a process that
    cannot be inspected for a reason other than having exited, or a
    namespace whose table could not be read while its process still exists,
    makes the pass incomplete and is listed in ``unknown``. The deadline is
    checked once more before a complete result is returned.
    """

    owner = os.getuid() if uid is None else uid
    start = clock()
    device_b = device.encode()
    root_b = _escape_mountinfo(root).encode("utf-8", errors="surrogateescape")
    seen_namespaces: set[str] = set()
    unread_namespaces: dict[str, str] = {}
    holders: list[str] = []
    unreadable: list[str] = []
    refused: list[tuple[str, str, str]] = []
    accepted: list[str] = []
    unknown: list[str] = []
    same_uid = 0
    visited = 0

    def result(complete: bool) -> NamespaceScan:
        evidence_unknown = unknown + [
            f"namespace {namespace} (pid {pid}): mount table unreadable"
            for namespace, pid in unread_namespaces.items()
        ]
        done = complete and not evidence_unknown and clock() - start <= bound_seconds
        return NamespaceScan(
            done, round(clock() - start, 3), visited, same_uid,
            len(seen_namespaces), holders, unreadable, refused, evidence_unknown,
            accepted,
        )

    def scan_pid(pid: int) -> None:
        nonlocal same_uid
        pid_dir = proc_root / str(pid)
        try:
            if os.stat(pid_dir).st_uid != owner:
                return
        except FileNotFoundError:
            return  # exited
        except OSError as exc:
            unknown.append(f"pid {pid}: stat {exc.strerror}")
            return
        same_uid += 1
        try:
            namespace = os.readlink(pid_dir / "ns" / "mnt")
        except FileNotFoundError:
            if not _process_gone_or_zombie(pid_dir):
                unknown.append(f"pid {pid}: no namespace link but not exited")
            return
        except PermissionError:
            comm, argv0 = _comm_and_argv0(pid_dir)
            unreadable.append(f"{pid}:{comm}:{argv0}")
            ok, detail = unreadable_acceptance(
                pid_dir, comm, accept, slot_created_epoch, proc_root
            )
            if ok:
                accepted.append(f"{pid}:{comm}:{detail}")
            else:
                refused.append((str(pid), comm, detail))
            return
        except OSError as exc:
            unknown.append(f"pid {pid}: readlink {exc.strerror}")
            return
        if namespace in seen_namespaces:
            return
        try:
            with open(pid_dir / "mountinfo", "rb") as handle:
                data = handle.read(MOUNTINFO_BYTES_LIMIT + 1)
        except OSError:
            if _process_gone_or_zombie(pid_dir):
                return  # exited after its link was read
            unread_namespaces.setdefault(namespace, str(pid))
            return
        if len(data) > MOUNTINFO_BYTES_LIMIT:
            unknown.append(f"namespace {namespace} (pid {pid}): mount table over its size bound")
            return
        seen_namespaces.add(namespace)
        unread_namespaces.pop(namespace, None)
        for mount_point in _matching_mounts(data, device_b, root_b):
            holders.append(f"{namespace} (pid {pid}) at {mount_point}")

    # #2392 seat F4: /proc is streamed and the deadline checked per entry,
    # never after listing (and sorting) every PID first. A blocking read of
    # one process's files is not interruptible: the deadline is checked
    # between bounded operations, and incomplete evidence refuses.
    try:
        listing = os.scandir(proc_root)
    except OSError as exc:
        unknown.append(f"{proc_root}: {exc.strerror}")
        return result(False)
    with listing:
        for entry in listing:
            if clock() - start > bound_seconds:
                return result(False)
            if not entry.name.isdigit():
                continue
            visited += 1
            scan_pid(int(entry.name))
    return result(True)


def namespace_scan_problem(scan: NamespaceScan) -> tuple[str, str] | None:
    """The delete step's decision on the one namespace pass: None (no other namespace
    holds the subvolume and every namespace was read or accepted), or the named result
    and its detail. Incomplete evidence, any holder, or any unreadable process that was
    not accepted refuses; nothing here reads unknown evidence as absence."""

    if not scan.complete:
        return (
            SCAN_INCOMPLETE,
            (
                "the one namespace pass could not read all of its evidence: "
                if scan.unknown
                else f"the one namespace pass passed its {NAMESPACE_SCAN_SECONDS:g}s bound after "
            )
            + scan.describe(),
        )
    if scan.holders:
        return (
            MOUNTED_ELSEWHERE,
            "the subvolume is still mounted in " + "; ".join(scan.holders[:8])
            + f" ({scan.describe()})",
        )
    if scan.unreadable_refused:
        pid, comm, why = scan.unreadable_refused[0]
        return (
            f"{NAMESPACE_UNREADABLE}:{comm}",
            f"same-UID process {pid} ({comm}) hides its mount namespace and is "
            f"not accepted ({why}); unreadable: " + ", ".join(scan.unreadable),
        )
    return None


# ------------------------------------------------------------- sweep state


def teardown_state_dir(control: Path) -> Path:
    """Directory of per-slot teardown results for one control directory.

    Host-local and outside the control directory on purpose: readers of the
    control directory (including older pinned wrkslots readers) treat an
    unknown directory there as an unregistered slot, and the per-slot
    ``slot-state`` home would make removal run its live-use process scan.
    ``$XDG_STATE_HOME/wrkslots/validate-teardowns/<project key>/``, one file
    per slot, where the key is a digest of the resolved control path.
    """

    base = Path.home() / ".local" / "state"
    state_home = os.environ.get("XDG_STATE_HOME")
    if state_home:
        # A relative XDG_STATE_HOME is invalid per the specification.
        candidate = Path(state_home).expanduser()
        if candidate.is_absolute():
            base = candidate
    key = hashlib.sha256(os.fsencode(str(control.resolve()))).hexdigest()[:16]
    return base / "wrkslots" / "validate-teardowns" / key


def assert_state_dir_outside(control: Path) -> None:
    """Refuse a result directory that overlaps ``control`` (#2392 F7).

    Both paths are resolved (symlinks included) before the comparison, so an
    ``XDG_STATE_HOME`` under the control directory, or one that resolves
    there through a symlink, is refused before anything is written.
    """

    state = teardown_state_dir(control).resolve(strict=False)
    resolved_control = control.resolve(strict=False)
    if (
        state == resolved_control
        or resolved_control in state.parents
        or state in resolved_control.parents
    ):
        raise UnitProofError(
            NOT_PLACED,
            f"the unit-proof result directory {state} overlaps the control directory "
            f"{resolved_control}; set XDG_STATE_HOME outside it",
        )


def _state_path(control: Path, slot: str) -> Path:
    if not slot or "/" in slot or slot in {".", ".."}:
        raise ValueError(f"invalid slot name for teardown state: {slot!r}")
    return teardown_state_dir(control) / f"{slot}.json"


def load_teardown_state(control: Path, slot: str) -> dict[str, object] | None:
    """The slot's last stored unit-proof result, or None (absent or unreadable)."""

    try:
        raw = json.loads(_state_path(control, slot).read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, ValueError):
        return None
    return raw if isinstance(raw, dict) else None


def list_teardown_states(control: Path) -> list[dict[str, object]]:
    """Every stored unit-proof result for ``control``, in slot-name order."""

    directory = teardown_state_dir(control)
    try:
        names = sorted(name for name in os.listdir(directory) if name.endswith(".json"))
    except FileNotFoundError:
        return []
    states: list[dict[str, object]] = []
    for name in names:
        state = load_teardown_state(control, name[: -len(".json")])
        if state is not None:
            states.append(state)
    return states


def record_teardown_result(
    control: Path,
    slot: str,
    generation: int,
    result: str,
    detail: str,
    *,
    swept: bool = False,
    now: Callable[[], float] = time.time,
) -> dict[str, object] | None:
    """Store the last named result for ``slot``; ``retired`` clears it.

    ``attempts`` counts consecutive sweep failures, so a failure seen by the
    sweep raises it and a fresh teardown by the launcher starts it at 0.
    """

    assert_state_dir_outside(control)
    path = _state_path(control, slot)
    if result == RETIRED:
        try:
            path.unlink()
        except FileNotFoundError:
            pass
        return None
    previous = load_teardown_state(control, slot)
    attempts = 0
    if swept and previous is not None and previous.get("generation") == generation:
        prior = previous.get("attempts")
        attempts = (prior if isinstance(prior, int) else 0) + 1
    elif swept:
        attempts = 1
    state: dict[str, object] = {
        "schema": 1,
        "slot": slot,
        "generation": generation,
        "result": result,
        "detail": detail[:4000],
        "attempts": attempts,
        "recorded_at": round(now(), 3),
    }
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    temporary.write_text(json.dumps(state, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(temporary, path)
    return state


def sweep_candidates(states: Sequence[dict[str, object]]) -> tuple[list[dict[str, object]], list[dict[str, object]]]:
    """Split stored states into (re-attempt now, stuck) lists."""

    attempt: list[dict[str, object]] = []
    stuck: list[dict[str, object]] = []
    for state in states:
        if state.get("result") not in SWEEPABLE_RESULTS:
            continue
        attempts = state.get("attempts")
        if isinstance(attempts, int) and attempts >= SWEEP_ATTEMPT_LIMIT:
            stuck.append(state)
        else:
            attempt.append(state)
    return attempt, stuck
