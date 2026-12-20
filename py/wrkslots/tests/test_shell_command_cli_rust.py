"""Differential: wrkslotsd shell-command against Python.

#562 rust-primary-wrkslots soak slice: the Python `shell-command`
printed line (text form) and its {command, argv, slot_path, slot_type, isolation, cwd}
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
    assert python_document["slot_type"] == "agent"
    assert " run slot-a --slot-type agent --cwd " in str(python_document["command"])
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
    # The box shape carries no cwd or slot type, as both editions' help now says.
    assert "cwd" not in python_document and "slot_type" not in python_document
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


def _validate_slots(root: Path, tmp_path: Path) -> Path:
    """Add a validate Git slot and a validate Eden slot (#3132).

    The Eden mount and backing are ordinary directories, as in
    `_eden_beside`: nothing in `shell-command` calls Eden. Returns
    the Eden mount.
    """
    mount_root = tmp_path / "eden-mounts"
    mount = mount_root / "validate" / "v-eden"
    mount.mkdir(parents=True)
    backing = tmp_path / "host-backing" / "eden-backing"
    backing.mkdir(parents=True, exist_ok=True)
    (root / "worktrees" / "validate" / "v-eden" / ".eden-state").mkdir(parents=True)
    (root / "worktrees" / "validate" / "v-git").mkdir(parents=True)
    config = root / ".wrkslots.yml"
    if "eden_mount_root:" not in config.read_text():
        config.write_text(config.read_text() + f"eden_mount_root: {mount_root}\n")
    active_path = root / "worktrees" / "ACTIVE.node-a.json"
    active = cast(dict[str, object], json.loads(active_path.read_text()))
    slots = cast(list[dict[str, object]], active["slots"])
    git_record = copy.deepcopy(slots[0])
    git_record["slot"] = "v-git"
    git_record["agent"] = "agent-validate"
    git_record["slot_type"] = "validate"
    git_checkout = cast(list[dict[str, object]], git_record["checkouts"])[0]
    git_checkout["path"] = "worktrees/validate/v-git/repo"
    eden_record = copy.deepcopy(slots[0])
    eden_record["slot"] = "v-eden"
    eden_record["agent"] = "agent-validate"
    eden_record["slot_type"] = "validate"
    eden_record["checkouts"] = [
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
    slots.extend([git_record, eden_record])
    active_path.write_text(json.dumps(active))
    return mount


def test_shell_command_infers_and_carries_the_records_slot_type(tmp_path: Path) -> None:
    # #3132 slot-type-launch: slot names are unique across types, so
    # an omitted --slot-type takes the record's own in both editions.
    # Defaulting to agent refused every validate slot a launcher
    # asked about, Git and Eden alike, and agentctl never named the
    # option at all. The reply and the printed run line carry the
    # held type; whether a launcher may bind it is the launcher's
    # judgement, made from this evidence.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    _eden_beside(root, tmp_path)
    mount = _validate_slots(root, tmp_path)
    expected = {
        "slot-a": ("agent", str(root / "worktrees" / "slot-a")),
        "eden-a": ("agent", str(tmp_path / "eden-mounts" / "agent" / "eden-a")),
        "v-git": ("validate", str(root / "worktrees" / "validate" / "v-git")),
        "v-eden": ("validate", str(mount)),
    }
    for slot, (slot_type, cwd) in expected.items():
        python_result, rust_result = _both(root, slot, "--isolation", "cgroup", "--format", "json")
        if python_result.returncode != 0:
            assert "D-Bus" in python_result.stderr, (slot, python_result.stderr)
            pytest.skip("this host has no user D-Bus, so no shell line can print")
        assert rust_result.returncode == 0, (slot, rust_result.stderr)
        document = cast(dict[str, object], json.loads(python_result.stdout))
        assert json.loads(rust_result.stdout) == document, slot
        assert document["slot_type"] == slot_type, slot
        assert document["cwd"] == cwd, slot
        assert (
            f" run {slot} --slot-type {slot_type} --cwd {cwd} --isolation cgroup -- "
            in str(document["command"])
        ), (slot, document["command"])
        # The explicit spelling of the held type answers the same way.
        python_explicit, rust_explicit = _both(
            root, slot, "--slot-type", slot_type, "--isolation", "cgroup", "--format", "json"
        )
        assert python_explicit.returncode == 0, (slot, python_explicit.stderr)
        assert json.loads(python_explicit.stdout) == document, slot
        assert json.loads(rust_explicit.stdout) == document, slot
    # A validate Eden alias validates against the validate view and
    # lands at the alias, with the type still carried.
    alias = tmp_path / "checkout"
    alias.mkdir()
    args = ("v-eden", "--format", "json", "--checkout-alias", str(alias), "--", "/bin/echo", "x")
    python_result, rust_result = _both(root, *args)
    assert python_result.returncode == 0, python_result.stderr
    document = cast(dict[str, object], json.loads(python_result.stdout))
    assert json.loads(rust_result.stdout) == document
    assert document["slot_type"] == "validate" and document["cwd"] == str(alias)
    assert document["checkout"] == {"kind": "eden", "path": str(mount)}
    assert f" run v-eden --slot-type validate --cwd {alias} " in str(document["command"])


def test_shell_command_slot_type_refusals_match_python(tmp_path: Path) -> None:
    # #3132: an explicit type the record doesn't hold still refuses,
    # in both directions and for both checkout kinds, and a
    # coordinator box takes no type at all. These run before the
    # D-Bus probe, so they execute on every host.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    _eden_beside(root, tmp_path)
    _validate_slots(root, tmp_path)
    for args in (
        ("slot-a", "--slot-type", "validate", "--format", "json"),
        ("eden-a", "--slot-type", "validate", "--format", "json"),
        ("v-git", "--slot-type", "agent", "--format", "json"),
        ("v-eden", "--slot-type", "agent", "--format", "json"),
        ("--box", "--slot-type", "validate", "--format", "json"),
        ("--box", "--slot-type", "agent", "--format", "json"),
    ):
        python_result = _python(root, *args)
        rust_result = _rust(root, *args)
        assert python_result.returncode != 0, (args, python_result.stdout)
        assert rust_result.returncode != 0, (args, rust_result.stdout)
        core = python_result.stderr.splitlines()[0].removeprefix("REFUSED: ")
        assert core in rust_result.stderr, (args, core, rust_result.stderr)
    assert "slot 'v-eden' is a validate slot, not agent" in _python(
        root, "v-eden", "--slot-type", "agent", "--format", "json"
    ).stderr


def test_run_view_infers_validate_slots_and_refuses_a_named_mismatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # #3132: `run` is the supported route into a validate checkout,
    # so it can't keep the agent default shell-command dropped. Run
    # itself stays Python in both editions -- the printed line names
    # the Python entry, and the Rust CLI refuses `run` by name -- so
    # the view the command builds is what's proved here, beside the
    # command's own mismatch refusal.
    from wrkslots import cli as wrkslots_cli
    from wrkslots import imagecmd

    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    mount = _validate_slots(root, tmp_path)
    config = wrkslots_cli._load_config(str(root), None)
    git_view = imagecmd.slot_view(config, "v-git", None)
    assert git_view.slot_type == "validate"
    assert git_view.slot_path == root / "worktrees" / "validate" / "v-git"
    assert git_view.state_directory.name == "v-git"
    assert git_view.state_directory.parent.name == "validate"
    eden_view = imagecmd.slot_view(config, "v-eden", None)
    assert eden_view.slot_type == "validate"
    assert eden_view.eden_checkout == mount
    assert imagecmd.slot_view(config, "slot-a", None).slot_type == "agent"
    with pytest.raises(wrkslots_cli.Refusal, match="is a validate slot, not agent"):
        imagecmd.slot_view(config, "v-eden", "agent")
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    refused = subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root),
         "run", "v-git", "--slot-type", "agent", "--print", "--", "/bin/true"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert refused.returncode != 0
    assert "slot 'v-git' is a validate slot, not agent" in refused.stderr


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
        "slot_type": "agent",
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


def test_readers_soak_serves_the_headless_call_in_rust(tmp_path: Path) -> None:
    # #3328: the differential above drives wrkslotsd directly, so it
    # can't see the dispatcher a real launch goes through. The soak
    # appended --root after the harness's own words, and a recorded
    # slot's ordinary call -- --project-root first, the harness after
    # -- -- reached Rust with no project at all. This runs the real
    # wrkslots-soak over the real binary from a directory that holds
    # no project, so only a correctly placed --root can find the slot,
    # and the harness tail spells --root, --machine and a flag no
    # wrkslots command has.
    import shutil

    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    handoffs = tmp_path / "handoffs"
    tail = [
        "/bin/harness", "--root", "/elsewhere", "--machine", "other",
        "--muse-bin", "/bin/muse", "",
    ]
    args = (
        "slot-a", "--isolation", "userns", "--require-in-place",
        "--read-write", str(handoffs), "--format", "json", "--", *tail,
    )
    python_result = _python(root, *args)
    if python_result.returncode != 0:
        assert "D-Bus" in python_result.stderr, python_result.stderr
        pytest.skip("this host has no user D-Bus, so no shell line can print")
    # The dispatcher finds its editions beside itself, so give it a
    # tree of its own: the fixture's wrkslotsd on the Rust side, and a
    # Python side that fails by name, because a silent fallback is
    # exactly what this case must not pass on.
    tree = tmp_path / "au"
    for directory in (tree / "common" / "bin", tree / "py" / "bin", tree / "rs" / "bin"):
        directory.mkdir(parents=True)
    shutil.copy2(AU_ROOT / "common" / "bin" / "wrkslots-soak",
                 tree / "common" / "bin" / "wrkslots-soak")
    (tree / "rs" / "bin" / "wrkslotsd").symlink_to(rust_wrkslotsd())
    (tree / "py" / "bin" / "wrkslots").write_text(
        "import sys\nprint('the soak fell back to Python', file=sys.stderr)\nsys.exit(97)\n"
    )
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    env = dict(os.environ)
    env.update(
        WRKSLOTS_SOAK_READERS_ONLY="1",
        WRKSLOTS_SOAK_LOG=str(tmp_path / "soak.log"),
        WRKSLOTS_SHADOW="off",
    )
    for name in ("WRKSLOTS_RUST_DISABLE", "AGENT_UTILS_RS_NO_BUILD", "CI_HUB_PYTHON",
                 "WRKSLOTSD_FIXTURE_WRITER", "WRKSLOTS_PYCOMPAT"):
        env.pop(name, None)
    served = subprocess.run(
        [str(tree / "common" / "bin" / "wrkslots-soak"),
         "--project-root", str(root), "--machine", "node-a",
         "shell-command", *args],
        cwd=elsewhere, capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert served.returncode == 0, served.stderr
    assert "shell-command: rust (soak)" in served.stderr, served.stderr
    document = cast(dict[str, object], json.loads(served.stdout))
    # The same document Python printed, whole: the tail came back as
    # the command, empty word included, and the run line names this
    # project rather than anything the cwd could have discovered.
    assert document == json.loads(python_result.stdout)
    argv = cast(list[str], document["argv"])
    assert argv[argv.index("--"):] == ["--", *tail]
    assert "cmd=shell-command edition=rust rc=0" in (tmp_path / "soak.log").read_text()


def _in_image(root: Path, tmp_path: Path) -> tuple[Path, Path, Path]:
    """Configure an in-image Eden backing beside the Eden slot (#1567).

    The fixture is the nested layout, so control is the worktrees
    directory itself and the binds mount is ``<worktrees>/.slots-image``;
    classifying its parent instead is one of the bugs this pins. No
    real btrfs mount stands here, so the image reads as
    not-empty-unmounted in both editions -- which still proves the
    shared helper identifies the configured store, because an
    unidentified one would print as a host backing. The mounted
    shapes live in the unit matrices, where the state can be named.
    """
    mount, _host = _eden_beside(root, tmp_path)
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text()
        + "worktrees_image:\n"
        + "  path: wt.img\n"
        + "  size_bytes: 1073741824\n"
        + "  eden_backing_repo: repo\n"
    )
    image = root / "worktrees" / ".slots-image"
    backing = image / ".eden-backing" / "repo"
    backing.mkdir(parents=True)
    (image / ".hgcache").mkdir()
    _set_eden_repository(root, str(backing))
    return mount, image, backing


def _set_eden_repository(root: Path, repository: str) -> None:
    active_path = root / "worktrees" / "ACTIVE.node-a.json"
    active = cast(dict[str, object], json.loads(active_path.read_text()))
    slots = cast(list[dict[str, object]], active["slots"])
    for record in slots:
        if record["slot"] == "eden-a":
            cast(list[dict[str, object]], record["checkouts"])[0][
                "repository"
            ] = repository
    active_path.write_text(json.dumps(active))


def _refusal_core(stderr: str) -> str:
    # The unmounted image warns on stderr before the refusal, and the
    # warning's reason is each edition's own; the refusal must agree.
    for line in stderr.splitlines():
        if line.startswith("REFUSED: "):
            return line.removeprefix("REFUSED: ")
    return ""


def test_shell_command_in_image_eden_matches_python(tmp_path: Path) -> None:
    # #1567: both editions read one helper's answer, so a configured
    # store in an unmounted image refuses in the same words with and
    # without an alias, cgroup keeps its own answers, and the resolved
    # spellings that used to print in Rust are still the configured
    # store here.
    root = _root(tmp_path)
    _upstream(tmp_path)
    _fixture(root)
    _mount, image, backing = _in_image(root, tmp_path)
    alias = tmp_path / "checkout"
    alias.mkdir()

    def refused(*args: str) -> str:
        python_result = _python(root, *args)
        rust_result = _rust(root, *args)
        assert python_result.returncode != 0, (args, python_result.stdout)
        assert rust_result.returncode != 0, (args, rust_result.stdout)
        core = _refusal_core(python_result.stderr)
        assert core, python_result.stderr
        assert core in rust_result.stderr, (args, core, rust_result.stderr)
        return core

    for isolation in ("userns", "root"):
        for extra in ((), ("--checkout-alias", str(alias))):
            core = refused(
                "eden-a", "--isolation", isolation, "--format", "json", *extra
            )
            assert core == (
                "worktrees image is not-empty-unmounted; mount or repair "
                "it before launching an Eden lane"
            ), core
    core = refused(
        "eden-a", "--isolation", "cgroup", "--format", "json",
        "--checkout-alias", str(alias),
    )
    assert "needs a file-system view" in core
    # Cgroup binds nothing: it prints, or both editions refuse the
    # missing D-Bus in the same words.
    python_result = _python(root, "eden-a", "--isolation", "cgroup", "--format", "json")
    rust_result = _rust(root, "eden-a", "--isolation", "cgroup", "--format", "json")
    if python_result.returncode == 0:
        assert rust_result.returncode == 0, rust_result.stderr
        assert json.loads(rust_result.stdout) == json.loads(python_result.stdout)
    else:
        assert "D-Bus" in python_result.stderr, python_result.stderr
        assert _refusal_core(python_result.stderr) in rust_result.stderr

    # A link recorded by its resolved name, and a missing store behind
    # a linked root: real directories at every recorded leaf, and the
    # configured store all the same.
    other = image / ".eden-backing" / "other"
    other.mkdir()
    backing.rmdir()
    backing.symlink_to(other, target_is_directory=True)
    _set_eden_repository(root, str(other))
    assert "not-empty-unmounted" in refused("eden-a", "--format", "json")
    backing.unlink()
    other.rmdir()
    hostroot = tmp_path / "hostroot"
    hostroot.mkdir()
    (image / ".eden-backing").rmdir()
    (image / ".eden-backing").symlink_to(hostroot, target_is_directory=True)
    _set_eden_repository(root, str(hostroot / "repo"))
    assert "not-empty-unmounted" in refused("eden-a", "--format", "json")
    # A relative repository refuses in cgroup too, where Rust used to
    # be the only edition that parsed it.
    _set_eden_repository(root, "relative/repo")
    core = refused("eden-a", "--isolation", "cgroup", "--format", "json")
    assert "canonical absolute path" in core
