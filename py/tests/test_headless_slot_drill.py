"""The ownership proof and probe judgements behind the headless slot drill (#3328).

The drill itself needs a live harness and a systemd user manager, so it
runs by hand. What can't wait for that is the proof its cleanup rests
on: the unit name carries only a pid, pids get reused, and the first
version disabled whatever unit had that name. These cases pin what
counts as this drill's unit, what counts as one already standing, and
which errno counts as a read-only view.
"""

from __future__ import annotations

import errno
import importlib.util
import subprocess
import sys
from pathlib import Path
from types import ModuleType

import pytest

AU_ROOT = Path(__file__).resolve().parents[2]
LANE = "drill-3328-4242"


def _script() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "headless_slot_drill", AU_ROOT / "scripts" / "headless-slot-drill.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


drill = _script()


def _unit(registry: str, lane: str = LANE, command: str | None = None) -> str:
    """The unit agentctl renders for a headless lane, environment lines included."""

    exec_start = (
        f"/opt/agentctl --registry {registry} run-headless {lane}"
        if command is None else command
    )
    return (
        "# Installed by `agentctl install-units --headless`.\n"
        "[Unit]\n"
        f"Description=agentctl headless agent {lane}\n"
        "\n"
        "[Service]\n"
        "Type=simple\n"
        'Environment="PATH=/usr/bin"\n'
        f'Environment="AGENTCTL_WRKSLOTS_BIN={registry}/bin/wrkslots"\n'
        f"ExecStart={exec_start}\n"
        "Restart=on-failure\n"
        "\n"
        "[Install]\n"
        "WantedBy=default.target\n"
    )


def _write(tmp_path: Path, text: str) -> Path:
    path = tmp_path / f"agentctl-headless-{LANE}.service"
    path.write_text(text)
    return path


def test_the_rendered_unit_is_ours(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    assert drill.unit_is_ours(_write(tmp_path, _unit(str(registry))), registry, LANE)


def test_a_percent_in_the_registry_is_doubled(tmp_path: Path) -> None:
    # systemd reads a lone % as a specifier, so unit_path doubles it on
    # the way in and the proof has to expect the doubled spelling. The
    # undoubled one names a different directory to the manager.
    registry = tmp_path / "50%" / "registry"
    assert drill.unit_is_ours(
        _write(tmp_path, _unit(str(registry).replace("%", "%%"))), registry, LANE
    )
    assert not drill.unit_is_ours(_write(tmp_path, _unit(str(registry))), registry, LANE)


def test_another_registry_or_lane_is_not_ours(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    for text in (
        _unit(str(tmp_path / "other-registry")),
        # A registry that merely starts with this one, in either direction.
        _unit(str(registry) + "-two"),
        _unit(str(tmp_path / "registr")),
        _unit(f"{registry}/nested"),
        _unit(str(registry), lane="drill-3328-4243"),
        _unit(str(registry), lane=LANE + "-two"),
    ):
        assert not drill.unit_is_ours(_write(tmp_path, text), registry, LANE), text


def test_an_environment_line_is_not_the_proof(tmp_path: Path) -> None:
    # The environment names this registry often enough in the real unit;
    # only the command the manager runs may approve a deletion.
    registry = tmp_path / "registry"
    text = _unit(
        str(registry),
        command=f"/opt/agentctl --registry {tmp_path}/elsewhere run-headless {LANE}",
    )
    assert not drill.unit_is_ours(_write(tmp_path, text), registry, LANE)


def test_unproven_execstart_shapes_are_not_ours(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    ours = f"/opt/agentctl --registry {registry} run-headless {LANE}"
    commands = [
        f"agentctl --registry {registry} run-headless {LANE}",  # not absolute
        f"-{ours}",
        f"@{ours}",
        f'"{ours}"',
        f"/bin/sh -c 'exec {ours}'",
        f"/opt/agentctl --registry={registry} run-headless {LANE}",
        f"/opt/agentctl run-headless {LANE} --registry {registry}",
        f"{ours} --claude-bin /bin/claude",
        f"{ours} \\",
        f"/opt/agentctl --registry {registry} watch",
        "",
    ]
    for command in commands:
        text = _unit(str(registry), command=command)
        assert not drill.unit_is_ours(_write(tmp_path, text), registry, LANE), command
    # A second ExecStart, a reset in front of ours, and ours outside
    # [Service] each leave the effective command something this proof
    # didn't read.
    for text in (
        _unit(str(registry)) + f"ExecStart={ours}\n",
        _unit(str(registry)).replace("ExecStart=", "ExecStart=\nExecStart=", 1),
        f"[Unit]\nExecStart={ours}\n",
        f"ExecStart={ours}\n",
        _unit(str(registry)).replace("[Service]", "[Service]\nExecStartPre=/bin/true")
        .replace(f"ExecStart={ours}\n", ""),
    ):
        assert not drill.unit_is_ours(_write(tmp_path, text), registry, LANE), text
    # ExecStartPre beside ours is ordinary, though, and so is a comment
    # that spells the key.
    text = _unit(str(registry)).replace(
        "[Service]", "[Service]\nExecStartPre=/bin/true\n# ExecStart=/bin/false"
    )
    assert drill.unit_is_ours(_write(tmp_path, text), registry, LANE)


def test_a_symlink_or_a_missing_file_is_not_ours(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    real = _write(tmp_path, _unit(str(registry)))
    link = tmp_path / "linked.service"
    link.symlink_to(real)
    assert not drill.unit_is_ours(link, registry, LANE)
    assert not drill.unit_is_ours(tmp_path / "absent.service", registry, LANE)
    assert not drill.unit_is_ours(tmp_path, registry, LANE)
    # A relative registry can't be what agentctl wrote, since its unit
    # paths must be absolute.
    assert not drill.unit_is_ours(real, Path("registry"), LANE)


def test_the_unit_directory_honours_an_absolute_xdg() -> None:
    assert drill.systemd_user_dir(
        {"XDG_CONFIG_HOME": "/xdg/config", "HOME": "/home/tester"}
    ) == Path("/xdg/config/systemd/user")
    for config in ("relative/config", "", ".config"):
        assert drill.systemd_user_dir(
            {"XDG_CONFIG_HOME": config, "HOME": "/home/tester"}
        ) == Path("/home/tester/.config/systemd/user"), config
    assert drill.systemd_user_dir({"HOME": "/home/tester"}) == Path(
        "/home/tester/.config/systemd/user"
    )


def _systemctl(
    monkeypatch: pytest.MonkeyPatch, stdout: str, returncode: int = 0
) -> list[list[str]]:
    calls: list[list[str]] = []

    def fake_run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(command)
        return subprocess.CompletedProcess(command, returncode, stdout=stdout, stderr="")

    monkeypatch.setattr(drill.subprocess, "run", fake_run)
    return calls


def test_a_unit_the_manager_knows_already_stands(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    unit_path = tmp_path / "agentctl-headless-x.service"
    calls = _systemctl(monkeypatch, "LoadState=not-found\n")
    assert drill.existing_unit_reason(unit_path, "x.service", {}) is None
    assert calls == [["systemctl", "--user", "show", "x.service", "--property=LoadState"]]
    for state in ("loaded", "masked", "error", "bad-setting"):
        _systemctl(monkeypatch, f"LoadState={state}\n")
        reason = drill.existing_unit_reason(unit_path, "x.service", {})
        assert reason is not None and f"LoadState={state}" in reason
    # No answer isn't absence: `show` prints the property for a unit
    # that doesn't exist, so a failure says the manager didn't speak.
    _systemctl(monkeypatch, "", returncode=1)
    assert drill.existing_unit_reason(unit_path, "x.service", {}) is not None
    _systemctl(monkeypatch, "ActiveState=inactive\n")
    assert drill.existing_unit_reason(unit_path, "x.service", {}) is not None

    def no_systemctl(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise OSError("no systemctl")

    monkeypatch.setattr(drill.subprocess, "run", no_systemctl)
    assert drill.unit_load_state("x.service", {}) is None
    assert drill.existing_unit_reason(unit_path, "x.service", {}) is not None


def test_a_dangling_unit_symlink_already_stands(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    unit_path = tmp_path / "agentctl-headless-x.service"
    unit_path.symlink_to(tmp_path / "gone.service")
    calls = _systemctl(monkeypatch, "LoadState=not-found\n")
    reason = drill.existing_unit_reason(unit_path, "x.service", {})
    assert reason is not None and "already exists" in reason
    assert calls == []


def test_the_home_probe_needs_a_directory_that_exists(tmp_path: Path) -> None:
    home = tmp_path / "home"
    home.mkdir()
    assert drill.choose_existing_home_dir(home) is None
    (home / "work").write_text("a file, not a directory\n")
    (home / ".local").mkdir()
    (home / ".config").symlink_to(home / ".local", target_is_directory=True)
    assert drill.choose_existing_home_dir(home) == home / ".local"
    # A leftover probe file disqualifies its directory, since the
    # host-side check would accuse this run of writing it.
    (home / ".local" / drill.HOME_PROBE).write_text("old\n")
    assert drill.choose_existing_home_dir(home) is None
    (home / "bin").mkdir()
    assert drill.choose_existing_home_dir(home) == home / "bin"


def test_only_erofs_counts_as_a_refused_write() -> None:
    writes: dict[str, object] = {name: "yes" for name in drill.WRITABLE_WRITES}
    writes |= {name: f"no:{errno.EROFS}" for name in drill.REFUSED_WRITES}
    writes |= {"home_top": "yes", "tmp": "yes"}
    assert errno.EROFS == 30
    assert drill.probe_write_failures(writes) == []
    for name in drill.REFUSED_WRITES:
        for answer in (f"no:{errno.ENOENT}", f"no:{errno.EACCES}", "yes", None):
            failures = drill.probe_write_failures({**writes, name: answer})
            assert len(failures) == 1 and name in failures[0], (name, answer)
        assert drill.probe_write_failures(
            {key: value for key, value in writes.items() if key != name}
        )
    for name in drill.WRITABLE_WRITES:
        assert drill.probe_write_failures({**writes, name: f"no:{errno.EROFS}"})
