"""Differential: wrkslotsd shell-command against Python.

#562 rust-primary-wrkslots soak slice: the Python `shell-command`
printed line (text form) and its {command, argv, slot_path, isolation}
JSON envelope, plus the box form and the refusal cases, at parity,
so the soak launcher can run the command in Rust. The printed line
names the Python `run`/`box` entry in both editions: `run` and `box`
are not ported yet, so the boxed step stays Python until they are.

Both editions probe the systemd user D-Bus on the test host; when it
is unavailable both refuse with the same text, and the comparison
follows the Python edition either way.
"""

from __future__ import annotations

import copy
import json
import os
import shlex
import subprocess
from pathlib import Path
from typing import cast

import pytest

from wrkslots.tests.test_doctor_state_rust import _fixture, _root

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]


def _upstream(tmp_path: Path) -> None:
    # The fixture records name ../upstream-repo as their source
    # repository; the Python loader resolves it, so give it a real one.
    upstream = tmp_path / "upstream-repo"
    upstream.mkdir(exist_ok=True)
    subprocess.run(["git", "init", "-q", str(upstream)], check=True, timeout=60)
    subprocess.run(
        ["git", "-C", str(upstream), "commit", "-q", "--allow-empty", "-m", "seed"],
        check=True, timeout=60,
        env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"},
    )


def _python(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root), "shell-command", *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=300, env=env,
    )


def _rust(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), "shell-command", "--root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=300,
    )


def _both(root: Path, *args: str) -> tuple[subprocess.CompletedProcess[str], subprocess.CompletedProcess[str]]:
    python_result = _python(root, *args)
    rust_result = _rust(root, *args)
    if python_result.returncode != 0:
        # A refusal (most likely the host has no user D-Bus): the Rust
        # edition must refuse too, with the same core text. The exact
        # refusal framing is the wrkslotsd-wide convention and differs.
        assert rust_result.returncode != 0, rust_result.stdout
        core = python_result.stderr.splitlines()[0].removeprefix("REFUSED: ") if python_result.stderr else ""
        if core:
            assert core.split(" (")[0] in rust_result.stderr, rust_result.stderr
    return python_result, rust_result


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_shell_command_json_and_text_match_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    python_result, rust_result = _both(root, "slot-a", "--format", "json")
    if python_result.returncode != 0:
        return
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert rust_document == python_document
    assert str(python_document["command"]).endswith(" -i")
    # Nothing new was asked, so no new word stands in the line: the
    # words are exactly the ones this call always printed (#3328).
    # argv drops only the shell's leading exec, and the line is those
    # words quoted, which is what keeps the two forms one command.
    argv = cast(list[str], python_document["argv"])
    assert python_document["command"] == "exec " + shlex.join(argv)
    assert argv[1:] == [
        "-I", argv[2], "--project-root", str(root), "run", "slot-a",
        "--slot-type", "agent", "--cwd", str(python_document["cwd"]),
        "--", argv[-2], "-i",
    ]
    assert Path(argv[0]).is_absolute() and argv[2].endswith("/wrkslots/__main__.py")
    python_text, rust_text = _both(root, "slot-a")
    assert rust_text.returncode == 0, rust_text.stderr
    assert rust_text.stdout == python_text.stdout


def test_shell_command_with_command_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    args = ("slot-a", "--isolation", "root", "--format", "json", "--", "/bin/echo", "a b")
    python_result, rust_result = _both(root, *args)
    if python_result.returncode != 0:
        return
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert rust_document == python_document
    assert python_document["isolation"] == "root"
    assert str(python_document["command"]).endswith("--isolation root -- /bin/echo 'a b'")


def test_shell_command_argv_carries_require_in_place_and_read_write(tmp_path: Path) -> None:
    # #3328 headless-slot-box: a caller that spawns the process itself
    # takes argv, so it neither parses a shell line nor rebuilds run's
    # words and loses the real interpreter. The command stays last,
    # behind the one separator, words with spaces and empty ones
    # included, so the caller can append its launch arguments after it.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    handoffs = tmp_path / "hand offs"
    other = tmp_path / "other"
    args = (
        "slot-a", "--isolation", "userns", "--require-in-place",
        "--read-write", str(handoffs), "--read-write", str(other),
        "--format", "json", "--", "/bin/echo", "a b", "", "--flag",
    )
    python_result, rust_result = _both(root, *args)
    if python_result.returncode != 0:
        assert "D-Bus" in python_result.stderr, python_result.stderr
        pytest.skip("this host has no user D-Bus, so no shell line can print")
    assert rust_result.returncode == 0, rust_result.stderr
    document = cast(dict[str, object], json.loads(python_result.stdout))
    assert json.loads(rust_result.stdout) == document
    argv = cast(list[str], document["argv"])
    assert document["command"] == "exec " + shlex.join(argv)
    assert argv[1:] == [
        "-I", argv[2], "--project-root", str(root), "run", "slot-a",
        "--slot-type", "agent", "--cwd", str(document["cwd"]),
        "--isolation", "userns", "--require-in-place",
        "--read-write", str(handoffs), "--read-write", str(other),
        "--", "/bin/echo", "a b", "", "--flag",
    ]
    # A coordinator box takes --read-write, since box does, and refuses
    # --require-in-place by name in both editions.
    python_result, rust_result = _both(
        root, "--box", "--read-write", str(other), "--format", "json", "--", "/bin/echo", "x"
    )
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    document = cast(dict[str, object], json.loads(python_result.stdout))
    assert json.loads(rust_result.stdout) == document
    assert cast(list[str], document["argv"])[-5:] == [
        "--read-write", str(other), "--", "/bin/echo", "x",
    ]
    for result in _both(root, "--box", "--require-in-place", "--format", "json"):
        assert result.returncode != 0
        assert "shell-command --require-in-place applies to a slot's box, not --box" in result.stderr


def test_shell_command_box_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    args = ("--box", "--name", "lead", "--writable", "worktrees", "--format", "json", "--", "/bin/echo", "x")
    python_result, rust_result = _both(root, *args)
    if python_result.returncode != 0:
        return
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert rust_document == python_document
    assert python_document["box"] == "lead"
    # The box shape carries no cwd, as both editions' help now says.
    assert "cwd" not in python_document
    assert python_document["slot_path"] == str(root)
    assert f" box --name lead --cwd {root} --writable worktrees -- /bin/echo x" in str(python_document["command"])


def test_shell_command_missing_repository_refuses_in_both(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root, "slot-a", "--format", "json")
    rust_result = _rust(root, "slot-a", "--format", "json")
    assert python_result.returncode != 0
    assert rust_result.returncode != 0
    core = python_result.stderr.splitlines()[0].removeprefix("REFUSED: ")
    assert core in rust_result.stderr, rust_result.stderr


def _eden_beside(root: Path, tmp_path: Path) -> tuple[Path, Path]:
    """Add an Eden slot with a host backing, as create records one (#3195).

    The backing sits outside the project and is no direct sibling of
    it, which is exactly the shape the Git stored-repository rule
    refuses. The mount and backing are ordinary directories: nothing
    in `shell-command` calls Eden.
    """
    mount_root = tmp_path / "eden-mounts"
    mount = mount_root / "agent" / "eden-a"
    mount.mkdir(parents=True)
    backing = tmp_path / "host-backing" / "eden-backing"
    backing.mkdir(parents=True)
    (root / "worktrees" / "eden-a" / ".eden-state").mkdir(parents=True)
    config = root / ".wrkslots.yml"
    config.write_text(config.read_text() + f"eden_mount_root: {mount_root}\n")
    active_path = root / "worktrees" / "ACTIVE.node-a.json"
    active = cast(dict[str, object], json.loads(active_path.read_text()))
    slots = cast(list[dict[str, object]], active["slots"])
    record = copy.deepcopy(slots[0])
    record["slot"] = "eden-a"
    record["agent"] = "agent-eden"
    record["checkouts"] = [
        {
            "name": "main",
            "path": str(mount),
            "repository": str(backing),
            "branch": "eden",
            "start_point": "a" * 40,
            "remote": "eden",
            "remote_url_sha256": "b" * 64,
            "landed_ref": "refs/remotes/eden/main",
            "head": "a" * 40,
            "containing_remote_refs": [],
            "vcs": "eden",
        }
    ]
    slots.append(record)
    active_path.write_text(json.dumps(active))
    return mount, backing


def test_shell_command_eden_backing_does_not_poison_a_git_slot(tmp_path: Path) -> None:
    # #3195 agentctl-eden-slot-launch: Python's loader never judges an
    # Eden backing by the Git sibling rule. Rust's loader and its
    # shell-command walk both did, so one Eden slot in the registry
    # refused every other slot's launch.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    _eden_beside(root, tmp_path)
    for slot in ("slot-a", "eden-a"):
        python_result, rust_result = _both(root, slot, "--format", "json")
        assert "direct sibling" not in rust_result.stderr, (slot, rust_result.stderr)
        if python_result.returncode != 0:
            continue
        assert rust_result.returncode == 0, (slot, rust_result.stderr)
        assert json.loads(rust_result.stdout) == json.loads(python_result.stdout)


def test_shell_command_eden_alias_matches_python(tmp_path: Path) -> None:
    # #3195 agentctl-eden-slot-launch: the alias payload and the
    # run --cwd line, compared whole. The refusal cases live in their
    # own test below because they run before the D-Bus probe in both
    # editions; only a printed line needs the user manager, so only
    # this half can skip, and it says so rather than returning quietly.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    mount, _backing = _eden_beside(root, tmp_path)
    alias = tmp_path / "checkout"
    alias.mkdir()
    args = ("eden-a", "--format", "json", "--checkout-alias", str(alias), "--", "/bin/echo", "x")
    python_result, rust_result = _both(root, *args)
    if python_result.returncode != 0:
        assert "D-Bus" in python_result.stderr, python_result.stderr
        pytest.skip("this host has no user D-Bus, so no shell line can print")
    assert rust_result.returncode == 0, rust_result.stderr
    document = cast(dict[str, object], json.loads(python_result.stdout))
    assert json.loads(rust_result.stdout) == document
    assert {key: document[key] for key in document if key not in ("command", "argv")} == {
        "slot_path": str(root / "worktrees" / "eden-a"),
        "isolation": "userns",
        "cwd": str(alias),
        "checkout": {"kind": "eden", "path": str(mount)},
        "checkout_alias": str(alias),
    }
    assert (
        f" run eden-a --slot-type agent --cwd {alias} --checkout-alias {alias} -- /bin/echo x"
        in str(document["command"])
    )
    eden_argv = cast(list[str], document["argv"])
    assert document["command"] == "exec " + shlex.join(eden_argv)
    assert eden_argv[eden_argv.index("run"):] == [
        "run", "eden-a", "--slot-type", "agent", "--cwd", str(alias),
        "--checkout-alias", str(alias), "--", "/bin/echo", "x",
    ]
    # A spelling Python's Path collapses is the same alias in both
    # editions, a leading // included. Rust's copied validator used to
    # refuse these, and would have taken others the pane then refused.
    spelling = f"/{alias}/"
    python_result, rust_result = _both(
        root, "eden-a", "--format", "json", "--checkout-alias", spelling, "--", "/bin/echo", "x"
    )
    assert rust_result.returncode == 0, rust_result.stderr
    assert json.loads(rust_result.stdout) == json.loads(python_result.stdout)
    assert json.loads(python_result.stdout)["cwd"] == str(alias)
    # Cgroup lands in the mount itself, with no alias to record.
    python_result, rust_result = _both(root, "eden-a", "--isolation", "cgroup", "--format", "json")
    assert rust_result.returncode == 0, rust_result.stderr
    document = cast(dict[str, object], json.loads(python_result.stdout))
    assert json.loads(rust_result.stdout) == document
    assert document["cwd"] == str(mount) and document["checkout_alias"] is None


def test_shell_command_eden_alias_refusals_match_python(tmp_path: Path) -> None:
    # The guard runs before the D-Bus probe, so these execute on every
    # host. The core text must agree exactly, not merely both refuse:
    # agentctl shows the operator whichever edition it asked.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    mount, backing = _eden_beside(root, tmp_path)
    slot = root / "worktrees" / "eden-a"
    alias = tmp_path / "checkout"
    alias.mkdir()
    (backing / "alias").mkdir()
    (slot / "alias").mkdir()
    (mount / "alias").mkdir()
    (tmp_path / "link-slot").symlink_to(slot, target_is_directory=True)
    nonempty = tmp_path / "nonempty"
    nonempty.mkdir()
    (nonempty / "file").write_text("x\n")
    (tmp_path / "link-alias").symlink_to(alias, target_is_directory=True)
    for args in (
        # Masks win over the alias: the view covers the backing store
        # after binding it, so the lane's chdir would fail in the pane.
        ("eden-a", "--format", "json", "--checkout-alias", str(backing / "alias")),
        ("eden-a", "--format", "json", "--checkout-alias", f"/{backing / 'alias'}"),
        ("eden-a", "--format", "json", "--checkout-alias", str(tmp_path / "link-slot" / "alias")),
        ("eden-a", "--format", "json", "--checkout-alias", str(mount / "alias")),
        ("eden-a", "--format", "json", "--checkout-alias", str(nonempty)),
        ("eden-a", "--format", "json", "--checkout-alias", str(tmp_path / "link-alias")),
        ("eden-a", "--isolation", "cgroup", "--format", "json", "--checkout-alias", str(alias)),
        ("eden-a", "--slot-type", "validate", "--format", "json"),
    ):
        python_result = _python(root, *args)
        rust_result = _rust(root, *args)
        assert python_result.returncode != 0, (args, python_result.stdout)
        assert rust_result.returncode != 0, (args, rust_result.stdout)
        core = python_result.stderr.splitlines()[0].removeprefix("REFUSED: ")
        assert core in rust_result.stderr, (args, core, rust_result.stderr)
    # A symlinked mount component refuses at preflight in both. Rust
    # used the reference form of the stored path, which never looks at
    # the filesystem, so it printed a line the pane then refused.
    import shutil

    shutil.rmtree(mount)
    (tmp_path / "real-mount").mkdir()
    mount.symlink_to(tmp_path / "real-mount", target_is_directory=True)
    python_result = _python(root, "eden-a", "--format", "json")
    rust_result = _rust(root, "eden-a", "--format", "json")
    assert python_result.returncode != 0 and rust_result.returncode != 0
    assert "crosses a symlink" in python_result.stderr, python_result.stderr
    assert "crosses a symlink" in rust_result.stderr, rust_result.stderr


def test_shell_command_refusals_match_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    for args in (
        ("no-such-slot", "--format", "json"),
        ("--box", "slot-a", "--format", "json"),
        ("--format", "json"),
    ):
        python_result = _python(root, *args)
        rust_result = _rust(root, *args)
        assert python_result.returncode != 0, args
        assert rust_result.returncode != 0, args
        core = python_result.stderr.splitlines()[0].removeprefix("REFUSED: ")
        assert core.split(" (")[0] in rust_result.stderr, (args, rust_result.stderr)
