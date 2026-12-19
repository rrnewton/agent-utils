"""Tests for the disk-image slot representation and the slot sandbox.

Pure tests always run. Tests that need a real mount (``sudo -n`` or FUSE) or a
systemd user manager skip with the reason when the host cannot provide it; the
end-to-end lifecycle exercise is ``wrkslots/tests/e2e_images.sh``.
"""

from __future__ import annotations

import argparse
import dataclasses
import errno
import json
import os
import re
import shutil
import subprocess
import sys
from collections.abc import Callable, Iterator
from pathlib import Path

import pytest

from wrkslots import cli, imagecmd, sandbox, slotimage


def _init_args(**overrides: object) -> argparse.Namespace:
    values: dict[str, object] = {
        "slot_representation": None,
        "image_ceiling_gib": None,
        "image_backend": None,
    }
    values.update(overrides)
    return argparse.Namespace(**values)


def test_new_project_defaults_to_images(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("WRKSLOTS_INIT_REPRESENTATION", raising=False)
    representation, image = cli._init_representation(_init_args(), tmp_path / ".wrkslots.yml")
    assert representation == "image"
    assert image is None


def test_existing_project_keeps_worktrees_when_key_absent(tmp_path: Path) -> None:
    config = tmp_path / ".wrkslots.yml"
    config.write_text(json.dumps({"schema": 2}), encoding="utf-8")
    representation, _image = cli._init_representation(_init_args(), config)
    assert representation == "worktree"


def test_explicit_flag_wins_and_image_options_merge(tmp_path: Path) -> None:
    config = tmp_path / ".wrkslots.yml"
    config.write_text(json.dumps({"image": {"backend": "fuse"}}), encoding="utf-8")
    representation, image = cli._init_representation(
        _init_args(slot_representation="image", image_ceiling_gib=7), config
    )
    assert representation == "image"
    assert image == {"backend": "fuse", "ceiling_bytes": 7 * cli.GIB}


def test_worktree_representation_is_omitted_from_payload() -> None:
    payload = cli._config_payload("worktrees/slots", "m", "origin", "refs/remotes/origin/main", 60, "t.py")
    assert "slot_representation" not in payload
    image_payload = cli._config_payload(
        "worktrees/slots", "m", "origin", "refs/remotes/origin/main", 60, "t.py",
        slot_representation="image",
    )
    assert image_payload["slot_representation"] == "image"
    assert cli._canonical_config_payload({**payload, "slot_representation": "worktree"}) == payload


def test_image_settings_validation() -> None:
    assert cli._parse_image_settings({}) == slotimage.ImageSettings()
    parsed = cli._parse_image_settings({"image": {"ceiling_bytes": 2 * cli.GIB, "backend": "fuse"}})
    assert parsed.ceiling_bytes == 2 * cli.GIB and parsed.backend == "fuse"
    with pytest.raises(cli.StateError):
        cli._parse_image_settings({"image": {"backend": "loopback"}})
    with pytest.raises(cli.StateError):
        cli._parse_image_settings({"image": {"surprise": 1}})
    with pytest.raises(cli.StateError):
        cli._parse_slot_representation({"slot_representation": "zfs"})


def test_sandbox_settings_validation() -> None:
    settings = sandbox.settings_from_obj(
        {
            "isolation": "root",
            "home": "hidden",
            "home_expose": ["bin"],
            "read_write": ["/var/x/$USER", "~/scratch"],
            "env": {"A_B": "~/x"},
            "limits": {"memory_max": "32G"},
        }
    )
    assert settings.isolation == "root" and settings.home == "hidden"
    assert settings.home_expose == ("bin",) and settings.limits.memory_max == "32G"
    assert settings.limits.tasks_max == sandbox.DEFAULT_TASKS_MAX
    for bad, fragment in (
        ({"home": "rw"}, "home must be"),
        ({"home": "none"}, "hidden with home_expose"),
        ({"isolation": "namespace"}, "renamed userns"),
        ({"home_expose": ["../escape"]}, "without '..'"),
        ({"home_shared": ["/abs"]}, "relative"),
        ({"home_private_files": [".config/x"]}, "top-level"),
        ({"outputs": ["."]}, "relative"),
        ({"read_write": ["relative/path"]}, "absolute"),
        ({"env": {"1BAD": "x"}}, "invalid variable name"),
        ({"env": ["A=1"]}, "object"),
        ({"tmp_size": "lots"}, "tmp_size"),
        ({"limits": {"memory_max": "lots"}}, "32G"),
        ({"limits": {"tasks_max": 0}}, "positive"),
        ({"limits": {"surprise": 1}}, "unknown keys: surprise"),
        ({"memory_max": "32G"}, "now limits.memory_max"),
        ({"home_writable": [".cache"]}, "now home_private"),
        ({"unknown": 1}, "unknown keys: unknown"),
    ):
        with pytest.raises(sandbox.SandboxError, match=re.escape(fragment)):
            sandbox.settings_from_obj(bad)


def test_default_sandbox_section_spells_out_every_key() -> None:
    section = sandbox.default_config_obj()
    assert list(section) == list(sandbox.SETTING_KEYS)
    assert section["limits"] == {
        key: (
            []
            if key == "slot_cpu_quotas"
            else getattr(sandbox.SandboxLimits(), key)
        )
        for key in sandbox.LIMIT_KEYS
    }
    assert sandbox.settings_from_obj(section) == sandbox.SandboxSettings()
    assert sandbox.settings_from_obj({}) == sandbox.SandboxSettings()
    assert section["isolation"] == "userns" and section["home"] == "ro"
    shared = section["home_shared"]
    assert isinstance(shared, list) and ".local/share/muse" in shared
    assert section["home_private_files"] == [".claude.json"]
    # Package caches are shared; the rest of ~/.cargo (bin, config.toml) stays read-only.
    assert ".cargo/registry" in shared and ".cargo/git" in shared
    assert ".cargo" not in shared and ".cargo/bin" not in shared
    # agy gets its own store only; the rest of ~/.gemini stays read-only.
    assert ".gemini/antigravity-cli" in shared and ".gemini" not in shared
    assert section["outputs"] == ["ai_docs", "experiments"]
    assert section["env"] == {} and section["tmp_size"] == "16G"
    json.dumps(section)


def test_merge_defaults_adds_only_missing_keys() -> None:
    existing: dict[str, object] = {"home": "hidden", "env": {"A": "1"}, "limits": {"memory_max": "8G"}}
    merged, added = sandbox.merge_defaults(existing)
    assert merged["home"] == "hidden" and merged["env"] == {"A": "1"}
    default_limits = sandbox.default_config_obj()["limits"]
    assert isinstance(default_limits, dict)
    assert merged["limits"] == {**default_limits, "memory_max": "8G"}
    assert "home" not in added and "env" not in added and "limits.memory_max" not in added
    assert "isolation" in added and "limits.cpu_quota" in added
    again, added_again = sandbox.merge_defaults(merged)
    assert again == merged and added_again == []
    with pytest.raises(sandbox.SandboxError):
        sandbox.merge_defaults({"legacy": True})


def test_init_writes_the_full_sandbox_section_only_for_new_projects(tmp_path: Path) -> None:
    config = tmp_path / ".wrkslots.yml"
    assert cli._init_sandbox_section(config) == sandbox.default_config_obj()
    config.write_text(json.dumps({"schema": 2}), encoding="utf-8")
    assert cli._init_sandbox_section(config) is None
    config.write_text(json.dumps({"sandbox": {"home": "hidden"}}), encoding="utf-8")
    assert cli._init_sandbox_section(config) == {"home": "hidden"}
    payload = cli._config_payload(
        "worktrees/slots", "m", "origin", "refs/remotes/origin/main", 60, "t.py",
        sandbox_section=sandbox.default_config_obj(),
    )
    assert payload["sandbox"] == sandbox.default_config_obj()



def test_init_sandbox_isolation_sets_the_new_projects_box(tmp_path: Path) -> None:
    project = tmp_path / "project"
    project.mkdir()
    liveness = project / "liveness.py"
    liveness.write_text("#!/bin/sh\nexit 2\n", encoding="utf-8")
    liveness.chmod(0o755)
    environment = {
        **os.environ,
        "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
        "WRKSLOTS_INIT_REPRESENTATION": "worktree",
    }

    def init(*extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-m", "wrkslots", "--machine", "testhost", "init", str(project),
             "--liveness-command", "liveness.py", *extra],
            cwd=project, capture_output=True, text=True, timeout=120, env=environment, check=False,
        )

    first = init("--sandbox-isolation", "cgroup")
    assert first.returncode == 0, first.stderr
    section = cli._read_config(project / ".wrkslots.yml")["sandbox"]
    assert isinstance(section, dict)
    assert section == {**sandbox.default_config_obj(), "isolation": "cgroup"}
    assert init("--sandbox-isolation", "cgroup").returncode == 0
    changed = init("--sandbox-isolation", "root")
    assert changed.returncode != 0
    assert "already has different configuration" in changed.stderr

def test_expand_path_knows_only_home_and_user() -> None:
    home, user = "/h/u", "u"
    assert sandbox.expand_path("~", home, user) == "/h/u"
    assert sandbox.expand_path("~/x", home, user) == "/h/u/x"
    assert sandbox.expand_path("/var/c/$USER/x", home, user) == "/var/c/u/x"
    assert sandbox.expand_path("/var/c/${USER}/x", home, user) == "/var/c/u/x"
    assert sandbox.expand_path("$HOME/y", home, user) == "/h/u/y"
    assert sandbox.expand_path("/var/$USERNAME", home, user) == "/var/$USERNAME"
    assert sandbox.expand_path("/a/~b", home, user) == "/a/~b"


def _fake_home(base: Path) -> Path:
    home = base / "home"
    for directory in (".config/gh", ".config/muse", ".local/bin", ".ssh", ".cache", "bin", "work"):
        (home / directory).mkdir(parents=True)
    (home / ".config/gh/hosts.yml").write_text("token: secret\n", encoding="utf-8")
    (home / ".config/gh/config.yml").write_text("editor: vi\n", encoding="utf-8")
    (home / ".local/bin/tool").write_text("#!/bin/sh\necho tool\n", encoding="utf-8")
    (home / ".local/bin/tool").chmod(0o755)
    (home / ".ssh/id_x").write_text("private\n", encoding="utf-8")
    (home / ".netrc").write_text("machine x password y\n", encoding="utf-8")
    (home / ".claude.json").write_text('{"seeded": true}\n', encoding="utf-8")
    (home / ".profile").write_text("# profile\n", encoding="utf-8")
    (home / "link").symlink_to("work")
    return home


def _view(base: Path) -> sandbox.SlotView:
    return sandbox.SlotView(
        slot="s1",
        slot_type="agent",
        slot_path=base / "slot",
        state_directory=base / "state",
        git_directories=(base / "repo.git",),
        control_directory=base / "control",
        representation="worktree",
        project_root=base / "project",
    )


class _FakeSystemctl:
    """A fake ``systemctl --user`` for the slice-limit retry tests (#1765)."""

    def __init__(self, failures: list[str]) -> None:
        self.failures = list(failures)
        self.set_property_calls = 0
        self.TimeoutExpired = subprocess.TimeoutExpired

    def run(self, argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        if "show" in argv:
            return subprocess.CompletedProcess(argv, 0, "LoadState=loaded\n", "")
        if "set-property" in argv:
            self.set_property_calls += 1
            if self.failures:
                return subprocess.CompletedProcess(argv, 1, "", self.failures.pop(0))
            return subprocess.CompletedProcess(argv, 0, "", "")
        return subprocess.CompletedProcess(argv, 0, "", "")


def test_slice_limits_retry_a_transient_manager_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake = _FakeSystemctl(["Failed to set properties: Connection timed out"])
    monkeypatch.setattr(sandbox, "subprocess", fake)
    applied = sandbox.apply_slice_limits(
        _view(tmp_path), sandbox.SandboxLimits(tasks_max=256)
    )
    assert fake.set_property_calls == 2
    assert any("TasksMax=256" in line for line in applied)
    assert "retrying limits on" in capsys.readouterr().err


def test_slice_limits_permanent_manager_error_fails_at_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake = _FakeSystemctl(["Failed to set properties: Invalid property TasksMax"])
    monkeypatch.setattr(sandbox, "subprocess", fake)
    with pytest.raises(sandbox.SandboxError, match="Invalid property"):
        sandbox.apply_slice_limits(_view(tmp_path), sandbox.SandboxLimits(tasks_max=256))
    assert fake.set_property_calls == 1


def test_slice_limits_transient_until_the_backstop_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake = _FakeSystemctl(["org.freedesktop.DBus.Error.NoReply"] * 1000000)
    monkeypatch.setattr(sandbox, "subprocess", fake)
    monkeypatch.setattr(sandbox, "_SLICE_LIMIT_BACKSTOP_SECONDS", 2.0)
    sleeps: list[float] = []
    monkeypatch.setattr("time.sleep", sleeps.append)
    monkeypatch.setattr("random.uniform", lambda _a, _b: 0.0)
    with pytest.raises(sandbox.SandboxError, match=r"after \d+ tries: .*NoReply"):
        sandbox.apply_slice_limits(_view(tmp_path), sandbox.SandboxLimits(tasks_max=256))
    assert fake.set_property_calls > 1
    # Backoff via the fake clock: 0.25 s doubling to the 5 s cap (#1765).
    assert sleeps[:5] == [0.25, 0.5, 1.0, 2.0, 4.0]
    assert max(sleeps) <= 5.0


def test_build_spec_layers_home_and_binds_blessed_paths(tmp_path: Path) -> None:
    home = _fake_home(tmp_path)
    for directory in ("slot", "repo.git", "control", "project/ai_docs"):
        (tmp_path / directory).mkdir(parents=True)
    view = _view(tmp_path)
    spec = sandbox.build_spec(view, sandbox.SandboxSettings(), home, tmp_path / "slot")
    binds = spec["binds"]
    assert isinstance(binds, list)
    targets = [target for _source, target in binds]
    # Shared paths are bound onto themselves, nested ones included; missing ones are skipped.
    assert [str(home / ".config/muse")] * 2 in binds
    assert str(home / ".claude") not in targets
    for path in ("slot", "repo.git", "project/ai_docs"):
        assert str(tmp_path / path) in targets
    # The control directory is never writable from a box; other slots' state is masked.
    assert str(tmp_path / "control") not in targets
    assert spec["read_only"][0] == str(tmp_path / "control")  # type: ignore[index]
    assert str(tmp_path / "control" / "slot-state") in spec["masks"]  # type: ignore[operator]
    assert str(tmp_path / "control" / "slot-images") in spec["masks"]  # type: ignore[operator]
    assert str(tmp_path / "project/experiments") not in targets  # missing output: skipped
    # Every real top-level entry is bound read-only over the layer, .config and
    # .local included; private directories and private files are not.
    home_binds = spec["home_binds"]
    assert isinstance(home_binds, list)
    assert {".config", ".local", ".ssh", "bin", "work", ".netrc", ".profile"} <= set(home_binds)
    assert ".cache" not in home_binds and ".claude.json" not in home_binds and "link" not in home_binds
    masks = spec["masks"]
    assert isinstance(masks, list)
    assert str(home / ".ssh") in masks and str(home / ".config/gh/hosts.yml") in masks
    assert spec["home_layer"] == str(tmp_path / "state" / "home")
    hidden = sandbox.build_spec(view, sandbox.SandboxSettings(home="hidden"), home, tmp_path / "slot")
    assert hidden["home_binds"] == ["bin", ".local/bin"]


def test_build_spec_eden_masks_shared_state_and_binds_alias(tmp_path: Path) -> None:
    home = _fake_home(tmp_path)
    (home / "local" / ".eden" / "clients").mkdir(parents=True)
    (tmp_path / "slot" / "checkout").mkdir(parents=True)
    (tmp_path / "slot" / ".eden-state").mkdir()
    (tmp_path / "backing" / ".hg").mkdir(parents=True)
    (tmp_path / "other" / ".eden-state").mkdir(parents=True)
    for directory in ("repo.git", "control", "project/ai_docs"):
        (tmp_path / directory).mkdir(parents=True, exist_ok=True)
    view = dataclasses.replace(
        _view(tmp_path),
        eden_checkout=tmp_path / "slot" / "checkout",
        eden_backing=tmp_path / "backing",
        eden_hidden=(tmp_path / "other" / ".eden-state",),
        checkout_alias=Path("/tmp/alias-checkout"),
    )
    spec = sandbox.build_spec(view, sandbox.SandboxSettings(), home, tmp_path / "slot" / "checkout")
    masks = spec["masks"]
    assert isinstance(masks, list)
    # The shared host Eden config dir, other slots' state and the host
    # backing store are masked; this slot's own state is not.
    assert str(home / "local" / ".eden") in masks
    assert str(tmp_path / "other" / ".eden-state") in masks
    assert str(tmp_path / "backing") in masks
    assert str(tmp_path / "slot" / ".eden-state") not in masks
    assert spec["eden_root_cover"] is True
    binds = spec["binds"]
    assert isinstance(binds, list)
    assert [str(tmp_path / "slot" / "checkout"), "/tmp/alias-checkout"] in binds


def test_build_spec_plain_view_has_no_eden_cover_or_masks(tmp_path: Path) -> None:
    home = _fake_home(tmp_path)
    for directory in ("slot", "repo.git", "control", "project/ai_docs"):
        (tmp_path / directory).mkdir(parents=True)
    spec = sandbox.build_spec(_view(tmp_path), sandbox.SandboxSettings(), home, tmp_path / "slot")
    assert spec["eden_root_cover"] is False
    plain_masks = spec["masks"]
    assert isinstance(plain_masks, list)
    assert not any(str(path).endswith("local/.eden") for path in plain_masks)


def test_build_spec_alias_missing_host_mount_point_refuses(tmp_path: Path) -> None:
    home = _fake_home(tmp_path)
    (tmp_path / "slot" / "checkout").mkdir(parents=True)
    view = dataclasses.replace(
        _view(tmp_path),
        eden_checkout=tmp_path / "slot" / "checkout",
        checkout_alias=Path("/wrkslots-alias-missing"),
    )
    with pytest.raises(sandbox.SandboxError, match=r"sudo mkdir /wrkslots-alias-missing"):
        sandbox.build_spec(view, sandbox.SandboxSettings(), home, tmp_path / "slot" / "checkout")
    relative = dataclasses.replace(view, checkout_alias=Path("relative-alias"))
    with pytest.raises(sandbox.SandboxError, match="absolute"):
        sandbox.build_spec(relative, sandbox.SandboxSettings(), home, tmp_path / "slot" / "checkout")


def test_prepare_state_builds_the_layer_without_touching_home(tmp_path: Path) -> None:
    home = _fake_home(tmp_path)
    before = sorted(str(path.relative_to(home)) for path in home.rglob("*"))
    view = _view(tmp_path)
    sandbox.prepare_state(view, sandbox.SandboxSettings(), home)
    layer = tmp_path / "state" / "home"
    assert (layer / ".config").is_dir() and not any((layer / ".config").iterdir())
    assert (layer / ".profile").is_file() and (layer / ".profile").stat().st_size == 0
    assert os.readlink(layer / "link") == "work"
    assert json.loads((layer / ".claude.json").read_text(encoding="utf-8")) == {"seeded": True}
    assert (layer / ".cache").is_dir() and (layer / ".buck").is_dir()
    (layer / ".claude.json").write_text("{}", encoding="utf-8")
    sandbox.prepare_state(view, sandbox.SandboxSettings(), home)
    assert (layer / ".claude.json").read_text(encoding="utf-8") == "{}"  # seeded once
    # Switching to hidden removes the ro placeholders and links it created,
    # but never content the agent wrote.
    (layer / ".profile").write_text("agent content", encoding="utf-8")
    sandbox.prepare_state(view, sandbox.SandboxSettings(home="hidden"), home)
    assert not (layer / ".config" / "gh").exists() and (layer / ".config" / "muse").is_dir()
    assert not os.path.lexists(layer / "link") and not (layer / "work").exists()
    assert (layer / ".profile").read_text(encoding="utf-8") == "agent content"
    assert (layer / "bin").is_dir() and (layer / ".local" / "bin").is_dir()
    assert sorted(str(path.relative_to(home)) for path in home.rglob("*")) == before


def test_child_environment(tmp_path: Path) -> None:
    view = _view(tmp_path)
    environ = {"HOME": "/h/u", "PATH": "/bin", "TMPDIR": "/var/tmp/x", "INVOCATION_ID": "1", "TMP": "/t"}
    settings = sandbox.SandboxSettings(env=(("CONF", "~/.conf"),))
    boxed = sandbox.child_environment(view, settings, environ)
    assert boxed["TMPDIR"] == "/tmp" and "TMP" not in boxed and "INVOCATION_ID" not in boxed
    assert boxed["CONF"] == "/h/u/.conf" and boxed["WRKSLOTS_SANDBOX"] == "userns"
    assert boxed["WRKSLOTS_SLOT_REPRESENTATION"] == "worktree"
    limited = sandbox.child_environment(view, dataclasses.replace(settings, isolation="cgroup"), environ)
    assert limited["TMPDIR"] == "/var/tmp/x" and limited["TMP"] == "/t"


def test_slot_slices_nest_under_the_callers_slice(tmp_path: Path) -> None:
    cgroup = tmp_path / "cgroup"
    cgroup.write_text(
        "0::/user.slice/user-1.slice/user@1.service/jail.slice/agent-7.scope\n", encoding="utf-8"
    )
    assert sandbox.parent_slice(cgroup) == "jail.slice"
    assert sandbox.root_slice("jail.slice") == "jail-wrkslots.slice"
    if shutil.which("systemd-escape") is None:
        pytest.skip("systemd-escape is not installed")
    assert sandbox.slice_name("agent", "kvm-foo", "jail.slice") == "jail-wrkslots-kvm\\x2dfoo.slice"
    cgroup.write_text("0::/user.slice/user-1.slice/user@1.service/app.scope\n", encoding="utf-8")
    assert sandbox.parent_slice(cgroup) is None
    assert sandbox.slice_name("validate", "v1", "x.slice").startswith("x-wrkslots-validate")


def test_host_handoff_retries_remote_peer_disconnect_once(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = 0

    def flaky(argv: object, *, timeout: float = 120.0) -> str:
        nonlocal calls
        calls += 1
        if calls == 1:
            raise slotimage.ImageError("systemd-run exited 1: Remote peer disconnected")
        return "ran\n"

    monkeypatch.setattr(slotimage, "_via_user_manager", lambda anchor=None: True)
    monkeypatch.setattr(slotimage, "_user_manager_argv", lambda argv: list(argv))
    monkeypatch.setattr(slotimage, "_run", flaky)
    assert slotimage._run_on_host(["/bin/true"]) == "ran\n"
    assert calls == 2


def test_host_handoff_reports_remote_peer_disconnect_after_retry(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = 0

    def broken(argv: object, *, timeout: float = 120.0) -> str:
        nonlocal calls
        calls += 1
        raise slotimage.ImageError("systemd-run exited 1: Remote peer disconnected")

    monkeypatch.setattr(slotimage, "_via_user_manager", lambda anchor=None: True)
    monkeypatch.setattr(slotimage, "_user_manager_argv", lambda argv: list(argv))
    monkeypatch.setattr(slotimage, "_run", broken)
    with pytest.raises(slotimage.ImageError) as caught:
        slotimage._run_on_host(["/bin/true"])
    assert calls == 2
    assert "nothing was changed" in str(caught.value)


def test_host_handoff_retry_shares_one_deadline(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3187: a clipped allowance can't be spent twice.

    A peer unmount arrives here with whatever its removal budget
    had left.  Giving the retry that full timeout again would let
    a first attempt that hangs for nearly all of it before
    disconnecting nearly double the locked hold, and the budget
    would only learn about it afterwards.
    """

    clock = [0.0]
    seen: list[float] = []

    def slow_then_fine(argv: object, *, timeout: float = 120.0) -> str:
        seen.append(timeout)
        if len(seen) == 1:
            clock[0] += 6.5
            raise slotimage.ImageError("systemd-run exited 1: Remote peer disconnected")
        return "ran\n"

    monkeypatch.setattr(slotimage, "_wall_now", lambda: clock[0])
    monkeypatch.setattr(slotimage, "_via_user_manager", lambda anchor=None: True)
    monkeypatch.setattr(slotimage, "_user_manager_argv", lambda argv: list(argv))
    monkeypatch.setattr(slotimage, "_run", slow_then_fine)
    assert slotimage._run_on_host(["umount", "/x"], timeout=7.0) == "ran\n"
    assert seen == [7.0, 0.5]

    # An allowance the first attempt spent outright starts no
    # second attempt at all, and says why.
    seen.clear()
    clock[0] = 0.0

    def slower(argv: object, *, timeout: float = 120.0) -> str:
        seen.append(timeout)
        clock[0] += 7.5
        raise slotimage.ImageError("systemd-run exited 1: Remote peer disconnected")

    monkeypatch.setattr(slotimage, "_run", slower)
    with pytest.raises(slotimage.ImageError) as caught:
        slotimage._run_on_host(["umount", "/x"], timeout=7.0)
    assert seen == [7.0]
    assert "timed out after 7 seconds" in str(caught.value)
    assert "disconnected first" in str(caught.value)


def test_owned_mount_lines_are_excluded_from_use_evidence(monkeypatch: pytest.MonkeyPatch) -> None:
    # Owned lines are keyed by mount point and device (MAJOR:MINOR), never by a
    # rendered source path, and only a whole-file-system mount (root "/") counts.
    line = "1 2 0:1 / /p/worktrees/slots/s1 rw - fuse.ext4 /p/slot.img rw"
    other = "3 2 0:2 / /p/worktrees/slots/s1/bind rw - ext4 /dev/sda1 rw"
    monkeypatch.setattr(
        cli, "_OWNED_REPRESENTATION_MOUNTS", frozenset({(Path("/p/worktrees/slots/s1"), "0:1")})
    )
    parsed = cli._parse_mountinfo_paths(f"{line}\n{other}\n", "test")
    assert [str(path) for path, _raw in parsed] == ["/", "/p/worktrees/slots/s1/bind", "/dev/sda1"]
    assert cli._is_owned_image_root(Path("/p/worktrees/slots/s1"))
    assert not cli._is_owned_image_root(Path("/p/worktrees/slots/s2"))


def _backend_or_skip() -> str:
    try:
        return slotimage.resolve_backend("auto")
    except slotimage.ImageError as exc:
        pytest.skip(f"no slot image backend on this host: {exc}")


# #1599 image-fuse-otrunc: ``auto`` already prefers the kernel backend, so a
# resolved ``fuse`` means passwordless sudo was unavailable here (the local
# sudo guard, or no passwordless sudo in a gate, where the guard is off) or
# fuse was forced. If that fuse2fs ignores O_TRUNC, provision correctly
# refuses a fresh image and there is no safe real backend to exercise: the
# real-mount tests below assert that named refusal left nothing behind, then
# skip by name. The same lifecycle and mid-mount teardown logic runs on every
# host against a fake truncate-honouring host
# (test_fake_host_image_lifecycle_relocate_and_destroy and
# test_fake_host_test_failing_mid_mount_is_released_by_teardown).
_OTRUNC_REFUSAL = "ignores O_TRUNC"


@pytest.mark.timeout(1800)
def test_image_lifecycle_relocate_and_destroy(tmp_path: Path) -> None:
    backend = _backend_or_skip()
    control = tmp_path / "control"
    (control / "slots").mkdir(parents=True)
    location = control / "slots" / "s1"
    slotimage.register_layout(control, lambda _slot_type, slot: control / "slots" / slot)
    try:
        image = slotimage.provision(
            control, "agent", "s1", location,
            slotimage.ImageSettings(ceiling_bytes=2 * cli.GIB, backend=backend),
        )
    except slotimage.ImageError as exc:
        if backend != "fuse" or _OTRUNC_REFUSAL not in str(exc):
            raise
        # The refusal itself is the product working; a failed undo or any
        # residue still fails here rather than skipping.
        assert "it was unmounted again" in str(exc)
        assert slotimage.load(control, "agent", "s1") is None
        assert not slotimage.image_directory(control, "agent", "s1").exists()
        assert not location.exists()
        pytest.skip(f"real image lifecycle coverage lost: no safe image backend: {exc}")
    try:
        assert slotimage.is_mounted(image.slot_image, location)
        assert os.listdir(location) == []
        assert sorted(os.listdir(image.state_mount)) == ["home"]
        # Sparse: the image costs far less than its ceiling.
        assert os.stat(image.slot_image).st_blocks * 512 < 256 * 1024 * 1024
        (location / "kept").write_text("x", encoding="utf-8")
        (location / "deleted").write_text("y", encoding="utf-8")
        (location / "deleted").unlink()
        with pytest.raises(slotimage.ImageError):
            slotimage.destroy(image)
        moved = slotimage.relocate(image, control / "slots" / ".s1.fenced")
        assert not location.exists()
        # A file deleted just before the move must not reappear afterwards.
        assert os.listdir(moved.location) == ["kept"]
        assert slotimage.image_for_location(control, moved.location) == moved
        (moved.location / "kept").unlink()
        slotimage.destroy(moved)
        assert not moved.location.exists() and not moved.directory.exists()
    finally:
        for leftover in slotimage.all_images(control):
            slotimage.destroy(leftover, allow_content=True)


_MID_MOUNT_FAILURE = """
from pathlib import Path

from wrkslots import cli, slotimage


def test_fails_after_both_images_are_mounted(tmp_path: Path) -> None:
    control = tmp_path / "control"
    (control / "slots").mkdir(parents=True)
    slotimage.register_layout(control, lambda _slot_type, slot: control / "slots" / slot)
    original = slotimage._prepare_fresh_root

    def fail_on_the_state_image(image_file, mount_point, anchor=None):
        if mount_point.name == slotimage.STATE_MOUNT_NAME:
            raise RuntimeError("forced failure mid-mount")
        return original(image_file, mount_point, anchor)

    slotimage._prepare_fresh_root = fail_on_the_state_image
    slotimage.provision(
        control, "agent", "s1", control / "slots" / "s1",
        slotimage.ImageSettings(ceiling_bytes=2 * cli.GIB, backend="{backend}"),
    )
"""


@pytest.mark.timeout(1800)
def test_a_test_failing_mid_mount_leaves_no_mount_or_loop_device(tmp_path: Path) -> None:
    """#1064 test-temp-and-mount-leaks: the teardown releases what a failed test mounted.

    The inner test fails inside provisioning, after both images are mounted and
    before anything could clean them up, so only the teardown hook can.
    """

    from wrkslots.tests import image_teardown

    backend = _backend_or_skip()
    inner = tmp_path / "test_mid_mount_failure.py"
    inner.write_text(_MID_MOUNT_FAILURE.replace("{backend}", backend), encoding="utf-8")
    basetemp = tmp_path / "inner-base"
    result = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider",
         "-p", "wrkslots.tests.image_teardown", "--basetemp", str(basetemp), str(inner)],
        cwd=tmp_path,
        env={**os.environ, "PYTHONPATH": str(Path(__file__).resolve().parents[2])},
        capture_output=True,
        text=True,
        check=False,
        timeout=300,
    )
    output = result.stdout + result.stderr
    assert result.returncode == 1, output
    if backend == "fuse" and _OTRUNC_REFUSAL in output:
        # Provision refused the fresh slot image before the state image (and
        # so the forced failure) was reached. The undo must be complete --
        # no images, no mount -- or this fails instead of skipping.
        assert "1 failed" in output and "it was unmounted again" in output, output
        assert sorted(basetemp.rglob("*.img")) == [], output
        assert image_teardown.mounts_under(basetemp) == []
        pytest.skip(
            "real mid-mount teardown coverage lost: no safe image backend "
            f"(fuse2fs {_OTRUNC_REFUSAL}, #1599 image-fuse-otrunc)"
        )
    assert "forced failure mid-mount" in output
    assert "1 failed" in output and "error" not in output.splitlines()[-1], output
    images = sorted(basetemp.rglob("*.img"))
    assert [image.name for image in images] == ["slot.img", "state.img"], output
    assert image_teardown.mounts_under(basetemp) == []
    for image in images:
        assert slotimage.still_attached(image) == ()


def test_teardown_unmounts_only_recorded_images_under_the_test_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Deepest first, state and slot images alike; foreign mounts are reported, never touched."""

    from wrkslots.tests import image_teardown

    control = tmp_path / "project" / "worktrees"
    directory = control / "slot-images" / "agent" / "slot01"
    directory.mkdir(parents=True)
    location = control / "slot01"
    location.mkdir()
    (directory / slotimage.RECORD_NAME).write_text(json.dumps({"location": str(location)}), encoding="utf-8")
    foreign = tmp_path / "foreign"
    elsewhere = tmp_path.parent / "elsewhere"
    table = [
        slotimage.MountEntry(elsewhere, "ext4", "/dev/loop7"),
        slotimage.MountEntry(location, "ext4", "/dev/loop1"),
        slotimage.MountEntry(directory / slotimage.STATE_MOUNT_NAME, "ext4", "/dev/loop2"),
        slotimage.MountEntry(foreign, "tmpfs", "tmpfs"),
    ]
    released: list[tuple[str, Path]] = []

    def fake_unmount(image_file: Path, mount_point: Path) -> list[str]:
        released.append((image_file.name, mount_point))
        table[:] = [entry for entry in table if entry.mount_point != mount_point]
        return []

    monkeypatch.setattr(slotimage, "verification_table", lambda: list(table))
    monkeypatch.setattr(slotimage, "unmount", fake_unmount)

    problems = image_teardown.release_images_under(tmp_path)

    assert released == [
        ("state.img", directory / slotimage.STATE_MOUNT_NAME),
        ("slot.img", location),
    ]
    assert problems == [f"{foreign} is still mounted (tmpfs from tmpfs)"]
    assert [entry.mount_point for entry in table] == [elsewhere, foreign]


class _FakeFuseUnmount:
    """A fake host for ``slotimage.unmount``'s FUSE branch (#2965).

    The mount table is a list the fake ``fusermount`` edits the way the real
    one edits the kernel's: a successful attempt drops the entry, a busy
    plain attempt raises and leaves it. Everything else the branch consults
    (the server list, the exit wait, ``fstrim``) answers inertly, so the
    tests judge the fallback logic and the mount-state read-back alone.
    """

    def __init__(
        self,
        tmp_path: Path,
        *,
        plain_ok: bool,
        lazy_ok: bool,
        eperm: bool = False,
        eperm_manager_ok: bool = True,
    ) -> None:
        self.image = tmp_path / "slot.img"
        self.image.write_bytes(b"")
        self.mount_point = tmp_path / "mnt"
        self.mount_point.mkdir()
        self.table = [
            slotimage.MountEntry(self.mount_point, "fuse.ext4", str(self.image))
        ]
        self.plain_ok = plain_ok
        self.lazy_ok = lazy_ok
        # A direct fusermount refused EPERM (no_new_privs stripped its
        # setuid privilege); the user-manager retry may still succeed.
        self.eperm = eperm
        self.eperm_manager_ok = eperm_manager_ok
        self.calls: list[list[str]] = []
        self.servers: list[int] = []
        # Seconds a server needs to exit; None means it never does. The
        # fake exit wait honors it against the timeout it is given, so a
        # test can pin which wait (the lazy detach's 10 s, the plain
        # path's 120 s) the unmount actually used.
        self.servers_exit_after: float | None = 0.0
        self.exit_waits: list[float] = []
        self.wait_timeouts: list[float] = []
        self.released_copies: list[Path] = []

    def _wait_for_exit(self, pids: list[int], timeout: float) -> bool:
        self.exit_waits.append(timeout)
        if not pids:
            return True
        if self.servers_exit_after is not None and timeout >= self.servers_exit_after:
            self.servers = [pid for pid in self.servers if pid not in pids]
            return True
        return False

    def install(self, monkeypatch: pytest.MonkeyPatch) -> None:
        monkeypatch.setattr(slotimage, "verification_table", lambda: list(self.table))
        monkeypatch.setattr(slotimage, "_run_on_host", self._run_on_host)
        monkeypatch.setattr(slotimage, "_run", self._run)
        monkeypatch.setattr(
            slotimage,
            "_user_manager_argv",
            lambda argv: ["systemd-run", "--user", "--", *argv],
        )
        real_which = shutil.which
        monkeypatch.setattr(
            "shutil.which",
            lambda name: "/usr/bin/systemd-run" if name == "systemd-run" else real_which(name),
        )
        monkeypatch.setattr(slotimage, "_fuse_servers", lambda _image: list(self.servers))
        monkeypatch.setattr(slotimage, "_wait_for_exit", self._wait_for_exit)
        monkeypatch.setattr(slotimage, "_via_user_manager", lambda _anchor=None: False)
        real_wait_until = slotimage._wait_until

        def recording_wait_until(condition: Callable[[], bool], timeout: float) -> bool:
            self.wait_timeouts.append(timeout)
            if self.eperm and timeout == 60:
                # The fake mount never leaves on its own in EPERM mode,
                # so the grace wait's outcome is known at once.
                return condition()
            return real_wait_until(condition, timeout)

        monkeypatch.setattr(slotimage, "_wait_until", recording_wait_until)
        monkeypatch.setattr(
            slotimage,
            "release_mount_point_copies",
            lambda mount_point, _anchor=None: self.released_copies.append(mount_point),
        )

        class _StubSubprocess:
            """Only ``fstrim`` runs through ``subprocess`` in this branch."""

            TimeoutExpired = subprocess.TimeoutExpired

            @staticmethod
            def run(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
                return subprocess.CompletedProcess(args=[], returncode=1)

        monkeypatch.setattr(slotimage, "subprocess", _StubSubprocess)

    def _run(self, argv: list[str], *, timeout: float = 120.0, **_kwargs: object) -> str:
        """The user-manager retry route: ``argv`` carries the systemd-run prefix."""
        del timeout
        self.calls.append(list(argv))
        if not self.eperm_manager_ok:
            raise slotimage.ImageError(
                "systemd-run exited 1: fusermount: failed to unmount: Operation not permitted"
            )
        self.table.clear()
        return ""

    def _run_on_host(
        self, argv: list[str], *, anchor: Path | None = None, timeout: float = 120.0
    ) -> str:
        del anchor, timeout
        self.calls.append(list(argv))
        if self.eperm:
            raise slotimage.ImageError(
                "fusermount exited 1: fusermount: failed to unmount "
                f"{self.mount_point}: Operation not permitted"
            )
        if "-uz" in argv:
            if not self.lazy_ok:
                raise slotimage.ImageError(
                    "fusermount exited 1: lazy detach busy refusal"
                )
        elif not self.plain_ok:
            raise slotimage.ImageError(
                "fusermount exited 1: plain unmount busy (Device or resource busy)"
            )
        self.table.clear()
        return ""

    @property
    def flags(self) -> list[str]:
        return [call[1] for call in self.calls]


def _fake_fuse_unmount(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    plain_ok: bool,
    lazy_ok: bool,
    eperm: bool = False,
    eperm_manager_ok: bool = True,
) -> _FakeFuseUnmount:
    fake = _FakeFuseUnmount(
        tmp_path,
        plain_ok=plain_ok,
        lazy_ok=lazy_ok,
        eperm=eperm,
        eperm_manager_ok=eperm_manager_ok,
    )
    fake.install(monkeypatch)
    return fake


def test_fuse_unmount_falls_back_to_lazy_detach_when_busy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2965: a busy plain unmount detaches lazily; the table read-back decides."""

    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=False, lazy_ok=True)

    assert slotimage.unmount(fake.image, fake.mount_point) == []

    assert fake.flags == ["-u", "-uz"]
    assert fake.calls[0][2] == str(fake.mount_point)
    assert slotimage.mount_state(fake.image, fake.mount_point)[0] == "absent"
    assert not slotimage.is_mounted(fake.image, fake.mount_point)
    # The plain refusal reported busy, so the fallback was reached
    # after one immediate read-back, without polling the 60 s grace
    # wait a timed-out call keeps (the busy fake cases once cost that
    # wait each). The later 60 s read-back returns at once: its
    # condition already holds.
    assert fake.wait_timeouts[0] == 0


def test_fuse_unmount_eperm_retries_through_the_user_manager(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2965: a no_new_privs caller gets EPERM from setuid fusermount.

    The direct attempt is refused "Operation not permitted" even for
    the caller's own mount; the same attempt through the user manager
    (whose children carry no seal) unmounts, and the table read-back
    decides success as usual.
    """

    fake = _fake_fuse_unmount(
        tmp_path, monkeypatch, plain_ok=True, lazy_ok=True, eperm=True
    )

    assert slotimage.unmount(fake.image, fake.mount_point) == []

    assert fake.calls[0][1] == "-u"
    assert fake.calls[1][:3] == ["systemd-run", "--user", "--"]
    assert fake.calls[1][4] == "-u"
    assert slotimage.mount_state(fake.image, fake.mount_point)[0] == "absent"


def test_fuse_unmount_eperm_manager_failure_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """When the user-manager retry is refused too, the unmount refuses.

    Both attempts report EPERM, so the lazy fallback is reached and
    refused the same way; nothing pretends the mount is gone.
    """

    fake = _fake_fuse_unmount(
        tmp_path,
        monkeypatch,
        plain_ok=True,
        lazy_ok=True,
        eperm=True,
        eperm_manager_ok=False,
    )

    with pytest.raises(slotimage.ImageError) as caught:
        slotimage.unmount(fake.image, fake.mount_point)

    assert "Operation not permitted" in str(caught.value)
    assert slotimage.mount_state(fake.image, fake.mount_point)[0] == "fuse"


def test_fuse_unmount_plain_success_never_detaches_lazily(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=True, lazy_ok=True)

    assert slotimage.unmount(fake.image, fake.mount_point) == []

    assert fake.flags == ["-u"]
    assert slotimage.mount_state(fake.image, fake.mount_point)[0] == "absent"


def test_fuse_unmount_refuses_when_the_lazy_detach_also_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=False, lazy_ok=False)

    with pytest.raises(slotimage.ImageError) as caught:
        slotimage.unmount(fake.image, fake.mount_point)

    # Both failures are named, with their distinct texts: the refusal
    # must not read as one attempt's error alone.
    assert "plain unmount busy" in str(caught.value)
    assert "lazy detach busy refusal" in str(caught.value)
    assert "lazy-detach fallback failed too" in str(caught.value)
    assert fake.flags == ["-u", "-uz"]
    assert fake.wait_timeouts == [0, 0]
    assert slotimage.mount_state(fake.image, fake.mount_point)[0] == "fuse"


def test_fuse_unmount_of_an_absent_mount_is_a_noop(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Teardown may unmount unconditionally: already-unmounted is success."""

    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=True, lazy_ok=True)
    fake.table.clear()

    assert slotimage.unmount(fake.image, fake.mount_point) == []

    assert fake.calls == []


def test_fuse_unmount_lazy_detach_succeeds_while_the_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """After a lazy detach the server serves its readers on; the mount is gone.

    Success is the table's read-back, not the server's exit: ``mount``
    refuses a remount while the server lives, so nothing races its flush.
    """

    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=False, lazy_ok=True)
    fake.servers = [4242]
    fake.servers_exit_after = None

    assert slotimage.unmount(fake.image, fake.mount_point) == []

    assert fake.flags == ["-u", "-uz"]
    assert fake.released_copies == [fake.mount_point]
    assert slotimage.mount_state(fake.image, fake.mount_point)[0] == "absent"
    # The lazy path's second exit wait is the short 10 s one, not the
    # plain path's 120 s: the server is expected to linger for its
    # readers, and the table read-back already decided success.
    assert fake.exit_waits == [10, 10]


def test_fuse_unmount_plain_success_waits_for_a_slow_server_exit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The fake exit wait honors its timeout: a server needing 30 s
    outlives the first 10 s wait, so the copies are released and the
    plain path's 120 s wait is what lets the unmount succeed."""

    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=True, lazy_ok=True)
    fake.servers = [4242]
    fake.servers_exit_after = 30.0

    assert slotimage.unmount(fake.image, fake.mount_point) == []

    assert fake.flags == ["-u"]
    assert fake.exit_waits == [10, 120]
    assert fake.released_copies == [fake.mount_point]
    assert fake.servers == []


class _FakeSlotHost:
    """A fake host holding one FUSE slot image whose unmount is busy (#2965).

    Both images are mounted in the fake table. The slot image's plain
    unmount reports busy, its lazy detach succeeds, and its fuse2fs
    lingers for the reader that held it -- the state every caller that
    would change, move, or delete the image must refuse in. The state
    image unmounts plainly. Everything else the lifecycle functions
    consult (loop attachments, the offline tools, remounts, mount-point
    renames) is inert or recorded, so the tests judge the quiescence
    refusal and what it left untouched.
    """

    def __init__(self, tmp_path: Path) -> None:
        directory = tmp_path / "slot-images" / "agent" / "s1"
        directory.mkdir(parents=True)
        location = tmp_path / "slots" / "s1"
        location.mkdir(parents=True)
        self.image = slotimage.SlotImage(
            directory=directory,
            slot="s1",
            slot_type="agent",
            location=location,
            ceiling_bytes=1024,
            state_ceiling_bytes=512,
            backend="fuse",
            created_at="2026-01-01T00:00:00+00:00",
            phase="ready",
        )
        self.image.slot_image.write_bytes(b"s" * 1024)
        self.image.state_image.write_bytes(b"t" * 512)
        self.image.state_mount.mkdir()
        slotimage._write_record(self.image)
        self.table = [
            slotimage.MountEntry(location, "fuse.ext4", str(self.image.slot_image)),
            slotimage.MountEntry(
                self.image.state_mount, "fuse.ext4", str(self.image.state_image)
            ),
        ]
        self.servers: dict[Path, list[int]] = {self.image.slot_image: [4242]}
        self.calls: list[list[str]] = []
        self.run_calls: list[list[str]] = []
        self.mount_calls: list[tuple[Path, Path]] = []
        self.renames: list[tuple[Path, Path]] = []

    def _run_on_host(
        self, argv: list[str], *, anchor: Path | None = None, timeout: float = 120.0
    ) -> str:
        del anchor, timeout
        self.calls.append(list(argv))
        mount_point = Path(argv[-1])
        if "-uz" not in argv and mount_point == self.image.location:
            raise slotimage.ImageError(
                "fusermount exited 1: plain unmount busy (Device or resource busy)"
            )
        self.table = [entry for entry in self.table if entry.mount_point != mount_point]
        return ""

    def install(self, monkeypatch: pytest.MonkeyPatch) -> None:
        monkeypatch.setattr(slotimage, "verification_table", lambda: list(self.table))
        monkeypatch.setattr(slotimage, "_run_on_host", self._run_on_host)
        monkeypatch.setattr(
            slotimage, "_fuse_servers", lambda image: list(self.servers.get(image, []))
        )
        monkeypatch.setattr(slotimage, "_wait_for_exit", lambda pids, _timeout: not pids)
        monkeypatch.setattr(slotimage, "_via_user_manager", lambda _anchor=None: False)
        monkeypatch.setattr(slotimage, "DISCARD_STALE_COPIES", set())
        monkeypatch.setattr(
            slotimage,
            "release_mount_point_copies",
            lambda _mount_point, _anchor=None: None,
        )
        monkeypatch.setattr(
            slotimage,
            "image_attachments",
            lambda image_file, mount_point=None, **_kwargs: slotimage.ImageAttachments(
                image_file, mount_point, (), None, ()
            ),
        )

        def recording_run(argv: list[str], **_kwargs: object) -> str:
            self.run_calls.append(list(argv))
            return ""

        monkeypatch.setattr(slotimage, "_run", recording_run)

        def recording_mount(
            image_file: Path, mount_point: Path, _preference: str, *, fresh: bool = False
        ) -> str:
            del fresh
            self.mount_calls.append((image_file, mount_point))
            return "fuse"

        monkeypatch.setattr(slotimage, "mount", recording_mount)

        def recording_rename(source: Path, destination: Path, _anchor: Path | None = None) -> None:
            self.renames.append((source, destination))

        monkeypatch.setattr(slotimage, "rename_mount_point", recording_rename)

        class _StubSubprocess:
            TimeoutExpired = subprocess.TimeoutExpired

            @staticmethod
            def run(*_args: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
                return subprocess.CompletedProcess(args=[], returncode=1)

        monkeypatch.setattr(slotimage, "subprocess", _StubSubprocess)

    @property
    def flags(self) -> list[str]:
        return [call[1] for call in self.calls]


def test_grow_refuses_before_truncate_while_the_fuse_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2965: a busy unmount's lingering server must not be resized under.

    The lazy detach succeeds and the mount leaves the table, but the
    server keeps its cached superblock; grow must refuse before the
    truncate and the offline tools, with the image bytes unchanged.
    """

    host = _FakeSlotHost(tmp_path)
    host.install(monkeypatch)
    before = host.image.slot_image.read_bytes()
    record_before = host.image.record_path.read_bytes()

    with pytest.raises(slotimage.ImageError, match="still serves"):
        slotimage.grow(host.image, 4096)

    assert host.flags == ["-u", "-uz"]
    assert host.image.slot_image.read_bytes() == before
    assert host.image.slot_image.stat().st_size == 1024
    assert host.run_calls == []
    assert host.image.record_path.read_bytes() == record_before


def test_grow_refuses_offline_while_a_server_lingers_unmounted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The offline guard itself sees the server: no mount, no loop
    device, but a fuse2fs from an earlier lazy detach still serves the
    image, so the truncate and tools are refused the same way."""

    host = _FakeSlotHost(tmp_path)
    host.install(monkeypatch)
    host.table.clear()
    before = host.image.slot_image.read_bytes()

    with pytest.raises(slotimage.ImageError, match="still serves"):
        slotimage.grow(host.image, 4096)

    assert host.calls == []
    assert host.image.slot_image.read_bytes() == before
    assert host.run_calls == []


def test_relocate_refuses_before_the_record_write_while_the_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2965: relocate must not half-move a slot whose remount would be
    refused. The refusal lands after the unmount and before the moved
    record: record and mount point stay where they were."""

    host = _FakeSlotHost(tmp_path)
    host.install(monkeypatch)
    record_before = host.image.record_path.read_bytes()
    destination = host.image.location.parent / "s1-moved"

    with pytest.raises(slotimage.ImageError, match="still serves"):
        slotimage.relocate(host.image, destination)

    assert host.flags == ["-u", "-uz"]
    assert host.image.record_path.read_bytes() == record_before
    assert host.image.location.is_dir()
    assert not destination.exists()
    assert host.renames == []
    assert host.mount_calls == []
    assert slotimage.mount_state(host.image.slot_image, host.image.location)[0] == "absent"


def test_destroy_refuses_before_unlink_while_the_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2965: destroy must not delete an image a lingering server still
    serves its readers from. Nothing is unlinked or removed."""

    host = _FakeSlotHost(tmp_path)
    host.install(monkeypatch)

    with pytest.raises(slotimage.ImageError, match="still serves"):
        slotimage.destroy(host.image)

    assert host.image.slot_image.exists()
    assert host.image.state_image.exists()
    assert host.image.record_path.exists()
    assert host.image.location.is_dir()
    assert host.image.state_mount.is_dir()
    assert host.image.directory.is_dir()


def test_discard_files_refuses_before_unlink_while_the_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2965: the convert path's discard gets the same quiescence guard
    as destroy, before any image is unlinked."""

    host = _FakeSlotHost(tmp_path)
    host.install(monkeypatch)

    with pytest.raises(slotimage.ImageError, match="still serves"):
        slotimage.discard_files(host.image)

    assert host.image.slot_image.exists()
    assert host.image.state_image.exists()
    assert host.image.record_path.exists()
    assert host.image.state_mount.is_dir()
    assert host.image.directory.is_dir()


def test_mount_refuses_while_a_fuse_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The pairing every refusal above relies on: after a lazy detach,
    ``mount`` refuses a remount while the old server still serves the
    image, so no second file system races its flush."""

    fake = _fake_fuse_unmount(tmp_path, monkeypatch, plain_ok=True, lazy_ok=True)
    fake.table.clear()
    fake.servers = [4242]
    monkeypatch.delenv("WRKSLOTS_IMAGE_BACKEND", raising=False)
    monkeypatch.setattr(slotimage, "fuse_available", lambda: True)
    fuse_mount_calls: list[tuple[Path, Path]] = []
    monkeypatch.setattr(
        slotimage,
        "_fuse_mount",
        lambda image_file, mount_point: fuse_mount_calls.append((image_file, mount_point)),
    )

    with pytest.raises(slotimage.ImageError, match="still serves"):
        slotimage.mount(fake.image, fake.mount_point, "fuse")

    assert fuse_mount_calls == []


def test_image_unmount_message_refuses_the_remount_claim_while_a_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """``image unmount`` must not promise the next command remounts a
    slot whose fuse2fs still serves a lingering reader: it says the
    remount is refused until the reader closes instead."""

    import contextlib

    host = _FakeSlotHost(tmp_path)
    monkeypatch.setattr(imagecmd, "_config", lambda _args, **_kwargs: object())
    monkeypatch.setattr(imagecmd, "_load_image", lambda _config, _type, _slot: host.image)
    monkeypatch.setattr(cli, "_mutation_locks", lambda _config, _wait: contextlib.nullcontext())
    monkeypatch.setattr(cli, "_assert_slot_unused", lambda _location: None)
    monkeypatch.setattr(cli, "_refresh_owned_mounts", lambda _config: None)
    monkeypatch.setattr(slotimage, "unmount", lambda _image, _point: [])
    monkeypatch.setattr(
        slotimage,
        "fuse_servers",
        lambda image_file: [4242] if image_file == host.image.slot_image else [],
    )
    args = argparse.Namespace(slot_type="agent", slot="s1", wait_lock=False)

    with pytest.raises(cli.Refusal) as caught:
        imagecmd._cmd_image_unmount(args)

    assert "still serves" in str(caught.value)
    assert "refuses to remount it until then" in str(caught.value)
    assert "the next wrkslots command remounts it" not in str(caught.value)


def test_convert_to_worktree_keep_original_refuses_while_a_server_lingers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The keep-original convert renames the image directory away after
    unmounting; a lingering server gets the same refusal as destroy and
    discard, before the rename, with the staging copy cleaned up."""

    host = _FakeSlotHost(tmp_path)
    monkeypatch.setattr(imagecmd, "_load_image", lambda _config, _type, _slot: host.image)
    monkeypatch.setattr(slotimage, "copy_tree", lambda _source, _destination: None)
    monkeypatch.setattr(slotimage, "unmount", lambda _image, _point: [])
    monkeypatch.setattr(
        slotimage,
        "fuse_servers",
        lambda image_file: [4242] if image_file == host.image.slot_image else [],
    )
    record = argparse.Namespace(slot_type="agent", slot="s1")

    with pytest.raises(cli.Refusal, match="still serves"):
        imagecmd._convert_to_worktree(
            object(), record, host.image.location, keep_original=True  # type: ignore[arg-type]
        )

    assert host.image.directory.is_dir()
    assert host.image.slot_image.exists()
    assert not list(host.image.directory.parent.glob(".s1.convert-*"))
    assert not list(host.image.directory.parent.glob(".s1.pre-worktree-image"))


@pytest.mark.timeout(600)
def test_fuse_unmount_with_an_open_reader_detaches_lazily(tmp_path: Path) -> None:
    """#2965 acceptance, on a real mount: an open reader cannot refuse teardown."""

    if not slotimage.fuse_available():
        pytest.skip("no fuse2fs or /dev/fuse on this host")
    # fusermount is setuid; under this suite's no-new-privs guard (#2685)
    # a direct fusermount runs unprivileged and the kernel refuses the
    # unmount outright, but unmount retries an EPERM refusal through the
    # user manager, whose children carry no seal (#2965) — so a sealed
    # process unmounts fine wherever the manager route exists. Skip only
    # when neither route can work: a slot's box (its mounts are private
    # to it, so it cannot mount a slot image at all), or a sealed
    # process with no reachable user manager.
    status = Path("/proc/self/status").read_text(encoding="utf-8")
    kind = slotimage.box_kind()
    manager_reachable = (
        shutil.which("systemd-run") is not None
        and subprocess.run(
            ["systemctl", "--user", "show-environment"],
            capture_output=True,
            check=False,
        ).returncode
        == 0
    )
    if kind == "slot" or (
        "NoNewPrivs:\t1" in status and kind != "coordinator" and not manager_reachable
    ):
        pytest.skip(
            "inside a slot box, or no-new-privs set with no reachable "
            "user manager: fusermount cannot unmount here"
        )
    image = tmp_path / "scratch.img"
    mount_point = tmp_path / "mnt"
    mount_point.mkdir()
    slotimage.make_image_file(image, 256 * 1024 * 1024)
    assert slotimage.mount(image, mount_point, "fuse") == "fuse"
    descriptor: int | None = None
    try:
        (mount_point / "kept.txt").write_text("held open\n", encoding="utf-8")
        descriptor = os.open(mount_point / "kept.txt", os.O_RDONLY)
        # The plain unmount this reader refuses is the fallback's trigger;
        # unmount must still succeed and report the image not mounted.
        assert slotimage.unmount(image, mount_point) == []
        assert slotimage.mount_state(image, mount_point)[0] == "absent"
        assert slotimage.mounted_backend(image, mount_point) is None
        # The detached file system stays live for the reader that held it.
        assert os.read(descriptor, 64) == b"held open\n"
    finally:
        if descriptor is not None:
            os.close(descriptor)
        if slotimage.is_mounted(image, mount_point):
            # Through slotimage.unmount, not a direct fusermount: the
            # direct call is the one no_new_privs refuses.
            try:
                slotimage.unmount(image, mount_point)
            except slotimage.ImageError:
                pass
    assert slotimage._wait_for_exit(slotimage._fuse_servers(image), 30)
    assert slotimage.mount_state(image, mount_point)[0] == "absent"


def _sandbox_host_or_skip(isolation: str) -> None:
    if shutil.which("systemd-run") is None or shutil.which("busctl") is None:
        pytest.skip("needs a systemd user manager")
    if subprocess.run(["systemctl", "--user", "show-environment"], capture_output=True, check=False).returncode:
        pytest.skip("the systemd user manager is not reachable")
    if isolation == "userns":
        if subprocess.run(["unshare", "-rm", "true"], capture_output=True, check=False).returncode:
            pytest.skip("unprivileged user and mount namespaces are unavailable")
    elif isolation == "root":
        if os.environ.get("WRKSLOTS_ALLOW_ROOT_TESTS") != "1":
            pytest.skip(
                "root coverage lost: root-isolation live tests "
                "not run; set WRKSLOTS_ALLOW_ROOT_TESTS=1 to run "
                "them"
            )
        if os.getuid() == 0 or shutil.which("sudo") is None:
            pytest.skip("isolation root needs a non-root user with sudo")
        if subprocess.run(["sudo", "-n", "true"], capture_output=True, check=False).returncode:
            pytest.skip("isolation root needs passwordless sudo")
        # Root mode takes the passwd home only (#1583): a hermetic
        # test HOME (as under dagrun) can never satisfy it.
        import pwd

        if Path.home() != Path(pwd.getpwuid(os.getuid()).pw_dir):
            pytest.skip("isolation root needs the passwd home, not a hermetic HOME")
        # Root live tests run only against the installed, root-owned
        # helper - never the agent-writable checkout copy (#1583).
        if (
            not sandbox._INSTALLED_HELPER.is_file()
            or sandbox._installed_helper_version(sandbox._INSTALLED_HELPER)
            != sandbox._HELPER_VERSION
        ):
            pytest.skip("isolation root live tests need the installed root helper")


@pytest.fixture
def box_base() -> Iterator[Path]:
    """A scratch directory OUTSIDE /tmp: the box replaces /tmp with a fresh tmpfs."""

    import tempfile

    root = Path("/var/tmp")
    if not root.is_dir() or not os.access(root, os.W_OK):
        pytest.skip("/var/tmp is not writable")
    base = Path(tempfile.mkdtemp(prefix="wrkslots-box-", dir=root))
    try:
        yield base
    finally:
        subprocess.run(["chmod", "-R", "u+w", str(base)], capture_output=True, check=False)
        shutil.rmtree(base, ignore_errors=True)


_PROBE = r"""
report() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
report tmpdir '[ "$TMPDIR" = /tmp ]'
report tmp_fresh '[ -z "$(ls -A /tmp)" ]'
report tmp_write 'echo x > /tmp/t'
report slot_write 'echo x > "$WRKSLOTS_SLOT_PATH/in"'
report output_write 'echo x > "$BASE/project/ai_docs/note"'
report project_write 'echo x > "$BASE/project/src/no"'
report outside_write 'echo x > "$BASE/outside/no"'
report home_new_file 'echo x > ~/new-top-level'
report home_work_write 'echo x > ~/work/no'
report config_read 'grep -q editor ~/.config/gh/config.yml'
report config_write 'echo x > ~/.config/no'
report shared_write 'echo x > ~/.config/muse/shared'
report local_bin_runs '[ "$(~/.local/bin/tool)" = tool ]'
report ssh_empty '[ -z "$(ls -A ~/.ssh)" ]'
report netrc_empty '[ ! -s ~/.netrc ]'
report gh_hosts_empty '[ ! -s ~/.config/gh/hosts.yml ]'
report cache_write 'echo x > ~/.cache/private'
report rename_top_level 'echo "{}" > ~/.claude.json.tmp.1 && mv ~/.claude.json.tmp.1 ~/.claude.json'
"""


def _probe_results(stdout: str) -> dict[str, bool]:
    results: dict[str, bool] = {}
    for line in stdout.splitlines():
        key, separator, value = line.partition("=")
        if separator and value in ("yes", "no"):
            results[key] = value == "yes"
    return results


_EXPECTED = {
    "tmpdir": True,
    "tmp_fresh": True,
    "tmp_write": True,
    "slot_write": True,
    "output_write": True,
    "project_write": False,
    "outside_write": False,
    "home_new_file": True,
    "home_work_write": False,
    "config_read": True,
    "config_write": False,
    "shared_write": True,
    "local_bin_runs": True,
    "ssh_empty": True,
    "netrc_empty": True,
    "gh_hosts_empty": True,
    "cache_write": True,
    "rename_top_level": True,
}


def _assert_home_untouched_and_layered(base: Path, home: Path, state: Path) -> None:
    assert (home / ".config/muse/shared").exists()  # shared: the real file
    assert not (home / "new-top-level").exists() and (state / "home/new-top-level").exists()
    assert not (home / ".cache/private").exists() and (state / "home/.cache/private").exists()
    assert json.loads((home / ".claude.json").read_text(encoding="utf-8")) == {"seeded": True}
    assert (state / "home/.claude.json").read_text(encoding="utf-8").strip() == "{}"
    assert not (state / "tmp").exists()  # /tmp is per launch
    assert not (base / "outside/no").exists() and not (base / "project/src/no").exists()


@pytest.mark.parametrize("isolation", ["userns", "root"])
def test_sandbox_view_confines_writes(box_base: Path, isolation: str) -> None:
    _sandbox_host_or_skip(isolation)
    home = _fake_home(box_base)
    for directory in ("slot", "state", "control", "outside", "project/ai_docs", "project/src"):
        (box_base / directory).mkdir(parents=True)
    slot = f"pytest-{isolation}-{os.getpid()}"
    if isolation == "root":
        # A root launch must name a registered slot (#1583); model one.
        (box_base / "control" / "ACTIVE.test.json").write_text(
            json.dumps({"slots": [{"slot": slot, "agent": "worker", "checkouts": [{"path": "slot"}]}]}),
            encoding="utf-8",
        )
    # Root live tests never share the real home's config: no shared
    # binds at all, so the probe's shared write lands in the layer (#1583 L1).
    shared = "home_shared=(), " if isolation == "root" else ""
    script = (
        "import sys\n"
        "from pathlib import Path\n"
        "from wrkslots import sandbox\n"
        "base = Path(sys.argv[1])\n"
        f"view = sandbox.SlotView({slot!r}, 'agent', base / 'slot', base / 'control' / 'slot-state' / 'agent' / 's1', (), base / 'control', 'worktree', base / 'project')\n"
        f"settings = sandbox.SandboxSettings(isolation={isolation!r}, {shared}tmp_size='64M', limits=sandbox.SandboxLimits(tasks_max=256))\n"
        "sandbox.run(view, settings, sys.argv[2:])\n"
    )
    real_shared = Path.home() / ".config/muse/shared"
    real_shared_before = real_shared.read_bytes() if real_shared.exists() else None
    # Root mode takes the passwd home only (#1583): run it against the
    # real home (writes land in the layer; the host home stays untouched).
    run_home = Path.home() if isolation == "root" else home
    if isolation == "root":
        # The probe's ~/.local/bin/tool lives in the fake home; seed the
        # layer with it instead of touching the real home.
        tool = box_base / "control" / "slot-state" / "agent" / "s1" / "home/.local/bin/tool"
        tool.parent.mkdir(parents=True, exist_ok=True)
        tool.write_text("#!/bin/sh\necho tool\n", encoding="utf-8")
        tool.chmod(0o755)
    environment = {
        **os.environ,
        "HOME": str(run_home),
        "BASE": str(box_base),
        "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
    }
    try:
        result = subprocess.run(
            [sys.executable, "-c", script, str(box_base), "bash", "-c", _PROBE],
            capture_output=True,
            text=True,
            timeout=120,
            env=environment,
            check=False,
        )
    finally:
        subprocess.run(["systemctl", "--user", "stop", sandbox.slice_name("agent", slot)], capture_output=True, check=False)
    assert result.returncode == 0, result.stderr
    # The real home has no fixture tool for the probe to run (root only).
    expected = {**_EXPECTED, "local_bin_runs": False} if isolation == "root" else _EXPECTED
    assert _probe_results(result.stdout) == expected, result.stdout + result.stderr
    if isolation == "root":
        # Nothing under the real home changed (L1).
        real_shared_after = real_shared.read_bytes() if real_shared.exists() else None
        assert real_shared_after == real_shared_before
        state = box_base / "control" / "slot-state" / "agent" / "s1"
        assert not (run_home / "new-top-level").exists()
        assert (state / "home/new-top-level").exists()
        assert (state / "home/.cache/private").exists()
    else:
        _assert_home_untouched_and_layered(box_base, home, box_base / "control" / "slot-state" / "agent" / "s1")


def test_root_box_reports_no_new_privs(box_base: Path) -> None:
    """I4: the seal is exercised through the real root entry, not a raw prctl.

    Live only: skips without the installed, version-matched root
    helper. The harness guarantee is the slice stop in the finally:
    a killed run leaves no boxed child (I3).
    """

    _sandbox_host_or_skip("root")
    for directory in ("slot", "control", "project"):
        (box_base / directory).mkdir(parents=True, exist_ok=True)
    slot = f"pytest-root-seal-{os.getpid()}"
    (box_base / "control" / "ACTIVE.test.json").write_text(
        json.dumps({"slots": [{"slot": slot, "agent": "worker", "checkouts": [{"path": "slot"}]}]}),
        encoding="utf-8",
    )
    script = (
        "import sys\n"
        "from pathlib import Path\n"
        "from wrkslots import sandbox\n"
        "base = Path(sys.argv[1])\n"
        f"view = sandbox.SlotView({slot!r}, 'agent', base / 'slot', base / 'control' / 'slot-state' / 'agent' / 's1', (), base / 'control', 'worktree', base / 'project')\n"
        "settings = sandbox.SandboxSettings(isolation='root', home_shared=(), tmp_size='64M', limits=sandbox.SandboxLimits(tasks_max=256))\n"
        "sandbox.run(view, settings, ['grep', '^NoNewPrivs', '/proc/self/status'])\n"
    )
    environment = {
        **os.environ,
        "HOME": str(Path.home()),
        "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
    }
    try:
        result = subprocess.run(
            [sys.executable, "-c", script, str(box_base)],
            capture_output=True, text=True, timeout=120, env=environment, check=False,
        )
    finally:
        subprocess.run(["systemctl", "--user", "stop", sandbox.slice_name("agent", slot)], capture_output=True, check=False)
    assert result.returncode == 0, result.stderr
    assert "NoNewPrivs:\t1" in result.stdout, result.stdout


def test_wrkslots_run_boxes_a_plain_worktree_slot(box_base: Path) -> None:
    """The box does not depend on the representation: a plain-worktree slot gets the same view."""

    _sandbox_host_or_skip("userns")
    home = _fake_home(box_base)
    (box_base / "outside").mkdir()
    remote, project = box_base / "remote.git", box_base / "project"
    repository = project / "src"
    git_env = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "HOME": str(home)}

    def git(*arguments: str, cwd: Path | None = None) -> None:
        subprocess.run(["git", *arguments], cwd=cwd, check=True, capture_output=True, text=True, env=git_env)

    git("init", "--bare", "--initial-branch=main", str(remote))
    project.mkdir()
    git("clone", str(remote), str(repository))
    for key, value in (("user.name", "t"), ("user.email", "t@example.invalid")):
        git("config", key, value, cwd=repository)
    (repository / "seed").write_text("seed\n", encoding="utf-8")
    git("add", "seed", cwd=repository)
    git("commit", "-m", "seed", cwd=repository)
    git("push", "-u", "origin", "main", cwd=repository)
    (project / "ai_docs").mkdir()
    liveness = project / "liveness.py"
    liveness.write_text("#!/usr/bin/env python3\nraise SystemExit(1)\n", encoding="utf-8")
    liveness.chmod(0o755)
    environment = {
        **git_env,
        "BASE": str(box_base),
        "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
        "WRKSLOTS_INIT_REPRESENTATION": "worktree",
    }

    def wrkslots(*arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-m", "wrkslots", "--machine", "testhost", *arguments],
            cwd=project,
            capture_output=True,
            text=True,
            timeout=300,
            env=environment,
            check=False,
        )

    initialized = wrkslots("init", str(project), "--worktrees-dir", "worktrees", "--liveness-command", "liveness.py")
    assert initialized.returncode == 0, initialized.stderr
    configuration = cli._read_config(project / ".wrkslots.yml")
    assert configuration["sandbox"] == sandbox.default_config_obj()
    slot = f"box{os.getpid()}"
    created = wrkslots(
        "create", slot, "--slot-type", "agent", "--coordinator-authorized", "--agent", "a1", "--task", "t1", "--purpose", "box test",
        "--owner-pid", str(os.getpid()), "--coordinator-pid", str(os.getpid()),
        "--repo", "src=src", "--branch", "src=agent/box",
    )
    assert created.returncode == 0, created.stderr
    shell = wrkslots("shell-command", slot, "--format", "json")
    assert shell.returncode == 0, shell.stderr
    document = json.loads(shell.stdout)
    assert document["isolation"] == "userns" and document["command"].endswith(" -i")
    harness = wrkslots("shell-command", slot, "--isolation", "root", "--format", "json", "--", "/bin/echo", "a b")
    assert harness.returncode == 0, harness.stderr
    document = json.loads(harness.stdout)
    assert document["isolation"] == "root"
    assert document["command"].endswith("--isolation root -- /bin/echo 'a b'")
    probe = _PROBE + r"""
report representation '[ "$WRKSLOTS_SLOT_REPRESENTATION" = worktree ]'
report checkout_commit 'cd "$WRKSLOTS_SLOT_PATH"/src && echo w > w && git add w && git -c user.name=t -c user.email=t@e commit -qm w'
"""
    try:
        boxed = wrkslots("run", slot, "--", "bash", "-c", probe.replace("$BASE/project/src/no", "$BASE/project/src/seed"))
    finally:
        subprocess.run(["systemctl", "--user", "stop", sandbox.slice_name("agent", slot)], capture_output=True, check=False)
    assert boxed.returncode == 0, boxed.stderr
    expected = {**_EXPECTED, "representation": True, "checkout_commit": True}
    assert _probe_results(boxed.stdout) == expected, boxed.stdout + boxed.stderr
    assert (repository / "seed").read_text(encoding="utf-8") == "seed\n"  # primary checkout unchanged
    # The box's private state beside the slots is storage, not an unregistered slot.
    status = wrkslots("status")
    assert "directory-without-row" not in status.stdout + status.stderr, status.stdout
    state = project / "worktrees" / ".wrkslots" / "slot-state" / "agent" / slot
    if not state.exists():
        candidates = list(project.rglob(f"slot-state/agent/{slot}"))
        assert candidates, "worktree slot state directory not found"
        state = candidates[0]
    _assert_home_untouched_and_layered(box_base, home, state)


_CONTROL_PROBE = r"""
report() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
report own_slot_write 'echo x > "$WRKSLOTS_SLOT_PATH/mine"'
report other_slot_write 'echo x > "$OTHER/secret.txt"'
report other_slot_read 'grep -q "other slot" "$OTHER/secret.txt"'
report registry_write 'echo "{}" > "$CONTROL/ACTIVE.testhost.json"'
report registry_new_file 'echo x > "$CONTROL/stray"'
report registry_read 'grep -q registry "$CONTROL/ACTIVE.testhost.json"'
report other_layer_hidden '[ ! -e "$CONTROL/slot-state/agent/other/home/.claude.json" ]'
report images_hidden '[ -z "$(ls -A "$CONTROL/slot-images")" ]'
report home_new_file 'echo x > ~/new-top-level'
"""


@pytest.mark.parametrize("isolation", ["userns", "root"])
@pytest.mark.parametrize("layout", ["nested", "flat"])
@pytest.mark.parametrize("protect_system", [True, False])
def test_other_slots_and_the_registry_are_read_only_from_a_box(
    box_base: Path, isolation: str, layout: str, protect_system: bool
) -> None:
    _sandbox_host_or_skip(isolation)
    home = _fake_home(box_base)
    control = box_base / "wt"
    slots = control if layout == "nested" else control / "slots"
    mine, other = slots / "mine", slots / "other"
    for directory in (mine, other, box_base / "project"):
        directory.mkdir(parents=True)
    (other / "secret.txt").write_text("other slot's work\n", encoding="utf-8")
    (control / "ACTIVE.testhost.json").write_text(
        '{"registry": true, "slots": [{"slot": "'
        + f"pytest-ctl-{isolation}-{layout}-{int(protect_system)}-{os.getpid()}"
        + '", "agent": "worker", "checkouts": [{"path": "'
        + ("wt/mine" if layout == "nested" else "wt/slots/mine")
        + '"}]}]}\n',
        encoding="utf-8",
    )
    other_layer = control / "slot-state" / "agent" / "other" / "home"
    other_layer.mkdir(parents=True)
    (other_layer / ".claude.json").write_text("{}", encoding="utf-8")
    (control / "slot-images" / "agent" / "other").mkdir(parents=True)
    (control / "slot-images" / "agent" / "other" / "IMAGE.json").write_text("{}", encoding="utf-8")
    state = control / "slot-state" / "agent" / "mine"
    slot = f"pytest-ctl-{isolation}-{layout}-{int(protect_system)}-{os.getpid()}"
    script = (
        "import sys\n"
        "from pathlib import Path\n"
        "from wrkslots import sandbox\n"
        "base = Path(sys.argv[1])\n"
        f"view = sandbox.SlotView({slot!r}, 'agent', Path({str(mine)!r}), Path({str(state)!r}), (), "
        f"Path({str(control)!r}), 'worktree', base / 'project')\n"
        f"settings = sandbox.SandboxSettings(isolation={isolation!r}, tmp_size='64M', "
        f"protect_system={protect_system!r}, limits=sandbox.SandboxLimits(tasks_max=256))\n"
        "sandbox.run(view, settings, sys.argv[2:])\n"
    )
    environment = {
        **os.environ,
        # Root mode takes the passwd home only (#1583).
        "HOME": str(Path.home()) if isolation == "root" else str(home),
        "OTHER": str(other),
        "CONTROL": str(control),
        "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
    }
    try:
        result = subprocess.run(
            [sys.executable, "-c", script, str(box_base), "bash", "-c", _CONTROL_PROBE],
            capture_output=True,
            text=True,
            timeout=120,
            env=environment,
            check=False,
        )
    finally:
        subprocess.run(["systemctl", "--user", "stop", sandbox.slice_name("agent", slot)], capture_output=True, check=False)
    # Root mode forces protect_system on whatever the spec claimed
    # (#1583), so the False cases confine exactly like the True ones.
    assert result.returncode == 0, result.stderr
    assert _probe_results(result.stdout) == {
        "own_slot_write": True,
        "other_slot_write": False,
        "other_slot_read": True,
        "registry_write": False,
        "registry_new_file": False,
        "registry_read": True,
        "other_layer_hidden": True,
        "images_hidden": True,
        "home_new_file": True,
    }, result.stdout + result.stderr
    assert (other / "secret.txt").read_text(encoding="utf-8") == "other slot's work\n"
    assert not (control / "stray").exists()
    assert (state / "home" / "new-top-level").exists()


def test_image_records_cannot_redirect_a_slot(tmp_path: Path) -> None:
    """IMAGE.json is untrusted: its location must be where wrkslots itself would put the slot."""

    control = tmp_path / "control"
    directory = slotimage.image_directory(control, "agent", "s1")
    directory.mkdir(parents=True)
    slots = control / "slots"
    record = {
        "schema": slotimage.SCHEMA, "slot": "s1", "slot_type": "agent", "ceiling_bytes": 1,
        "state_ceiling_bytes": 1, "backend": "kernel", "created_at": "now", "phase": "ready",
    }

    def write(location: str, **changes: object) -> None:
        (directory / slotimage.RECORD_NAME).write_text(
            json.dumps({**record, "location": location, **changes}), encoding="utf-8"
        )

    write(str(slots / "s1"))
    with pytest.raises(slotimage.ImageError, match="no slot layout is registered"):
        slotimage.read_record(directory)
    slotimage.register_layout(control, lambda _slot_type, slot: slots / slot)
    for accepted in (
        slots / "s1",
        slots / ".s1.fenced.1.0123456789abcdef0123456789abcdef",
        directory.parent / ".s1.convert-0123abcd",
    ):
        write(str(accepted))
        assert slotimage.read_record(directory).location == accepted
    for refused in ("/usr", str(slots / "s2"), str(slots / "s1" / "sub"), str(slots / ".s2.fenced.1.x"),
                    str(slots / ".." / "slots" / "s1"), str(tmp_path / ".s1.fenced.1.x")):
        write(refused)
        with pytest.raises(slotimage.ImageError):
            slotimage.read_record(directory)
    write(str(slots / "s1"), slot="s2")
    with pytest.raises(slotimage.ImageError, match="names another slot"):
        slotimage.read_record(directory)


def test_image_helper_refuses_paths_it_should_not_touch(tmp_path: Path) -> None:
    """The root helper checks each path through its own descriptor before acting."""

    if subprocess.run(["sudo", "-n", "true"], capture_output=True, check=False).returncode:
        pytest.skip("needs passwordless sudo")
    helper = Path(slotimage.__file__).with_name("imagehelper.py")

    def run(*arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["sudo", "-n", "--", os.path.realpath(sys.executable), "-I", str(helper), *arguments],
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )

    image = tmp_path / "x.img"
    image.write_bytes(b"")
    target = tmp_path / "target"
    target.mkdir()
    link = tmp_path / "link"
    link.symlink_to(target)
    (tmp_path / "full").mkdir()
    (tmp_path / "full" / "file").write_text("x", encoding="utf-8")
    linked = tmp_path / "linked.img"
    linked.write_bytes(b"")
    hard = tmp_path / "hard.img"
    os.link(linked, hard)
    for arguments, fragment in (
        (("mount", str(image), str(link)), "Not a directory"),  # O_PATH|O_NOFOLLOW|O_DIRECTORY on a symlink
        (("mount", str(image), "/usr"), "not a directory owned by the invoking user"),
        (("mount", str(image), str(tmp_path / "full")), "not empty"),
        (("mount", str(hard), str(target)), "singly linked"),
        (("umount", str(image), "/usr"), "not the root of a loop-mounted slot image"),
        (("umount", str(image), str(target)), "not the root of a loop-mounted slot image"),
        (("trim", str(image), "/"), "not the root of a loop-mounted slot image"),
        (("rmdir-lost-found", str(image), "/"), "not the root of a loop-mounted slot image"),
        (("grow", str(image), "/"), "not the root of a loop-mounted slot image"),
        (("umount", str(image), str(target), "--force"), "unknown umount option"),
        (("mount", str(image), str(target), "--force"), "unknown mount option"),
        (("umount", "/usr"), "usage: imagehelper.py"),  # the IMAGE argument is required
    ):
        result = run(*arguments)
        assert result.returncode != 0 and fragment in result.stderr, (arguments, result.stderr)
    assert not os.path.ismount(target)


def test_build_spec_creates_the_root_spec_directory_before_the_view(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A box started before any root launch must find the spec directory already
    # present (and therefore read-only), not create it itself.
    home = _fake_home(tmp_path)
    for directory in ("slot", "repo.git", "control", "project"):
        (tmp_path / directory).mkdir(parents=True)
    runtime = tmp_path / "runtime"
    runtime.mkdir(mode=0o700)
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(runtime))
    spec = sandbox.build_spec(_view(tmp_path), sandbox.SandboxSettings(), home, tmp_path / "slot")
    spec_directory = runtime / "wrkslots"
    assert spec_directory.is_dir() and not spec_directory.is_symlink()
    assert spec_directory.stat().st_mode & 0o777 == 0o700
    assert str(spec_directory) in spec["read_only"]  # type: ignore[operator]
    spec_directory.chmod(0o755)
    with pytest.raises(sandbox.SandboxError, match="mode 0700"):
        sandbox.build_spec(_view(tmp_path), sandbox.SandboxSettings(), home, tmp_path / "slot")


def test_image_helper_resolves_system_tools_without_path(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    from wrkslots import imagehelper

    decoy = tmp_path / "resize2fs"
    decoy.write_text("#!/bin/sh\nexit 0\n")
    decoy.chmod(0o755)
    monkeypatch.setenv("PATH", str(tmp_path))
    try:
        resolved = imagehelper._system_tool("resize2fs")
    except imagehelper.HelperError:
        pytest.skip("resize2fs is not installed in a system directory")
    assert resolved != str(decoy) and resolved.startswith(("/usr/sbin/", "/sbin/", "/usr/bin/", "/bin/"))


# ------------------------------------------------------------ coordinator box


def _small_project(base: Path, home: Path) -> tuple[Path, dict[str, str]]:
    """A wrkslots project at base/project with one source repository, src, and no slots."""

    remote, project = base / "remote.git", base / "project"
    repository = project / "src"
    git_env = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "HOME": str(home)}

    def git(*arguments: str, cwd: Path | None = None) -> None:
        subprocess.run(["git", *arguments], cwd=cwd, check=True, capture_output=True, text=True, env=git_env)

    git("init", "--bare", "--initial-branch=main", str(remote))
    project.mkdir()
    git("clone", str(remote), str(repository))
    for key, value in (("user.name", "t"), ("user.email", "t@example.invalid")):
        git("config", key, value, cwd=repository)
    (repository / "seed").write_text("seed\n", encoding="utf-8")
    git("add", "seed", cwd=repository)
    git("commit", "-m", "seed", cwd=repository)
    git("push", "-u", "origin", "main", cwd=repository)
    (project / "ai_docs").mkdir()
    (project / "logs").mkdir()
    liveness = project / "liveness.py"
    liveness.write_text("#!/usr/bin/env python3\nraise SystemExit(1)\n", encoding="utf-8")
    liveness.chmod(0o755)
    environment = {
        **git_env,
        "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
        "WRKSLOTS_INIT_REPRESENTATION": "worktree",
    }
    initialized = subprocess.run(
        [sys.executable, "-m", "wrkslots", "--machine", "testhost", "init", str(project),
         "--worktrees-dir", "worktrees", "--liveness-command", "liveness.py"],
        cwd=project, capture_output=True, text=True, timeout=120, env=environment, check=False,
    )
    assert initialized.returncode == 0, initialized.stderr
    return project, environment


def test_coordinator_box_spec_scopes(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    home = _fake_home(tmp_path)
    project, _environment = _small_project(tmp_path, home)
    monkeypatch.setenv("HOME", str(home))
    config = cli._load_config(str(project), "testhost")
    control = config.control
    settings = sandbox.SandboxSettings()
    worktrees = imagecmd.box_view(config, "lead", "worktrees")
    assert worktrees.coordinator and worktrees.slot_type == "box"
    assert worktrees.state_directory == control / "box-state" / "lead"
    spec = sandbox.build_spec(worktrees, settings, home, project)
    binds = spec["binds"]
    assert isinstance(binds, list)
    targets = [target for _source, target in binds]
    # The registry and every slot (the worktrees directory) and the source
    # repository's Git directory are writable; the rest of the project is not.
    assert str(project / "worktrees") in targets
    assert str(project / "src" / ".git") in targets
    assert str(project / "ai_docs") in targets  # blessed output
    for read_only in (project, project / "src", project / "logs", home / "work"):
        assert str(read_only) not in targets
    assert str(control) not in spec["read_only"]  # type: ignore[operator]
    masks = spec["masks"]
    assert isinstance(masks, list)
    assert str(control / "box-state") in masks and str(control / "slot-state") in masks
    assert str(control / "slot-images") not in masks  # a coordinator creates image slots
    assert str(home / ".ssh") in masks and str(home / ".netrc") in masks  # credentials stay masked
    assert spec["home_layer"] == str(control / "box-state" / "lead" / "home")
    assert str(control) in spec["propagate"]  # type: ignore[operator]
    assert sandbox.slice_name("box", "lead", parent=None).endswith("wrkslots-box-lead.slice")
    whole = imagecmd.box_view(config, "lead", "project")
    spec = sandbox.build_spec(whole, settings, home, project)
    binds = spec["binds"]
    assert isinstance(binds, list)
    targets = [target for _source, target in binds]
    assert str(project) in targets
    assert str(home / "work") not in targets
    # A slot's box still masks the images and every private layer, boxes' included.
    slot_spec = sandbox.build_spec(_view(tmp_path), settings, home, tmp_path / "slot")
    for name in ("slot-images", "slot-state", "box-state"):
        assert str(tmp_path / "control" / name) in slot_spec["masks"]  # type: ignore[operator]
    assert slot_spec["propagate"] == []
    environment = sandbox.child_environment(worktrees, settings, {"HOME": str(home)})
    assert environment["WRKSLOTS_BOX"] == "lead" and environment["WRKSLOTS_BOX_WRITABLE"] == "worktrees"
    assert "WRKSLOTS_SLOT" not in environment
    with pytest.raises(cli.Refusal):
        imagecmd.box_view(config, "../escape", "worktrees")


def test_image_mounts_route_to_the_host_only_from_a_coordinator_box(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path))
    monkeypatch.setattr(slotimage, "_IN_BOX_NAMESPACE", False)
    for name in ("WRKSLOTS_SANDBOX", "WRKSLOTS_BOX"):
        monkeypatch.delenv(name, raising=False)
    assert slotimage.box_kind() is None
    assert slotimage._host_argv(["sudo", "-n", "true"]) == ["sudo", "-n", "true"]
    monkeypatch.setenv("WRKSLOTS_SANDBOX", "cgroup")  # limits only: the host namespace
    assert slotimage.box_kind() is None
    # A slot's box refuses every image mount operation: its mounts are private.
    monkeypatch.setenv("WRKSLOTS_SANDBOX", "root")
    assert slotimage.box_kind() == "slot"
    with pytest.raises(slotimage.ImageError, match="inside a slot's box"):
        slotimage._host_argv(["sudo", "-n", "true"])
    with pytest.raises(slotimage.ImageError, match="inside a slot's box"):
        slotimage.resolve_backend("auto")
    with pytest.raises(slotimage.ImageError, match="inside a slot's box"):
        slotimage.remove_mount_point(tmp_path / "nothing")
    assert not slotimage.sudo_available()
    # A coordinator box routes them through the user manager, but only where it can write.
    monkeypatch.setenv("WRKSLOTS_BOX", "lead")
    assert slotimage.box_kind() == "coordinator"
    if shutil.which("systemd-run") is None:
        pytest.skip("needs systemd-run")
    argv = slotimage._host_argv(["sudo", "-n", "true"], tmp_path)
    assert argv[1:4] == ["--user", "--quiet", "--collect"] and "--wait" in argv and "--pipe" in argv
    assert argv[-3:] == ["sudo", "-n", "true"]
    read_only = tmp_path / "ro"
    read_only.mkdir(mode=0o555)
    if not os.access(read_only, os.W_OK):
        with pytest.raises(slotimage.ImageError, match="inside a slot's box"):
            slotimage._host_argv(["true"], read_only)
    # The host mount table read through the user manager matches this host's own.
    monkeypatch.setattr(slotimage, "_HOST_TABLE", None)
    if runtime:
        monkeypatch.setenv("XDG_RUNTIME_DIR", runtime)
    if subprocess.run(["systemctl", "--user", "show-environment"], capture_output=True, check=False).returncode:
        pytest.skip("the systemd user manager is not reachable")
    host = {entry.mount_point for entry in slotimage.verification_table()}
    assert Path("/") in host and Path("/proc") in host


def test_wait_for_exit_uses_the_processes_found_once() -> None:
    child = subprocess.Popen(["sleep", "0.3"])
    try:
        assert slotimage._wait_for_exit([child.pid], 10)
    finally:
        child.wait()
    lingering = subprocess.Popen(["sleep", "3600"])
    try:
        assert not slotimage._wait_for_exit([lingering.pid], 0.2)
    finally:
        lingering.kill()
        lingering.wait()
    assert slotimage._wait_for_exit([], 0)


_BOX_PROBE = r"""
report() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
report registry_write 'echo x > "$PROJECT/worktrees/probe-registry"'
report slot_write 'echo x > "$PROJECT/worktrees/$SLOT/src/probe-coordinator"'
report slot_commit 'cd "$PROJECT/worktrees/$SLOT/src" && git -c user.name=t -c user.email=t@e commit -q --allow-empty -m c'
report project_file_write 'echo x > "$PROJECT/logs/probe"'
report primary_checkout_write 'echo x > "$PROJECT/src/probe"'
report output_write 'echo x > "$PROJECT/ai_docs/probe"'
report agent_registry_write 'mkdir -p "$PROJECT/.agentctl" && echo x > "$PROJECT/.agentctl/probe"'
report home_work_write 'echo x > ~/work/probe'
report home_new_file 'echo x > ~/probe-top'
report ssh_hidden '[ -z "$(ls -A ~/.ssh)" ]'
report tmp_write 'echo x > /tmp/probe'
"""


@pytest.mark.parametrize("isolation", ["userns", "root"])
@pytest.mark.parametrize("scope", ["worktrees", "project"])
def test_coordinator_box_confines_writes(box_base: Path, isolation: str, scope: str) -> None:
    _sandbox_host_or_skip(isolation)
    home = _fake_home(box_base)
    project, environment = _small_project(box_base, home)

    def wrkslots(*arguments: str, timeout: int = 300) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-m", "wrkslots", "--machine", "testhost", *arguments],
            cwd=project, capture_output=True, text=True, timeout=timeout,
            env={
                **environment,
                # Root mode takes the passwd home only (#1583).
                **({"HOME": str(Path.home())} if isolation == "root" else {}),
                "PROJECT": str(project), "SLOT": "cs1",
            }, check=False,
        )

    created = wrkslots(
        "create", "cs1", "--slot-type", "agent", "--coordinator-authorized", "--agent", "a1", "--task", "t",
        "--purpose", "coordinator box test", "--owner-pid", str(os.getpid()), "--coordinator-pid", str(os.getpid()),
        "--repo", "src=src", "--branch", "src=agent/cs1",
    )
    assert created.returncode == 0, created.stderr
    shell = wrkslots("shell-command", "--box", "--name", "lead", "--writable", scope, "--format", "json", "--", "/bin/echo", "x")
    assert shell.returncode == 0, shell.stderr
    document = json.loads(shell.stdout)
    assert document["box"] == "lead" and document["slot_path"] == str(project)
    assert f" box --name lead --cwd {project} --writable {scope} -- /bin/echo x" in document["command"]
    name = f"pytest-{isolation}-{scope}-{os.getpid()}"
    try:
        boxed = wrkslots("box", "--name", name, "--writable", scope, "--isolation", isolation, "--tmp-size", "64M",
                         "--", "bash", "-c", _BOX_PROBE)
    finally:
        subprocess.run(["systemctl", "--user", "stop", sandbox.slice_name("box", name)], capture_output=True, check=False)
    assert boxed.returncode == 0, boxed.stderr
    whole = scope == "project"
    assert _probe_results(boxed.stdout) == {
        "registry_write": True,
        "slot_write": True,
        "slot_commit": True,
        "project_file_write": whole,
        "primary_checkout_write": whole,
        "output_write": True,
        "agent_registry_write": True,
        "home_work_write": False,
        "home_new_file": True,
        "ssh_hidden": True,
        "tmp_write": True,
    }, boxed.stdout + boxed.stderr
    layer = project / "worktrees" / "box-state" / name / "home"
    assert (layer / "probe-top").exists() and not (home / "probe-top").exists()
    assert not (home / "work" / "probe").exists()
    status = wrkslots("status")
    assert "directory-without-row" not in status.stdout + status.stderr, status.stdout


def test_coordinator_box_refuses_a_bare_slot_and_a_symlinked_agent_registry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = _fake_home(tmp_path)
    project, environment = _small_project(tmp_path, home)
    monkeypatch.setenv("HOME", str(home))
    config = cli._load_config(str(project), "testhost")
    view = imagecmd.box_view(config, "lead", "worktrees")
    (project / ".agentctl").symlink_to(tmp_path / "missing")
    with pytest.raises(cli.Refusal, match="symbolic link"):
        imagecmd._agent_registry(view, project)
    if not sandbox.scope_in_place_available():
        pytest.skip("shell-command needs the user manager's D-Bus API")

    def shell_command(*arguments: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-m", "wrkslots", "--machine", "testhost", "shell-command", *arguments],
            cwd=project, capture_output=True, text=True, timeout=120, env=environment, check=False,
        )

    bare = shell_command("--box", "slot01", "--format", "json")
    assert bare.returncode != 0 and "takes no SLOT" in bare.stderr, bare.stderr
    misplaced = shell_command("slot01", "--box", "--format", "json", "--", "/bin/true")
    assert misplaced.returncode != 0 and "takes no SLOT" in misplaced.stderr, misplaced.stderr
    boxed = shell_command("--box", "--format", "json", "--", "/bin/echo", "x")
    assert boxed.returncode == 0, boxed.stderr
    assert json.loads(boxed.stdout)["command"].endswith(" -- /bin/echo x")


def test_releasing_mount_point_copies_replaces_the_empty_directory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for name in ("WRKSLOTS_SANDBOX", "WRKSLOTS_BOX"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setattr(slotimage, "_IN_BOX_NAMESPACE", False)
    point = tmp_path / "slot"
    point.mkdir(mode=0o750)
    point.chmod(0o750)
    before = point.stat()
    slotimage.release_mount_point_copies(point)
    after = point.stat()
    assert after.st_ino != before.st_ino and oct(after.st_mode & 0o777) == oct(0o750)
    assert sorted(entry.name for entry in tmp_path.iterdir()) == ["slot"]
    (point / "content").write_text("x", encoding="utf-8")
    slotimage.release_mount_point_copies(point)  # never replaces a directory that has content
    assert (point / "content").exists() and sorted(entry.name for entry in tmp_path.iterdir()) == ["slot"]


def test_a_box_describes_only_itself_in_its_environment(tmp_path: Path) -> None:
    # A slot box started from inside a coordinator box must not inherit the
    # coordinator identity (image commands would treat it as a coordinator box),
    # and a coordinator box must not carry a slot identity.
    parent = {
        "HOME": str(tmp_path),
        "PATH": "/usr/bin:/bin",
        "WRKSLOTS_BOX": "sub",
        "WRKSLOTS_BOX_WRITABLE": "worktrees",
        "WRKSLOTS_PROJECT_ROOT": str(tmp_path / "project"),
        "WRKSLOTS_SLOT": "stale",
    }
    slot_env = sandbox.child_environment(_view(tmp_path), sandbox.SandboxSettings(isolation="userns"), parent)
    assert "WRKSLOTS_BOX" not in slot_env and "WRKSLOTS_BOX_WRITABLE" not in slot_env
    assert slot_env["WRKSLOTS_SLOT"] == "s1"
    coordinator = dataclasses.replace(_view(tmp_path), coordinator=True)
    box_env = sandbox.child_environment(coordinator, sandbox.SandboxSettings(isolation="userns"), parent)
    assert "WRKSLOTS_SLOT" not in box_env and box_env["WRKSLOTS_BOX"] == "s1"


def test_run_refuses_a_slot_box_from_inside_a_coordinator_box(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("WRKSLOTS_BOX", "sub")
    monkeypatch.setattr(sandbox, "prepare_state", lambda *args: pytest.fail("must refuse before preparing state"))
    with pytest.raises(sandbox.SandboxError, match="from inside a coordinator box"):
        sandbox.run(_view(tmp_path), sandbox.SandboxSettings(isolation="userns"), ["true"])


def _status_image(tmp_path: Path, slot: str) -> slotimage.SlotImage:
    directory = tmp_path / "control" / "slot-images" / "agent" / slot
    (directory / "state").mkdir(parents=True)
    location = tmp_path / slot
    location.mkdir()
    image = slotimage.SlotImage(
        directory=directory, slot=slot, slot_type="agent", location=location,
        ceiling_bytes=cli.GIB, state_ceiling_bytes=cli.GIB, backend="fuse",
        created_at="2026-10-30T00:00:00Z", phase="ready",
    )
    with open(image.slot_image, "wb") as handle:
        handle.truncate(cli.GIB)
    with open(image.state_image, "wb") as handle:
        handle.truncate(cli.GIB)
    return image


@pytest.mark.parametrize("error_number", [errno.ENOTCONN, errno.EIO])
def test_usage_dead_mount_degrades_only_its_own_entry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, error_number: int
) -> None:
    """A dead FUSE mount's statvfs failure is an entry error, not a crash (#1975)."""
    dead = _status_image(tmp_path / "dead", "dead1")
    healthy = _status_image(tmp_path / "healthy", "ok1")
    fixed = os.statvfs_result((4096, 1024, 1000, 400, 300, 700, 200, 200, 0, 255))
    monkeypatch.setattr(slotimage, "mount_table", lambda mountinfo=None: [])
    monkeypatch.setattr(
        slotimage, "mounted_backend",
        lambda image_file, mount_point, table=None: "fuse",
    )

    def statvfs(path: str | os.PathLike[str]) -> os.statvfs_result:
        if os.fspath(path) == str(dead.location):
            raise OSError(error_number, os.strerror(error_number), str(dead.location))
        return fixed

    monkeypatch.setattr(os, "statvfs", statvfs)

    dead_report = slotimage.usage(dead)
    healthy_report = slotimage.usage(healthy)

    dead_slot = dead_report["slot"]
    assert isinstance(dead_slot, dict)
    assert dead_slot["mounted"] is True and dead_slot["backend"] == "fuse"
    assert f"Errno {error_number}" in str(dead_slot["error"])
    assert "used_bytes" not in dead_slot and "free_bytes" not in dead_slot
    healthy_slot = healthy_report["slot"]
    assert isinstance(healthy_slot, dict)
    assert healthy_slot["used_bytes"] == (1000 - 400) * 1024
    assert "error" not in healthy_slot


def test_image_status_with_a_dead_mount_exits_zero_and_reports_the_rest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n"
        "default_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\nliveness_command: live.py\n"
    )
    dead = _status_image(tmp_path / "dead", "dead1")
    healthy = _status_image(tmp_path / "healthy", "ok1")
    fixed = os.statvfs_result((4096, 1024, 1000, 400, 300, 700, 200, 200, 0, 255))
    monkeypatch.setattr(slotimage, "all_images", lambda control: [dead, healthy])
    monkeypatch.setattr(slotimage, "mount_table", lambda mountinfo=None: [])
    monkeypatch.setattr(
        slotimage, "mounted_backend",
        lambda image_file, mount_point, table=None: "fuse",
    )

    def statvfs(path: str | os.PathLike[str]) -> os.statvfs_result:
        if os.fspath(path) == str(dead.location):
            raise OSError(errno.ENOTCONN, os.strerror(errno.ENOTCONN), str(dead.location))
        return fixed

    monkeypatch.setattr(os, "statvfs", statvfs)

    assert imagecmd._cmd_image_status(
        argparse.Namespace(project_root=str(root), machine="node-a", format="json")
    ) == 0

    document = json.loads(capsys.readouterr().out)
    assert [entry["name"] for entry in document["images"]] == ["dead1", "ok1"]
    assert "Errno 107" in str(document["images"][0]["slot"]["error"])
    assert document["images"][1]["slot"]["used_bytes"] == (1000 - 400) * 1024

    # The human rendering shows the per-entry error instead of hiding it
    # behind mounted=True used=-.
    assert imagecmd._cmd_image_status(
        argparse.Namespace(project_root=str(root), machine="node-a", format="human")
    ) == 0
    human = capsys.readouterr().out
    dead_line = next(line for line in human.splitlines() if "mounted=True" in line)
    assert "error=" in dead_line and "Errno 107" in dead_line


def test_usage_keeps_the_first_error_when_stat_and_statvfs_both_fail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """First error wins: a stat failure is not overwritten by statvfs."""
    image = _status_image(tmp_path / "gone", "gone1")
    image.slot_image.unlink()
    monkeypatch.setattr(slotimage, "mount_table", lambda mountinfo=None: [])
    monkeypatch.setattr(
        slotimage, "mounted_backend",
        lambda image_file, mount_point, table=None: "fuse",
    )

    def statvfs(path: str | os.PathLike[str]) -> os.statvfs_result:
        raise OSError(errno.ENOTCONN, os.strerror(errno.ENOTCONN), os.fspath(path))

    monkeypatch.setattr(os, "statvfs", statvfs)

    report = slotimage.usage(image)
    slot_entry = report["slot"]
    assert isinstance(slot_entry, dict)
    error = str(slot_entry["error"])
    assert "Errno 2" in error
    # Name the later statvfs error by its own words: the text embeds the image
    # path, whose pytest temp directory carries the process ID, so a bare "107"
    # can appear there by chance (#2345 slot-images-errno-substring).
    assert f"Errno {errno.ENOTCONN}" not in error
    assert os.strerror(errno.ENOTCONN) not in error


def _fake_provision_host(
    monkeypatch: pytest.MonkeyPatch, *, sudo: bool, truncate_ignoring: bool = False
) -> tuple[list[tuple[Path, Path]], list[tuple[Path, Path]]]:
    """Provision's host seams faked: mounts are plain directories (#1599).

    With ``truncate_ignoring``, ``os.open`` strips ``O_TRUNC`` for the probe
    file only, so a genuine file keeps its tail exactly as fuse2fs 1.47.1
    left Git's shorter submodule ``.git`` pointers -- no fake file system.
    """
    monkeypatch.delenv("WRKSLOTS_IMAGE_BACKEND", raising=False)
    monkeypatch.setattr(slotimage, "_via_user_manager", lambda anchor=None: False)
    monkeypatch.setattr(slotimage, "sudo_available", lambda: sudo)
    monkeypatch.setattr(slotimage, "fuse_available", lambda: True)
    monkeypatch.setattr(
        slotimage, "make_image_file",
        lambda path, _size: path.write_bytes(b"image"),
    )
    mounted: list[tuple[Path, Path]] = []
    unmounted: list[tuple[Path, Path]] = []

    def fake_mount(image_file: Path, mount_point: Path, backend: str, *, fresh: bool = False) -> str:
        mounted.append((image_file, mount_point))
        return backend

    monkeypatch.setattr(slotimage, "mount", fake_mount)
    monkeypatch.setattr(slotimage, "_prepare_fresh_root", lambda *args: None)
    monkeypatch.setattr(
        slotimage, "unmount",
        lambda image_file, mount_point: unmounted.append((image_file, mount_point)),
    )
    if truncate_ignoring:
        real_open = os.open

        def ignoring_open(path: object, flags: int, mode: int = 0o777, **kwargs: object) -> int:
            if str(path).endswith(".wrkslots-otrunc-probe"):
                flags &= ~os.O_TRUNC
            return real_open(path, flags, mode, **kwargs)  # type: ignore[arg-type]

        monkeypatch.setattr(os, "open", ignoring_open)
    return mounted, unmounted


def _provision_fake(tmp_path: Path, backend: str = "auto") -> slotimage.SlotImage:
    (tmp_path / "slots").mkdir(exist_ok=True)
    slotimage.register_layout(tmp_path / "control", lambda _type, slot: tmp_path / "slots" / slot)
    return slotimage.provision(
        tmp_path / "control", "agent", "s1", tmp_path / "slots" / "s1",
        slotimage.ImageSettings(backend=backend),
    )


def test_provision_refuses_a_truncate_ignoring_fuse_and_names_the_auto_fallback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1599 image-fuse-otrunc: auto without sudo warns naming the fuse
    fallback, and a truncate-ignoring fuse2fs is refused on the fresh,
    still-empty image -- mount undone, no ready record, no checkout."""
    mounted, unmounted = _fake_provision_host(monkeypatch, sudo=False, truncate_ignoring=True)
    with pytest.raises(slotimage.ImageError) as caught:
        _provision_fake(tmp_path)
    message = str(caught.value)
    assert "ignores O_TRUNC" in message and "41" in message and "6" in message
    assert "fuse2fs" in message and "worktree" in message
    assert "it was unmounted again" in message
    warning = capsys.readouterr().err
    assert "auto" in warning and "fuse" in warning and "sudo" in warning
    # Only the slot image was mounted; destroy unmounted state (absent)
    # then slot, and on that successful undo removed images, record, and
    # mount point -- no provisioning IMAGE.json to trap a retry.
    assert [point.name for _image, point in mounted] == ["s1"]
    assert unmounted[-1] == mounted[0]
    assert slotimage.load(tmp_path / "control", "agent", "s1") is None
    assert not (tmp_path / "control" / "slot-images" / "agent" / "s1").exists()
    assert not (tmp_path / "slots" / "s1").exists()
    assert "can be retried" in message


def test_provision_accepts_a_truncate_honouring_fuse_without_residue(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1599 control: the same auto fallback, unstripped, provisions ready."""
    _fake_provision_host(monkeypatch, sudo=False)
    image = _provision_fake(tmp_path)
    assert image.phase == "ready" and image.backend == "fuse"
    assert os.listdir(image.location) == []
    assert "fell back to fuse" in capsys.readouterr().err


def test_provision_kernel_and_explicit_fuse_do_not_warn_and_kernel_never_probes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1599: only the silent auto fallback warns; the kernel backend is
    not probed (a stripped O_TRUNC cannot refuse it), while an explicit
    fuse choice still gets the probe's protection."""
    _fake_provision_host(monkeypatch, sudo=True, truncate_ignoring=True)
    image = _provision_fake(tmp_path)
    assert image.backend == "kernel" and image.phase == "ready"
    assert capsys.readouterr().err == ""
    other = tmp_path / "other"
    other.mkdir()
    with pytest.raises(slotimage.ImageError, match="ignores O_TRUNC"):
        _provision_fake(other, backend="fuse")
    assert capsys.readouterr().err == ""


def test_probe_refusal_does_not_trap_conversion_and_retry_converts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1599 review: _convert_to_image provisions before its try, so a left
    provisioning IMAGE.json made _slot_representation_of say "image" and
    every retry "already image-backed". The slot must stay worktree and
    a retry on a truncate-honouring fuse2fs must actually convert."""
    real_open = os.open
    _fake_provision_host(monkeypatch, sudo=False, truncate_ignoring=True)
    monkeypatch.setattr(cli, "_refresh_owned_mounts", lambda _config: None)
    monkeypatch.setattr(cli, "_assert_slot_unused", lambda _path: None)

    def fake_relocate(image: slotimage.SlotImage, destination: Path) -> slotimage.SlotImage:
        os.rename(image.location, destination)
        moved = dataclasses.replace(image, location=destination)
        slotimage._write_record(moved)
        return moved

    monkeypatch.setattr(slotimage, "relocate", fake_relocate)
    control = tmp_path / "control"
    slotimage.register_layout(control, lambda _type, slot: tmp_path / "slots" / slot)
    slot_path = tmp_path / "slots" / "s1"
    slot_path.mkdir(parents=True)
    (slot_path / "kept").write_text("work\n", encoding="utf-8")
    config = argparse.Namespace(
        control=control, image_settings=slotimage.ImageSettings(backend="fuse")
    )
    record = argparse.Namespace(slot="s1", slot_type="agent")
    with pytest.raises(cli.Refusal, match="ignores O_TRUNC"):
        imagecmd._convert_to_image(config, record, slot_path, keep_original=False)  # type: ignore[arg-type]
    assert (slot_path / "kept").read_text(encoding="utf-8") == "work\n"
    assert slotimage.load(control, "agent", "s1") is None
    assert cli._slot_representation_of(config, "s1", "agent") == "worktree"  # type: ignore[arg-type]
    # No staging mount point left beside the (removed) image directory.
    assert list((control / "slot-images" / "agent").iterdir()) == []

    monkeypatch.setattr(os, "open", real_open)
    imagecmd._convert_to_image(config, record, slot_path, keep_original=False)  # type: ignore[arg-type]
    image = slotimage.load(control, "agent", "s1")
    assert image is not None and image.phase == "ready" and image.location == slot_path
    assert (slot_path / "kept").read_text(encoding="utf-8") == "work\n"


def test_probe_refusal_with_failed_undo_keeps_the_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1599: cleanup only on a successful undo; a mount that will not
    unmount keeps its provisioning record for recovery, by name."""
    _fake_provision_host(monkeypatch, sudo=False, truncate_ignoring=True)

    def stuck_unmount(image_file: Path, mount_point: Path) -> None:
        if mount_point.name == "s1":
            raise slotimage.ImageError("still mounted")

    monkeypatch.setattr(slotimage, "unmount", stuck_unmount)
    with pytest.raises(slotimage.ImageError) as caught:
        _provision_fake(tmp_path)
    assert "removing the fresh image failed too" in str(caught.value)
    assert "left for recovery" in str(caught.value)
    image = slotimage.load(tmp_path / "control", "agent", "s1")
    assert image is not None and image.phase == "provisioning"


def test_probe_writes_all_bytes_and_backend_flip_is_refused_cleanly(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1599 minors: os.write may write short, and mount() re-resolving
    to a different backend than the record must not go unprobed."""
    real_write = os.write
    monkeypatch.setattr(os, "write", lambda fd, data: real_write(fd, data[:1]))
    slotimage._probe_truncate(tmp_path)  # 41 then 6, one byte at a time
    assert os.listdir(tmp_path) == []
    monkeypatch.setattr(os, "write", real_write)

    _fake_provision_host(monkeypatch, sudo=True)
    monkeypatch.setattr(
        slotimage, "mount",
        lambda _file, _point, _backend, *, fresh=False: "fuse",
    )
    with pytest.raises(slotimage.ImageError, match="backend changed during provisioning"):
        _provision_fake(tmp_path)
    assert slotimage.load(tmp_path / "control", "agent", "s1") is None
    assert not (tmp_path / "slots" / "s1").exists()


def test_fake_host_image_lifecycle_relocate_and_destroy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1599: the real lifecycle's logic on a host with no safe backend.

    ``test_image_lifecycle_relocate_and_destroy`` skips where auto resolves
    to a truncate-ignoring fuse2fs; this runs the same provision, content
    refusal, relocate, and destroy against a fake truncate-honouring fuse
    host. Only the mount seams are fake, and they behave as mounts do: an
    image's entries live in the image (a side store), appear at the mount
    point on mount, and leave it empty on unmount, with the fake table
    deciding ``is_mounted``. What it cannot prove -- sparse allocation and
    a real server's flush -- stays with the real test.
    """
    _fake_provision_host(monkeypatch, sudo=False)
    table: list[slotimage.MountEntry] = []
    stores: dict[Path, Path] = {}

    def store(image_file: Path) -> Path:
        if image_file not in stores:
            stores[image_file] = tmp_path / "image-contents" / image_file.name
            stores[image_file].mkdir(parents=True)
        return stores[image_file]

    def move_entries(source: Path, destination: Path) -> None:
        assert os.listdir(destination) == []
        for entry in list(source.iterdir()):
            shutil.move(str(entry), str(destination / entry.name))

    def fake_mount(
        image_file: Path, mount_point: Path, backend: str, *, fresh: bool = False
    ) -> str:
        del fresh
        assert backend == "fuse"
        assert all(entry.mount_point != mount_point for entry in table)
        move_entries(store(image_file), mount_point)
        table.append(slotimage.MountEntry(mount_point, "fuse.ext4", str(image_file)))
        return backend

    def fake_unmount(image_file: Path, mount_point: Path) -> list[str]:
        entry = next((item for item in table if item.mount_point == mount_point), None)
        if entry is None:
            return []
        assert entry.source == str(image_file)
        move_entries(mount_point, store(image_file))
        table.remove(entry)
        return []

    monkeypatch.setattr(slotimage, "mount", fake_mount)
    monkeypatch.setattr(slotimage, "unmount", fake_unmount)
    monkeypatch.setattr(slotimage, "verification_table", lambda: list(table))
    monkeypatch.setattr(slotimage, "_fuse_servers", lambda _image: [])

    image = _provision_fake(tmp_path)  # auto, no sudo: the probed fuse path
    assert image.backend == "fuse" and image.phase == "ready"
    assert slotimage.is_mounted(image.slot_image, image.location)
    assert os.listdir(image.location) == []
    assert sorted(os.listdir(image.state_mount)) == ["home"]
    (image.location / "kept").write_text("x", encoding="utf-8")
    (image.location / "deleted").write_text("y", encoding="utf-8")
    (image.location / "deleted").unlink()
    with pytest.raises(slotimage.ImageError, match="is not empty"):
        slotimage.destroy(image)
    moved = slotimage.relocate(image, tmp_path / "slots" / ".s1.fenced")
    assert not image.location.exists()
    assert os.listdir(moved.location) == ["kept"]  # the deleted file stays gone
    assert slotimage.image_for_location(tmp_path / "control", moved.location) == moved
    (moved.location / "kept").unlink()
    slotimage.destroy(moved)
    assert not moved.location.exists() and not moved.directory.exists()
    assert table == []


# The fake-host twin of _MID_MOUNT_FAILURE: the seams are assigned, not
# monkeypatched, so they are still in place when the teardown hook runs
# after the test's fixtures are undone. The mount points are plain
# directories, so the O_TRUNC probe is honoured and provisioning reaches
# the state image on every host.
_FAKE_MID_MOUNT_FAILURE = """
from pathlib import Path

from wrkslots import slotimage


def test_fails_after_both_images_are_mounted(tmp_path: Path) -> None:
    control = tmp_path / "control"
    (control / "slots").mkdir(parents=True)
    slotimage.register_layout(control, lambda _slot_type, slot: control / "slots" / slot)
    table = []
    slotimage._via_user_manager = lambda anchor=None: False
    slotimage.fuse_available = lambda: True
    slotimage.make_image_file = lambda path, _size: path.write_bytes(b"image")
    slotimage.verification_table = lambda: list(table)

    def fake_mount(image_file, mount_point, backend, *, fresh=False):
        table.append(slotimage.MountEntry(mount_point, "fuse.ext4", str(image_file)))
        return backend

    def fake_unmount(image_file, mount_point):
        with (tmp_path / "unmounted.log").open("a", encoding="utf-8") as log:
            log.write(f"{image_file.name} {mount_point}\\n")
        table[:] = [entry for entry in table if entry.mount_point != mount_point]
        return []

    def fail_on_the_state_image(image_file, mount_point, anchor=None):
        if mount_point.name == slotimage.STATE_MOUNT_NAME:
            raise RuntimeError("forced failure mid-mount")

    slotimage.mount = fake_mount
    slotimage.unmount = fake_unmount
    slotimage._prepare_fresh_root = fail_on_the_state_image
    slotimage.provision(
        control, "agent", "s1", control / "slots" / "s1",
        slotimage.ImageSettings(ceiling_bytes=2 * 1024**3, backend="fuse"),
    )
"""


def test_fake_host_test_failing_mid_mount_is_released_by_teardown(tmp_path: Path) -> None:
    """#1599/#1064: mid-mount teardown on a host with no safe real backend.

    The inner test really fails inside provisioning, after both images are
    mounted in the fake table, so only the teardown hook can release them:
    it must find both recorded images under the inner tmp_path and unmount
    deepest first. Loop devices and real servers stay with
    ``test_a_test_failing_mid_mount_leaves_no_mount_or_loop_device``.
    """
    inner = tmp_path / "test_fake_mid_mount_failure.py"
    inner.write_text(_FAKE_MID_MOUNT_FAILURE, encoding="utf-8")
    basetemp = tmp_path / "inner-base"
    result = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider",
         "-p", "wrkslots.tests.image_teardown", "--basetemp", str(basetemp), str(inner)],
        cwd=tmp_path,
        env={
            **os.environ,
            "PYTHONPATH": str(Path(__file__).resolve().parents[2]),
            "WRKSLOTS_IMAGE_BACKEND": "fuse",
        },
        capture_output=True,
        text=True,
        check=False,
        timeout=300,
    )
    output = result.stdout + result.stderr
    assert result.returncode == 1, output
    assert "forced failure mid-mount" in output
    assert "1 failed" in output and "error" not in output.splitlines()[-1], output
    images = sorted(basetemp.rglob("*.img"))
    assert [image.name for image in images] == ["slot.img", "state.img"], output
    logs = sorted(basetemp.rglob("unmounted.log"))
    assert len(logs) == 1, output
    released = logs[0].read_text(encoding="utf-8").splitlines()
    assert [line.split()[0] for line in released] == ["state.img", "slot.img"], output
