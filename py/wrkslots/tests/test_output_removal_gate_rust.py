"""The Rust output-removal gate (#3344 output-removal-gate), end to end.

Declaring and collecting stay with Python, so every case here declares
through the Python CLI and collects into a fixture store plugin that
keeps objects in a temporary directory, hashes included. The Rust
binary then has to verify the receipt that left behind: finish records
the collected outputs, remove refuses files that changed since
collection, and an undeclared sibling inside the same ignored directory
keeps the rules it always had.

Disposable fixture registries only, with the fixture writer switch on.
Census-sensitive cases sit on /dev/shm, like the remove suite's, since a
shared /tmp device lets unrelated host processes refuse the census.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_lifecycle import (
    checkout,
    create,
    finish,
    mark_owner_dead,
    raw_command,
    set_liveness,
)
from wrkslots.tests.test_output_removal_gate import _entries, _fixture as _gate_fixture

AU_ROOT = Path(__file__).resolve().parents[3]

# The honest fixture store from test_outputs.py: farmd's host-store
# protocol, content keys, and a hash check before anything is stored.
_PLUGIN = '''\
import hashlib, json, sys
from pathlib import Path

store, mode, verb = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
request = json.load(sys.stdin)
assert request["schema"] == "farmd/host-store-request/v1", request
assert request["verb"] == verb
if verb == "manifest":
    ceiling = 64 if mode == "small" else 1024 * 1024
    print(json.dumps({"schema": "farmd/host-store-plugin/v1",
                      "max_object_bytes": ceiling, "put": True, "get": False}))
    raise SystemExit(0)
assert verb == "put", verb
manifest = request["manifest"]
assert set(request) == {"schema", "verb", "manifest", "source"}, request
assert set(manifest) == {"schema", "sha256", "bytes", "key"}, manifest
data = Path(request["source"]).read_bytes()
if hashlib.sha256(data).hexdigest() != manifest["sha256"] or len(data) != manifest["bytes"]:
    print("source doesn't match the manifest", file=sys.stderr)
    raise SystemExit(1)
destination = store / manifest["key"]
existed = destination.exists()
if not existed:
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(data)
sha256 = "0" * 64 if mode == "lying" else manifest["sha256"]
print(json.dumps({"schema": "farmd/host-store-receipt/v1", "sha256": sha256,
                  "bytes": manifest["bytes"], "existed": existed}))
'''

# Finish requires the owner pid in the invoking ancestry, so the owner
# process runs finish itself when the test sends it an argv. Killing it
# afterwards gives remove the proven-dead owner it needs.
_OWNER_PROGRAM = """
import json, os, subprocess, sys
print(os.getpid(), flush=True)
for line in sys.stdin:
    request = json.loads(line)
    result = subprocess.run(
        request["argv"], capture_output=True, text=True, timeout=900,
        cwd=request["cwd"], env=request["env"],
    )
    print(json.dumps({"returncode": result.returncode,
                      "stdout": result.stdout, "stderr": result.stderr}), flush=True)
"""


def _git(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_AUTHOR_DATE": "2026-12-19T00:00:00+00:00",
            "GIT_COMMITTER_DATE": "2026-12-19T00:00:00+00:00",
        }
    )
    result = subprocess.run(
        ["git", "-c", "user.email=test@example.invalid", "-c", "user.name=Test",
         "-c", "commit.gpgsign=false", "-C", str(cwd), *args],
        capture_output=True, text=True, check=True, env=env, timeout=120,
    )
    return result.stdout.strip()


def _identity(pid: int) -> dict[str, object]:
    identity = wrkslots_cli._read_process_identity(pid)
    return {
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    }


@contextmanager
def _own_fs(tmp_path: Path) -> Iterator[Path]:
    """A fixture base on a different filesystem device than tmp_path (#651)."""
    shm = Path("/dev/shm")
    if not shm.is_dir() or os.stat(shm).st_dev == os.stat(tmp_path).st_dev:
        pytest.skip(
            "no distinct-device fixture filesystem available: census tests "
            "need e.g. /dev/shm on a different device than the pytest tmp dir"
        )
    base = Path(tempfile.mkdtemp(prefix=f"wrkslots-gate-{tmp_path.name}-", dir=shm))
    try:
        yield base
    finally:
        shutil.rmtree(base, ignore_errors=True)


class _Fixture:
    def __init__(self, base: Path, *, extra_config: str = "") -> None:
        self.base = base
        self.root = base / "project"
        (self.root / "worktrees").mkdir(parents=True)
        (self.root / "live.py").write_text("# probe\n")
        (self.root / ".wrkslots.yml").write_text(
            "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n"
            "default_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\n"
            "heartbeat_ttl_seconds: 60\nliveness_command: live.py\n"
            f'build_cache_root: "{base / "build-image"}"\n' + extra_config
        )
        upstream = base / "upstream-repo"
        upstream.mkdir()
        _git(upstream, "init", "-q", "-b", "main")
        (upstream / "file.txt").write_text("one\n")
        (upstream / ".gitignore").write_text("out/\n")
        _git(upstream, "add", "file.txt", ".gitignore")
        _git(upstream, "commit", "-q", "-m", "one")
        head = _git(upstream, "rev-parse", "HEAD")
        _git(upstream, "remote", "add", "origin", str(upstream))
        _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
        self.checkout = self.root / "worktrees" / "slot-a" / "repo"
        _git(upstream, "worktree", "add", "-q", "-b", "suite/slot-a",
             str(self.checkout), "HEAD")
        self.owner = subprocess.Popen(
            [sys.executable, "-c", _OWNER_PROGRAM],
            cwd=base, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        assert self.owner.stdout is not None
        self.owner_pid = int(self.owner.stdout.readline().strip())
        record: dict[str, object] = {
            "slot": "slot-a",
            "agent": "agent-slot-a",
            "task": "output work",
            "purpose": "testing",
            "machine": "node-a",
            "generation": 1,
            "created_at": "2026-10-26T00:00:00Z",
            "heartbeat_at": "2026-10-26T01:00:00Z",
            "heartbeat_ttl_seconds": 60,
            "owner": _identity(self.owner_pid),
            "coordinator_lease": _identity(os.getpid()),
            "coordinator_recovery_note": None,
            "handoff": None,
            "checkouts": [
                {
                    "name": "repo",
                    "path": "worktrees/slot-a/repo",
                    "repository": "../upstream-repo",
                    "branch": "suite/slot-a",
                    "start_point": head,
                    "remote": "origin",
                    "remote_url_sha256": hashlib.sha256(str(upstream).encode()).hexdigest(),
                    "landed_ref": "refs/remotes/origin/main",
                    "head": head,
                    "containing_remote_refs": ["refs/remotes/origin/main"],
                    "vcs": "git",
                }
            ],
        }
        (self.root / "worktrees" / "ACTIVE.node-a.json").write_text(
            json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [record]})
        )
        (self.root / "worktrees" / "ARCHIVED.node-a.json").write_text(
            json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
        )
        self.store = base / "store"
        self.plugin = base / "store-plugin"
        self.plugin.write_text(f"#!{sys.executable}\n" + _PLUGIN)
        self.plugin.chmod(self.plugin.stat().st_mode | stat.S_IXUSR)

    def close(self) -> None:
        if self.owner.poll() is None:
            self.owner.kill()
            self.owner.wait(timeout=30)

    def env(self) -> dict[str, str]:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(AU_ROOT / "py")
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
        env.pop("WRKSLOTS_SANDBOX", None)
        env.pop("WRKSLOTS_BUILD_CACHE_ROOT", None)
        return env

    def python(self, *argv: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-m", "wrkslots", "--project-root", str(self.root), *argv],
            cwd=self.root, capture_output=True, text=True, check=False,
            timeout=300, env=self.env(),
        )

    def rust(self, *argv: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(rust_wrkslotsd()), *argv, "--root", str(self.root)],
            cwd=AU_ROOT, capture_output=True, text=True, check=False,
            timeout=900, env=self.env(),
        )

    def as_owner(self, argv: list[str]) -> subprocess.CompletedProcess[str]:
        assert self.owner.stdin is not None and self.owner.stdout is not None
        self.owner.stdin.write(
            json.dumps({"argv": argv, "cwd": str(AU_ROOT), "env": self.env()}) + "\n"
        )
        self.owner.stdin.flush()
        answer = json.loads(self.owner.stdout.readline())
        return subprocess.CompletedProcess(
            argv, answer["returncode"], answer["stdout"], answer["stderr"]
        )

    def report(self, text: str = '{"ok": true}\n') -> Path:
        path = self.checkout / "out" / "report.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def declare(self, *argv: str) -> None:
        result = self.python("outputs", "declare", "slot-a", *argv)
        assert result.returncode == 0, result.stdout + result.stderr

    def collect(self) -> dict[str, object]:
        result = self.python(
            "outputs", "collect", "slot-a",
            "--store-plugin", str(self.plugin),
            "--store-plugin-arg", str(self.store),
            "--store-plugin-arg", "normal",
        )
        assert result.returncode == 0, result.stdout + result.stderr
        return cast(dict[str, object], json.loads(result.stdout))

    def rust_finish(self, *extra: str) -> subprocess.CompletedProcess[str]:
        return self.as_owner([
            str(rust_wrkslotsd()), "finish", "slot-a", "--agent", "agent-slot-a",
            "--owner-pid", str(self.owner_pid), "--expected-generation", "1",
            "--validation", "gate fixture validated", *extra,
            "--root", str(self.root),
        ])

    def python_finish(self, *extra: str) -> subprocess.CompletedProcess[str]:
        return self.as_owner([
            sys.executable, "-m", "wrkslots", "--project-root", str(self.root),
            "finish", "slot-a", "--agent", "agent-slot-a",
            "--owner-pid", str(self.owner_pid), "--expected-generation", "1",
            "--validation", "gate fixture validated", *extra,
        ])

    def rust_remove(self, *extra: str) -> subprocess.CompletedProcess[str]:
        return self.rust(
            "remove", "slot-a", "--coordinator-pid", str(os.getpid()),
            "--expected-generation", "1", *extra,
        )

    def active(self) -> dict[str, object]:
        document = json.loads((self.root / "worktrees" / "ACTIVE.node-a.json").read_text())
        return cast(dict[str, object], document["slots"][0])

    def handoff(self) -> dict[str, object]:
        handoff = self.active()["handoff"]
        assert isinstance(handoff, dict), handoff
        return cast(dict[str, object], handoff)

    def archived(self) -> dict[str, object]:
        document = json.loads((self.root / "worktrees" / "ARCHIVED.node-a.json").read_text())
        return cast(dict[str, object], document["records"][0])


def _expected_collected(receipt: dict[str, object]) -> dict[str, object]:
    """The handoff field one receipt should produce, in declaration order."""
    outputs = cast(list[dict[str, object]], receipt["outputs"])
    missing = cast(list[dict[str, object]], receipt["missing"])
    return {
        "declaration_sha256": receipt["declaration_sha256"],
        "collected_at": receipt["collected_at"],
        "missing": sorted(missing, key=lambda item: (str(item["root"]), str(item["path"]))),
        "outputs": [
            {key: entry[key] for key in ("root", "path", "required", "bytes", "sha256", "key")}
            for entry in sorted(
                outputs, key=lambda item: (str(item["root"]), str(item["path"]))
            )
        ],
    }


@pytest.mark.git_stand_in
def test_collected_report_finishes_changed_refuses_recollected_removes(
    tmp_path: Path,
) -> None:
    with _own_fs(tmp_path) as base:
        fixture = _Fixture(base)
        try:
            report = fixture.report()
            fixture.declare(
                "--output", "repo=out/report.json",
                "--optional-output", "repo=out/extra.json",
            )
            receipt = fixture.collect()

            # No ignored flag: the store holding the report is the whole
            # decision, and the handoff records it without an ignored list.
            finished = fixture.rust_finish()
            assert finished.returncode == 0, finished.stdout + finished.stderr
            handoff = fixture.handoff()
            assert handoff["collected_outputs"] == _expected_collected(receipt)
            assert "ignored_files" not in handoff
            fixture.close()

            # Bytes that changed after finish refuse removal by name,
            # because remove reads the declaration and receipt themselves.
            report.write_text('{"ok": true, "more": 1}\n')
            refused = fixture.rust_remove()
            assert refused.returncode != 0
            assert (
                "slot slot-a declared outputs aren't collected and current: "
                "outputs-changed-since-collection: output repo=out/report.json "
                "changed after collection (13 bytes became 24), so the store "
                "holds an older version; collect again. state: REFUSED -- "
                "nothing was removed. remedy: collect the declared outputs "
                "again with 'wrkslots outputs collect slot-a --store-plugin "
                "PLUGIN', then rerun"
            ) in refused.stderr, refused.stderr
            assert (fixture.root / "worktrees" / "slot-a").exists()

            # Collecting the new bytes settles it, and the salvage receipt
            # journals the exact triples the fence recheck enforced.
            receipt = fixture.collect()
            removed = fixture.rust_remove()
            assert removed.returncode == 0, removed.stdout + removed.stderr
            assert not (fixture.root / "worktrees" / "slot-a").exists()
            salvage = cast(list[dict[str, object]], fixture.archived()["salvage"])
            assert salvage[0]["collected_outputs"] == _expected_collected(receipt)["outputs"]
            assert "ignored_files" not in salvage[0]
        finally:
            fixture.close()


def test_missing_receipt_refuses_finish_and_remove(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    try:
        fixture.report()
        fixture.declare("--output", "repo=out/report.json")

        # --archive-ignored doesn't rescue an uncollected declaration:
        # archiving the report isn't collecting it.
        refused = fixture.rust_finish("--archive-ignored")
        assert refused.returncode != 0
        assert "outputs-not-collected" in refused.stderr, refused.stderr
        assert "state: REFUSED -- no handoff was recorded" in refused.stderr
        assert fixture.active()["handoff"] is None
        fixture.close()

        # The dead-owner path needs no handoff, so the gate has to stand
        # on the declaration alone.
        refused = fixture.rust_remove("--archive-ignored")
        assert refused.returncode != 0
        assert "outputs-not-collected" in refused.stderr, refused.stderr
        assert "state: REFUSED -- nothing was removed" in refused.stderr
        assert (fixture.root / "worktrees" / "slot-a").exists()
    finally:
        fixture.close()


def test_undeclared_sibling_still_refuses_and_archives_alone(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    try:
        fixture.report()
        # Git's status collapses out/ to one ignored line, so this only
        # passes when the judgment expands the inventory by triple.
        (fixture.checkout / "out" / "scratch.log").write_text("scratch\n")
        fixture.declare("--output", "repo=out/report.json")
        receipt = fixture.collect()

        refused = fixture.rust_finish()
        assert refused.returncode != 0
        assert "is dirty or has untracked/ignored files" in refused.stderr, refused.stderr

        finished = fixture.rust_finish("--archive-ignored")
        assert finished.returncode == 0, finished.stdout + finished.stderr
        handoff = fixture.handoff()
        assert handoff["collected_outputs"] == _expected_collected(receipt)
        ignored = cast(list[dict[str, object]], handoff["ignored_files"])
        assert [item["path"] for item in ignored] == ["out/scratch.log"]
        archives = cast(list[dict[str, object]], handoff["ignored_archives"])
        tar_path = Path(str(archives[0]["archive_root"])) / str(archives[0]["path"])
        with tarfile.open(tar_path) as tar:
            names = tar.getnames()
        assert any("scratch.log" in name for name in names), names
        assert not any("report.json" in name for name in names), names
    finally:
        fixture.close()


@pytest.mark.git_stand_in
def test_blocker_kinds_match_python_for_a_changed_output(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        fixture = _Fixture(base)
        try:
            report = fixture.report()
            fixture.declare("--output", "repo=out/report.json")
            fixture.collect()
            finished = fixture.rust_finish()
            assert finished.returncode == 0, finished.stdout + finished.stderr
            fixture.close()
            report.write_text('{"ok": true, "more": 1}\n')

            def kinds(document: dict[str, object]) -> list[str]:
                blockers = document["blockers"]
                assert isinstance(blockers, list)
                return sorted(str(item["kind"]) for item in blockers if isinstance(item, dict))

            rust = fixture.rust("slot-blockers", "slot-a", "--json")
            assert rust.returncode == 0, rust.stdout + rust.stderr
            python = fixture.python("slot-blockers", "slot-a", "--json")
            assert python.returncode == 0, python.stdout + python.stderr
            rust_document = json.loads(rust.stdout)
            assert rust_document["removable"] is False
            assert "outputs-changed-since-collection" in kinds(rust_document)
            assert kinds(rust_document) == kinds(json.loads(python.stdout))
        finally:
            fixture.close()


@pytest.mark.git_stand_in
def test_python_finished_slot_removes_through_rust(tmp_path: Path) -> None:
    # Cross-edition records are the point of the schema: Python writes
    # the level-4 handoff, and Rust has to read it, gate on the receipt,
    # and delete the slot.
    with _own_fs(tmp_path) as base:
        fixture = _Fixture(base)
        try:
            fixture.report()
            fixture.declare("--output", "repo=out/report.json")
            receipt = fixture.collect()
            finished = fixture.python_finish()
            assert finished.returncode == 0, finished.stdout + finished.stderr
            assert fixture.handoff()["collected_outputs"] == _expected_collected(receipt)
            fixture.close()

            removed = fixture.rust_remove()
            assert removed.returncode == 0, removed.stdout + removed.stderr
            assert not (fixture.root / "worktrees" / "slot-a").exists()
            salvage = cast(list[dict[str, object]], fixture.archived()["salvage"])
            assert salvage[0]["collected_outputs"] == _expected_collected(receipt)["outputs"]
        finally:
            fixture.close()


def test_none_records_empty_and_a_pinned_ceiling_refuses(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path / "none")
    try:
        fixture.declare("--none")
        receipt = fixture.collect()
        finished = fixture.rust_finish()
        assert finished.returncode == 0, finished.stdout + finished.stderr
        collected = cast(dict[str, object], fixture.handoff()["collected_outputs"])
        assert collected == _expected_collected(receipt)
        assert collected["outputs"] == [] and collected["missing"] == []
    finally:
        fixture.close()

    pinned = _Fixture(tmp_path / "pinned", extra_config="writer_ceiling: 3\n")
    try:
        pinned.report()
        pinned.declare("--output", "repo=out/report.json")
        pinned.collect()
        refused = pinned.rust_finish()
        assert refused.returncode != 0
        assert (
            "NEWER WRITER: handoff collected-outputs accounting needs record "
            "schema level 4, above this project's writer_ceiling 3 "
            "(reader_floor 1)"
        ) in refused.stderr, refused.stderr
        assert pinned.active()["handoff"] is None
    finally:
        pinned.close()


def test_untracked_collected_output_is_still_dirt(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    try:
        # Not under out/, so Git doesn't ignore it. The store holding a
        # file doesn't make an untracked tree clean.
        (fixture.checkout / "notes.json").write_text('{"ok": true}\n')
        fixture.declare("--output", "repo=notes.json")
        fixture.collect()
        refused = fixture.rust_finish()
        assert refused.returncode != 0
        assert "is dirty or has untracked/ignored files" in refused.stderr, refused.stderr
    finally:
        fixture.close()


def test_recycle_preflight_refuses_uncollected_outputs(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    try:
        fixture.report()
        fixture.declare("--output", "repo=out/report.json")
        refused = fixture.rust(
            "recycle", "slot-a", "--agent", "agent-slot-a", "--to-agent", "agent-next",
            "--task", "task-next", "--purpose", "the next lane's work",
            "--expected-generation", "1", "--coordinator-authorized",
            "--coordinator-pid", str(os.getpid()), "--preflight",
        )
        assert refused.returncode != 0
        assert "outputs-not-collected" in refused.stderr, refused.stderr
        assert "state: REFUSED -- nothing changed" in refused.stderr
    finally:
        fixture.close()


def test_pycompat_names_outputs_and_ttl_teardown(tmp_path: Path) -> None:
    env = dict(os.environ)
    env["WRKSLOTS_PYCOMPAT"] = "1"
    for command in ("outputs", "ttl-teardown"):
        result = subprocess.run(
            [str(rust_wrkslotsd()), "--project-root", str(tmp_path), command, "slot-a"],
            cwd=AU_ROOT, capture_output=True, text=True, check=False,
            timeout=120, env=env,
        )
        assert result.returncode != 0
        assert f"'{command}' stays with the Python edition" in result.stderr, result.stderr


@pytest.mark.git_stand_in
def test_rust_recycle_starts_the_new_lane_undeclared(tmp_path: Path) -> None:
    """Recycle through the Rust recycle: --none and new work both work.

    The slot is the lifecycle fixture's real one, declared and
    collected through Python, because a hand-edited generation can't
    prove the command leaves the new lane clean. The census is Rust's
    real one, so the fixture sits on its own filesystem.
    """

    with _own_fs(tmp_path) as base:
        fixture = _gate_fixture(base)
        made = create(fixture.project, slot="slot02", agent="codex-2", branch="codex/slot02")
        assert made.returncode == 0, made.stdout + made.stderr
        for slot, agent in (("slot01", "codex-1"), ("slot02", "codex-2")):
            fixture.report(tree=checkout(fixture.project, slot))
            declared = fixture.declare("--output", "product=out/report.json", slot=slot)
            assert declared.returncode == 0, declared.stdout + declared.stderr
            collected = fixture.collect(slot)
            assert collected.returncode == 0, collected.stdout + collected.stderr
            finished = finish(fixture.project, slot, agent)
            assert finished.returncode == 0, finished.stdout + finished.stderr
            mark_owner_dead(fixture.project, slot=slot)
        set_liveness(fixture.project, "dead")
        env = dict(os.environ)
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
        env["WRKSLOTS_MACHINE"] = "testhost"
        env["GATE_ADMISSION_DIR"] = str(base / "gate-admission")
        for slot, agent, next_agent in (
            ("slot01", "codex-1", "muse-next"),
            ("slot02", "codex-2", "muse-other"),
        ):
            recycled = subprocess.run(
                [
                    str(rust_wrkslotsd()),
                    "recycle",
                    slot,
                    "--agent",
                    agent,
                    "--to-agent",
                    next_agent,
                    "--task",
                    "task-next",
                    "--purpose",
                    "the next lane's work",
                    "--expected-generation",
                    "1",
                    "--coordinator-authorized",
                    "--coordinator-pid",
                    str(os.getpid()),
                    "--root",
                    str(fixture.project),
                ],
                cwd=AU_ROOT,
                capture_output=True,
                text=True,
                check=False,
                timeout=900,
                env=env,
            )
            assert recycled.returncode == 0, recycled.stdout + recycled.stderr
            record = fixture.output_record(slot)
            assert record.generation == 2
            assert record.agent == next_agent
            assert not record.declaration_path.exists()
            assert not record.receipt_path.exists()
            _code, document = fixture.check(slot)
            assert [item["kind"] for item in _entries(document, "output_problems")] == [
                "outputs-not-declared"
            ]

        assert fixture.declare("--none").returncode == 0
        assert fixture.collect().returncode == 0
        fixture.report(text='{"next": true}\n', tree=checkout(fixture.project, "slot02"))
        declared = fixture.declare("--output", "product=out/report.json", slot="slot02")
        assert declared.returncode == 0, declared.stdout + declared.stderr
        assert json.loads(declared.stdout)["outputs"] == [
            {"path": "out/report.json", "required": True, "root": "product"}
        ]
        assert fixture.collect("slot02").returncode == 0
        for slot in ("slot01", "slot02"):
            _code, document = fixture.check(slot)
            assert document["output_problems"] == []


@pytest.mark.git_stand_in
def test_rust_gate_enforces_a_carry_a_crash_interrupted(tmp_path: Path) -> None:
    """The durable checkpoint advance, without its published records.

    Python declares, collects and supersedes a real checkpoint, and the
    test then removes generation 2's declaration and receipt, which is
    the state a crash after the registry write leaves. Rust has to read
    the advance's action from the verified chain and refuse changed
    bytes, rather than calling the slot legacy because a file is absent.
    """

    with _own_fs(tmp_path) as base:
        fixture = _gate_fixture(base)
        report = fixture.declare_and_collect_report()

        def write_handoff(text: str, *extra: str) -> None:
            source = base / f"handoff-{len(text)}.md"
            source.write_text(text, encoding="utf-8")
            done = raw_command(
                fixture.project,
                "write-handoff",
                "slot01",
                "--agent",
                "codex-1",
                "--owner-pid",
                str(os.getpid()),
                "--expected-generation",
                "1",
                "--from-file",
                str(source),
                *extra,
            )
            assert done.returncode == 0, done.stdout + done.stderr

        write_handoff("checkpoint\n")
        write_handoff("final\n", "--supersede-own-checkpoint", "--reason", "final")
        record = fixture.output_record()
        assert record.generation == 2
        record.declaration_path.unlink()
        record.receipt_path.unlink()
        report.write_text('{"ok": true, "more": 1}\n', encoding="utf-8")

        env = dict(os.environ)
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
        env["WRKSLOTS_MACHINE"] = "testhost"
        rust = subprocess.run(
            [
                str(rust_wrkslotsd()),
                "slot-blockers",
                "slot01",
                "--json",
                "--root",
                str(fixture.project),
            ],
            cwd=AU_ROOT,
            capture_output=True,
            text=True,
            check=False,
            timeout=900,
            env=env,
        )
        assert rust.returncode == 0, rust.stdout + rust.stderr
        document = json.loads(rust.stdout)
        assert document["removable"] is False
        assert "outputs-changed-since-collection" in [
            item["kind"] for item in document["blockers"]
        ], document
        # A blocker read changed nothing, so the missing files are
        # still missing and Python judges the same state the same way.
        assert not record.declaration_path.exists()
        assert not record.receipt_path.exists()
        _code, checked = fixture.check()
        assert [item["kind"] for item in _entries(checked, "output_problems")] == [
            "outputs-changed-since-collection"
        ]
