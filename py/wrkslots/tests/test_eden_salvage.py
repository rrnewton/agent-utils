"""Dead-owner Eden salvage on coordinator-authorized remove (#2824)."""

from __future__ import annotations

import argparse
import bz2
import dataclasses
import hashlib
import io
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
            if self.not_mounted and self.live:
                return (0, f"{self.mount} (not mounted)\n", "")
            return (0, f"{self.mount}\n" if self.live else "", "")
        return (0, "", "")


def _install_runner(
    monkeypatch: pytest.MonkeyPatch, runner: _RealSlEdenRunner
) -> None:
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", runner.run_bytes)


class _Fixture:
    def __init__(
        self, tmp_path: Path, *, extra_yml: str = "", handoff: bool = True,
        rich_base: bool = False, ancestry: int = 0,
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
        for index in range(ancestry):
            # Real ancestry behind the base (#3500): the old proof
            # seeded a scratch with the base and all of this, so a
            # fixture whose base is a root can't fail that way.
            (self.backing / "b.txt").write_text(f"ancestor {index}\n")
            nested = self.backing / "dir"
            nested.mkdir(exist_ok=True)
            (nested / f"d{index}.txt").write_text(f"d{index}\n")
            _run_sl(self.env, "-R", str(self.backing), "add", f"dir/d{index}.txt", cwd=self.backing)
            _run_sl(self.env, "-R", str(self.backing), "commit", "-m", f"ancestor {index}")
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
    assert _sl_commands(fixture, "unbundle") == []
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
    # revision unavailable in the isolated scratch (their
    # present() reads answer empty), both items record downgraded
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
        if any(
            item in (f"present({fixture.base})", f"present({draft})")
            for item in argv
        ):
            return (0, "", "")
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


def test_damaged_bundle_contents_fail_the_proof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # A bundle whose bytes don't hash to the revisions they claim
    # fails the proof, even with its receipt sha256 updated to
    # match; it never silently downgrades to a weaker reading
    # (#2824 cold review, #3500 for the check itself).
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("own draft")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)

    bundle = proof.archive_dir / "drafts.bundle"
    damaged = bytearray(bundle.read_bytes())
    damaged[len(damaged) // 2] ^= 0xFF
    bundle.write_bytes(bytes(damaged))
    _obj(receipt, "bundle")["sha256"] = hashlib.sha256(bytes(damaged)).hexdigest()

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == "bundle-contents"
    assert wrkslots_cli._eden_verification_result(verification) == "failed"


def test_working_copy_patch_compare_includes_executable_bit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The patch-apply comparison compares executable bits, not
    # only content: an applied commit Sapling reads without the bit fails the
    # working-copy patch check, in Sapling's own scoped reading
    # of the commit it made (#2824 cold review, #3500).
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
        rc, stdout, stderr = fixture.runner(argv)
        if rc == 0 and "files" in argv and "-v" in argv:
            stdout = stdout.replace("x a.txt", "  a.txt")
        return (rc, stdout, stderr)

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=strip_exec,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == "working-copy-patch"
    assert "executable" in str(verification["detail"])


def test_a_working_copy_import_that_makes_no_commit_fails_the_proof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3500 gate control. The stubs in test_eden.py used to hand
    # salvage a revision hash where their diff belonged and then
    # answer the import with success, and the gate found seven
    # removals refusing because that patch made no commit. Real
    # Sapling aborts on such a patch instead, so the fix belongs
    # to the stub. This keeps the check itself honest: an import
    # that reports success without making the one commit at the
    # source revision still fails by name, rather than verifying
    # whatever the scoped reads can't see.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("two\n")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert _obj(receipt, "verification")["working_copy_patch"] == "verified"

    def makes_nothing(argv: Sequence[str]) -> tuple[int, str, str]:
        if "import" in argv and "--exact" not in argv:
            return (0, "", "")
        return fixture.runner(argv)

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=makes_nothing,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == "working-copy-patch"
    assert "exactly one commit" in str(verification["detail"])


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
    # #3500: this backing names no remote, so nothing unbundles.
    # The bundle proves itself from its bytes in process, which
    # leaves no call to order, and the receipt is where that
    # proof shows; the exact import is the scratch call that
    # still has to precede the removal. The lazy route keeps
    # its own unbundle test.
    import_at = next(
        i for i, c in enumerate(calls)
        if "import" in c and "--exact" in c and "--bypass" in c
    )
    remove_at = next(i for i, c in enumerate(calls) if c[0] == "eden" and c[3:4] == ("remove",))
    assert bundle_at < import_at < remove_at
    assert _sl_commands(fixture, "unbundle") == []
    _receipt_path, receipt = _receipt(fixture)
    assert _obj(receipt, "verification")["bundle"] == "verified"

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
        "wasn't mounted before the locks refuses",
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


def test_files_verbose_print0_strips_only_saplings_hook_lines() -> None:
    """#3494: ``-v`` is Sapling's verbose flag, so hooks announce themselves.

    A real slot refused because a ``pre-files`` pyhook's line stood in
    front of the first record. The lines Sapling puts before the
    records and after the last NUL aren't records, while the same
    text inside a path is the path, and anything else a hook prints
    still refuses.
    """

    record = "         6   a.txt\x00"
    pyhook = (
        "calling pyhook pre-files.files_agent_check: "
        "base64:ZGVmIGNoZWNrKHJlcG8sIGlvLCAqKmt3YXJncyk6:files_agent_check\n"
    )
    assert eden.parse_files_verbose_print0(
        pyhook
        + "running hook pre-files: true\n"
        + record
        + "calling pyhook post-files.done: /hooks.py:done\n"
        + "running hook post-files: true\n"
    ) == eden.parse_files_verbose_print0(record)
    # No records at all, which is a missing path's stdout: both hooks
    # ran, and enumeration then refuses on the path set by name.
    assert eden.parse_files_verbose_print0(
        pyhook + "running hook post-files: true\n"
    ) == ()
    # A path holding a newline and then a hook line is one record.
    tricky = "         6   a\ncalling pyhook pre-files.x: y\nb.txt\x00"
    assert eden.parse_files_verbose_print0(pyhook + tricky)[0].path == (
        "a\ncalling pyhook pre-files.x: y\nb.txt"
    )
    for dirty in (
        "the hook had something to say\n" + record,
        record + "the hook had something to say\n",
        "calling pyhook pre-commit.x: y\n" + record,
        "calling pyhook pre-files.x: y" + record,
    ):
        with pytest.raises(eden.EdenError, match="unreadable"):
            eden.parse_files_verbose_print0(dirty)


def test_files_verbose_print0_reads_real_sapling_hooks(tmp_path: Path) -> None:
    """#3494: the spellings above are Sapling's, not a guess at them."""

    env = _sl_env(tmp_path)
    repo = tmp_path / "repo"
    _run_sl(env, "init", str(repo))
    (repo / "a.txt").write_text("hi\n")
    _run_sl(env, "-R", str(repo), "add", "a.txt", cwd=repo)
    _run_sl(env, "-R", str(repo), "commit", "-m", "init", cwd=repo)
    hook = tmp_path / "hook.py"
    hook.write_text(
        "def check(repo, io, **kwargs):\n    return False\n"
        "def done(repo, io, **kwargs):\n    return False\n"
    )
    config = repo / ".hg" / "hgrc" if (repo / ".hg").is_dir() else repo / ".sl" / "config"
    config.write_text(
        "[hooks]\n"
        f"pre-files.check = python:{hook}:check\n"
        "pre-files = true\n"
        f"post-files.done = python:{hook}:done\n"
        "post-files = true\n"
    )
    sl = shutil.which("sl")
    assert sl is not None
    result = subprocess.run(
        [sl, "--cwd", str(repo), "-R", str(repo), "files", "-v", "-0",
         "-r", ".", "--", "path:a.txt"],
        capture_output=True, text=True, env=env, timeout=120,
    )
    assert result.returncode == 0, result.stderr
    # The hooks really announced themselves, or this proves nothing.
    assert "calling pyhook pre-files.check:" in result.stdout
    assert "running hook post-files: true" in result.stdout
    assert [
        (item.size, item.flag, item.path)
        for item in eden.parse_files_verbose_print0(result.stdout)
    ] == [(3, " ", "a.txt")]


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


def test_verification_moves_the_slots_work_not_the_public_ancestry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # #3500, priced on a real backing first: fifteen removals each
    # spent their whole pool on a seed bundle of a public base tens
    # of millions of revisions deep, while their drafts bundles
    # took seconds. The base here has real ancestry with nested
    # trees behind it, the slot has an amended draft and a clean
    # one, and the working copy changes a tracked file, so the old
    # proof would seed, clone and check trees out. What the calls
    # transfer is the assertion, not only that they return: one
    # drafts bundle against the base, no seed, no init scratch, no
    # pull or goto anywhere, and every import bypassing the
    # working copy.
    fixture = _Fixture(tmp_path, ancestry=12)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("amended draft")
    (fixture.mount / "a.txt").write_text("amended\n")
    fixture.sl("amend")
    amended = fixture.sl("log", "-r", ".", "-T", "{node}")
    (fixture.mount / "dir" / "x.txt").write_text("x\n")
    fixture.sl("add", "dir/x.txt")
    clean = fixture.commit("clean draft")
    (fixture.mount / "c.txt").write_text("working copy\n")
    fixture.runner.calls.clear()
    # Salvage notes the call context before the drafts bundle
    # itself, rather than a test setting it by hand (#3500 cold
    # review): that bundle is the call whose refusal started this.
    contexts: list[str | None] = []
    original_sl = fixture.runner._sl

    def noting(argv: Sequence[str]) -> tuple[int, str, str]:
        if "bundle" in argv:
            contexts.append(wrkslots_cli._EDEN_CALL_CONTEXT.get())
        return original_sl(argv)

    monkeypatch.setattr(fixture.runner, "_sl", noting)

    proof = _salvage_direct(fixture)

    assert contexts and contexts[0] is not None
    assert "owned drafts" in contexts[0] and fixture.base in contexts[0]
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified-downgraded"
    verification = _obj(receipt, "verification")
    assert verification["bundle"] == "verified"
    assert verification["working_copy_patch"] == "verified"
    assert _obj(verification, "bundle_revisions")["commits"] == 2
    assert _obj(verification, "bundle_revisions")["bases"] == [fixture.base]
    assert "holding the bases" in _text(_obj(receipt, "bundle"), "restore_requires")
    levels = {
        _text(item, "node"): item["result"]
        for item in _rows(verification, "patches")
    }
    # The extras came from the bundle's commit text, so the amended
    # draft still reads bundle-only and the clean one imports.
    assert levels == {amended: "bundle-only", clean: "import-verified"}
    calls = [call for call in fixture.runner.calls if call[0] == "sl"]
    bundles = [call for call in calls if "bundle" in call]
    assert len(bundles) == 1 and bundles[0][-1].endswith("drafts.bundle")
    assert "null" not in bundles[0] and fixture.base in bundles[0]
    for forbidden in ("goto", "pull", "init"):
        assert _sl_commands(fixture, forbidden) == [], forbidden
    imports = _sl_commands(fixture, "import")
    assert imports and all("--bypass" in call for call in imports)
    assert not any("all()" in item for call in calls for item in call)


def test_a_lazy_upstream_scratch_unbundles_and_imports_without_a_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Route B from the real backing (#3500): a lazy clone of the
    # upstream is megabytes and doesn't hold the drafts, where a
    # local clone copied gigabytes and aborted. The fixture's
    # upstream is a copy of the backing taken before the draft, and
    # the runner only maps the remote name to it, so Sapling itself
    # clones, unbundles and imports. The draft set before and after
    # is what proves the bundle against the bases, and auto-pull
    # stays off in the offline config so a hash lookup can't fetch
    # the draft the archive is supposed to carry.
    fixture = _Fixture(tmp_path, ancestry=6)
    fixture.make_base_public()
    upstream = tmp_path / "upstream"
    _run_sl(fixture.env, "clone", "--noupdate", str(fixture.backing), str(upstream))
    hgrc = fixture.backing / ".hg" / "hgrc"
    hgrc.write_text((hgrc.read_text() if hgrc.exists() else "") + "\n[paths]\ndefault = upstream.invalid/repo\n")
    original = fixture.runner._sl
    base_seen = False

    def mapped(argv: Sequence[str]) -> tuple[int, str, str]:
        # A selective clone that doesn't hold the base, once
        # (#3500 cold review): the priced clone held its base
        # behind a bookmark it follows, but no contract promises
        # that, so the scratch pulls a missing base by name.
        nonlocal base_seen
        if f"present({fixture.base})" in argv and not base_seen:
            base_seen = True
            return (0, "", "")
        return original([
            str(upstream) if item == "upstream.invalid/repo" else item
            for item in argv
        ])

    monkeypatch.setattr(fixture.runner, "_sl", mapped)
    _install_runner(monkeypatch, fixture.runner)
    (fixture.mount / "a.txt").write_text("draft\n")
    draft = fixture.commit("own draft")
    (fixture.mount / "c.txt").write_text("working copy\n")
    fixture.runner.calls.clear()

    proof = _salvage_direct(fixture)

    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified"
    clones = _sl_commands(fixture, "clone")
    assert clones and all("upstream.invalid/repo" in call for call in clones)
    assert all(str(fixture.mount) not in call for call in clones)
    assert len(_sl_commands(fixture, "unbundle")) == 1
    pulls = _sl_commands(fixture, "pull")
    assert len(pulls) == 1 and fixture.base in pulls[0]
    assert _obj(receipt, "verification")["bundle_bases_pulled"] == [fixture.base]
    assert _sl_commands(fixture, "goto") == []
    draft_reads = [
        call for call in fixture.runner.calls if "draft()" in call
    ]
    assert len(draft_reads) >= 2
    assert "ui.autopullcommits=false" in wrkslots_cli._EDEN_OFFLINE_CONFIGS
    assert draft in {
        _text(item, "node") for item in _rows(receipt, "drafts")
    }


def test_an_archive_whose_checkout_is_gone_still_proves_its_bundle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The bundle proof reads the archive alone (#3500), so a
    # checkout that no longer exists doesn't weaken it: the exact
    # nodes, parents and extras all come from the bytes, and only
    # the patch clone is unavailable, which the local route names
    # as a failed scratch rather than a bundle failure. A
    # bundle-only archive needs no scratch at all and verifies
    # whole.
    fixture = _Fixture(tmp_path, ancestry=4)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("amended")
    (fixture.mount / "a.txt").write_text("amended\n")
    fixture.sl("amend")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    shutil.rmtree(fixture.mount)
    fixture.runner.calls.clear()

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )

    assert verification["failed_check"] is None
    assert verification["bundle"] == "verified"
    assert _sl_commands(fixture, "clone") == []


def test_the_bundle_reader_hashes_every_revision_it_claims(tmp_path: Path) -> None:
    # The reader behind #3500, against bundles Sapling itself
    # writes: ancestry, a modified file, a nested binary, an
    # amended draft's extras, a merge, and an empty commit whose
    # manifest stands with its parent. Damage that debugbundle
    # listed cleanly in the probe -- one flipped content byte in
    # an uncompressed bundle -- refuses here, and so do a
    # truncated stream and a bundle with its trees cut away.
    env = _sl_env(tmp_path)
    repo = tmp_path / "repo"
    _run_sl(env, "init", str(repo))
    for index in range(6):
        (repo / "f.txt").write_text(f"gen{index}\n" * 20)
        (repo / "dir").mkdir(exist_ok=True)
        (repo / "dir" / f"d{index}.txt").write_text(f"d{index}\n")
        _run_sl(env, "-R", str(repo), "add", ".", cwd=repo)
        _run_sl(env, "-R", str(repo), "commit", "-m", f"public {index}", cwd=repo)
    base = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    (repo / "f.txt").write_text("modified\n" * 20)
    _run_sl(env, "-R", str(repo), "commit", "-m", "side one", cwd=repo)
    _run_sl(env, "-R", str(repo), "amend", "-m", "side one amended", cwd=repo)
    one = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "dir" / "deep").mkdir(exist_ok=True)
    (repo / "dir" / "deep" / "y.bin").write_bytes(b"\x00\xff" * 100)
    _run_sl(env, "-R", str(repo), "add", "dir/deep/y.bin", cwd=repo)
    _run_sl(env, "-R", str(repo), "commit", "-m", "side two", cwd=repo)
    two = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    _run_sl(env, "-R", str(repo), "merge", "--noconflict", one, cwd=repo)
    merge = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    _run_sl(env, "-R", str(repo), "commit", "-m", "empty",
            "--config", "ui.allowemptycommit=true", cwd=repo)
    empty = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")

    for name, kind in (("drafts", None), ("plain", "none-v2")):
        path = tmp_path / f"{name}.bundle"
        argv = ["-R", str(repo), "bundle"]
        if kind:
            argv += ["-t", kind]
        _run_sl(env, *argv, "-r", empty, "--base", base, str(path))
        contents = eden.read_bundle_contents(path)
        # Sapling's own listing is the independent reading of what
        # the bundle carries; the hashes are this reader's.
        listed = _run_sl(env, "debugbundle", "--part-type", "changegroup", str(path))
        assert set(contents.commits) == {
            line.strip() for line in listed.splitlines()
            if eden._NODE_RE.fullmatch(line.strip())
        } == {one, two, merge, empty}
        assert set(contents.commits[merge].parents) == {one, two}
        assert "mutpred" in contents.commits[one].extras
        assert contents.commits[empty].changed_files == 0
        assert contents.file_revisions >= 2 and contents.tree_revisions >= 3

    plain = (tmp_path / "plain.bundle").read_bytes()
    at = plain.find(b"side one amended")
    assert at > 0
    for name, damaged in (
        ("flipped", plain[:at] + bytes([plain[at] ^ 1]) + plain[at + 1:]),
        ("truncated", plain[:len(plain) // 2]),
        ("padded", plain + b"\x00" * 8),
        ("not-a-bundle", b"hello\n"),
    ):
        path = tmp_path / f"{name}.bundle"
        path.write_bytes(damaged)
        with pytest.raises(eden.EdenError):
            eden.read_bundle_contents(path)


def _bundle_parts(path: Path) -> list[tuple[str, dict[str, str], bytes]]:
    reader = eden._bundle_stream(path)
    parts = []
    while (part := eden._bundle_part(reader)) is not None:
        parts.append(part)
    return parts


def _frame_bundle(
    parts: Sequence[tuple[str, Sequence[tuple[str, str]], bytes]],
    *, stream_params: str = "", header_tail: bytes = b"",
) -> bytes:
    # Sapling's v2 framing, spelled out so a test can reframe a
    # bundle Sapling wrote with one piece cut away or padded and
    # everything else repaired (#3500 cold review). Damage that
    # merely breaks the framing proves less: the archives that
    # matter are the ones that still read as bundles.
    out = b"HG20" + len(stream_params.encode()).to_bytes(4, "big")
    out += stream_params.encode()
    stream = b""
    for index, (kind, params, payload) in enumerate(parts):
        items = [(key.encode(), value.encode()) for key, value in params]
        header = bytes([len(kind)]) + kind.encode() + index.to_bytes(4, "big")
        header += bytes([len(items), 0])
        header += b"".join(bytes([len(key), len(value)]) for key, value in items)
        header += b"".join(key + value for key, value in items) + header_tail
        stream += len(header).to_bytes(4, "big") + header
        stream += len(payload).to_bytes(4, "big") + payload + (0).to_bytes(4, "big")
    stream += (0).to_bytes(4, "big")
    # Sapling's default, and what every retained bundle carried,
    # so a fixture in their shape shouldn't have to drop it to be
    # reframed.
    if stream_params == "Compression=BZ":
        stream = bz2.compress(stream)
    return out + stream


def _reframe(
    parts: Sequence[tuple[str, dict[str, str], bytes]], **kw: object
) -> bytes:
    return _frame_bundle(
        [(kind, list(params.items()), payload) for kind, params, payload in parts],
        **kw,  # type: ignore[arg-type]
    )


def _changegroup_03(
    payload: bytes, *, flagged: tuple[str, int] | None = None,
    directories: bytes = b"", separator: bool = True,
) -> bytes:
    # One version 02 changegroup in version 03's framing (#3500):
    # two flag bytes in each revision header, and the empty chunk
    # between the manifests and the files that a directory group
    # would otherwise open. Sapling on a gate host writes 02
    # whatever the changegroup3, treemanifest and large-file
    # configuration says -- all three were tried, in the repository
    # and at home, beside a file over the large-file threshold --
    # while the lazy repository the live proof met wrote 03 for
    # every bundle it retained. The fixture therefore starts from
    # a bundle Sapling itself wrote and moves only the framing
    # the version moves, and Sapling unbundling the result is what
    # says the framing is its own rather than this reader's idea
    # of it. The parameters write the shapes a reader has to
    # refuse: a storage flag in a named section, a directory
    # group, and the empty chunk missing or doubled.
    reader = eden._BundleReader(io.BytesIO(payload))

    def group(section: str) -> bytes:
        out = b""
        first = True
        while True:
            size = reader.u32()
            if size == 0:
                return out + (0).to_bytes(4, "big")
            body = reader.read(size - 4)
            flags = (
                flagged[1] if flagged is not None
                and flagged[0] == section and first else 0
            )
            first = False
            body = body[:100] + flags.to_bytes(2, "big") + body[100:]
            out += (len(body) + 4).to_bytes(4, "big") + body

    out = group("commits") + group("manifests") + directories
    if separator:
        out += (0).to_bytes(4, "big")
    while True:
        size = reader.u32()
        if size == 0:
            return out + (0).to_bytes(4, "big")
        name = reader.read(size - 4)
        out += (len(name) + 4).to_bytes(4, "big") + name + group("files")


def test_the_bundle_reader_proves_the_revisions_the_drafts_name(
    tmp_path: Path,
) -> None:
    # Hashing what a bundle carries wasn't the closure the guide
    # claimed (#3500 cold review): the reviewer reframed a real
    # Sapling bundle with its file groups cut away, the reader
    # accepted it with no file revisions, Sapling unbundled it
    # cleanly and both nodes stood in draft() while reading the
    # draft's file aborted. The changed paths now index the check,
    # a merge's tree that no parent held has to stand here too,
    # and the framing strictness the same review probed rides in
    # beside them. The delta review then found the ordinary merge
    # falling between those readings, so a public parent's merge
    # and a merge-only bundle are fixtures of their own below. A
    # mode change is the shape the bytes can't place on their own,
    # so it comes back unresolved rather than refused as content
    # or waved through as a chmod.
    env = _sl_env(tmp_path)
    repo = tmp_path / "repo"
    _run_sl(env, "init", str(repo))
    (repo / "a").mkdir()
    (repo / "b").mkdir()
    (repo / "f.txt").write_text("f\n")
    (repo / "a/g.txt").write_text("g\n")
    (repo / "a/h.txt").write_text("h\n")
    (repo / "b/only.txt").write_text("only\n")
    _run_sl(env, "-R", str(repo), "add", ".", cwd=repo)
    _run_sl(env, "-R", str(repo), "commit", "-m", "base", cwd=repo)
    base = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")

    def commit(message: str) -> str:
        _run_sl(env, "-R", str(repo), "commit", "-m", message, cwd=repo)
        return _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")

    def bundle(
        name: str, rev: str, *more: str, kind: str = "none-v2",
        bases: tuple[str, ...] | None = None,
    ) -> Path:
        path = tmp_path / f"{name}.bundle"
        argv = ["-R", str(repo), "bundle", "-t", kind]
        for item in (rev, *more):
            argv += ["-r", item]
        for item in bases or (base,):
            argv += ["--base", item]
        _run_sl(env, *argv, str(path))
        return path

    def node() -> str:
        return _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")

    def tree_segments(
        trees: bytes,
    ) -> list[tuple[str, bytes, tuple[str, ...]]]:
        reader = eden._BundleReader(io.BytesIO(trees))
        segments: list[tuple[str, bytes, tuple[str, ...]]] = []
        while True:
            start = reader._stream.tell()  # type: ignore[attr-defined]
            path = reader.read(reader.u16()).decode()
            history = reader.u32()
            if not path and history == 0:
                reader.u32()
                segments.append(("", trees[start:], ()))
                return segments
            nodes = []
            for _ in range(history):
                nodes.append(reader.read(20).hex())
                reader.read(60)
                reader.read(reader.u16())
            for _ in range(reader.u32()):
                reader.read(40)
                reader.read(int.from_bytes(reader.read(8), "big"))
            end = reader._stream.tell()  # type: ignore[attr-defined]
            segments.append((path, trees[start:end], tuple(nodes)))

    def without_segment(
        bundle_parts: list[tuple[str, dict[str, str], bytes]], index: int,
    ) -> bytes:
        segments = tree_segments(bundle_parts[1][2])
        return _reframe([bundle_parts[0], (
            bundle_parts[1][0], bundle_parts[1][1],
            b"".join(
                raw for item, (_name, raw, _nodes) in enumerate(segments)
                if item != index
            ),
        )])

    (repo / "a/g.txt").write_text("g1\n")
    one = commit("one")
    plain = bundle("plain", one)
    # GZ is zlib, not a gzip file, so this bundle Sapling itself
    # wrote is the test that branch never had.
    assert eden.read_bundle_contents(bundle("gzip", one, kind="gzip-v2")) == (
        eden.read_bundle_contents(plain)
    )
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "b/only.txt").write_text("only2\n")
    commit("two")
    _run_sl(env, "-R", str(repo), "merge", "--noconflict", one, cwd=repo)
    merge = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    merged_path = bundle("merge", merge)
    merged = _bundle_parts(merged_path)
    assert eden.read_bundle_contents(merged_path).commits[merge].changed_paths == ()

    parts = _bundle_parts(plain)
    kind, params, changegroup = parts[0]
    body = eden._BundleReader(io.BytesIO(changegroup))
    eden._changegroup_revisions(body)
    eden._changegroup_revisions(body)
    cut = body._stream.tell()  # type: ignore[attr-defined]
    no_files = [(kind, params, changegroup[:cut] + (0).to_bytes(4, "big")), parts[1]]
    # Dropping the merge's own a tree: the merge names no files,
    # so only the comparison with its carried parents sees this.
    segments = tree_segments(merged[1][2])
    last_a = max(
        index for index, (name, _raw, _nodes) in enumerate(segments)
        if name == "a"
    )
    assert 0 < last_a < len(segments) - 1
    without_merge_tree = without_segment(merged, last_a)

    damaged: list[tuple[str, bytes, str]] = [
        ("no-files", _reframe(no_files), "a/g.txt"),
        ("no-merge-tree", without_merge_tree, "no parent held"),
        ("tree-pad", _reframe([parts[0], (parts[1][0], parts[1][1], parts[1][2] + b"GARBAGE!")]),
         "past its treegroup"),
        ("stream-param", _reframe(parts, stream_params="Foo;Compression=UN"),
         "stream params"),
        ("stream-duplicate",
         _reframe(parts, stream_params="Compression=UN;Compression=UN"),
         "stream params"),
        ("header-tail", _reframe(parts, header_tail=b"x"), "part header"),
        ("cache", _reframe([parts[0], (parts[1][0], {**parts[1][1], "cache": "True"}, parts[1][2])]),
         "treegroup"),
        ("extra-param", _reframe([parts[0], (parts[1][0], {**parts[1][1], "extra": "x"}, parts[1][2])]),
         "treegroup"),
        ("duplicate-param", _frame_bundle([
            (kind, [*params.items(), ("version", "02")], changegroup),
            (parts[1][0], list(parts[1][1].items()), parts[1][2]),
        ]), "repeats a parameter"),
    ]
    for name, raw, phrase in damaged:
        damaged_path = tmp_path / f"{name}.bundle"
        damaged_path.write_bytes(raw)
        with pytest.raises(eden.EdenError, match=phrase):
            eden.read_bundle_contents(damaged_path)

    # The ordinary merge the delta review dropped a root from: a
    # draft that merged a public side in names no files, and its
    # public parent has no manifest here to compare against, so
    # neither reading saw the root go. Sapling unbundled that
    # result into draft() and reading a file at the merge aborted.
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "a/g.txt").write_text("gP\n")
    public = commit("public side")
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "b/only.txt").write_text("onlyD\n")
    draft = commit("draft side")
    _run_sl(env, "-R", str(repo), "merge", "--noconflict", public, cwd=repo)
    public_merge = node()
    public_path = bundle(
        "public-merge", draft, public_merge, bases=(public,)
    )
    contents = eden.read_bundle_contents(public_path)
    assert set(contents.commits) == {draft, public_merge}
    assert contents.commits[public_merge].changed_paths == ()
    assert set(contents.commits[public_merge].parents) == {draft, public}
    public_parts = _bundle_parts(public_path)
    root = contents.commits[public_merge].manifest
    root_segment = next(
        index
        for index, (_name, _raw, nodes) in enumerate(
            tree_segments(public_parts[1][2])
        )
        if root in nodes
    )
    rootless = tmp_path / "public-merge-rootless.bundle"
    rootless.write_bytes(without_segment(public_parts, root_segment))
    with pytest.raises(eden.EdenError, match=root):
        eden.read_bundle_contents(rootless, defer_unresolved_files=True)

    # Blunter, and the archive that pays for no scratch: both
    # parents public, one tree in the honest bundle, and dropping
    # the treegroup entirely used to verify with no trees at all.
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "f.txt").write_text("fQ\n")
    other_public = commit("other public")
    _run_sl(env, "-R", str(repo), "goto", public, cwd=repo)
    _run_sl(
        env, "-R", str(repo), "merge", "--noconflict", other_public, cwd=repo
    )
    merge_only = node()
    only_path = bundle(
        "merge-only", merge_only, bases=(public, other_public)
    )
    contents = eden.read_bundle_contents(only_path)
    assert set(contents.commits) == {merge_only}
    assert contents.commits[merge_only].changed_paths == ()
    assert len(_bundle_parts(only_path)) == 2 and contents.tree_revisions >= 1
    treeless = tmp_path / "merge-only-treeless.bundle"
    treeless.write_bytes(_reframe(_bundle_parts(only_path)[:1]))
    with pytest.raises(
        eden.EdenError, match=contents.commits[merge_only].manifest
    ):
        eden.read_bundle_contents(treeless, defer_unresolved_files=True)
    # An empty commit on a public base is the shape the root rule
    # mustn't take with it, since it points at its parent's own
    # manifest and Sapling writes no tree for it.
    _run_sl(env, "-R", str(repo), "goto", public, cwd=repo)
    _run_sl(env, "-R", str(repo), "commit", "-m", "empty on public",
            "--config", "ui.allowemptycommit=true", cwd=repo)
    empty = node()
    assert set(eden.read_bundle_contents(
        bundle("empty-public", empty, bases=(public,))
    ).commits) == {empty}

    # Shapes Sapling writes that the reader mustn't refuse: a
    # deletion beside a surviving sibling and one that takes its
    # directory with it, a copy and rename, a file that becomes a
    # directory, and a mode change, whose file revision Sapling
    # doesn't write at all.
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    _run_sl(env, "-R", str(repo), "rm", "a/g.txt", "b/only.txt", cwd=repo)
    assert eden.read_bundle_contents(
        bundle("delete", commit("deletions"))
    ).file_revisions == 0
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    _run_sl(env, "-R", str(repo), "cp", "f.txt", "copied.txt", cwd=repo)
    _run_sl(env, "-R", str(repo), "rename", "a/h.txt", "a/h2.txt", cwd=repo)
    eden.read_bundle_contents(bundle("copy", commit("copy rename")))
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    _run_sl(env, "-R", str(repo), "rm", "f.txt", cwd=repo)
    (repo / "f.txt").mkdir()
    (repo / "f.txt/g.txt").write_text("g\n")
    _run_sl(env, "-R", str(repo), "add", "f.txt/g.txt", cwd=repo)
    eden.read_bundle_contents(bundle("file2dir", commit("file to dir")))
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "f.txt").chmod(0o755)
    mode = bundle("mode", commit("mode only"))
    with pytest.raises(eden.EdenError, match="no carried parent explains"):
        eden.read_bundle_contents(mode)
    unresolved = eden.read_bundle_contents(
        mode, defer_unresolved_files=True
    ).unresolved_files
    assert [(item.path, item.commit) for item in unresolved] == [
        ("f.txt", unresolved[0].commit)
    ]

    # What a patch can place, in patches Sapling itself exported
    # (#3500 delta review). A commit message that quotes a
    # three-line mode section for the new path used to place a
    # rename and a copy, because their real sections are a/old
    # b/new and never displace the quote the way a content section
    # for the same path would. A chmod beside a copy to a later
    # name is the honest shape a blunter rule would take with it,
    # since Sapling writes f.txt's own section first and the copy
    # naming it as the source after.
    quote = "diff --git a/{0} b/{0}\nold mode 100644\nnew mode 100755\n"

    def exported(rev: str) -> bytes:
        return _run_sl(
            env, "-R", str(repo), "export", "--git", rev, cwd=repo
        ).encode()

    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    _run_sl(env, "-R", str(repo), "rename", "a/h.txt", "a/h2.txt", cwd=repo)
    renamed = commit("rename h\n\n" + quote.format("a/h2.txt"))
    assert not eden.patch_changes_only_mode(exported(renamed), "a/h2.txt")
    assert not eden.diff_changes_only_mode(_run_sl(
        env, "-R", str(repo), "diff", "--git", "-r", base, "-r", renamed,
        "--", "path:a/h2.txt", cwd=repo,
    ))
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    _run_sl(env, "-R", str(repo), "cp", "f.txt", "copied.txt", cwd=repo)
    copied = commit("copy f\n\n" + quote.format("copied.txt"))
    assert not eden.patch_changes_only_mode(exported(copied), "copied.txt")
    assert not eden.diff_changes_only_mode(_run_sl(
        env, "-R", str(repo), "diff", "--git", "-r", base, "-r", copied,
        "--", "path:copied.txt", cwd=repo,
    ))
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "f.txt").chmod(0o755)
    _run_sl(env, "-R", str(repo), "cp", "f.txt", "zz.txt", cwd=repo)
    assert eden.patch_changes_only_mode(
        exported(commit("chmod and copy it on")), "f.txt"
    )
    # The limit those three lines keep: a forced copy of an
    # identical file beside a chmod writes a file revision the
    # honest bundle carries, and the patch and the scoped diff
    # still answer with a mode change and nothing else. The
    # evidence places the content and the mode, and this is the
    # fixture that says it doesn't place the node.
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "same.txt").write_text("f\n")
    _run_sl(env, "-R", str(repo), "add", "same.txt", cwd=repo)
    same = commit("an identical file")
    _run_sl(
        env, "-R", str(repo), "cp", "--force", "same.txt", "f.txt", cwd=repo
    )
    (repo / "f.txt").chmod(0o755)
    forced = commit("force the copy over it")
    assert eden.read_bundle_contents(
        bundle("forced-copy", forced, bases=(same,))
    ).file_revisions == 1
    assert eden.patch_changes_only_mode(exported(forced), "f.txt")
    assert eden.diff_changes_only_mode(_run_sl(
        env, "-R", str(repo), "diff", "--git", "-r", same, "-r", forced,
        "--", "path:f.txt", cwd=repo,
    ))


def test_the_bundle_reader_reads_a_flat_manifest_and_a_carried_delta(
    tmp_path: Path,
) -> None:
    # The two reader paths Sapling wouldn't write on this host
    # (#3500 cold review): a flat manifest, and a delta against a
    # revision the bundle carries, where a 4,000-line file changed
    # in one line still arrived whole whatever the configuration
    # said. The fixture spells the bundle out instead, with every
    # node hashed from its parents and text the way Sapling hashes
    # them, so the reader still has to earn each revision.
    null = b"\x00" * 20

    def mdiff(start: int, end: int, text: bytes) -> bytes:
        return b"".join(
            item.to_bytes(4, "big") for item in (start, end, len(text))
        ) + text

    def revision(
        p1: bytes, p2: bytes, text: bytes, *,
        delta_base: bytes = null, delta: bytes | None = None,
    ) -> tuple[bytes, bytes]:
        node = eden._revision_hash(p1, p2, text)
        body = node + p1 + p2 + delta_base + node
        body += mdiff(0, 0, text) if delta is None else delta
        return node, (len(body) + 4).to_bytes(4, "big") + body

    def group(*revisions: bytes) -> bytes:
        return b"".join(revisions) + (0).to_bytes(4, "big")

    f1, f1_raw = revision(null, null, b"one\n")
    # The carried delta: keep "one\n", append "two\n".
    f2, f2_raw = revision(
        f1, null, b"one\ntwo\n", delta_base=f1, delta=mdiff(4, 4, b"two\n")
    )
    g1, g1_raw = revision(null, null, b"g\n")
    m1, m1_raw = revision(null, null, (
        b"f.txt\x00" + f1.hex().encode() + b"\n"
        b"g.txt\x00" + g1.hex().encode() + b"x\n"
    ))
    m2, m2_raw = revision(m1, null, b"f.txt\x00" + f2.hex().encode() + b"\n")

    def commit(parent: bytes, manifest: bytes, paths: bytes, subject: bytes) -> tuple[bytes, bytes]:
        return revision(parent, null, (
            manifest.hex().encode()
            + b"\nTest <t@example.invalid>\n0 0\n" + paths + b"\n\n" + subject
        ))

    c1, c1_raw = commit(null, m1, b"f.txt\ng.txt", b"one")
    c2, c2_raw = commit(c1, m2, b"f.txt\ng.txt", b"two")

    def file_group(path: bytes, *revisions: bytes) -> bytes:
        return (len(path) + 4).to_bytes(4, "big") + path + group(*revisions)

    def make(*groups: bytes) -> bytes:
        payload = group(c1_raw, c2_raw) + group(m1_raw, m2_raw)
        payload += b"".join(groups) + (0).to_bytes(4, "big")
        return _frame_bundle([(
            "CHANGEGROUP", [("version", "02"), ("nbchanges", "2")], payload
        )])

    whole = tmp_path / "flat.bundle"
    whole.write_bytes(make(file_group(b"f.txt", f1_raw, f2_raw), file_group(b"g.txt", g1_raw)))
    contents = eden.read_bundle_contents(whole)
    assert set(contents.commits) == {c1.hex(), c2.hex()}
    assert (contents.file_revisions, contents.tree_revisions) == (3, 0)
    assert eden._apply_delta(b"hello world", mdiff(5, 5, b"X")) == b"helloX world"
    with pytest.raises(eden.EdenError, match="doesn't fit"):
        eden._apply_delta(b"short", mdiff(0, 99, b"x"))
    # A flat manifest's closure answers the same way a tree's does.
    hollow = tmp_path / "flat-hollow.bundle"
    hollow.write_bytes(make(file_group(b"f.txt", f1_raw, f2_raw)))
    with pytest.raises(eden.EdenError, match="g.txt"):
        eden.read_bundle_contents(hollow)

    # The same bundle at version 03, which is the one place a
    # manifest group stands with revisions in it: the retained
    # bundles all had theirs empty and their trees in a treegroup,
    # so a reader that took the flag bytes for commits and files
    # and forgot the manifests between them would read every one
    # of those and still be wrong. The carried delta rides along,
    # since the version moves the header and nothing behind it.
    kind, params, changegroup = _bundle_parts(whole)[0]

    def flat_03(name: str, payload: bytes) -> Path:
        path = tmp_path / f"{name}.bundle"
        path.write_bytes(_reframe([(kind, {**params, "version": "03"}, payload)]))
        return path

    assert eden.read_bundle_contents(
        flat_03("flat-03", _changegroup_03(changegroup))
    ) == contents
    hollow_parts = _bundle_parts(hollow)[0]
    with pytest.raises(eden.EdenError, match="g.txt"):
        eden.read_bundle_contents(
            flat_03("flat-03-hollow", _changegroup_03(hollow_parts[2]))
        )
    # An ellipsis manifest, whose hash by definition doesn't match
    # its data, refuses on its flags rather than as damage.
    with pytest.raises(eden.EdenError, match="storage flags 16384"):
        eden.read_bundle_contents(flat_03(
            "flat-03-ellipsis",
            _changegroup_03(changegroup, flagged=("manifests", 16384)),
        ))


def test_the_bundle_reader_reads_changegroup_03_in_the_retained_shapes(
    tmp_path: Path,
) -> None:
    # The first live proof's gap (#3500), in the shapes that found
    # it. Every retained bundle beside the suitable slot was
    # changegroup 03 under bzip2 with a treegroup: one to three
    # commits down to a public base, an empty manifest group and
    # the empty chunk after it, one to 67 file groups holding up
    # to three revisions each, five to 95 trees, no storage flags
    # and no merge. This fixture keeps those joints at a size a
    # gate can afford -- a three-commit chain that revises one
    # file in every commit, an amended draft's extras, a deletion,
    # a nested binary, and a single-file draft beside a mode-only
    # one -- and it doesn't copy a retained bundle in, since those
    # carry another repository's work. Sapling writes each bundle,
    # _changegroup_03 moves only the version's framing, and then
    # Sapling unbundles the result and reads a file out of it,
    # which is the reading this reader doesn't get to agree with
    # itself about.
    env = _sl_env(tmp_path)
    repo = tmp_path / "repo"
    _run_sl(env, "init", str(repo))
    (repo / "a/deep").mkdir(parents=True)
    (repo / "b").mkdir()
    (repo / "f.txt").write_text("f\n")
    (repo / "a/g.txt").write_text("g\n")
    (repo / "a/deep/y.bin").write_bytes(b"\x00\xff" * 40)
    (repo / "b/only.txt").write_text("only\n")
    for index in range(8):
        (repo / "a" / f"pkg{index}.txt").write_text(f"pkg{index}\n")
    _run_sl(env, "-R", str(repo), "add", ".", cwd=repo)
    _run_sl(env, "-R", str(repo), "commit", "-m", "base", cwd=repo)
    base = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")

    def commit(message: str) -> str:
        _run_sl(env, "-R", str(repo), "commit", "-m", message, cwd=repo)
        return _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")

    def bundle(name: str, rev: str) -> Path:
        # No -t: the default compression is part of the shape, and
        # the retained bundles all carried it.
        path = tmp_path / f"{name}.bundle"
        _run_sl(env, "-R", str(repo), "bundle", "-r", rev, "--base", base, str(path))
        assert b"Compression=BZ" in path.read_bytes()[:30]
        return path

    (repo / "a/g.txt").write_text("first g content\n")
    (repo / "a/new.txt").write_text("new\n")
    _run_sl(env, "-R", str(repo), "add", "a/new.txt", cwd=repo)
    commit("one")
    _run_sl(env, "-R", str(repo), "amend", "-m", "one amended", cwd=repo)
    one = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    (repo / "a/g.txt").write_text("second g content\n")
    (repo / "c/d").mkdir(parents=True)
    (repo / "c/d/e.txt").write_text("e\n")
    _run_sl(env, "-R", str(repo), "add", "c/d/e.txt", cwd=repo)
    _run_sl(env, "-R", str(repo), "rm", "b/only.txt", cwd=repo)
    two = commit("two")
    (repo / "a/g.txt").write_text("third g content\n")
    (repo / "a/deep/y.bin").write_bytes(b"\xff\x00" * 60)
    for index in range(8):
        (repo / "a" / f"pkg{index}.txt").write_text(f"pkg{index} revised\n")
    three = commit("three")
    chain = bundle("chain", three)
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "f.txt").write_text("f revised\n")
    single_node = commit("single file")
    single = bundle("single", single_node)
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "f.txt").chmod(0o755)
    mode = bundle("mode", commit("mode only"))
    # No retained bundle held a merge, and a live slot still can,
    # so the merge root rule gets read at this version too rather
    # than inferred from the other one.
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "a/g.txt").write_text("merge side a\n")
    side = commit("merge side a")
    _run_sl(env, "-R", str(repo), "goto", base, cwd=repo)
    (repo / "b/only.txt").write_text("merge side b\n")
    other = commit("merge side b")
    _run_sl(env, "-R", str(repo), "merge", "--noconflict", side, cwd=repo)
    merge_node = _run_sl(env, "-R", str(repo), "log", "-r", ".", "-T", "{node}")
    merged = tmp_path / "merged.bundle"
    _run_sl(env, "-R", str(repo), "bundle", "-r", merge_node,
            "--base", side, "--base", other, str(merged))

    def as_03(
        source: Path, name: str, payload: bytes | None = None, *,
        params: dict[str, str] | None = None, tail: bool = True,
        stream_params: str = "Compression=BZ",
    ) -> Path:
        parts = _bundle_parts(source)
        kind, part_params, changegroup = parts[0]
        assert part_params["version"] == "02"
        path = tmp_path / f"{name}.bundle"
        path.write_bytes(_reframe(
            [(
                kind, params or {**part_params, "version": "03"},
                _changegroup_03(changegroup) if payload is None else payload,
            ), *(parts[1:] if tail else ())],
            stream_params=stream_params,
        ))
        return path

    # The joints, named rather than assumed: a treegroup with the
    # exact parameters Sapling wrote, an empty manifest group, the
    # empty chunk, and then the files.
    chain_03 = as_03(chain, "chain-03")
    parts = _bundle_parts(chain_03)
    assert [(kind, params) for kind, params, _pay in parts] == [
        ("CHANGEGROUP", {"version": "03", "nbchanges": "3"}),
        ("B2X:TREEGROUP2", {"version": "1", "cache": "False", "category": "manifests"}),
    ]
    body = eden._BundleReader(io.BytesIO(parts[0][2]))
    assert len(eden._changegroup_revisions(body, "03")) == 3
    assert eden._changegroup_revisions(body, "03") == []
    assert body.u32() == 0
    contents = eden.read_bundle_contents(chain_03)
    assert contents == eden.read_bundle_contents(chain)
    assert set(contents.commits) == {one, two, three}
    assert contents.commits[three].parents == (two,)
    assert "mutpred" in contents.commits[one].extras
    assert contents.file_revisions >= 14 and contents.tree_revisions > 3
    listed = _run_sl(env, "debugbundle", "--part-type", "changegroup", str(chain_03))
    assert set(contents.commits) == {
        line.strip() for line in listed.splitlines()
        if eden._NODE_RE.fullmatch(line.strip())
    }
    assert eden.read_bundle_contents(as_03(single, "single-03")) == (
        eden.read_bundle_contents(single)
    )
    # Closure doesn't soften with the version: a mode change still
    # comes back unresolved, because Sapling writes no file
    # revision for it in either framing.
    unresolved = eden.read_bundle_contents(
        as_03(mode, "mode-03"), defer_unresolved_files=True
    ).unresolved_files
    assert [item.path for item in unresolved] == ["f.txt"]
    merged_03 = eden.read_bundle_contents(as_03(merged, "merged-03"))
    assert merged_03 == eden.read_bundle_contents(merged)
    assert set(merged_03.commits) == {merge_node}
    assert len(merged_03.commits[merge_node].parents) == 2
    with pytest.raises(
        eden.EdenError, match=merged_03.commits[merge_node].manifest
    ):
        eden.read_bundle_contents(
            as_03(merged, "merged-03-treeless", tail=False),
            defer_unresolved_files=True,
        )

    # Sapling's own reading of the reframed bundle. Its listing
    # stops at the manifest for version 03 and never names a file,
    # so the unbundle and the file read beside it are what prove
    # the file groups stand where this fixture put them.
    scratch = tmp_path / "scratch"
    _run_sl(env, "init", str(scratch))
    seed = tmp_path / "seed.bundle"
    _run_sl(env, "-R", str(repo), "bundle", "-r", base, "--base", "null", str(seed))
    _run_sl(env, "-R", str(scratch), "unbundle", str(seed))
    _run_sl(env, "-R", str(scratch), "unbundle", str(chain_03))
    assert _run_sl(
        env, "-R", str(scratch), "log", "-r", three, "-T", "{desc}"
    ) == "three"
    assert _run_sl(
        env, "cat", "-r", three, "a/g.txt", cwd=scratch
    ) == "third g content"
    assert "b/only.txt" not in _run_sl(
        env, "-R", str(scratch), "files", "-r", three
    )

    # Damage and the shapes this reader hasn't met, each refusing
    # by name. An unknown version is what kept the live slot safe,
    # so 04 and a bare 3 refuse exactly as 03 used to, and the
    # treemanifest parameter doesn't sneak directory manifests in
    # behind a version this reader now takes.
    kind, params, changegroup = _bundle_parts(chain)[0]
    whole = _changegroup_03(changegroup)
    body = eden._BundleReader(io.BytesIO(whole))
    eden._changegroup_revisions(body, "03")
    eden._changegroup_revisions(body, "03")
    assert body.u32() == 0
    cut = body._stream.tell()  # type: ignore[attr-defined]
    plain = as_03(chain, "chain-03-plain", stream_params="").read_bytes()
    at = plain.find(b"third g content")
    assert at > 0
    flipped = tmp_path / "chain-03-flipped.bundle"
    flipped.write_bytes(plain[:at] + bytes([plain[at] ^ 1]) + plain[at + 1:])
    damaged: list[tuple[Path, str]] = [
        (as_03(chain, "v04", params={**params, "version": "04"}), "isn't understood"),
        (as_03(chain, "v01", params={**params, "version": "01"}), "isn't understood"),
        (as_03(chain, "v3", params={**params, "version": "3"}), "isn't understood"),
        (as_03(chain, "treemanifest-param", params={
            **params, "version": "03", "treemanifest": "1",
        }), "isn't understood"),
        (as_03(chain, "nbchanges", params={
            **params, "version": "03", "nbchanges": "2",
        }), "commits its header names"),
        (as_03(chain, "censored", _changegroup_03(
            changegroup, flagged=("commits", 32768)
        )), "storage flags 32768"),
        # A large file's pointer hashes perfectly well, and that's
        # the point: the bundle carries the pointer and not the
        # file, so the flags refuse it rather than the hash.
        (as_03(chain, "extstored", _changegroup_03(
            changegroup, flagged=("files", 8192)
        )), "storage flags 8192"),
        (as_03(chain, "directories", _changegroup_03(
            changegroup, directories=(5).to_bytes(4, "big") + b"a"
            + (0).to_bytes(4, "big")
        )), "directory manifests inside"),
        (as_03(chain, "no-separator", _changegroup_03(
            changegroup, separator=False
        )), "directory manifests inside"),
        (as_03(chain, "doubled-separator", _changegroup_03(
            changegroup, directories=(0).to_bytes(4, "big")
        )), "past its changegroup files"),
        (as_03(chain, "no-files-03", whole[:cut] + (0).to_bytes(4, "big")),
         "a/g.txt|a/new.txt|c/d/e.txt|f.txt|pkg"),
        (as_03(chain, "padded-03", whole + b"GARBAGE!"),
         "past its changegroup files"),
        (as_03(chain, "treeless-03", tail=False), "manifest"),
        (as_03(chain, "short-header", (105).to_bytes(4, "big") + b"\x00" * 101),
         "shorter than its header"),
        (flipped, "doesn't hash to its node"),
    ]
    for path, phrase in damaged:
        with pytest.raises(eden.EdenError, match=phrase):
            eden.read_bundle_contents(path, defer_unresolved_files=True)
    truncated = tmp_path / "chain-03-truncated.bundle"
    raw = chain_03.read_bytes()
    truncated.write_bytes(raw[:len(raw) // 2])
    with pytest.raises(eden.EdenError):
        eden.read_bundle_contents(truncated)


def test_a_changegroup_03_archive_still_imports_its_clean_draft(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The reader isn't the whole seam (#3500): a version 03 bundle
    # also has to stand in an archive, pass the receipt's node set
    # and parents, leave the extras reading where it was, and let
    # the clean draft beside it import exactly. That draft is the
    # shape the live import proof needs, too -- one parent, no
    # extras beyond a branch, and no diff-trailer line -- since an
    # amended draft reads bundle-only whether or not its patch
    # carries a trailer.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("clean draft\n")
    draft = fixture.commit("clean draft")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified"
    bundle = proof.archive_dir / "drafts.bundle"
    parts = _bundle_parts(bundle)
    kind, params, changegroup = parts[0]
    reframed = _reframe(
        [(kind, {**params, "version": "03"}, _changegroup_03(changegroup)),
         *parts[1:]],
        stream_params="Compression=BZ",
    )
    bundle.write_bytes(reframed)
    _obj(receipt, "bundle")["sha256"] = hashlib.sha256(reframed).hexdigest()
    _obj(receipt, "bundle")["bytes"] = len(reframed)

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] is None
    assert verification["bundle"] == "verified"
    assert verification["patches"] == [
        {"node": draft, "result": "import-verified"}
    ]
    assert verification["proof_level"] == "full"


def test_a_files_read_that_didnt_answer_isnt_an_absence() -> None:
    # Sapling's code beside its stderr, in the shapes real calls
    # gave (#3500 cold review): absent alone is 1, absent beside a
    # record is 0, a bad revision is also 1 with another revision
    # in its note, and a removed file can leave a directory of its
    # name holding records instead of a note at all.
    node = "a" * 40
    f = eden.VersionedFile(size=2, flag=" ", path="f.txt")
    note = f"nope.txt: no such file in rev {node[:12]}\n"
    assert eden.files_answer_refusal(1, note, ["nope.txt"], [], node) is None
    assert eden.files_answer_refusal(0, note, ["f.txt", "nope.txt"], [f], node) is None
    child = eden.VersionedFile(size=2, flag=" ", path="f.txt/g.txt")
    assert eden.files_answer_refusal(0, "", ["f.txt"], [child], node) is None
    # Sapling's own warning where a requested name looks like a
    # glob, in the wording a real call gave for brackets, a star
    # and a question mark alike (#3500 delta review). It prints
    # one a path whether the path is there or not, and the code
    # doesn't move, so a bracketed filename shouldn't fail a
    # working copy that touched it.
    def glob_warning(item: str) -> str:
        return (
            f"warning: possible glob in non-glob pattern 'path:{item}', "
            f"did you mean 'glob:path:{item}'?\n"
        )

    bracketed = eden.VersionedFile(size=2, flag=" ", path="a[1].txt")
    starred = eden.VersionedFile(size=2, flag=" ", path="star*.txt")
    assert eden.files_answer_refusal(
        0, glob_warning("a[1].txt") + glob_warning("star*.txt"),
        ["a[1].txt", "star*.txt", "f.txt"], [bracketed, starred, f], node,
    ) is None
    assert eden.files_answer_refusal(
        1,
        glob_warning("no[1].txt")
        + f"no[1].txt: no such file in rev {node[:12]}\n",
        ["no[1].txt"], [], node,
    ) is None
    assert eden.files_answer_refusal(
        0,
        glob_warning("a[1].txt") + glob_warning("no[1].txt")
        + f"no[1].txt: no such file in rev {node[:12]}\n",
        ["a[1].txt", "no[1].txt"], [bracketed], node,
    ) is None
    # Exactly that warning, though: another path's, a repeat, a
    # changed wording, and the warning standing in for an answer
    # or beside an abort all refuse the way silence does.
    for rc, stderr, found in (
        (0, glob_warning("other[1].txt"), [bracketed]),
        (0, glob_warning("a[1].txt") * 2, [bracketed]),
        (0, glob_warning("a[1].txt").replace("did you mean", "try"), [bracketed]),
        (0, glob_warning("a[1].txt"), []),
        (255, glob_warning("a[1].txt") + "abort: tree fetch failed\n", []),
    ):
        assert eden.files_answer_refusal(
            rc, stderr, ["a[1].txt"], found, node
        ) is not None, (rc, stderr)
    for rc, stderr, found in (
        (255, "abort: tree fetch failed\n", []),
        (1, f"nope.txt: no such file in rev {'0' * 12}\n", []),
        (0, "", []),
        (1, "", []),
        (0, note + "warning: something else\n", [f]),
        (0, "", [eden.VersionedFile(size=1, flag=" ", path="other.txt")]),
    ):
        assert eden.files_answer_refusal(
            rc, stderr, ["f.txt", "nope.txt"] if found else ["nope.txt"],
            found, node,
        ) is not None, (rc, stderr)


def test_a_quoted_patch_section_doesnt_place_a_file() -> None:
    # The parser's edges around the real exports above (#3500
    # delta review). Sapling writes the message first and one
    # section a destination after it, so a quote above the real
    # section is settled by position, and only a later section
    # whose destination is the path can be the real one a quote
    # failed to displace.
    mode = "diff --git a/{0} b/{0}\nold mode 100644\nnew mode 100755\n"
    # A quoted rename above an honest chmod, and a quoted chmod
    # above real content for the same path.
    assert eden.patch_changes_only_mode((
        "x\n\ndiff --git a/other.txt b/f.txt\nrename from other.txt\n"
        "rename to f.txt\n\n" + mode.format("f.txt")
    ).encode(), "f.txt")
    assert not eden.patch_changes_only_mode((
        "x\n\n" + mode.format("f.txt")
        + "\ndiff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n"
        "@@ -1,1 +1,1 @@\n-one\n+two\n"
    ).encode(), "f.txt")
    # Names with spaces, where the destination ending the header
    # is what keeps this readable: a rename into one refuses the
    # quote, while a copy out of one leaves its own section
    # standing. A destination that merely starts with the path
    # isn't the path either.
    assert not eden.patch_changes_only_mode((
        "x\n\n" + mode.format("my file.txt")
        + "\ndiff --git a/old.txt b/my file.txt\nrename from old.txt\n"
        "rename to my file.txt\n"
    ).encode(), "my file.txt")
    assert eden.patch_changes_only_mode((
        mode.format("my file.txt")
        + "diff --git a/my file.txt b/zz.txt\ncopy from my file.txt\n"
        "copy to zz.txt\n"
    ).encode(), "my file.txt")
    assert eden.patch_changes_only_mode((
        mode.format("f.txt")
        + "diff --git a/x.txt b/f.txt.bak\ncopy from x.txt\n"
        "copy to f.txt.bak\n"
    ).encode(), "f.txt")


def test_a_mode_only_draft_verifies_on_evidence_outside_the_bundle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Sapling writes no file revision where only the executable
    # bit moved, so a mode change against a public base and a
    # bundle whose file group went missing leave the same bytes
    # (#3500). The archive's own patch places the draft first,
    # which keeps a gone checkout answering the same way, and a
    # scoped diff in the source places what a patch can't.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").chmod(0o755)
    fixture.commit("make it executable")
    fixture.sl("amend", "-m", "make it executable, amended")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified-downgraded"
    mode_only = _rows(_obj(receipt, "verification"), "bundle_mode_only_files")
    assert [(row["path"], row["evidence"]) for row in mode_only] == [
        ("a.txt", "patch")
    ]

    # A patch that can't place it -- its recorded sha256 updated
    # to match, so the re-hash passes -- leaves the source to
    # answer, exactly as an intermediate ancestor with no patch
    # of its own would.
    draft_row = _rows(receipt, "drafts")[0]
    patch = proof.archive_dir / _text(draft_row, "patch")
    kept = patch.read_bytes()
    patch.write_bytes(b"nothing Sapling exported\n")
    draft_row["patch_sha256"] = hashlib.sha256(patch.read_bytes()).hexdigest()
    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] is None
    assert str(_rows(verification, "bundle_mode_only_files")[0]["evidence"]).startswith(
        "source diff against"
    )
    # Neither answer standing is a failed proof, not a chmod
    # somebody assumed.
    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=tmp_path / "gone", full=True,
    )
    assert verification["failed_check"] == "bundle-contents"
    assert "only its mode changed" in str(verification["detail"])

    patch.write_bytes(kept)
    draft_row["patch_sha256"] = hashlib.sha256(kept).hexdigest()
    shutil.rmtree(fixture.mount)
    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] is None
    assert verification["bundle"] == "verified"


def test_a_removal_only_copy_doesnt_verify_on_a_failed_files_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # Absence is the removal's expected answer, which is why the
    # dropped return code mattered here and nowhere else (#3500
    # cold review): modified and added files failed closed on the
    # same abort, while every removal in the copy read as absent
    # and the patch recorded verified.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    fixture.sl("rm", "a.txt")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert _obj(receipt, "verification")["working_copy_patch"] == "verified"

    for rc, stderr in (
        (255, "abort: tree fetch failed\n"),
        (1, f"a.txt: no such file in rev {'0' * 12}\n"),
        (0, ""),
    ):
        def unanswered(
            argv: Sequence[str], rc: int = rc, stderr: str = stderr
        ) -> tuple[int, str, str]:
            if "files" in argv:
                return (rc, "", stderr)
            return fixture.runner(argv)

        verification = wrkslots_cli._verify_eden_archive(
            proof.archive_dir, receipt, runner=unanswered,
            source=fixture.mount, full=True,
        )
        assert verification["failed_check"] == "working-copy-patch", (rc, stderr)


def test_a_diff_trailer_downgrades_on_the_guards_own_wording(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The guard fires before Sapling judges the patch, so a
    # trailer patch with a damaged hunk earns this same refusal
    # (#3500 cold review) and the bundle, whose closure the proof
    # read, is what carries the draft. The runner is stubbed with
    # the guard's wording because the guard is site configuration
    # a gate host may not share; Sapling's damaged wording beside
    # it has to keep failing.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    draft = fixture.commit("own draft")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    assert receipt["result"] == "verified"

    def guarding(stderr: str) -> Callable[[Sequence[str]], tuple[int, str, str]]:
        def run(argv: Sequence[str]) -> tuple[int, str, str]:
            if "import" in argv and "--exact" in argv:
                return (255, "", stderr)
            return fixture.runner(argv)
        return run

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt,
        runner=guarding(
            "abort: agent callers can't create a commit carrying a "
            "Differential Revision line\n"
        ),
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] is None
    assert verification["patches"] == [{
        "node": draft, "result": "bundle-only",
        "reason": (
            "Sapling won't import a patch carrying a diff "
            "trailer; covered by the bundle proof"
        ),
    }]
    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt,
        runner=guarding("abort: patch is damaged or loses information\n"),
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == f"patch-import:{draft}"


def test_a_bundle_without_its_file_groups_doesnt_verify_as_a_mode_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, pinned_process_evidence: None
) -> None:
    # The reviewer's archive at the verification seam (#3500): one
    # draft, so no carried parent can place its file and the reader
    # hands the path over exactly as it hands a chmod over. The
    # patch and the source both show content, so the evidence that
    # places a mode change mustn't wave this through, and the
    # receipt's sha256 is updated to match so the re-hash passes.
    fixture = _Fixture(tmp_path)
    _install_runner(monkeypatch, fixture.runner)
    fixture.make_base_public()
    (fixture.mount / "a.txt").write_text("draft\n")
    fixture.commit("own draft")
    proof = _salvage_direct(fixture)
    receipt = wrkslots_cli._load_eden_receipt(proof.archive_dir)
    bundle = proof.archive_dir / "drafts.bundle"
    parts = _bundle_parts(bundle)
    kind, params, changegroup = parts[0]
    body = eden._BundleReader(io.BytesIO(changegroup))
    eden._changegroup_revisions(body)
    eden._changegroup_revisions(body)
    cut = body._stream.tell()  # type: ignore[attr-defined]
    hollow = _reframe([
        (kind, params, changegroup[:cut] + (0).to_bytes(4, "big")), *parts[1:]
    ])
    bundle.write_bytes(hollow)
    _obj(receipt, "bundle")["sha256"] = hashlib.sha256(hollow).hexdigest()
    _obj(receipt, "bundle")["bytes"] = len(hollow)

    verification = wrkslots_cli._verify_eden_archive(
        proof.archive_dir, receipt, runner=fixture.runner,
        source=fixture.mount, full=True,
    )
    assert verification["failed_check"] == "bundle-contents"
    assert "a.txt" in str(verification["detail"])
