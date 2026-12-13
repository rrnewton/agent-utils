"""Tests for the reservation image plumbing (#2814 S1).

The privileged gateway is faked throughout: ``worktreesimage._run``
is replaced by a recorder, so no sudo, mount, losetup or btrfs
command executes on the host. Real-image tests are not in this file and never in the gate: they
require explicit WRKSLOTS_ALLOW_ROOT_TESTS=1 plus a reservation-proof
opt-in, and S2 owns that throwaway proof.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from wrkslots import cli, slotimage, worktreesimage

GIB = 1024**3


class FakeRun:
    """Records argv (and stdin) and answers from a scripted table."""

    def __init__(self) -> None:
        self.calls: list[tuple[list[str], bool, str | None]] = []
        self.losetup_j: str = ""
        self.find_show: str = "/dev/loop7\n"
        self.fail_on: str | None = None

    def __call__(
        self,
        argv: list[str],
        *,
        sudo: bool = False,
        timeout: float | None = None,
        stdin: str | None = None,
    ) -> subprocess.CompletedProcess[str]:
        self.calls.append((list(argv), sudo, stdin))
        if self.fail_on is not None and argv[0] == self.fail_on:
            raise worktreesimage.WorktreesImageError(f"fake {argv[0]} failure")
        stdout = ""
        if argv[:2] == ["losetup", "-j"]:
            stdout = self.losetup_j
        elif argv[:3] == ["losetup", "--find", "--show"]:
            stdout = self.find_show
        return subprocess.CompletedProcess(argv, 0, stdout=stdout, stderr="")

    def argv0s(self) -> list[str]:
        return [call[0][0] for call in self.calls]


@pytest.fixture()
def fake_run(monkeypatch: pytest.MonkeyPatch) -> FakeRun:
    fake = FakeRun()
    monkeypatch.setattr(worktreesimage, "_run", fake)
    return fake


@pytest.fixture(autouse=True)
def empty_mount_table(monkeypatch: pytest.MonkeyPatch) -> None:
    # attach_loop consults the mount table for mounted-elsewhere
    # attachments; the host's real table must never leak into tests.
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])


@pytest.fixture()
def sys_block(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    root = tmp_path / "sys-block"
    root.mkdir()
    monkeypatch.setattr(slotimage, "SYS_BLOCK", root)
    return root


def _losetup_j(device: str, image: Path) -> str:
    """One line of REAL ``losetup -j FILE`` output (colon after device)."""

    return f"{device}: [0803]:1234 ({image})\n"


def _loop_sysfs(sys_block: Path, name: str, discard: str, backing: Path) -> None:
    queue = sys_block / name / "queue"
    queue.mkdir(parents=True, exist_ok=True)
    (queue / "discard_max_bytes").write_text(discard + "\n", encoding="utf-8")
    loop = sys_block / name / "loop"
    loop.mkdir(exist_ok=True)
    (loop / "backing_file").write_text(str(backing) + "\n", encoding="utf-8")


def _section(**overrides: object) -> dict[str, object]:
    section: dict[str, object] = {
        "path": "reservations.img",
        "size_bytes": 32 * GIB,
        "default_lane_bytes": 8 * GIB,
        "metadata_reserve_bytes": 2 * GIB,
    }
    section.update(overrides)
    return section


def _settings() -> worktreesimage.ReservationImageSettings:
    return worktreesimage.reservation_settings_from_obj(_section())


# --- settings ------------------------------------------------------------


def test_reservation_settings_required_bytes_no_choices() -> None:
    settings = _settings()
    assert settings.image_file(Path("/proj")) == Path("/proj/reservations.img")
    assert settings.default_lane_bytes == 8 * GIB
    assert settings.metadata_reserve_bytes == 2 * GIB
    assert settings.applies_on("anyhost")
    # No code defaults and no uncapped lane: each byte key is required.
    for key in ("default_lane_bytes", "metadata_reserve_bytes"):
        section = _section()
        del section[key]
        with pytest.raises(worktreesimage.WorktreesImageError, match=key):
            worktreesimage.reservation_settings_from_obj(section)
    with pytest.raises(worktreesimage.WorktreesImageError, match="exceeds size_bytes"):
        worktreesimage.reservation_settings_from_obj(
            _section(default_lane_bytes=31 * GIB)
        )
    # btrfs/kernel/simple/level-0 are the design, not config choices.
    for key in ("fs", "mount", "quota_mode", "slot_quota_bytes", "mount_at"):
        with pytest.raises(worktreesimage.WorktreesImageError, match="unknown keys"):
            worktreesimage.reservation_settings_from_obj(_section(**{key: "x"}))


def test_reservation_settings_refuse_unknown_keys_and_bad_mount() -> None:
    with pytest.raises(worktreesimage.WorktreesImageError, match="unknown keys"):
        worktreesimage.reservation_settings_from_obj(
            _section(quota_mode="full")
        )
    with pytest.raises(worktreesimage.WorktreesImageError, match="unknown keys"):
        worktreesimage.reservation_settings_from_obj(_section(mount="fuse"))
    with pytest.raises(worktreesimage.WorktreesImageError, match="size_bytes"):
        worktreesimage.reservation_settings_from_obj(
            _section(size_bytes=1024)
        )


def test_reservation_settings_machines_scope() -> None:
    settings = worktreesimage.reservation_settings_from_obj(
        _section(machines=["host-a"])
    )
    assert settings.applies_on("host-a")
    assert not settings.applies_on("host-b")


# --- attach --------------------------------------------------------------


def test_attach_loop_fresh_attach_disables_discard(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "0", image)
    device, attached = worktreesimage.attach_loop(image)
    assert (device, attached) == ("/dev/loop7", True)
    argvs = [call[0] for call in fake_run.calls]
    assert argvs[0][:2] == ["losetup", "-j"]
    assert ["losetup", "--find", "--show", "--nooverlap", str(image)] in argvs
    tee = [call for call in fake_run.calls if call[0][0] == "tee"]
    assert tee and tee[0][1] is True  # through the sudo gateway
    assert tee[0][0] == ["tee", "/sys/block/loop7/queue/discard_max_bytes"]
    assert tee[0][2] == "0"
    assert all("sh" not in argv for argv in argvs)


def test_attach_loop_reuses_single_unmounted_attachment(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image)
    _loop_sysfs(sys_block, "loop9", "0", image)
    assert worktreesimage.attach_loop(image) == ("/dev/loop9", False)
    assert "losetup" in fake_run.argv0s()
    assert not any(
        call[0][:3] == ["losetup", "--find", "--show"] for call in fake_run.calls
    )


def test_attach_loop_refuses_two_attachments(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image) + _losetup_j(
        "/dev/loop10", image
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="loop"):
        worktreesimage.attach_loop(image)


def test_attach_loop_detaches_when_discard_write_does_not_read_back_zero(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "4096", image)  # read-back never becomes 0
    with pytest.raises(worktreesimage.WorktreesImageError, match="discard"):
        worktreesimage.attach_loop(image)
    argvs = [call[0] for call in fake_run.calls]
    detach = argvs.index(["losetup", "-d", "/dev/loop7"])
    # M0: discard_max_bytes=0 is one-way, so the detached device is
    # removed from the pool, never returned trim-incapable.
    assert argvs[detach + 1][-2:] == ["remove-loop", "/dev/loop7"]
    assert argvs[detach + 1][-3].endswith("imagehelper.py")
    assert fake_run.calls[detach + 1][1] is True


def test_attach_loop_refuses_bad_device_name(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.find_show = "/dev/sda1\n"
    with pytest.raises(worktreesimage.WorktreesImageError, match="loop"):
        worktreesimage.attach_loop(image)
    assert "tee" not in fake_run.argv0s()


# --- ensure --------------------------------------------------------------


def _entry(
    mount_point: Path, *, source: str, device: str, root: str = "/"
) -> slotimage.MountEntry:
    return slotimage.MountEntry(
        mount_point=mount_point, fstype="btrfs", source=source, device=device, root=root
    )


def test_ensure_reservation_mounts_explicit_device_with_nodiscard(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "worktrees"
    control.mkdir()
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "0", image)
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "simple")
    worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    mounts = [call[0] for call in fake_run.calls if call[0][0] == "mount"]
    assert mounts == [
        [
            "mount",
            "-o",
            "compress=zstd:3,noatime,nodiscard",
            "/dev/loop7",
            str(control / ".reservations-image"),
        ]
    ]


def test_ensure_reservation_already_mounted_checks_discard(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "worktrees"
    mount_dir = control / ".reservations-image"
    mount_dir.mkdir(parents=True)
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "4096", image)
    monkeypatch.setattr(
        worktreesimage,
        "host_mount_table",
        lambda: [_entry(mount_dir, source="/dev/loop7", device="0:85")],
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="discard"):
        worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    assert fake_run.calls == []  # no root call on the refusal path


def test_ensure_reservation_refuses_non_simple_quota_mode(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "worktrees"
    control.mkdir()
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "0", image)
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "full")
    with pytest.raises(worktreesimage.WorktreesImageError, match="simple"):
        worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    argvs = [call[0] for call in fake_run.calls]
    assert ["umount", str(control / ".reservations-image")] in argvs
    assert ["losetup", "-d", "/dev/loop7"] in argvs


# --- bind records --------------------------------------------------------


def test_reservation_bind_records_are_separate_from_old_image(tmp_path: Path) -> None:
    control = tmp_path / "worktrees"
    control.mkdir()
    worktreesimage._update_bind_records(
        control, lambda records: {"old-slot": worktreesimage.BindRecord("old-slot")}
    )
    worktreesimage._update_bind_records(
        control,
        lambda records: {"new-slot": worktreesimage.BindRecord("new-slot")},
        reservation=True,
    )
    assert set(worktreesimage.load_bind_records(control)) == {"old-slot"}
    assert set(worktreesimage.load_bind_records(control, reservation=True)) == {
        "new-slot"
    }
    assert (control / "reservations" / "bind-records.json").is_file()
    assert worktreesimage.record_path(control).name == ".worktrees-image.json"
    assert worktreesimage.record_path(control, reservation=True) == (
        control / "reservations" / "bind-records.json"
    )


# --- identity + launch refusal -------------------------------------------


def _mounted_pair(tmp_path: Path, sys_block: Path) -> tuple[Path, Path, Path]:
    control = tmp_path / "worktrees"
    mount_dir = control / ".reservations-image"
    slot_path = control / "slots" / "lane-a"
    mount_dir.mkdir(parents=True)
    slot_path.mkdir(parents=True)
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "0", image)
    worktreesimage._update_bind_records(
        control,
        lambda records: {"lane-a": worktreesimage.BindRecord("lane-a")},
        reservation=True,
    )
    return control, mount_dir, slot_path


def test_identity_accepts_matching_mount_table_entry(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    entries = [
        _entry(mount_dir, source="/dev/loop7", device="0:85"),
        _entry(slot_path, source="/dev/loop7", device="0:85", root="/lane-a"),
    ]
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=entries, ino=256
    )
    assert reason is None


def test_identity_refuses_unmounted_and_wrong_backing(
    tmp_path: Path, sys_block: Path
) -> None:
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=[], ino=256
    )
    assert reason is not None and "not mounted" in reason
    other = tmp_path / "other.img"
    other.write_bytes(b"y")
    _loop_sysfs(sys_block, "loop8", "0", other)
    entries = [
        _entry(mount_dir, source="/dev/loop8", device="0:86"),
        _entry(slot_path, source="/dev/loop8", device="0:86", root="/lane-a"),
    ]
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=entries, ino=256
    )
    assert reason is not None and "backed by" in reason


def test_identity_refuses_wrong_root_and_non_subvolume(
    tmp_path: Path, sys_block: Path
) -> None:
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    entries = [
        _entry(mount_dir, source="/dev/loop7", device="0:85"),
        _entry(slot_path, source="/dev/loop7", device="0:85", root="/other"),
    ]
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=entries, ino=256
    )
    assert reason is not None
    entries[1] = _entry(slot_path, source="/dev/loop7", device="0:85", root="/lane-a")
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=entries, ino=999
    )
    assert reason is not None and "subvolume" in reason


def test_launch_refusal_names_the_identity_failure(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, _mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])
    with pytest.raises(worktreesimage.WorktreesImageError, match="lane-a"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, _settings(), tmp_path
        )


def test_launch_check_ignores_slots_without_reservation_records(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "worktrees"
    control.mkdir()
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])
    # No reservation record for the slot: not a reservation slot, no refusal.
    worktreesimage.assert_reservation_launch_ok(
        control, "plain-slot", tmp_path / "plain", _settings(), tmp_path
    )


# --- config --------------------------------------------------------------


def test_config_key_absent_keeps_todays_behaviour(tmp_path: Path) -> None:
    settings, skipped = cli._parse_reservation_image({}, tmp_path, tmp_path / "w", "host-a")
    assert settings is None and skipped is None


def test_config_key_parses_and_scopes_by_machine(tmp_path: Path) -> None:
    raw = {
        "reservation_image": _section(machines=["host-a"])
    }
    settings, skipped = cli._parse_reservation_image(raw, tmp_path, tmp_path / "w", "host-a")
    assert settings is not None and settings.size_bytes == 32 * GIB
    settings, skipped = cli._parse_reservation_image(raw, tmp_path, tmp_path / "w", "host-b")
    assert settings is None and skipped is not None and "host-b" in skipped


def test_old_reader_refuses_the_new_key_by_name() -> None:
    # The exclusion mechanism: a reader whose allowed set predates the
    # key refuses it naming the key (existing _exact_keys behaviour).
    with pytest.raises(cli.StateError, match="reservation_image"):
        cli._exact_keys(
            {"reservation_image": {}},
            required=set(),
            optional={"worktrees_image"},
            label="configuration",
        )


def test_attach_loop_refuses_attachment_mounted_elsewhere(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image)
    _loop_sysfs(sys_block, "loop9", "0", image)
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    monkeypatch.setattr(
        worktreesimage,
        "host_mount_table",
        lambda: [_entry(elsewhere, source="/dev/loop9", device="0:85")],
    )
    mount_point = tmp_path / "worktrees" / ".reservations-image"
    with pytest.raises(worktreesimage.WorktreesImageError, match="mounted at"):
        worktreesimage.attach_loop(image, mount_point=mount_point)
    assert not any(call[0][0] == "tee" for call in fake_run.calls)


def test_attach_loop_crash_then_ensure_reuses_one_device(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Crash after attach, before mount: the device stays attached and
    # unmounted. The next ensure reuses it (one device total) and
    # mounts, discard disabled.
    control = tmp_path / "worktrees"
    control.mkdir()
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image)
    _loop_sysfs(sys_block, "loop9", "0", image)
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "simple")
    worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    assert not any(
        call[0][:3] == ["losetup", "--find", "--show"] for call in fake_run.calls
    )
    mounts = [call[0] for call in fake_run.calls if call[0][0] == "mount"]
    assert mounts and mounts[0][3] == "/dev/loop9"


def test_old_image_ensure_binds_never_binds_reservation_only_slot(
    tmp_path: Path, fake_run: FakeRun
) -> None:
    control = tmp_path / "worktrees"
    slots = control / "slots"
    mount_dir = control / ".slots-image"
    (mount_dir / "new-slot").mkdir(parents=True)
    (slots / "new-slot").mkdir(parents=True)
    worktreesimage._update_bind_records(
        control,
        lambda records: {"new-slot": worktreesimage.BindRecord("new-slot")},
        reservation=True,
    )
    actions = worktreesimage.ensure_binds(control, mount_dir, slots)
    assert actions == []
    assert fake_run.calls == []


def test_launch_refusal_through_run_and_shell_command(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import imagecmd

    control, _mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])

    class FakeConfig:
        pass

    config = FakeConfig()
    config.control = control  # type: ignore[attr-defined]
    config.root = tmp_path  # type: ignore[attr-defined]
    config.reservation_image = _settings()  # type: ignore[attr-defined]
    monkeypatch.setattr(
        cli, "_slot_directory", lambda _c, _s, _t: slot_path
    )
    with pytest.raises(Exception, match="lane-a"):
        imagecmd._assert_reservation_launch(config, "lane-a", "agent")


def test_launch_refuses_discard_capable_standing_mount(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    image = tmp_path / "reservations.img"
    _loop_sysfs(sys_block, "loop7", "4096", image)
    entries = [
        _entry(mount_dir, source="/dev/loop7", device="0:85"),
        _entry(slot_path, source="/dev/loop7", device="0:85", root="/lane-a"),
    ]
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: entries)
    with pytest.raises(worktreesimage.WorktreesImageError, match="discard-capable"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, _settings(), tmp_path
        )


def test_launch_refuses_record_without_config_key(
    tmp_path: Path, sys_block: Path
) -> None:
    control, _mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    with pytest.raises(worktreesimage.WorktreesImageError, match="not configured"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, None, tmp_path
        )


def test_key_absent_load_runs_no_reservation_calls(
    tmp_path: Path, fake_run: FakeRun, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "proj"
    (root / "worktrees" / "slots").mkdir(parents=True)
    (root / "bin").mkdir()
    liveness = root / "bin" / "agent-liveness"
    liveness.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    liveness.chmod(0o755)
    (root / ".wrkslots.yml").write_text(
        "schema: 2\nmachine: host-a\nworktrees_dir: worktrees/slots\n"
        "layout: flat\ndefault_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 3600\nliveness_command: bin/agent-liveness\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(worktreesimage, "ensure_image_mounted", lambda *a: None)
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a, **k: [])
    config = cli._load_config(str(root), None)
    assert config.reservation_image is None
    assert config.reservation_image_state == "disabled"
    assert fake_run.calls == []


def test_key_absent_render_footer_is_byte_identical() -> None:
    payload = {
        "schema": 2,
        "machine": "host-a",
        "worktrees_dir": "worktrees/slots",
        "layout": "flat",
        "default_remote": "origin",
        "default_landed_ref": "refs/remotes/origin/main",
        "heartbeat_ttl_seconds": 3600,
        "liveness_command": "bin/agent-liveness",
    }
    rendered = cli.render_config(payload, "yaml")
    assert "reservation_image" not in rendered
    lines = rendered.splitlines()
    start = next(i for i, line in enumerate(lines) if "Optional keys not set" in line)
    footer = " ".join(lines[start:])
    assert "worktrees_image" in footer
    # Byte-identity against a rendering whose tables predate the key:
    # strip reservation_image from both tables and re-render.
    docs = {k: v for k, v in cli.CONFIG_KEY_DOCS.items() if k != "reservation_image"}
    optional = {k for k in cli.OPTIONAL_CONFIG_KEYS if k != "reservation_image"}
    with pytest.MonkeyPatch.context() as mp:
        mp.setattr(cli, "CONFIG_KEY_DOCS", docs)
        mp.setattr(cli, "OPTIONAL_CONFIG_KEYS", optional)
        assert cli.render_config(payload, "yaml") == rendered


def test_ensure_quota_failure_keeps_reused_device_attached(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A device this call reused (not attached) is not detached when
    # the mount/quota step fails: ensure owns only its own attach.
    control = tmp_path / "worktrees"
    control.mkdir()
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image)
    _loop_sysfs(sys_block, "loop9", "0", image)
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "full")
    with pytest.raises(worktreesimage.WorktreesImageError, match="simple"):
        worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    argvs = [call[0] for call in fake_run.calls]
    assert ["umount", str(control / ".reservations-image")] in argvs
    assert not any(call[0][:2] == ["losetup", "-d"] for call in fake_run.calls)


def test_launch_refusal_wired_through_cmd_run(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import argparse

    from wrkslots import imagecmd

    control, _mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])

    class FakeConfig:
        pass

    config = FakeConfig()
    config.control = control  # type: ignore[attr-defined]
    config.root = tmp_path  # type: ignore[attr-defined]
    config.reservation_image = _settings()  # type: ignore[attr-defined]
    config.sandbox_settings = object()  # type: ignore[attr-defined]
    monkeypatch.setattr(imagecmd, "_config", lambda _args: config)
    monkeypatch.setattr(
        imagecmd, "slot_view", lambda *a, **k: object()
    )
    monkeypatch.setattr(cli, "_slot_directory", lambda _c, _s, _t: slot_path)
    monkeypatch.setattr(imagecmd, "_override_settings", lambda s, _a: s)
    args = argparse.Namespace(
        slot="lane-a",
        slot_type="agent",
        git_config_policy=None,
        checkout_alias=None,
        deadline_monotonic_ns=None,
        format=None,
        in_scope=None,
        expect_slices=None,
        expect_writable=None,
        expect_masks=None,
        closed_set=False,
        place_only=False,
        command=["true"],
        cwd=None,
        print_only=False,
    )
    with pytest.raises(Exception, match="lane-a"):
        imagecmd._cmd_run(args)


def test_launch_refusal_without_config_key_through_imagecmd(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import imagecmd

    control, _mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)

    class FakeConfig:
        pass

    config = FakeConfig()
    config.control = control  # type: ignore[attr-defined]
    config.root = tmp_path  # type: ignore[attr-defined]
    config.reservation_image = None  # type: ignore[attr-defined]
    monkeypatch.setattr(cli, "_slot_directory", lambda _c, _s, _t: slot_path)
    with pytest.raises(Exception, match="not configured"):
        imagecmd._assert_reservation_launch(config, "lane-a", "agent")


def test_load_config_warns_once_on_reservation_ensure_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = tmp_path / "proj"
    (root / "worktrees" / "slots").mkdir(parents=True)
    (root / "bin").mkdir()
    liveness = root / "bin" / "agent-liveness"
    liveness.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    liveness.chmod(0o755)
    (root / "reservations.img").write_bytes(b"x")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\nmachine: host-a\nworktrees_dir: worktrees/slots\n"
        "layout: flat\ndefault_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 3600\nliveness_command: bin/agent-liveness\n"
        "reservation_image: {path: reservations.img, size_bytes: 2147483648, "
        "default_lane_bytes: 67108864, metadata_reserve_bytes: 67108864}\n",
        encoding="utf-8",
    )

    def fail_ensure(*_a: object) -> None:
        raise worktreesimage.WorktreesImageError("discard-capable stand-in")

    monkeypatch.setattr(
        worktreesimage, "ensure_reservation_image_mounted", fail_ensure
    )
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a, **k: [])
    monkeypatch.setattr(
        worktreesimage,
        "host_mount_table",
        lambda: [
            _entry(
                root / "worktrees" / ".reservations-image",
                source="/dev/loop7",
                device="0:85",
            )
        ],
    )
    (root / "worktrees" / ".reservations-image").mkdir(parents=True, exist_ok=True)
    config = cli._load_config(str(root), None)
    assert config.reservation_image_state == worktreesimage.MOUNTED
    err = capsys.readouterr().err
    assert "reservation image not usable: discard-capable stand-in" in err
    cli._load_config(str(root), None)
    assert "reservation image not usable" not in capsys.readouterr().err


def test_ignorable_keys_must_not_list_reservation_image(tmp_path: Path) -> None:
    with pytest.raises(cli.StateError, match="must not list reservation_image"):
        cli._forward_compatible_config(
            {"ignorable_keys": ["reservation_image"], "reservation_image": _section()},
            tmp_path / ".wrkslots.yml",
        )


def test_remove_loop_number_only_unbound_discard_disabled(tmp_path: Path) -> None:
    from wrkslots import imagehelper

    queue = tmp_path / "loop7" / "queue"
    queue.mkdir(parents=True)
    (queue / "discard_max_bytes").write_text("0\n", encoding="utf-8")
    assert imagehelper._remove_loop_number("/dev/loop7", str(tmp_path)) == 7
    (queue / "discard_max_bytes").write_text("4096\n", encoding="utf-8")
    with pytest.raises(imagehelper.HelperError, match="discard-capable"):
        imagehelper._remove_loop_number("/dev/loop7", str(tmp_path))
    (queue / "discard_max_bytes").write_text("0\n", encoding="utf-8")
    loop = tmp_path / "loop7" / "loop"
    loop.mkdir()
    (loop / "backing_file").write_text("/img\n", encoding="utf-8")
    with pytest.raises(imagehelper.HelperError, match="still bound"):
        imagehelper._remove_loop_number("/dev/loop7", str(tmp_path))
    with pytest.raises(imagehelper.HelperError, match="whole loop"):
        imagehelper._remove_loop_number("/dev/sda", str(tmp_path))


def test_standing_discard_option_and_foreign_mount_refuse(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, mount_dir, _slot = _mounted_pair(tmp_path, sys_block)
    entry = _entry(mount_dir, source="/dev/loop7", device="0:85")
    object.__setattr__(entry, "super_options", "rw,discard=sync")
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [entry])
    with pytest.raises(
        worktreesimage.WorktreesImageError, match="reservation-image-discard-capable"
    ):
        worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    object.__setattr__(entry, "super_options", "rw,noatime")
    foreign = _entry(tmp_path / "elsewhere", source="/dev/loop7", device="0:85")
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [entry, foreign])
    with pytest.raises(
        worktreesimage.WorktreesImageError, match="reservation-image-identity-mismatch"
    ):
        worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())


def test_malformed_reservation_records_refuse_launch(tmp_path: Path) -> None:
    control = tmp_path / "worktrees"
    path = worktreesimage.record_path(control, reservation=True)
    path.parent.mkdir(parents=True)
    path.write_text("{not json", encoding="utf-8")
    with pytest.raises(worktreesimage.WorktreesImageError, match="malformed reservation"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", tmp_path / "lane-a", None, tmp_path
        )


def test_read_only_load_classifies_without_establishing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "proj"
    (root / "worktrees" / "slots").mkdir(parents=True)
    (root / "bin").mkdir()
    liveness = root / "bin" / "agent-liveness"
    liveness.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    liveness.chmod(0o755)
    (root / ".wrkslots.yml").write_text(
        "schema: 2\nmachine: host-a\nworktrees_dir: worktrees/slots\n"
        "layout: flat\ndefault_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 3600\nliveness_command: bin/agent-liveness\n"
        "reservation_image: {path: reservations.img, size_bytes: 2147483648, "
        "default_lane_bytes: 67108864, metadata_reserve_bytes: 67108864}\n",
        encoding="utf-8",
    )

    def boom(*_a: object, **_k: object) -> None:
        raise AssertionError("read-only load established the reservation image")

    monkeypatch.setattr(worktreesimage, "ensure_reservation_image_mounted", boom)
    monkeypatch.setattr(worktreesimage, "ensure_binds", boom)
    config = cli._load_config(str(root), None, mount_images=False, establish_binds=False)
    assert config.reservation_image is not None
    assert config.reservation_image_state == worktreesimage.MISSING


def test_rust_writer_gate_classifies_every_verb() -> None:
    # Source inventory beside the exhaustive Rust match: every clap
    # variant is classified once, and the Python-only run spellings
    # stay refused in translation.
    import re

    text = (
        Path(__file__).resolve().parents[3] / "rs" / "wrkslotsd" / "src" / "cli.rs"
    ).read_text(encoding="utf-8")
    group = ""
    variants: set[tuple[str, str]] = set()
    for line in text.splitlines():
        if line.startswith("pub(crate) fn reservation_writer_verb"):
            break
        matched = re.match(r"pub\(crate\) enum (\w+)", line)
        if matched:
            group = matched.group(1)
        variant = re.match(r"    ([A-Z][A-Za-z]+)( \{|,)", line)
        if variant and group in ("Writers", "Readers", "Recovery", "Lifecycle"):
            variants.add((group, variant.group(1)))
    gate = text.split("pub(crate) fn reservation_writer_verb")[1].split(
        "pub(crate) fn dispatch"
    )[0]
    classified = re.findall(r"Command::(\w+)\(\w+::(\w+)", gate)
    assert set(classified) == variants
    assert len(classified) == len(variants)
    for verb in ("run", "box", "init", "clean-caches"):
        assert f'"{verb}"' in text.split("const PY_ONLY")[1].split("];")[0]
