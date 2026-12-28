"""#2685 wrkslots-tests-reach-real-sudo: no test reaches real sudo.

* Liveness: every Python sudo site refuses in a marked test run BEFORE anything
  runs (its exec path is patched to fail the test if reached), names itself,
  and records a canary line; the opt-in and production proceed.
* The session guard: marks the run, owns or shares the canary file, stays off
  inside a gate (INTERIM), sets the kernel backstop only where asked, and a
  session in which a test reached a sudo site FAILS.
* Slice 2: the validation-exclusion fixture's branch comes from a proven
  uid_map and gid_map, the sudo branch needs the exact opt-in, and a case
  without it skips by name outside a gate and fails inside an admitted one.
* Contract: every sudo literal in py/wrkslots and rs/wrkslotsd (outside test
  code) sits in a listed site, and every listed exec site asks the policy, so
  a new sudo site cannot appear unrouted.

Every case here forces its own environment, so it means the same inside a gate
(where the session guard is off for now) and outside one.
"""

from __future__ import annotations

import argparse
import ast
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from wrkslots import cli, imagecmd, privexec, sandbox, slotimage, supervise, worktreesimage
from wrkslots.tests import sudo_guard

AU_ROOT = Path(__file__).resolve().parents[3]


@pytest.fixture
def canary(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A marked test run with its own canary file, no opt-in."""

    log = tmp_path / "canary.jsonl"
    monkeypatch.setenv(privexec.NO_SUDO_ENV, "1")
    monkeypatch.delenv(privexec.ALLOW_ENV, raising=False)
    monkeypatch.setenv(privexec.CANARY_ENV, str(log))
    return log


def _reached(*_args: object, **_kwargs: object) -> object:
    raise AssertionError("#2685: the exec path was reached in a marked test run")


def _entries(log: Path) -> list[dict[str, object]]:
    return [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]


def _assert_one_entry(log: Path, site: str, first: str) -> None:
    entries = _entries(log)
    assert [entry["site"] for entry in entries] == [site], entries
    argv = entries[0]["argv"]
    assert isinstance(argv, list) and argv[0] == first, entries
    assert entries[0]["pid"] == os.getpid()
    assert "test_privexec.py::" in str(entries[0]["test"]), entries


def _starts(site: str) -> str:
    return rf"^privileged-exec-refused: {re.escape(site)} would run sudo \("


# ---- the policy ----------------------------------------------------------------------------


def test_the_policy_proceeds_in_production_and_with_the_opt_in(tmp_path: Path) -> None:
    log = tmp_path / "canary.jsonl"
    argv = ["sudo", "-n", "true"]
    assert privexec.refusal(argv, "s", {}) is None
    assert privexec.refusal(argv, "s", {privexec.NO_SUDO_ENV: "0"}) is None
    opted_in = {privexec.NO_SUDO_ENV: "1", privexec.ALLOW_ENV: "1", privexec.CANARY_ENV: str(log)}
    assert privexec.refusal(argv, "s", opted_in) is None
    assert not log.exists()


def test_a_probe_refusal_records_no_canary(tmp_path: Path) -> None:
    """Availability probes ask the policy and back off: no canary entry."""

    log = tmp_path / "canary.jsonl"
    env = {privexec.NO_SUDO_ENV: "1", privexec.CANARY_ENV: str(log)}
    text = privexec.refusal(["sudo", "-n", "true"], "slotimage.sudo_available", env, record=False)
    assert text is not None and "privileged-exec-refused" in text
    assert not log.exists()
    # The default (execution sites) still records.
    assert privexec.refusal(["sudo", "-n", "true"], "slotimage._run", env) is not None
    assert len(_entries(log)) == 1


def test_the_policy_refuses_in_a_test_run_with_the_rust_words(tmp_path: Path) -> None:
    """The same text as rs/wrkslotsd/src/privexec.rs's unit test."""

    log = tmp_path / "canary.jsonl"
    env = {
        privexec.NO_SUDO_ENV: "1",
        privexec.CANARY_ENV: str(log),
        "PYTEST_CURRENT_TEST": "t::x",
    }
    text = privexec.refusal(
        ["/usr/bin/sudo", "-n", "--", "/usr/bin/id", "a b"], "wrkslotsd example", env
    )
    assert text == (
        "privileged-exec-refused: wrkslotsd example would run sudo (/usr/bin/sudo -n -- "
        "/usr/bin/id 'a b') inside a test run (WRKSLOTS_TEST_NO_SUDO=1); state: nothing "
        "ran. remedy: root tests run only where the owner allows it, with "
        "WRKSLOTS_ALLOW_ROOT_TESTS=1"
    )
    [entry] = _entries(log)
    assert entry["site"] == "wrkslotsd example" and entry["test"] == "t::x"
    long = privexec.refusal([f"w{index}" for index in range(20)], "s", env)
    assert long is not None and "w11 ... (8 more))" in long and "w12" not in long


# ---- liveness: every Python site refuses before anything runs ------------------------------


def test_root_owned_command_refuses_before_any_lookup(
    canary: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "_root_owned_executable", _reached)
    monkeypatch.setattr(cli, "_run_bounded_read_only_command", _reached)
    site = "cli._run_root_owned_command"
    with pytest.raises(cli.Refusal, match=_starts(site)) as refused:
        cli._run_root_owned_command(Path("/usr/bin/id"), ("-u",))
    assert "(/usr/bin/sudo -n -u root -- /usr/bin/id -u)" in str(refused.value)
    _assert_one_entry(canary, site, "/usr/bin/sudo")
    # The opt-in proceeds to the (patched) lookup.
    monkeypatch.setenv(privexec.ALLOW_ENV, "1")
    with pytest.raises(AssertionError, match="exec path was reached"):
        cli._run_root_owned_command(Path("/usr/bin/id"), ("-u",))


def test_slot_image_exec_points_and_probe_refuse_before_anything_runs(
    canary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setattr("wrkslots.slotimage.subprocess.run", _reached)
    monkeypatch.setattr("wrkslots.slotimage.subprocess.Popen", _reached)
    helper = slotimage._privileged_argv()  # a builder: it runs nothing, so it never refuses
    assert helper[:2][-1] == "-n" and Path(helper[0]).name == "sudo"
    with pytest.raises(slotimage.ImageError, match=_starts("slotimage._run")):
        slotimage._run(
            ["systemd-run", "--user", "--wait", "--", *helper, "status", "/nonexistent"]
        )
    assert slotimage.sudo_available() is False
    monkeypatch.setattr(slotimage, "mounted_backend", lambda *_args: "kernel")
    monkeypatch.setattr(slotimage, "_host_argv", lambda argv, anchor=None: list(argv))
    image = SimpleNamespace(
        slot_image=tmp_path / "slot.img", location=tmp_path / "slot",
        state_image=tmp_path / "state.img", state_mount=tmp_path / "state",
        directory=tmp_path,
    )
    with pytest.raises(slotimage.ImageError, match=_starts("slotimage.trim")):
        slotimage.trim(image)  # type: ignore[arg-type]
    sites = [entry["site"] for entry in _entries(canary)]
    # The probe (sudo_available) asked the policy and backed off, so it
    # records no canary entry; only the execution sites record.
    assert sites == ["slotimage._run", "slotimage.trim"]
    # An unprivileged command passes the exec point untouched.
    with pytest.raises(AssertionError, match="exec path was reached"):
        slotimage._run(["losetup", "--list"])


def test_worktrees_image_sudo_command_refuses_before_anything_runs(
    canary: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr("wrkslots.worktreesimage.subprocess.run", _reached)
    monkeypatch.setattr("wrkslots.slotimage.subprocess.Popen", _reached)
    monkeypatch.setattr(supervise, "run_command", _reached)
    monkeypatch.setattr(worktreesimage, "_in_host_mount_namespace", lambda: True)
    site = "worktreesimage._run"
    with pytest.raises(worktreesimage.WorktreesImageError, match=_starts(site)):
        worktreesimage._run(["btrfs", "qgroup", "show", "/nonexistent"], sudo=True)
    _assert_one_entry(canary, site, "sudo")


def test_slice_limits_refuse_before_anything_runs(
    canary: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(subprocess, "run", _reached)  # _cmd_limits imports it locally
    site = "imagecmd.limits"
    args = argparse.Namespace(action="apply", memory_fraction=0.2, cpu_fraction=0.9)
    with pytest.raises(cli.Refusal, match=_starts(site)):
        imagecmd._cmd_limits(args)
    _assert_one_entry(canary, site, "sudo")


def test_sandbox_root_helper_exec_and_probe_refuse_before_anything_runs(
    canary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setattr(sandbox, "_INSTALLED_HELPER", tmp_path / "absent-helper.py")
    monkeypatch.setenv("WRKSLOTS_ALLOW_CHECKOUT_HELPER", "1")
    monkeypatch.setattr("wrkslots.sandbox.subprocess.run", _reached)
    monkeypatch.setattr("wrkslots.sandbox.os.execvpe", _reached)
    monkeypatch.setattr("wrkslots.sandbox.shutil.which", lambda name: f"/usr/bin/{name}")
    argv = sandbox.root_helper()  # a builder: it runs nothing, so it never refuses
    assert argv[:2] == ["sudo", "-n"]
    spec = tmp_path / "spec.json"
    spec.write_text("{}", encoding="utf-8")
    with pytest.raises(sandbox.SandboxError, match=_starts("sandbox._exec_root_helper")):
        sandbox._exec_root_helper(argv, str(spec), {})
    with pytest.raises(sandbox.SandboxError, match=_starts("sandbox.check_sudo")):
        sandbox.check_sudo()
    sites = [entry["site"] for entry in _entries(canary)]
    assert sites == ["sandbox._exec_root_helper", "sandbox.check_sudo"]


def test_supervised_sudo_command_refuses_before_it_is_spawned(
    canary: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(supervise, "_recorded_spawn", _reached)
    site = "supervise.run_command"
    with pytest.raises(privexec.Refused, match=_starts(site)):
        supervise.run_command(
            ["sudo", "-n", "umount", "/nonexistent"], op="unmount", timeout=5.0,
            result="unmount-timeout",
        )
    _assert_one_entry(canary, site, "sudo")


# ---- the session guard ---------------------------------------------------------------------


def test_the_guard_marks_the_run_and_owns_or_shares_the_canary(tmp_path: Path) -> None:
    environ: dict[str, str] = {}
    guard = sudo_guard.SudoGuard.start(no_new_privs=False, environ=environ)
    assert guard.active and environ[privexec.NO_SUDO_ENV] == "1"
    log = Path(environ[privexec.CANARY_ENV])
    assert guard.owns_canary and log.exists() and guard.entries() == []
    log.write_text('{"site": "early"}\n', encoding="utf-8")
    # A session started inside this one shares the file and sees only what follows.
    nested_env = dict(environ)
    nested = sudo_guard.SudoGuard.start(no_new_privs=False, environ=nested_env)
    assert not nested.owns_canary and nested_env[privexec.CANARY_ENV] == str(log)
    with log.open("a", encoding="utf-8") as stream:
        stream.write('{"site": "late"}\n')
    assert nested.entries() == ['{"site": "late"}']
    assert guard.entries() == ['{"site": "early"}', '{"site": "late"}']
    nested.cleanup()
    assert log.exists()
    guard.cleanup()
    assert not log.exists()


def test_the_guard_stays_off_inside_an_admitted_gate_run_for_now(tmp_path: Path) -> None:
    """INTERIM until the owner decides: production sudo sites still run in a gate's host
    steps, while slice 2's fixture decision stands there too. The run is
    trusted only as gate.py trusts it: its runs/<id>.json exists."""

    (tmp_path / "runs").mkdir()
    (tmp_path / "runs" / "run-1.json").write_text("{}", encoding="utf-8")
    environ = {sudo_guard.GATE_RUN_ENV: "run-1", sudo_guard.GATE_DIR_ENV: str(tmp_path)}
    guard = sudo_guard.SudoGuard.start(no_new_privs=True, environ=environ)
    assert not guard.active and not guard.no_new_privs and guard.gate_run == "run-1"
    assert privexec.NO_SUDO_ENV not in environ
    assert guard.header() == (
        "sudo guard (#2685): OFF for the gate interim (admitted gate run run-1); "
        "production sudo sites still run in host steps, and the exclusion fixture "
        "still needs a proven mapping"
    )


def test_inside_an_admitted_gate_run_an_inherited_marker_is_removed_and_named(
    tmp_path: Path,
) -> None:
    """A gate started from a shell that exports the marker must still run as before: else
    every sudo site would refuse while the state line said OFF."""

    (tmp_path / "runs").mkdir()
    (tmp_path / "runs" / "run-2.json").write_text("{}", encoding="utf-8")
    environ = {
        sudo_guard.GATE_RUN_ENV: "run-2",
        sudo_guard.GATE_DIR_ENV: str(tmp_path),
        privexec.NO_SUDO_ENV: "1",
        privexec.CANARY_ENV: str(tmp_path / "inherited.jsonl"),
    }
    guard = sudo_guard.SudoGuard.start(no_new_privs=True, environ=environ)
    assert not guard.active and guard.removed_inherited_marker
    assert privexec.NO_SUDO_ENV not in environ and privexec.CANARY_ENV not in environ
    assert guard.header().endswith("; an inherited WRKSLOTS_TEST_NO_SUDO=1 was removed")
    assert privexec.refusal(["sudo", "-n", "true"], "s", environ) is None


def test_a_leaked_gate_run_id_leaves_the_guard_on_and_says_so(tmp_path: Path) -> None:
    """The variable alone leaks into children of a running gate; it never turns the guard off."""

    (tmp_path / "runs").mkdir()
    environ = {sudo_guard.GATE_RUN_ENV: "run-gone", sudo_guard.GATE_DIR_ENV: str(tmp_path)}
    guard = sudo_guard.SudoGuard.start(no_new_privs=False, environ=environ)
    try:
        assert guard.active and environ[privexec.NO_SUDO_ENV] == "1"
        header = guard.header()
        assert header.startswith("sudo guard (#2685): ON: every wrkslots sudo site refuses; ")
        assert "GATE_ADMISSION_RUN_ID=run-gone names no admitted gate run" in header
        assert "treated as leaked" in header
        assert sudo_guard.admitted_gate_run({sudo_guard.GATE_RUN_ENV: "../x"}) is None
    finally:
        guard.cleanup()


def test_the_header_names_the_opt_in(tmp_path: Path) -> None:
    environ = {privexec.ALLOW_ENV: "1"}
    guard = sudo_guard.SudoGuard.start(no_new_privs=True, environ=environ)
    try:
        assert guard.active and guard.opted_in and not guard.no_new_privs
        assert guard.header().startswith(
            "sudo guard (#2685): OFF by opt-in: WRKSLOTS_ALLOW_ROOT_TESTS=1 lets every "
            "wrkslots sudo site run"
        )
    finally:
        guard.cleanup()


def test_an_unwritable_canary_log_is_reported_and_the_refusal_stands(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    env = {privexec.NO_SUDO_ENV: "1", privexec.CANARY_ENV: str(tmp_path)}  # a directory
    assert privexec.refusal(["sudo", "-n", "true"], "s", env) is not None
    err = capsys.readouterr().err
    assert f"wrkslots: WARNING: the sudo canary log {tmp_path} cannot be written" in err


def test_the_kernel_backstop_is_set_where_asked_and_never_with_the_opt_in(tmp_path: Path) -> None:
    """Each start runs in a child, so this process (a gate's, perhaps) is never changed."""

    script = (
        "import os, sys\n"
        "from wrkslots.tests import sudo_guard\n"
        "env = {k: v for k, v in os.environ.items() if k != sudo_guard.GATE_RUN_ENV}\n"
        "env.pop('WRKSLOTS_TEST_SUDO_CANARY_LOG', None)\n"
        "g = sudo_guard.SudoGuard.start(no_new_privs=sys.argv[1] == 'yes', environ=env)\n"
        "g.cleanup()\n"
        "print(sudo_guard.no_new_privs_active())\n"
    )
    child_env = {
        key: value for key, value in os.environ.items()
        if key not in {privexec.ALLOW_ENV, sudo_guard.GATE_RUN_ENV}
    }
    child_env["PYTHONPATH"] = str(AU_ROOT / "py")
    asked = subprocess.run(
        [sys.executable, "-c", script, "yes"], env=child_env, capture_output=True,
        text=True, check=True, timeout=300,
    )
    assert asked.stdout.strip() == "True", asked.stderr
    opted_in = subprocess.run(
        [sys.executable, "-c", script, "yes"], env={**child_env, privexec.ALLOW_ENV: "1"},
        capture_output=True, text=True, check=True, timeout=300,
    )
    expected = str(sudo_guard.no_new_privs_active())  # inherited from this process, if set
    assert opted_in.stdout.strip() == expected, opted_in.stderr


def test_a_setuid_helper_test_skips_by_name_under_the_backstop(tmp_path: Path) -> None:
    status = tmp_path / "status"
    status.write_text("Name:\tpython3\nNoNewPrivs:\t1\nSeccomp:\t0\n", encoding="ascii")
    assert sudo_guard.no_new_privs_active(status) is True
    status.write_text("Name:\tpython3\nNoNewPrivs:\t0\n", encoding="ascii")
    assert sudo_guard.no_new_privs_active(status) is False


def _nested_session(tmp_path: Path, body: str) -> subprocess.CompletedProcess[str]:
    """Run one test file in a fresh pytest session under the real wrkslots conftest."""

    test_file = tmp_path / "test_nested_reach.py"
    test_file.write_text(body, encoding="utf-8")
    env = {
        key: value for key, value in os.environ.items()
        if key not in {
            privexec.NO_SUDO_ENV, privexec.ALLOW_ENV, privexec.CANARY_ENV,
            sudo_guard.GATE_RUN_ENV, "PYTEST_ADDOPTS", "PYTEST_CURRENT_TEST",
        }
    }
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        [
            sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider",
            "-p", "wrkslots.tests.conftest", "--rootdir", str(tmp_path), "-c", os.devnull,
            str(test_file),
        ],
        cwd=tmp_path, env=env, capture_output=True, text=True, check=False, timeout=900,
    )


def test_a_session_in_which_a_test_reached_a_sudo_site_fails(tmp_path: Path) -> None:
    (tmp_path / "reached").mkdir()
    reached = _nested_session(
        tmp_path / "reached",
        "from wrkslots import privexec\n"
        "def test_reaches():\n"
        "    assert privexec.refusal(['sudo', '-n', 'true'], 'nested.site') is not None\n",
    )
    output = reached.stdout + reached.stderr
    assert reached.returncode == 1, output
    assert "1 passed" in output and "sudo guard (#2685): FAILED" in output, output
    assert '"site": "nested.site"' in output and "test_nested_reach.py::test_reaches" in output
    # The state line is in the summary, so -q (every gate shard) keeps it.
    assert "sudo guard (#2685): ON: every wrkslots sudo site refuses; no-new-privs set" in output
    (tmp_path / "clean").mkdir()
    clean = _nested_session(tmp_path / "clean", "def test_reaches_nothing():\n    pass\n")
    assert clean.returncode == 0, clean.stdout + clean.stderr
    assert "sudo guard (#2685): ON: " in clean.stdout, clean.stdout


# ---- slice 2: a proven mapping picks the fixture's branch ---------------------------------

_IDENTITY_MAP = "0 0 4294967295\n"
#: ``unshare --map-root-user``'s group row as the shards see it: inside gid 0 is the
#: caller's own group, never host gid 0.
_NAMESPACE_GID_MAP = "0 100 1\n"
_CASE = "wrkslots/tests/test_lifecycle.py::test_example[shape]"


def _mapped_root(
    tmp_path: Path,
    text: str,
    euid: int,
    environ: dict[str, str] | None = None,
    *,
    gid_text: str | None = None,
    egid: int | None = None,
) -> bool:
    """The decision over written maps. The group defaults to a shard's, or identity for a user."""

    uid_map = tmp_path / "uid_map"
    uid_map.write_text(text, encoding="ascii")
    gid_map = tmp_path / "gid_map"
    if gid_text is None:
        gid_text = _NAMESPACE_GID_MAP if euid == 0 else _IDENTITY_MAP
    gid_map.write_text(gid_text, encoding="ascii")
    return sudo_guard.validation_exclusion_mapped_root(
        _CASE,
        uid_map_path=uid_map,
        gid_map_path=gid_map,
        euid=euid,
        egid=max(euid, 0) if egid is None else egid,
        environ={} if environ is None else environ,
    )


@pytest.mark.parametrize(
    "text",
    (
        "0 212630 1\n",  # unshare --map-root-user, as the namespace shards run it
        "0 1000 1\n1 100000 65536\n",
        "1 100000 10\n0 1000 1\n",  # row order isn't the proof; the rows are
        "0 1 4294967294\n",  # everything except host root, right to the last real id
    ),
)
def test_namespace_root_is_proved_by_the_mapping(tmp_path: Path, text: str) -> None:
    assert _mapped_root(tmp_path, text, 0) is True
    # The opt-in doesn't move a proven namespace onto the sudo branch.
    assert _mapped_root(tmp_path, text, 0, {privexec.ALLOW_ENV: "1"}) is True


def test_the_sudo_branch_runs_only_with_the_exact_opt_in(tmp_path: Path) -> None:
    assert _mapped_root(tmp_path, _IDENTITY_MAP, 1000, {privexec.ALLOW_ENV: "1"}) is False
    for spelling in ("0", "", "true", " 1", "01"):
        with pytest.raises(pytest.skip.Exception) as skipped:
            _mapped_root(tmp_path, _IDENTITY_MAP, 1000, {privexec.ALLOW_ENV: spelling})
        assert _CASE in str(skipped.value), skipped.value
        assert "coverage lost in this run" in str(skipped.value), skipped.value


def test_without_the_opt_in_a_gate_fails_and_a_leaked_run_id_only_skips(tmp_path: Path) -> None:
    """The #2465 pattern, with gate membership trusted as gate.py trusts it.

    A skip inside a gate would lose the case the namespace shards exist to
    keep, so it fails there instead. The run id alone leaks into children of
    a running gate, though, and failing a local run over a leak would teach
    people to scrub the variable rather than read it.
    """

    (tmp_path / "runs").mkdir()
    (tmp_path / "runs" / "run-1.json").write_text("{}", encoding="utf-8")
    gate = {sudo_guard.GATE_RUN_ENV: "run-1", sudo_guard.GATE_DIR_ENV: str(tmp_path)}
    try:
        _mapped_root(tmp_path, _IDENTITY_MAP, 1000, gate)
    except pytest.skip.Exception as skipped:
        pytest.fail(f"the fixture skipped inside a gate: {skipped}")
    except pytest.fail.Exception as failed:
        assert _CASE in str(failed) and "never skip" in str(failed), failed
        assert "run-1" in str(failed), failed
    else:
        pytest.fail("the fixture neither failed nor skipped inside a gate")
    # An explicit opt-in still runs the branch, gate or not.
    assert _mapped_root(tmp_path, _IDENTITY_MAP, 1000, {**gate, privexec.ALLOW_ENV: "1"}) is False

    leaked = {sudo_guard.GATE_RUN_ENV: "run-gone", sudo_guard.GATE_DIR_ENV: str(tmp_path)}
    with pytest.raises(pytest.skip.Exception) as leaked_skip:
        _mapped_root(tmp_path, _IDENTITY_MAP, 1000, leaked)
    assert "run-gone names no admitted gate run" in str(leaked_skip.value), leaked_skip.value


@pytest.mark.parametrize(
    ("text", "euid"),
    (
        pytest.param(_IDENTITY_MAP, 0, id="host-root"),
        pytest.param("0 0 1\n", 0, id="root-created-namespace"),
        pytest.param("0 0 65536\n", 0, id="host-root-range"),
        pytest.param("0 1000 1\n1 0 1\n", 0, id="host-root-at-another-inside-uid"),
        pytest.param("0 0 4294967294\n", 1000, id="nearly-identity"),
        pytest.param("0 100000 65536\n", 1000, id="container-user"),
        pytest.param("0 1000 1\n", 65534, id="unmapped-euid"),
        pytest.param("", 0, id="map-nobody-wrote"),
        pytest.param(_IDENTITY_MAP, -1, id="negative-euid"),
    ),
)
def test_a_mapping_that_proves_neither_branch_refuses(
    tmp_path: Path, text: str, euid: int
) -> None:
    """Euid alone never decides, and the opt-in rescues none of these.

    The host-root-at-another-inside-uid row matters most. Its euid is an
    ordinary host user, so a check that only asked who inside uid 0 is would
    pass it, while namespace root can still assume the uid host root maps to.
    """

    for environ in ({}, {privexec.ALLOW_ENV: "1"}):
        with pytest.raises(sudo_guard.UidMapRefusal) as refused:
            _mapped_root(tmp_path, text, euid, environ)
        assert _CASE in str(refused.value), refused.value
        assert "nothing ran" in str(refused.value), refused.value


@pytest.mark.parametrize(
    "text",
    (
        "\n",
        "0 1000 1\n\n",
        "0 1000\n",
        "0 1000 1 2\n",
        "-0 1000 1\n",
        "+0 1000 1\n",
        "0x0 1000 1\n",
        "0 1000 0\n",
        "4294967295 1000 2\n",
        "0 4294967295 2\n",
        "0 4294967295 1\n",  # (uid_t)-1 isn't an id, so no row may reach it
        "0 1 4294967295\n",  # ...which is where host 1 plus this length ends
        "4294967295 1000 1\n",
        "0 1000 10\n5 2000 1\n",  # overlap inside
        "0 1000 10\n10 1005 1\n",  # overlap on the host side
        "0 1000 1\n0 1000 1\n",
        "0 1000 1\nroot 0 1\n",
    ),
)
def test_a_uid_map_that_wont_parse_refuses_in_every_environment(
    tmp_path: Path, text: str
) -> None:
    (tmp_path / "runs").mkdir()
    (tmp_path / "runs" / "run-1.json").write_text("{}", encoding="utf-8")
    gate = {sudo_guard.GATE_RUN_ENV: "run-1", sudo_guard.GATE_DIR_ENV: str(tmp_path)}
    for environ in ({}, {privexec.ALLOW_ENV: "1"}, gate):
        with pytest.raises(sudo_guard.UidMapRefusal):
            _mapped_root(tmp_path, text, 0, environ)


def test_an_unreadable_or_non_ascii_uid_map_refuses(tmp_path: Path) -> None:
    with pytest.raises(sudo_guard.UidMapRefusal, match="cannot read"):
        sudo_guard.parse_uid_map(tmp_path / "absent")
    uid_map = tmp_path / "uid_map"
    uid_map.write_bytes("0 1000 1\n".encode("ascii") + b"\xff\n")
    with pytest.raises(sudo_guard.UidMapRefusal, match="cannot read"):
        sudo_guard.parse_uid_map(uid_map)
    # The shapes the kernel really writes, beside the empty map.
    uid_map.write_text("         0     212630          1\n", encoding="ascii")
    assert sudo_guard.parse_uid_map(uid_map) == ((0, 212630, 1),)
    uid_map.write_text("", encoding="ascii")
    assert sudo_guard.parse_uid_map(uid_map) == ()


@pytest.mark.parametrize(
    ("gid_text", "egid"),
    (
        pytest.param("0 100 1\n", 0, id="shard-shape"),
        pytest.param("0 100 1\n1 100000 65536\n", 0, id="rootless-container"),
        pytest.param("1 100000 10\n0 100 1\n", 0, id="row-order-isnt-the-proof"),
        pytest.param("0 1 4294967294\n", 0, id="everything-but-host-gid-0"),
    ),
)
def test_a_group_map_without_host_gid_0_leaves_namespace_root_proved(
    tmp_path: Path, gid_text: str, egid: int
) -> None:
    for environ in ({}, {privexec.ALLOW_ENV: "1"}):
        assert _mapped_root(tmp_path, "0 212630 1\n", 0, environ, gid_text=gid_text, egid=egid)


@pytest.mark.parametrize(
    ("gid_text", "egid", "reason"),
    (
        pytest.param("0 0 1\n", 0, "a row maps host gid 0", id="root-created-group"),
        pytest.param(
            "0 100 1\n1 0 1\n", 0, "a row maps host gid 0", id="host-gid-0-at-another-inside-gid"
        ),
        pytest.param("0 0 65536\n", 0, "a row maps host gid 0", id="host-gid-0-range"),
        pytest.param(_IDENTITY_MAP, 0, "a row maps host gid 0", id="identity-group-map"),
        pytest.param("", 0, "no row covers inside gid 0", id="no-group-row"),
        pytest.param("5 100 1\n", 0, "no row covers inside gid 0", id="inside-gid-0-uncovered"),
        pytest.param("0 100 1\n", 1000, "egid 1000 isn't", id="egid-is-not-0"),
        pytest.param("0 100 1\n", 65534, "egid 65534 isn't", id="unmapped-overflow-egid"),
    ),
)
def test_namespace_root_needs_its_group_proved_too(
    tmp_path: Path, gid_text: str, egid: int, reason: str
) -> None:
    """The user id is a proven namespace root in every case here; the group isn't.

    A namespace that maps host gid 0 hands its root that group, whatever the
    uid map says, and the fixture's root commands run under that egid. The
    opt-in rescues none of them, and the refusal comes before anything is
    created, since the decision is the fixture's first act.
    """

    for environ in ({}, {privexec.ALLOW_ENV: "1"}):
        with pytest.raises(sudo_guard.UidMapRefusal) as refused:
            _mapped_root(tmp_path, "0 212630 1\n", 0, environ, gid_text=gid_text, egid=egid)
        message = str(refused.value)
        assert _CASE in message and "nothing ran" in message, message
        assert reason in message, message
        assert "no row mapping host gid 0" in message, message


def test_the_sudo_branch_asks_nothing_of_the_group_map_but_a_parse(tmp_path: Path) -> None:
    """An ordinary identity user has host gid 0 in its map by definition."""

    opted_in = {privexec.ALLOW_ENV: "1"}
    assert _mapped_root(tmp_path, _IDENTITY_MAP, 1000, opted_in, gid_text=_IDENTITY_MAP) is False
    with pytest.raises(pytest.skip.Exception):
        _mapped_root(tmp_path, _IDENTITY_MAP, 1000, gid_text=_IDENTITY_MAP)
    for unparsable in ("0 0\n", "0 0 1\n0 0 1\n", "0 0 4294967295\n\n"):
        for environ in ({}, opted_in):
            with pytest.raises(sudo_guard.UidMapRefusal, match="gid_map"):
                _mapped_root(tmp_path, _IDENTITY_MAP, 1000, environ, gid_text=unparsable)


@pytest.mark.parametrize(
    "text",
    (
        "\n",
        "0 100\n",
        "0 100 1 2\n",
        "-0 100 1\n",
        "0x0 100 1\n",
        "0 100 0\n",
        "0 1 4294967295\n",
        "0 100 10\n5 200 1\n",  # overlap inside
        "0 100 1\nroot 0 1\n",
    ),
)
def test_a_gid_map_that_wont_parse_refuses_in_every_environment(tmp_path: Path, text: str) -> None:
    (tmp_path / "runs").mkdir()
    (tmp_path / "runs" / "run-1.json").write_text("{}", encoding="utf-8")
    gate = {sudo_guard.GATE_RUN_ENV: "run-1", sudo_guard.GATE_DIR_ENV: str(tmp_path)}
    for environ in ({}, {privexec.ALLOW_ENV: "1"}, gate):
        with pytest.raises(sudo_guard.UidMapRefusal, match="gid_map"):
            _mapped_root(tmp_path, "0 212630 1\n", 0, environ, gid_text=text)


def test_the_group_map_parses_the_shapes_the_kernel_writes(tmp_path: Path) -> None:
    gid_map = tmp_path / "gid_map"
    gid_map.write_text("         0        100          1\n", encoding="ascii")
    assert sudo_guard.parse_gid_map(gid_map) == ((0, 100, 1),)
    gid_map.write_text(_IDENTITY_MAP, encoding="ascii")
    assert sudo_guard.parse_gid_map(gid_map) == ((0, 0, 4294967295),)
    with pytest.raises(sudo_guard.UidMapRefusal, match="cannot read the user-namespace gid_map"):
        sudo_guard.parse_gid_map(tmp_path / "absent")
    # The identity row is the longest there is: the last real id is 4294967294.
    gid_map.write_text("4294967294 1000 1\n", encoding="ascii")
    assert sudo_guard.parse_gid_map(gid_map) == ((4294967294, 1000, 1),)


# ---- contract: every sudo site is listed and routed ----------------------------------------

#: Python functions that hold a sudo literal and run sudo: each asks the policy itself.
PY_EXEC_SITES = {
    ("cli.py", "_run_root_owned_command"),
    ("imagecmd.py", "_cmd_limits"),
    ("sandbox.py", "check_sudo"),
    ("slotimage.py", "sudo_available"),
    ("supervise.py", "run_command"),
    ("worktreesimage.py", "_run_result"),
}
#: Python exec points that run whatever argv they are given (a builder's sudo argv among
#: them): each asks the policy for any argv that runs sudo.
PY_EXEC_POINTS = {
    ("sandbox.py", "_exec_root_helper"),
    ("slotimage.py", "_run"),
    ("slotimage.py", "trim"),
}
#: Python functions that hold a sudo literal but only build an argv (each says which exec
#: point runs it).
PY_BUILDERS = {
    ("slotimage.py", "_privileged_argv"): "run through slotimage._run or slotimage.trim",
    ("sandbox.py", "root_helper"): "run through sandbox._exec_root_helper",
}
#: Python functions that hold a sudo literal but run nothing (each says why).
PY_NON_EXEC = {
    ("supervise.py", "_op_alive"): "compares a recorded helper's argv forms with /proc",
    ("privexec.py", "runs_sudo"): "the policy's own test of an argv",
    ("redirection_census.py", "__call__"): "probes the policy with the qgroup argv; worktreesimage._run_result runs it",
}
#: Rust functions that run a sudo command: each asks the policy itself.
RS_EXEC_SITES = {
    ("remove_write.rs", "run_mount_command_checked"),
    ("validation_exclusion.rs", "root_command_checked"),
    ("image_dispatch.rs", "run"),  # SubprocessRunner: every privileged spec's exec point
}
#: Rust functions that hold a sudo literal but only build an argv that one of the exec sites
#: above runs (through the PrivilegedRunner seam or root_command_as), or print it.
RS_BUILDERS = {
    ("image_dispatch.rs", "tool_paths"): "ToolPaths.sudo, run through SubprocessRunner",
    ("image_dispatch.rs", "quotas_enabled"): "a spec run through the PrivilegedRunner",
    ("sandbox_exec.rs", "root_helper_argv"): "printed by --print; never run here",
    ("sandbox_exec.rs", "limits"): "a spec run through the PrivilegedRunner",
    ("worktrees_image.rs", "sudo_argv"): "specs run through the PrivilegedRunner",
    ("validation_exclusion.rs", "root_command"): "passes /usr/bin/sudo to root_command_as",
    ("privexec.rs", "runs_sudo"): "the policy's own test of an argv",
    ("redirection_census.rs", "read"): "probes the policy first; specs run through SubprocessRunner",
}
#: Rust exec points that run whatever argv they are given: each asks the policy.
RS_EXEC_POINTS = {
    ("image_dispatch.rs", "run_bounded_bytes_with"),
}
_SUDO = {"sudo", "/usr/bin/sudo"}


def _python_functions() -> dict[tuple[str, str], tuple[bool, str]]:
    """Each function's (holds a sudo literal, source), keyed by (file, name)."""

    found: dict[tuple[str, str], tuple[bool, str]] = {}
    for path in sorted((AU_ROOT / "py" / "wrkslots").glob("*.py")):
        source = path.read_text(encoding="utf-8")
        lines = source.splitlines(keepends=True)
        tree = ast.parse(source)
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                holds = any(
                    isinstance(inner, ast.Constant) and inner.value in _SUDO
                    for inner in ast.walk(node)
                )
                segment = "".join(lines[node.lineno - 1 : node.end_lineno])
                # Two functions of one name in a file (methods, nested helpers) are
                # judged together: either holding a literal counts, and both sources.
                was_holding, was_source = found.get((path.name, node.name), (False, ""))
                found[(path.name, node.name)] = (holds or was_holding, was_source + segment)
        module_level = [
            node for node in tree.body
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))
        ]
        for node in module_level:
            for inner in ast.walk(node):
                if isinstance(inner, ast.Constant) and inner.value in _SUDO:
                    found[(path.name, "<module>")] = (True, "")
    return found


def test_every_python_sudo_site_is_listed_and_asks_the_policy() -> None:
    functions = _python_functions()
    holding = {key for key, (holds, _source) in functions.items() if holds}
    listed = PY_EXEC_SITES | set(PY_BUILDERS) | set(PY_NON_EXEC)
    unlisted = sorted(holding - listed)
    assert not unlisted, (
        f"#2685: a sudo literal in an unlisted function: {unlisted}; route it through "
        "wrkslots.privexec and list it here"
    )
    assert not sorted(listed - holding), "#2685: a listed function holds no sudo literal now"
    for key in sorted(PY_EXEC_SITES):
        assert "privexec." in functions[key][1], f"#2685: {key} runs sudo without asking"
    for key in sorted(PY_EXEC_POINTS):
        assert "privexec.refusal_if_sudo(" in functions[key][1], f"#2685: {key} does not ask"


_CHAR_LITERAL = re.compile(r"'(?:\\u\{[0-9a-fA-F]+\}|\\.|[^\\'\n])'")
_RAW_STRING = re.compile(r'b?r(#*)"')


def _literal_end(text: str, index: int) -> int | None:
    """The index just past a string, char or comment starting at ``index``, else None."""

    if text.startswith("//", index):
        newline = text.find("\n", index)
        return len(text) if newline < 0 else newline
    if text.startswith("/*", index):
        close = text.find("*/", index + 2)
        return len(text) if close < 0 else close + 2
    raw = _RAW_STRING.match(text, index)
    if raw is not None and (index == 0 or not (text[index - 1].isalnum() or text[index - 1] == "_")):
        close = text.find('"' + raw.group(1), raw.end())
        return len(text) if close < 0 else close + 1 + len(raw.group(1))
    if text[index] == '"':
        position = index + 1
        while position < len(text) and text[position] != '"':
            position += 2 if text[position] == "\\" else 1
        return min(position + 1, len(text))
    if text[index] == "'":
        char = _CHAR_LITERAL.match(text, index)
        return None if char is None else char.end()
    return None


def _block_end(text: str, open_brace: int) -> int:
    """The index of the brace closing the block that opens at ``open_brace``."""

    depth = 0
    index = open_brace
    while index < len(text):
        skipped = _literal_end(text, index)
        if skipped is not None:
            index = skipped
            continue
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                return index
        index += 1
    return len(text) - 1


def _strip_rust_tests(text: str) -> str:
    """Blank every #[cfg(test)] item: a block (brace-matched) or an item ending in ';'."""

    out = list(text)
    for match in re.finditer(r"#\[cfg\(test\)\]", text):
        brace = text.find("{", match.end())
        semicolon = text.find(";", match.end())
        if brace < 0 or (0 <= semicolon < brace):
            end = len(text) if semicolon < 0 else semicolon + 1
        else:
            end = _block_end(text, brace) + 1
        for position in range(match.start(), min(end, len(text))):
            if out[position] != "\n":
                out[position] = " "
    return "".join(out)


def _rust_functions(text: str) -> dict[str, str]:
    """Each fn's name and body (brace-matched), outside test code."""

    bodies: dict[str, str] = {}
    for match in re.finditer(r"\bfn (\w+)\b[^{;]*\{", text):
        close = _block_end(text, match.end() - 1)
        # Same-named functions are judged together, as in Python:
        # keeping the first body let a census `fn read` holding sudo
        # hide behind the trait's blanket `fn read` (#3487).
        bodies[match.group(1)] = bodies.get(match.group(1), "") + text[match.start() : close + 1]
    return bodies


def test_every_rust_sudo_site_is_listed_and_every_exec_site_asks_the_policy() -> None:
    literal = re.compile(r'"(?:/usr/bin/)?sudo"')
    spawn = re.compile(r'Command::new\(\s*(?:"(?:/usr/bin/)?sudo"|sudo\b)')
    found: set[tuple[str, str]] = set()
    spawns: set[tuple[str, str]] = set()
    bodies_by_file: dict[str, dict[str, str]] = {}
    for path in sorted((AU_ROOT / "rs" / "wrkslotsd" / "src").glob("*.rs")):
        text = _strip_rust_tests(path.read_text(encoding="utf-8"))
        bodies = _rust_functions(text)
        bodies_by_file[path.name] = bodies
        for name, body in bodies.items():
            if literal.search(body):
                found.add((path.name, name))
            if spawn.search(body):
                spawns.add((path.name, name))
    listed = set(RS_BUILDERS) | RS_EXEC_SITES
    unlisted = sorted(key for key in found if key not in listed)
    assert not unlisted, (
        f"#2685: a sudo literal in an unlisted Rust function: {unlisted}; route its exec "
        "through crate::privexec and list it here"
    )
    assert not sorted(spawns - RS_EXEC_SITES), f"#2685: unrouted sudo spawn: {spawns}"
    assert not sorted(set(RS_BUILDERS) - found), "#2685: a listed builder holds no sudo literal now"
    for file_name, name in sorted(RS_EXEC_POINTS):
        assert "spec_refusal(" in bodies_by_file[file_name][name], (file_name, name)
    for file_name, name in sorted(RS_EXEC_SITES):
        body = bodies_by_file[file_name][name]
        assert "privexec::refusal" in body or "spec_refusal(" in body, (file_name, name)
    assert "privexec::refusal_with" in bodies_by_file["image_dispatch.rs"]["spec_refusal"]
