import importlib.util
import json
import os
import signal
import stat as stat_module
import subprocess
import sys
import time
from pathlib import Path
from types import ModuleType
from typing import cast

import pytest


def load() -> ModuleType:
    path = Path(__file__).resolve().parents[2] / "scripts" / "host_image.py"
    spec = importlib.util.spec_from_file_location("host_image", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


m = load()
SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "host_image.py"
ROW_KEYS = {"allocated_bytes", "apparent_bytes", "available_bytes", "capacity_bytes",
            "host_ancestor", "host_available_bytes", "image", "mount", "mount_detail",
            "mount_state", "owner", "physical_bound", "present"}


def script(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!{sys.executable}\n" + body)
    path.chmod(0o755)
    return path


def fake_fusermount(monkeypatch: pytest.MonkeyPatch, tmp_path: Path,
                   body: str = "pass\n") -> Path:
    # A bare host must not pass these tests through "no fusermount". The
    # fake stands on an absolute PATH entry, the only kind the script reads.
    binary = script(tmp_path / "bin" / "fusermount3", body)
    monkeypatch.setenv("PATH", f"{tmp_path / 'bin'}:/usr/bin:/bin")
    return binary


def fuse_fake(tmp_path: Path, name: str = "fuse2fs", version: str = "print('fuse2fs 1.47.4')",
              mount: str = "pass") -> Path:
    return script(tmp_path / name, "import os, sys\n"
                  f"if '-V' in sys.argv:\n    {version}\nelse:\n    {mount}\n")


def valid_image(path: Path, size: int | None = None) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "wb") as handle:
        handle.truncate(size if size is not None else int(m.MIN_BYTES))
        handle.seek(1080)
        handle.write(b"\x53\xef")
    return path


def run_cli(args: list[str], env: dict[str, str] | None = None,
            cwd: Path | None = None) -> subprocess.CompletedProcess[bytes]:
    environ = dict(os.environ)
    environ.update(env or {})
    return subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True,
                          timeout=30, env=environ, cwd=cwd)


def strict(data: bytes) -> dict[str, object]:
    """One JSON document a strict caller can read: UTF-8, no constants,
    and no lone surrogate hiding in a string."""
    def refuse_constant(name: str) -> object:
        raise ValueError(name)
    document = json.loads(data.decode("utf-8"), parse_constant=refuse_constant)
    data.decode('utf-8').encode('utf-8')
    stack: list[object] = [document]
    while stack:
        item = stack.pop()
        if isinstance(item, str):
            assert not any(0xD800 <= ord(c) <= 0xDFFF for c in item), item
        elif isinstance(item, dict):
            stack.extend(item.keys()); stack.extend(item.values())
        elif isinstance(item, list):
            stack.extend(item)
    return cast('dict[str, object]', document)


def common(tmp_path: Path, command: str = "doctor") -> list[str]:
    return [command, "--owner", "lane", "--image", str(tmp_path / "i"),
            "--mount", str(tmp_path / "m")]


@pytest.fixture(autouse=True)
def _no_ambient_box(monkeypatch: pytest.MonkeyPatch) -> None:
    """Mount and unmount refuse a coordinator box by name, so an ambient
    box isn't test input: without this, every fake-binary mount case
    would answer that refusal where the suite itself ran in one, and a
    doctor would read the host table through the user manager. Limits
    only (``cgroup``) is no box to ``slotimage.box_kind``, and the
    subprocess cases inherit it; the coordinator case says so itself."""
    monkeypatch.setenv("WRKSLOTS_SANDBOX", "cgroup")
    monkeypatch.delenv("WRKSLOTS_BOX", raising=False)


def test_truncate_and_admission(tmp_path: Path) -> None:
    m.probe_truncate(tmp_path)
    row = m.ImageRow("lane", "i", "m", physical_bound=True, available_bytes=100, host_available_bytes=1000)
    assert m.admit(row, 100, 900) is None
    assert "image" in str(m.admit(row, 101, 0))
    assert "floor" in str(m.admit(row, 100, 901))
    assert "positive" in str(m.admit(row, -1, 0))
    row.physical_bound = False
    assert "physical" in str(m.admit(row, 1, 0))


def test_plain_directory_is_not_bound(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch, tmp_path)
    image = tmp_path / "image"
    image.write_bytes(b"")
    mount = tmp_path / "mount"
    mount.mkdir()
    row = m.image_row("lane", image, mount)
    assert row.mount_state == "absent" and not row.physical_bound
    assert m.main(["unmount", "--owner", "lane", "--image", str(image), "--mount", str(mount)]) == 3
    assert "refusing unmount: absent" in capfd.readouterr().out


def test_corrupt_existing_image_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch, tmp_path)
    image = tmp_path / "image"
    image.write_bytes(b"not ext4")
    fuse = tmp_path / "fuse2fs"
    fuse.write_text("#!/bin/sh\necho fuse2fs 1.47.4\n")
    fuse.chmod(0o755)
    argv = ["mount", "--owner", "lane", "--image", str(image), "--mount", str(tmp_path / "m"),
            "--size-bytes", str(m.MIN_BYTES), "--fuse2fs", str(fuse)]
    assert m.main(argv) == 3
    assert "no ext4 magic; refusing to reformat" in capfd.readouterr().out
    assert image.read_bytes() == b"not ext4"


def test_old_fuse_and_absent_parent_refuse(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch, tmp_path)
    fuse = tmp_path / "fuse2fs"
    fuse.write_text("#!/bin/sh\necho fuse2fs 1.47.3\n")
    fuse.chmod(0o755)
    argv = ["mount", "--owner", "lane", "--image", str(tmp_path / "i"), "--mount", str(tmp_path / "m"),
            "--size-bytes", str(m.MIN_BYTES), "--fuse2fs", str(fuse)]
    assert m.main(argv) == 3
    assert "1.47.4 or newer" in capfd.readouterr().out
    assert m.main(["unmount", "--owner", "lane", "--image", str(tmp_path / "gone/i"),
                   "--mount", str(tmp_path / "m")]) == 3
    assert "image parent doesn't exist" in capfd.readouterr().out


def test_unmount_timeout_refuses_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch, tmp_path)
    image = tmp_path / "image"
    image.write_bytes(b"")

    def this_image(image: Path, mount: Path, table: object = None) -> tuple[str, str]:
        return "fuse", "this image"

    monkeypatch.setattr(m.slotimage, "mount_state", this_image)
    monkeypatch.setattr(m, "FUSERMOUNT_TIMEOUT_SECONDS", 0.2)
    script(tmp_path / "bin" / "fusermount3", "import time\ntime.sleep(30)\n")
    assert m.main(["unmount", "--owner", "lane", "--image", str(image),
                   "--mount", str(tmp_path / "m")]) == 3
    assert "fusermount timed out; writers keep the mount" in capfd.readouterr().out


def test_the_row_stays_and_json_names_it(tmp_path: Path) -> None:
    """The bare row and the legacy refusal are what callers already read,
    so neither moves; --json names the answer, and the old spellings --
    flags before the command, abbreviations -- still parse."""
    done = run_cli(common(tmp_path))
    assert done.returncode == 0 and done.stderr == b""
    row = strict(done.stdout)
    assert set(row) == ROW_KEYS and row["owner"] == "lane"
    assert row["present"] is False and row["mount_state"] == "absent"
    assert done.stdout == (json.dumps(row, sort_keys=True) + "\n").encode()

    named = run_cli([*common(tmp_path), "--json"])
    assert named.returncode == 0 and named.stderr == b""
    document = strict(named.stdout)
    assert document["schema"] == "host-image/v1"
    assert document["ok"] is True and document["command"] == "doctor"
    # The host may have written between the two reads; all else is the row.
    named_row = cast("dict[str, object]", document["row"])
    assert {k: v for k, v in named_row.items() if k != "host_available_bytes"} == {
        k: v for k, v in row.items() if k != "host_available_bytes"}

    for argv in ([*common(tmp_path)[1:], "doctor"],
                 ["doctor", "--own", "lane", "--ima", str(tmp_path / "i"),
                  "--mou", str(tmp_path / "m")],
                 [*common(tmp_path), "--jso"]):
        done = run_cli(argv)
        assert done.returncode == 0, (argv, done.stdout, done.stderr)
        assert strict(done.stdout)["owner" if "--jso" not in argv else "schema"]

    refused = run_cli(common(tmp_path, "admit"))
    assert refused.returncode == 3 and refused.stderr == b""
    legacy = strict(refused.stdout)
    assert legacy["ok"] is False and set(legacy) == {"ok", "refusal"}
    named = run_cli([*common(tmp_path, "admit"), "--json"])
    assert named.returncode == 3
    document = strict(named.stdout)
    assert document == {"schema": "host-image-error/v1", "exit_code": 3,
                        "message": legacy["refusal"]}
    assert str(legacy["refusal"]).encode() in named.stderr


def test_usage_and_later_refusals_answer_one_document(tmp_path: Path) -> None:
    """Only the exact flag earns a document for a line the parser refused,
    wherever the bad word sits; a finished parse keeps its abbreviation."""
    base = common(tmp_path)
    for argv in ([*base, "--json", "--bogus"], [*base, "--bogus", "--json"],
                 [*base, "--json", "--request-bytes", "x"],
                 ["--json", "bogus"], ["--json"]):
        done = run_cli(argv)
        assert done.returncode == 2, (argv, done.stdout, done.stderr)
        document = strict(done.stdout)
        assert document["schema"] == "host-image-error/v1"
        assert document["exit_code"] == 2
        assert str(document["message"]).encode() in done.stderr
    for argv in ([*base, "--jso", "--bogus"], [*base, "--bogus", "--jso"],
                 [*base, "--jso", "--request-bytes", "x"],
                 [*base, "--request-bytes", "x", "--jso"],
                 ["doctor", "--owner=--json", "--image", str(tmp_path / "i"),
                  "--mount", str(tmp_path / "m"), "--bogus"],
                 [*base, "--json=1"], [*base, "--", "--json"]):
        done = run_cli(argv)
        assert done.returncode == 2 and done.stdout == b"", (argv, done.stdout)
        assert b"usage:" in done.stderr
    # A later check keeps the abbreviation the parser parsed.
    done = run_cli([*base, "--jso", "--size-bytes", "5"])
    assert done.returncode == 3
    assert strict(done.stdout)["exit_code"] == 3
    # A refused word doesn't size the refusal, on either stream.
    done = run_cli([*common(tmp_path, "admit"), "--json",
                    "--request-bytes", "9" * 5000])
    assert done.returncode == 2 and len(done.stdout) < 1000 and len(done.stderr) < 1500
    assert strict(done.stdout)["schema"] == "host-image-error/v1"

    help_done = run_cli(["--help"], {"COLUMNS": "100"})
    assert help_done.returncode == 0 and help_done.stderr == b""
    for words in (b"host-image/v1", b"host-image-error/v1", b"Exit 0", b"exit 2",
                  b"exit 3", b"130", b"Examples:", b"mount only", b"admit only",
                  b"never a reservation"):
        assert words in help_done.stdout, words


def test_the_line_is_judged_before_anything_writes_or_runs(tmp_path: Path) -> None:
    """A flag a command doesn't take, an empty name, a byte count no file
    system carries and a corrupt image all refuse with the tree exactly as
    it stood and the fuse binary never started."""
    bin_dir = tmp_path / "bin"
    script(bin_dir / "fusermount3", "pass\n")
    env = {"PATH": f"{bin_dir}:/usr/bin:/bin"}
    marker = tmp_path / "executed"
    fuse = fuse_fake(tmp_path, version=f"open({str(marker)!r}, 'w').write('x'); "
                     "print('fuse2fs 1.47.4')")
    mount = [*common(tmp_path, "mount"), "--size-bytes", str(m.MIN_BYTES),
             "--fuse2fs", str(fuse)]
    cases: list[tuple[list[str], str]] = [
        ([*common(tmp_path), "--size-bytes", "5"], "doctor doesn't take --size-bytes"),
        ([*common(tmp_path), "--request-bytes", "5", "--fuse2fs", "/x"],
         "doesn't take"),
        ([*common(tmp_path, "admit"), "--request-bytes", "5",
          "--size-bytes", "5"], "admit doesn't take --size-bytes"),
        ([*mount, "--request-bytes", "5"], "mount doesn't take --request-bytes"),
        ([*common(tmp_path, "unmount"), "--host-floor-bytes", "5"],
         "unmount doesn't take --host-floor-bytes"),
        (["doctor", "--owner=", "--image", str(tmp_path / "i"),
          "--mount", str(tmp_path / "m")], "--owner must not be empty"),
        (["doctor", "--owner", "lane", "--image=",
          "--mount", str(tmp_path / "m")], "--image must not be empty"),
        (["doctor", "--owner", "lane", "--image", str(tmp_path / "i"),
          "--mount="], "--mount must not be empty"),
        ([*common(tmp_path, "mount"), "--size-bytes", str(m.MIN_BYTES),
          "--fuse2fs="], "--fuse2fs must not be empty"),
        ([*common(tmp_path, "mount"), "--fuse2fs", str(fuse)],
         "mount needs --size-bytes"),
        ([*common(tmp_path, "mount"), "--size-bytes", "1",
          "--fuse2fs", str(fuse)], "minimum"),
        ([*common(tmp_path, "mount"), "--size-bytes", str(1 << 70),
          "--fuse2fs", str(fuse)], "bytes"),
        ([*common(tmp_path, "admit"), "--request-bytes", "9" * 4000], "bytes"),
        ([*common(tmp_path, "admit"), "--request-bytes", "5",
          "--host-floor-bytes", "-1"], "non-negative"),
        ([*common(tmp_path, "mount"), "--size-bytes", str(m.MIN_BYTES)],
         "absolute pinned executable"),
    ]
    for argv, words in cases:
        done = run_cli(argv, env)
        assert done.returncode == 3, (argv, done.stdout, done.stderr)
        assert words in str(strict(done.stdout)["refusal"]), (argv, done.stdout)
    assert not marker.exists() and not (tmp_path / "m").exists()
    assert not (tmp_path / "i").exists() and not (tmp_path / "i.lock").exists()

    # Existing state is judged read-only too: no mount directory, no lock.
    (tmp_path / "i").write_bytes(b"not ext4")
    done = run_cli(mount, env)
    assert done.returncode == 3 and b"no ext4 magic" in done.stdout
    assert not marker.exists() and not (tmp_path / "m").exists()
    assert not (tmp_path / "i.lock").exists()
    done = run_cli(common(tmp_path, "unmount"), env)
    assert done.returncode == 3 and not (tmp_path / "i.lock").exists()

    shapes = tmp_path / "shapes"
    (shapes / "mfile").mkdir(parents=True)
    (shapes / "mfile/m").write_text("x")
    (shapes / "pfile").mkdir()
    (shapes / "pfile/p").write_text("x")
    (shapes / "lockdir/i.lock").mkdir(parents=True)
    (shapes / "locklink").mkdir()
    (shapes / "locklink/i.lock").symlink_to(shapes / "lock-target")
    (shapes / "loop").mkdir()
    (shapes / "loop/i").symlink_to("j"); (shapes / "loop/j").symlink_to("i")
    (shapes / "idir").mkdir()
    (shapes / "idir/i").mkdir()
    shape_cases = [
        ["mount", "--owner", "lane", "--image", str(shapes / "mfile/i"),
         "--mount", str(shapes / "mfile/m"), "--size-bytes", str(m.MIN_BYTES),
         "--fuse2fs", str(fuse)],
        ["mount", "--owner", "lane", "--image", str(shapes / "pfile/p/i"),
         "--mount", str(shapes / "pfile/m"), "--size-bytes", str(m.MIN_BYTES),
         "--fuse2fs", str(fuse)],
        ["unmount", "--owner", "lane", "--image", str(shapes / "lockdir/i"),
         "--mount", str(shapes / "lockdir/m")],
        ["unmount", "--owner", "lane", "--image", str(shapes / "locklink/i"),
         "--mount", str(shapes / "locklink/m")],
        ["doctor", "--owner", "lane", "--image", str(shapes / "loop/i"),
         "--mount", str(shapes / "loop/m")],
        ["mount", "--owner", "lane", "--image", str(shapes / "idir/i"),
         "--mount", str(shapes / "idir/m"), "--size-bytes", str(m.MIN_BYTES),
         "--fuse2fs", str(fuse)],
        ["mount", "--owner", "lane", "--image", str(shapes / "lk/i"),
         "--mount", str(shapes / "lk/i.lock"), "--size-bytes", str(m.MIN_BYTES),
         "--fuse2fs", str(fuse)],
    ]
    for argv in shape_cases:
        done = run_cli(argv, env)
        assert done.returncode == 3, (argv, done.stdout, done.stderr)
        assert b"Traceback" not in done.stderr
        strict(done.stdout)
    assert not (shapes / "lock-target").exists() and not marker.exists()

    # A home expands, and a home that doesn't exist refuses by flag.
    done = run_cli(["doctor", "--owner", "lane", "--image", "~/i",
                    "--mount", str(tmp_path / "m")], {"HOME": str(tmp_path / "home")})
    assert strict(done.stdout)["image"] == str(tmp_path / "home/i")
    done = run_cli(["doctor", "--owner", "lane",
                    "--image", "~no-such-user-3395/i",
                    "--mount", str(tmp_path / "m")])
    assert done.returncode == 3 and b"--image" in done.stdout


def test_the_version_has_to_be_real_and_children_stay_off_stdout(
        tmp_path: Path) -> None:
    """fuse2fs -V prints its version on stderr and libfuse's on stdout, so
    that shape passes; a failed run, prose carrying the words and raw bytes
    don't. Whatever mkfs or the mount child says, stdout is one document."""
    bin_dir = tmp_path / "bin"
    script(bin_dir / "fusermount3", "pass\n")
    env = {"PATH": f"{bin_dir}:/usr/bin:/bin"}
    valid_image(tmp_path / "i")
    def mount(fuse: Path) -> list[str]:
        return [*common(tmp_path, "mount"), "--size-bytes", str(m.MIN_BYTES),
                "--fuse2fs", str(fuse)]
    bad = [
        fuse_fake(tmp_path, "f-exit", "print('fuse2fs 9.9.9'); sys.exit(1)"),
        fuse_fake(tmp_path, "f-prose", "print('this is not fuse2fs 9.9.9 at all')"),
        fuse_fake(tmp_path, "f-raw", "os.write(1, b'\\xff\\n')"),
        fuse_fake(tmp_path, "f-old", "print('fuse2fs 1.47.3', file=sys.stderr)"),
    ]
    for fuse in bad:
        done = run_cli(mount(fuse), env)
        assert done.returncode == 3, (fuse, done.stdout, done.stderr)
        assert b"1.47.4 or newer" in done.stdout and b"Traceback" not in done.stderr
        assert not (tmp_path / "m").exists() and not (tmp_path / "i.lock").exists()

    real_shape = fuse_fake(
        tmp_path, "f-real",
        "print('fuse2fs 1.47.4 (20-May-2024)', file=sys.stderr); "
        "print('FUSE library version 3.10.2'); print('x' * 200000)",
        mount="print('CHATTY MOUNT STDOUT'); "
              "print('fuse said why', file=sys.stderr)")
    done = run_cli(mount(real_shape), env)
    assert done.returncode == 3
    refusal = str(strict(done.stdout)["refusal"])
    assert "mounted nothing" in refusal and "fuse said why" in refusal
    assert len(done.stdout) < 1000 and done.stderr == b""

    # A new image goes through the real mkfs.ext4 where the host has one,
    # and its own chatter used to stand in front of the document.
    fresh = tmp_path / "fresh"
    done = run_cli(["mount", "--owner", "lane", "--image", str(fresh / "i"),
                    "--mount", str(fresh / "m"), "--size-bytes", str(m.MIN_BYTES),
                    "--fuse2fs", str(real_shape), "--json"], env)
    if (fresh / "i").exists():
        assert done.returncode == 3
        document = strict(done.stdout)
        assert "mounted nothing" in str(document["message"])
        assert (fresh / "i").stat().st_size == m.MIN_BYTES
        assert stat_module.S_IMODE((fresh / "i").stat().st_mode) == 0o600
        assert not list(fresh.glob("*.tmp-*"))
    else:  # no mkfs.ext4 on this host: a named refusal, still one document
        assert done.returncode == 3 and b"mkfs" in done.stdout


def test_a_planted_fusermount_is_never_read_from_the_current_directory(
        tmp_path: Path) -> None:
    """An empty or relative PATH entry names wherever the caller stands, so
    only absolute entries can supply fusermount."""
    script(tmp_path / "fusermount3",
           "import pathlib; pathlib.Path('planted-ran').write_text('x')\n")
    valid_image(tmp_path / "i")
    for path in ("", ":", "/nope:", ".:/nope", "bin"):
        done = run_cli(common(tmp_path, "unmount"), {"PATH": path}, cwd=tmp_path)
        assert done.returncode == 3, (path, done.stdout, done.stderr)
        assert b"no fusermount" in done.stdout
    assert not (tmp_path / "planted-ran").exists()
    assert not (tmp_path / "i.lock").exists()


def _fake_proof(monkeypatch: pytest.MonkeyPatch, mount: Path,
                state: dict[str, str], absent_reads: int = 0) -> None:
    """The mount proof and the device, faked at the script's own seams;
    the fuse and fusermount children stay real scripts. The first reads
    can say absent, the way a mount's own preflight sees the world."""
    reads: list[int] = []
    real_statvfs = os.statvfs
    def mount_state(image: Path, point: Path, table: object = None) -> tuple[str, str]:
        reads.append(1)
        if len(reads) <= absent_reads:
            return "absent", "nothing is mounted there"
        if state["value"] == "raise":
            raise OSError(5, "Input/output error")
        return state["value"], "fake mount"
    def statvfs(path: os.PathLike[str] | str) -> os.statvfs_result:
        if Path(path) == mount and state["value"] == "fuse":
            return os.statvfs_result(
                (4096, 4096, m.MIN_BYTES // 4096, 1000, 1000, 0, 0, 0, 0, 255))
        return real_statvfs(path)
    devices = iter([1, 2, 2, 2, 2])
    monkeypatch.setattr(m.slotimage, "mount_state", mount_state)
    monkeypatch.setattr(m.slotimage, "fuse_servers", lambda image: [])
    monkeypatch.setattr(os, "statvfs", statvfs)
    monkeypatch.setattr(m, "_device", lambda path: next(devices))


def test_mount_and_unmount_are_verified_after_the_child(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    fake_fusermount(monkeypatch, tmp_path)
    valid_image(tmp_path / "i")
    fuse = fuse_fake(tmp_path)
    state = {"value": "fuse"}
    _fake_proof(monkeypatch, tmp_path / "m", state, absent_reads=2)
    argv = [*common(tmp_path, "mount"), "--size-bytes", str(m.MIN_BYTES),
            "--fuse2fs", str(fuse), "--json"]
    assert m.main(argv) == 0
    document = strict(capfd.readouterr().out.encode())
    row = cast("dict[str, object]", document["row"])
    assert document["command"] == "mount" and row["physical_bound"] is True
    assert row["mount_state"] == "fuse"
    assert not list((tmp_path / "m").glob(".host-*"))

    assert m.main([*common(tmp_path, "admit"), "--request-bytes", "4096",
                   "--host-floor-bytes", "0", "--json"]) == 0
    document = strict(capfd.readouterr().out.encode())
    assert document["command"] == "admit"
    # A mounted capacity of zero isn't a physical bound.
    monkeypatch.setattr(os, "statvfs", lambda path: os.statvfs_result(
        (4096, 4096, 0, 0, 0, 0, 0, 0, 0, 255)))
    assert m.main(common(tmp_path)) == 0
    assert strict(capfd.readouterr().out.encode())["physical_bound"] is False
    _fake_proof(monkeypatch, tmp_path / "m", state)

    # A fusermount that says success while the image still stands mounted
    # isn't believed, and a busy one keeps its own words.
    assert m.main(common(tmp_path, "unmount")) == 3
    assert "still mounted" in capfd.readouterr().out
    script(tmp_path / "bin" / "fusermount3",
           "import sys; print('Device or resource busy', file=sys.stderr); "
           "sys.exit(1)\n")
    assert m.main(common(tmp_path, "unmount")) == 3
    out = capfd.readouterr().out
    assert "writers keep it" in out and "Device or resource busy" in out

    script(tmp_path / "bin" / "fusermount3", "print('chatty unmount')\n")
    states = iter([("fuse", "fake"), ("fuse", "fake"), ("absent", "gone"),
                   ("absent", "gone")])
    monkeypatch.setattr(m.slotimage, "mount_state",
                        lambda image, mount, table=None: next(states))
    assert m.main([*common(tmp_path, "unmount"), "--json"]) == 0
    document = strict(capfd.readouterr().out.encode())
    assert document["command"] == "unmount"
    assert cast("dict[str, object]", document["row"])["mount_state"] == "absent"

    # The default unmount stays silent, the way callers already read it.
    states = iter([("fuse", "fake"), ("fuse", "fake"), ("absent", "gone")])
    monkeypatch.setattr(m.slotimage, "mount_state",
                        lambda image, mount, table=None: next(states))
    assert m.main(common(tmp_path, "unmount")) == 0
    captured = capfd.readouterr()
    assert captured.out == "" and captured.err == ""

    # A filesystem that fails the truncation probe gets detached again.
    other = tmp_path / "other"
    valid_image(other / "i")
    detached = tmp_path / "detached"
    script(tmp_path / "bin" / "fusermount3",
           f"import pathlib; pathlib.Path({str(detached)!r}).write_text('x')\n")
    _fake_proof(monkeypatch, other / "m", state, absent_reads=2)
    def ignores_trunc(directory: Path) -> None:
        raise RuntimeError("fuse filesystem ignores O_TRUNC")
    monkeypatch.setattr(m, "probe_truncate", ignores_trunc)
    assert m.main(["mount", "--owner", "lane", "--image", str(other / "i"),
                   "--mount", str(other / "m"), "--size-bytes", str(m.MIN_BYTES),
                   "--fuse2fs", str(fuse)]) == 3
    assert "O_TRUNC" in capfd.readouterr().out and detached.exists()

    # A mount table that can't be read refuses by name, not by traceback.
    state["value"] = "raise"
    _fake_proof(monkeypatch, tmp_path / "m", state)
    assert m.main(common(tmp_path)) == 3
    assert "Input/output error" in capfd.readouterr().out


def test_unreadable_state_and_raw_names(
        tmp_path: Path, capfd: pytest.CaptureFixture[str]) -> None:
    """An image nobody can stat isn't an absent one, and a name that isn't
    UTF-8 doesn't publish as the literal text naming it."""
    sub = tmp_path / "sub"
    sub.mkdir()
    (sub / "i").write_bytes(b"x" * 10)
    sub.chmod(0)
    try:
        readable = os.access(sub / "i", os.R_OK)
        if not readable:
            done = run_cli(["doctor", "--owner", "lane", "--image", str(sub / "i"),
                            "--mount", str(tmp_path / "m"), "--json"])
            assert done.returncode == 3, (done.stdout, done.stderr)
            assert "Permission denied" in str(strict(done.stdout)["message"])
    finally:
        sub.chmod(0o755)

    owners = []
    for owner in (b"l\xff", rb"l\udcff"):
        done = subprocess.run(
            [sys.executable.encode(), str(SCRIPT).encode(), b"doctor",
             b"--owner", owner, b"--image", str(tmp_path / "i").encode(),
             b"--mount", str(tmp_path / "m").encode(), b"--json"],
            capture_output=True, timeout=30)
        assert done.returncode == 0, done.stderr
        row = cast("dict[str, object]", strict(done.stdout)["row"])
        owners.append(row["owner"])
        assert b"\xff" not in done.stdout
    assert owners[0] != owners[1]
    # No operating-system argv carries a NUL, but main() is also an API.
    assert m.main(["doctor", "--owner", "lane", "--image", "a\0b",
                   "--mount", str(tmp_path / "m")]) == 3
    assert "--image" in capfd.readouterr().out


def test_output_that_cant_be_written_exits_two(tmp_path: Path) -> None:
    """A full or closed stdout isn't a verdict, help included."""
    cases = [["--help"], common(tmp_path), [*common(tmp_path), "--json"],
             common(tmp_path, "admit"), [*common(tmp_path), "--json", "--bogus"]]
    for argv in cases:
        with open("/dev/full", "wb") as out:
            done = subprocess.run([sys.executable, str(SCRIPT), *argv],
                                  stdout=out, stderr=subprocess.PIPE, timeout=30)
        assert done.returncode == 2, (argv, done.stderr)
        assert b"Traceback" not in done.stderr and b"stdout" in done.stderr
    done = subprocess.run(
        f"exec 1>&-; exec {sys.executable} {SCRIPT} --help",
        shell=True, capture_output=True, timeout=30)
    assert done.returncode == 2 and b"usage:" not in done.stderr
    # A stderr nobody can write doesn't move an exit in either direction.
    with open("/dev/full", "wb") as err:
        done = subprocess.run([sys.executable, str(SCRIPT), *common(tmp_path)],
                              stdout=subprocess.PIPE, stderr=err, timeout=30)
    assert done.returncode == 0 and strict(done.stdout)["owner"] == "lane"


def test_an_interrupt_ends_the_child_and_says_theres_no_verdict(
        tmp_path: Path) -> None:
    bin_dir = tmp_path / "bin"
    script(bin_dir / "fusermount3", "pass\n")
    valid_image(tmp_path / "i")
    started = tmp_path / "started"
    fuse = fuse_fake(tmp_path, version=(
        f"import pathlib, time; pathlib.Path({str(started)!r}).write_text('x'); "
        "time.sleep(30)"))
    environ = dict(os.environ, PATH=f"{bin_dir}:/usr/bin:/bin")
    child = subprocess.Popen(
        [sys.executable, str(SCRIPT), *common(tmp_path, "mount"),
         "--size-bytes", str(m.MIN_BYTES), "--fuse2fs", str(fuse), "--json"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=environ)
    deadline = time.monotonic() + 20
    while not started.exists() and child.poll() is None and time.monotonic() < deadline:
        time.sleep(0.02)
    assert started.exists()
    child.send_signal(signal.SIGINT)
    out, err = child.communicate(timeout=20)
    assert child.returncode == 130, (out, err)
    document = strict(out)
    assert document["exit_code"] == 130 and "interrupted" in str(document["message"])
    assert not (tmp_path / "m").exists() and not (tmp_path / "i.lock").exists()

    # The same interrupt with nowhere to put the document exits 2, since
    # output that can't be written isn't the verdict it was carrying.
    started.unlink()
    with open("/dev/full", "wb") as full:
        child = subprocess.Popen(
            [sys.executable, str(SCRIPT), *common(tmp_path, "mount"),
             "--size-bytes", str(m.MIN_BYTES), "--fuse2fs", str(fuse), "--json"],
            stdout=full, stderr=subprocess.PIPE, env=environ)
        deadline = time.monotonic() + 20
        while not started.exists() and child.poll() is None \
                and time.monotonic() < deadline:
            time.sleep(0.02)
        assert started.exists()
        child.send_signal(signal.SIGINT)
        _out, err = child.communicate(timeout=20)
    assert child.returncode == 2 and b"stdout" in err


def test_a_coordinator_box_refuses_mount_and_unmount_and_reads_fresh(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    """The child would mount in the box's own namespace while the proof
    reads the host's table, and that table caches, so a mount could
    never be seen and a successful unmount was guaranteed to refuse.
    Mount and unmount refuse the box by name before anything runs or
    writes; doctor and admit judge a fresh host table, through the real
    ``mount_state`` with the cache preset against it both ways."""
    ran = tmp_path / "ran"
    fake_fusermount(monkeypatch, tmp_path,
                    f"import pathlib; pathlib.Path({str(ran)!r}).write_text('x')\n")
    valid_image(tmp_path / "i")
    (tmp_path / "m").mkdir()
    fuse = fuse_fake(
        tmp_path,
        version=f"open({str(ran)!r}, 'w').write('x'); print('fuse2fs 1.47.4')",
        mount=f"open({str(ran)!r}, 'w').write('x')")
    slotimage = m.slotimage
    entry = slotimage.MountEntry(tmp_path / "m", "fuse.fuse2fs", str(tmp_path / "i"))
    monkeypatch.setattr(slotimage, "box_kind", lambda: "coordinator")
    monkeypatch.setattr(slotimage, "_HOST_TABLE", [entry])
    monkeypatch.setattr(slotimage, "_user_manager_argv", lambda argv: list(argv))

    def no_host_read(argv: list[str], **_kwargs: object) -> str:
        raise AssertionError(f"a refusal read the host table: {argv}")

    monkeypatch.setattr(slotimage, "_run", no_host_read)
    assert m.main(["mount", "--owner", "lane", "--image", str(tmp_path / "new/i"),
                   "--mount", str(tmp_path / "new-m"),
                   "--size-bytes", str(m.MIN_BYTES),
                   "--fuse2fs", str(fuse)]) == 3
    assert "coordinator box" in capfd.readouterr().out
    assert not ran.exists() and not (tmp_path / "new").exists()
    assert not (tmp_path / "new-m").exists()
    # The cached table says this image is mounted and the fake
    # fusermount would succeed, which is exactly the unmount the old
    # code then refused from the same cache.
    assert m.main(common(tmp_path, "unmount")) == 3
    assert "coordinator box" in capfd.readouterr().out
    assert not ran.exists() and not (tmp_path / "i.lock").exists()

    def shown(path: Path) -> str:
        return str(path).replace("\\", "\\134").replace(" ", "\\040")

    fuse_line = (f"1 0 0:1 / {shown(tmp_path / 'm')} rw shared:1 - "
                 f"fuse.fuse2fs {shown(tmp_path / 'i')} rw\n")
    lines = ["", fuse_line, ""]
    reads: list[list[str]] = []

    def host_table(argv: list[str], **_kwargs: object) -> str:
        reads.append(argv)
        return lines.pop(0)

    monkeypatch.setattr(slotimage, "_run", host_table)
    # A cached mount the host no longer has isn't a mount...
    assert m.main(common(tmp_path)) == 0
    assert strict(capfd.readouterr().out.encode())["mount_state"] == "absent"
    # ...and a mount the cache never saw is, through the real parser
    # and the real mount_state rather than a fake of either.
    slotimage._HOST_TABLE = []
    assert m.main(common(tmp_path)) == 0
    assert strict(capfd.readouterr().out.encode())["mount_state"] == "fuse"
    slotimage._HOST_TABLE = [entry]
    assert m.main([*common(tmp_path, "admit"), "--request-bytes", "4096"]) == 3
    assert "physical bound" in capfd.readouterr().out
    assert len(reads) == 3
    assert all(argv[-1] == "/proc/self/mountinfo" for argv in reads)


def test_a_mount_ancestor_that_isnt_a_directory_runs_nothing(
        tmp_path: Path) -> None:
    """A mount under a file looks absent to a stat, so the preflight
    used to pass, run ``fuse2fs -V``, create the image parent and the
    lock, and only then refuse at the mkdir. The shared ancestor check
    sits inside the mountable check, so the recheck under the lock
    inherits it for an ancestor that turns into a file during ``-V``."""
    bin_dir = tmp_path / "bin"
    script(bin_dir / "fusermount3", "pass\n")
    env = {"PATH": f"{bin_dir}:/usr/bin:/bin"}
    marker = tmp_path / "executed"
    fuse = fuse_fake(tmp_path, version=f"open({str(marker)!r}, 'w').write('x'); "
                     "print('fuse2fs 1.47.4')")
    (tmp_path / "afile").write_text("x")
    for mount in (tmp_path / "afile/sub/m", tmp_path / "afile/m"):
        done = run_cli(["mount", "--owner", "lane",
                        "--image", str(tmp_path / "new/i"),
                        "--mount", str(mount), "--size-bytes", str(m.MIN_BYTES),
                        "--fuse2fs", str(fuse)], env)
        assert done.returncode == 3, (mount, done.stdout, done.stderr)
        assert "the mount point's ancestor isn't a directory" in str(
            strict(done.stdout)["refusal"])
        assert not marker.exists() and not (tmp_path / "new").exists()

    # The ancestor appears during -V, as a file and as a dangling link
    # standing where a directory has to: the recheck catches both, so
    # no mount is attempted and no image is created. The lock is the
    # one thing such a race may leave, since it's what protects it.
    for name, make in (("race-file", "p.write_text('x')"),
                       ("race-link", "p.symlink_to(p.parent / 'gone')")):
        race = tmp_path / name
        mounted = race / "mount-ran"
        racing = fuse_fake(
            tmp_path, f"fuse-{name}",
            version="import pathlib; "
                    f"p = pathlib.Path({str(race / 'afile')!r}); "
                    "p.parent.mkdir(parents=True, exist_ok=True); "
                    f"{make}; print('fuse2fs 1.47.4')",
            mount=f"open({str(mounted)!r}, 'w').write('x')")
        done = run_cli(["mount", "--owner", "lane", "--image", str(race / "i"),
                        "--mount", str(race / "afile/sub/m"),
                        "--size-bytes", str(m.MIN_BYTES),
                        "--fuse2fs", str(racing)], env)
        assert done.returncode == 3, (name, done.stdout, done.stderr)
        assert "isn't a directory" in str(strict(done.stdout)["refusal"])
        assert not mounted.exists() and not (race / "i").exists()


def test_an_unset_path_takes_the_platform_default(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    """``shutil.which`` falls back to the platform default where ``PATH``
    is unset, so a unit or a timer that doesn't set it used to find the
    system fusermount and then didn't. Empty still finds nothing, and a
    relative default entry doesn't become wherever the caller stands."""
    fake_fusermount(monkeypatch, tmp_path)
    valid_image(tmp_path / "i")
    (tmp_path / "m").mkdir()
    monkeypatch.delenv("PATH", raising=False)
    monkeypatch.setattr(os, "confstr",
                        lambda name: str(tmp_path / "bin") if name == "CS_PATH" else "")
    assert m.main(common(tmp_path, "unmount")) == 3
    assert "refusing unmount: absent" in capfd.readouterr().out

    def no_confstr(name: str) -> str:
        raise ValueError(name)

    monkeypatch.setattr(os, "confstr", no_confstr)
    monkeypatch.setattr(os, "defpath", str(tmp_path / "bin"))
    assert m.main(common(tmp_path, "unmount")) == 3
    assert "refusing unmount: absent" in capfd.readouterr().out

    monkeypatch.setenv("PATH", "")
    assert m.main(common(tmp_path, "unmount")) == 3
    assert "no fusermount" in capfd.readouterr().out
    monkeypatch.delenv("PATH", raising=False)
    monkeypatch.setattr(os, "confstr", lambda name: ".:bin")
    assert m.main(common(tmp_path, "unmount")) == 3
    assert "no fusermount" in capfd.readouterr().out
    assert not (tmp_path / "i.lock").exists()
