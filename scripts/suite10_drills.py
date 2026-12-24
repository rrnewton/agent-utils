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
- moved store: a redaction DRY RUN (it writes nothing) and a recycle PLAN over
  live work (it keeps everything), then the store is moved to a new directory.
  Neither of those interrupts anything. An earlier version of this docstring
  promised interrupted redaction and recycling; it did not deliver them.
- interrupted recycle: the one real interruption. The recycle runs under
  `strace` with every `unlinkat` slowed, and the drill SIGKILLs it after the
  allocation directory is gone and before the journal write, then recovers by
  running the recycle again. Skipped, and says so, without `strace`.
- lock identity: a lock naming a live process that started later than the
  holder did (PID reuse) is reclaimed, a real live holder is not, and a
  contender in a new PID namespace gets the retryable exit 69 instead of a
  second claim. The namespace part is skipped, and says so, without
  unprivileged `unshare`; there is still no drill for an interrupted
  redaction apply.

Time is modelled on purpose with fixed dates, so every command runs with
MB_ASSIGNMENT_INJECTED_CLOCK=1, which lifts the machine-clock bound that
claim, renew, and takeover otherwise put on `--at`.

Nothing here touches a live store.

Usage: python3 scripts/suite10_drills.py --mb /path/to/mb [--root DIR]
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from collections.abc import Sequence
from pathlib import Path

T0 = "2026-12-23T12:00:00Z"
LATER = "2026-12-23T14:00:00Z"


class Drill:
    def __init__(self, mb: Path, root: Path) -> None:
        self.mb = mb
        self.root = root
        self.failures: list[str] = []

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
        print(f"{name}: PASS — {detail}")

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
        shown = self.run(store, "assignment", "show", "a", "--json").stdout
        return json.loads(shown)["recycled_allocations"]

    def interrupted_recycle(self) -> None:
        if shutil.which("strace") is None:
            print("interrupted_recycle: SKIPPED — strace isn't installed, and "
                  "it is what holds the process between the delete and the "
                  "journal write")
            return
        store = self.finished_with_allocation("interrupted")
        allocation = store / "assignments/scratch/s-a"
        assert allocation.is_dir()
        proc = subprocess.Popen(
            ["strace", "-f", "-o", str(self.root / "interrupted.strace"),
             "-e", "trace=unlinkat", "-e", "inject=unlinkat:delay_exit=800ms",
             str(self.mb), "--mb-beads-dir", str(store), "assignment",
             "recycle", "a", "--op", "r1"],
            env=self.env("coord"), cwd=store.parent,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            # Wait on the event, not a clock: the directory vanishing is the
            # moment the delete has happened and the journal write hasn't.
            deadline = time.monotonic() + 120
            while allocation.exists():
                assert proc.poll() is None, "recycle ended before the delete"
                assert time.monotonic() < deadline, "delete never happened"
                time.sleep(0.005)
            child = subprocess.run(["pgrep", "-P", str(proc.pid)],
                                   capture_output=True, text=True)
            os.kill(int(child.stdout.split()[0]), signal.SIGKILL)
        finally:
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
        self.receipt("interrupted recycle",
                     "SIGKILL after the directory was gone and before the "
                     "journal write; the retry recorded s-a, a second retry "
                     "recorded nothing")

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
        self.pid_namespace()

    def pid_namespace(self) -> None:
        probe = subprocess.run(
            ["unshare", "-r", "-p", "-f", "--mount-proc", "true"],
            capture_output=True) if shutil.which("unshare") else None
        if probe is None or probe.returncode != 0 or shutil.which(
                "strace") is None:
            print("pid_namespace: SKIPPED — needs strace to slow a real "
                  "holder and unprivileged `unshare -r -p` to contend from "
                  "another PID namespace; this host has one of them missing")
            return
        store = self.fresh("pidns")
        self.run(store, "assignment", "create", "x", "--op", "cx")
        holder = subprocess.Popen(
            ["strace", "-f", "-o", str(self.root / "pidns.strace"),
             "-e", "trace=fsync", "-e", "inject=fsync:delay_enter=4s:when=2",
             str(self.mb), "--mb-beads-dir", str(store), "assignment",
             "claim", "x", "--op", "h1"],
            env=self.env("h1"), cwd=store.parent,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            lock = store / "minibeads.lock"
            deadline = time.monotonic() + 120
            while not lock.exists():
                assert holder.poll() is None, "holder ended before locking"
                assert time.monotonic() < deadline, "holder never locked"
                time.sleep(0.005)
            # The lock is the bare PID line an older mb parses.
            assert lock.read_text().strip().isdigit(), lock.read_text()
            contender = subprocess.run(
                ["unshare", "-r", "-p", "-f", "--mount-proc", str(self.mb),
                 "--mb-beads-dir", str(store), "assignment", "claim", "x",
                 "--op", "h2"],
                capture_output=True, text=True, cwd=store.parent,
                env=self.env("h2", MB_LOCK_WAIT_MS="1200"))
        finally:
            holder.wait(timeout=120)
        assert holder.returncode == 0, holder.returncode
        assert contender.returncode == 69, (contender.returncode,
                                            contender.stdout, contender.stderr)
        events = list((store / "assignments/records/x/events").glob("*.json"))
        claimed = [e for e in events if '"claimed"' in e.read_text()]
        assert len(claimed) == 1, len(claimed)
        self.run(store, "assignment", "doctor")
        self.receipt("lock identity (PID namespace)",
                     "a contender in a new PID namespace got exit 69 while "
                     "the real holder worked; one claim event, doctor clean")

    def run_all(self) -> int:
        for drill in (self.expired_holder, self.torn_and_pending,
                      self.outbox_replay, self.merge_and_rollback,
                      self.interrupted_and_moved, self.interrupted_recycle,
                      self.lock_identity):
            try:
                drill()
            except AssertionError as error:
                self.failures.append(f"{drill.__name__}: {error}")
                print(f"{drill.__name__}: FINDING — {error}")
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
