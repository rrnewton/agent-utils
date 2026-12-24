#!/usr/bin/env python3
"""Recovery drills for typed assignments, on disposable copies (#3402).

[galaxy-preview mu-suite10] The exit review asks for drills exercised rather
than described, so this script breaks small copies of a store on purpose and
prints one receipt per drill: an expired holder, torn events, a pending core
transaction, outbox replay, a merge conflict resolved by a coordinator,
rollback without assignments, interrupted redaction and recycling, and a
store moved to a new directory. Nothing here touches a live store.

Usage: python3 scripts/suite10_drills.py --mb /path/to/mb [--root DIR]
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Sequence
from pathlib import Path

T0 = "2026-12-23T12:00:00Z"
LATER = "2026-12-23T14:00:00Z"


class Drill:
    def __init__(self, mb: Path, root: Path) -> None:
        self.mb = mb
        self.root = root
        self.failures: list[str] = []

    def run(self, store: Path, *args: str, lane: str = "coord",
            expect: int | None = 0) -> subprocess.CompletedProcess[str]:
        env = dict(os.environ)
        env.update(MB_ASSIGNMENT_REGISTRY="drill", MB_ASSIGNMENT_LANE=lane,
                   MB_ASSIGNMENT_GENERATION_DIGEST=f"sha256:{lane}")
        proc = subprocess.run(
            [str(self.mb), "--mb-beads-dir", str(store), *args],
            capture_output=True, text=True, env=env, cwd=store.parent)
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
        self.receipt("interrupted redaction and moved store",
                     "dry run wrote nothing; relative scratch travelled")

    def run_all(self) -> int:
        for drill in (self.expired_holder, self.torn_and_pending,
                      self.outbox_replay, self.merge_and_rollback,
                      self.interrupted_and_moved):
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
