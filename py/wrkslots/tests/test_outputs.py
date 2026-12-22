"""Declared slot outputs (#3341 slot-output-collection).

The fixture is a disposable registry with a real Git remote, one slot, and
a store plugin that keeps objects in a temporary directory while
implementing farmd's host-store protocol honestly, hashes included. No
test reaches a real store, a live registry, or a real slot, and nothing
here deletes a slot.
"""

from __future__ import annotations

import hashlib
import json
import os
import stat
import subprocess
import sys
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli
from wrkslots import outputs

pytestmark = pytest.mark.ordinary_environment(
    reason="outputs check runs the live slot-use census over /proc (#3341)"
)

AU_ROOT = Path(__file__).resolve().parents[3]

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
# The plugin sees content, not work: no slot, agent, or declared path.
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


class _Fixture:
    def __init__(self, base: Path) -> None:
        self.base = base
        self.root = base / "project"
        (self.root / "worktrees").mkdir(parents=True)
        (self.root / "live.py").write_text("# probe\n")
        self.cache_base = base / "build-image"
        (self.root / ".wrkslots.yml").write_text(
            "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n"
            "default_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\n"
            "heartbeat_ttl_seconds: 600\nliveness_command: live.py\n"
            f'build_cache_root: "{self.cache_base}"\n'
        )
        bare = base / "remote.git"
        _git(base, "init", "-q", "--bare", "-b", "main", str(bare))
        upstream = base / "upstream-repo"
        _git(base, "clone", "-q", str(bare), str(upstream))
        (upstream / "file.txt").write_text("one\n")
        (upstream / ".gitignore").write_text("out/\n")
        _git(upstream, "add", "file.txt", ".gitignore")
        _git(upstream, "commit", "-q", "-m", "one")
        _git(upstream, "push", "-q", "origin", "main")
        self.head = _git(upstream, "rev-parse", "HEAD")
        self.checkout = self.root / "worktrees" / "slot-a" / "repo"
        _git(
            upstream, "worktree", "add", "-q", "-b", "suite/slot-a",
            str(self.checkout), "HEAD",
        )
        self.bare = bare
        self.record: dict[str, object] = {
            "slot": "slot-a",
            "agent": "agent-slot-a",
            "task": "output work",
            "purpose": "testing",
            "machine": "node-a",
            "generation": 1,
            "created_at": "2026-12-19T00:00:00Z",
            "heartbeat_at": "2026-12-19T01:00:00Z",
            "heartbeat_ttl_seconds": 600,
            "owner": None,
            "coordinator_lease": _identity(os.getpid()),
            "coordinator_recovery_note": None,
            "handoff": None,
            "checkouts": [
                {
                    "name": "repo",
                    "path": "worktrees/slot-a/repo",
                    "repository": "../upstream-repo",
                    "branch": "suite/slot-a",
                    "start_point": self.head,
                    "remote": "origin",
                    "remote_url_sha256": hashlib.sha256(str(bare).encode()).hexdigest(),
                    "landed_ref": "refs/remotes/origin/main",
                    "head": self.head,
                    "containing_remote_refs": ["refs/remotes/origin/main"],
                    "vcs": "git",
                }
            ],
        }
        self.write_active()
        (self.root / "worktrees" / "ARCHIVED.node-a.json").write_text(
            json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
        )
        config = wrkslots_cli._load_config(str(self.root), None)
        cache = wrkslots_cli._slot_build_cache_root(config, "slot-a")
        assert cache is not None
        self.cache = cache
        self.cache.mkdir(parents=True)
        self.store = base / "store"
        self.plugin = base / "store-plugin"
        self.plugin.write_text(f"#!{sys.executable}\n" + _PLUGIN)
        self.plugin.chmod(self.plugin.stat().st_mode | stat.S_IXUSR)

    def write_active(self) -> None:
        (self.root / "worktrees" / "ACTIVE.node-a.json").write_text(
            json.dumps(
                {"schema": 2, "machine": "node-a", "revision": 7, "slots": [self.record]}
            )
        )

    def hand_off(self, ignored: list[Path] | None = None) -> None:
        """Record the handoff finish would write, ignored files included."""

        files = []
        for path in ignored or []:
            data = path.read_bytes()
            files.append(
                {
                    "checkout": "repo",
                    "path": path.relative_to(self.checkout).as_posix(),
                    "bytes": len(data),
                    "sha256": hashlib.sha256(data).hexdigest(),
                    "disposition": "discarded",
                }
            )
        handoff: dict[str, object] = {
            "recorded_at": "2026-12-19T02:00:00Z",
            "validation": ["fixture validated"],
            "limitations": [],
            "continuation": "tear the slot down",
        }
        if files:
            handoff["ignored_files"] = files
        self.record["handoff"] = handoff
        self.write_active()

    def run(self, *argv: str) -> subprocess.CompletedProcess[str]:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(AU_ROOT / "py")
        env.pop("WRKSLOTS_SANDBOX", None)
        env.pop("WRKSLOTS_BUILD_CACHE_ROOT", None)
        return subprocess.run(
            [sys.executable, "-m", "wrkslots", "--project-root", str(self.root), *argv],
            cwd=self.root, capture_output=True, text=True, check=False, timeout=300, env=env,
        )

    def collect(self, mode: str = "normal") -> subprocess.CompletedProcess[str]:
        return self.run(
            "outputs", "collect", "slot-a",
            "--store-plugin", str(self.plugin),
            "--store-plugin-arg", str(self.store),
            "--store-plugin-arg", mode,
        )

    def check(self) -> tuple[int, dict[str, object]]:
        result = self.run("outputs", "check", "slot-a", "--json")
        assert result.stdout, result.stdout + result.stderr
        return result.returncode, json.loads(result.stdout)

    def kinds(self, document: dict[str, object], key: str = "output_problems") -> list[str]:
        entries = document[key]
        assert isinstance(entries, list)
        return [str(item["kind"]) for item in entries if isinstance(item, dict)]

    def report(self, name: str = "report.json", text: str = '{"ok": true}\n') -> Path:
        path = self.checkout / "out" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path


def test_collected_handed_off_slot_is_ready(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    report = fixture.report()
    (fixture.cache / "bench.json").write_text('{"ms": 12}\n')
    declared = fixture.run(
        "outputs", "declare", "slot-a",
        "--output", "repo=out/report.json",
        "--output", "build-cache=bench.json",
        "--optional-output", "repo=out/extra.json",
    )
    assert declared.returncode == 0, declared.stdout + declared.stderr
    collected = fixture.collect()
    assert collected.returncode == 0, collected.stdout + collected.stderr
    receipt = json.loads(collected.stdout)
    assert receipt["schema"] == outputs.RECEIPT_SCHEMA
    assert receipt["missing"] == [{"path": "out/extra.json", "root": "repo"}]
    # The bytes are in the store under content keys, outside the slot.
    for entry in receipt["outputs"]:
        stored = fixture.store / entry["key"]
        assert hashlib.sha256(stored.read_bytes()).hexdigest() == entry["sha256"]
        assert entry["existed"] is False
    # Finish hasn't happened, so the slot still isn't ready, and the report
    # says which half is missing.
    code, document = fixture.check()
    assert code == 1
    assert document["output_problems"] == []
    assert "no-handoff" in fixture.kinds(document, "remove_blockers")
    assert document["removal_enforces_outputs"] is True

    fixture.hand_off()
    code, document = fixture.check()
    assert code == 0, document
    assert document["ready_for_teardown"] is True
    # Collecting again is idempotent, because the keys are content-derived.
    again = json.loads(fixture.collect().stdout)
    assert all(entry["existed"] for entry in again["outputs"])


def test_undeclared_and_uncollected_slots_refuse(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    fixture.hand_off()
    code, document = fixture.check()
    assert code == 1
    assert fixture.kinds(document) == ["outputs-not-declared"]
    assert fixture.collect().returncode == 3

    assert fixture.run("outputs", "declare", "slot-a", "--none").returncode == 0
    code, document = fixture.check()
    assert fixture.kinds(document) == ["outputs-not-collected"]
    assert fixture.collect().returncode == 0
    code, document = fixture.check()
    assert code == 0, document


def test_changed_or_grown_outputs_block_readiness(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    report = fixture.report()
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    assert fixture.collect().returncode == 0
    fixture.hand_off()
    assert fixture.check()[0] == 0

    report.write_text('{"ok": true, "more": 1}\n')
    code, document = fixture.check()
    assert code == 1
    assert "outputs-changed-since-collection" in fixture.kinds(document)

    fixture.report()
    extra = fixture.report("extra.json", "{}\n")
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/extra.json"
    ).returncode == 0
    code, document = fixture.check()
    kinds = fixture.kinds(document)
    assert "outputs-declaration-changed" in kinds, document
    assert "outputs-not-collected" in kinds, document
    assert extra.exists()


def test_uncommitted_work_blocks_a_collected_slot(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    assert fixture.run("outputs", "declare", "slot-a", "--none").returncode == 0
    assert fixture.collect().returncode == 0
    fixture.hand_off()
    (fixture.checkout / "scratch.txt").write_text("uncommitted\n")
    code, document = fixture.check()
    assert code == 1
    assert document["output_problems"] == []
    assert "dirty-checkout" in fixture.kinds(document, "remove_blockers")


def test_missing_required_and_oversized_outputs_write_no_receipt(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    result = fixture.collect()
    assert result.returncode == 3
    assert "required output repo=out/report.json isn't there" in result.stderr
    assert not list((fixture.root / "worktrees" / "outputs").rglob("receipt.*.json"))

    fixture.report(text="x" * 200)
    result = fixture.collect(mode="small")
    assert result.returncode == 3
    assert "over the store's ceiling" in result.stderr
    assert not list((fixture.root / "worktrees" / "outputs").rglob("receipt.*.json"))


def test_a_lying_plugin_refuses(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    fixture.report()
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    result = fixture.collect(mode="lying")
    assert result.returncode == 3
    assert "doesn't name the content it was given" in result.stderr
    assert not list((fixture.root / "worktrees" / "outputs").rglob("receipt.*.json"))


def test_symlinks_cannot_reach_outside_the_slot(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    secret = tmp_path / "secret.txt"
    secret.write_text("not this slot's output\n")
    (fixture.checkout / "out").mkdir()
    (fixture.checkout / "out" / "report.json").symlink_to(secret)
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    result = fixture.collect()
    assert result.returncode == 3, result.stdout + result.stderr
    assert not fixture.store.exists()

    (fixture.checkout / "out" / "report.json").unlink()
    (fixture.checkout / "out").rmdir()
    (fixture.checkout / "out").symlink_to(tmp_path)
    result = fixture.collect()
    assert result.returncode == 3
    assert "won't follow a symlink" in result.stderr


def test_an_earlier_generation_proves_nothing(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    report = fixture.report()
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    assert fixture.collect().returncode == 0
    fixture.hand_off()
    assert fixture.check()[0] == 0

    # An advance that carries nothing leaves the new lane undeclared.
    # The old declaration and receipt stay on disk, and neither may
    # govern it: the real recycle cases in the removal-gate suites
    # prove the command itself, while this pins the reader's answer.
    fixture.record["generation"] = 2
    fixture.record["agent"] = "agent-next"
    fixture.record["handoff"] = None
    fixture.write_active()
    code, document = fixture.check()
    assert code == 1
    assert fixture.kinds(document) == ["outputs-not-declared"]
    assert fixture.run("outputs", "declare", "slot-a", "--none").returncode == 0
    stale = fixture.run(
        "outputs", "declare", "slot-a", "--none", "--expected-generation", "1"
    )
    assert stale.returncode == 3


def test_declaration_rules(tmp_path: Path) -> None:
    fixture = _Fixture(tmp_path)
    for argv in (
        ("outputs", "declare", "slot-a"),
        ("outputs", "declare", "slot-a", "--output", "repo=../escape"),
        ("outputs", "declare", "slot-a", "--output", "repo=/etc/passwd"),
        ("outputs", "declare", "slot-a", "--output", "repo=.git/config"),
        ("outputs", "declare", "slot-a", "--output", "repo=HANDOFF.md"),
        ("outputs", "declare", "slot-a", "--output", "sibling=out/x"),
        ("outputs", "declare", "slot-a", "--none", "--output", "repo=out/x"),
        ("outputs", "declare", "slot-zzz", "--none"),
    ):
        result = fixture.run(*argv)
        assert result.returncode == 3, (argv, result.stdout, result.stderr)
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    # Redeclaring the same output is fine; making it optional isn't.
    assert fixture.run(
        "outputs", "declare", "slot-a", "--output", "repo=out/report.json"
    ).returncode == 0
    weaker = fixture.run(
        "outputs", "declare", "slot-a", "--optional-output", "repo=out/report.json"
    )
    assert weaker.returncode == 3
    many = fixture.run(
        "outputs", "declare", "slot-a",
        *[arg for index in range(64) for arg in ("--output", f"repo=out/{index}.json")],
    )
    assert many.returncode == 3
    assert "over the cap" in many.stderr
    assert fixture.run("outputs", "declare", "slot-a", "--none").returncode == 3
