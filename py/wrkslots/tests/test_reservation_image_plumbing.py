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
        self.losetup_j_after: str | None = None
        self.found = False
        self.find_show: str = "/dev/loop7\n"
        self.fail_on: str | None = None
        self.verify_fail_devices: set[str] = set()
        self.fail_helper: dict[str, str] = {}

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
        if argv[:1] == ["--"]:  # the root image helper
            operation, device = argv[4], argv[5]
            if operation in self.fail_helper:
                raise worktreesimage.WorktreesImageError(self.fail_helper[operation])
            if operation == "verify-loop" and device in self.verify_fail_devices:
                raise worktreesimage.WorktreesImageError(
                    f"{device} is not backed by {argv[6]}"
                )
        stdout = ""
        if argv[:2] == ["losetup", "-j"]:
            if self.found:
                stdout = (
                    self.losetup_j_after
                    if self.losetup_j_after is not None
                    else f"{self.find_show.strip()}: [0803]:1234 ({argv[2]})\n"
                )
            else:
                stdout = self.losetup_j
        elif argv[:3] == ["losetup", "--find", "--show"]:
            self.found = True
            stdout = self.find_show
        return subprocess.CompletedProcess(argv, 0, stdout=stdout, stderr="")

    def argv0s(self) -> list[str]:
        return [call[0][0] for call in self.calls]


@pytest.fixture(autouse=True)
def fake_run(monkeypatch: pytest.MonkeyPatch) -> FakeRun:
    fake = FakeRun()
    monkeypatch.setattr(worktreesimage, "_run", fake)
    return fake


@pytest.fixture(autouse=True)
def simple_quota(monkeypatch: pytest.MonkeyPatch) -> None:
    # Standing/launch re-prove quotas through sudo btrfs; tests that
    # judge quota itself override this.
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "simple")


@pytest.fixture(autouse=True)
def attested(monkeypatch: pytest.MonkeyPatch) -> None:
    # S2 extent attestation has its own suite; plumbing fixtures are
    # dummy files, so prove them by fiat here.
    monkeypatch.setattr(
        worktreesimage,
        "attest_reservation_image",
        lambda _path, size: worktreesimage.ReservationAttestation(
            size, size, size, 1, True, ()
        ),
    )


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
    # Not --nooverlap: that would return a racing hand's attachment
    # as if it were this call's own (see the race test below).
    assert ["losetup", "--find", "--show", str(image)] in argvs
    helper = [argv for argv in argvs if argv[:1] == ["--"]]
    assert helper and helper[0][2] == "-I"
    assert helper[0][3].endswith("imagehelper.py")
    assert helper[0][4:] == ["verify-loop", "/dev/loop7", str(image)]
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
    # M0: discard_max_bytes=0 is one-way, so one helper operation
    # re-proves the backing, detaches, and removes the device from
    # the pool, never returning it trim-incapable.
    detach = [call for call in fake_run.calls if "detach-remove-loop" in call[0]]
    assert len(detach) == 1 and detach[0][1] is True
    assert detach[0][0][0] == "--"
    assert detach[0][0][4:] == ["detach-remove-loop", "/dev/loop7", str(image)]
    assert not any(call[0][:2] == ["losetup", "-d"] for call in fake_run.calls)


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
    assert any("detach-remove-loop" in argv for argv in argvs)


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
    fake = worktreesimage._run
    if isinstance(fake, FakeRun):
        fake.losetup_j = _losetup_j("/dev/loop7", image)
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
    tmp_path: Path, sys_block: Path, fake_run: FakeRun
) -> None:
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=[], ino=256
    )
    assert reason is not None and "not mounted" in reason
    other = tmp_path / "other.img"
    other.write_bytes(b"y")
    _loop_sysfs(sys_block, "loop8", "0", other)
    # Kernel identity, not the rendered path: the helper refuses.
    fake_run.verify_fail_devices = {"/dev/loop8"}
    entries = [
        _entry(mount_dir, source="/dev/loop8", device="0:86"),
        _entry(slot_path, source="/dev/loop8", device="0:86", root="/lane-a"),
    ]
    reason = worktreesimage.reservation_slot_identity(
        slot_path, control, _settings(), tmp_path, entries=entries, ino=256
    )
    assert reason is not None and "not backed by" in reason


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


def test_exact_keys_mechanism_and_deployment_fence() -> None:
    # Not an old-reader proof: an old reader handed ignorable_keys
    # naming the key would ignore it, so deployment order (reader
    # first, key never ignorable) is the fence, and this code refuses
    # to write that combination (test_ignorable_keys_... below). Here
    # only the exact-keys mechanism a reader without the key applies.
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
    established: list[str] = []
    monkeypatch.setattr(
        worktreesimage, "ensure_image_mounted", lambda *a: established.append("image")
    )
    monkeypatch.setattr(
        worktreesimage,
        "ensure_reservation_image_mounted",
        lambda *a: established.append("reservation"),
    )
    def binds(*_a: object, **_k: object) -> list[str]:
        established.append("binds")
        return []

    monkeypatch.setattr(worktreesimage, "ensure_binds", binds)
    config = cli._load_config(str(root), None)
    assert established == []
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
    assert not any("detach-remove-loop" in call[0] for call in fake_run.calls)


def test_launch_refusal_wired_through_cmd_run(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import argparse

    from wrkslots import imagecmd, sandbox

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
    # The real view type, not an object(): _cmd_run judges the
    # reservation launch by the type the view carries (#3132), and
    # the args below name no type at all, as the parser hands them
    # over when --slot-type is omitted.
    view = sandbox.SlotView(
        slot="lane-a",
        slot_type="agent",
        slot_path=slot_path,
        state_directory=control / "slot-state" / "agent" / "lane-a",
        git_directories=(),
        control_directory=control,
        representation="worktree",
    )
    monkeypatch.setattr(imagecmd, "slot_view", lambda *a, **k: view)
    judged: list[str] = []

    def slot_directory(_c: object, _s: str, slot_type: str) -> Path:
        judged.append(slot_type)
        return slot_path

    monkeypatch.setattr(cli, "_slot_directory", slot_directory)
    monkeypatch.setattr(imagecmd, "_override_settings", lambda s, _a: s)
    args = argparse.Namespace(
        slot="lane-a",
        slot_type=None,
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
    assert judged == ["agent"]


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


def test_helper_loop_status_is_kernel_identity(tmp_path: Path) -> None:
    import os

    from wrkslots import imagehelper

    image = tmp_path / "res.img"
    image.write_bytes(b"x")
    info = image.stat()
    dev = (os.major(info.st_dev), os.minor(info.st_dev))
    plain = (dev, info.st_ino, 0, 0, 0)
    imagehelper._check_loop_status("/dev/loop7", plain, str(image), info)
    # Another inode (what a symlink swapped in at the rendered sysfs
    # path would hide), an offset, a size limit, and read-only refuse.
    for status in (
        (dev, info.st_ino + 1, 0, 0, 0),
        ((dev[0], dev[1] + 1), info.st_ino, 0, 0, 0),
        (dev, info.st_ino, 4096, 0, 0),
        (dev, info.st_ino, 0, 4096, 0),
        (dev, info.st_ino, 0, 0, imagehelper._LO_FLAGS_READ_ONLY),
    ):
        with pytest.raises(imagehelper.HelperError):
            imagehelper._check_loop_status("/dev/loop7", status, str(image), info)
    assert imagehelper._loop_number("/dev/loop7") == 7
    for device in ("/dev/sda", "/dev/loop7p1", "loop7", "/dev/loop", "/dev/loop²"):
        with pytest.raises(imagehelper.HelperError, match="whole loop"):
            imagehelper._loop_number(device)
    # No unverified removal operation survives in the helper table.
    assert "remove-loop" not in imagehelper._OPERATIONS
    assert {"verify-loop", "detach-remove-loop"} <= set(imagehelper._OPERATIONS)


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


# --- cold-review folds: standing quota, race, records, box --------------


def _standing(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[Path, Path, Path, list[slotimage.MountEntry]]:
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    entries = [
        _entry(mount_dir, source="/dev/loop7", device="0:85"),
        _entry(slot_path, source="/dev/loop7", device="0:85", root="/lane-a"),
    ]
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: entries)
    return control, mount_dir, slot_path, entries


def test_standing_full_quota_refuses_ensure_and_launch(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, _mount, slot_path, _e = _standing(tmp_path, sys_block, monkeypatch)
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "full")
    with pytest.raises(worktreesimage.WorktreesImageError, match="quota mode is full"):
        worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    with pytest.raises(worktreesimage.WorktreesImageError, match="quota mode is full"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, _settings(), tmp_path
        )


def test_standing_no_quota_ensure_enables_simple_launch_refuses(
    tmp_path: Path, sys_block: Path, fake_run: FakeRun, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, _mount, slot_path, _e = _standing(tmp_path, sys_block, monkeypatch)
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: "none")
    with pytest.raises(worktreesimage.WorktreesImageError, match="quota mode is none"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, _settings(), tmp_path
        )
    modes = iter(["none", "simple"])
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *a: next(modes))
    worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    assert any(
        call[0][:4] == ["btrfs", "quota", "enable", "--simple"]
        for call in fake_run.calls
    )


def test_read_only_image_or_slot_mount_refuses(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, _mount, slot_path, entries = _standing(tmp_path, sys_block, monkeypatch)
    for index in (0, 1):
        object.__setattr__(entries[index], "options", "ro,noatime")
        reason = worktreesimage.reservation_slot_identity(
            slot_path, control, _settings(), tmp_path, entries=entries, ino=256
        )
        assert reason is not None and "read-only" in reason
        object.__setattr__(entries[index], "options", "rw,noatime")


def test_attach_race_detaches_only_own_device_and_surfaces_failure(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    _loop_sysfs(sys_block, "loop7", "0", image)
    # Another hand attached loop9 in the census-to-attach race.
    fake_run.losetup_j_after = _losetup_j("/dev/loop7", image) + _losetup_j(
        "/dev/loop9", image
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="loop9"):
        worktreesimage.attach_loop(image)
    detach = [call[0] for call in fake_run.calls if "detach-remove-loop" in call[0]]
    assert [argv[5] for argv in detach] == ["/dev/loop7"]
    fake_run.found = False
    fake_run.fail_helper = {"detach-remove-loop": "device busy"}
    with pytest.raises(
        worktreesimage.WorktreesImageError, match="also failed: device busy"
    ):
        worktreesimage.attach_loop(image)


def test_reused_unverified_device_is_not_detached(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path
) -> None:
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image)
    fake_run.verify_fail_devices = {"/dev/loop9"}
    _loop_sysfs(sys_block, "loop9", "0", image)
    with pytest.raises(worktreesimage.WorktreesImageError, match="not backed"):
        worktreesimage.attach_loop(image)
    assert not any("detach-remove-loop" in call[0] for call in fake_run.calls)


def test_reservation_records_fail_closed_and_validate_shape(tmp_path: Path) -> None:
    import json as _json

    control = tmp_path / "worktrees"
    path = worktreesimage.record_path(control, reservation=True)
    path.parent.mkdir(parents=True)
    path.symlink_to(tmp_path / "missing.json")  # broken symlink, not absence
    with pytest.raises(worktreesimage.WorktreesImageError, match="malformed reservation"):
        worktreesimage.load_bind_records(control, reservation=True)
    path.unlink()
    path.mkdir()
    with pytest.raises(worktreesimage.WorktreesImageError, match="not a regular"):
        worktreesimage.load_bind_records(control, reservation=True)
    path.rmdir()
    slots = tmp_path / "slots"
    bad: list[object] = [
        {"binds": {"../../evil": {"subvolume": "../../evil"}}},
        {"binds": {"lane-a": {"subvolume": "../../etc"}}},
        {"binds": {"lane-a": {"subvolume": "other"}}},
        {"binds": {"lane-a": "lane-a"}},
        {"binds": {"lane-a": {"subvolume": "lane-a", "target": "/etc"}}},
        {"binds": {"lane-a": {"subvolume": "lane-a", "target": "relative/lane-a"}}},
        {"binds": {"lane-a": {"subvolume": "lane-a", "target": f"{slots}/../lane-a"}}},
        {"binds": {"lane-a": {"subvolume": "lane-a", "mount_id": True}}},
        {"binds": {"lane-a": {"subvolume": "lane-a", "extra": 1}}},
        {"binds": {}, "extra": 1},
    ]
    for payload in bad:
        path.write_text(_json.dumps(payload), encoding="utf-8")
        with pytest.raises(
            worktreesimage.WorktreesImageError, match="malformed reservation"
        ):
            worktreesimage.load_bind_records(control, reservation=True)
    real = tmp_path / "real.json"
    real.write_text('{"binds": {}}', encoding="utf-8")
    path.unlink()
    path.symlink_to(real)  # a live symlink is refused too
    with pytest.raises(worktreesimage.WorktreesImageError, match="malformed reservation"):
        worktreesimage.load_bind_records(control, reservation=True)


def test_record_target_outside_slot_roots_refuses_before_sudo(
    tmp_path: Path, fake_run: FakeRun
) -> None:
    control = tmp_path / "worktrees"
    slots = control / "slots"
    slots.mkdir(parents=True)
    worktreesimage._update_bind_records(
        control,
        lambda r: {
            "lane-a": worktreesimage.BindRecord(
                "lane-a", target=str(tmp_path / "elsewhere" / "lane-a")
            )
        },
        reservation=True,
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="outside the slot roots"):
        worktreesimage.ensure_binds(
            control, control / ".reservations-image", slots, reservation=True
        )
    assert fake_run.calls == []


def test_launch_checks_records_by_target_as_well_as_name(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, _mount, slot_path = _mounted_pair(tmp_path, sys_block)
    # Re-key the record so only its target names this path.
    worktreesimage._update_bind_records(
        control,
        lambda r: {"lane-a": worktreesimage.BindRecord("lane-a", target=str(slot_path))},
        reservation=True,
    )
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])
    with pytest.raises(worktreesimage.WorktreesImageError, match="recorded reservation target"):
        worktreesimage.assert_reservation_launch_ok(
            control, "other", slot_path, _settings(), tmp_path
        )
    # A named record pointing at another root never launches here.
    worktreesimage._update_bind_records(
        control,
        lambda r: {
            "lane-a": worktreesimage.BindRecord(
                "lane-a", target=str(tmp_path / "validate" / "lane-a")
            )
        },
        reservation=True,
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="recorded at"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, _settings(), tmp_path
        )


def test_box_cwd_inside_unproven_reservation_slot_refuses(
    tmp_path: Path, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import argparse

    from wrkslots import imagecmd

    control, _mount, slot_path = _mounted_pair(tmp_path, sys_block)
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: [])
    roots = (slot_path.parent,)
    with pytest.raises(worktreesimage.WorktreesImageError, match="lane-a"):
        worktreesimage.assert_reservation_box_cwd_ok(
            control, slot_path / "sub", _settings(), tmp_path, roots
        )
    worktreesimage.assert_reservation_box_cwd_ok(
        control, tmp_path, _settings(), tmp_path, roots
    )

    class FakeConfig:
        pass

    config = FakeConfig()
    config.control = control  # type: ignore[attr-defined]
    config.root = tmp_path  # type: ignore[attr-defined]
    config.worktrees = slot_path.parent  # type: ignore[attr-defined]
    config.validate_root = None  # type: ignore[attr-defined]
    config.reservation_image = _settings()  # type: ignore[attr-defined]
    config.sandbox_settings = object()  # type: ignore[attr-defined]
    monkeypatch.setattr(imagecmd, "_config", lambda _args: config)
    monkeypatch.setattr(imagecmd, "_override_settings", lambda s, _a: s)
    monkeypatch.setattr(imagecmd, "box_view", lambda *a: object())
    # box: the settings object is only read after the cwd check.
    class Settings:
        coordinator_writable = "project"

    config.sandbox_settings = Settings()  # type: ignore[attr-defined]
    args = argparse.Namespace(
        name="coord", cwd=str(slot_path), command=["true"], print_only=False
    )
    with pytest.raises(Exception, match="lane-a"):
        imagecmd._cmd_box(args)
    shell = argparse.Namespace(
        box=True, slot=None, slot_type=None, name="coord", cwd=str(slot_path),
        command=[], checkout_alias=None, raw_arguments=[],
    )
    with pytest.raises(Exception, match="lane-a"):
        imagecmd._cmd_shell_command(shell)


def test_reservation_bytes_are_i64_in_both_editions() -> None:
    for key in ("size_bytes", "default_lane_bytes", "metadata_reserve_bytes"):
        with pytest.raises(worktreesimage.WorktreesImageError, match=key):
            worktreesimage.reservation_settings_from_obj(
                _section(**{key: 2**63 + 5, "size_bytes": 2**63 - 1}
                           if key != "size_bytes" else {key: 2**63 + 5})
            )

def test_standing_second_attachment_refuses(
    tmp_path: Path, sys_block: Path, fake_run: FakeRun, monkeypatch: pytest.MonkeyPatch
) -> None:
    control, _mount, slot_path, _e = _standing(tmp_path, sys_block, monkeypatch)
    fake_run.losetup_j += _losetup_j("/dev/loop9", tmp_path / "reservations.img")
    with pytest.raises(worktreesimage.WorktreesImageError, match="loop9"):
        worktreesimage.assert_reservation_launch_ok(
            control, "lane-a", slot_path, _settings(), tmp_path
        )


@pytest.mark.parametrize("reservation", [False, True])
def test_fifo_record_refuses_without_blocking(
    tmp_path: Path, reservation: bool
) -> None:
    # Opening a FIFO for read blocks until a writer appears, so the
    # non-regular check must be reachable: both record files refuse
    # at once, the key-absent old image included (#2814 review).
    import os

    control = tmp_path / "worktrees"
    path = worktreesimage.record_path(control, reservation=reservation)
    path.parent.mkdir(parents=True)
    os.mkfifo(path)
    with pytest.raises(worktreesimage.WorktreesImageError, match="not a regular"):
        worktreesimage.load_bind_records(control, reservation=reservation)


def test_ensure_remounts_root_while_slot_binds_live(
    tmp_path: Path, fake_run: FakeRun, sys_block: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Unmounting the root leaves the image's own subvolume binds
    # keeping the superblock and loop alive; those binds are not a
    # foreign mount, so ensure mounts the root again instead of
    # demanding healthy slots be unbound first. A second root
    # elsewhere still refuses with no tee (the mounted-elsewhere
    # test above, whose entry's root is "/").
    control = tmp_path / "worktrees"
    slot_path = control / "slots" / "lane-a"
    slot_path.mkdir(parents=True)
    image = tmp_path / "reservations.img"
    image.write_bytes(b"x")
    fake_run.losetup_j = _losetup_j("/dev/loop9", image)
    _loop_sysfs(sys_block, "loop9", "0", image)
    monkeypatch.setattr(
        worktreesimage,
        "host_mount_table",
        lambda: [_entry(slot_path, source="/dev/loop9", device="0:85", root="/lane-a")],
    )
    worktreesimage.ensure_reservation_image_mounted(tmp_path, control, _settings())
    mounts = [call[0] for call in fake_run.calls if call[0][0] == "mount"]
    assert mounts and mounts[0][3:] == [
        "/dev/loop9",
        str(control / ".reservations-image"),
    ]
    assert not any(
        call[0][:3] == ["losetup", "--find", "--show"] for call in fake_run.calls
    )


def test_stacked_image_or_slot_mounts_refuse_in_either_table_order(
    tmp_path: Path, sys_block: Path
) -> None:
    # Mountinfo table order is not stacking evidence (#2178), so a
    # wrong layer listed before the correct one must not pass as
    # the topmost: more than one entry at either point refuses,
    # identical duplicates included.
    control, mount_dir, slot_path = _mounted_pair(tmp_path, sys_block)
    image = _entry(mount_dir, source="/dev/loop7", device="0:85")
    slot = _entry(slot_path, source="/dev/loop7", device="0:85", root="/lane-a")
    wrong_image = _entry(mount_dir, source="/dev/loop8", device="0:86", root="/other")
    wrong_slot = _entry(slot_path, source="/dev/loop8", device="0:86", root="/other")
    for entries in (
        [wrong_image, image, slot],
        [image, wrong_image, slot],
        [image, wrong_slot, slot],
        [image, slot, wrong_slot],
        [image, slot, slot],
    ):
        reason = worktreesimage.reservation_slot_identity(
            slot_path, control, _settings(), tmp_path, entries=entries, ino=256
        )
        assert reason is not None and "stacked" in reason, entries


@pytest.mark.parametrize(
    "kind", ["symlink-target", "dangling-target", "file-target", "symlink-source"]
)
def test_reservation_bind_symlink_or_non_directory_refuses_before_sudo(
    tmp_path: Path, fake_run: FakeRun, kind: str
) -> None:
    # Lexical containment is not enough: sudo mount --bind would
    # follow a symlink at the recorded target, or at the subvolume
    # source, onto a directory outside the slot roots.
    control = tmp_path / "worktrees"
    slots = control / "slots"
    mount_dir = control / ".reservations-image"
    outside = tmp_path / "outside"
    outside.mkdir()
    slots.mkdir(parents=True)
    if kind == "symlink-source":
        mount_dir.mkdir(parents=True)
        (mount_dir / "lane-a").symlink_to(outside)
    else:
        (mount_dir / "lane-a").mkdir(parents=True)
        if kind == "symlink-target":
            (slots / "lane-a").symlink_to(outside)
        elif kind == "dangling-target":
            (slots / "lane-a").symlink_to(tmp_path / "missing")
        else:
            (slots / "lane-a").write_bytes(b"x")
    worktreesimage._update_bind_records(
        control,
        lambda r: {
            "lane-a": worktreesimage.BindRecord("lane-a", target=str(slots / "lane-a"))
        },
        reservation=True,
    )
    with pytest.raises(worktreesimage.WorktreesImageError, match="real directory"):
        worktreesimage.ensure_binds(control, mount_dir, slots, reservation=True)
    assert fake_run.calls == []  # no privileged call happened


def test_reservation_bind_file_source_refuses_before_sudo(
    tmp_path: Path, fake_run: FakeRun
) -> None:
    control = tmp_path / "worktrees"
    mount_dir = control / ".reservations-image"
    mount_dir.mkdir(parents=True)
    (mount_dir / "lane-a").write_bytes(b"x")
    with pytest.raises(worktreesimage.WorktreesImageError, match="real directory"):
        worktreesimage.bind_slot(
            control, mount_dir, "lane-a", control / "slots" / "lane-a", reservation=True
        )
    assert fake_run.calls == []
