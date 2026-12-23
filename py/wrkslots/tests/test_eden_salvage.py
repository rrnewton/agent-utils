"""Dead-owner Eden salvage on coordinator-authorized remove (#2824)."""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from typing import cast
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli
from wrkslots import eden
from wrkslots.tests.test_eden import _cli_args, _eden_project, _eden_validate_record, _write_row

pytestmark = pytest.mark.skipif(shutil.which("sl") is None, reason="sl is not available")


def _sl_env(tmp_path: Path) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    home = tmp_path / "home"
    home.mkdir(parents=True, exist_ok=True)
    env["HOME"] = str(home)
    return env


def _cwd_users(root: Path) -> list[int]:
    users: list[int] = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError:
        return users
    for entry in entries:
        if not entry.name.isdigit() or int(entry.name) == os.getpid():
            continue
        try:
            cwd = os.readlink(entry / "cwd")
        except OSError:
            continue
        if cwd == str(root) or cwd.startswith(str(root) + "/"):
            users.append(int(entry.name))
    return users


def _wait_for_detached_helpers(cwd: Path, *, timeout: float = 30.0) -> None:
    """Let a fixture ``sl`` call's detached helpers finish (#2065).

    Some hosts wrap ``sl`` in a launcher that leaves a detached helper
    behind after the foreground call exits, with the checkout as its
    working directory -- the ``sl`` counterpart of the git helper in
    git_stand_in.py, which covers only git.  Removal's shared lsof
    census correctly counts such a helper as a live holder and refuses
    on the snapshot, with no recheck, so a fixture that called ``sl``
    in the slot raced its own instrumentation.  No process is named or
    killed: this waits, bounded, until two consecutive passes find
    nothing working in ``cwd`` (one pass can list /proc just before a
    helper is forked by an intermediate that then exits).  A holder
    still there at the bound is left for the product to refuse.
    """

    root = cwd.resolve()
    deadline = time.monotonic() + timeout
    clean_passes = 0
    while clean_passes < 2:
        if not _cwd_users(root):
            clean_passes += 1
            continue
        clean_passes = 0
        if time.monotonic() >= deadline:
            return
        time.sleep(0.01)


def _run_sl(env: dict[str, str], *args: str, cwd: Path | None = None) -> str:
    sl = shutil.which("sl")
    assert sl is not None
    result = subprocess.run(
        [sl, "--config", "ui.username=Test <t@example.invalid>", *args],
        capture_output=True, text=True, env=env, timeout=120,
        cwd=None if cwd is None else str(cwd),
    )
    assert result.returncode == 0, f"sl {' '.join(args)}: {result.stderr}"
    if cwd is not None:
        _wait_for_detached_helpers(cwd)
    return result.stdout.strip()


class _RealSlEdenRunner:
    """Fake Eden daemon over a real Sapling working copy."""

    def __init__(self, env: dict[str, str], mount: Path, backing: Path) -> None:
        self.env = env
        self.mount = mount
        self.backing = backing
        self.calls: list[tuple[str, ...]] = []
        self.live = True
        self.not_mounted = False
        # A reboot's shape (#3382): the config still lists the
        # checkout, unmounted, while nothing answers for it. ``gone``
        # is Eden having taken it, so the list names it in neither form.
        self.daemon_down = False
        self.gone = False
        self.down_lists_plain = False
        self.corrupt_bundle = False
        # Real Eden can leave ``checked_out_revision`` at the base it
        # checked out while ``working_copy_parent`` follows Sapling's
        # ``.`` (#3372). Answering both from ``.``, as this fake used
        # to, is what hid salvage refusing every committed slot.
        self.checked_out_revision = _run_sl(
            env, "-R", str(mount), "log", "-r", ".", "-T", "{node}"
        )
        self.working_copy_parent: str | None = None
        self.omit_working_copy_parent = False

    def _sl(self, argv: Sequence[str]) -> tuple[int, str, str]:
        sl = shutil.which("sl")
        assert sl is not None
        result = subprocess.run(
            [sl, *[str(item) for item in argv[1:]]],
            capture_output=True, text=True, env=self.env, timeout=120,
        )
        return (result.returncode, result.stdout, result.stderr)

    def run_bytes(
        self, argv: Sequence[str], limit: int, sink: Callable[[bytes], None]
    ) -> tuple[int, int, str]:
        # The fixture's own Sapling, under the production contract:
        # chunks to the sink, never past the size the caller named.
        self.calls.append(tuple(argv))
        assert argv[0] == "sl", argv
        sl = shutil.which("sl")
        assert sl is not None
        result = subprocess.run(
            [sl, *[str(item) for item in argv[1:]]],
            capture_output=True, env=self.env, timeout=120,
        )
        sink(result.stdout[:limit])
        return (
            result.returncode, min(len(result.stdout), limit + 1),
            result.stderr.decode("utf-8", "replace"),
        )

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        self.calls.append(tuple(argv))
        if argv[0] == "sl":
            result = self._sl(argv)
            if self.corrupt_bundle and "bundle" in argv and result[0] == 0:
                bundle = Path(argv[-1])
                data = bytearray(bundle.read_bytes())
                data[len(data) // 2] ^= 0xFF
                bundle.write_bytes(bytes(data))
            return result
        if argv[0] == "systemctl":
            return (0, "", "")
        rest = list(argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:])
        if rest[:1] == ["socket"]:
            return (0, f"{argv[2]}/socket\n", "")
        if (self.daemon_down or self.gone) and rest[:1] == ["info"]:
            return (1, "", "daemon does not answer")
        if rest[:1] == ["info"]:
            revision = _run_sl(self.env, "-R", str(self.mount), "log", "-r", ".", "-T", "{node}")
            info: dict[str, str] = {
                "mount": str(self.mount),
                "state_dir": "/state",
                "backing_repo": str(self.backing),
                "checked_out_revision": self.checked_out_revision,
            }
            if not self.omit_working_copy_parent:
                info["working_copy_parent"] = self.working_copy_parent or revision
            return (0, json.dumps(info), "")
        if rest[:2] == ["redirect", "list"]:
            return (0, "[]", "")
        if rest[:1] == ["du"]:
            return (0, '{"orphaned_redirections": 0}', "")
        if rest[:1] == ["remove"]:
            self.live = False
            shutil.rmtree(self.mount, ignore_errors=True)
            return (0, "", "")
        if rest[:1] == ["list"]:
            if self.gone or not self.live:
                return (0, "", "")
            if self.not_mounted or (self.daemon_down and not self.down_lists_plain):
                return (0, f"{self.mount} (not mounted)\n", "")
            return (0, f"{self.mount}\n", "")
        return (0, "", "")


def _install_runner(
    monkeypatch: pytest.MonkeyPatch, runner: _RealSlEdenRunner
) -> None:
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", runner.run_bytes)


class _FakeUserManager:
    """The user manager beside a fake daemon (#3382).

    Starting the slot's unit is what brings the daemon and its mount
    back, and the host probe answers only while it's up, so the
    restart machinery runs for real against these answers.
    """

    def __init__(self, runner: _RealSlEdenRunner, *, fail_start: bool = False) -> None:
        self.runner = runner
        self.fail_start = fail_start
        self.calls: list[tuple[str, ...]] = []

    def __call__(
        self, argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        self.calls.append(tuple(argv))
        if argv[:1] == ["systemd-run"]:
            if self.runner.daemon_down or self.runner.gone:
                return (1, "", "mount does not read")
            return (0, f"{self.runner.mount}\n", "")
        if "show" in argv:
            return (0, "ActiveState=inactive\nLoadState=loaded\n", "")
        if "start" in argv:
            if self.fail_start:
                return (1, "", "unit failed to start")
            self.runner.daemon_down = False
            self.runner.not_mounted = False
            return (0, "", "")
        return (0, "", "")


def _install_manager(
    monkeypatch: pytest.MonkeyPatch,
    runner: _RealSlEdenRunner,
    *,
    fail_start: bool = False,
) -> _FakeUserManager:
    manager = _FakeUserManager(runner, fail_start=fail_start)
    monkeypatch.setattr(wrkslots_cli, "_eden_manager_runner", manager)
    monkeypatch.setattr(
        wrkslots_cli, "_eden_socket_connect",
        lambda _path, _timeout: not runner.daemon_down,
    )
    return manager


class _Fixture:
    def __init__(
        self, tmp_path: Path, *, extra_yml: str = "", handoff: bool = True,
        rich_base: bool = False,
    ) -> None:
        self.tmp_path = tmp_path
        self.env = _sl_env(tmp_path)
        self.root = _eden_project(tmp_path)
        if extra_yml:
            yml = self.root / ".wrkslots.yml"
            yml.write_text(yml.read_text() + extra_yml)
        self.config = wrkslots_cli._load_config(str(self.root), "node-a")
        self.backing = tmp_path / "backing"
        _run_sl(self.env, "init", str(self.backing))
        (self.backing / "a.txt").write_text("one\n")
        (self.backing / "b.txt").write_text("bee\n")
        (self.backing / "c.txt").write_text("cee\n")
        (self.backing / ".gitignore").write_text("*.log\n")
        _run_sl(self.env, "-R", str(self.backing), "add", "a.txt", "b.txt", "c.txt", ".gitignore", cwd=self.backing)
        if rich_base:
            # Binary, executable, symlink and awkward-but-legal
            # paths in the base itself (#3187 slice 0): a later
            # commit would be a draft, not a parent version.
            rich = {
                "bin.dat": b"\x00\xffparent\x00\n",
                "exec.sh": b"#!/bin/sh\necho parent\n",
                "gone.bin": b"\xff\x00gone\n",
                "glob[1]*?.txt": b"glob parent\n",
                "with space.txt": b"space parent\n",
                "-dash.txt": b"dash parent\n",
                "colon:name.txt": b"colon parent\n",
            }
            for name, data in rich.items():
                (self.backing / name).write_bytes(data)
            (self.backing / "exec.sh").chmod(0o755)
            (self.backing / "link-parent").symlink_to("a.txt")
            for name in [*rich, "link-parent"]:
                _run_sl(self.env, "-R", str(self.backing), "add", "--",
                        f"path:{name}", cwd=self.backing)
        _run_sl(self.env, "-R", str(self.backing), "commit", "-m", "base")
        self.base = _run_sl(self.env, "-R", str(self.backing), "log", "-r", ".", "-T", "{node}")
        self.slot_path = wrkslots_cli._slot_directory(self.config, "eden-a", "agent")
        (self.slot_path / ".eden-state").mkdir(parents=True)
        self.mount = self.slot_path / "checkout"
        _run_sl(self.env, "clone", str(self.backing), str(self.mount))
        shutil.rmtree(self.mount / ".hg" / "store")
        (self.mount / ".hg" / "sharedpath").write_text(str(self.backing / ".hg") + "\n")
        self.runner = _RealSlEdenRunner(self.env, self.mount, self.backing)
        identity = wrkslots_cli._read_process_identity(os.getpid())
        self.record = wrkslots_cli.ActiveRecord(
            slot="eden-a", agent="agent-eden-a", task="task-1", purpose="testing",
            slot_type="agent", machine="node-a", generation=1,
            created_at="2026-11-15T00:00:00Z", heartbeat_at="2026-11-15T00:00:00Z",
            heartbeat_ttl_seconds=60,
            owner=dataclasses.replace(identity, pid=2_147_483_647),
            coordinator_lease=identity, coordinator_recovery_note=None,
            handoff=(
                wrkslots_cli.Handoff(
                    recorded_at="2026-11-15T00:00:00Z",
                    validation=("eden salvage tests",), limitations=(), continuation="done",
                ) if handoff else None
            ),
            checkouts=(
                wrkslots_cli.Checkout(
                    name="main",
                    path=self.mount.relative_to(self.config.root).as_posix(),
                    repository=str(self.backing), branch=eden.EDEN_BRANCH,
                    start_point=self.base, remote=eden.EDEN_REMOTE,
                    remote_url_sha256="b" * 64, landed_ref=eden.EDEN_LANDED_REF,
                    head=self.base, containing_remote_refs=(), vcs="eden",
                ),
            ),
        )
        _write_row(self.config, self.record)
        self.write_ledger(())

    def write_ledger(self, nodes: tuple[str, ...]) -> None:
        wrkslots_cli._write_eden_draft_ledger(
            wrkslots_cli._eden_draft_ledger_path(self.config, self.record.checkouts[0]),
            eden.DraftLedger(slot="eden-a", checkout="main", generation=1,
                             nodes=tuple(sorted(nodes)),
                             captured_at="2026-11-15T00:00:00Z", last_error=None),
        )

    def sl(self, *args: str) -> str:
        return _run_sl(self.env, "-R", str(self.mount), *args, cwd=self.mount)

    def commit(self, message: str) -> str:
        self.sl("commit", "-m", message)
        return self.sl("log", "-r", ".", "-T", "{node}")

    def make_base_public(self) -> None:
        # Sapling marks a childless commit public only once a draft
        # descendant exists; the dummy child is then disowned in the
        # ledger, as another checkout's draft would be judged.
        tip = self.sl("log", "-r", ".", "-T", "{node}")
        (self.mount / "dummy.txt").write_text("dummy\n")
        self.sl("add", "dummy.txt")
        self.sl("commit", "-m", "dummy child", "dummy.txt")
        dummy = self.sl("log", "-r", ".", "-T", "{node}")
        self.sl("goto", tip)
        for hgrc in (self.mount / ".hg" / "hgrc", self.backing / ".hg" / "hgrc"):
            existing = hgrc.read_text() if hgrc.exists() else ""
            hgrc.write_text(existing + "\n[extensions]\nremotenames=!\n")
        self.sl("phase", "-p", "-r", self.base)
        _run_sl(self.env, "-R", str(self.backing), "phase", "-p", "-r", self.base)
        assert self.sl("log", "-r", self.base, "-T", "{phase}") == "public"
        ledger = wrkslots_cli._load_eden_draft_ledger(
            wrkslots_cli._eden_draft_ledger_path(self.config, self.record.checkouts[0]),
            slot="eden-a", checkout=self.record.checkouts[0], generation=1,
        )
        assert ledger is not None
        wrkslots_cli._write_eden_draft_ledger(
            wrkslots_cli._eden_draft_ledger_path(self.config, self.record.checkouts[0]),
            dataclasses.replace(
                ledger,
                disowned=((dummy, "test", "2026-11-15T00:00:00Z"),),
            ),
        )

    def remove_args(self, *extra: str) -> object:
        return _cli_args(
            self.root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
            "--expected-generation", "1", *extra,
        )

    def receipts(self) -> list[Path]:
        return sorted(self.config.control.rglob("wrkslots-salvage/**/receipt.json"))


def _receipt(fixture: _Fixture) -> tuple[Path, dict[str, object]]:
    receipts = fixture.receipts()
    assert len(receipts) == 1, receipts
    return receipts[0], cast(
        "dict[str, object]", json.loads(receipts[0].read_text())
    )


def _active_validation(fixture: _Fixture) -> tuple[str, ...]:
    rows = wrkslots_cli._load_active(fixture.config).slots
    assert len(rows) == 1 and rows[0].handoff is not None
    return rows[0].handoff.validation


def _archived_validation(fixture: _Fixture) -> list[str]:
    records = wrkslots_cli._load_archive(fixture.config).records
    assert len(records) == 1
    return cast("list[str]", records[0]["validation"])


def _rows(receipt: dict[str, object], key: str) -> list[dict[str, object]]:
    return cast("list[dict[str, object]]", receipt[key])


def _obj(receipt: dict[str, object], key: str) -> dict[str, object]:
    return cast("dict[str, object]", receipt[key])


def _text(row: dict[str, object], key: str) -> str:
    return cast("str", row[key])


def _custody(receipt: dict[str, object]) -> list[dict[str, object]]:
    return _rows(_obj(receipt, "unjudged_custody"), "candidates")


def _sl_commands(fixture: _Fixture, name: str) -> list[tuple[str, ...]]:
    return [
        call for call in fixture.runner.calls
        if call[0] == "sl" and name in call
    ]


def _exported(fixture: _Fixture) -> set[str]:
    return {
        call[call.index("-r") + 1] for call in _sl_commands(fixture, "export")
    }


def test_untracked_file_salvaged_and_slot_removed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_bytes(b"untracked \x00\xff work\n")
    fixture.make_base_public()
    expected = hashlib.sha256(b"untracked \x00\xff work\n").hexdigest()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert wrkslots_cli._load_active(fixture.config).slots == ()
    assert not fixture.slot_path.exists()
    receipt_path, receipt = _receipt(fixture)
    archive = receipt_path.parent
    assert archive.parent.name == "1"
    assert "-eden-" in archive.name
    copied = archive / "files" / "notes.txt"
    assert copied.read_bytes() == b"untracked \x00\xff work\n"
    assert hashlib.sha256(copied.read_bytes()).hexdigest() == expected
    assert any(
        item["path"] == "notes.txt" and item["sha256"] == expected
        for item in _rows(receipt, "files")
    )
    assert receipt["result"] == "verified"
    # Nothing needs proving in a clone here (#3187): the re-hash is
    # the proof an untracked file has, and there's no draft patch
    # or working-copy patch to import.
    assert _sl_commands(fixture, "clone") == []


def test_dirty_tracked_file_preserved_with_parent_hash_and_patch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    receipt_path, receipt = _receipt(fixture)
    assert (receipt_path.parent / "files" / "a.txt").read_text() == "two\n"
    entry = next(
        item for item in _rows(receipt, "files") if item["path"] == "a.txt"
    )
    assert entry["parent_filenode"] is None
    parent = next(
        item for item in _rows(receipt, "parent_files")
        if item["path"] == "a.txt"
    )
    assert parent["sha256"] == hashlib.sha256(b"one\n").hexdigest()
    assert (receipt_path.parent / "parent" / "a.txt").read_bytes() == b"one\n"
    patch = _obj(receipt, "working_copy_patch")
    patch_text = (receipt_path.parent / _text(patch, "path")).read_text()
    assert "+two" in patch_text


def test_unaccounted_draft_bundle_unbundles_exact_nodes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    draft = fixture.commit("own draft")
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    receipt_path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [draft]
    bundle = receipt_path.parent / _text(_obj(receipt, "bundle"), "path")
    scratch = tmp_path / "verify-scratch"
    _run_sl(fixture.env, "init", str(scratch))
    seed = tmp_path / "seed.bundle"
    _run_sl(fixture.env, "-R", str(fixture.backing), "bundle", "-r", fixture.base,
            "--base", "null", str(seed))
    _run_sl(fixture.env, "-R", str(scratch), "unbundle", str(seed))
    before = set(_run_sl(fixture.env, "-R", str(scratch), "log", "--hidden",
                         "-r", "all()", "-T", "{node}\n").split())
    _run_sl(fixture.env, "-R", str(scratch), "unbundle", str(bundle))
    after = set(_run_sl(fixture.env, "-R", str(scratch), "log", "--hidden",
                        "-r", "all()", "-T", "{node}\n").split())
    assert after - before == {draft}
    assert _run_sl(fixture.env, "-R", str(scratch), "log", "-r", draft,
                   "-T", "{p1node}") == fixture.base


def test_abandoned_stack_between_captures_takes_custody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A draft stack built and abandoned between ledger captures,
    # with the working copy back at its recorded base and a clean
    # tree, is in neither the ledger nor the current stack. The old
    # census archived it, along with every other unrecorded draft in
    # the shared store, which is how a clean review slot came to
    # export 701 foreign drafts and die on a November merge (#3187).
    # Custody keeps the guarantee that matters instead: the receipt
    # names the stack against the backing repository, and the stack
    # itself stays readable there after the slot is gone, because
    # `eden remove` never had the backing to destroy.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("abandoned\n")
    abandoned = fixture.commit("abandoned stack")
    fixture.sl("goto", fixture.base)
    assert fixture.sl("status") == ""

    # Custody alone still needs the gated path, since the receipt is
    # the point of the archive, so an unauthorized removal refuses
    # and archives nothing rather than removing clean.
    with pytest.raises(wrkslots_cli.Refusal, match="coordinator-authorized"):
        fixture.remove_args().handler(fixture.remove_args())  # type: ignore[attr-defined]
    assert fixture.receipts() == []
    assert fixture.mount.is_dir()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert wrkslots_cli._load_active(fixture.config).slots == ()
    receipt_path, receipt = _receipt(fixture)
    assert _rows(receipt, "drafts") == []
    assert receipt["bundle"] is None
    assert _obj(receipt, "manifest")["drafts"] == []
    assert _obj(receipt, "unjudged_custody")["backing_repo"] == str(
        fixture.backing
    )
    custody = _custody(receipt)
    assert [_text(item, "node") for item in custody] == [abandoned]
    assert custody[0]["author"] == "Test <t@example.invalid>"
    assert custody[0]["subject"] == "abandoned stack"
    assert isinstance(custody[0]["date"], int) and custody[0]["date"]
    assert receipt["result"] == "verified"
    # A receipt and nothing else, and no call that could have written
    # more: the argv set is the evidence, since a bundle or a clone
    # that happened to be cheap on a scratch store wouldn't be cheap
    # on the host that found this.
    assert [item.name for item in receipt_path.parent.iterdir()] == [
        "receipt.json"
    ]
    for name in ("export", "bundle", "clone", "unbundle", "import"):
        assert _sl_commands(fixture, name) == [], name
    # The stack outlived the slot where it always was.
    assert _run_sl(
        fixture.env, "-R", str(fixture.backing), "log", "--hidden",
        "-r", abandoned, "-T", "{desc}",
    ) == "abandoned stack"
    assert _run_sl(
        fixture.env, "-R", str(fixture.backing), "cat", "-r", abandoned,
        "--", "path:a.txt",
    ) == "abandoned"


def test_a_foreign_store_doesnt_enter_an_owned_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The archive that found #3187, in miniature: a sibling's amended
    # stack with its hidden predecessor, a merge of two foreign
    # branches, and a draft a sibling's ledger records, all in the
    # store beside one draft this slot's ledger owns. Siblings only
    # mark exact nodes, so every amended version arrives unrecorded,
    # and the old census bundled the lot as this checkout's work. Now
    # the ledger draft is the archive, the unrecorded drafts are
    # custody rows, and the sibling's draft is neither, since that
    # slot is still its judge.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "f.txt").write_text("foreign\n")
    fixture.sl("add", "f.txt")
    foreign_old = fixture.commit("foreign stack")
    (fixture.mount / "f.txt").write_text("foreign amended\n")
    fixture.sl("amend", "-m", "foreign stack amended")
    foreign_new = fixture.sl("log", "-r", ".", "-T", "{node}")
    assert foreign_new != foreign_old
    sides = []
    for name in ("m1.txt", "m2.txt"):
        fixture.sl("goto", fixture.base)
        (fixture.mount / name).write_text(f"{name}\n")
        fixture.sl("add", name)
        sides.append(fixture.commit(f"merge side {name}"))
    fixture.sl("merge", "--noconflict", sides[0])
    foreign_merge = fixture.sl("log", "-r", ".", "-T", "{node}")
    fixture.sl("goto", fixture.base)
    (fixture.mount / "s.txt").write_text("sibling\n")
    fixture.sl("add", "s.txt")
    sibling = fixture.commit("sibling recorded")
    fixture.sl("goto", fixture.base)
    (fixture.mount / "a.txt").write_text("own\n")
    own = fixture.commit("own draft")
    # The sibling ledger itself is read in test_eden.py; what's under
    # test here is what the census does with the mark it returns.
    monkeypatch.setattr(
        wrkslots_cli, "_sibling_draft_nodes",
        lambda *a, **k: ((sibling,), {sibling: "eden-b"}),
    )

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    _path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [own]
    bundle = _obj(receipt, "bundle")
    assert cast("list[str]", bundle["nodes"]) == [own]
    assert cast("list[str]", bundle["bases"]) == [fixture.base]
    assert {_text(item, "node") for item in _custody(receipt)} == {
        foreign_old, foreign_new, foreign_merge, *sides
    }
    subjects = {
        _text(item, "node"): item["subject"] for item in _custody(receipt)
    }
    assert subjects[foreign_old] == "foreign stack"
    assert subjects[foreign_new] == "foreign stack amended"
    assert sibling not in subjects
    # One export and one bundle rev, both of them this slot's, and
    # the clone still runs because that draft's patch needs it.
    assert _exported(fixture) == {own}
    bundles = _sl_commands(fixture, "bundle")
    assert bundles and all(call.count("-r") == 1 for call in bundles)
    assert _sl_commands(fixture, "clone")
    assert receipt["result"] == "verified"
    # Every foreign draft is where it was, hidden predecessor
    # included, which is what makes a custody row enough.
    for node in (foreign_old, foreign_new, foreign_merge, sibling):
        assert _run_sl(
            fixture.env, "-R", str(fixture.backing), "log", "--hidden",
            "-r", node, "-T", "{node}",
        ) == node


def test_a_failed_capture_recovers_on_its_custody_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A recorded capture failure doesn't refuse salvage (#3187): the
    # census covers the unrecorded candidates, hidden drafts
    # included, so this stack the failed capture never recorded is
    # named in the receipt. It isn't unfiltered -- a rewrite
    # relative of a recorded draft stays accounted, which the case
    # below this one pins -- while a clean store with the same
    # error still refuses in the handoff tail. The removal then dies after `eden remove`,
    # so recovery has to finish from the receipt alone -- no working
    # copy, no bundle, and still no clone of the backing.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("missed by the capture\n")
    missed = fixture.commit("missed by the capture")
    fixture.sl("goto", fixture.base)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        slot="eden-a", checkout=fixture.record.checkouts[0], generation=1,
    )
    assert ledger is not None
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        dataclasses.replace(
            ledger, last_error="Sapling accounting failed: boom"
        ),
    )
    real_update = wrkslots_cli._finish_state_update
    interrupted = False

    def interrupt_once(*a: object, **k: object) -> object:
        nonlocal interrupted
        if not interrupted:
            interrupted = True
            raise wrkslots_cli.Refusal("simulated interruption after eden remove")
        return real_update(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_state_update", interrupt_once)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="simulated interruption"):
        args.handler(args)  # type: ignore[attr-defined]
    assert not fixture.mount.exists()
    assert wrkslots_cli._outstanding_journals(fixture.config)
    _path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _custody(receipt)] == [missed]

    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    assert recover.handler(recover) == 0
    assert wrkslots_cli._load_active(fixture.config).slots == ()
    for name in ("export", "bundle", "clone"):
        assert _sl_commands(fixture, name) == [], name
    assert _run_sl(
        fixture.env, "-R", str(fixture.backing), "log", "--hidden",
        "-r", missed, "-T", "{desc}",
    ) == "missed by the capture"


def test_a_recorded_drafts_predecessor_is_accounted_not_custody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The width of the failed-capture claim (#3187 custody review).
    # This slot's ledger records an amended draft under a recorded
    # capture failure, and its hidden predecessor lands in neither
    # custody nor the bundle, because the candidate census accounts
    # for the ledger's predecessors before it lists anything.
    # That's finish accounting's attribution rule, not a gap
    # custody closes, so the guide mustn't promise an unfiltered
    # census. Enumeration alone settles it, while the rebased case
    # at the end of this file proves a rewritten draft's removal.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("v1\n")
    predecessor = fixture.commit("own v1")
    (fixture.mount / "a.txt").write_text("v2\n")
    fixture.sl("amend", "-m", "own v2")
    current = fixture.sl("log", "-r", ".", "-T", "{node}")
    assert current != predecessor
    fixture.sl("goto", fixture.base)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        slot="eden-a", checkout=fixture.record.checkouts[0], generation=1,
    )
    assert ledger is not None
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        dataclasses.replace(
            ledger, nodes=(current,),
            last_error="Sapling accounting failed: boom",
        ),
    )

    manifest = wrkslots_cli._enumerate_eden_manifest(
        fixture.config, fixture.record, fixture.record.checkouts[0]
    )
    assert [draft.node for draft in manifest.drafts] == [current]
    assert manifest.bundle_nodes == (current,)
    assert manifest.unjudged_custody == ()
    assert predecessor not in manifest.bundle_nodes


def test_an_orphan_appearing_after_a_clean_census_refuses_then_reruns(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The other side of custody counting as needed (#3187). Once a
    # proof stands, sibling activity can't invalidate it, because
    # the digest doesn't carry the shared store. A census that saw
    # no candidates holds no proof, though, and no salvage runs
    # under the locks or in the unlocked finish, so an orphan
    # appearing after it refuses rather than losing its context
    # quietly. The rerun's pre-lock census records the custody.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    real_begin = wrkslots_cli._begin_finish
    added: list[str] = []

    def orphan_then_begin(*a: object, **k: object) -> object:
        if not added:
            (fixture.mount / "a.txt").write_text("meanwhile\n")
            added.append(fixture.commit("meanwhile"))
            fixture.sl("goto", fixture.base)
        return real_begin(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", orphan_then_begin)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="Eden salvage needed"):
        args.handler(args)  # type: ignore[attr-defined]
    assert added and fixture.mount.is_dir()
    assert fixture.receipts() == []
    assert not any(
        call[0] == "eden" and "remove" in call for call in fixture.runner.calls
    )

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", real_begin)
    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    _path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _custody(receipt)] == added
    assert _sl_commands(fixture, "clone") == []


def test_foreign_parent_ancestry_bundled_and_patch_verified(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The salvaged draft's parent is a foreign (disowned) draft:
    # it is not a salvaged draft row, but the bundle must carry it
    # as an intermediate ancestor and the child's patch must still
    # import exactly at that parent (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "p.txt").write_text("parent\n")
    fixture.sl("add", "p.txt")
    parent = fixture.commit("foreign parent")
    (fixture.mount / "c.txt").write_text("child\n")
    fixture.sl("add", "c.txt")
    child = fixture.commit("own child")
    fixture.sl("goto", fixture.base)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        slot="eden-a", checkout=fixture.record.checkouts[0], generation=1,
    )
    assert ledger is not None
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        dataclasses.replace(
            ledger,
            nodes=(child,),
            disowned=tuple(
                sorted((*ledger.disowned, (parent, "test", "2026-11-15T00:00:00Z")))
            ),
        ),
    )

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    _path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [child]
    bundle_nodes = cast("list[str]", _obj(receipt, "bundle")["nodes"])
    assert set(bundle_nodes) == {parent, child}
    patch_results = {
        _text(item, "node"): _text(item, "result")
        for item in _rows(_obj(receipt, "verification"), "patches")
    }
    assert patch_results[child] == "import-verified"
    assert receipt["result"] == "verified"


def test_root_draft_without_public_ancestor_salvaged(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A root draft has no public ancestor: its bundle is made
    # with --base null and its patch imports at the null parent
    # (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    fixture.sl("goto", "null")
    (fixture.mount / "root.txt").write_text("root\n")
    fixture.sl("add", "root.txt")
    root = fixture.commit("root draft")
    assert fixture.sl("log", "-r", root, "-T", "{p1node}") == "0" * 40

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    receipt_path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [root]
    bundle = _obj(receipt, "bundle")
    assert cast("list[str]", bundle["bases"]) == []
    assert cast("list[str]", bundle["nodes"]) == [root]
    assert receipt["result"] == "verified"
    scratch = tmp_path / "root-scratch"
    _run_sl(fixture.env, "init", str(scratch))
    _run_sl(
        fixture.env, "-R", str(scratch), "unbundle",
        str(receipt_path.parent / _text(bundle, "path")),
    )
    assert _run_sl(
        fixture.env, "-R", str(scratch), "log", "-r", root, "-T", "{node}"
    ) == root


def test_hidden_and_merge_drafts_salvaged(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "x.txt").write_text("x\n")
    fixture.sl("add", "x.txt")
    side = fixture.commit("side")
    fixture.sl("goto", fixture.base)
    (fixture.mount / "y.txt").write_text("y\n")
    fixture.sl("add", "y.txt")
    other = fixture.commit("other")
    fixture.sl("merge", "--noconflict", side)
    merge = fixture.sl("log", "-r", ".", "-T", "{node}")
    (fixture.mount / "h.txt").write_text("h\n")
    fixture.sl("add", "h.txt")
    hidden = fixture.commit("hidden draft")
    fixture.write_ledger((hidden,))
    fixture.sl("hide", "-r", hidden)
    fixture.sl("goto", merge)
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    _path, receipt = _receipt(fixture)
    nodes = {_text(item, "node") for item in _rows(receipt, "drafts")}
    assert nodes == {side, other, merge, hidden}
    merge_entry = next(
        item for item in _rows(receipt, "drafts") if item["node"] == merge
    )
    assert sorted(cast("list[str]", merge_entry["parents"])) == sorted(
        [side, other]
    )
    patch_results = {
        _text(item, "node"): _text(item, "result")
        for item in _rows(_obj(receipt, "verification"), "patches")
    }
    assert patch_results[merge] == "bundle-only"
    assert patch_results[hidden] == "import-verified"
    bundle_nodes = cast("list[str]", _obj(receipt, "bundle")["nodes"])
    assert set(bundle_nodes) == nodes
    # The merge draft's patch proof is unavailable, so the
    # receipt records a downgraded result with per-item proof
    # levels instead of claiming full verification (#2824 cold
    # review); removal still proceeded on the bundle proof.
    assert receipt["result"] == "verified-downgraded"
    verification = _obj(receipt, "verification")
    assert verification["proof_level"] == "downgraded"
    draft_levels = _obj(_obj(verification, "proof_levels"), "drafts")
    assert draft_levels[merge] == "bundle-only"
    assert draft_levels[hidden] == "import-verified"
    merge_row = next(
        item for item in _rows(receipt, "drafts") if item["node"] == merge
    )
    assert merge_row["proof"] == "bundle-only"
    # The merge wasn't exported (#3187), because `sl export --git`
    # diffs one against its first parent and verification only ever
    # re-hashed the result. Its patch file is a header record naming
    # the bundle as the carrier, in the merge's own place in the
    # numbering, so the receipt keeps its shape for an older reader.
    assert _exported(fixture) == {side, other, hidden}
    record = (_path.parent / _text(merge_row, "patch")).read_text()
    assert f"node: {merge}" in record
    assert side in record and other in record
    assert "carrier: drafts.bundle" in record
    assert "diff --git" not in record
    assert _sl_commands(fixture, "clone")  # the other patches need it


def test_an_owned_merge_alone_needs_no_export_or_clone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The ledger owns the merge and nothing else, with the working
    # copy back at its base, so the merge's parents are unjudged
    # custody and intermediate bundle ancestors at once (#3187). The
    # bundle proof is the whole proof a merge has, so neither the
    # salvage nor the full read-back before `eden remove` exports
    # anything or clones the backing graph to import a record nobody
    # imports.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    sides = []
    for name in ("x.txt", "y.txt"):
        fixture.sl("goto", fixture.base)
        (fixture.mount / name).write_text(f"{name}\n")
        fixture.sl("add", name)
        sides.append(fixture.commit(f"side {name}"))
    fixture.sl("merge", "--noconflict", sides[0])
    merge = fixture.sl("log", "-r", ".", "-T", "{node}")
    fixture.sl("goto", fixture.base)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        slot="eden-a", checkout=fixture.record.checkouts[0], generation=1,
    )
    assert ledger is not None
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        dataclasses.replace(ledger, nodes=(merge,)),
    )

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    receipt_path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [merge]
    assert set(cast("list[str]", _obj(receipt, "bundle")["nodes"])) == {
        merge, *sides
    }
    assert {_text(item, "node") for item in _custody(receipt)} == set(sides)
    assert receipt["result"] == "verified-downgraded"
    verification = _obj(receipt, "verification")
    assert verification["bundle"] == "verified"
    assert _rows(verification, "patches") == [{
        "node": merge, "result": "bundle-only",
        "reason": "merge draft; covered by the bundle proof",
    }]
    assert _sl_commands(fixture, "export") == []
    assert _sl_commands(fixture, "clone") == []
    assert _sl_commands(fixture, "unbundle")
    # The bundle really reconstructs the merge, which is the claim
    # the header record makes in place of a patch.
    scratch = tmp_path / "merge-scratch"
    _run_sl(fixture.env, "init", str(scratch))
    seed = tmp_path / "merge-seed.bundle"
    _run_sl(fixture.env, "-R", str(fixture.backing), "bundle", "-r",
            fixture.base, "--base", "null", str(seed))
    _run_sl(fixture.env, "-R", str(scratch), "unbundle", str(seed))
    _run_sl(fixture.env, "-R", str(scratch), "unbundle",
            str(receipt_path.parent / "drafts.bundle"))
    assert set(_run_sl(
        fixture.env, "-R", str(scratch), "log", "-r", merge,
        "-T", "{p1node} {p2node}",
    ).split()) == set(sides)


def test_custody_is_the_archive_snapshot_and_binds_the_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Custody sits outside the digest (#3187), and the readings
    # that follow have to keep their real width. A sibling
    # committing after the archive stands doesn't invalidate the
    # proof or make salvage rewrite this slot's own work, since
    # reuse keeps the snapshot the archive was created with. A
    # list edited while that proof stands in memory fails by
    # name, because the re-check binds the receipt to the proof
    # rather than to itself; between attempts nobody holds the
    # snapshot, so a well-formed list is the one reuse adopts,
    # and only the hollow shape below can't be adopted. A
    # malformed list is no proof to a caller that can salvage
    # again and a refusal to one that can't. An older archive
    # with real content and no key rides the filenode recovery
    # case, since a custody-only receipt with its key deleted
    # isn't an older archive at all.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("first orphan\n")
    first = fixture.commit("first orphan")
    fixture.sl("goto", fixture.base)
    proof = _salvage_direct(fixture)
    assert proof.manifest.unjudged_custody is not None
    assert [item.node for item in proof.manifest.unjudged_custody] == [first]

    (fixture.mount / "b.txt").write_text("sibling meanwhile\n")
    second = fixture.commit("sibling meanwhile")
    fixture.sl("goto", fixture.base)
    reused = _salvage_direct(fixture)
    assert reused.archive_dir == proof.archive_dir
    assert reused.manifest.unjudged_custody == proof.manifest.unjudged_custody
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert [_text(item, "node") for item in _custody(receipt)] == [first]
    assert second != first
    # The full re-check enumerates a store that has moved and still
    # passes, with no clone for a receipt-only archive.
    wrkslots_cli._assert_eden_salvage_current(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        reused, full_verify=True,
    )
    assert _sl_commands(fixture, "clone") == []

    # Between attempts, a well-formed edited list becomes the
    # snapshot reuse adopts (#3187 custody review). Nobody can
    # tell it from a store a sibling moved, and comparing custody
    # against a fresh census here would let sibling activity
    # invalidate a standing proof, so the edited subject rides
    # through reuse and the full re-check alike.
    _custody(receipt)[0]["subject"] = "edited between attempts"
    proof.receipt_path.write_text(json.dumps(receipt))
    adopted = _salvage_direct(fixture)
    assert adopted.archive_dir == proof.archive_dir
    assert adopted.manifest.unjudged_custody is not None
    assert [
        item.subject for item in adopted.manifest.unjudged_custody
    ] == ["edited between attempts"]
    wrkslots_cli._assert_eden_salvage_current(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        adopted, full_verify=True,
    )
    reused = adopted
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)

    _custody(receipt)[0]["subject"] = "edited after salvage"
    proof.receipt_path.write_text(json.dumps(receipt))
    with pytest.raises(wrkslots_cli.Refusal, match="unjudged-custody"):
        wrkslots_cli._assert_eden_salvage_current(
            fixture.config, fixture.record, fixture.record.checkouts[0],
            reused, full_verify=True,
        )

    _obj(receipt, "unjudged_custody")["backing_repo"] = "/somewhere/else"
    proof.receipt_path.write_text(json.dumps(receipt))
    assert wrkslots_cli._find_eden_salvage_proof(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        (fixture.config.control,), digest=proof.digest,
        expected_parents=proof.manifest.parents,
    ) is None
    with pytest.raises(wrkslots_cli.Refusal, match="custody"):
        wrkslots_cli._find_eden_salvage_proof(
            fixture.config, fixture.record, fixture.record.checkouts[0],
            (fixture.config.control,),
        )

def test_hollow_receipt_is_only_the_shape_no_version_wrote() -> None:
    # The invariant at its exact width (#3187 custody review): each
    # reason ``needed`` has ever had is enough on its own, so an
    # older archive with files, drafts or a moved revision and no
    # custody key still reads as an archive, and so does a
    # custody-only one. Only the shape with none of the four is
    # hollow. Custody parses first, too, since the digest lookup
    # gets its malformed-list answer from this check and a
    # malformed list beside real files mustn't short-circuit past it.
    def receipt(**overrides: object) -> dict[str, object]:
        base: dict[str, object] = {
            "backing_repo": "/backing",
            "source_revision": "a" * 40,
            "recorded_head": "a" * 40,
            "manifest": {"files": [], "drafts": []},
        }
        base.update(overrides)
        return base

    custody = {"backing_repo": "/backing", "candidates": [{
        "node": "c" * 40, "author": "Test", "date": 1, "subject": "orphan",
    }]}
    assert wrkslots_cli._eden_hollow_receipt(receipt())
    assert wrkslots_cli._eden_hollow_receipt(receipt(unjudged_custody={
        "backing_repo": "/backing", "candidates": [],
    }))
    for real in (
        receipt(manifest={"files": [{}], "drafts": []}),
        receipt(manifest={"files": [], "drafts": [{}]}),
        receipt(source_revision="b" * 40),
        receipt(unjudged_custody=custody),
    ):
        assert not wrkslots_cli._eden_hollow_receipt(real)
    with pytest.raises(wrkslots_cli.Refusal, match="custody"):
        wrkslots_cli._eden_hollow_receipt(receipt(
            manifest={"files": [{}], "drafts": []},
            unjudged_custody={"backing_repo": "/elsewhere", "candidates": []},
        ))


def test_a_hollow_or_malformed_custody_archive_is_repaired_by_salvage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Custody is the only thing this archive preserves (#3187
    # custody review), so emptying or deleting its list between
    # attempts can't leave a proof behind: the old ``needed``
    # required entries, drafts or a moved revision, and no version
    # wrote the shape that's left. Verification fails it by name,
    # the manifest rebuild refuses it, and the digest lookup gives
    # the same no-proof answer a malformed list gets -- finding it
    # would skip the salvage that repairs it and refuse under the
    # locks instead. The standalone lookup a gone checkout takes
    # refuses. Salvage itself then moves each damaged archive aside
    # and rewrites it from the current census, sibling included,
    # which pins the malformed list's repair through salvage rather
    # than through the lookup alone.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("first orphan\n")
    first = fixture.commit("first orphan")
    fixture.sl("goto", fixture.base)
    proof = _salvage_direct(fixture)
    (fixture.mount / "b.txt").write_text("sibling meanwhile\n")
    second = fixture.commit("sibling meanwhile")
    fixture.sl("goto", fixture.base)
    current = sorted([first, second])

    for label, suffix in (
        ("emptied", ".failed"), ("deleted", ".failed-2"),
        ("malformed", ".failed-3"),
    ):
        receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
        assert receipt["result"] == "verified", label
        assert _rows(receipt, "files") == [] and _rows(receipt, "drafts") == []
        assert receipt["source_revision"] == receipt["recorded_head"]
        if label == "emptied":
            _obj(receipt, "unjudged_custody")["candidates"] = []
        elif label == "deleted":
            del receipt["unjudged_custody"]
        else:
            _obj(receipt, "unjudged_custody")["backing_repo"] = "/somewhere/else"
        proof.receipt_path.write_text(json.dumps(receipt))

        if label == "malformed":
            with pytest.raises(wrkslots_cli.Refusal, match="custody"):
                wrkslots_cli._verify_eden_archive_files(
                    proof.archive_dir, receipt
                )
            with pytest.raises(wrkslots_cli.Refusal, match="custody"):
                wrkslots_cli._manifest_from_receipt(receipt, proof.archive_dir)
        else:
            assert wrkslots_cli._verify_eden_archive_files(
                proof.archive_dir, receipt
            ) == "hollow-archive", label
            with pytest.raises(wrkslots_cli.Refusal, match="hollow-archive"):
                wrkslots_cli._manifest_from_receipt(receipt, proof.archive_dir)
        assert wrkslots_cli._find_eden_salvage_proof(
            fixture.config, fixture.record, fixture.record.checkouts[0],
            (fixture.config.control,), digest=proof.digest,
            expected_parents=proof.manifest.parents,
        ) is None, label
        with pytest.raises(
            wrkslots_cli.Refusal,
            match="custody" if label == "malformed" else "hollow-archive",
        ):
            wrkslots_cli._find_eden_salvage_proof(
                fixture.config, fixture.record, fixture.record.checkouts[0],
                (fixture.config.control,),
            )

        repaired = _salvage_direct(fixture)
        assert repaired.archive_dir == proof.archive_dir, label
        assert repaired.manifest.unjudged_custody is not None
        assert [
            item.node for item in repaired.manifest.unjudged_custody
        ] == current, label
        aside = proof.archive_dir.with_name(proof.archive_dir.name + suffix)
        assert (aside / "receipt.json").is_file(), label
        assert [
            _text(item, "node")
            for item in _custody(wrkslots_cli._load_eden_receipt(proof.archive_dir))
        ] == current, label
        proof = repaired
    wrkslots_cli._assert_eden_salvage_current(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        proof, full_verify=True,
    )
    assert _sl_commands(fixture, "clone") == []


def test_a_gone_checkout_refuses_on_a_hollow_custody_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The other route (#3187 custody review): a removal dies after
    # `eden remove` with custody as its whole archive, and somebody
    # empties the list before recovery. No working copy stands to
    # census again, so recovery refuses on the hollow archive and
    # keeps its journal rather than finishing on a receipt that
    # preserves nothing. Restoring the receipt lets the same
    # journal finish, which is what shows the hollow shape was the
    # refusal's whole cause.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("orphan\n")
    orphan = fixture.commit("orphan")
    fixture.sl("goto", fixture.base)
    real_update = wrkslots_cli._finish_state_update
    interrupted = False

    def interrupt_once(*a: object, **k: object) -> object:
        nonlocal interrupted
        if not interrupted:
            interrupted = True
            raise wrkslots_cli.Refusal("simulated interruption after eden remove")
        return real_update(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_state_update", interrupt_once)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="simulated interruption"):
        args.handler(args)  # type: ignore[attr-defined]
    assert not fixture.mount.exists()
    receipt_path, receipt = _receipt(fixture)
    assert [_text(item, "node") for item in _custody(receipt)] == [orphan]
    intact = receipt_path.read_text()
    _obj(receipt, "unjudged_custody")["candidates"] = []
    receipt_path.write_text(json.dumps(receipt))

    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    with pytest.raises(wrkslots_cli.Refusal, match="hollow-archive"):
        recover.handler(recover)
    assert wrkslots_cli._outstanding_journals(fixture.config)
    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == [
        "eden-a"
    ]

    receipt_path.write_text(intact)
    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    assert recover.handler(recover) == 0
    assert wrkslots_cli._load_active(fixture.config).slots == ()
    assert _sl_commands(fixture, "clone") == []


def test_corrupted_bundle_refuses_and_keeps_everything(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    fixture.runner.corrupt_bundle = True
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("own draft")
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="Eden salvage"):
        args.handler(args)  # type: ignore[attr-defined]

    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == ["eden-a"]
    assert fixture.mount.is_dir()
    assert not any(call[3:4] == ("remove",) for call in fixture.runner.calls if call[0] == "eden")
    _path, receipt = _receipt(fixture)
    assert receipt["result"] == "failed"
    assert _obj(receipt, "verification")["failed_check"]


def test_change_between_salvage_and_removal_refuses_then_rerun(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("first\n")
    fixture.make_base_public()
    real_begin = wrkslots_cli._begin_finish
    mutated = False

    def mutate_then_begin(*a: object, **k: object) -> object:
        nonlocal mutated
        if not mutated:
            mutated = True
            (fixture.mount / "notes.txt").write_text("changed\n")
        return real_begin(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", mutate_then_begin)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="changed after.*salvage"):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.mount.is_dir()
    assert not any(call[3:4] == ("remove",) for call in fixture.runner.calls if call[0] == "eden")

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", real_begin)
    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    receipts = fixture.receipts()
    assert len(receipts) == 2
    changed = [
        path for path in receipts
        if (path.parent / "files" / "notes.txt").read_text() == "changed\n"
    ]
    assert len(changed) == 1
    receipt = json.loads(changed[0].read_text())
    assert receipt["result"] == "verified"


def _salvage_direct(fixture: _Fixture) -> wrkslots_cli._EdenSalvageProof:
    identity = wrkslots_cli._read_process_identity(os.getpid())
    gate = wrkslots_cli._EdenSalvageGate("dead-liveness", None, identity)
    proof = wrkslots_cli._salvage_eden_checkout(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        gate=gate, archive_root=None,
    )
    assert proof is not None
    return proof


def _visible_drafts(fixture: _Fixture, repo: Path) -> set[str]:
    out = _run_sl(fixture.env, "-R", str(repo), "log", "-r", "draft()", "-T", "{node}\n")
    return set(out.split())


def test_verification_scratch_is_store_isolated_from_siblings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The mount shares the backing store (sharedpath). Read-back
    # verification must not write into that store: a hidden draft
    # it imports stays hidden to the sibling backing repo, where
    # a shared-store clone import would unhide it (#2824 cold
    # review, #2948 class).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "h.txt").write_text("h\n")
    fixture.sl("add", "h.txt")
    hidden = fixture.commit("hidden draft")
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        slot="eden-a", checkout=fixture.record.checkouts[0], generation=1,
    )
    assert ledger is not None
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(
            fixture.config, fixture.record.checkouts[0]
        ),
        dataclasses.replace(ledger, nodes=(hidden,)),
    )
    fixture.sl("hide", "-r", hidden)
    fixture.sl("goto", fixture.base)
    assert not wrkslots_cli._eden_scratch_isolated(fixture.mount)

    def sibling_sets() -> tuple[set[str], set[str]]:
        visible = _visible_drafts(fixture, fixture.backing)
        every = set(_run_sl(
            fixture.env, "-R", str(fixture.backing), "log", "--hidden",
            "-r", "all()", "-T", "{node}\n",
        ).split())
        return visible, every

    before = sibling_sets()
    proof = _salvage_direct(fixture)
    # The sibling backing repo sharing the mount's store sees no
    # new visible drafts and no new objects after verification.
    assert sibling_sets() == before
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified"


def test_parent_unavailable_and_wc_patch_downgrade_proof_levels(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # With the draft's parent and the working-copy source
    # revision unavailable in the isolated scratch (goto and
    # pull both blocked for them), both items record downgraded
    # proof, the overall result is verified-downgraded, and no
    # check fails (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    draft = fixture.commit("own draft")
    (fixture.mount / "a.txt").write_text("wc\n")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified"

    def no_pull(argv: Sequence[str]) -> tuple[int, str, str]:
        if "pull" in argv:
            return (1, "", "pull blocked by test")
        if "goto" in argv and argv[-1] in (fixture.base, draft):
            return (1, "", "goto blocked by test")
        return fixture.runner(argv)

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=no_pull,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] is None
    assert verification["bundle"] == "verified"
    assert verification["working_copy_patch"] == "sha256-only"
    patches = cast("list[dict[str, object]]", verification["patches"])
    assert patches == [{
        "node": draft, "result": "bundle-only",
        "reason": "parent unavailable in the verification scratch",
    }]
    assert verification["proof_level"] == "downgraded"
    assert wrkslots_cli._eden_verification_result(verification) == (
        "verified-downgraded"
    )


def test_wrong_patch_at_creation_fails_import_proof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A patch that was wrong when written (not merely corrupted
    # afterwards) fails the import proof even when its recorded
    # sha256 is updated to match, so the re-hash passes (#2824
    # cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    draft = fixture.commit("own draft")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    draft_row = cast("list[dict[str, object]]", receipt["drafts"])[0]
    patch_path = proof.archive_dir / _text(draft_row, "patch")
    wrong = patch_path.read_bytes().replace(b"+draft", b"+wrong")
    assert wrong != patch_path.read_bytes()
    patch_path.write_bytes(wrong)
    draft_row["patch_sha256"] = hashlib.sha256(wrong).hexdigest()

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == f"patch-import:{draft}"
    assert wrkslots_cli._eden_verification_result(verification) == "failed"


def test_failed_bundle_unbundle_fails_patch_proof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A failed bundle unbundle fails the proof; it never silently
    # downgrades to a weaker reading (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("own draft")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)

    def no_unbundle(argv: Sequence[str]) -> tuple[int, str, str]:
        if "unbundle" in argv and str(argv[-1]).endswith("drafts.bundle"):
            return (1, "", "unbundle blocked by test")
        return fixture.runner(argv)

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=no_unbundle,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == "bundle-unbundle"
    assert wrkslots_cli._eden_verification_result(verification) == "failed"


def test_working_copy_patch_compare_includes_executable_bit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The patch-apply comparison compares executable bits, not
    # only content: stripping the bit after import fails the
    # working-copy patch check (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    target = fixture.mount / "a.txt"
    target.write_text("two\n")
    target.chmod(0o755)
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified"

    def strip_exec(argv: Sequence[str]) -> tuple[int, str, str]:
        result = fixture.runner(argv)
        if result[0] == 0 and "import" in argv and "--no-commit" in argv:
            applied = Path(argv[2]) / "a.txt"
            applied.chmod(0o644)
        return result

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=strip_exec,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == "working-copy-patch"
    assert "executable" in str(verification["detail"])


def test_verify_stage_refusal_finalizes_archive_without_staging(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A Refusal raised by the read-back itself (here a receipt
    # manifest digest mismatch) finalizes the archive: no orphan
    # .staging remains and the final receipt names the failed
    # check (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()

    def digest_refusal(*a: object, **k: object) -> object:
        raise wrkslots_cli.Refusal(
            "Eden salvage receipt at staging does not match its manifest digest"
        )

    monkeypatch.setattr(wrkslots_cli, "_verify_eden_archive", digest_refusal)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="receipt-digest"):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.mount.is_dir()
    salvage_parent = fixture.config.control / "wrkslots-salvage"
    leftovers = [
        path for path in salvage_parent.rglob("*")
        if ".staging" in path.name
    ]
    assert leftovers == []
    _path, receipt = _receipt(fixture)
    assert receipt["result"] == "failed"
    assert _obj(receipt, "verification")["failed_check"] == "receipt-digest"


def test_failed_numbered_asides_are_not_proof_candidates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A .failed-2 aside is never a proof candidate, even when it
    # is the newest archive-shaped directory (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    proof = _salvage_direct(fixture)
    aside = proof.archive_dir.with_name(proof.archive_dir.name + ".failed-2")
    shutil.copytree(proof.archive_dir, aside)
    (aside / "files" / "notes.txt").write_text("aside\n")

    found = wrkslots_cli._find_eden_salvage_proof(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        (fixture.config.control,),
    )
    assert found is not None
    assert found.archive_dir == proof.archive_dir


def test_locked_window_change_refuses_without_salvaging_under_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Clean at the pre-lock enumeration, dirtied inside the locked
    # window (the attested route runs the locked removal): the
    # locked route must refuse, never salvage + verify under the
    # global locks (#2824 cold review). Since #3187 slice 3a the
    # plan means salvage itself doesn't enumerate again and so
    # can't see the dirt, which makes this test the proof that the
    # unlocked finish's re-proof still can (#3187 slice 3b). The
    # refusal is pre-destructive, so it clears the prepared journal
    # under re-taken locks and names the rerun that salvages the
    # new state.
    # A checkout the plan doesn't cover still refuses in salvage
    # with the older wording, which test_eden.py pins. Finish
    # recorded no handoff here (#3187 review), so the refused
    # attempt leaves its clean claim durable, and the rerun below
    # has to replace that claim rather than archive it.
    fixture = _Fixture(tmp_path, handoff=False)
    (fixture.root / "live.py").write_text(
        "import sys\n"
        "print(f'agent={sys.argv[1]} rc=2 reason=no-agentctl-record')\n"
        "sys.exit(2)\n"
    )
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    salvage_lock_states: list[bool] = []
    real_salvage = wrkslots_cli._salvage_eden_checkout

    def recording_salvage(*a: object, **k: object) -> object:
        salvage_lock_states.append(wrkslots_cli._MUTATION_LOCKS_HELD.get())
        return real_salvage(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_salvage_eden_checkout", recording_salvage)
    real_write_event = wrkslots_cli._write_event_file
    dirtied = False

    def dirty_on_reclaim_started(
        config: object, machine: str, kind: str, payload: object
    ) -> object:
        nonlocal dirtied
        result = real_write_event(config, machine, kind, payload)  # type: ignore[arg-type]
        if kind == "reclaim-started" and not dirtied:
            dirtied = True
            (fixture.mount / "notes.txt").write_text("locked-window work\n")
        return result

    monkeypatch.setattr(wrkslots_cli, "_write_event_file", dirty_on_reclaim_started)
    args = fixture.remove_args(
        "--coordinator-authorized", "--attest-agent-stopped", "agent-eden-a",
        "--attest-note", "in-process subagent; its task returned",
    )
    with pytest.raises(
        wrkslots_cli.Refusal,
        match=r"Eden salvage needed for .*notes\.txt; slot unchanged",
    ) as caught:
        args.handler(args)  # type: ignore[attr-defined]
    assert "rerun remove with --coordinator-authorized" in str(caught.value)
    assert dirtied
    assert wrkslots_cli._outstanding_journals(fixture.config) == []
    assert fixture.receipts() == []
    assert salvage_lock_states == []
    assert fixture.mount.is_dir()
    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == [
        "eden-a"
    ]
    # The setup isn't vacuous: that clean line really is durable
    # now, on a record whose checkout is dirty.
    assert any(
        "enumerated clean and accounted before the locks" in line
        for line in _active_validation(fixture)
    )

    monkeypatch.setattr(wrkslots_cli, "_write_event_file", real_write_event)
    args = fixture.remove_args(
        "--coordinator-authorized", "--attest-agent-stopped", "agent-eden-a",
        "--attest-note", "in-process subagent; its task returned",
    )
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    receipt_path, receipt_obj = _receipt(fixture)
    assert (receipt_path.parent / "files" / "notes.txt").read_text() == (
        "locked-window work\n"
    )
    assert salvage_lock_states and not any(salvage_lock_states)
    # Eden proofs aren't journaled and the archive takes its
    # validation from the handoff alone, so this line is the only
    # durable pointer to the preserved files (#3187 review).
    validation = _archived_validation(fixture)
    assert any(
        f"eden salvage archive {receipt_path.parent} "
        f"digest {receipt_obj['digest']}" in line
        for line in validation
    ), validation
    assert not any("enumerated clean" in line for line in validation)


def test_prepared_window_change_refreshes_the_archived_evidence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The unlocked half of the locked-window case (#3187 review):
    # the prepared route computes its evidence lock-free and writes
    # it under the locks, so a checkout dirtied between the two
    # leaves the same durable clean claim behind when the
    # unlocked finish refuses. Dirtying on the evidence write itself pins that
    # window, and the ordinary remove really has to take the
    # prepared route for the test to mean anything.
    if wrkslots_cli._lsof_executable() is None:
        pytest.skip("the prepared route needs lsof")
    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    prepared: list[bool] = []
    real_prepare = wrkslots_cli._prepare_retirement_removal

    def recording_prepare(*a: object, **k: object) -> object:
        result = real_prepare(*a, **k)  # type: ignore[arg-type]
        prepared.append(result is not None)
        return result

    monkeypatch.setattr(
        wrkslots_cli, "_prepare_retirement_removal", recording_prepare
    )
    real_write = wrkslots_cli._reclaim_evidence_write
    dirtied = False

    def dirty_after_evidence(*a: object, **k: object) -> object:
        nonlocal dirtied
        result = real_write(*a, **k)  # type: ignore[arg-type]
        if not dirtied:
            dirtied = True
            (fixture.mount / "notes.txt").write_text("prepared-window work\n")
        return result

    monkeypatch.setattr(
        wrkslots_cli, "_reclaim_evidence_write", dirty_after_evidence
    )
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(
        wrkslots_cli.Refusal,
        match=r"Eden salvage needed for .*notes\.txt; slot unchanged",
    ):
        args.handler(args)  # type: ignore[attr-defined]
    assert prepared == [True] and dirtied
    assert fixture.receipts() == []
    assert wrkslots_cli._outstanding_journals(fixture.config) == []
    assert any(
        "enumerated clean and accounted before the locks" in line
        for line in _active_validation(fixture)
    )

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    receipt_path, receipt = _receipt(fixture)
    assert (receipt_path.parent / "files" / "notes.txt").read_text() == (
        "prepared-window work\n"
    )
    validation = _archived_validation(fixture)
    assert any(
        f"eden salvage archive {receipt_path.parent} "
        f"digest {receipt['digest']}" in line
        for line in validation
    ), validation
    assert not any("enumerated clean" in line for line in validation)


def test_a_salvaged_then_changed_checkout_archives_the_new_digest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The same refresh, one archive later (#3187 review): the first
    # attempt salvages for real and records that archive, the
    # checkout changes inside the locked window, and the
    # unlocked finish refuses on the digest. The rerun salvages the new state, so
    # the archive has to name the new archive and digest rather
    # than keep pointing at work that isn't what was preserved.
    fixture = _Fixture(tmp_path, handoff=False)
    (fixture.root / "live.py").write_text(
        "import sys\n"
        "print(f'agent={sys.argv[1]} rc=2 reason=no-agentctl-record')\n"
        "sys.exit(2)\n"
    )
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("first state\n")
    fixture.make_base_public()
    real_write_event = wrkslots_cli._write_event_file
    changed = False

    def change_on_reclaim_started(
        config: object, machine: str, kind: str, payload: object
    ) -> object:
        nonlocal changed
        result = real_write_event(config, machine, kind, payload)  # type: ignore[arg-type]
        if kind == "reclaim-started" and not changed:
            changed = True
            (fixture.mount / "notes.txt").write_text("second state\n")
        return result

    monkeypatch.setattr(
        wrkslots_cli, "_write_event_file", change_on_reclaim_started
    )

    def attested() -> object:
        return fixture.remove_args(
            "--coordinator-authorized", "--attest-agent-stopped", "agent-eden-a",
            "--attest-note", "in-process subagent; its task returned",
        )

    args = attested()
    with pytest.raises(
        wrkslots_cli.Refusal, match="changed after Eden salvage"
    ):
        args.handler(args)  # type: ignore[attr-defined]
    assert changed
    old_path, old_receipt = _receipt(fixture)
    assert any(
        f"digest {old_receipt['digest']}" in line
        for line in _active_validation(fixture)
    )
    assert wrkslots_cli._outstanding_journals(fixture.config) == []

    monkeypatch.setattr(wrkslots_cli, "_write_event_file", real_write_event)
    args = attested()
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    receipts = fixture.receipts()
    assert len(receipts) == 2
    new_path = next(path for path in receipts if path != old_path)
    new_receipt = cast(
        "dict[str, object]", json.loads(new_path.read_text())
    )
    assert (new_path.parent / "files" / "notes.txt").read_text() == (
        "second state\n"
    )
    validation = _archived_validation(fixture)
    assert any(
        f"eden salvage archive {new_path.parent} "
        f"digest {new_receipt['digest']}" in line
        for line in validation
    ), validation
    assert not any(str(old_receipt["digest"]) in line for line in validation)
    assert not any(str(old_path.parent) in line for line in validation)


def test_gate_denied_dirty_checkout_persists_no_clean_claim(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A gate-denied dirty checkout refuses, and nothing persisted
    # for the attempt claims the checkout was clean (#2824 cold
    # review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    with pytest.raises(wrkslots_cli.Refusal, match="coordinator-authorized"):
        fixture.remove_args().handler(fixture.remove_args())  # type: ignore[attr-defined]
    assert fixture.receipts() == []
    assert fixture.mount.is_dir()
    persisted = "\n".join(
        path.read_text()
        for path in sorted(fixture.config.control.rglob("*.json"))
        if "wrkslots-salvage" not in path.parts
    )
    assert "eden checkout clean" not in persisted
    assert "enumerated clean" not in persisted


def test_clean_gate_denied_removal_persists_enumerated_clean_evidence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A clean checkout on a gate-denied removal proceeds, and the
    # persisted reclaim evidence states the enumeration that
    # established there was nothing to salvage (#2824 cold review).
    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    args = fixture.remove_args()
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    archived = json.loads(
        (fixture.config.control / "ARCHIVED.node-a.json").read_text()
    )
    records = cast("list[dict[str, object]]", archived["records"])
    assert len(records) == 1
    validation = cast("list[str]", records[0]["validation"])
    assert any("enumerated clean and accounted" in line for line in validation)
    assert not any("eden checkout clean;" in line for line in validation)


def test_recovery_resalvages_moved_checkout_before_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A journaled removal whose checkout changed after its archive
    # is re-salvaged by recovery's pre-lock pass, never under the
    # locks, and then completes (#2824 cold review).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("first\n")
    fixture.make_base_public()
    real_remove_paths = wrkslots_cli._finish_remove_paths
    killed = False

    def kill_once(*a: object, **k: object) -> object:
        # A kill (not a refusal) after the finish journal is
        # written leaves the journal for recovery; a refusal with
        # nothing removed would clear it and rerun remove instead.
        nonlocal killed
        if not killed:
            killed = True
            raise RuntimeError("simulated interruption after finish journal")
        return real_remove_paths(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", kill_once)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(RuntimeError, match="simulated interruption"):
        args.handler(args)  # type: ignore[attr-defined]
    assert wrkslots_cli._outstanding_journals(fixture.config)
    assert fixture.mount.is_dir()
    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", real_remove_paths)
    (fixture.mount / "notes.txt").write_text("changed\n")

    salvage_lock_states: list[bool] = []
    real_salvage = wrkslots_cli._salvage_eden_checkout

    def recording_salvage(*a: object, **k: object) -> object:
        salvage_lock_states.append(wrkslots_cli._MUTATION_LOCKS_HELD.get())
        return real_salvage(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_salvage_eden_checkout", recording_salvage)
    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    assert recover.handler(recover) == 0
    assert wrkslots_cli._load_active(fixture.config).slots == ()
    assert salvage_lock_states and not any(salvage_lock_states)
    receipts = fixture.receipts()
    assert len(receipts) == 2
    changed = [
        path for path in receipts
        if (path.parent / "files" / "notes.txt").read_text() == "changed\n"
    ]
    assert len(changed) == 1


def test_salvage_runs_before_eden_remove_and_is_load_bearing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("own draft")
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    calls = fixture.runner.calls
    bundle_at = next(i for i, c in enumerate(calls) if "bundle" in c)
    unbundle_at = next(i for i, c in enumerate(calls) if "unbundle" in c)
    remove_at = next(i for i, c in enumerate(calls) if c[0] == "eden" and c[3:4] == ("remove",))
    assert bundle_at < unbundle_at < remove_at

    # Mutation: with the salvage core disabled, the same removal refuses
    # and eden remove is never reached.
    fixture2 = _Fixture(tmp_path / "second")
    _install_runner(monkeypatch, fixture2.runner)
    (fixture2.mount / "a.txt").write_text("draft\n")
    fixture2.commit("own draft")
    fixture2.make_base_public()
    monkeypatch.setattr(
        wrkslots_cli, "_salvage_eden_checkout", lambda *a, **k: None
    )
    args = fixture2.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal):
        args.handler(args)  # type: ignore[attr-defined]
    assert not any(c[3:4] == ("remove",) for c in fixture2.runner.calls if c[0] == "eden")


def test_gate_cases_refuse_without_archiving(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Dirty Eden without --coordinator-authorized.
    fixture = _Fixture(tmp_path / "unauthorized")
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    with pytest.raises(wrkslots_cli.Refusal, match="coordinator-authorized"):
        fixture.remove_args().handler(fixture.remove_args())  # type: ignore[attr-defined]
    assert fixture.receipts() == []
    assert fixture.mount.is_dir()

    # Live owner, coordinator-authorized.
    fixture = _Fixture(tmp_path / "live")
    _install_runner(monkeypatch, fixture.runner)
    live_record = dataclasses.replace(
        fixture.record,
        owner=wrkslots_cli._read_process_identity(os.getpid()),
    )
    state = wrkslots_cli._load_active(fixture.config)
    wrkslots_cli._write_active_state(
        fixture.config, wrkslots_cli._replace_record(state, live_record),
        action="slot-created", slot="eden-a", evidence={},
    )
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.receipts() == []
    assert fixture.mount.is_dir()


def test_validate_eden_dirty_refuses_without_archiving(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, "/backing/repo")
    record = dataclasses.replace(
        record,
        owner=dataclasses.replace(
            wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
        ),
    )
    _write_row(config, record)
    slot_path = wrkslots_cli._slot_directory(config, "edenstuck", "validate")
    mount = slot_path / "checkout"
    (slot_path / ".eden-state").mkdir(parents=True)
    env = _sl_env(tmp_path)
    backing = tmp_path / "backing"
    _run_sl(env, "init", str(backing))
    (backing / "a.txt").write_text("one\n")
    _run_sl(env, "-R", str(backing), "add", "a.txt", cwd=backing)
    _run_sl(env, "-R", str(backing), "commit", "-m", "base")
    base = _run_sl(env, "-R", str(backing), "log", "-r", ".", "-T", "{node}")
    _run_sl(env, "clone", str(backing), str(mount))
    shutil.rmtree(mount / ".hg" / "store")
    (mount / ".hg" / "sharedpath").write_text(str(backing / ".hg") + "\n")
    record = dataclasses.replace(
        record,
        checkouts=(
            dataclasses.replace(
                record.checkouts[0], head=base, start_point=base,
                repository=str(backing),
            ),
        ),
    )
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="edenstuck", evidence={},
    )
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0]),
        eden.DraftLedger(slot="edenstuck", checkout="main", generation=1,
                         nodes=(), captured_at="2026-11-15T00:00:00Z",
                         last_error=None),
    )
    (mount / "notes.txt").write_text("work\n")
    runner = _RealSlEdenRunner(env, mount, backing)
    _install_runner(monkeypatch, runner)
    args = _cli_args(
        root, "remove", "edenstuck", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal):
        args.handler(args)
    assert sorted(config.control.rglob("wrkslots-salvage/**/receipt.json")) == []
    assert mount.is_dir()


def test_attested_stop_salvages_and_receipt_carries_note(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    (fixture.root / "live.py").write_text(
        "import sys\n"
        "print(f'agent={sys.argv[1]} rc=2 reason=no-agentctl-record')\n"
        "sys.exit(2)\n"
    )
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    args = fixture.remove_args(
        "--coordinator-authorized", "--attest-agent-stopped", "agent-eden-a",
        "--attest-note", "in-process subagent; its task returned",
    )
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    _path, receipt = _receipt(fixture)
    assert receipt["attest_note"] == "in-process subagent; its task returned"
    assert receipt["basis"] == "attested-stop"


def test_preservation_kinds_and_exclusions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path, extra_yml="cache_globs:\n  - cache\n")
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    fixture.sl("rm", "b.txt")
    (fixture.mount / "c.txt").unlink()
    (fixture.mount / "ignored.log").write_text("log\n")
    (fixture.mount / "cache").mkdir()
    (fixture.mount / "cache" / "out.bin").write_bytes(b"\x00\x01")
    (fixture.mount / "prov.txt").write_text("prov\n")
    (fixture.mount / "link.txt").symlink_to("a.txt")
    script = fixture.mount / "run.sh"
    script.write_text("#!/bin/sh\ntrue\n")
    script.chmod(0o755)
    record = dataclasses.replace(
        fixture.record,
        checkouts=(
            dataclasses.replace(
                fixture.record.checkouts[0],
                provisioned=(
                    wrkslots_cli.ProvisionedPath(
                        path="prov.txt", kind="file",
                        sha256=hashlib.sha256(b"prov\n").hexdigest(),
                    ),
                ),
            ),
        ),
    )
    state = wrkslots_cli._load_active(fixture.config)
    wrkslots_cli._write_active_state(
        fixture.config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="eden-a", evidence={},
    )
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    receipt_path, receipt = _receipt(fixture)
    by_path = {
        _text(item, "path"): item for item in _rows(receipt, "files")
    }
    assert by_path["b.txt"]["status"] == "R"
    assert by_path["b.txt"]["parent_filenode"] is None
    assert by_path["c.txt"]["status"] == "!"
    assert by_path["c.txt"]["parent_filenode"] is None
    parents = {
        _text(item, "path"): item for item in _rows(receipt, "parent_files")
    }
    assert set(parents) == {"a.txt", "b.txt", "c.txt"}
    assert (receipt_path.parent / "parent" / "b.txt").read_bytes() == b"bee\n"
    assert (receipt_path.parent / "parent" / "c.txt").read_bytes() == b"cee\n"
    assert parents["c.txt"]["sha256"] == hashlib.sha256(b"cee\n").hexdigest()
    assert by_path["ignored.log"]["status"] == "I"
    assert by_path["link.txt"]["kind"] == "symlink"
    assert by_path["link.txt"]["target"] == "a.txt"
    assert (receipt_path.parent / "files" / "link.txt").is_symlink()
    assert by_path["run.sh"]["executable"] is True
    assert os.access(receipt_path.parent / "files" / "run.sh", os.X_OK)
    assert "cache/out.bin" not in by_path
    assert "prov.txt" not in by_path
    excluded = _obj(receipt, "excluded")
    assert cast("int", excluded["cache_globs"]) >= 1
    assert cast("int", excluded["provisioned"]) >= 1


def test_handoff_entry_refuses_before_copying(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "HANDOFF-notes.txt").write_text("private\n")
    fixture.make_base_public()
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="HANDOFF"):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.receipts() == []
    assert fixture.mount.is_dir()


def test_reader_skew_no_new_state_fields(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    journals: list[dict[str, object]] = []
    real_write = wrkslots_cli._write_journal

    def capture(config: object, journal: dict[str, object], **k: object) -> object:
        journals.append(dict(journal))
        return real_write(config, journal, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_write_journal", capture)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    allowed = wrkslots_cli._FINISH_JOURNAL_REQUIRED | wrkslots_cli._FINISH_JOURNAL_OPTIONAL
    assert journals
    for journal in journals:
        assert set(journal) <= allowed
        assert journal["salvage"] == []
    receipt_path, _receipt_obj = _receipt(fixture)
    assert "wrkslots-salvage" in receipt_path.parts
    assert not list(fixture.config.control.rglob("receipt.json")) or all(
        "wrkslots-salvage" in path.parts
        for path in fixture.config.control.rglob("receipt.json")
    )


def test_guide_and_remove_help_describe_gated_salvage() -> None:
    guide = (
        Path(__file__).resolve().parents[3] / "common" / "docs" / "wrkslots" / "USER_GUIDE.md"
    ).read_text()
    assert "first salvages Sapling work (patch plus draft bundle with read-back" not in guide
    assert "wrkslots-salvage/<machine>/<slot>/<generation>" in guide
    retirement = guide[guide.index("Retirement is `wrkslots remove"):]
    retirement = retirement[: retirement.index("Authentication is Sapling")]
    assert "--coordinator-authorized" in retirement
    assert "live owner" in retirement
    assert "unaccounted and trailer-only open drafts" in retirement
    assert "landed drafts get no bundle" in retirement
    # Bounds and deferral (#3187). Whitespace is collapsed so a
    # rewrap doesn't break the test; the numbers themselves belong
    # to scripts/check_documented_defaults.py, which pins each one
    # to its constant, so they aren't copied here to drift again.
    flat = " ".join(retirement.split())
    for phrase in (
        "defers its finish",
        "deletion flock inside that same lock scope",
        "no Sapling or Eden call runs under the locks",
        "unbounded `lsof +D`",
        "proves the checkout afresh",
        "completion re-takes the locks",
        "Recovery stays inline",
        "pre-destructive calls",
        "destructive reserve",
        "of locked proof calls",
        "bounds calls rather than the lock hold",
        "hang a plain read under the mutation locks",
        "reserve isn't clipped by that proof pool",
        # The caller bound, not a helper that's always gone: a
        # transient service isn't in the client's group, and a
        # root command can outlive sudo.
        "process group the caller can reach under a bound",
        "privileged helper may outlive the refusal",
        "nothing further runs against the mount namespace",
        "no attempt at the next one",
        # The unbind's other caller: a create rollback that
        # deleted past a problem lost the only record its
        # retry reads.
        "any unbind problem ends the rollback before it deletes anything",
        "only record the unbind reads",
        # Keeping the record isn't enough on its own: a retry
        # repeats a finished umount, so the table has to be
        # able to tell it the bind is already gone.
        "A mount point the fresh table proves absent is already unbound",
        "keeps the original problem",
        "A timeout earns no table read in its own attempt",
        # The table has to be the host's, because the privileged
        # umount runs there and a peer namespace needn't hold
        # the point at all; and a pool the read itself spends
        # isn't a budget refusal.
        "fresh host mount table judges the failure itself",
        "A successful `umount` gets the same host table",
        "killable child on every route",
        "A pool with nothing left before the read refuses by name",
        "a read that spends what was left doesn't refuse that way",
        # What the spent-by read leaves standing depends on the
        # umount behind it: a successful one has no original
        # problem, so the guide mustn't give it one.
        "behind a failed `umount` the original problem stands",
        "the verification problem (`cannot verify redirection unbind`) stands instead",
        "Only the next external call, if there is one, meets the spent pool",
        "well above twenty minutes per slot",
        "each slot in a batch",
        "no flag to raise",
        "not a rerun of remove",
        "`capture-drafts` judgement",
        "thousand changed tracked files",
        "one streamed `sl cat` per changed tracked path",
        "wasn't mounted before the locks and holds no verified receipt (below) refuses",
        # The pools split by the journal write, so a kept slot can
        # already have lost its peer copies, and the not-mounted
        # strictness doesn't reach the inline routes.
        "peer copies already unmounted",
        "deferred routes only",
        "names the removed sibling",
        # Slice 1 narrowed what counts as an older archive, and
        # the retirement section is where an operator whose gone
        # checkout refuses on one will look for the reason.
        "parent sizes and kinds read in batches",
        "parent filenode for every changed tracked path",
        "gone or not-mounted checkout refuses on it",
        # The pools are the only bound on Eden calls, which isn't
        # the same as a bound on Eden work: the hashing and the
        # teardown beside them answer to nothing now, and the
        # guide has to say so where it says the item budget that
        # refused a clean checkout at liveness doesn't charge Eden
        # stretches.  Git keeps that budget, and 60 is the number
        # before the budget scales (#3187).
        "These pools are the only bound Eden *calls* answer to",
        "in-process work beside them now answers to no time bound at all",
        "hashing through the FUSE mount, the archive re-hash and the storage teardown",
        "60 seconds before the salvage work it carries scales it, up to 600",
        "doesn't charge an Eden stretch on either of its clocks",
        "refused at the registered liveness command without ever spawning it",
        "phase names the Eden pass while it runs",
        "every Git command keep the item budget exactly as they had it",
        # Custody (#3187): the census a real removal found, what a
        # receipt-only archive doesn't pay for, and the backing
        # teardown gate this slice didn't build. A guide that only
        # promised the receipt would leave an operator free to
        # delete the repository the drafts still live in.
        "Only the ledger is work this slot provably owns",
        # The widths a cold review caught running wider than the
        # code: the ledger feeds the bundle without being its whole
        # contents, the census accounts for rewrite relatives
        # rather than listing them, and a custody list binds only
        # while a proof stands, with the hollow shape the one thing
        # reuse won't adopt.
        "only the ledger feeds draft classification, the bundle and the exports",
        "intermediate draft ancestors down to the public bases",
        "in the bundle and in custody at once",
        "census covers the unrecorded candidates",
        "rewrite relatives of recorded drafts stay accounted",
        "hidden predecessor is in neither custody nor the bundle",
        "edited or deleted while a proof stands in memory fails the re-check by name",
        "well-formed list edited between attempts is the snapshot reuse adopts",
        "hollow archive",
        "salvage rewrites it from the current census",
        "no working copy stands to census again",
        "unjudged_custody",
        "eden remove` doesn't destroy those drafts",
        "859 drafts for a review slot at its recorded head",
        "Custody alone still counts as needing salvage",
        "a receipt and nothing else",
        "only clones where a non-merge draft patch or a working-copy patch needs proving",
        "A merge this slot does own isn't exported either",
        "header record naming the node, its parents and the bundle as the carrier",
        "can't invalidate a proof that already stands",
        "An orphan appearing after a clean census",
        "nothing yet refuses to delete or reseed a backing",
        "a genuinely large stack this slot owns",
    ):
        assert phrase in flat, phrase
    # The census section carries the other half of the grouped
    # refusal: the rollback is what makes its rerun advice true,
    # and a rollback that can't prove its conditions names
    # recovery instead (#3187 gate reds).  The budget section
    # above both carries the report field's scope, which the
    # retirement slice doesn't reach: a pure-Eden finish never
    # ends the deadline, so the guide mustn't promise a real
    # wall time for every removed slot.
    census = " ".join(guide.split())
    for phrase in (
        "fresh census or deadline check refuses rolls its prepared finish back",
        "doesn't meet its own journal or the batch seal",
        "refusal names `wrkslots recover` as the next step",
        "A pure-Eden item reports null",
        "Where the finish ends the item deadline at its first deletion",
        "Eden stretches included, since excluding them from the budget doesn't rewrite history",
        "bound the calls in those stretches, not the hashing beside them",
    ):
        assert phrase in census, phrase
    parser = wrkslots_cli._build_parser()
    subparsers = next(
        action for action in parser._actions
        if isinstance(getattr(action, "choices", None), dict)
        and "remove" in cast("dict[str, object]", action.choices)
    )
    remove_parser = cast(
        "dict[str, object]", subparsers.choices
    )["remove"]
    help_text = cast("argparse.ArgumentParser", remove_parser).format_help()
    assert "Eden" in help_text
    assert "dead-owner" in help_text
    assert "validate" in help_text.lower()
    flat_help = " ".join(help_text.split())
    # An open trailer-only draft is bundled, because a trailer
    # doesn't prove a push; the help used to say the opposite.
    assert "open and landed drafts get no bundle" not in flat_help
    for phrase in (
        "unaccounted and trailer-only open drafts",
        "parent version's bytes under parent/",
        "defers that fresh proof",
        "aggregate pre-destructive, destructive and locked pools",
        "no flag to raise them",
        "wrkslots recover",
        "unjudged_custody",
        "a receipt and nothing else, with no export, bundle or clone",
        "a merge takes a header record naming the bundle as its carrier",
    ):
        assert phrase in flat_help, phrase


def test_recovery_rederives_proof_and_verifies_receipt_standalone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()
    real_update = wrkslots_cli._finish_state_update
    interrupted = False

    def interrupt_once(*a: object, **k: object) -> object:
        nonlocal interrupted
        if not interrupted:
            interrupted = True
            raise wrkslots_cli.Refusal("simulated interruption after eden remove")
        return real_update(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_state_update", interrupt_once)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="simulated interruption"):
        args.handler(args)  # type: ignore[attr-defined]
    assert not fixture.mount.exists()
    assert wrkslots_cli._outstanding_journals(fixture.config)
    receipt_path, _receipt_obj = _receipt(fixture)
    archived_notes = receipt_path.parent / "files" / "notes.txt"
    archived_notes.write_text("corrupted\n")

    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    with pytest.raises(wrkslots_cli.Refusal, match="Eden salvage verification failed"):
        recover.handler(recover)
    assert wrkslots_cli._outstanding_journals(fixture.config)
    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == [
        "eden-a"
    ]
    failed = json.loads(receipt_path.read_text())
    assert failed["result"] == "failed"

    archived_notes.write_text("work\n")
    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    assert recover.handler(recover) == 0
    assert wrkslots_cli._load_active(fixture.config).slots == ()


def test_eden_salvage_gate_variants() -> None:
    coordinator = wrkslots_cli._read_process_identity(os.getpid())

    def admission(**overrides: object) -> wrkslots_cli._RemovalAdmission:
        fields: dict[str, object] = {
            "age": 3600.0, "expired": True, "owner_state": "dead",
            "detail": "dead", "live_validate_owner": False,
            "owner_consent": None, "owner_release": None,
            "consent_liveness": None, "attested_stop": None,
            "attested_never_started": None,
            "dead_liveness_detail": "registered liveness dead",
            "owner_unrecorded": False,
        }
        fields.update(overrides)
        return wrkslots_cli._RemovalAdmission(**fields)  # type: ignore[arg-type]

    gate = wrkslots_cli._eden_salvage_gate(
        admission(), coordinator_authorized=True, coordinator=coordinator
    )
    assert gate is not None and gate.basis == "dead-liveness"
    assert wrkslots_cli._eden_salvage_gate(
        admission(), coordinator_authorized=False, coordinator=coordinator
    ) is None
    consent = wrkslots_cli._OwnerConsent(
        handoff_path=Path("/handoff"), sha256="a" * 64,
        intent_sequence=1, read_sequence=2, writer=coordinator,
    )
    assert wrkslots_cli._eden_salvage_gate(
        admission(owner_consent=consent, owner_state="live"),
        coordinator_authorized=True, coordinator=coordinator,
    ) is None
    assert wrkslots_cli._eden_salvage_gate(
        admission(owner_state="live"),
        coordinator_authorized=True, coordinator=coordinator,
    ) is None
    assert wrkslots_cli._eden_salvage_gate(
        admission(expired=False),
        coordinator_authorized=True, coordinator=coordinator,
    ) is None
    assert wrkslots_cli._eden_salvage_gate(
        admission(dead_liveness_detail=None),
        coordinator_authorized=True, coordinator=coordinator,
    ) is None
    attested = wrkslots_cli._AttestedStop(
        note="stopped", liveness_detail="unregistered",
    )
    gate = wrkslots_cli._eden_salvage_gate(
        admission(attested_stop=attested, dead_liveness_detail=None),
        coordinator_authorized=True, coordinator=coordinator,
    )
    assert gate is not None
    assert gate.basis == "attested-stop" and gate.attest_note == "stopped"
    gate = wrkslots_cli._eden_salvage_gate(
        admission(owner_unrecorded=True),
        coordinator_authorized=True, coordinator=coordinator,
    )
    assert gate is not None and gate.basis == "dead-liveness"


def test_salvage_commands_are_scoped() -> None:
    commands = eden.salvage_commands(
        "/m/one", Path("/salvage/slot"),
        draft_nodes=("a" * 40, "b" * 40), bases=("c" * 40,),
    )
    flat = [argv for argv, _out in commands]
    assert not any("--all" in argv for argv in flat)
    bundle = next(argv for argv in flat if "bundle" in argv)
    assert "--base" in bundle and "c" * 40 in bundle
    assert bundle.count("-r") == 2
    exports = [argv for argv, _out in commands if "export" in argv]
    assert len(exports) == 2
    # A merge keeps its bundle rev and its place in the patch
    # numbering, and gets no export (#3187).
    merged = eden.salvage_commands(
        "/m/one", Path("/salvage/slot"),
        draft_nodes=("a" * 40, "b" * 40, "d" * 40),
        merge_nodes=("b" * 40,), bases=("c" * 40,),
    )
    exports = [argv for argv, _out in merged if "export" in argv]
    assert [argv[-1].rsplit("/", 1)[-1] for argv in exports] == [
        f"000-{'a' * 40}.patch", f"002-{'d' * 40}.patch"
    ]
    bundle = next(argv for argv, _out in merged if "bundle" in argv)
    assert bundle.count("-r") == 3 and "b" * 40 in bundle
    record = eden.merge_draft_record(eden.DraftInfo(
        node="b" * 40, parents=("a" * 40, "d" * 40), phase="draft",
        rev=3, subject="a merge",
    )).decode()
    assert f"node: {'b' * 40}" in record
    assert f"parents: {'a' * 40} {'d' * 40}" in record
    assert "carrier: drafts.bundle" in record


def test_status_print0_parsing() -> None:
    raw = "M a.txt\x00A c.txt\x00  a.txt\x00R b.txt\x00? u.txt\x00! gone.txt\x00"
    entries = eden.parse_status_print0(raw)
    assert [(entry.status, entry.path) for entry in entries] == [
        ("M", "a.txt"), ("A", "c.txt"), ("R", "b.txt"), ("?", "u.txt"), ("!", "gone.txt"),
    ]
    assert entries[1].copy_source == "a.txt"
    with pytest.raises(eden.EdenError):
        eden.parse_status_print0("X bad.txt\x00")


@pytest.mark.skipif(not Path("/proc").is_dir(), reason="the wait reads /proc")
def test_detached_helper_wait_outlives_no_helper_and_kills_no_holder(
    tmp_path: Path,
) -> None:
    # #2065: a short-lived process working in the checkout is waited
    # out, and one still there at the bound is left alive for the
    # product's holder refusal, never killed or ignored.
    helper = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(0.5)"], cwd=tmp_path
    )
    _wait_for_detached_helpers(tmp_path)
    assert helper.poll() is not None
    holder = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"], cwd=tmp_path
    )
    try:
        _wait_for_detached_helpers(tmp_path, timeout=0.2)
        assert holder.poll() is None
        assert holder.pid in _cwd_users(tmp_path.resolve())
    finally:
        holder.terminate()
        holder.wait(timeout=30)


def test_parent_versions_archived_and_read_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3187: modified, removed and missing paths each keep their
    # parent bytes, binary and awkward paths included, and a
    # missing file is preserved rather than named by a hash nobody
    # can fetch after removal.
    fixture = _Fixture(tmp_path, rich_base=True)
    _install_runner(monkeypatch, fixture.runner)
    # Binary parents ride the removed and missing paths: Sapling's
    # working-copy patch only names a changed binary, so a modified
    # one already refused its import proof before #3187.
    fixture.sl("rm", "bin.dat")
    awkward = ("glob[1]*?.txt", "with space.txt", "-dash.txt", "colon:name.txt")
    for name in awkward:
        (fixture.mount / name).write_bytes(b"working\n")
    fixture.sl("rm", "exec.sh")
    (fixture.mount / "gone.bin").unlink()
    (fixture.mount / "link-parent").unlink()
    (fixture.mount / "link-parent").symlink_to("b.txt")
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    receipt_path, receipt = _receipt(fixture)
    archive = receipt_path.parent
    statuses = {
        _text(item, "path"): item["status"] for item in _rows(receipt, "files")
    }
    assert statuses["bin.dat"] == "R"
    assert statuses["with space.txt"] == "M"
    assert statuses["exec.sh"] == "R"
    assert statuses["gone.bin"] == "!"
    parents = {
        _text(item, "path"): item for item in _rows(receipt, "parent_files")
    }
    expected = {
        "bin.dat": b"\x00\xffparent\x00\n",
        "exec.sh": b"#!/bin/sh\necho parent\n",
        "gone.bin": b"\xff\x00gone\n",
        "glob[1]*?.txt": b"glob parent\n",
        "with space.txt": b"space parent\n",
        "-dash.txt": b"dash parent\n",
        "colon:name.txt": b"colon parent\n",
    }
    for name, data in expected.items():
        assert (archive / "parent" / name).read_bytes() == data, name
        assert parents[name]["sha256"] == hashlib.sha256(data).hexdigest()
        assert parents[name]["bytes"] == len(data)
        assert parents[name]["kind"] == "file"
    assert parents["exec.sh"]["executable"] is True
    assert os.access(archive / "parent" / "exec.sh", os.X_OK)
    assert parents["bin.dat"]["executable"] is False
    assert parents["link-parent"]["kind"] == "symlink"
    assert parents["link-parent"]["target"] == "a.txt"
    assert (archive / "parent" / "link-parent").is_symlink()
    assert os.readlink(archive / "parent" / "link-parent") == "a.txt"
    assert all(
        item["parent_filenode"] is None for item in _rows(receipt, "files")
    )
    assert receipt["result"] == "verified"
    assert wrkslots_cli._verify_eden_archive_files(archive, receipt) is None
    assert not any("manifest" in call for call in fixture.runner.calls)


def test_corrupted_parent_file_fails_read_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    fixture.make_base_public()
    real_begin = wrkslots_cli._begin_finish
    corrupted = False

    def corrupt_then_begin(*a: object, **k: object) -> object:
        nonlocal corrupted
        if not corrupted:
            corrupted = True
            receipt_path, _receipt_obj = _receipt(fixture)
            (receipt_path.parent / "parent" / "a.txt").write_text("corrupted\n")
        return real_begin(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", corrupt_then_begin)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match=r"parent:a\.txt"):
        args.handler(args)  # type: ignore[attr-defined]

    assert fixture.mount.is_dir()
    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == [
        "eden-a"
    ]
    assert not any(
        call[0] == "eden" and "remove" in call for call in fixture.runner.calls
    )
    _receipt_path, receipt = _receipt(fixture)
    assert receipt["result"] == "failed"
    assert _obj(receipt, "verification")["failed_check"] == "parent:a.txt"


def test_older_reader_still_reads_a_new_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3187 skew: the previous reader rebuilds the manifest from
    # the fields it knows and refuses on a digest mismatch, so the
    # parent records live outside that payload.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    (fixture.mount / "c.txt").unlink()
    fixture.make_base_public()
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)

    assert receipt["schema"] == 1
    assert _rows(receipt, "parent_files")
    manifest = _obj(receipt, "manifest")
    assert "parent_files" not in manifest
    assert "unjudged_custody" in receipt
    assert "unjudged_custody" not in manifest
    file_fields = (
        "path", "status", "kind", "sha256", "bytes", "executable",
        "copy_source", "parent_filenode", "target",
    )
    draft_fields = ("node", "parents", "phase", "rev", "subject")
    known: dict[str, object] = {
        key: manifest[key]
        for key in (
            "checkout", "source_revision", "bases", "bundle_nodes",
            "excluded_cache", "excluded_provisioned",
            "working_copy_patch_sha256",
        )
    }
    known["files"] = [
        {key: row[key] for key in file_fields}
        for row in cast("list[dict[str, object]]", manifest["files"])
    ]
    known["drafts"] = [
        {key: row[key] for key in draft_fields}
        for row in cast("list[dict[str, object]]", manifest["drafts"])
    ]
    assert wrkslots_cli._eden_manifest_digest(known) == receipt["digest"]


def test_filenode_archive_still_recovers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The mirror skew case (#3187): an interrupted removal may
    # have left an archive with parent filenodes and no parent/
    # directory long ago, and recovery still finishes from it.
    # Modified, removed and missing paths all ride along, so a
    # discrimination rule stricter than the old code -- which
    # guaranteed a filenode for removed and missing paths -- can't
    # pass here unnoticed.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    fixture.sl("rm", "b.txt")
    (fixture.mount / "c.txt").unlink()
    fixture.make_base_public()
    manifest = fixture.sl("manifest", "--debug", "-r", fixture.base)
    filenodes = {
        name: next(
            line.split()[0]
            for line in manifest.splitlines() if line.endswith(f" {name}")
        )
        for name in ("a.txt", "b.txt", "c.txt")
    }
    real_update = wrkslots_cli._finish_state_update
    interrupted = False

    def interrupt_once(*a: object, **k: object) -> object:
        nonlocal interrupted
        if not interrupted:
            interrupted = True
            raise wrkslots_cli.Refusal("simulated interruption after eden remove")
        return real_update(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_state_update", interrupt_once)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="simulated interruption"):
        args.handler(args)  # type: ignore[attr-defined]
    assert not fixture.mount.exists()
    assert wrkslots_cli._outstanding_journals(fixture.config)

    receipt_path, receipt = _receipt(fixture)
    archive = receipt_path.parent
    shutil.rmtree(archive / "parent")
    del receipt["parent_files"]
    # No custody key either (#3187): an archive with real files
    # proves everything it archived without one, which is the
    # shape an older archive actually had. A custody-only receipt
    # with its key deleted is hollow instead, and its own case
    # refuses on it.
    del receipt["unjudged_custody"]
    assert {
        _text(row, "path"): row["status"] for row in _rows(receipt, "files")
    } == {"a.txt": "M", "b.txt": "R", "c.txt": "!"}
    for row in [
        *_rows(receipt, "files"),
        *cast("list[dict[str, object]]", _obj(receipt, "manifest")["files"]),
    ]:
        row["parent_filenode"] = filenodes[_text(row, "path")]
    receipt["digest"] = wrkslots_cli._eden_manifest_digest(_obj(receipt, "manifest"))
    receipt_path.write_text(json.dumps(receipt))
    archive.rename(
        archive.with_name(
            archive.name.rsplit("-eden-", 1)[0] + "-eden-" + _text(receipt, "digest")
        )
    )

    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    assert recover.handler(recover) == 0
    assert wrkslots_cli._load_active(fixture.config).slots == ()


def _rewrite_parent_and_hash(
    receipt_path: Path, receipt: dict[str, object], path: str, data: bytes
) -> None:
    # The file and its recorded hash move together, and the digest
    # doesn't carry parent content, so the receipt stays perfectly
    # self-consistent (#3187).
    (receipt_path.parent / "parent" / path).write_bytes(data)
    row = next(
        item for item in _rows(receipt, "parent_files") if item["path"] == path
    )
    row["sha256"] = hashlib.sha256(data).hexdigest()
    receipt_path.write_text(json.dumps(receipt))


def test_deleted_parent_key_does_not_pass_as_an_older_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3187 review: a new archive always writes a null filenode, so
    # deleting parent_files and parent/ can't be what makes it an
    # older archive. The missing case matters most -- parent/ is the
    # only preservation a missing file has -- and the modified case
    # pins the strict reading, since the old code could occasionally
    # record a modified path with no filenode and this slice refuses
    # that shape rather than guessing.
    for label, path in (("missing", "c.txt"), ("modified", "a.txt")):
        fixture = _Fixture(tmp_path / label)
        _install_runner(monkeypatch, fixture.runner)
        if label == "missing":
            (fixture.mount / "c.txt").unlink()
        else:
            (fixture.mount / "a.txt").write_text("two\n")
        fixture.make_base_public()
        proof = _salvage_direct(fixture)
        receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
        assert wrkslots_cli._verify_eden_archive_files(
            proof.archive_dir, receipt
        ) is None

        shutil.rmtree(proof.archive_dir / "parent")
        del receipt["parent_files"]
        proof.receipt_path.write_text(json.dumps(receipt))

        assert wrkslots_cli._verify_eden_archive_files(
            proof.archive_dir, receipt
        ) == f"parent:{path}", label
        with pytest.raises(wrkslots_cli.Refusal, match=rf"parent:{path}"):
            wrkslots_cli._manifest_from_receipt(receipt, proof.archive_dir)
        # A lookup that knows the parents gets no proof, not a
        # refusal, so recovery's pre-lock pass can salvage the
        # current state again instead of raising on the archive
        # that blocks the repair.
        assert wrkslots_cli._find_eden_salvage_proof(
            fixture.config, fixture.record, fixture.record.checkouts[0],
            (fixture.config.control,), digest=proof.digest,
            expected_parents=proof.manifest.parents,
        ) is None, label
        # The standalone lookup knows no fresh parents, as on the
        # gone route, and it refuses rather than verifying hollow.
        with pytest.raises(wrkslots_cli.Refusal, match=rf"parent:{path}"):
            wrkslots_cli._find_eden_salvage_proof(
                fixture.config, fixture.record, fixture.record.checkouts[0],
                (fixture.config.control,),
            )


def test_parent_rewritten_with_its_hash_fails_the_current_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3187 review: the current-state check compares the reloaded
    # receipt against the in-memory proof, not against itself, so a
    # parent file and its hash rewritten together between salvage
    # and finish can't pass as the salvaged state.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    fixture.make_base_public()
    real_begin = wrkslots_cli._begin_finish
    rewritten = False

    def rewrite_then_begin(*a: object, **k: object) -> object:
        nonlocal rewritten
        if not rewritten:
            rewritten = True
            receipt_path, receipt = _receipt(fixture)
            digest = receipt["digest"]
            _rewrite_parent_and_hash(receipt_path, receipt, "a.txt", b"XXX\n")
            assert receipt["digest"] == digest
        return real_begin(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", rewrite_then_begin)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match=r"parent:a\.txt"):
        args.handler(args)  # type: ignore[attr-defined]

    assert fixture.mount.is_dir()
    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == [
        "eden-a"
    ]
    assert not any(
        call[0] == "eden" and "remove" in call for call in fixture.runner.calls
    )
    _receipt_path, receipt = _receipt(fixture)
    assert receipt["result"] == "failed"
    assert _obj(receipt, "verification")["failed_check"] == "parent:a.txt"


def test_recovery_repairs_a_same_digest_archive_with_wrong_parents(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3187 review: the digest no longer carries parent content,
    # so a digest-only lookup found a same-digest archive with
    # wrong parent records, skipped the re-salvage that would have
    # repaired it, and then refused under the locks on every rerun.
    # Recovery now treats it as no proof and salvages the current
    # state again, before the locks.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("two\n")
    (fixture.mount / "c.txt").unlink()
    fixture.make_base_public()
    real_remove_paths = wrkslots_cli._finish_remove_paths
    killed = False

    def kill_once(*a: object, **k: object) -> object:
        nonlocal killed
        if not killed:
            killed = True
            raise RuntimeError("simulated interruption after finish journal")
        return real_remove_paths(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", kill_once)
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(RuntimeError, match="simulated interruption"):
        args.handler(args)  # type: ignore[attr-defined]
    assert wrkslots_cli._outstanding_journals(fixture.config)
    assert fixture.mount.is_dir()
    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", real_remove_paths)

    receipt_path, receipt = _receipt(fixture)
    digest = receipt["digest"]
    _rewrite_parent_and_hash(receipt_path, receipt, "a.txt", b"XXX\n")
    # Nothing about the archive announces the damage on its own:
    # the digest is untouched and the receipt verifies itself.
    assert receipt["digest"] == digest
    assert wrkslots_cli._verify_eden_archive_files(
        receipt_path.parent, receipt
    ) is None

    salvage_lock_states: list[bool] = []
    real_salvage = wrkslots_cli._salvage_eden_checkout

    def recording_salvage(*a: object, **k: object) -> object:
        salvage_lock_states.append(wrkslots_cli._MUTATION_LOCKS_HELD.get())
        return real_salvage(*a, **k)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_salvage_eden_checkout", recording_salvage)
    recover = _cli_args(
        fixture.root, "recover", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()),
    )
    assert recover.handler(recover) == 0
    assert wrkslots_cli._load_active(fixture.config).slots == ()
    assert salvage_lock_states and not any(salvage_lock_states)
    receipts = fixture.receipts()
    finals = [path for path in receipts if ".failed" not in path.parent.name]
    asides = [path for path in receipts if ".failed" in path.parent.name]
    assert len(finals) == 1, receipts
    assert len(asides) == 1, receipts
    assert (finals[0].parent / "parent" / "a.txt").read_bytes() == b"one\n"
    assert (finals[0].parent / "parent" / "c.txt").read_bytes() == b"cee\n"
    assert (asides[0].parent / "parent" / "a.txt").read_bytes() == b"XXX\n"
    final_receipt = cast(
        "dict[str, object]", json.loads(finals[0].read_text())
    )
    assert final_receipt["digest"] == digest
    assert final_receipt["result"] == "verified"


def test_files_verbose_print0_parsing() -> None:
    raw = "         6   a.txt\x00        18 x exec.sh\x00         9 l link\x00"
    assert [
        (item.size, item.flag, item.path)
        for item in eden.parse_files_verbose_print0(raw)
    ] == [(6, " ", "a.txt"), (18, "x", "exec.sh"), (9, "l", "link")]
    # A directory answers with every file under it, which is what
    # lets enumeration refuse it instead of concatenating it.
    assert len(eden.parse_files_verbose_print0(
        "         7   dir/one\x00         7   dir/two\x00"
    )) == 2
    with pytest.raises(eden.EdenError):
        eden.parse_files_verbose_print0("        18 t tree\x00")


# ------------------------------- the working-copy parent (#3372)


def test_info_parser_judges_both_revisions() -> None:
    base, draft = "a" * 40, "b" * 40
    raw: dict[str, object] = {
        "mount": "/m", "state_dir": "/s", "backing_repo": "/r",
        "checked_out_revision": base, "working_copy_parent": draft,
    }
    info = eden.parse_info(json.dumps(raw))
    assert info.revision == base
    assert info.working_copy_parent == info.current_revision == draft
    # An older daemon doesn't report the parent, and the checked-out
    # revision is all it can offer.
    del raw["working_copy_parent"]
    assert eden.parse_info(json.dumps(raw)).current_revision == base
    # Present but unusable isn't absent: falling back there would
    # judge a revision that may lag the working copy.
    for bad in (None, "", "not-a-node", "B" * 40, 7):
        raw["working_copy_parent"] = bad
        with pytest.raises(eden.EdenError, match="invalid working_copy_parent"):
            eden.parse_info(json.dumps(raw))
    raw["working_copy_parent"] = draft
    raw["checked_out_revision"] = "not-a-node"
    with pytest.raises(eden.EdenError, match="invalid checked_out_revision"):
        eden.parse_info(json.dumps(raw))


def _newer_public(fixture: _Fixture) -> str:
    """One public commit off the base, with the working copy on it."""
    fixture.sl("goto", fixture.base)
    (fixture.mount / "pub.txt").write_text("pub\n")
    fixture.sl("add", "pub.txt")
    public = fixture.commit("newer public")
    fixture.sl("phase", "-p", "-r", public)
    _run_sl(fixture.env, "-R", str(fixture.backing), "phase", "-p", "-r", public)
    assert fixture.sl("log", "-r", public, "-T", "{phase}") == "public"
    return public


def test_committed_slot_salvages_against_the_working_copy_parent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A draft on a public base, plus a dirty tracked file. Eden's
    # checked-out revision is still the public base, which is the
    # shape that refused by construction, and the dirty file's
    # parent version has to come from the draft rather than it.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    draft = fixture.commit("own draft")
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("dirty\n")
    assert fixture.runner.checked_out_revision == fixture.base != draft
    assert fixture.sl("log", "-r", fixture.base, "-T", "{phase}") == "public"

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert not fixture.slot_path.exists()
    receipt_path, receipt = _receipt(fixture)
    assert receipt["source_revision"] == draft
    assert receipt["recorded_head"] == fixture.base
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [draft]
    assert (receipt_path.parent / "parent" / "a.txt").read_bytes() == b"draft\n"
    assert (receipt_path.parent / "files" / "a.txt").read_bytes() == b"dirty\n"
    assert receipt["result"] == "verified"


def test_a_clean_move_to_a_newer_public_revision_salvages(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Nothing is dirty and nothing is draft, so the moved revision
    # is the whole reason an archive stands. It isn't a hollow
    # receipt, because its source isn't the recorded head.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    public = _newer_public(fixture)
    assert fixture.runner.checked_out_revision == fixture.base != public
    assert fixture.sl("status") == ""

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert not fixture.slot_path.exists()
    _receipt_path, receipt = _receipt(fixture)
    assert receipt["source_revision"] == public
    assert _rows(receipt, "drafts") == []
    assert _rows(receipt, "files") == []
    assert receipt["result"] == "verified"
    for name in ("export", "bundle", "clone"):
        assert _sl_commands(fixture, name) == [], name


def test_a_rebased_stack_judged_mid_stack_keeps_its_tip_in_custody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The current position decides what's owned. After a rebase onto
    # a newer public commit, a working copy in the middle of the
    # stack owns the drafts under it; the rebased tip above it was
    # never captured, so it takes custody and stays in the backing.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    first = fixture.commit("first draft")
    (fixture.mount / "b.txt").write_text("two\n")
    tip = fixture.commit("second draft")
    fixture.make_base_public()
    public = _newer_public(fixture)
    fixture.sl("goto", tip)
    fixture.sl("rebase", "-s", first, "-d", public)
    rebased = fixture.sl("log", "-r", "draft() & ::.", "-T", "{node}\n").split()
    assert len(rebased) == 2 and rebased != [first, tip]
    fixture.sl("goto", rebased[0])
    assert fixture.runner.checked_out_revision == fixture.base

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert not fixture.slot_path.exists()
    _receipt_path, receipt = _receipt(fixture)
    assert receipt["source_revision"] == rebased[0]
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [rebased[0]]
    assert _obj(receipt, "manifest")["bases"] == [public]
    assert rebased[1] in [_text(item, "node") for item in _custody(receipt)]
    # A rebased commit holds extras its patch doesn't carry, so
    # `import --exact` called this archive damaged until #3372. The
    # bundle proved the exact node, and nothing needed a clone.
    assert receipt["result"] == "verified-downgraded"
    assert _rows(receipt, "drafts")[0]["proof"] == "bundle-only"
    assert _sl_commands(fixture, "clone") == []
    assert (_receipt_path.parent / "patches").is_dir()
    assert _run_sl(
        fixture.env, "-R", str(fixture.backing), "log", "--hidden",
        "-r", rebased[1], "-T", "{desc}",
    ) == "second draft"


def test_a_rewritten_draft_with_a_fresh_child_and_dirt_still_clones(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The ordinary slot this fix frees isn't clean and mid-stack. It
    # rebased its stack, committed again on top, and left a tracked
    # file dirty, and both of those bring the verification clone back
    # (#3372). That's the composition where `import --exact` used to
    # abort, so the rewritten draft has to read bundle-only beside a
    # child that still imports exactly at it, with the dirty file's
    # parent bytes coming from the child.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    first = fixture.commit("first draft")
    fixture.make_base_public()
    public = _newer_public(fixture)
    fixture.sl("goto", first)
    fixture.sl("rebase", "-s", first, "-d", public)
    rewritten = fixture.sl("log", "-r", ".", "-T", "{node}")
    assert rewritten != first
    assert "mutpred" in fixture.sl(
        "log", "-r", rewritten, "-T", "{extras % '{key},'}"
    )
    (fixture.mount / "a.txt").write_text("child\n")
    child = fixture.commit("fresh child")
    assert fixture.sl(
        "log", "-r", child, "-T", "{extras % '{key},'}"
    ) == "branch,"
    (fixture.mount / "a.txt").write_text("dirty\n")
    assert fixture.runner.checked_out_revision == fixture.base

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert not fixture.slot_path.exists()
    receipt_path, receipt = _receipt(fixture)
    assert receipt["source_revision"] == child
    assert _obj(receipt, "manifest")["bases"] == [public]
    assert {
        _text(item, "node"): _text(item, "proof")
        for item in _rows(receipt, "drafts")
    } == {rewritten: "bundle-only", child: "import-verified"}
    assert {
        _text(item, "node"): _text(item, "result")
        for item in _rows(_obj(receipt, "verification"), "patches")
    } == {rewritten: "bundle-only", child: "import-verified"}
    assert _obj(receipt, "working_copy_patch")["proof"] == "verified"
    assert _obj(receipt, "verification")["working_copy_patch"] == "verified"
    assert (receipt_path.parent / "parent" / "a.txt").read_bytes() == b"child\n"
    assert (receipt_path.parent / "files" / "a.txt").read_bytes() == b"dirty\n"
    assert receipt["result"] == "verified-downgraded"
    # The child patch and the working-copy patch both need proving in
    # a clone, so this archive doesn't get the lossy-only skip.
    assert _sl_commands(fixture, "clone")


def test_an_older_daemon_without_the_parent_still_salvages_uncommitted_work(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.runner.omit_working_copy_parent = True
    (fixture.mount / "notes.txt").write_text("work\n")
    fixture.make_base_public()

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    assert not fixture.slot_path.exists()
    receipt_path, _receipt_doc = _receipt(fixture)
    assert (receipt_path.parent / "files" / "notes.txt").read_text() == "work\n"


def test_a_genuine_parent_mismatch_refuses_and_keeps_everything(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Both shapes refuse the same way: a daemon naming another node,
    # and an older daemon whose only revision lags a commit. The
    # fallback is the safe direction, since it can't prove `.`.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("own draft")
    fixture.make_base_public()
    fixture.runner.working_copy_parent = "c" * 40
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="working copy at"):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.mount.is_dir() and fixture.receipts() == []

    fixture.runner.working_copy_parent = None
    fixture.runner.omit_working_copy_parent = True
    with pytest.raises(wrkslots_cli.Refusal, match="working copy at"):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.mount.is_dir() and fixture.receipts() == []


# --- dead rows (#3382 eden-dead-rows) -----------------------------------
# A reboot leaves held and unheld agent rows whose daemons are down, whose
# checkouts list unmounted, and whose overlays may hold real work. These
# cases run the restart machinery for real against the fake manager, so
# dirty work is salvaged by the ordinary gated path rather than trusted.


def test_a_dead_daemon_restarts_and_its_dirty_checkout_salvages(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    manager = _install_manager(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\\n")
    draft = fixture.commit("own draft")
    (fixture.mount / "notes.txt").write_text("untracked work\\n")
    fixture.make_base_public()
    fixture.runner.daemon_down = True

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert wrkslots_cli._load_active(fixture.config).slots == ()
    assert not fixture.slot_path.exists()
    assert any("start" in call for call in manager.calls)
    receipt_path, receipt = _receipt(fixture)
    assert (receipt_path.parent / "files" / "notes.txt").read_text() == (
        "untracked work\\n"
    )
    assert [_text(item, "node") for item in _rows(receipt, "drafts")] == [draft]
    assert any(
        "restarted the slot's own dead Eden daemon" in line
        for line in _archived_validation(fixture)
    )


def test_a_clean_unmounted_checkout_removes_after_a_restart(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    _install_manager(monkeypatch, fixture.runner)
    fixture.make_base_public()
    fixture.runner.daemon_down = True

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]

    assert not fixture.slot_path.exists()
    assert fixture.receipts() == []
    validation = _archived_validation(fixture)
    assert any("restarted the slot's own dead" in line for line in validation)
    assert any("enumerated clean" in line for line in validation)


def test_a_down_daemon_that_lists_plain_restarts_from_enumeration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # ``eden list`` doesn't always carry the suffix for a down daemon, so
    # enumeration's refusal is the other door into the same restart.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    _install_manager(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\\n")
    fixture.make_base_public()
    fixture.runner.daemon_down = True
    fixture.runner.down_lists_plain = True

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    assert not fixture.slot_path.exists()
    receipt_path, _doc = _receipt(fixture)
    assert (receipt_path.parent / "files" / "notes.txt").read_text() == "work\\n"


def test_a_failed_restart_keeps_todays_refusal_and_no_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    manager = _install_manager(monkeypatch, fixture.runner, fail_start=True)
    (fixture.mount / "notes.txt").write_text("work\\n")
    fixture.make_base_public()
    fixture.runner.daemon_down = True

    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(
        wrkslots_cli.Refusal, match="is not mounted.*restart-slot-daemons"
    ):
        args.handler(args)  # type: ignore[attr-defined]

    assert any("start" in call for call in manager.calls)
    assert wrkslots_cli._outstanding_journals(fixture.config) == []
    assert fixture.mount.is_dir()
    assert [row.slot for row in wrkslots_cli._load_active(fixture.config).slots] == [
        "eden-a"
    ]
    assert fixture.receipts() == []


def test_held_live_and_ungated_removals_never_restart(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    def trap(*_a: object, **_k: object) -> object:
        raise AssertionError("a refusal restarted the daemon")

    monkeypatch.setattr(eden, "restart_slot_daemon", trap)
    # Ungated: no coordinator authorisation at all.
    fixture = _Fixture(tmp_path / "ungated")
    _install_runner(monkeypatch, fixture.runner)
    manager = _install_manager(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\\n")
    fixture.make_base_public()
    fixture.runner.daemon_down = True
    args = fixture.remove_args()
    with pytest.raises(wrkslots_cli.Refusal, match="restart-slot-daemons"):
        args.handler(args)  # type: ignore[attr-defined]
    assert manager.calls == [] and fixture.mount.is_dir()

    # Held: the hold is the refusal, in its ordinary site.
    fixture = _Fixture(tmp_path / "held")
    _install_runner(monkeypatch, fixture.runner)
    manager = _install_manager(monkeypatch, fixture.runner)
    (fixture.mount / "notes.txt").write_text("work\\n")
    fixture.make_base_public()
    hold = _cli_args(fixture.root, "hold", "eden-a", "--reason", "keep this work")
    assert hold.handler(hold) == 0
    fixture.runner.daemon_down = True
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="is held"):
        args.handler(args)  # type: ignore[attr-defined]
    assert manager.calls == [] and fixture.mount.is_dir()
    assert wrkslots_cli._outstanding_journals(fixture.config) == []

    # Live owner: it can remount its own checkout.
    fixture = _Fixture(tmp_path / "live")
    _install_runner(monkeypatch, fixture.runner)
    manager = _install_manager(monkeypatch, fixture.runner)
    live_record = dataclasses.replace(
        fixture.record, owner=wrkslots_cli._read_process_identity(os.getpid())
    )
    state = wrkslots_cli._load_active(fixture.config)
    wrkslots_cli._write_active_state(
        fixture.config, wrkslots_cli._replace_record(state, live_record),
        action="slot-created", slot="eden-a", evidence={},
    )
    (fixture.mount / "notes.txt").write_text("work\\n")
    fixture.make_base_public()
    fixture.runner.daemon_down = True
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal):
        args.handler(args)  # type: ignore[attr-defined]
    assert manager.calls == [] and fixture.mount.is_dir()


def _gone_with_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, custody_only: bool = False
) -> tuple[_Fixture, Path]:
    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    _install_manager(monkeypatch, fixture.runner, fail_start=True)
    fixture.make_base_public()
    if custody_only:
        (fixture.mount / "a.txt").write_text("orphan\\n")
        fixture.commit("orphan")
        fixture.sl("goto", fixture.base)
    else:
        (fixture.mount / "notes.txt").write_text("work\\n")
    proof = _salvage_direct(fixture)
    shutil.rmtree(fixture.mount)
    fixture.runner.gone = True
    fixture.runner.daemon_down = True
    return fixture, proof.archive_dir


def test_a_gone_checkout_leaves_on_its_verified_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    for name, custody_only in (("files", False), ("custody", True)):
        fixture, archive = _gone_with_receipt(
            tmp_path / name, monkeypatch, custody_only=custody_only
        )
        if custody_only:
            # Custody-only is the claim, so the receipt has to say
            # so: a classification regression that salvaged a file
            # or a draft instead would otherwise pass this case
            # while proving nothing about the receipt-only shape.
            receipt = cast(
                "dict[str, object]",
                json.loads((archive / "receipt.json").read_text()),
            )
            assert _rows(receipt, "files") == []
            assert _rows(receipt, "drafts") == []
            assert receipt["bundle"] is None
            assert receipt["working_copy_patch"] is None
            assert receipt["source_revision"] == receipt["recorded_head"]
            assert _custody(receipt), receipt
        args = fixture.remove_args("--coordinator-authorized")
        assert args.handler(args) == 0, name  # type: ignore[attr-defined]
        assert not fixture.slot_path.exists(), name
        validation = _archived_validation(fixture)
        assert any(str(archive) in line for line in validation), name
        assert any(
            "couldn't be re-enumerated" in line for line in validation
        ), name


def test_an_unmounted_checkout_leaves_on_its_receipt_when_restart_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    _install_manager(monkeypatch, fixture.runner, fail_start=True)
    fixture.make_base_public()
    (fixture.mount / "notes.txt").write_text("work\\n")
    proof = _salvage_direct(fixture)
    fixture.runner.daemon_down = True

    args = fixture.remove_args("--coordinator-authorized")
    assert args.handler(args) == 0  # type: ignore[attr-defined]
    assert not fixture.slot_path.exists()
    assert any(
        str(proof.archive_dir) in line for line in _archived_validation(fixture)
    )


def test_a_gone_checkout_without_a_receipt_refuses_honestly(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    _install_manager(monkeypatch, fixture.runner, fail_start=True)
    fixture.make_base_public()
    shutil.rmtree(fixture.mount)
    fixture.runner.gone = True
    fixture.runner.daemon_down = True

    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(
        wrkslots_cli.Refusal, match="gone.*no verified Eden salvage receipt"
    ):
        args.handler(args)  # type: ignore[attr-defined]
    assert wrkslots_cli._outstanding_journals(fixture.config) == []
    assert fixture.slot_path.is_dir()


def test_a_receipt_for_another_life_or_a_damaged_one_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    fixture, archive = _gone_with_receipt(tmp_path / "mismatch", monkeypatch)
    receipt_path = archive / "receipt.json"
    intact = receipt_path.read_text()
    for key, value in (
        ("machine", "node-b"),
        ("mount", "/somewhere/else"),
        ("basis", "operator-word"),
        ("coordinator_authorized", False),
        ("recorded_at", "2026-11-15T00:00:30Z"),
    ):
        receipt = json.loads(intact)
        receipt[key] = value
        receipt_path.write_text(json.dumps(receipt))
        args = fixture.remove_args("--coordinator-authorized")
        with pytest.raises(wrkslots_cli.Refusal, match="doesn't bind"):
            args.handler(args)  # type: ignore[attr-defined]
        assert fixture.slot_path.is_dir(), key
        assert wrkslots_cli._outstanding_journals(fixture.config) == [], key
    receipt_path.write_text(intact)
    # A row whose head moved after salvage isn't the row the receipt judged.
    moved = dataclasses.replace(
        fixture.record,
        checkouts=(dataclasses.replace(fixture.record.checkouts[0], head="c" * 40),),
    )
    state = wrkslots_cli._load_active(fixture.config)
    wrkslots_cli._write_active_state(
        fixture.config, wrkslots_cli._replace_record(state, moved),
        action="slot-created", slot="eden-a", evidence={},
    )
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="doesn't bind.*head"):
        args.handler(args)  # type: ignore[attr-defined]

    fixture, archive = _gone_with_receipt(tmp_path / "damaged", monkeypatch)
    (archive / "files" / "notes.txt").write_text("tampered\\n")
    args = fixture.remove_args("--coordinator-authorized")
    with pytest.raises(wrkslots_cli.Refusal, match="verification failed"):
        args.handler(args)  # type: ignore[attr-defined]
    assert fixture.slot_path.is_dir()
    assert wrkslots_cli._outstanding_journals(fixture.config) == []


def test_a_fresh_receipt_is_the_newest_across_roots_or_a_refusal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """No older archive stands in for a newer state (#3382 review).

    Recovery's finder searches roots in order and skips a receipt
    that won't load, because a journal pins its record and its
    enumerated routes can salvage again. A fresh removal has
    neither, so both habits substituted an older archive for the
    state the removal was standing on. These are real archives
    verified in full; only their recorded times move, since two
    salvages in one test can land in the same second.
    """

    fixture = _Fixture(tmp_path, handoff=False)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "notes.txt").write_text("old work\\n")
    old = _salvage_direct(fixture).archive_dir
    (fixture.mount / "notes.txt").write_text("newer work\\n")
    newer = _salvage_direct(fixture).archive_dir
    assert old != newer

    def rewrite(archive: Path, **changes: object) -> None:
        path = archive / "receipt.json"
        receipt = json.loads(path.read_text())
        for key, value in changes.items():
            if value is None:
                receipt.pop(key, None)
            else:
                receipt[key] = value
        path.write_text(json.dumps(receipt))

    rewrite(old, recorded_at="2026-11-16T00:00:00Z")
    rewrite(newer, recorded_at="2026-11-17T00:00:00Z")
    explicit = tmp_path / "explicit"
    parent = wrkslots_cli._eden_archive_parent(
        fixture.config, fixture.record, explicit
    )
    parent.mkdir(parents=True)
    explicit_old = parent / old.name
    shutil.copytree(old, explicit_old)
    shutil.rmtree(old)

    def fresh() -> wrkslots_cli._EdenSalvageProof | None:
        return wrkslots_cli._eden_verified_receipt_proof(
            fixture.config, fixture.record, fixture.record.checkouts[0],
            explicit,
        )

    # The explicit root holds only the old receipt, and it doesn't
    # win for being searched first.
    proof = fresh()
    assert proof is not None and proof.archive_dir == newer
    assert (newer / "files" / "notes.txt").read_text() == "newer work\\n"
    intact = (newer / "receipt.json").read_text()

    # A finalized archive whose receipt won't load refuses by name.
    # Recovery's finder still skips it beside the genuine archive,
    # which is the repair-friendly half this change leaves alone.
    damaged = newer.parent / "main-eden-damaged"
    damaged.mkdir()
    (damaged / "receipt.json").write_text("{truncated")
    with pytest.raises(wrkslots_cli.Refusal, match="won't load") as raised:
        fresh()
    assert str(damaged) in str(raised.value)
    assert "no older archive may substitute" in str(raised.value)
    recovered = wrkslots_cli._find_eden_salvage_proof(
        fixture.config, fixture.record, fixture.record.checkouts[0],
        (wrkslots_cli._default_salvage_archive_root(fixture.config),),
    )
    assert recovered is not None and recovered.archive_dir == newer
    shutil.rmtree(damaged)
    intact = (newer / "receipt.json").read_text()

    # Damage selection can't order or attribute refuses the same
    # way, and so does a newest receipt naming another generation:
    # filtering it out would have handed the removal the old one.
    # An empty or unknown checkout name is the same misplacement in
    # the one field selection does filter on, so it refuses by name
    # rather than skipping as a sibling's and letting the old
    # archive win; the writer only archives the row's own checkouts.
    for changes, wording in (
        ({"recorded_at": "not-a-time"}, "no readable recorded_at"),
        ({"checkout": None}, "doesn't name its checkout"),
        ({"checkout": ""}, r"doesn't hold \(''\)"),
        ({"checkout": "zzz-unknown"}, r"doesn't hold \('zzz-unknown'\)"),
        ({"generation": 2}, "doesn't bind.*generation"),
    ):
        rewrite(newer, **changes)
        with pytest.raises(wrkslots_cli.Refusal, match=wording) as raised:
            fresh()
        if "doesn't hold" in wording:
            assert str(newer) in str(raised.value)
            assert "no older archive may substitute" in str(raised.value)
        (newer / "receipt.json").write_text(intact)

    # A known sibling's archive really isn't this checkout's, even
    # when it's the newest thing standing there, so judging the name
    # doesn't turn a genuine sibling into a refusal.
    sibling_archive = newer.parent / "sibling-eden-newest"
    shutil.copytree(newer, sibling_archive)
    rewrite(
        sibling_archive, checkout="sibling",
        recorded_at="2026-11-18T00:00:00Z",
    )
    record = dataclasses.replace(
        fixture.record,
        checkouts=fixture.record.checkouts + (
            dataclasses.replace(
                fixture.record.checkouts[0], name="sibling",
                path=fixture.record.checkouts[0].path + "-sibling",
            ),
        ),
    )
    proof = wrkslots_cli._eden_verified_receipt_proof(
        fixture.config, record, record.checkouts[0], explicit,
    )
    assert proof is not None and proof.archive_dir == newer
    shutil.rmtree(sibling_archive)

    # Second precision makes differing receipts at the newest time
    # ambiguous, so the removal won't guess which state came last.
    rewrite(explicit_old, recorded_at="2026-11-17T00:00:00Z")
    with pytest.raises(
        wrkslots_cli.Refusal, match="receipts differ.*won't pick one"
    ):
        fresh()
    rewrite(explicit_old, recorded_at="2026-11-16T00:00:00Z")
    proof = fresh()
    assert proof is not None and proof.archive_dir == newer

    # One digest doesn't settle it either, because custody sits
    # outside the digest: a same-second copy preserving other
    # custody refuses, while an exact copy of the receipt is one
    # state in either root.
    copy = explicit_old.parent / "main-eden-copy"
    shutil.copytree(newer, copy)
    receipt = json.loads((copy / "receipt.json").read_text())
    receipt["unjudged_custody"]["candidates"] = [{
        "node": "e" * 40, "author": "x", "date": 1, "subject": "s",
    }]
    (copy / "receipt.json").write_text(json.dumps(receipt))
    assert receipt["digest"] == json.loads(intact)["digest"]
    with pytest.raises(
        wrkslots_cli.Refusal, match="receipts differ.*won't pick one"
    ):
        fresh()
    # Exact copies whose stored verification is stale stay one
    # state on the rerun, too. Verifying the winner rewrites its
    # verification and result, so counting that bookkeeping would
    # make the second attempt refuse an ambiguity the first one
    # created; the receipts really do differ on disk by then.
    stale = json.loads(intact)
    stale["verification"] = {"files": "verified", "detail": "older level"}
    stale["result"] = "verified-downgraded"
    for archive in (newer, copy):
        (archive / "receipt.json").write_text(json.dumps(stale))
    proof = fresh()
    assert proof is not None and proof.archive_dir in {newer, copy}
    assert (newer / "receipt.json").read_text() != (
        copy / "receipt.json"
    ).read_text()
    proof = fresh()
    assert proof is not None and proof.archive_dir in {newer, copy}
    # Custody still refuses beside that rewritten winner.
    receipt = json.loads((copy / "receipt.json").read_text())
    receipt["unjudged_custody"]["candidates"] = [{
        "node": "e" * 40, "author": "x", "date": 1, "subject": "s",
    }]
    (copy / "receipt.json").write_text(json.dumps(receipt))
    with pytest.raises(
        wrkslots_cli.Refusal, match="receipts differ.*won't pick one"
    ):
        fresh()
    shutil.rmtree(copy)
    (newer / "receipt.json").write_text(intact)

    # Both stamps truncate to seconds, so a receipt written within
    # a second of expiry lands exactly on heartbeat plus
    # time-to-live and counts; one second earlier doesn't.
    rewrite(explicit_old, recorded_at="2026-11-15T00:00:30Z")
    rewrite(newer, recorded_at="2026-11-15T00:01:00Z")
    proof = fresh()
    assert proof is not None and proof.archive_dir == newer
    rewrite(newer, recorded_at="2026-11-15T00:00:59Z")
    with pytest.raises(wrkslots_cli.Refusal, match="falls before"):
        fresh()
