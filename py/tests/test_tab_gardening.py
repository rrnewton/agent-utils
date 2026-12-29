"""Tab-gardening status mirror (#2878): fake systemctl, fixture health."""

import json
import os
import stat
import time
from pathlib import Path

import pytest

from agentctl import tab_gardening
from agentctl.tab_gardening import (
    OFF_WARNING,
    ordinary_tab_hygiene_status,
    tab_hygiene_status,
)


def _fake_systemctl(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    keeper: bool = False,
    timer: bool = False,
    registry: Path | None = None,
    timer_failed: bool = False,
    timer_started: bool = True,
    keeper_state_dir: Path | None = None,
    keeper_enabled: bool = False,
    timer_enabled: bool = False,
    keeper_token: str | None = None,
) -> None:
    script = tmp_path / "systemctl"
    keeper_active = keeper_token if keeper_token is not None else (
        "active" if keeper else "inactive"
    )
    timer_active = "active" if timer else "inactive"
    keeper_boot = "enabled" if keeper_enabled else "disabled"
    timer_boot = "enabled" if timer_enabled else "disabled"
    result = "exit-code" if timer_failed else "success"
    started = "2026-12-08 00:00:00 UTC" if timer_started else ""
    state_dir = f" --state-dir {keeper_state_dir}" if keeper_state_dir else ""
    script.write_text(
        "#!/bin/sh\n"
        'if [ "$2" = "is-active" ]; then\n'
        f'  case "$3" in agent-watch.service) echo {keeper_active};; *) echo {timer_active};; esac\n'
        "  exit 0\n"
        "fi\n"
        'if [ "$2" = "is-enabled" ]; then\n'
        f'  case "$3" in agent-watch.service) echo {keeper_boot};; *) echo {timer_boot};; esac\n'
        "  exit 0\n"
        "fi\n"
        'if [ "$2" = "show" ] && [ "$3" = "agent-watch.service" ]; then\n'
        f'  echo "ExecStart={{ path=/bin/agentctl ; argv[]=/bin/agentctl --registry {registry} watch{state_dir} ; }}"\n'
        "  exit 0\n"
        "fi\n"
        f'echo "Result={result}"\n'
        'echo "ExecMainStatus=0"\n'
        f'echo "ExecMainStartTimestamp={started}"\n'
    )
    script.chmod(script.stat().st_mode | stat.S_IEXEC)
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(script))
    monkeypatch.delenv("AGENTCTL_TEST_HARNESS", raising=False)


def _registry(tmp_path: Path) -> Path:
    registry = tmp_path / ".agentctl"
    registry.mkdir()
    return registry


def test_no_runner_is_off_with_the_enable_fix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert status["via"] == "none"
    assert status["fix"] == "agentctl tabs enable"
    assert status["detail"] == "no keeper or timer is active"
    assert OFF_WARNING.endswith("agentctl tabs enable` to turn it on")


def test_healthy_keeper_is_on_via_watch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    state = tmp_path / "state"
    monkeypatch.setenv("XDG_STATE_HOME", str(state))
    health = state / "agentctl" / "watch" / "health.json"
    health.parent.mkdir(parents=True)
    boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    health.write_text(json.dumps({
        "checked_at": time.time(),
        "boot_id": boot,
        "duties": {"tab_hygiene": True},
        "ok": True,
        "closed_bare_shells": ["w1:p9"],
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "watch"
    assert status["unit"] == "agent-watch.service"
    last_pass = status["last_pass"]
    assert isinstance(last_pass, dict)
    assert last_pass["closed_bare_shells"] == 1
    assert status["fix"] is None


def test_pin_is_pinned_off_with_its_reason(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    (registry / "tab-hygiene.pin").write_text("manual layout\n")
    status = tab_hygiene_status(registry)
    assert status["state"] == "pinned-off"
    assert status["pin_reason"] == "manual layout"
    assert status["fix"] is None


def test_duty_off_in_watch_json(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    (registry / "watch.json").write_text(json.dumps({
        "schema": "agentctl-watch/v1",
        "duties": {"tab_hygiene": False},
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert status["via"] == "watch"
    assert status["duty_tab_hygiene"] is False


def test_missing_systemctl_is_silent_until_somebody_asks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # #3402: no systemctl means no probe is even attempted, list and
    # status carry no object, and whoever asks about gardening itself
    # still gets the missing tool named, in the Rust edition's words
    # and without the absent program's path. A pin is a fact about
    # this registry, so it still speaks on the same host (the
    # foreground watch has its own test below).
    registry = _registry(tmp_path)
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(tmp_path / "absent-systemctl"))
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))

    def forbidden(argv: list[str]) -> tuple[int | None, str, str]:
        raise AssertionError(f"an absent systemctl was probed: {argv}")

    monkeypatch.setattr(tab_gardening, "_run", forbidden)
    status = tab_hygiene_status(registry)
    assert status["state"] == "unknown"
    assert status["via"] == "none"
    assert status["detail"] == (
        "systemctl is not installed, so no systemd runner can be probed"
    )
    assert status["fix"] is None
    assert ordinary_tab_hygiene_status(registry) is None
    (registry / "tab-hygiene.pin").write_text("manual layout\n")
    pinned = ordinary_tab_hygiene_status(registry)
    assert pinned is not None
    assert (pinned["state"], pinned["via"]) == ("pinned-off", "none")
    assert pinned["pin_reason"] == "manual layout"
    assert os.path.basename(str(registry)) == ".agentctl"


def test_a_failing_systemctl_is_probed_and_keeps_its_object(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The other half of #3402: a systemctl that's there and failing
    # isn't an absent tool. The shim records every invocation, so the
    # probes really happen, and the ordinary object names the failure
    # a person may need to see.
    registry = _registry(tmp_path)
    log = tmp_path / "systemctl.log"
    script = tmp_path / "systemctl"
    script.write_text(
        "#!/bin/sh\n"
        f'printf "%s\\n" "$*" >> {log}\n'
        "echo 'Failed to connect to bus: No such file or directory' >&2\n"
        "exit 1\n"
    )
    script.chmod(0o700)
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(script))
    monkeypatch.delenv("AGENTCTL_TEST_HARNESS", raising=False)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    status = ordinary_tab_hygiene_status(registry)
    assert status is not None
    assert (status["state"], status["via"]) == ("unknown", "none")
    assert status["detail"] == (
        "the keeper unit cannot be probed: "
        "Failed to connect to bus: No such file or directory"
    )
    probes = log.read_text().splitlines()
    assert len(probes) == 4, probes
    assert {line.split()[1] for line in probes} == {"is-active", "is-enabled"}


def _boot() -> str:
    return Path("/proc/sys/kernel/random/boot_id").read_text().strip()


def _timer_state(registry: Path, *, boot: str, checked_at: float) -> None:
    (registry / "tab-hygiene.json").write_text(json.dumps({
        "schema": "agentctl-tab-hygiene/v1",
        "checked_at": checked_at,
        "boot_id": boot,
        "closed_bare_shells": [],
    }))


def test_timer_same_boot_fresh_pass_is_on(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, timer=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot=_boot(), checked_at=time.time())
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "timer"


def test_timer_other_boot_pass_counts_as_never_ran(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(
        tmp_path, monkeypatch, timer=True, registry=registry, timer_started=False
    )
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot="other-boot", checked_at=time.time())
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert "another boot" in str(status["detail"])


def test_timer_failed_and_stale_passes_are_off(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot=_boot(), checked_at=time.time())
    _fake_systemctl(
        tmp_path, monkeypatch, timer=True, registry=registry, timer_failed=True
    )
    assert tab_hygiene_status(registry)["state"] == "off"
    _fake_systemctl(tmp_path, monkeypatch, timer=True, registry=registry)
    _timer_state(registry, boot=_boot(), checked_at=time.time() - 10_000)
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert "stale" in str(status["detail"])


def test_timer_unreadable_duty_is_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, timer=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot=_boot(), checked_at=time.time())
    (registry / "watch.json").write_text(
        json.dumps({"schema": "agentctl-watch/v1", "duties": {"bogus": True}})
    )
    status = tab_hygiene_status(registry)
    assert status["state"] == "unknown"
    assert status["duty_tab_hygiene"] is None


def test_both_runners_active_is_on_via_watch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(
        tmp_path, monkeypatch, keeper=True, timer=True, registry=registry
    )
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot=_boot(), checked_at=time.time())
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "watch"
    # Status surfaces the conflict problem and its remedy (#2878 M3).
    assert "both the keeper and the timer are active" in str(status["detail"])
    assert "exactly one runner" in str(status["detail"])
    assert "disable one runner" in str(status["fix"])
    # The keeper is the judged runner and names no pass without a
    # health file; the conflicting timer's pass is not borrowed.
    assert status["last_pass"] is None


def test_stale_health_and_boolean_checked_at_are_off(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    state = tmp_path / "state"
    monkeypatch.setenv("XDG_STATE_HOME", str(state))
    health = state / "agentctl" / "watch" / "health.json"
    health.parent.mkdir(parents=True)
    health.write_text(json.dumps({
        "checked_at": time.time() - 10_000,
        "boot_id": _boot(),
        "duties": {"tab_hygiene": True},
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert "stale" in str(status["detail"])
    health.write_text(json.dumps({
        "checked_at": True,
        "boot_id": _boot(),
        "duties": {"tab_hygiene": True},
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert status["detail"] == "the watch health file names no pass time"
    assert status["last_pass"] is None


def test_invalid_configs_the_rust_loader_rejects_are_unknown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    invalid = [
        ("watch.json", {"schema": "agentctl-watch/v1", "duties": {"tab_hygiene": "yes"}}),
        ("watch.json", {"schema": "agentctl-watch/v1", "surprise": 1}),
        ("watch.json", {"duties": {"tab_hygiene": True}}),
        ("restore.json", {"schema": "agentctl-restore/v1", "units": "agent-watch.service"}),
        ("restore.json", {"schema": "agentctl-restore/v1", "units": ["not a unit"]}),
        ("restore.json", {"schema": "agentctl-restore/v1", "early_units": "x.service"}),
        ("restore.json", {"schema": "agentctl-restore/v1", "early_units": ["not a unit"]}),
        ("restore.json", {"schema": "agentctl-restore/v1", "coordinator": "Bad Name"}),
        ("restore.json", {"units": []}),
        # #3083: a named source-age bound is positive seconds, in either file.
        ("watch.json", {"schema": "agentctl-watch/v1",
                        "daily_turnover_source_max_age_seconds": 0}),
        ("watch.json", {"schema": "agentctl-watch/v1",
                        "daily_turnover_source_max_age_seconds": True}),
        ("restore.json", {"schema": "agentctl-restore/v1",
                          "daily_turnover_source_max_age_seconds": 0}),
        ("restore.json", {"schema": "agentctl-restore/v1",
                          "daily_turnover_source_max_age_seconds": "86400"}),
    ]
    for name, document in invalid:
        for other in ("watch.json", "restore.json"):
            (registry / other).unlink(missing_ok=True)
        (registry / name).write_text(json.dumps(document))
        status = tab_hygiene_status(registry)
        assert status["state"] == "unknown", (name, document, status)
        assert status["duty_tab_hygiene"] is None
    # A watch key in both files refuses, as load_for_watch does.
    (registry / "watch.json").write_text(json.dumps({
        "schema": "agentctl-watch/v1",
        "timers": [{"unit": "tick.timer", "max_age_seconds": 60}],
    }))
    (registry / "restore.json").write_text(json.dumps({
        "schema": "agentctl-restore/v1",
        "timers": [{"unit": "tick.timer", "max_age_seconds": 60}],
    }))
    assert tab_hygiene_status(registry)["state"] == "unknown"
    # The bound itself is a known watch key (#3083), not a surprise:
    # this edition refuses watch whole, but its duty reading stands.
    (registry / "restore.json").unlink()
    (registry / "watch.json").write_text(json.dumps({
        "schema": "agentctl-watch/v1",
        "daily_turnover_source_max_age_seconds": 86400,
    }))
    assert tab_hygiene_status(registry)["duty_tab_hygiene"] is True


def test_status_reads_health_from_the_keepers_state_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    custom = tmp_path / "custom-watch"
    custom.mkdir()
    (custom / "health.json").write_text(json.dumps({
        "checked_at": time.time(),
        "boot_id": _boot(),
        "duties": {"tab_hygiene": True},
        "closed_bare_shells": [],
    }))
    _fake_systemctl(
        tmp_path, monkeypatch, keeper=True, registry=registry,
        keeper_state_dir=custom,
    )
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    assert tab_hygiene_status(registry)["state"] == "on"


def test_relative_xdg_state_home_falls_back_to_home(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", "relative/state")
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    health = tmp_path / "home" / ".local" / "state" / "agentctl" / "watch" / "health.json"
    health.parent.mkdir(parents=True)
    health.write_text(json.dumps({
        "checked_at": time.time(),
        "boot_id": _boot(),
        "duties": {"tab_hygiene": True},
        "closed_bare_shells": [],
    }))
    assert tab_hygiene_status(registry)["state"] == "on"


def _healthy_keeper(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    state = tmp_path / "state"
    monkeypatch.setenv("XDG_STATE_HOME", str(state))
    health = state / "agentctl" / "watch" / "health.json"
    health.parent.mkdir(parents=True)
    health.write_text(json.dumps({
        "checked_at": time.time(),
        "boot_id": _boot(),
        "duties": {"tab_hygiene": True},
        "closed_bare_shells": [],
    }))


def test_boot_both_keeper_surfaces_timer_boot_presence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Healthy keeper beside a boot-enabled timer (#2878 M3): on,
    # but the detail carries the boot problem and the fix names
    # the enable that clears it — never identical to clean.
    registry = _registry(tmp_path)
    _fake_systemctl(
        tmp_path, monkeypatch, keeper=True, registry=registry, timer_enabled=True
    )
    _healthy_keeper(tmp_path, monkeypatch)
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "watch"
    assert "enabled for boot" in str(status["detail"])
    assert status["fix"] == "agentctl tabs enable"
    # Clean keeper: no boot presence, fix null, plain detail.
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    clean = tab_hygiene_status(registry)
    assert clean["fix"] is None
    assert clean["detail"] != status["detail"]


def test_boot_both_timer_surfaces_keeper_boot_presence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Timer gardens beside a restore-listed keeper: the fix names
    # `tabs enable --timer`, which clears the keeper's listing.
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, timer=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot=_boot(), checked_at=time.time())
    (registry / "restore.json").write_text(json.dumps({
        "schema": "agentctl-restore/v1",
        "units": ["agent-watch.service"],
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "timer"
    assert "enabled for boot" in str(status["detail"])
    assert status["fix"] == "agentctl tabs enable --timer"
    # A systemd-enabled keeper serving this registry is the same
    # boot presence without the restore listing.
    (registry / "restore.json").unlink()
    _fake_systemctl(
        tmp_path, monkeypatch, timer=True, registry=registry, keeper_enabled=True
    )
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["fix"] == "agentctl tabs enable --timer"


def test_timer_pass_with_no_boot_id_counts_when_fresh(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A pass naming no boot counts when fresh, as health does
    # (#2878 M2); the Rust verdict covers this, the mirror must too.
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, timer=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    (registry / "tab-hygiene.json").write_text(json.dumps({
        "schema": "agentctl-tab-hygiene/v1",
        "checked_at": time.time(),
        "closed_bare_shells": [],
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "timer"


def test_scheduled_c1_controls_are_rejected_like_rust(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # C1 controls (U+0080-U+009F) are Cc controls the Rust loader
    # rejects via is_control; the mirror rejects them too, so the
    # duty reads unknown with a keeper active.
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))

    def scheduled(command: list[str], environment: dict[str, str]) -> None:
        (registry / "restore.json").write_text(json.dumps({
            "schema": "agentctl-restore/v1",
            "scheduled": [{
                "name": "nightly",
                "on_calendar": "daily",
                "command": command,
                "environment": environment,
            }],
        }))

    scheduled(["/bin/true", "plain"], {"MODE": "plain"})
    assert tab_hygiene_status(registry)["duty_tab_hygiene"] is True
    scheduled(["/bin/true", "bad\u0085arg"], {"MODE": "plain"})
    status = tab_hygiene_status(registry)
    assert status["state"] == "unknown", status
    assert status["duty_tab_hygiene"] is None
    scheduled(["/bin/true"], {"MODE": "bad\u009fvalue"})
    status = tab_hygiene_status(registry)
    assert status["state"] == "unknown", status
    assert status["duty_tab_hygiene"] is None


def test_early_keeper_is_boot_present(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # #1975: the Python mirror validates early_units and reads it
    # for boot presence, as the Rust detection does.
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, timer=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _timer_state(registry, boot=_boot(), checked_at=time.time())
    (registry / "restore.json").write_text(json.dumps({
        "schema": "agentctl-restore/v1",
        "early_units": ["agent-watch.service"],
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "on", status
    assert status["via"] == "timer"
    assert "enabled for boot" in str(status["detail"])
    assert status["fix"] == "agentctl tabs enable --timer"
    assert status["duty_tab_hygiene"] is True


def _foreground_record(registry: Path, *, pid: int | None = None, start: str | None = None,
                       boot: str | None = None, checked_at: float | None = None) -> None:
    """A foreground-runner record (#3208) naming this live test process."""
    me = os.getpid()
    own_start = Path(f"/proc/{me}/stat").read_text().rpartition(")")[2].split()[19]
    (registry / "tab-hygiene-foreground.json").write_text(json.dumps({
        "schema": "agentctl-tab-hygiene-foreground/v1",
        "pid": me if pid is None else pid,
        "pid_start": own_start if start is None else start,
        "boot_id": _boot() if boot is None else boot,
        "checked_at": time.time() - 30 if checked_at is None else checked_at,
        "interval_seconds": 60.0,
    }))


def test_foreground_runner_without_systemctl(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3208 tab-gardening-foreground-runner: a live, fresh, same-boot
    foreground watch is on with no systemctl; each broken record is off
    with the foreground fix."""
    registry = _registry(tmp_path)
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(tmp_path / "absent"))
    monkeypatch.delenv("AGENTCTL_TEST_HARNESS", raising=False)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    _foreground_record(registry)
    status = tab_hygiene_status(registry)
    assert (status["state"], status["via"], status["unit"]) == ("on", "foreground", None), status
    assert status["fix"] is None
    # A foreground watch keeps the ordinary object on a host with no
    # systemctl (#3402); only the absent tool alone is silence.
    assert ordinary_tab_hygiene_status(registry) == status
    for kwargs, expect in (
        ({"checked_at": time.time() - 1000}, "stale"),
        ({"start": "1"}, "another process"),
        ({"boot": "other-boot"}, "another boot"),
        ({"pid": 2**22 + 12345}, "no longer running"),
    ):
        _foreground_record(registry, **kwargs)
        status = tab_hygiene_status(registry)
        assert (status["state"], status["via"]) == ("off", "foreground"), status
        assert expect in str(status["detail"]), status
        assert "Hosts without systemd" in str(status["fix"])


def test_foreground_beside_the_keeper_is_a_conflict(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    _healthy_keeper(tmp_path, monkeypatch)
    _foreground_record(registry)
    status = tab_hygiene_status(registry)
    assert (status["state"], status["via"]) == ("on", "watch"), status
    assert "exactly one runner" in str(status["detail"])
    assert "stop one runner" in str(status["fix"])


def test_deactivating_keeper_names_itself(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # `deactivating` is unrecognised, so it stays unknown in both
    # editions and no automatic timer installs beside a keeper
    # that's shutting down; the detail names the token instead of
    # claiming systemctl couldn't run.
    registry = _registry(tmp_path)
    _fake_systemctl(
        tmp_path, monkeypatch, registry=registry, keeper_token="deactivating"
    )
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    status = tab_hygiene_status(registry)
    assert (status["state"], status["via"]) == ("unknown", "none"), status
    assert status["detail"] == (
        "the keeper unit cannot be probed: the unit is deactivating"
    ), status
    assert status["fix"] is None
