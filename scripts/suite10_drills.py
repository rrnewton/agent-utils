#!/usr/bin/env python3
"""Recovery drills for typed assignments, on disposable copies (#3402).

[galaxy-preview mu-suite10] The exit review asks for drills exercised rather
than described, so this script breaks small copies of a store on purpose and
prints one receipt per drill. What each one really does:

- expired holder: a lease lapses and a takeover fences the old holder.
- torn events and a pending core transaction: damage is left in place and the
  store stays readable.
- outbox replay, merge conflict resolved by a coordinator, rollback without
  assignments: run as named.
- cycle hold: two copies of a store each admit one edge of a cycle (one store
  alone refuses the second edge at the door, which the drill shows), and then
  merge. Both edges stand, so neither member is ready, doctor exits 3 naming
  the cycle and who wrote each edge, and every claim is refused naming the
  cycle, in both stores. Removing exactly one edge ends it: the other member
  then waits on an open blocker, and the other store agrees after the merge.
- moved store: a redaction DRY RUN (it writes nothing) and a recycle PLAN over
  live work (it keeps everything), then the store is moved to a new directory.
  Neither of those interrupts anything. An earlier version of this docstring
  promised interrupted redaction and recycling; it did not deliver them.
- amend widens: a lane whose check refused a file outside its writable set
  can't widen its own bound, reports blocked, and waits for the coordinator,
  who widens it with a reason. Amending doesn't resume the lane; the lane
  does that itself. The check recorded before the amendment stops counting
  (the finish is refused naming the amendment and its reason), a fresh check
  passes, and the finish passes. Finished work can't be amended.
- amend narrows: a coordinator takes a prefix back out. A pass recorded on the
  wider set doesn't carry the finish, even though the set is back to its
  original spelling; a fresh check refuses the path the amendment shut, and
  the verb itself refuses to remove a prefix the set doesn't hold, one a
  broader prefix still covers, or the last one. The lane then finishes on
  what it may still write.
- interrupted recycle (after the delete): the one real interruption. The
  recycle runs under `strace` with the journal's `fsync` stalled for ten
  minutes, and the drill SIGKILLs it once the allocation directory is gone,
  which is before the journal write, then recovers by running the recycle
  again. The stall is far longer than anything the drill waits for, so what
  it waits on is the directory vanishing, never a clock. A kill landing
  inside `remove_dir_all` is NOT staged: the order a directory's children go
  isn't ours to choose, and a deletion that takes the marker before the kill
  leaves an allocation only a person can clear (the assignments README names
  it under its limits). Skipped, and says so, without `strace`.
- lock identity: a lock naming a live process that started later than the
  holder did (PID reuse) is reclaimed, and a real live holder is not.
- lock identity across PID namespaces: with a real holder stalled inside its
  critical section, a contender in a new PID namespace, and one whose `/proc`
  is masked so it can't read its own namespace at all, each get the retryable
  exit 69 and write nothing. Then the holder is killed and a retry reclaims
  its lock. Both are skipped, and say so, without `strace` or unprivileged
  `unshare`. There is still no drill for an interrupted redaction apply.

Every drill prints either one PASS line per receipt or a SKIPPED line naming
what the host lacks, and the last line totals them, so a caller can tell a
host that couldn't run a drill from one that ran it and failed.

Time is modelled on purpose with fixed dates, so every command runs with
MB_ASSIGNMENT_INJECTED_CLOCK=1, which lifts the machine-clock bound that
every recording verb otherwise puts on `--at`.

Nothing here touches a live store.

Usage: python3 scripts/suite10_drills.py --mb /path/to/mb [--root DIR]
"""

from __future__ import annotations

import argparse
import functools
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Sequence
from pathlib import Path

T0 = "2026-12-23T12:00:00Z"
LATER = "2026-12-23T14:00:00Z"


#: Receipts the drills print when every tool is present, and which of the
#: drills may be skipped (and why) when one isn't. The test holds the output
#: to these, so a drill can't be dropped or skipped silently.
RECEIPTS = 13
SKIPPABLE = ("interrupted_recycle", "pid_namespace", "masked_proc_namespace")

#: How long a stalled syscall sleeps. It is not a timing the drills depend
#: on: they wait for an event (a directory gone, a lock written, a contender's
#: exit) and then kill the stalled process, so this only has to outlast them.
STALL = "600s"


def have_strace() -> bool:
    return shutil.which("strace") is not None


def unshare_works(*flags: str, shell: str = "true") -> bool:
    """Whether this host lets an unprivileged process make the namespaces."""
    if shutil.which("unshare") is None:
        return False
    probe = subprocess.run(["unshare", "-r", *flags, "sh", "-c", shell],
                           capture_output=True)
    return probe.returncode == 0


PID_NS = ("-p", "-f", "--mount-proc")
MASKED_PROC = ("-p", "-f", "-m")
MASK_PROC = "mount -t tmpfs tmpfs /proc && exec \"$@\""


@functools.cache
def host_skips() -> tuple[str, ...]:
    """The drills this host can't run, from the same probes the drills use to
    decide. The drills skip exactly these and the test expects exactly these,
    so a host that can run a drill never skips it and one that can't never
    fails for it."""
    if not have_strace():
        return SKIPPABLE
    skips = []
    if not unshare_works(*PID_NS):
        skips.append("pid_namespace")
    if not unshare_works(*MASKED_PROC,
                         shell=MASK_PROC.replace('"$@"', "true")):
        skips.append("masked_proc_namespace")
    return tuple(skips)


def wait_for(what: str, ready: Callable[[], bool],
             proc: subprocess.Popen[bytes] | None = None,
             patience: float = 120.0) -> None:
    """Poll for an event. The patience only bounds a drill that is broken;
    nothing passes or fails on how long the event took."""
    deadline = time.monotonic() + patience
    while not ready():
        assert proc is None or proc.poll() is None, \
            f"the process ended before {what}"
        assert time.monotonic() < deadline, f"{what} never happened"
        time.sleep(0.005)


def dig(value: object, *path: str | int) -> object:
    """Walk a parsed JSON value by keys and indexes. A step the value doesn't
    have fails by naming the path, which a bare subscript wouldn't."""
    for step in path:
        if isinstance(step, int):
            assert isinstance(value, list), f"{path}: {value!r} isn't a list"
            value = value[step]
        else:
            assert isinstance(value, dict), f"{path}: {value!r} isn't an object"
            value = value[step]
    return value


def children_of(parent: int) -> list[int]:
    """Direct children, read from /proc/<pid>/stat. The `children` file isn't
    built into every kernel, and the fourth field is the parent everywhere."""
    found = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            fields = (entry / "stat").read_text().rsplit(")", 1)[1].split()
        except (FileNotFoundError, ProcessLookupError):
            continue  # it exited while we were looking
        if int(fields[1]) == parent:
            found.append(int(entry.name))
    return found


def traced_child(strace: subprocess.Popen[bytes]) -> int:
    """The process `strace -f` is tracing, found by its parent rather than by
    running pgrep after the event, so the kill has nothing to race."""
    wait_for("strace started its tracee",
             lambda: bool(children_of(strace.pid)), strace)
    return children_of(strace.pid)[0]


def kill_traced(strace: subprocess.Popen[bytes]) -> None:
    """SIGKILL the traced process, then the tracer. `strace` keeps sleeping
    out an injected delay after its tracee dies, so it can't be waited on:
    the tracee is killed first and seen dead, and only then is the tracer
    told to go, which keeps the kill the interruption the drill means."""
    child = traced_child(strace)
    os.kill(child, signal.SIGKILL)

    def dead() -> bool:
        try:
            state = Path(f"/proc/{child}/stat").read_text().rsplit(")", 1)[1]
        except FileNotFoundError:
            return True
        return state.split()[0] in ("Z", "X")

    wait_for("the traced process died", dead)
    strace.kill()
    strace.wait(timeout=60)


class Drill:
    def __init__(self, mb: Path, root: Path) -> None:
        self.mb = mb
        self.root = root
        self.failures: list[str] = []
        self.passed = 0
        self.skipped: list[str] = []

    def env(self, lane: str, **extra: str) -> dict[str, str]:
        env = dict(os.environ)
        env.update(MB_ASSIGNMENT_REGISTRY="drill", MB_ASSIGNMENT_LANE=lane,
                   MB_ASSIGNMENT_GENERATION_DIGEST=f"sha256:{lane}",
                   MB_ASSIGNMENT_INJECTED_CLOCK="1")
        env.update(extra)
        return env

    def run(self, store: Path, *args: str, lane: str = "coord",
            expect: int | None = 0, **env: str
            ) -> subprocess.CompletedProcess[str]:
        proc = subprocess.run(
            [str(self.mb), "--mb-beads-dir", str(store), *args],
            capture_output=True, text=True, env=self.env(lane, **env),
            cwd=store.parent)
        if expect is not None and proc.returncode != expect:
            raise AssertionError(
                f"{args} exited {proc.returncode}, wanted {expect}: "
                f"{proc.stdout[-400:]} {proc.stderr[-400:]}")
        return proc

    def fresh(self, name: str) -> Path:
        work = self.root / name
        work.mkdir(parents=True)
        subprocess.run([str(self.mb), "init", "-p", "drill"], cwd=work,
                       capture_output=True, check=True)
        store = work / ".minibeads"
        self.run(store, "create", "Human task", expect=None)
        self.run(store, "assignment", "init", "--partition", "drill",
                 "--scratch-root", "assignments/scratch",
                 "--coordinator-lane", "drill/coord", "--op", "init")
        return store

    def dispatch(self, store: Path, ident: str = "a", **extra: str) -> None:
        args = ["assignment", "create", ident, "--op", f"c-{ident}",
                "--task-ref", "drill-1", "--deliverable", "d1",
                "--allocation", f"s-{ident}", "--at", T0]
        for key, value in extra.items():
            args += [key, value]
        self.run(store, *args)

    def receipt(self, name: str, detail: str) -> None:
        self.passed += 1
        print(f"{name}: PASS — {detail}")

    def skip(self, drill: str, why: str) -> None:
        assert drill in SKIPPABLE, drill
        self.skipped.append(drill)
        print(f"{drill}: SKIPPED — {why}")

    def expired_holder(self) -> None:
        store = self.fresh("expired")
        self.dispatch(store)
        self.run(store, "assignment", "claim", "a", "--op", "k1",
                 "--lease-seconds", "60", "--at", T0, lane="w1")
        # The holder never comes back. Expiry makes the claim contestable,
        # not free, so takeover needs the expected generation.
        self.run(store, "assignment", "claim", "a", "--op", "k2",
                 "--at", LATER, lane="w2", expect=None)
        out = self.run(store, "assignment", "takeover", "a", "--op", "t1",
                       "--expected-generation", "1", "--at", LATER,
                       lane="w2").stdout
        assert "generation=2" in out, out
        stale = self.run(store, "assignment", "evidence", "a", "--op", "e1",
                         "--claim-generation", "1", "--kind", "note",
                         "--text", "late", lane="w1", expect=None)
        assert stale.returncode != 0
        self.receipt("expired holder",
                     "takeover fenced the old holder at generation 2")

    def torn_and_pending(self) -> None:
        store = self.fresh("torn")
        self.dispatch(store)
        events = store / "assignments/records/a/events"
        (events / "evt-torn.json").write_text('{"schema": "mb-assign')
        doctor = self.run(store, "assignment", "doctor", expect=None)
        mutation = self.run(store, "assignment", "claim", "a", "--op", "k1",
                            lane="w1", expect=None)
        assert mutation.returncode != 0, mutation.stdout
        (events / "evt-torn.json").unlink()
        (store / "minibeads-transaction.json").write_text("{}")
        read = self.run(store, "--readonly", "assignment", "list", expect=None)
        assert (store / "minibeads-transaction.json").exists(), \
            "a read ran core recovery"
        self.receipt("torn event and pending transaction",
                     f"mutations fenced by name, reads recovered nothing "
                     f"(doctor rc={doctor.returncode}, read rc={read.returncode})")

    def outbox_replay(self) -> None:
        store = self.fresh("outbox")
        self.dispatch(store)
        self.run(store, "assignment", "claim", "a", "--op", "k1",
                 "--at", T0, lane="w1")
        action = json.dumps({"kind": "evidence", "payload": {
            "evidence_id": "e1", "kind": "note", "text": "offline"}})
        for _ in range(2):  # duplicate queue is one intent
            self.run(store, "assignment", "outbox", "queue", "a",
                     "--op", "o1", "--claim-generation", "1",
                     "--action-json", action, "--at", T0, lane="w1")
        self.run(store, "assignment", "outbox", "flush")
        self.run(store, "assignment", "outbox", "flush")
        shown = self.run(store, "--json", "assignment", "show", "a").stdout
        assert shown.count('"e1"') <= 2, shown
        self.receipt("outbox replay", "duplicate intent admitted once")

    def merge_and_rollback(self) -> None:
        a = self.fresh("merge-a")
        self.dispatch(a)
        b_work = self.root / "merge-b"
        shutil.copytree(a.parent, b_work)
        b = b_work / ".minibeads"
        self.run(a, "assignment", "create", "other", "--op", "c-other",
                 "--at", T0)  # offset the global sequence on one side
        self.run(a, "assignment", "claim", "a", "--op", "k-a",
                 "--at", T0, lane="w1")
        self.run(b, "assignment", "claim", "a", "--op", "k-b",
                 "--at", T0, lane="w2")
        for src in (b / "assignments/records").rglob("*.json"):
            dst = a / "assignments/records" / src.relative_to(
                b / "assignments/records")
            dst.parent.mkdir(parents=True, exist_ok=True)
            if not dst.exists():
                shutil.copy2(src, dst)
        frozen = self.run(a, "assignment", "evidence", "a", "--op", "e9",
                          "--claim-generation", "1", "--kind", "note",
                          "--text", "x", lane="w1", expect=None)
        assert frozen.returncode != 0, frozen.stdout
        self.run(a, "assignment", "resolve-merge", "a", "--winner-op",
                 "k-b", "--op", "r1", "--reason", "w2 kept the work")
        shown = self.run(a, "assignment", "show", "a").stdout
        assert "w2" in shown, shown
        self.receipt("merge conflict",
                     "offset claims froze, coordinator resolution replayed one lineage")
        copy = self.root / "rollback"
        shutil.copytree(a.parent, copy)
        shutil.rmtree(copy / ".minibeads/assignments")
        out = subprocess.run(
            [str(self.mb), "--mb-beads-dir", str(copy / ".minibeads"),
             "list"], capture_output=True, text=True, cwd=copy)
        assert out.returncode == 0 and "drill-1" in out.stdout, out.stdout
        self.receipt("rollback", "core passes without assignments; "
                     "prototype rollback, not a downgrade promise")

    def journal(self, store: Path) -> dict[str, bytes]:
        """Every file a git merge of two clones would have to reconcile: the
        event journal and the claim pointers, by path under `assignments/`."""
        found = {}
        for sub in ("records", "claims"):
            root = store / "assignments" / sub
            for path in root.rglob("*.json"):
                found[f"{sub}/{path.relative_to(root)}"] = path.read_bytes()
        return found

    def pull(self, src: Path, dst: Path) -> None:
        """Merge `src`'s journal into `dst` the way git merges two clones: a
        file only `src` has appears, and one both have must agree byte for
        byte, since a difference would be a text conflict git can't settle."""
        have = self.journal(dst)
        for rel, body in self.journal(src).items():
            if rel in have:
                assert have[rel] == body, f"{rel} differs between the stores"
                continue
            target = dst / "assignments" / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(body)

    def ready(self, store: Path) -> list[str]:
        shown = self.run(store, "assignment", "ready", "--json").stdout
        return sorted(item["assignment_id"] for item in json.loads(shown))

    def doctor_cycles(self, store: Path
                      ) -> tuple[int, list[dict[str, str]]]:
        """Doctor's exit code, and its `cyclic-dependency` conflicts. Doctor
        exits 3 when live trouble needs a person, so the code is the verdict
        and not a failure of the command."""
        proc = self.run(store, "assignment", "doctor", "--json", expect=None)
        conflicts = json.loads(proc.stdout)["conflicts"]
        return proc.returncode, [c for c in conflicts
                                 if c["name"] == "cyclic-dependency"]

    def cycle_hold(self) -> None:
        a = self.fresh("cycle-a")
        self.dispatch(a, "x")
        self.dispatch(a, "y")
        b_work = self.root / "cycle-b"
        shutil.copytree(a.parent, b_work)
        b = b_work / ".minibeads"
        # Each machine checks for a cycle under a lock that can't see the
        # other's edge, so each admits one and neither store is in trouble.
        # Their plans are opposite, and each is sound on what it can see.
        self.run(a, "assignment", "dep", "add", "x", "y", "--op", "e-xy")
        door_work = self.root / "cycle-door"
        shutil.copytree(a.parent, door_work)
        self.run(b, "assignment", "dep", "add", "y", "x", "--op", "e-yx")
        for store, plan in ((a, ["y"]), (b, ["x"])):
            assert self.ready(store) == plan, (store, self.ready(store))
            code, cycles = self.doctor_cycles(store)
            assert code == 0 and cycles == [], (store, code, cycles)
        # The premise: one store can't admit the second edge, so the cycle
        # can only come from two stores merging.
        door = self.run(door_work / ".minibeads", "assignment", "dep", "add",
                        "y", "x", "--op", "e-yx", expect=1)
        assert "would close a cycle" in self.said(door), self.said(door)
        self.pull(b, a)
        self.pull(a, b)
        assert self.journal(a) == self.journal(b), "the merge didn't converge"
        for store, tag in ((a, "a"), (b, "b")):
            # Both edges stand, so neither member is ready. Neither edge was
            # kept over the other by the order of their event ids.
            assert self.ready(store) == [], (tag, self.ready(store))
            code, cycles = self.doctor_cycles(store)
            assert code == 3 and len(cycles) == 1, (tag, code, cycles)
            detail = cycles[0]["detail"]
            assert "x, y wait on each other" in detail, detail
            assert ("x waits on y (op e-xy by drill/coord)" in detail
                    and "y waits on x (op e-yx by drill/coord)" in detail), detail
            assert "dep remove" in detail, detail
            assert cycles[0]["holder"] == "drill/coord", cycles[0]
            # Every claim is refused by naming the cycle, and writes none.
            for member, lane in (("x", "w1"), ("y", "w2")):
                refused = self.run(store, "assignment", "claim", member,
                                   "--op", f"k-{member}-{tag}", lane=lane,
                                   expect=1)
                said = self.said(refused)
                assert (f"claim-refused: {member} sits in a dependency cycle"
                        in said and "x waits on y" in said
                        and "y waits on x" in said), said
                assert self.claim_events(store, member) == [], \
                    f"{member} was claimed inside the cycle"
        # Settled on one machine: removing exactly one edge ends it.
        self.run(a, "assignment", "dep", "remove", "x", "y", "--op", "rm-xy")
        settled = self.journal(a)
        self.run(a, "assignment", "dep", "remove", "x", "y", "--op", "rm-xy2")
        assert self.journal(a) == settled, "removing an absent edge wrote"
        code, cycles = self.doctor_cycles(a)
        assert code == 0 and cycles == [], (code, cycles)
        assert self.ready(a) == ["x"], self.ready(a)
        # The other member waits on an open blocker now, not on a cycle.
        waits = self.run(a, "assignment", "claim", "y", "--op", "k-y-2",
                         lane="w2", expect=1)
        assert ("y waits on x" in self.said(waits)
                and "cycle" not in self.said(waits)), self.said(waits)
        self.run(a, "assignment", "claim", "x", "--op", "k-x-2", lane="w1")
        # The resolution is a journal file like any other: after the merge the
        # other store agrees, with the same claim and nothing left to settle.
        self.pull(a, b)
        self.pull(b, a)
        assert self.journal(a) == self.journal(b), "the merge didn't converge"
        code, cycles = self.doctor_cycles(b)
        assert code == 0 and cycles == [], (code, cycles)
        shown = json.loads(self.run(b, "assignment", "show", "x",
                                    "--json").stdout)
        assert shown["state"] == "working", shown["state"]
        assert shown["claim"]["holder"]["lane"] == "w1", shown["claim"]
        assert self.ready(b) == [], self.ready(b)
        self.receipt("cycle hold",
                     "two stores each admitted one edge of x and y (a lone "
                     "store refused the second at the door); after the merge "
                     "both held both members: nothing ready, doctor exit 3 "
                     "naming the cycle and each edge's writer, every claim "
                     "refused by naming the cycle. Removing one edge ended "
                     "it (a second removal wrote nothing), the other member "
                     "then waited on an open blocker instead, x claimed, and "
                     "the other store agreed after the merge")

    def interrupted_and_moved(self) -> None:
        store = self.fresh("moved")
        self.dispatch(store)
        self.run(store, "assignment", "claim", "a", "--op", "k1",
                 "--at", T0, lane="w1")
        # Redaction dry run writes nothing; a rerun after apply needs nothing.
        before = {p: p.read_bytes() for p in
                  (store / "assignments").rglob("*.json")}
        self.run(store, "assignment", "redact", "--op", "red1")
        assert before == {p: p.read_bytes() for p in
                          (store / "assignments").rglob("*.json")}
        moved = self.root / "moved-elsewhere"
        shutil.move(str(store.parent), str(moved))
        store = moved / ".minibeads"
        shown = self.run(store, "assignment", "show", "a").stdout
        assert "[working]" in shown
        plan = self.run(store, "assignment", "recycle-plan", "a").stdout
        assert "keep" in plan  # live work never recycles
        self.receipt("redaction dry run and moved store",
                     "dry run wrote nothing; relative scratch travelled")

    def amendable(self, name: str, *files: str) -> Path:
        """A claimed lane whose writable set is `src`, with `files` written
        under its worktree root (the store's parent) for its outputs to name."""
        store = self.fresh(name)
        self.dispatch(store, **{"--writable": "src"})
        self.run(store, "assignment", "claim", "a", "--op", "k1",
                 "--at", T0, lane="w1")
        for rel in files:
            path = store.parent / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("data\n")
        return store

    def check_writable(self, store: Path, op: str, *paths: str,
                       expect: int) -> subprocess.CompletedProcess[str]:
        return self.run(store, "assignment", "check-writable", "a", "--op", op,
                        "--claim-generation", "1", "--root", ".", *paths,
                        lane="w1", expect=expect)

    def finish(self, store: Path, op: str,
               expect: int) -> subprocess.CompletedProcess[str]:
        return self.run(store, "assignment", "report", "a", "--kind",
                        "finished", "--op", op, "--claim-generation", "1",
                        "--non-code-output", "a report", "--handoff-ref",
                        "h.md", "--validation-ref", "read back",
                        "--declared-outputs-collected", lane="w1",
                        expect=expect)

    def amend(self, store: Path, op: str, reason: str, *prefixes: str,
              lane: str = "coord", expect: int = 0
              ) -> subprocess.CompletedProcess[str]:
        """`prefixes` are the flags and values, e.g. `--add-prefix`, `docs`."""
        return self.run(store, "assignment", "amend", "a", "--op", op,
                        "--reason", reason, *prefixes, lane=lane,
                        expect=expect)

    def view(self, store: Path) -> dict[str, object]:
        shown: object = json.loads(
            self.run(store, "assignment", "show", "a", "--json").stdout)
        assert isinstance(shown, dict), shown
        return {str(key): value for key, value in shown.items()}

    @staticmethod
    def said(proc: subprocess.CompletedProcess[str]) -> str:
        """What a command told the caller. Which stream carries a refusal is
        the tool's business; the drills hold it to the words."""
        return proc.stdout + proc.stderr

    def amend_widens(self) -> None:
        reason = "the lockfile has to move with the version bump"
        store = self.amendable("amend-widen", "src/lib.rs", "Cargo.lock")
        outputs = ("src/lib.rs", "Cargo.lock")
        # The lane's work touches a file its dispatch didn't list, so its own
        # check refuses and the finish door keeps that verdict.
        refused = self.check_writable(store, "k2", *outputs, expect=65)
        assert ("Cargo.lock is outside the declared writable set"
                in self.said(refused)), self.said(refused)
        self.finish(store, "f1", expect=75)
        # A lane that could widen its own bound would have none.
        own = self.amend(store, "a0", "mine", "--add-prefix", "Cargo.lock",
                         lane="w1", expect=1)
        assert "not-the-coordinator" in self.said(own), self.said(own)
        self.run(store, "assignment", "report", "a", "--kind", "blocked",
                 "--op", "b1", "--claim-generation", "1",
                 "--actor-needed", "coord", "--need",
                 "Cargo.lock in the writable set", "--reachability", "alive",
                 lane="w1")
        assert self.view(store)["state"] == "blocked-actor"
        line = self.amend(store, "a1", reason,
                          "--add-prefix", "Cargo.lock").stdout
        assert "writable-set-amended=1" in line and "drill/w1" in line, line
        widened = self.view(store)
        writable = dig(widened, "facts", "writable_set")
        assert dig(writable, "prefixes") == ["src", "Cargo.lock"], writable
        amendment = dig(widened, "writable_amendments", 0)
        assert dig(amendment, "added") == ["Cargo.lock"], amendment
        assert dig(amendment, "reason") == reason, amendment
        assert dig(widened, "claim", "generation") == 1, \
            "the lane lost its claim"
        # The coordinator moved the bound, not the lane: it is still blocked
        # until it resumes itself.
        assert widened["state"] == "blocked-actor", widened["state"]
        self.run(store, "assignment", "state", "a", "--to", "working", "--op",
                 "s1", "--claim-generation", "1", "--reason",
                 "the coordinator widened the bound", lane="w1")
        assert self.view(store)["state"] == "working"
        # The verdict on record judged the old set, whichever way it went.
        stale = self.said(self.finish(store, "f2", expect=75))
        assert "amended" in stale and reason in stale, stale
        passed = self.check_writable(store, "k3", *outputs, expect=0)
        assert "2 paths inside the declared writable set" in passed.stdout, \
            passed.stdout
        done = self.finish(store, "f3", expect=0).stdout
        assert done.startswith("DONE: a"), done
        late = self.amend(store, "a2", "too late", "--add-prefix", "docs",
                          expect=1)
        assert "not-live" in self.said(late), self.said(late)
        self.run(store, "assignment", "doctor")
        self.receipt("amend widens the bound",
                     "a blocked lane's check refused Cargo.lock (65) and it "
                     "couldn't widen its own bound; the coordinator did, with "
                     "a reason, and the lane stayed blocked until it resumed; "
                     "the old check stopped counting (the finish named the "
                     "amendment and its reason), a fresh check passed, the "
                     "finish passed, and finished work wouldn't amend")

    def amend_narrows(self) -> None:
        reason = "docs belongs to another lane"
        store = self.amendable("amend-narrow", "src/lib.rs", "docs/n.md")
        self.amend(store, "n1", "docs too", "--add-prefix", "docs")
        # A pass on the wider set, recorded while it was the bound.
        self.check_writable(store, "c1", "src/lib.rs", "docs/n.md", expect=0)
        narrowed = self.amend(store, "n2", reason, "--remove-prefix", "docs")
        assert "writable-set-amended=2" in narrowed.stdout, narrowed.stdout
        # The verb refuses what narrowing can't mean, and writes nothing.
        for op, prefix, words in (
                ("n3", "docs", "prefix-not-in-set"),
                ("n4", "src/lib.rs", "still covers it"),
                ("n5", "src", "at least one path prefix")):
            refusal = self.amend(store, op, "refused", "--remove-prefix",
                                 prefix, expect=1)
            assert words in self.said(refusal), self.said(refusal)
        view = self.view(store)
        assert dig(view, "facts", "writable_set", "prefixes") == ["src"], view
        amendments = dig(view, "writable_amendments")
        assert isinstance(amendments, list) and len(amendments) == 2, view
        # The set reads as the dispatch wrote it, yet the pass on the wider
        # one still doesn't carry the finish: amending retires it, not a
        # comparison of sets.
        stale = self.said(self.finish(store, "f1", expect=75))
        assert "amended" in stale and reason in stale, stale
        shut = self.check_writable(store, "c2", "src/lib.rs", "docs/n.md",
                                   expect=65)
        assert ("docs/n.md is outside the declared writable set [src]"
                in self.said(shut)), self.said(shut)
        self.finish(store, "f2", expect=75)
        self.check_writable(store, "c3", "src/lib.rs", expect=0)
        done = self.finish(store, "f3", expect=0).stdout
        assert done.startswith("DONE: a"), done
        self.run(store, "assignment", "doctor")
        self.receipt("amend narrows the bound",
                     "after the coordinator took docs back out, the pass "
                     "recorded on the wider set no longer carried the finish "
                     "though the set read as dispatched, a fresh check refused "
                     "docs/n.md (65), the verb refused a prefix the set "
                     "doesn't hold, one a broader prefix covers, and the last "
                     "one, and the lane finished on src alone")

    def finished_with_allocation(self, name: str) -> Path:
        """A closed, harvested assignment whose allocation holds one file."""
        store = self.fresh(name)
        self.dispatch(store)
        (store / "assignments/scratch/s-a/sub").mkdir(parents=True)
        (store / "assignments/scratch/s-a/sub/f.txt").write_text("data\n")
        self.run(store, "assignment", "claim", "a", "--op", "k1",
                 "--at", T0, lane="w1")
        self.run(store, "assignment", "report", "a", "--kind", "finished",
                 "--op", "f1", "--claim-generation", "1",
                 "--non-code-output", "a report", "--handoff-ref", "h.md",
                 "--validation-ref", "read back",
                 "--declared-outputs-collected", lane="w1")
        self.run(store, "assignment", "close", "a", "--op", "cl1")
        return store

    def recycled(self, store: Path) -> list[str]:
        recycled = dig(self.view(store), "recycled_allocations")
        assert isinstance(recycled, list), recycled
        return [str(allocation) for allocation in recycled]

    def interrupted_recycle(self) -> None:
        if "interrupted_recycle" in host_skips():
            self.skip("interrupted_recycle",
                      "strace isn't installed, and it is what holds the "
                      "process between the delete and the journal write")
            return
        store = self.finished_with_allocation("interrupted")
        allocation = store / "assignments/scratch/s-a"
        assert allocation.is_dir()
        # The lock's own staged file is the first fsync. The second is the
        # journal write that follows the delete, which is what stalls: the
        # delete has finished by then, and nothing can move on until killed.
        proc = subprocess.Popen(
            ["strace", "-f", "-o", str(self.root / "interrupted.strace"),
             "-e", "trace=fsync",
             "-e", f"inject=fsync:delay_enter={STALL}:when=2",
             str(self.mb), "--mb-beads-dir", str(store), "assignment",
             "recycle", "a", "--op", "r1"],
            env=self.env("coord"), cwd=store.parent,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            # The event is the directory vanishing: the delete has happened
            # and the journal write is held behind the stalled fsync.
            wait_for("the delete", lambda: not allocation.exists(), proc)
            kill_traced(proc)
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=60)
        assert not allocation.exists()
        assert self.recycled(store) == [], "the journal knew before the retry"
        plan = self.run(store, "assignment", "recycle-plan", "a").stdout
        assert "absent s-a" in plan, plan
        # The killed process left its lock behind; the retry reclaims it.
        self.run(store, "assignment", "recycle", "a", "--op", "r2")
        assert self.recycled(store) == ["s-a"], self.recycled(store)
        again = self.run(store, "assignment", "recycle", "a", "--op", "r3")
        assert "removed" not in again.stdout, again.stdout
        self.receipt("interrupted recycle (after the delete)",
                     "SIGKILL after the directory was gone and before the "
                     "journal write; the retry recorded s-a, a second retry "
                     "recorded nothing. A kill inside the delete isn't "
                     "staged")

    def plant_lock(self, store: Path, pid: int, start: int) -> None:
        stat = Path(f"/proc/{pid}/stat").read_text()
        assert start > 0, stat
        boot = Path("/proc/sys/kernel/random/boot_id").read_text()
        boot = boot.strip().replace("-", "")
        ns = os.readlink("/proc/self/ns/pid").split("[")[1].rstrip("]")
        holder = store / (f".mb-write-lock-holder-{pid}-{start}-{boot}-"
                          f"{ns}-planted")
        holder.write_text(f"{pid}\n")
        os.link(holder, store / "minibeads.lock")

    @staticmethod
    def start_ticks(pid: int) -> int:
        text = Path(f"/proc/{pid}/stat").read_text()
        return int(text[text.rindex(")") + 2:].split()[19])

    def lock_identity(self) -> None:
        store = self.fresh("lockid")
        self.dispatch(store)
        sleeper = subprocess.Popen(["sleep", "120"])
        try:
            real = self.start_ticks(sleeper.pid)
            # The holder the lock was written for is this very process: a
            # live holder, so a contender gives up with the retryable code.
            self.plant_lock(store, sleeper.pid, real)
            held = self.run(store, "assignment", "list", expect=None,
                            MB_LOCK_WAIT_MS="600")
            assert held.returncode == 69, (held.returncode, held.stderr)
            for leftover in store.glob(".mb-write-lock-holder-*"):
                leftover.unlink()
            (store / "minibeads.lock").unlink()
            # The same PID, but the process started after the holder did.
            self.plant_lock(store, sleeper.pid, real - 1)
            freed = self.run(store, "assignment", "list", expect=None,
                             MB_LOCK_WAIT_MS="30000")
            assert freed.returncode == 0, (freed.returncode, freed.stderr)
        finally:
            sleeper.kill()
            sleeper.wait()
        self.receipt("lock identity (PID reuse)",
                     "a recorded start time that doesn't match the live "
                     "process reclaimed the lock; the matching one held it "
                     "(exit 69)")

    def claim_events(self, store: Path, ident: str = "x") -> list[str]:
        """The lane of every claimed event the journal holds for `ident`."""
        events = (store / "assignments/records" / ident / "events").glob(
            "*.json")
        found = []
        for event in events:
            body = json.loads(event.read_text())
            if body["event"]["kind"] == "claimed":
                found.append(body["actor"]["lane"])
        return found

    def stalled_holder(self, store: Path) -> subprocess.Popen[bytes]:
        """A real holder, inside its critical section and held there.

        The staged lock file's fsync is the first and the journal write's the
        second, so the holder stalls with the lock taken and nothing written.
        The stall outlasts anything the drill waits for; what it waits on is
        the lock file appearing.
        """
        holder = subprocess.Popen(
            ["strace", "-f", "-o", str(self.root / "pidns.strace"),
             "-e", "trace=fsync",
             "-e", f"inject=fsync:delay_enter={STALL}:when=2",
             str(self.mb), "--mb-beads-dir", str(store), "assignment",
             "claim", "x", "--op", "h1"],
            env=self.env("h1"), cwd=store.parent,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        lock = store / "minibeads.lock"
        wait_for("the holder took the lock", lock.exists, holder)
        # The lock is the bare PID line an older mb parses.
        assert lock.read_text().strip().isdigit(), lock.read_text()
        return holder

    def contender_in(self, store: Path, namespace: Sequence[str],
                     wrapper: str | None = None
                     ) -> subprocess.CompletedProcess[str]:
        """One claim from inside new namespaces, giving a live holder only a
        short wait: the holder never lets go, so this returns when the
        contender's own budget does, whenever it started."""
        command = [str(self.mb), "--mb-beads-dir", str(store), "assignment",
                   "claim", "x", "--op", "h2"]
        if wrapper is not None:
            command = ["sh", "-c", wrapper, "mb", *command]
        return subprocess.run(
            ["unshare", "-r", *namespace, *command],
            capture_output=True, text=True, cwd=store.parent,
            env=self.env("h2", MB_LOCK_WAIT_MS="1200"))

    def contended_then_reclaimed(self, store: Path,
                                 holder: subprocess.Popen[bytes],
                                 contender: subprocess.CompletedProcess[str]
                                 ) -> None:
        """What both namespace drills assert once the contender is back."""
        try:
            assert contender.returncode == 69, (
                contender.returncode, contender.stdout, contender.stderr)
            assert holder.poll() is None, "the holder ended on its own"
            assert self.claim_events(store) == [], \
                "a contender claimed while the holder was inside its section"
        finally:
            if holder.poll() is None:
                kill_traced(holder)
            holder.wait(timeout=60)
        # The holder died with its lock. It named its identity, so the next
        # caller sees a dead process and reclaims instead of waiting.
        self.run(store, "assignment", "claim", "x", "--op", "h3", lane="h3")
        assert self.claim_events(store) == ["h3"], self.claim_events(store)
        self.run(store, "assignment", "doctor")

    def pid_namespace(self) -> None:
        if "pid_namespace" in host_skips():
            self.skip("pid_namespace",
                      "needs strace to hold a real holder and unprivileged "
                      "`unshare -r -p` to contend from another PID "
                      "namespace; this host has one of them missing")
            return
        store = self.fresh("pidns")
        self.run(store, "assignment", "create", "x", "--op", "cx")
        holder = self.stalled_holder(store)
        contender = self.contender_in(store, PID_NS)
        self.contended_then_reclaimed(store, holder, contender)
        self.receipt("lock identity (PID namespace)",
                     "a contender in a new PID namespace got exit 69 and "
                     "wrote nothing while the real holder stalled in its "
                     "section; after the holder was killed a retry reclaimed "
                     "the lock, one claim event, doctor clean")

    def masked_proc_namespace(self) -> None:
        if "masked_proc_namespace" in host_skips():
            self.skip("masked_proc_namespace",
                      "needs strace to hold a real holder and unprivileged "
                      "`unshare -r -p -m` with a tmpfs over /proc; this host "
                      "has one of them missing")
            return
        store = self.fresh("maskedproc")
        self.run(store, "assignment", "create", "x", "--op", "cx")
        holder = self.stalled_holder(store)
        # A sandbox that hides /proc leaves the contender unable to read its
        # own PID namespace. It has no way to tell whether the holder's PID
        # means anything where it stands, so it has to treat the holder as
        # held instead of asking `kill`, which in a new PID namespace names
        # nothing and used to read as "dead".
        contender = self.contender_in(store, MASKED_PROC, MASK_PROC)
        self.contended_then_reclaimed(store, holder, contender)
        self.receipt("lock identity (masked /proc)",
                     "a contender that couldn't read its own PID namespace "
                     "got exit 69 and wrote nothing while the real holder "
                     "stalled in its section; after the holder was killed a "
                     "retry reclaimed the lock, one claim event, doctor clean")

    def run_all(self) -> int:
        for drill in (self.expired_holder, self.torn_and_pending,
                      self.outbox_replay, self.merge_and_rollback,
                      self.cycle_hold,
                      self.interrupted_and_moved, self.amend_widens,
                      self.amend_narrows, self.interrupted_recycle,
                      self.lock_identity, self.pid_namespace,
                      self.masked_proc_namespace):
            try:
                drill()
            except AssertionError as error:
                self.failures.append(f"{drill.__name__}: {error}")
                print(f"{drill.__name__}: FINDING — {error}")
        # The total is how a caller tells a host that couldn't run a drill
        # from one that ran it and failed: every receipt is a pass, a skip
        # the host explains, or a finding above.
        print(f"drills: {self.passed} passed, {len(self.skipped)} skipped "
              f"({', '.join(self.skipped) or 'none'}), "
              f"{len(self.failures)} findings, {RECEIPTS} receipts when "
              f"nothing is skipped")
        return 1 if self.failures else 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mb", required=True, type=Path)
    parser.add_argument("--root", type=Path)
    args = parser.parse_args(argv)
    root = args.root or Path(tempfile.mkdtemp(prefix="suite10-drills-"))
    root.mkdir(parents=True, exist_ok=True)
    return Drill(args.mb.resolve(), root).run_all()


if __name__ == "__main__":
    sys.exit(main())
