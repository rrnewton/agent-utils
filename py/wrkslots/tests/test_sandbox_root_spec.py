"""Root-launcher spec boundary (#1583, after two adversarial reviews).

Threat model: the attacker is the invoking user, with full control of
the spec and their own files. One test per review finding: trusted
roots only, resolve-strict paths, spec policy refused, the seal.
"""

import errno
import functools
import inspect
import json
import os
import subprocess
from pathlib import Path

import pytest

from wrkslots import sandbox


def _control(tmp_path: Path) -> Path:
    control = tmp_path / "worktrees"
    control.mkdir()
    (control / "ACTIVE.test.json").write_text(
        json.dumps({
            "slots": [{
                "slot": "s1",
                "agent": "worker",
                "checkouts": [{"path": "worktrees/slots/s1/repo", "name": "repo"}],
            }]
        }),
        encoding="utf-8",
    )
    return control


def _document(tmp_path: Path, control: Path) -> dict[str, object]:
    home = Path(os.path.expanduser("~"))
    slot_path = control / "slots" / "s1"
    (slot_path / "repo").mkdir(parents=True, exist_ok=True)
    return {
        "view": {
            "home": str(home),
            "home_layer": str(control / "slot-state" / "s1" / "home"),
            "cwd": str(slot_path),
            "binds": [[str(slot_path), str(slot_path)]],
            "masks": [],
            "read_only": [str(control)],
            "home_aliases": [],
            "home_binds": [],
            "tmp_size": "64M",
        },
        "command": ["/bin/true"],
        "environment": {},
        "uid": os.getuid(),
        "gid": os.getgid(),
        "groups": [],
        "umask": 0o022,
        "registered": {
            "kind": "slot",
            "slot": "s1",
            "slot_path": str(slot_path),
            "control": str(control),
            "project_root": str(tmp_path),
        },
    }


@pytest.mark.ordinary_environment(reason="sandbox identity checks need the invoking user's real uid and passwd home (#2065)")
def test_unregistered_and_forged_claims_are_refused(tmp_path: Path) -> None:
    control = _control(tmp_path)
    document = _document(tmp_path, control)
    view = document["view"]
    assert isinstance(view, dict)
    trusted = sandbox._verify_registered(document, view, os.getuid())
    assert trusted["slot_path"] == str(control / "slots" / "s1")
    registered = document["registered"]
    assert isinstance(registered, dict)
    registered["slot"] = "ghost"
    with pytest.raises(sandbox.SandboxError, match="not registered"):
        sandbox._verify_registered(document, view, os.getuid())
    # N1: a spec-supplied home owned by someone else (a system home) refuses.
    forged = {**view, "home": "/etc"}
    with pytest.raises(sandbox.SandboxError, match="passwd home"):
        sandbox._verify_registered(document, forged, os.getuid())
    # N1: a spec-supplied slot_path the registry row does not name refuses.
    registered["slot"] = "s1"
    registered["slot_path"] = str(tmp_path / "elsewhere")
    with pytest.raises(sandbox.SandboxError, match="not registered"):
        sandbox._verify_registered(document, view, os.getuid())


@pytest.mark.ordinary_environment(reason="sandbox identity checks need the invoking user's real uid and passwd home (#2065)")
def test_closed_schema_tmp_size_and_policy_are_enforced(tmp_path: Path) -> None:
    control = _control(tmp_path)
    document = _document(tmp_path, control)
    sandbox._check_root_schema(document)
    with pytest.raises(sandbox.SandboxError, match="unknown keys"):
        sandbox._check_root_schema({**document, "evil": True})
    raw_view = document["view"]
    assert isinstance(raw_view, dict)
    view: dict[str, object] = dict(raw_view)
    with pytest.raises(sandbox.SandboxError, match="tmp_size"):
        sandbox._check_root_schema({**document, "view": {**view, "tmp_size": "1;evil"}})
    # N3/N4: spec mount policy is forced, never taken, in root mode.
    trusted = sandbox._verify_registered(document, view, os.getuid())
    falsy_values: list[object] = [False, None, 0, "", []]
    for falsy in falsy_values:
        forced = {**view, "protect_system": falsy, "propagate": ["/x"]}
        sandbox._force_root_policy(forced, trusted, os.getuid())
        assert forced["protect_system"] is True
        assert forced["propagate"] == []
    with pytest.raises(sandbox.SandboxError, match="Eden"):
        sandbox._force_root_policy({**view, "eden_root_cover": True}, trusted, os.getuid())
    with pytest.raises(sandbox.SandboxError, match="tmp_size"):
        sandbox._check_root_schema({**document, "view": {**view, "tmp_size": "0"}})


@pytest.mark.ordinary_environment(reason="sandbox identity checks need the invoking user's real uid and passwd home (#2065)")
def test_paths_outside_trusted_roots_are_refused(tmp_path: Path) -> None:
    control = _control(tmp_path)
    document = _document(tmp_path, control)
    view = document["view"]
    assert isinstance(view, dict)
    trusted = sandbox._verify_registered(document, view, os.getuid())
    sandbox._check_root_ownership(sandbox._allowed_roots(trusted, view, os.getuid()), os.getuid())
    sandbox._check_root_paths(view, trusted, os.getuid())
    home = Path(str(view["home"]))
    for target in ("/etc/sudoers", "/usr/lib/evil.so", "relative/path", "/var/tmp/x"):
        bad = {**view, "binds": [[str(home), target]]}
        with pytest.raises(sandbox.SandboxError, match="refusing"):
            sandbox._check_root_paths(bad, trusted, os.getuid())
    link = tmp_path / "link"
    link.symlink_to("/etc")
    bad = {**view, "binds": [[str(home), str(link / "passwd")]]}
    with pytest.raises(sandbox.SandboxError, match="refusing"):
        sandbox._check_root_paths(bad, trusted, os.getuid())


def test_enter_refuses_root_and_sudo_env(monkeypatch: pytest.MonkeyPatch) -> None:
    # HIGH: the userns entry must never run privileged (126 = refused).
    monkeypatch.setattr(os, "geteuid", lambda: 0)
    assert sandbox._main(["enter", "{}", "--", "/bin/true"]) == 126
    monkeypatch.setattr(os, "geteuid", lambda: 1000)
    monkeypatch.setenv("SUDO_UID", "1000")
    assert sandbox._main(["enter", "{}", "--", "/bin/true"]) == 126


@pytest.mark.ordinary_environment(reason="sandbox identity checks need the invoking user's real uid and passwd home (#2065)")
def test_sudo_identity_forgery_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    # Item 5/6: env-claimed uid/gid must match the sudo parent's real ids.
    uid, gid = os.getuid(), os.getgid()
    monkeypatch.setenv("SUDO_UID", str(uid))
    monkeypatch.setenv("SUDO_GID", str(gid))
    good = f"Name:\tsudo\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t{gid}\t{gid}\t{gid}\t{gid}\n"
    sandbox._sudo_identity(good)
    forged_uid = f"Name:\tsudo\nUid:\t{uid + 1}\t{uid + 1}\t{uid + 1}\t{uid + 1}\nGid:\t{gid}\t{gid}\t{gid}\t{gid}\n"
    with pytest.raises(sandbox.SandboxError, match="sudo monitor"):
        sandbox._sudo_identity(forged_uid)
    forged_gid = f"Name:\tsudo\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t{gid}\t{gid}\t{gid}\t{gid}\n"
    monkeypatch.setenv("SUDO_GID", "987654")
    with pytest.raises(sandbox.SandboxError, match="sudo gid"):
        sandbox._sudo_identity(forged_gid)


def test_tmp_percent_form_is_capped_like_the_absolute_form(tmp_path: Path) -> None:
    # I5: "100%" of a large host is far over the 64 GiB absolute cap.
    control = _control(tmp_path)
    document = _document(tmp_path, control)
    view = document["view"]
    assert isinstance(view, dict)
    host = 128 * (1 << 30)
    with pytest.raises(sandbox.SandboxError, match="tmp_size"):
        sandbox._check_root_schema(
            {**document, "view": {**view, "tmp_size": "100%"}}, host_memory_bytes=host
        )
    sandbox._check_root_schema(
        {**document, "view": {**view, "tmp_size": "50%"}}, host_memory_bytes=host
    )


def test_root_schema_type_checks_every_view_value(tmp_path: Path) -> None:
    # I1b: a non-list masks (or any wrongly typed value) refuses at the
    # schema, not as a late assert inside build_view.
    control = _control(tmp_path)
    document = _document(tmp_path, control)
    view = document["view"]
    assert isinstance(view, dict)
    for key, bad in (
        ("home", 123),
        ("home_layer", None),
        ("masks", "not-a-list"),
        ("home_binds", ".config"),
        ("binds", [["/a", "/b"], ["/a", 7]]),
        ("binds", "/a:/b"),
        ("protect_system", "yes"),
        ("eden_backing", 42),
    ):
        with pytest.raises(sandbox.SandboxError, match=key):
            sandbox._check_root_schema({**document, "view": {**view, key: bad}})


def test_strict_verification_uses_pinned_bind_records(tmp_path: Path) -> None:
    # Review finding 3: verification compares the post-build target fd
    # with the identity recorded from the pinned source/open_tree fds,
    # including when source and target are different paths.
    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
source = os.path.join(base, "source")
target = os.path.join(base, "target")
other = os.path.join(base, "other")
os.makedirs(source); os.makedirs(target); os.makedirs(other)
fd = sandbox._resolve_fd(source, [base])
sandbox._bind_fd_strict(fd, target, [base])
os.close(fd)
record = sandbox._STRICT_BIND_RECORDS[-1]
assert record["target"] == target
sandbox._verify_mount_points({}, records=sandbox._STRICT_BIND_RECORDS, roots=[base])
bad = dict(record, ino=record["ino"] + 1)
try:
    sandbox._verify_mount_points({}, records=[bad], roots=[base])
except sandbox.SandboxError:
    pass
else:
    raise AssertionError("a record for another inode was accepted")
wrong_target = dict(record, target=other)
try:
    sandbox._verify_mount_points({}, records=[wrong_target], roots=[base])
except sandbox.SandboxError:
    pass
else:
    raise AssertionError("a bind record was accepted at another target")
print("VERIFY-RECORDS-OK")
'''
    completed = _userns_completed(script, py, str(tmp_path))
    assert completed.returncode == 0, completed.stderr
    assert "VERIFY-RECORDS-OK" in completed.stdout


def test_resolve_fd_stays_beneath_its_root(tmp_path: Path) -> None:
    # I1: resolution is openat2 BENEATH|NO_SYMLINKS from the root fd.
    (tmp_path / "real").mkdir()
    descriptor = sandbox._resolve_fd(str(tmp_path / "real"), [str(tmp_path)])
    try:
        assert os.fstat(descriptor).st_ino == os.stat(tmp_path / "real").st_ino
    finally:
        os.close(descriptor)
    (tmp_path / "link").symlink_to("/etc")
    with pytest.raises(sandbox.SandboxError):
        sandbox._resolve_fd(str(tmp_path / "link" / "passwd"), [str(tmp_path)])
    created = sandbox._resolve_fd(str(tmp_path / "made"), [str(tmp_path)], create="dir")
    os.close(created)
    assert (tmp_path / "made").is_dir()


def test_resolve_fd_refuses_paths_outside_trusted_roots(tmp_path: Path) -> None:
    with pytest.raises(sandbox.SandboxError, match="trusted root"):
        sandbox._resolve_fd("/etc/passwd", [str(tmp_path)])


def test_config_tmp_size_is_capped() -> None:
    with pytest.raises(sandbox.SandboxError, match="tmp_size"):
        sandbox.settings_from_obj({"tmp_size": "1T"})
    with pytest.raises(sandbox.SandboxError, match="tmp_size"):
        sandbox.settings_from_obj({"tmp_size": "0"})


def test_strict_limit_propagation_refuses_resolution_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    point = str(tmp_path)
    monkeypatch.setattr(sandbox, "_mounts", lambda: [(point, 0)])

    def missing(point: str, roots: object, **kwargs: object) -> int:
        raise sandbox.SandboxError("cannot resolve; refusing")

    monkeypatch.setattr(sandbox, "_resolve_fd", missing)
    with pytest.raises(sandbox.SandboxError, match="cannot resolve"):
        sandbox._limit_propagation([], strict_fd=True, strict_roots=[point])


def test_fd_mounts_survive_source_and_target_swaps(tmp_path: Path) -> None:
    # I1: inside a throwaway user namespace, bind by resolved fd after
    # both names are swapped: the fd, not the name, is mounted.
    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")

def put(path, text):
    os.makedirs(path, exist_ok=True)
    with open(os.path.join(path, "marker"), "w", encoding="utf-8") as handle:
        handle.write(text)

src_a, src_b = os.path.join(base, "srcA"), os.path.join(base, "srcB")
dst, dst2 = os.path.join(base, "dst"), os.path.join(base, "dst2")
victim = os.path.join(base, "victim")
put(src_a, "A"); put(src_b, "B"); put(victim, "V")
os.makedirs(dst); os.makedirs(dst2)
roots = [base]
# Source swap: resolve A, then put B at A's name; the bind mounts A.
fd_a = sandbox._resolve_fd(src_a, roots)
os.rename(src_a, os.path.join(base, "oldA"))
os.rename(src_b, src_a)
sandbox._bind_fd_strict(fd_a, dst, roots)
os.close(fd_a)
assert open(os.path.join(dst, "marker"), encoding="utf-8").read() == "A"
# Target swap: resolve dst2, replace its name with a symlink to the
# victim; the mount lands on the resolved (renamed) directory only.
fd_t = sandbox._resolve_fd(dst2, roots)
os.rename(dst2, os.path.join(base, "dst2old"))
os.symlink(victim, dst2)
fd_b = sandbox._resolve_fd(os.path.join(base, "oldA"), roots)
sandbox._bind_resolved_fd(fd_b, fd_t)
os.close(fd_b); os.close(fd_t)
assert open(os.path.join(base, "dst2old", "marker"), encoding="utf-8").read() == "A"
assert not os.path.ismount(victim)
assert open(os.path.join(victim, "marker"), encoding="utf-8").read() == "V"
print("FD-MOUNTS-OK")
'''
    completed = _userns_completed(script, py, str(tmp_path))
    assert completed.returncode == 0, completed.stderr
    assert "FD-MOUNTS-OK" in completed.stdout


def test_strict_fd_build_view_in_a_user_namespace() -> None:
    # I1/I2 end-to-end for the strict builder without sudo: build a
    # real view with fd mounts inside a throwaway user namespace and
    # check the visible result (binds show, masks hide, /tmp is fresh).
    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
home = os.path.join(base, "home")
spec = {
    "home": home,
    "home_layer": os.path.join(base, "layer"),
    "home_mode": "ro",
    "home_aliases": [],
    "home_binds": [],
    "read_only": [],
    "binds": [[os.path.join(base, "slot"), os.path.join(base, "slot")]],
    "masks": [os.path.join(home, ".ssh")],
    "tmp_size": "64M",
    "protect_system": False,
    "propagate": [],
    "cwd": base,
}
sandbox.build_view(spec, strict_fd=True, strict_roots=[base])
assert open(os.path.join(base, "slot", "file"), encoding="utf-8").read() == "slot"
ssh = os.path.join(home, ".ssh")
assert not os.path.exists(ssh) or os.listdir(ssh) == []
assert os.listdir("/tmp") == []
with open("/tmp/probe", "w", encoding="utf-8") as handle:
    handle.write("x")
sandbox._verify_mount_points({**spec, "home": home}, roots=[base])
print("STRICT-VIEW-OK")
'''
    # Scratch under /var/tmp, not /tmp: the built view covers /tmp.
    import shutil
    import tempfile

    base = Path(tempfile.mkdtemp(prefix="wrkslots-strict-", dir="/var/tmp"))
    try:
        (base / "home" / ".ssh").mkdir(parents=True)
        (base / "home" / ".ssh" / "secret").write_text("s", encoding="utf-8")
        (base / "layer").mkdir()
        (base / "slot").mkdir()
        (base / "slot" / "file").write_text("slot", encoding="utf-8")
        completed = _userns_completed(script, py, str(base))
    finally:
        shutil.rmtree(base, ignore_errors=True)
    assert completed.returncode == 0, completed.stderr
    assert "STRICT-VIEW-OK" in completed.stdout


#: The exact entry every real-mount case in this file makes, plus one
#: tmpfs mount to prove the namespace it lands in can mount at all. Each
#: step tags itself before it runs, because the skip below may trust a
#: refusal only once it knows which step refused. The probe loads libc
#: before the try, because a host where that fails hasn't refused a
#: namespace -- it's broken in a way the cases should show. Production
#: _mount loads it again inside the try, but that load can only repeat
#: one that already succeeded, and a failure there carries no errno, so
#: the classifier reds it either way.
_USERNS_PROBE = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
uid, gid = os.getuid(), os.getgid()
libc = sandbox._libc()
step = "unshare"
try:
    sandbox._check(libc.unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
    step = "setgroups"
    sandbox._write("/proc/self/setgroups", "deny")
    step = "uid_map"
    sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
    step = "gid_map"
    sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
    step = "mount"
    sandbox._mount("tmpfs", sys.argv[2], "tmpfs", 0, "size=1m")
except (OSError, sandbox.MountError) as exc:
    print(f"USERNS-REFUSED step={step} errno={exc.errno} {type(exc).__name__}: {exc}")
    raise SystemExit(3)
print("USERNS-OK")
'''

#: The errnos each probe step may honestly return on a host that won't
#: grant the capability, and no others. The probe calls the production
#: wrappers (_check, _write, _mount), so a flat list would let EINVAL
#: back in through the mount and a bad flag in _mount would skip nine
#: cases instead of reddening them. Unshare also answers the namespace
#: count limits; the id maps answer only a permission refusal, since
#: anything else is our own format; the mount may find no tmpfs. ENOMEM
#: and EIO stay red everywhere, as they do for the twin namespace probe
#: in test_unit_proof_teardown.py, because they're host trouble worth
#: seeing rather than a capability the runner lacks.
_USERNS_CAPABILITY_ERRNOS: dict[str, frozenset[int]] = {
    "unshare": frozenset(
        {errno.EPERM, errno.ENOSYS, errno.EINVAL, errno.ENOSPC, errno.EUSERS}
    ),
    "setgroups": frozenset({errno.EACCES, errno.EPERM}),
    "uid_map": frozenset({errno.EACCES, errno.EPERM}),
    "gid_map": frozenset({errno.EACCES, errno.EPERM}),
    "mount": frozenset({errno.EPERM, errno.EACCES, errno.ENODEV}),
}


def _userns_probe_refusal(completed: subprocess.CompletedProcess[str]) -> str | None:
    """The capability refusal from a probe run, None when the probe
    proved the namespace, and an error for anything else. A probe that
    exits 0 without its token as a whole line has proved nothing, and an
    import error, a refusal the table doesn't list for its step, or a
    bug in the probe itself must never read as a missing capability."""

    if completed.returncode == 0 and "USERNS-OK" in completed.stdout.splitlines():
        return None
    if completed.returncode == 3:
        for line in completed.stdout.splitlines():
            if not line.startswith("USERNS-REFUSED "):
                continue
            detail = line.removeprefix("USERNS-REFUSED ")
            fields = detail.split(" ", 2)
            if (
                len(fields) == 3
                and fields[0].startswith("step=")
                and fields[1].startswith("errno=")
            ):
                try:
                    error: int | None = int(fields[1].removeprefix("errno="))
                except ValueError:
                    error = None  # no errno, as when libc won't load
                step = fields[0].removeprefix("step=")
                if error is not None and error in _USERNS_CAPABILITY_ERRNOS.get(
                    step, frozenset()
                ):
                    return detail
            break  # the first refusal decides; a later line can't rescue it
    raise AssertionError(
        f"the user-namespace probe failed unexpectedly (rc {completed.returncode}): "
        f"{completed.stdout.strip()} {completed.stderr.strip()}"
    )


@functools.lru_cache(maxsize=None)
def _userns_refusal(py: str) -> str | None:
    import sys
    import tempfile

    with tempfile.TemporaryDirectory(prefix="wrkslots-userns-probe-") as base:
        completed = subprocess.run(
            [sys.executable, "-c", _USERNS_PROBE, py, base],
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )
    return _userns_probe_refusal(completed)


def _userns_completed(script: str, py: str, *args: str) -> subprocess.CompletedProcess[str]:
    import sys

    # Asking whether unshare failed wasn't asking enough. A hosted
    # runner lets the unshare through and then refuses
    # the setgroups write with EACCES, so stderr held no "unshare" and
    # every real-mount case in this file failed instead of skipping
    # (nightly 50794774776). The probe makes the cases' own entry, and
    # only a refusal its step may honestly return skips: once the probe
    # has proved this host, a case that still can't enter is a real
    # failure.
    refusal = _userns_refusal(py)
    if refusal is not None:
        pytest.skip(
            "capability missing: an unprivileged user+mount namespace with an id map "
            f"and a tmpfs mount ({refusal}); this case's real fd mounts can't run "
            "here, so that coverage comes from local validation"
        )
    return subprocess.run(
        [sys.executable, "-c", script, py, *args],
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )


def test_userns_probe_names_a_refused_id_map_and_nothing_else(tmp_path: Path) -> None:
    # The skip can't quietly eat local coverage. The probe runs through
    # the production wrappers, and this file holds their only real mount
    # coverage, so a refusal counts only when its step and errno are
    # ones a host that won't grant the capability honestly returns; a
    # regression in _mount, a transient ENOMEM or a missing libc fails
    # by name instead. A proved namespace runs the cases. Classifying
    # synthetic lines can't hold that alone, though, because the step
    # tags live in the probe script: delete every tag after unshare and
    # the classifier still looks perfect while the probe itself skips a
    # mount EINVAL as an unshare refusal. The second half of this case
    # therefore executes _USERNS_PROBE against a fake sandbox.
    def completed(returncode: int, stdout: str = "", stderr: str = "") -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(args=[], returncode=returncode, stdout=stdout, stderr=stderr)

    def refused(step: str, error: int | None, message: str = "MountError: refused") -> subprocess.CompletedProcess[str]:
        return completed(3, f"USERNS-REFUSED step={step} errno={error} {message}\n")

    assert _userns_probe_refusal(completed(0, "USERNS-OK\n")) is None
    hosted = refused(
        "setgroups",
        errno.EACCES,
        "PermissionError: [Errno 13] Permission denied: '/proc/self/setgroups'",
    )
    assert _userns_probe_refusal(hosted) == (
        "step=setgroups errno=13 PermissionError: "
        "[Errno 13] Permission denied: '/proc/self/setgroups'"
    )
    # The honest errnos differ by step, so the table's per step rather
    # than flat: EINVAL from unshare means no user namespaces, while
    # EINVAL from an id map or the mount means our own call was wrong.
    capability = {
        "unshare": (errno.EPERM, errno.ENOSYS, errno.EINVAL, errno.ENOSPC, errno.EUSERS),
        "setgroups": (errno.EACCES, errno.EPERM),
        "uid_map": (errno.EACCES, errno.EPERM),
        "gid_map": (errno.EACCES, errno.EPERM),
        "mount": (errno.EPERM, errno.EACCES, errno.ENODEV),
    }
    # Equality, not just the sampled lines below: adding ELOOP or
    # EOPNOTSUPP to the mount would pass every line this case feeds the
    # classifier, since no sampled negative can name an errno nobody
    # thought to sample.
    assert _USERNS_CAPABILITY_ERRNOS == {
        step: frozenset(errors) for step, errors in capability.items()
    }
    for step, errors in capability.items():
        for error in errors:
            assert _userns_probe_refusal(refused(step, error)) == (
                f"step={step} errno={error} MountError: refused"
            ), (step, error)
    # A tmpfs EINVAL wears the hosted shape's clothing -- rc 3, the
    # refusal token, a real errno -- and still fails by name, because
    # a bad flag or a swapped argument in _mount is what produces it.
    with pytest.raises(AssertionError, match=r"failed unexpectedly.*step=mount errno=22"):
        _userns_probe_refusal(
            refused("mount", errno.EINVAL, "MountError: mount tmpfs on X: Invalid argument")
        )
    broken = [
        completed(0),  # exits 0 without proving anything
        # The token is a whole line or it isn't the token, the same
        # reading the recovery probe uses: a longer word that starts
        # with it, or the token quoted inside an error line, proves no
        # host.
        completed(0, "USERNS-OKAY\n"),
        completed(0, "error: the probe never printed USERNS-OK\n"),
        completed(3, "something else\n"),
        completed(1, stderr="ModuleNotFoundError: No module named 'wrkslots'"),
        # The pre-step spelling names no step, so it proves nothing.
        completed(3, "USERNS-REFUSED PermissionError errno=13: '/proc/self/setgroups'\n"),
    ] + [
        refused(step, error)
        for step, error in (
            ("unshare", errno.ENOMEM),  # host trouble worth seeing
            ("setgroups", errno.EINVAL),  # our format, not the host
            ("setgroups", errno.EIO),
            ("setgroups", errno.ENODEV),  # honest only from the mount
            ("uid_map", errno.EINVAL),
            ("gid_map", errno.EIO),
            ("mount", errno.ENOMEM),
            ("mount", errno.ENOENT),
            ("mount", errno.EUSERS),  # honest only from unshare
            ("mount", None),  # a missing libc carries no errno
            ("libc", errno.EPERM),  # no such step in the refusal path
        )
    ]
    for probe in broken:
        with pytest.raises(AssertionError, match="failed unexpectedly"):
            _userns_probe_refusal(probe)
    # Now the probe itself, and the wiring around it, through one fake
    # wrkslots.sandbox that only logs its calls and fails the step its
    # control file names. Nothing here enters a namespace or mounts
    # anything, but everything else is the real path: _userns_completed
    # runs _USERNS_PROBE in a subprocess against the fake root as its
    # py argument, in the probe's own temporary directory, and the
    # classifier judges whatever the script actually prints. That's
    # what holds the step tags, the entry's order and arguments, and
    # the tmpfs mount -- none of which a synthetic line can see.
    fake_sandbox = r'''
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FAIL = (ROOT / "fail").read_text(encoding="utf-8").split()
_CLONE_NEWNS = 0x00020000
_CLONE_NEWUSER = 0x10000000


class MountError(RuntimeError):
    def __init__(self, message, error):
        super().__init__(message)
        self.errno = error


def _log(line):
    with open(ROOT / "calls.log", "a", encoding="utf-8") as handle:
        handle.write(line + "\n")


def _error(step):
    return int(FAIL[1]) if FAIL[0] == step else None


class _Libc:
    def unshare(self, flags):
        _log(f"unshare flags={flags}")
        return -1 if _error("unshare") is not None else 0


def _libc():
    _log("libc")
    error = _error("libc")
    if error is not None:
        raise OSError(error, os.strerror(error))
    return _Libc()


def _check(result, what):
    _log(f"check result={result} what={what!r}")
    if result != 0:
        error = _error("unshare")
        raise MountError(f"{what}: {os.strerror(error)}", error)


def _write(path, text):
    _log(f"write path={path!r} text={text!r}")
    error = _error(path.rsplit("/", 1)[1])
    if error is not None:
        raise OSError(error, os.strerror(error), path)


def _mount(source, target, fstype, flags, data=None):
    probe_dir = os.path.isdir(target) and os.path.basename(target).startswith(
        "wrkslots-userns-probe-"
    )
    _log(
        f"mount source={source!r} fstype={fstype!r} flags={flags} "
        f"data={data!r} probe_dir={probe_dir}"
    )
    error = _error("mount")
    if error is not None:
        raise MountError(
            f"mount {source or fstype} on {target}: {os.strerror(error)}", error
        )
'''

    def fake_py(name: str, fail: str | None = None, error: int | None = None) -> Path:
        # A root per scenario, because _userns_refusal caches by the py
        # path: one shared root would hand every later scenario the
        # first scenario's answer.
        root = tmp_path / name
        (root / "wrkslots").mkdir(parents=True)
        (root / "wrkslots" / "__init__.py").write_text("", encoding="utf-8")
        (root / "wrkslots" / "sandbox.py").write_text(fake_sandbox, encoding="utf-8")
        control = "none\n" if fail is None else f"{fail} {error}\n"
        (root / "fail").write_text(control, encoding="utf-8")
        return root

    def calls(root: Path) -> list[str]:
        return (root / "calls.log").read_text(encoding="utf-8").splitlines()

    def must_not_skip(root: Path, script: str) -> subprocess.CompletedProcess[str]:
        # An unexpected skip has to become a failure here, because a
        # skip exception that escapes turns this pinning case itself
        # into a skip -- and a skipped pin is a green suite, which is
        # the quiet coverage loss the pin exists to prevent.
        try:
            return _userns_completed(script, str(root))
        except pytest.skip.Exception as skipped:
            raise AssertionError(
                f"the probe skipped a scenario that must not skip: {skipped}"
            ) from skipped

    uid, gid = os.getuid(), os.getgid()
    uid_map, gid_map = f"{uid} {uid} 1\n", f"{gid} {gid} 1\n"
    # The cases' own entry, whole and in order, ending in the tmpfs
    # mount on the probe directory that existed while it was attempted.
    # A probe that stopped mounting would leave the last line off and
    # fail here, rather than fail closed somewhere downstream.
    entry = [
        "libc",
        f"unshare flags={0x10000000 | 0x00020000}",
        "check result=0 what='unshare'",
        "write path='/proc/self/setgroups' text='deny'",
        f"write path='/proc/self/uid_map' text={uid_map!r}",
        f"write path='/proc/self/gid_map' text={gid_map!r}",
        "mount source='tmpfs' fstype='tmpfs' flags=0 data='size=1m' probe_dir=True",
    ]
    # A proved host really runs the case's script. Checking only the
    # skips would let an always-skip helper pass here and take all nine
    # real cases with it.
    proved = fake_py("proved")
    ran = must_not_skip(proved, "print('CASE-RAN')")
    assert ran.returncode == 0, ran.stderr
    assert "CASE-RAN" in ran.stdout.splitlines()
    assert calls(proved) == entry
    # Failing each step in turn reports that step's own name, with the
    # calls stopping at the refusal. This is the tag-deleting accident,
    # caught directly: under an all-unshare probe the setgroups EACCES
    # would red instead of skipping, and the two id maps couldn't be
    # told apart at all.
    refused_steps = (
        ("unshare", errno.EPERM, 3),
        ("setgroups", errno.EACCES, 4),
        ("uid_map", errno.EACCES, 5),
        ("gid_map", errno.EACCES, 6),
        ("mount", errno.ENODEV, 7),
    )
    messages: dict[str, str] = {}
    for step, error, through in refused_steps:
        root = fake_py(f"refused-{step}", step, error)
        with pytest.raises(pytest.skip.Exception) as skipped:
            _userns_completed(
                "raise AssertionError('the script ran anyway')", str(root)
            )
        messages[step] = str(skipped.value)
        assert f"step={step} errno={error}" in messages[step], messages[step]
        assert "capability missing" in messages[step]
        wanted = entry[:through]
        if step == "unshare":
            wanted[-1] = "check result=-1 what='unshare'"
        assert calls(root) == wanted, step
    # The hosted shape, now produced by the probe rather than recited
    # to it: the skip names the refused write and the lost mounts.
    assert "/proc/self/setgroups" in messages["setgroups"]
    assert "real fd mounts can't run here" in messages["setgroups"]
    # And the regression this commit exists to keep red, through the
    # real wiring from the probe script to the helper: a tmpfs EINVAL
    # fails by name instead of skipping nine cases. Under an all-unshare
    # probe this same run would print step=unshare errno=22 and skip.
    einval = fake_py("mount-einval", "mount", errno.EINVAL)
    with pytest.raises(AssertionError, match=r"failed unexpectedly.*step=mount errno=22"):
        must_not_skip(einval, "raise AssertionError('the script ran anyway')")
    assert calls(einval) == entry
    # Loading libc sits before the try, so even an EPERM there -- honest
    # from unshare, the first tag -- crashes the probe with no refusal
    # token at all. Moving the load inside would skip this instead.
    libc = fake_py("libc-eperm", "libc", errno.EPERM)
    with pytest.raises(AssertionError) as broken_libc:
        must_not_skip(libc, "raise AssertionError('the script ran anyway')")
    assert "failed unexpectedly (rc 1)" in str(broken_libc.value)
    assert "USERNS-REFUSED" not in str(broken_libc.value)
    assert calls(libc) == ["libc"]


def test_strict_noatime_remount_and_recursive_nosuid_in_a_user_namespace(tmp_path: Path) -> None:
    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox as s
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
s._check(s._libc().unshare(s._CLONE_NEWUSER | s._CLONE_NEWNS), "unshare")
s._write("/proc/self/setgroups", "deny")
s._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
s._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
point = os.path.join(base, "noatime")
os.makedirs(point)
s._mount("tmpfs", point, "tmpfs", s._MS_NOATIME, "size=1m")
flags = next(value for candidate, value in reversed(s._mounts()) if candidate == point)
failures = s._remount_tree_read_only(point, strict_fd=True, strict_roots=[base])
assert failures == [], failures
try:
    open(os.path.join(point, "still-writable"), "w", encoding="utf-8").write("x")
except OSError:
    pass
else:
    raise AssertionError("a noatime mount stayed writable after the strict sweep")

source = os.path.join(base, "tree")
child = os.path.join(source, "child")
other = os.path.join(base, "other")
mountpoint = os.path.join(base, "mountpoint")
os.makedirs(child); os.makedirs(other); os.makedirs(mountpoint)
s._mount(source, mountpoint, None, s._MS_BIND)
source = mountpoint
child = os.path.join(source, "child")
s._mount(other, child, None, s._MS_BIND)
s._remount_nosuid_nodev(source, strict_fd=True, strict_roots=[base])
rows = {}
for line in open("/proc/self/mountinfo", encoding="utf-8"):
    fields = line.split(" - ", 1)[0].split()
    rows.setdefault(fields[4], []).append(fields[5])
assert "nosuid" in rows[source][-1] and "nosuid" in rows[child][-1], rows
print("NOATIME-NOSUID-OK")
'''
    completed = _userns_completed(script, py, str(tmp_path))
    assert completed.returncode == 0, completed.stderr
    assert "NOATIME-NOSUID-OK" in completed.stdout


def test_strict_build_binds_under_box_tmp_and_confirms_masks(tmp_path: Path) -> None:
    import shutil
    import tempfile

    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base, gate = sys.argv[2], sys.argv[3]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
spec = {
    "home": os.path.join(base, "home"), "home_layer": os.path.join(base, "layer"),
    "home_mode": "ro", "home_aliases": [], "home_binds": [], "read_only": [],
    "binds": [[gate, gate], [os.path.join(base, "slot"), os.path.join(base, "slot")]],
    "masks": [os.path.join(base, "secret-dir"), os.path.join(base, "secret-file")],
    "tmp_size": "64M", "protect_system": False, "propagate": [], "cwd": base,
}
sandbox.build_view(spec, strict_fd=True, strict_roots=[base, "/tmp"])
assert open(os.path.join(gate, "queue"), encoding="utf-8").read() == "queued"
assert os.listdir(os.path.join(base, "secret-dir")) == []
assert open(os.path.join(base, "secret-file"), encoding="utf-8").read() == ""
print("TMP-MASKS-OK")
'''
    gate = tmp_path / "gate"
    gate.mkdir()
    (gate / "queue").write_text("queued", encoding="utf-8")
    base = Path(tempfile.mkdtemp(prefix="wrkslots-strict-", dir="/var/tmp"))
    try:
        (base / "home").mkdir()
        (base / "layer").mkdir()
        (base / "slot").mkdir()
        (base / "secret-dir").mkdir()
        (base / "secret-dir" / "secret").write_text("hidden", encoding="utf-8")
        (base / "secret-file").write_text("hidden", encoding="utf-8")
        completed = _userns_completed(script, py, str(base), str(gate))
    finally:
        shutil.rmtree(base, ignore_errors=True)
    assert completed.returncode == 0, completed.stderr
    assert "TMP-MASKS-OK" in completed.stdout


def test_strict_mask_symlink_is_refused() -> None:
    import shutil
    import tempfile

    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
spec = {
    "home": os.path.join(base, "home"), "home_layer": os.path.join(base, "layer"),
    "home_mode": "ro", "home_aliases": [], "home_binds": [], "read_only": [],
    "binds": [], "masks": [os.path.join(base, "link")], "tmp_size": "64M",
    "protect_system": False, "propagate": [], "cwd": base,
}
try:
    sandbox.build_view(spec, strict_fd=True, strict_roots=[base])
except sandbox.SandboxError:
    print("MASK-SYMLINK-REFUSED")
else:
    raise AssertionError("a symlinked mask was resolved and mounted")
'''
    base = Path(tempfile.mkdtemp(prefix="wrkslots-strict-", dir="/var/tmp"))
    try:
        (base / "home").mkdir()
        (base / "layer").mkdir()
        (base / "secret").mkdir()
        (base / "link").symlink_to(base / "secret", target_is_directory=True)
        completed = _userns_completed(script, py, str(base))
    finally:
        shutil.rmtree(base, ignore_errors=True)
    assert completed.returncode == 0, completed.stderr
    assert "MASK-SYMLINK-REFUSED" in completed.stdout


def test_strict_build_with_roots_below_a_covered_home() -> None:
    # Review finding 1 (second round): trusted roots live below
    # $HOME; once the layer bind covers $HOME, cached root fds must
    # not steer later binds, sweeps or checks onto the covered tree.
    import shutil
    import tempfile

    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox as s
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
s._check(s._libc().unshare(s._CLONE_NEWUSER | s._CLONE_NEWNS), "unshare")
s._write("/proc/self/setgroups", "deny")
s._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
s._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
home = os.path.join(base, "home")
work = os.path.join(home, "work")
proj = os.path.join(work, "proj")
control = os.path.join(proj, "worktrees")
slot = os.path.join(control, "slots", "s1")
other = os.path.join(control, "slots", "other")
state = os.path.join(control, "slot-state", "s1")
layer = os.path.join(state, "home")
for directory in (home + "/.ssh", slot, other, layer + "/work", layer + "/.ssh", control + "/slot-state"):
    os.makedirs(directory, exist_ok=True)
open(os.path.join(slot, "file"), "w", encoding="utf-8").write("slot")
open(os.path.join(other, "file"), "w", encoding="utf-8").write("other")
open(os.path.join(home, ".ssh", "id"), "w", encoding="utf-8").write("secret")
open(os.path.join(control, "slot-state", "other-secret"), "w", encoding="utf-8").write("cred")
roots = [home, control, proj, "/tmp", slot, state]
spec = {
    "home": home, "home_layer": layer, "home_mode": "ro", "home_aliases": [],
    "home_binds": ["work", ".ssh"], "read_only": [control],
    "binds": [[slot, slot]],
    "masks": [home + "/.ssh", control + "/slot-state"],
    "tmp_size": "64M", "protect_system": True, "propagate": [], "cwd": "/",
}
s.build_view(spec, strict_fd=True, strict_roots=roots)
s._verify_mount_points(spec, records=s._STRICT_BIND_RECORDS, roots=roots)
s._remount_nosuid_nodev(slot, strict_fd=True, strict_roots=roots)

def probe(path):
    try:
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("x")
        os.unlink(path)
        return "WRITABLE"
    except OSError:
        return "ro"

assert open(os.path.join(slot, "file"), encoding="utf-8").read() == "slot"
assert probe(os.path.join(slot, "probe")) == "WRITABLE"
assert probe(os.path.join(other, "probe")) == "ro"
assert probe(os.path.join(proj, "probe")) == "ro"
assert probe(os.path.join(home, "probe")) == "WRITABLE"
assert os.listdir(os.path.join(control, "slot-state")) == []
assert os.listdir(os.path.join(home, ".ssh")) == []
print("NESTED-ROOTS-OK")
'''
    base = Path(tempfile.mkdtemp(prefix="wrkslots-nested-", dir="/var/tmp"))
    try:
        completed = _userns_completed(script, py, str(base))
    finally:
        shutil.rmtree(base, ignore_errors=True)
    assert completed.returncode == 0, completed.stderr
    assert "NESTED-ROOTS-OK" in completed.stdout


def test_strict_mount_syscalls_fail_closed(monkeypatch: pytest.MonkeyPatch) -> None:
    # I1: no fd-mount syscall, no root launch; never a path fallback.
    def missing(number: int, *args: object) -> int:
        raise sandbox.MountError("syscall unavailable", 38)  # ENOSYS

    monkeypatch.setattr(sandbox, "_syscall", missing)
    with pytest.raises(sandbox.SandboxError, match="refusing"):
        sandbox._require_fd_mount_syscalls()


@pytest.mark.ordinary_environment(reason="sandbox identity checks need the invoking user's real uid and passwd home (#2065)")
def test_claim_prefixes_and_layer_parent_are_refused(tmp_path: Path) -> None:
    # I4: a slot claimed under a claim prefix is not registered, and a
    # state directory outside the control directory refuses.
    control = _control(tmp_path)
    document = _document(tmp_path, control)
    view = document["view"]
    registered = document["registered"]
    assert isinstance(view, dict) and isinstance(registered, dict)
    trusted = sandbox._verify_registered(document, view, os.getuid())
    escape = {**view, "home_layer": str(tmp_path / "outside" / "home")}
    with pytest.raises(sandbox.SandboxError, match="state directory"):
        sandbox._check_root_paths(escape, trusted, os.getuid())
    forged = json.loads(json.dumps(document))
    forged["registered"]["slot_path"] = "/var/tmp/evil-slot"
    rows_path = control / "ACTIVE.test.json"
    rows_path.write_text(
        json.dumps({"slots": [{"slot": "s1", "agent": "worker",
                                "checkouts": [{"path": "../..//var/tmp/evil-slot"}]}]}),
        encoding="utf-8",
    )
    with pytest.raises(sandbox.SandboxError):
        sandbox._verify_registered(forged, view, os.getuid())


def test_no_new_privs_is_set_by_the_seal() -> None:
    # Kernel sanity only: the seal prctl works. The seal itself is
    # exercised through enter_root by the live root test in
    # test_slot_images (installed helper required); see I4.
    import subprocess
    import sys

    completed = subprocess.run(
        [
            sys.executable, "-c",
            "import ctypes; libc = ctypes.CDLL(None); "
            "assert libc.prctl(38, 1, 0, 0, 0) == 0; "
            "print([l for l in open('/proc/self/status') if l.startswith('NoNewPrivs')][0].strip())",
        ],
        capture_output=True, text=True, check=False, timeout=30,
    )
    assert completed.returncode == 0, completed.stderr
    assert "NoNewPrivs:\t1" in completed.stdout


def test_seal_and_dumpable_are_pinned() -> None:
    source = inspect.getsource(sandbox.enter_root)
    assert "_PR_SET_DUMPABLE, 0" in source
    assert "_PR_SET_DUMPABLE, 1" not in source
    # (a): root mode is sealed; harness setuid steps fail honestly there.
    assert "_prctl(_PR_SET_NO_NEW_PRIVS, 1)" in source


def test_strict_build_reads_the_mount_table_a_constant_number_of_times() -> None:
    # #2191: the strict build used to re-read and re-parse all of
    # /proc/self/mountinfo twice per home bind (plus once per tree
    # remount), so a real $HOME with hundreds of entries on a host with
    # a large mount table took minutes and the box looked hung. The
    # build now reads the table a constant number of times however
    # many entries it binds.
    import shutil
    import tempfile

    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
reads = [0]
real_ids = sandbox._mount_ids_by_point
real_mounts = sandbox._mounts
def counting_ids():
    reads[0] += 1
    return real_ids()
def counting_mounts():
    reads[0] += 1
    return real_mounts()
sandbox._mount_ids_by_point = counting_ids
sandbox._mounts = counting_mounts
entries = [f"e{index:02d}" for index in range(40)]
spec = {
    "home": os.path.join(base, "home"), "home_layer": os.path.join(base, "layer"),
    "home_mode": "ro", "home_aliases": [], "home_binds": entries, "read_only": [],
    "binds": [], "masks": [], "tmp_size": "64M",
    "protect_system": True, "propagate": [], "cwd": base,
}
sandbox.build_view(spec, strict_fd=True, strict_roots=[base])
assert open(os.path.join(base, "home", "e07", "file"), encoding="utf-8").read() == "x"
try:
    open(os.path.join(base, "home", "e07", "new"), "w", encoding="utf-8").write("no")
except OSError:
    pass
else:
    raise AssertionError("a bound home entry stayed writable")
assert reads[0] <= 4, f"mount table read {reads[0]} times for 40 home binds"
print(f"MOUNT-READS-OK reads={reads[0]}")
'''
    base = Path(tempfile.mkdtemp(prefix="wrkslots-strict-", dir="/var/tmp"))
    try:
        for index in range(40):
            entry = base / "home" / f"e{index:02d}"
            entry.mkdir(parents=True)
            (entry / "file").write_text("x", encoding="utf-8")
            (base / "layer" / f"e{index:02d}").mkdir(parents=True)
        completed = _userns_completed(script, py, str(base))
    finally:
        shutil.rmtree(base, ignore_errors=True)
    assert completed.returncode == 0, completed.stderr
    assert "MOUNT-READS-OK" in completed.stdout


def test_strict_bind_with_a_stale_mount_id_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # #2191: the build's mount table is cached, so the bind proof must
    # fail closed: a mount id that was already known at the target
    # before the move is not proof the bind landed, and the build
    # refuses instead of leaving the entry unprotected. The refusal
    # itself is table logic over a resolved target, so it needs no
    # mount and runs everywhere; a hosted runner refusing the id map
    # used to take the whole case down with it, and the namespace case
    # below still checks the same proof against real mounts wherever
    # the host grants them.
    base = tmp_path.resolve()
    source, target = base / "src", base / "dst"
    source.mkdir()
    target.mkdir()
    known = 424242
    monkeypatch.setattr(sandbox, "_STRICT_MOUNT_IDS", {str(target): [known]})
    monkeypatch.setattr(sandbox, "_STRICT_BIND_RECORDS", [])
    # No build is in progress in this process, so no cached root or
    # box /tmp from another case may steer the resolution.
    monkeypatch.setattr(sandbox, "_STRICT_ROOT_FDS", {})
    monkeypatch.setattr(sandbox, "_STRICT_BOX_TMP_FD", None)
    mount_ids = iter([known, known + 1])

    def bind(source_fd: int, target_fd: int, *, recursive: bool = True) -> int:
        # The move's stubbed, but the fds it receives aren't: a bind
        # that resolved the source as its target must fail here too,
        # not only where the host grants the real mount below.
        held, wanted = os.fstat(source_fd), os.stat(source)
        assert (held.st_dev, held.st_ino) == (wanted.st_dev, wanted.st_ino)
        held, wanted = os.fstat(target_fd), os.stat(target)
        assert (held.st_dev, held.st_ino) == (wanted.st_dev, wanted.st_ino)
        return next(mount_ids)

    monkeypatch.setattr(sandbox, "_bind_resolved_fd", bind)
    source_fd = sandbox._resolve_fd(str(source), [str(base)])
    try:
        with pytest.raises(sandbox.SandboxError, match="did not land"):
            sandbox._bind_fd_strict(source_fd, str(target), [str(base)])
        # The refused bind is neither recorded nor noted in the table,
        # so nothing later in a build can trust it.
        assert sandbox._STRICT_BIND_RECORDS == []
        assert sandbox._STRICT_MOUNT_IDS == {str(target): [known]}
        # A fresh id at the same target is the proof the stale one
        # wasn't, and it lands in both the table and the records.
        sandbox._bind_fd_strict(source_fd, str(target), [str(base)])
    finally:
        os.close(source_fd)
    info = os.stat(source)
    assert sandbox._STRICT_MOUNT_IDS == {str(target): [known, known + 1]}
    assert sandbox._STRICT_BIND_RECORDS == [
        {"target": str(target), "dev": info.st_dev, "ino": info.st_ino, "mount_id": known + 1}
    ]


def test_strict_bind_mount_ids_are_checked_against_real_mounts() -> None:
    # The case above against the kernel: a real tmpfs already sits at
    # the first target, so its id is the one the build's table reads,
    # and a real bind at the second target shows a fresh id accepted
    # and the source visible through it.
    import shutil
    import tempfile

    py = str(Path(__file__).resolve().parents[2])
    script = r'''
import os, sys
sys.path.insert(0, sys.argv[1])
from wrkslots import sandbox
base = sys.argv[2]
uid, gid = os.getuid(), os.getgid()
sandbox._check(sandbox._libc().unshare(sandbox._CLONE_NEWUSER | sandbox._CLONE_NEWNS), "unshare")
sandbox._write("/proc/self/setgroups", "deny")
sandbox._write("/proc/self/uid_map", f"{uid} {uid} 1\n")
sandbox._write("/proc/self/gid_map", f"{gid} {gid} 1\n")
src = os.path.join(base, "src")
dst = os.path.join(base, "dst")
dst2 = os.path.join(base, "dst2")
# A real mount already sits at dst, so the build's table knows its id.
sandbox._mount("tmpfs", dst, "tmpfs", 0, "size=1m")
known = sandbox._mount_ids_by_point()[dst][0]
real_bind = sandbox._bind_resolved_fd
sandbox._bind_resolved_fd = lambda source_fd, target_fd, recursive=True: known
try:
    source_fd = sandbox._resolve_fd(src, [base])
    try:
        sandbox._bind_fd_strict(source_fd, dst, [base])
    finally:
        os.close(source_fd)
except sandbox.SandboxError:
    print("STALE-ID-REFUSED")
else:
    raise AssertionError("a bind whose mount id was already known at the target was trusted")
sandbox._bind_resolved_fd = real_bind
source_fd = sandbox._resolve_fd(src, [base])
try:
    sandbox._bind_fd_strict(source_fd, dst2, [base])
finally:
    os.close(source_fd)
assert open(os.path.join(dst2, "marker"), encoding="utf-8").read() == "src"
print("FRESH-ID-OK")
'''
    base = Path(tempfile.mkdtemp(prefix="wrkslots-strict-", dir="/var/tmp"))
    try:
        (base / "src").mkdir(parents=True)
        (base / "src" / "marker").write_text("src", encoding="utf-8")
        (base / "dst").mkdir()
        (base / "dst2").mkdir()
        completed = _userns_completed(script, py, str(base))
    finally:
        shutil.rmtree(base, ignore_errors=True)
    assert completed.returncode == 0, completed.stderr
    assert "STALE-ID-REFUSED" in completed.stdout
    assert "FRESH-ID-OK" in completed.stdout
