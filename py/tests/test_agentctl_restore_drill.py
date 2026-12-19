"""Reboot-free restore drill: the real host command end to end (#1133 restore-drill-proof).

Real: the built ``agentctl`` binary (``restore-teams`` and the per-registry
``restore`` it calls), a scratch registry with planted records, profiles and
``restore.json``, a scratch terminal server in a named test session on its
own socket, a scratch slot project (real Git repositories, the tracked
wrkslots launcher named by absolute path), the per-boot report files, exit
codes, queued briefs read back from each lane's queue, and slot ownership
read back through ``wrkslots status``.

Stubbed: harness processes only. Every lane runs one compiled fake Muse
(a custom harness must be an ELF image, so a shell script cannot stand in)
selected with ``AGENTCTL_MUSE_BIN``. It prints an idle composer frame,
records its environment and argv per session, and stays alive.

Boot identity split, stated plainly: the product reads the current boot id
from ``/proc/sys/kernel/random/boot_id`` and offers no environment or config
override, so a black-box binary run cannot be handed a fake current boot.
The drill plants the disk state a real reboot leaves behind -- records whose
pinned identities carry a previous boot id -- while the host reports the
current one. Pure ``Host`` injection (a scripted boot id, clock and command
answers) remains the Rust unit suites' coverage; this drill exercises the
binary, its exit classes and its report replay against real processes.

Environment survival: a profile's ``env`` entries are tab-creation entries,
so an env-carrying revive takes a fresh tab instead of reusing the
server-restored shell; the registry ``launch_env`` is typed into the pane
on every start and revive. The drill therefore pins profile env at first
start and both profile env and ``launch_env`` (``BASH_ENV`` and the
``PATH`` prefix) after a revive into a fresh pane.

Isolation: the scratch server is reached only as ``herdr --session NAME``
(through a wrapper given as ``--herdr-bin``) with ``HERDR_SOCKET_PATH`` set
to that session's own socket in every subprocess environment. The live
server, live registries, units and bridges are never addressed. Simulated
reboot kills stub harnesses by literal pid read from their records, each
re-checked with ``ps`` immediately before the signal, then stops and
restarts only the scratch session. Assertions read state and reports only,
never probe timings. When a prerequisite (terminal server, C compiler, Git,
wrkslots launcher) is absent the drill skips with that reason; it never
passes silently. Teardown stops and deletes the scratch session and
asserts it is gone.
"""

from __future__ import annotations

import hashlib
import io
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager
from pathlib import Path
from types import FrameType, TracebackType
from typing import cast

import pytest

from tests.rust_binary import rust_agentctl
from wrkslots import slotimage


# End-to-end cases against a real server: inside a CPU-contained gate a
# single case legitimately runs far past the 600 s shard default (#1403).
pytestmark = pytest.mark.timeout(1800)


REPO_ROOT = Path(__file__).resolve().parents[2]
WRKSLOTS_BIN = REPO_ROOT / "common/bin/wrkslots"
PREVIOUS_BOOT = "00000000-1111-2222-3333-444444444444"
CERT_FETCH = "drill-fetch-user-certificate"
PROFILE_VALUE = "profile-env-1133"
FAKE_NAME = "drill-fake-muse"

# Completion is an event, never a duration: a command finishing, the
# scratch server answering, a session appearing or vanishing, a harness
# pid going away, a pane set settling. Every timeout below is a hang
# guard sized for a CPU-contained gate host, where fork/exec, the real
# terminal server, RSA key generation, and the slot manager's host scans
# can each take tens of seconds while behaving correctly; the tight
# 15-120 s bounds this file used to carry expired on such a host and
# surfaced as subprocess.TimeoutExpired with no record of which call
# was slow (python.agentctl.shard-0, wrkbox gate 2). Probes inside an
# event poll use PROBE_TIMEOUT_S and treat an expired probe as "not
# yet", never as the verdict; one-shot commands keep their exit as the
# event and gain a guard that names the command when it expires.
PROBE_TIMEOUT_S = 30.0
COMMAND_GUARD_S = 600.0
BUILD_GUARD_S = 600.0
AGENTCTL_GUARD_S = 900.0
EVENT_GUARD_S = 600.0


def _wait_until(predicate: Callable[[], bool], guard_s: float, what: str) -> None:
    """Wait for `predicate` (the event); `guard_s` only reports a hang."""
    deadline = time.monotonic() + guard_s
    while True:
        if predicate():
            return
        if time.monotonic() >= deadline:
            raise AssertionError(f"timed out waiting for {what}")
        time.sleep(0.2)

FAKE_SOURCE = r"""
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
extern char **environ;
int main(int argc, char **argv) {
    const char *dir = getenv("FAKE_HARNESS_LOG_DIR");
    const char *session = argc > 0 ? argv[argc - 1] : "unknown";
    if (dir) {
        char path[4096];
        snprintf(path, sizeof(path), "%s/%s.log", dir, session);
        FILE *f = fopen(path, "a");
        if (f) {
            for (char **e = environ; *e; e++) fprintf(f, "%s\n", *e);
            fprintf(f, "ARGV:");
            for (int i = 0; i < argc; i++) fprintf(f, " [%s]", argv[i]);
            fprintf(f, "\n---\n");
            fclose(f);
        }
    }
    printf("Muse Code 1.4.16\n");
    printf("drill fake harness ready\n");
    printf("\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\n");
    printf("\xe2\x9d\xaf\n");
    printf("\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\xe2\x94\x80\n");
    printf("  fakemodel \xc2\xb7 xhigh \xc2\xb7 /tmp \xc2\xb7 YOLO\n");
    fflush(stdout);
    for (;;) pause();
    return 0;
}
"""


def _host_boot_id() -> str:
    return Path("/proc/sys/kernel/random/boot_id").read_text(encoding="utf-8").strip()


def _require_prerequisites() -> tuple[Path, Path]:
    """The terminal-server and compiler paths, or a skip naming what is absent."""
    herdr = shutil.which("herdr")
    if herdr is None:
        pytest.skip("restore drill needs the herdr binary on PATH")
    compiler = shutil.which("cc")
    if compiler is None:
        pytest.skip("restore drill needs a C compiler (cc) for its fake harness")
    if shutil.which("git") is None:
        pytest.skip("restore drill needs git for its scratch slot project")
    if shutil.which("openssl") is None:
        pytest.skip("restore drill needs openssl for a parseable scratch certificate")
    if not WRKSLOTS_BIN.is_file():
        pytest.skip(f"restore drill needs the wrkslots launcher at {WRKSLOTS_BIN}")
    try:
        boot = _host_boot_id()
    except OSError:
        pytest.skip("restore drill needs a readable /proc boot id")
    if boot == PREVIOUS_BOOT:
        pytest.skip("restore drill previous-boot plant collides with the host boot id")
    return Path(herdr), Path(compiler)


def _certificate_pem(directory: Path) -> bytes:
    """A real self-signed PEM certificate: restore parses notAfter (#1137)."""
    key = directory / "cert-key.pem"
    cert = directory / "cert-generated.pem"
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", str(key), "-out", str(cert), "-days", "3650",
            "-subj", "/CN=restore-drill",
        ],
        check=True, capture_output=True, timeout=BUILD_GUARD_S,
    )
    return cert.read_bytes()


def _build_fake_harness(directory: Path, compiler: Path) -> Path:
    source = directory / "drill-fake.c"
    binary = directory / FAKE_NAME
    source.write_text(FAKE_SOURCE, encoding="utf-8")
    subprocess.run(
        [str(compiler), "-O2", "-o", str(binary), str(source)],
        check=True, capture_output=True, text=True, timeout=BUILD_GUARD_S,
    )
    binary.chmod(0o755)
    assert binary.read_bytes()[:4] == b"\x7fELF"
    return binary


def _ps_comm(pid: int) -> str:
    result = subprocess.run(
        ["ps", "-o", "comm=", "-p", str(pid)],
        capture_output=True, text=True, timeout=COMMAND_GUARD_S,
    )
    return result.stdout.strip()


# -- FUSE mount teardown (#2965 restore-drill-fuse-teardown) -----------------
#
# A FUSE mount outlives the process that created it, so every path out of a
# drill test must unmount what it mounted: orderly exit, an assertion
# between mount and teardown, a test timeout (which raises in-test, so the
# context manager's ``__exit__`` still runs), and SIGTERM to the test
# process itself (which runs no Python teardown at all without a handler).
# ``Drill`` tracks its image slots and sweeps its root on every one of
# those paths; the session fixture below is the regression check that
# turns any leak the per-test sweep missed into a red session naming the
# mount point, instead of a host cleanup task.

#: Every test root this session mounted under (drill roots, and the roots
#: the sweep's own tests mount scratch images under).
_SESSION_DRILL_ROOTS: list[Path] = []


def _register_drill_root(root: Path) -> None:
    resolved = Path(os.path.realpath(root))
    if resolved not in _SESSION_DRILL_ROOTS:
        _SESSION_DRILL_ROOTS.append(resolved)


def _root_spellings(roots: Sequence[Path]) -> tuple[Path, ...]:
    spellings: set[Path] = set()
    for root in roots:
        spellings.add(Path(os.path.abspath(root)))
        spellings.add(Path(os.path.realpath(root)))
    return tuple(sorted(spellings))


def _fuse_mounts_under(roots: Sequence[Path]) -> list[slotimage.MountEntry]:
    """FUSE mounts in the host table under ``roots``, deepest first.

    Reads slotimage's verification table (the host's, not a box's own
    possibly stale copy) with its cache forgotten first, so a mount an
    unmount just released is never read back as still present, and a
    mount made since the cache was read is never missed.
    """

    spellings = _root_spellings(roots)
    slotimage._forget_host_table()
    entries = [
        entry
        for entry in slotimage.verification_table()
        if entry.fstype.startswith("fuse")
        and any(
            entry.mount_point == root or root in entry.mount_point.parents
            for root in spellings
        )
    ]
    return sorted(entries, key=lambda entry: len(entry.mount_point.parts), reverse=True)


def _sweep_fuse_mounts(roots: Sequence[Path]) -> list[str]:
    """Unmount every FUSE mount under ``roots``; return what still remains.

    Each leftover is released through ``slotimage.unmount`` (which falls
    back to a lazy detach when a reader holds the mount) and, if that
    refuses or the mount survives it, through ``fusermount -uz`` directly.
    Only mounts under the caller's own roots are touched. The returned
    lines name each mount point still present afterwards, so a caller can
    fail with the leak named.

    No per-mount or per-scan failure escapes (#2965
    restore-drill-fuse-teardown): a ``fusermount -uz`` that times out, an
    unmount that raises, and a mount scan that raises (a supervised
    mountinfo read can fail as ``SupervisedFailure``, which is neither
    ``ImageError`` nor ``OSError``) are each caught where they occur, the
    remaining mounts are still processed, and the sweep returns the
    mounts it last saw rather than stopping unnamed. A scan that fails
    before any mount was seen returns the scan failure itself, so the
    caller still fails with the roots named instead of passing blind.
    """

    remaining: dict[Path, slotimage.MountEntry] = {}
    scan_problem: str | None = None

    def scan() -> list[slotimage.MountEntry] | None:
        nonlocal scan_problem
        try:
            return _fuse_mounts_under(roots)
        except Exception as exc:
            scan_problem = (
                f"scanning FUSE mounts under {', '.join(map(str, roots))}: {exc}"
            )
            return None

    def still_present(entry: slotimage.MountEntry) -> bool:
        entries = scan()
        if entries is None:
            return True
        return entry.mount_point in {found.mount_point for found in entries}

    for _pass in range(3):
        entries = scan()
        if entries is None:
            break
        if not entries:
            return []
        remaining = {entry.mount_point: entry for entry in entries}
        for entry in entries:
            try:
                source = Path(entry.source)
                if os.path.isabs(entry.source) and source.exists():
                    try:
                        slotimage.unmount(source, entry.mount_point)
                    except Exception:
                        pass
                slotimage._forget_host_table()
                if not still_present(entry):
                    remaining.pop(entry.mount_point, None)
                    continue
                try:
                    subprocess.run(
                        [
                            shutil.which("fusermount") or "fusermount",
                            "-uz",
                            str(entry.mount_point),
                        ],
                        capture_output=True,
                        check=False,
                        timeout=120,
                    )
                except Exception:
                    continue
                if not still_present(entry):
                    remaining.pop(entry.mount_point, None)
            except Exception:
                continue
        if not remaining:
            return []
    entries = scan()
    if entries is not None:
        return [
            f"{entry.mount_point} ({entry.fstype} from {entry.source})"
            for entry in entries
        ]
    lines = [
        f"{entry.mount_point} ({entry.fstype} from {entry.source})"
        for entry in remaining.values()
    ]
    if not lines and scan_problem is not None:
        lines = [f"{scan_problem}; FUSE mounts there could not be verified"]
    return lines


@pytest.fixture(scope="session", autouse=True)
def _drill_session_mount_sweep(
    tmp_path_factory: pytest.TempPathFactory,
) -> Iterator[None]:
    """Session-end regression check: no drill FUSE mount survives the suite.

    Scans the host mount table for FUSE mounts under every root this
    session used (the tracked drill roots and the session's tmp base),
    unmounts leftovers under those roots, and fails the session naming any
    mount point that remains.
    """

    yield
    roots: list[Path] = [*_SESSION_DRILL_ROOTS, tmp_path_factory.getbasetemp()]
    remaining = _sweep_fuse_mounts(roots)
    assert not remaining, (
        "restore-drill session left FUSE mounts behind (#2965 "
        "restore-drill-fuse-teardown):\n  " + "\n  ".join(remaining)
    )


class Drill:
    """One scratch world: registry, slot project, terminal server, fake harness."""

    def __init__(self, root: Path, *, slot_representation: str) -> None:
        # Teardown state first (#2965 restore-drill-fuse-teardown): the
        # root is registered for the session sweep and the SIGTERM handler
        # is installed before anything can mount, and a failure anywhere
        # below still unmounts whatever was mounted on the way in.
        self.root = root
        self.slot_representation = slot_representation
        self.project = root / "project"
        self.registry = self.project / ".agentctl"
        self.reports = root / "reports"
        self.certificate = root / "cert.pem"
        self.log_dir = root / "fake-logs"
        self.tools_dir = root / "drill-tools"
        self.env_file = root / "launch-env.sh"
        self.home: Path | None = None
        self.wrapper = root / "herdr-scratch"
        self.cert_pem = b""
        # Short (#2383): the session name is part of the session socket path, which must fit
        # sockaddr_un's 108 bytes even under a run's private temp root.
        self.session = f"d{uuid.uuid4().hex[:8]}"
        self.socket: Path | None = None
        self.server: subprocess.Popen[bytes] | None = None
        self._server_log: io.BufferedWriter | None = None
        self.image_slots: list[str] = []
        self._closed = False
        self._session_created = False
        self._handling_signal = False
        self._sigterm_installed = False
        self._previous_sigterm: Callable[[int, FrameType | None], None] | signal.Handlers | None = None
        _register_drill_root(root)
        self._install_sigterm_handler()
        try:
            self.herdr, compiler = _require_prerequisites()
            self.agentctl = rust_agentctl()
            self.fake = _build_fake_harness(root, compiler)
            self._prepare(slot_representation)
        except BaseException:
            try:
                self._unmount_tracked()
            except Exception:
                pass
            self._restore_sigterm_handler()
            raise

    # -- scratch state ----------------------------------------------------

    def _prepare(self, slot_representation: str) -> None:
        self.registry.mkdir(parents=True)
        self.reports.mkdir()
        self.log_dir.mkdir()
        self.tools_dir.mkdir()
        (self.root / "xdg-data").mkdir()
        (self.root / "xdg-state").mkdir()
        # A short scratch HOME: under the deep pytest root the Herdr
        # session socket path ($HOME/.config/herdr/sessions/<session>/herdr.sock)
        # would exceed the sockaddr_un limit; the prefix is short too, because TMPDIR
        # itself is a run's private root (#2383), longer than /tmp.
        self.home = Path(tempfile.mkdtemp(prefix="h"))
        self.env_file.write_text("# drill launch env\n", encoding="utf-8")
        subprocess.run(
            ["git", "init", "-q", str(self.project)],
            check=True, capture_output=True, text=True, timeout=COMMAND_GUARD_S,
        )
        (self.project / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
        self._prepare_slot_project(slot_representation)
        wrapper = self.root / "herdr-scratch"
        wrapper.write_text(
            f'#!/bin/sh\ncase "$1" in --version|-V) exec {self.herdr} "$@";; esac\n'
            f'exec {self.herdr} --session {self.session} "$@"\n',
            encoding="utf-8",
        )
        wrapper.chmod(0o755)
        self.wrapper = wrapper
        profiles: dict[str, object] = {
            "schema": "agentctl-profiles/v1",
            "workspace": "drill-ws",
            "wrkslots": str(WRKSLOTS_BIN),
            "launch_env": {
                "env_file": str(self.env_file),
                "path_prepend": [str(self.tools_dir)],
            },
            "profiles": {
                "fakework": {
                    "harness": "muse", "mode": "interactive",
                    "reasoning_effort": "high", "argv": ["--approval-mode=never"],
                    "env": {"FAKE_HARNESS_LOG_DIR": str(self.log_dir)},
                },
                "profwork": {
                    "harness": "muse", "mode": "interactive",
                    "reasoning_effort": "xhigh", "argv": ["--approval-mode=never"],
                    "env": {
                        "FAKE_HARNESS_LOG_DIR": str(self.log_dir),
                        "DRILL_PROFILE_VALUE": PROFILE_VALUE,
                    },
                },
            },
        }
        (self.registry / "profiles.json").write_text(
            json.dumps(profiles), encoding="utf-8",
        )
        (self.registry / "profiles.json").chmod(0o600)
        self.registry.chmod(0o700)
        restore: dict[str, object] = {
            "schema": "agentctl-restore/v1",
            "coordinator": "coord",
            "startup_delay_seconds": 0,
            # The product default: the drill restarts its scratch
            # server before restore runs, so this wait only absorbs a
            # loaded host's scheduling delay in answering.
            "herdr_wait_seconds": 300,
            "report_dir": str(self.reports),
            "certificate_file": str(self.certificate),
            "certificate_fetch": CERT_FETCH,
            "resume_brief": (
                "[drill] {{agent}} restored after boot {{boot_id}}; "
                "coordinator {{coordinator}}; report {{report}}"
            ),
        }
        (self.registry / "restore.json").write_text(
            json.dumps(restore), encoding="utf-8",
        )
        (self.registry / "restore.json").chmod(0o600)
        self.cert_pem = _certificate_pem(self.root)
        self.certificate.write_bytes(self.cert_pem)

    def _prepare_slot_project(self, slot_representation: str) -> None:
        remote = self.root / "remote.git"
        repository = self.project / "repo"
        subprocess.run(
            ["git", "init", "--bare", "--initial-branch=main", str(remote)],
            check=True, capture_output=True, text=True, timeout=COMMAND_GUARD_S,
        )
        subprocess.run(
            ["git", "clone", str(remote), str(repository)],
            check=True, capture_output=True, text=True, timeout=COMMAND_GUARD_S,
        )

        def git(*args: str) -> None:
            subprocess.run(
                ["git", "-C", str(repository), *args],
                check=True, capture_output=True, text=True, timeout=COMMAND_GUARD_S,
            )

        git("config", "user.name", "Drill Test")
        git("config", "user.email", "drill@example.invalid")
        git("config", "gc.autoDetach", "false")
        (repository / "seed.txt").write_text("seed\n", encoding="utf-8")
        git("add", "seed.txt")
        git("commit", "-m", "seed")
        git("push", "-u", "origin", "main")
        # Removal is never exercised; ownership proofs use process identity.
        # The liveness command still answers from an explicit fixture file.
        liveness = self.project / "liveness.py"
        liveness.write_text(
            "#!/usr/bin/env python3\n"
            "import os, pathlib\n"
            "root = pathlib.Path(os.environ['WRKSLOTS_PROJECT_ROOT'])\n"
            "state = (root / 'liveness-result').read_text().strip()\n"
            "raise SystemExit({'dead': 0, 'alive': 1}.get(state, 2))\n",
            encoding="utf-8",
        )
        liveness.chmod(0o755)
        (self.project / "liveness-result").write_text("alive\n", encoding="utf-8")
        created = self.wrkslots(
            "init", str(self.project), "--worktrees-dir", "worktrees",
            "--liveness-command", "liveness.py",
            "--sandbox-isolation", "cgroup",
            "--slot-representation", slot_representation,
        )
        assert created.returncode == 0, created.stderr

    # -- subprocess plumbing ------------------------------------------------

    def env(self) -> dict[str, str]:
        """An environment that can only reach the scratch session and state."""
        env = dict(os.environ)
        for name in (
            "HERDR_SOCKET_PATH", "HERDR_PANE_ID", "HERDR_TAB_ID",
            "HERDR_WORKSPACE_ID", "HERDR_BIN_PATH", "HERDR_ENV",
            "WRKSLOTS_MACHINE", "AGENTCTL_COORDINATOR_INDEX_DIR",
        ):
            env.pop(name, None)
        if self.socket is not None:
            env["HERDR_SOCKET_PATH"] = str(self.socket)
        env["AGENTCTL_MUSE_BIN"] = str(self.fake)
        env["AGENTCTL_WRKSLOTS_BIN"] = str(WRKSLOTS_BIN)
        assert self.home is not None
        env["HOME"] = str(self.home)
        env["XDG_DATA_HOME"] = str(self.root / "xdg-data")
        env["XDG_STATE_HOME"] = str(self.root / "xdg-state")
        env["FAKE_HARNESS_LOG_DIR"] = str(self.log_dir)
        return env

    def run(
        self, argv: list[str], *, timeout: float = COMMAND_GUARD_S,
    ) -> subprocess.CompletedProcess[str]:
        # The command's exit is the event; the guard only reports a
        # hang, and names the command and its partial output so a
        # genuinely hung call is distinguishable from a slow one.
        started = time.monotonic()
        try:
            return subprocess.run(
                argv, capture_output=True, text=True, env=self.env(), timeout=timeout,
            )
        except subprocess.TimeoutExpired as expired:
            def tail(value: str | bytes | None) -> str:
                if value is None:
                    return ""
                if isinstance(value, bytes):
                    value = value.decode("utf-8", "replace")
                return value[-2000:]

            raise AssertionError(
                f"command did not exit within its {timeout:.0f}s hang guard "
                f"({time.monotonic() - started:.0f}s elapsed): {argv}\n"
                f"stdout tail: {tail(expired.stdout)}\n"
                f"stderr tail: {tail(expired.stderr)}"
            ) from expired

    def herdr_run(
        self, *args: str, timeout: float = COMMAND_GUARD_S,
    ) -> subprocess.CompletedProcess[str]:
        return self.run(
            [str(self.herdr), "--session", self.session, *args], timeout=timeout,
        )

    def herdr_probe(
        self, *args: str,
    ) -> subprocess.CompletedProcess[str] | None:
        """One bounded probe of the scratch server; None means not yet.

        Event polls use this so a slow answer under load reads as
        "not ready" instead of expiring the whole test.
        """
        try:
            return subprocess.run(
                [str(self.herdr), "--session", self.session, *args],
                capture_output=True, text=True, env=self.env(),
                timeout=PROBE_TIMEOUT_S,
            )
        except subprocess.TimeoutExpired:
            return None

    def agentctl_run(
        self, *args: str, timeout: float = AGENTCTL_GUARD_S,
    ) -> subprocess.CompletedProcess[str]:
        return self.run(
            [
                str(self.agentctl), "--registry", str(self.registry),
                "--herdr-bin", str(self.wrapper), *args,
            ],
            timeout=timeout,
        )

    def wrkslots(
        self, *args: str, timeout: float = 900,
    ) -> subprocess.CompletedProcess[str]:
        # Slot/image work scans the live host; under validation load the
        # 240 s default expires before the refusal under test is reached.
        return self.run([str(WRKSLOTS_BIN), *args], timeout=timeout)

    def wrkslots_project(
        self, *args: str, timeout: float = 900,
    ) -> subprocess.CompletedProcess[str]:
        return self.wrkslots(
            "--project-root", str(self.project), *args, timeout=timeout,
        )

    # -- scratch terminal server --------------------------------------------

    def _session_socket_probe(self) -> tuple[bool, Path | None]:
        """One session-list probe: (the list answered, the socket if listed).

        An expired or unparseable probe answers False, so "absent" is
        only ever read from a list that actually answered.
        """
        try:
            listed = subprocess.run(
                [str(self.herdr), "session", "list", "--json"],
                capture_output=True, text=True, env=self.env(),
                timeout=PROBE_TIMEOUT_S,
            )
            document = cast(dict[str, object], json.loads(listed.stdout))
            sessions = cast(list[dict[str, object]], document["sessions"])
        except (subprocess.TimeoutExpired, json.JSONDecodeError, KeyError, TypeError):
            return False, None
        for entry in sessions:
            if entry.get("name") == self.session:
                return True, Path(cast(str, entry["socket_path"]))
        return True, None

    def _wait_session_socket(self, *, present: bool) -> Path | None:
        socket: Path | None = None

        def reached() -> bool:
            nonlocal socket
            answered, socket = self._session_socket_probe()
            return answered and (socket is not None) == present

        _wait_until(
            reached, EVENT_GUARD_S,
            f"scratch session to be {'listed' if present else 'gone'}",
        )
        return socket

    def start_server(self) -> None:
        self._session_created = True
        log = (self.root / "herdr-server.log").open("ab")
        self._server_log = log
        self.server = subprocess.Popen(
            [str(self.herdr), "--session", self.session, "server"],
            env=self.env(), stdout=log, stderr=log, stdin=subprocess.DEVNULL,
        )

        def answering() -> bool:
            assert self.server is not None
            if self.server.poll() is not None:
                raise AssertionError(
                    "scratch terminal server exited before answering: "
                    + (self.root / "herdr-server.log").read_text(encoding="utf-8")[-1000:]
                )
            answer = self.herdr_probe("pane", "list")
            return (
                answer is not None
                and '"result"' in answer.stdout
                and '"error"' not in answer.stdout
            )

        try:
            _wait_until(answering, EVENT_GUARD_S, "scratch terminal server to answer")
        except AssertionError as error:
            raise AssertionError(
                f"{error}: "
                + (self.root / "herdr-server.log").read_text(encoding="utf-8")[-1000:]
            ) from error
        socket = self._wait_session_socket(present=True)
        assert socket is not None, "scratch session missing from session list"
        assert self.session in str(socket), socket
        live_default = Path.home() / ".config/herdr/herdr.sock"
        assert socket != live_default, socket
        self.socket = socket

    def stop_server(self) -> None:
        assert self.server is not None
        server = self.server
        # The stop request may itself block until the server is down;
        # the server process exiting is the event, so an expired
        # probe here means only that the exit has not been seen yet.
        self.herdr_probe("server", "stop")

        def exited() -> bool:
            return server.poll() is not None

        try:
            _wait_until(exited, EVENT_GUARD_S, "scratch terminal server to exit")
        except AssertionError:
            assert _ps_comm(server.pid) != "", "scratch server pid vanished"
            server.terminate()
            try:
                _wait_until(
                    exited, EVENT_GUARD_S,
                    "scratch terminal server to exit after terminate",
                )
            except AssertionError:
                server.kill()
                _wait_until(
                    exited, EVENT_GUARD_S,
                    "scratch terminal server to exit after kill",
                )
        self.server = None
        if self._server_log is not None:
            self._server_log.close()
            self._server_log = None

    def panes(self) -> list[dict[str, object]]:
        answer = self.herdr_run("pane", "list")
        document = cast(dict[str, object], json.loads(answer.stdout))
        result = cast(dict[str, object], document["result"])
        return cast(list[dict[str, object]], result["panes"])

    # -- lanes ----------------------------------------------------------------

    def create_slot(self, slot: str, agent: str) -> None:
        created = self.wrkslots_project(
            "create", slot, "--slot-type", "agent", "--coordinator-authorized",
            "--agent", agent, "--task", "drill-task",
            "--purpose", "restore drill slot",
            "--coordinator-pid", str(os.getpid()),
            "--repo", "product=repo", "--branch", f"product=drill/{slot}",
        )
        assert created.returncode == 0, created.stderr
        # Track every image slot this drill mounted (#2965): an image
        # representation mounts on create, and the status line confirms it
        # for any other route to a mounted image. Teardown unmounts the
        # tracked slots and then sweeps the root, so a slot missed here is
        # still caught by the sweep.
        status = self.wrkslots_project("image", "status")
        if slot not in self.image_slots and (
            self.slot_representation == "image" or f"/{slot} at " in status.stdout
        ):
            self.image_slots.append(slot)

    def start_lane(
        self, name: str, profile: str, session: str, *,
        slot: str | None = None, cwd: Path | None = None,
    ) -> dict[str, object]:
        argv = [
            "start", name, "--profile", profile,
            "--cwd", str(cwd or self.project), "--resume", session,
            # The product's startup-readiness deadline at its maximum:
            # the fake harness printing its composer is the event, and
            # a loaded host must not turn its scheduling delay into a
            # readiness refusal.
            "--startup-timeout", "300",
        ]
        if slot is not None:
            argv += [
                "--slot", slot, "--slot-isolation", "cgroup",
                "--slot-project", str(self.project),
            ]
        started = self.agentctl_run(*argv, timeout=AGENTCTL_GUARD_S)
        assert started.returncode == 0, started.stderr
        return cast(dict[str, object], json.loads(started.stdout))

    def designate_coordinator(self) -> None:
        designated = self.agentctl_run("coordinator", "set", "coord")
        assert designated.returncode == 0, designated.stderr

    def record(self, name: str) -> dict[str, object]:
        path = self.registry / "agents" / name / "agent.json"
        return cast(dict[str, object], json.loads(path.read_text(encoding="utf-8")))

    def harness_pid(self, name: str) -> int:
        record = self.record(name)
        identity = cast(
            dict[str, object],
            record.get("custom_process_identity") or record["harness_identity"],
        )
        return cast(int, identity["pid"])

    def launches(self, session: str) -> list[str]:
        """One recorded environment block per fake-harness launch of `session`."""
        path = self.log_dir / f"{session}.log"
        if not path.is_file():
            return []
        blocks = path.read_text(encoding="utf-8").split("---\n")
        return [block for block in blocks if "ARGV:" in block]

    def queued(self, name: str) -> list[str]:
        # Pending prompts live in two lanes the real drain merges: the
        # classic inbox/ and inbox.v2/ (supersede-keyed and expiring items,
        # #1372). Read both, as agentctl's pending/drain paths do.
        queue = self.registry / "agents" / name / "queue"
        names: list[str] = []
        for lane in ("inbox", "inbox.v2"):
            inbox = queue / lane
            if inbox.is_dir():
                names.extend(path.name for path in inbox.glob("*.json"))
        return sorted(names)

    def queued_path(self, name: str, filename: str) -> Path:
        queue = self.registry / "agents" / name / "queue"
        for lane in ("inbox", "inbox.v2"):
            path = queue / lane / filename
            if path.is_file():
                return path
        return queue / "inbox" / filename

    def slot_owner_pid(self, slot: str) -> int | None:
        status = self.wrkslots_project(
            # The lock wait is sized for a holder slowed by gate load;
            # the status answer, not the wait, is the verdict.
            "--wait-lock", "300", "status", "--slot", slot, "--format", "json",
        )
        assert status.returncode == 0, status.stderr
        document = cast(dict[str, object], json.loads(status.stdout))
        active = cast(list[dict[str, object]], document["active"])
        row = next(entry for entry in active if entry.get("slot") == slot)
        owner = row.get("owner")
        if not isinstance(owner, dict):
            return None
        pid = cast(dict[str, object], owner).get("pid")
        return pid if isinstance(pid, int) else None

    # -- simulated reboot -----------------------------------------------------

    def kill_harness(self, name: str) -> None:
        """Kill one stub harness by its literal recorded pid, re-checked first."""
        pid = self.harness_pid(name)
        assert _ps_comm(pid) == FAKE_NAME, (name, pid, _ps_comm(pid))
        os.kill(pid, 9)

    def plant_previous_boot(self, name: str) -> None:
        """Leave `name`'s record as a real reboot leaves it: previous boot id."""
        path = self.registry / "agents" / name / "agent.json"
        document = cast(dict[str, object], json.loads(path.read_text(encoding="utf-8")))
        for key in ("custom_process_identity", "harness_identity"):
            identity = document.get(key)
            if isinstance(identity, dict):
                cast(dict[str, object], identity)["boot_id"] = PREVIOUS_BOOT
        path.write_text(json.dumps(document), encoding="utf-8")
        path.chmod(0o600)

    def reboot(
        self, names: list[str], *, while_down: Callable[[], None] | None = None,
    ) -> dict[str, str]:
        """Kill stubs, restart only the scratch server; return restored panes.

        The returned map is pane id to cwd for every shell the restarted
        server auto-restored, read before any restore runs: the reuse proof
        compares revived pane ids against it. `while_down` runs with the
        scratch server stopped (no pane shell alive), for plants a live
        shell would block, such as unmounting a slot image.
        """
        killed = {name: self.harness_pid(name) for name in names}
        for name in names:
            self.kill_harness(name)
        # Wait until each stub is verifiably gone: under load a pid still
        # exiting during the revive proof reads as an unparseable process
        # stat and refuses a lane standalone runs revive. The pid being
        # gone is the event; the guard only reports a hang.
        for name, pid in killed.items():

            def gone(pid: int = pid) -> bool:
                return _ps_comm(pid) == ""

            _wait_until(
                gone,
                EVENT_GUARD_S,
                f"killed harness {name} (pid {pid}) to be gone",
            )
        self.stop_server()
        for name in names:
            self.plant_previous_boot(name)
        if while_down is not None:
            while_down()
        self.start_server()
        # Let auto-restored presentations settle before restore proofs read
        # them: under validation load a pane still settling reads as an
        # owned presentation changed during the proof and refuses a lane
        # that standalone runs revive. Settled is the event: a non-empty
        # pane set, unchanged across two polls, with no pane reporting an
        # agent. A probe that expires under load is an unsettled poll,
        # not a failure; a transient agent report likewise only delays
        # settling, and the returned set still asserts it at full
        # strength.
        restored: dict[str, str] = {}
        settled = False

        def poll_settled() -> bool:
            nonlocal restored, settled
            try:
                panes = self.panes()
            except (AssertionError, json.JSONDecodeError, KeyError, TypeError):
                restored = {}
                return False
            current: dict[str, str] = {}
            for pane in panes:
                if pane.get("agent") is not None:
                    restored = {}
                    return False
                current[cast(str, pane["pane_id"])] = cast(
                    str, pane.get("cwd", ""),
                )
            settled = bool(current) and current == restored
            restored = current
            if not settled:
                # Keep the sampling interval at a second: stability is
                # judged across polls a second apart, as before.
                time.sleep(0.8)
            return settled

        _wait_until(poll_settled, EVENT_GUARD_S, "auto-restored panes to settle")
        assert restored and settled
        for pane in self.panes():
            assert pane.get("agent") is None, pane
        return restored

    def restore_teams(
        self, *, cert_wait_seconds: int,
    ) -> tuple[int, dict[str, object], str]:
        completed = self.run(
            [
                str(self.agentctl), "--herdr-bin", str(self.wrapper),
                "restore-teams", "--registry", str(self.registry),
                "--cert-wait-seconds", str(cert_wait_seconds),
                # Startup readiness at the product maximum (300 s), for
                # the same reason as start_lane: a revived harness
                # printing its composer is the event, not a duration
                # the host's load may consume.
                "--startup-timeout", "300",
            ],
            timeout=1800,
        )
        document = cast(dict[str, object], json.loads(completed.stdout))
        return completed.returncode, document, completed.stderr

    def report_file(self) -> dict[str, object]:
        path = self.reports / f"{_host_boot_id()}.json"
        return cast(dict[str, object], json.loads(path.read_text(encoding="utf-8")))

    # -- teardown ---------------------------------------------------------------

    def _lane_names(self) -> list[str]:
        agents = self.registry / "agents"
        if not agents.is_dir():
            return []
        return [
            entry.name for entry in agents.iterdir()
            if (entry / "agent.json").is_file()
        ]

    def _kill_harnesses(self) -> None:
        for name in self._lane_names():
            try:
                pid = self.harness_pid(name)
            except (OSError, KeyError, ValueError):
                continue
            if _ps_comm(pid) == FAKE_NAME:
                os.kill(pid, 9)

    def _unmount_tracked(self) -> list[str]:
        """Unmount every image slot this drill mounted; return what remains.

        Unconditional (#2965 restore-drill-fuse-teardown): each tracked slot
        is unmounted through the slot manager (idempotent for a slot a
        reboot step already unmounted), then the drill root is swept for
        any FUSE mount that survived -- a refused slot-manager unmount, a
        slot mounted outside ``create_slot``, a state image -- with the
        lazy-detach fallback when a reader holds the mount. A failure in
        one slot never skips the rest; the returned lines name each mount
        point still present afterwards.
        """

        problems: list[str] = []
        for slot in list(self.image_slots):
            try:
                self.wrkslots_project("image", "unmount", slot, timeout=300)
            except Exception as exc:
                problems.append(f"unmounting image slot {slot}: {exc}")
        try:
            problems.extend(
                f"FUSE mount remains: {line}" for line in _sweep_fuse_mounts([self.root])
            )
        except Exception as exc:
            # The sweep catches its own per-mount failures; this backstop
            # keeps anything unforeseen (a supervised scan failure is
            # neither ImageError nor OSError) from escaping teardown and
            # skipping the steps after the sweep.
            problems.append(f"sweeping FUSE mounts under {self.root}: {exc}")
        return problems

    def _install_sigterm_handler(self) -> None:
        """Unmount on SIGTERM, then terminate as signalled (#2965).

        Installed for the drill's lifetime only and restored by teardown.
        SIGTERM runs no Python teardown by default, so without this the
        drill's FUSE mounts outlive the test process.
        """

        if threading.current_thread() is not threading.main_thread():
            return
        try:
            self._previous_sigterm = cast(
                "Callable[[int, FrameType | None], None] | signal.Handlers | None",
                signal.getsignal(signal.SIGTERM),
            )
            signal.signal(signal.SIGTERM, self._handle_sigterm)
            self._sigterm_installed = True
        except (OSError, ValueError):
            self._sigterm_installed = False

    def _restore_sigterm_handler(self) -> None:
        if not self._sigterm_installed:
            return
        self._sigterm_installed = False
        if threading.current_thread() is not threading.main_thread():
            return
        try:
            signal.signal(
                signal.SIGTERM,
                self._previous_sigterm
                if self._previous_sigterm is not None
                else signal.SIG_DFL,
            )
        except (OSError, ValueError):
            pass

    def _handle_sigterm(self, signum: int, frame: FrameType | None) -> None:
        if self._handling_signal:
            return
        self._handling_signal = True
        try:
            try:
                self._kill_harnesses()
            except Exception:
                pass
            try:
                self._unmount_tracked()
            except Exception:
                pass
        finally:
            previous = self._previous_sigterm
            self._restore_sigterm_handler()
            if callable(previous):
                try:
                    previous(signum, frame)
                except Exception:
                    pass
            # A callable previous handler that returns must not swallow
            # the signal: the drill promised to terminate as signalled,
            # so restore the default disposition and re-raise regardless
            # of what the previous handler chose to do.
            signal.signal(signal.SIGTERM, signal.SIG_DFL)
            os.kill(os.getpid(), signum)

    def close(self) -> None:
        """Leave no process, socket, session or mount behind; assert it.

        Finally semantics (#2965 restore-drill-fuse-teardown): every step
        is guarded so one failure cannot skip the unmount sweep, and the
        sweep runs whether the test passed, failed an assertion, or timed
        out in-test. Problems are collected and raised together, naming
        any mount point left behind.
        """

        if self._closed:
            return
        self._closed = True
        problems: list[str] = []
        names: list[str] = []
        try:
            # Listing the lanes is inside the guarded region: an iterdir
            # failure here must not skip the unmount sweep or leak the
            # SIGTERM handler (#2965 restore-drill-fuse-teardown).
            try:
                names = self._lane_names()
            except Exception as exc:
                problems.append(f"listing drill lanes: {exc}")
            try:
                self._kill_harnesses()
            except Exception as exc:
                problems.append(f"killing stub harnesses: {exc}")
            if self.server is not None:
                try:
                    self.stop_server()
                except Exception as exc:
                    problems.append(f"stopping the scratch server: {exc}")
                    if self.server is not None and self.server.poll() is None:
                        try:
                            self.server.kill()
                            self.server.wait(timeout=10)
                        except Exception:
                            pass
                    self.server = None
                    if self._server_log is not None:
                        self._server_log.close()
                        self._server_log = None
        finally:
            try:
                problems.extend(self._unmount_tracked())
            except Exception as exc:
                problems.append(f"unmounting tracked FUSE mounts: {exc}")
            finally:
                self._restore_sigterm_handler()
        if self._session_created:
            try:
                deleted = self.run(
                    [str(self.herdr), "session", "delete", self.session],
                    timeout=COMMAND_GUARD_S,
                )
                if deleted.returncode != 0:
                    problems.append(
                        f"deleting scratch session {self.session}: {deleted.stderr}"
                    )
            except Exception as exc:
                problems.append(f"deleting scratch session {self.session}: {exc}")
        try:
            self._wait_session_socket(present=False)
        except Exception as exc:
            problems.append(f"checking scratch session {self.session}: {exc}")
        for name in names:
            try:
                pid = self.harness_pid(name)
            except (OSError, KeyError, ValueError):
                continue
            try:
                _wait_until(
                    lambda: _ps_comm(pid) == "",
                    EVENT_GUARD_S,
                    f"teardown harness {name} (pid {pid}) to be gone",
                )
            except Exception:
                # _ps_comm itself can time out; like every other
                # teardown step, that is collected, never propagated
                # past the mount scan and the problems raise.
                problems.append(f"stub harness {name} (pid {pid}) still running")
        try:
            remaining = _fuse_mounts_under([self.root])
        except Exception as exc:
            problems.append(f"scanning FUSE mounts under {self.root}: {exc}")
            remaining = []
        problems.extend(
            f"FUSE mount remains: {entry.mount_point} "
            f"({entry.fstype} from {entry.source})"
            for entry in remaining
        )
        if self.home is not None:
            shutil.rmtree(self.home, ignore_errors=True)
        if problems:
            raise AssertionError(
                "drill teardown left state behind:\n  " + "\n  ".join(problems)
            )

    def __enter__(self) -> Drill:
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()


def _rows_by_name(document: dict[str, object]) -> dict[str, dict[str, object]]:
    rows = cast(list[dict[str, object]], document["rows"])
    return {cast(str, row["name"]): row for row in rows}


def _registry_report(document: dict[str, object]) -> dict[str, object]:
    registries = cast(list[dict[str, object]], document["registries"])
    report = registries[0].get("report")
    assert isinstance(report, dict), document
    return cast(dict[str, object], report)


def test_restore_drill_happy_path_fresh_pane_slot_and_rerun(tmp_path: Path) -> None:
    """Four lanes back after one command; a rerun replays and relaunches nothing.

    The slot lane uses a plain worktree slot here (owner transfer is the
    behaviour under test); the image-backed bind check has its own variant
    below. Every drill profile carries environment, so revive must not
    reuse the auto-restored shell (its tab environment died with the old
    shell); each lane relaunches in a fresh pane and both the profile
    value and the registry launch environment are present again.
    """
    sessions = {
        "coord": "drill-session-coord",
        "cheap": "drill-session-cheap",
        "prof": "drill-session-prof",
        "slotlane": "drill-session-slot",
    }
    with Drill(tmp_path, slot_representation="worktree") as drill:
        drill.start_server()
        drill.create_slot("slot01", "slotlane")
        drill.start_lane("coord", "fakework", sessions["coord"])
        drill.start_lane("cheap", "fakework", sessions["cheap"])
        drill.start_lane("prof", "profwork", sessions["prof"])
        drill.start_lane(
            "slotlane", "fakework", sessions["slotlane"], slot="slot01",
        )
        drill.designate_coordinator()
        # Profile env is tab-creation env: present in the first launch,
        # with the profile's declared reasoning effort carried on argv.
        prof_first = drill.launches(sessions["prof"])[0]
        assert f"DRILL_PROFILE_VALUE={PROFILE_VALUE}" in prof_first
        assert "reasoning-effort" in prof_first and "xhigh" in prof_first
        old_panes = {
            name: cast(str, drill.record(name)["pane_id"]) for name in sessions
        }
        old_slot_pid = drill.harness_pid("slotlane")
        assert drill.slot_owner_pid("slot01") == old_slot_pid

        restored = drill.reboot(list(sessions))
        # The restarted server auto-restored an idle shell in every pane,
        # under the same pane ids the records hold, reporting no agent:
        # exactly the state revive reuses in place.
        for name, pane in old_panes.items():
            assert pane in restored, (name, restored)
        drill.certificate.unlink()
        timer = threading.Timer(
            2.0, lambda: drill.certificate.write_bytes(drill.cert_pem),
        )
        timer.start()
        try:
            code, document, table = drill.restore_teams(cert_wait_seconds=60)
        finally:
            timer.cancel()

        assert code == 0, table
        assert document["complete"] is True
        assert document["refused"] == 0
        rows = _rows_by_name(document)
        report = _registry_report(document)
        assert report["restart_detected"] is True
        assert report["previous_boots"] == [PREVIOUS_BOOT]
        assert drill.report_file()["complete"] is True
        new_panes: dict[str, str] = {}
        for name, session in sessions.items():
            assert rows[name]["action"] == "revived", rows[name]
            assert rows[name]["replayed"] is False
            # Env-carrying launches never reuse the restored shell: a fresh
            # pane receives the tab environment the shell lost.
            new_panes[name] = cast(str, drill.record(name)["pane_id"])
            assert new_panes[name] != old_panes[name], name
            assert _ps_comm(drill.harness_pid(name)) == FAKE_NAME, name
            assert len(drill.launches(session)) == 2, name
        # Profile and launch environment both survive the revive, and the
        # declared reasoning effort is carried through it.
        prof_after = drill.launches(sessions["prof"])[1]
        assert f"DRILL_PROFILE_VALUE={PROFILE_VALUE}" in prof_after
        assert "reasoning-effort" in prof_after and "xhigh" in prof_after
        assert f"BASH_ENV={drill.env_file}" in prof_after
        assert f"PATH={drill.tools_dir}:" in prof_after
        # The slot is owned by the new harness pid, read through wrkslots.
        new_slot_pid = drill.harness_pid("slotlane")
        assert new_slot_pid != old_slot_pid
        assert drill.slot_owner_pid("slot01") == new_slot_pid
        agent_rows = {
            cast(str, row["name"]): row
            for row in cast(list[dict[str, object]], report["agents"])
        }
        slot_owner = cast(dict[str, object], agent_rows["slotlane"]["slot_owner"])
        assert slot_owner["action"] == "transferred", report
        assert slot_owner["owner_pid"] == new_slot_pid
        # One brief and one catch-up per revived lane, queued exactly once,
        # under this epoch's IDs (#3039): the boot's first eight
        # characters, plus the epoch hash when the manager is known.
        boot = _host_boot_id()
        manager = cast(dict[str, object], report["epoch"])["user_manager"]
        epoch_key = boot[:8]
        if isinstance(manager, str):
            digest = hashlib.sha256(
                boot.encode() + b"\0" + manager.encode()
            ).hexdigest()
            epoch_key = f"{epoch_key}-{digest[:12]}"
        for name in ("cheap", "prof", "slotlane"):
            assert drill.queued(name) == [
                f"restore-brief-{epoch_key}-{name}.json",
                f"restore-catchup-{epoch_key}-{name}.json",
            ], name
            brief = json.loads(
                drill.queued_path(
                    name, f"restore-brief-{epoch_key}-{name}.json",
                ).read_text(encoding="utf-8"),
            )
            assert name in cast(str, brief["text"])
            assert _host_boot_id() in cast(str, brief["text"])
        assert drill.queued("coord") == [f"restore-{epoch_key}.json"]

        # An immediate rerun is a truthful no-op at the same exit class:
        # replayed rows, no second launch, no second brief.
        code, document, table = drill.restore_teams(cert_wait_seconds=5)
        assert code == 0, table
        rows = _rows_by_name(document)
        for name, session in sessions.items():
            assert rows[name]["action"] == "revived", rows[name]
            assert rows[name]["replayed"] is True, rows[name]
            assert drill.record(name)["pane_id"] == new_panes[name], name
            assert len(drill.launches(session)) == 2, name
        for name in ("cheap", "prof", "slotlane"):
            assert drill.queued(name) == [
                f"restore-brief-{epoch_key}-{name}.json",
                f"restore-catchup-{epoch_key}-{name}.json",
            ], name
        assert "(replayed)" in table


def test_restore_drill_certificate_never_appears_gates_at_75(tmp_path: Path) -> None:
    """No certificate within the bound: exit 75, remedy named, nothing launched."""
    sessions = {"coord": "drill-session-coord", "lane": "drill-session-lane"}
    with Drill(tmp_path, slot_representation="worktree") as drill:
        drill.start_server()
        drill.start_lane("coord", "fakework", sessions["coord"])
        drill.start_lane("lane", "fakework", sessions["lane"])
        drill.designate_coordinator()
        before = {name: drill.record(name) for name in sessions}
        drill.reboot(list(sessions))
        drill.certificate.unlink()

        code, document, table = drill.restore_teams(cert_wait_seconds=1)

        assert code == 75, table
        assert document["complete"] is False
        registries = cast(list[dict[str, object]], document["registries"])
        assert registries[0]["status"] == "certificate-timeout"
        certificate = cast(dict[str, object], registries[0]["certificate"])
        assert certificate["remedy"] == CERT_FETCH
        assert "certificate-timeout" in table
        assert CERT_FETCH in table
        # Nothing that needs the certificate launched: records still hold
        # their dead pre-reboot panes and pids, and no report was written.
        for name, session in sessions.items():
            after = drill.record(name)
            assert after["pane_id"] == before[name]["pane_id"], name
            assert drill.harness_pid(name) == cast(
                int,
                cast(dict[str, object], before[name]["custom_process_identity"])["pid"],
            ), name
            assert len(drill.launches(session)) == 1, name
        assert list(drill.reports.iterdir()) == []


def test_restore_drill_one_unrestorable_lane_refused_at_74(tmp_path: Path) -> None:
    """One unrestorable lane: exit 74 naming it while the others come back.

    The stuck lane's recorded starting directory is removed while the host
    is down, so its revive must refuse before launching anything there.
    """
    sessions = {
        "coord": "drill-session-coord",
        "lane": "drill-session-lane",
        "stuck": "drill-session-stuck",
    }
    with Drill(tmp_path, slot_representation="worktree") as drill:
        drill.start_server()
        stuck_cwd = drill.project / "stuck-cwd"
        stuck_cwd.mkdir()
        drill.start_lane("coord", "fakework", sessions["coord"])
        drill.start_lane("lane", "fakework", sessions["lane"])
        drill.start_lane("stuck", "fakework", sessions["stuck"], cwd=stuck_cwd)
        drill.designate_coordinator()
        drill.reboot(list(sessions))
        # The restored shell still sits in the directory; removing it now
        # leaves the recorded starting directory unavailable to revive.
        shutil.rmtree(stuck_cwd)

        code, document, table = drill.restore_teams(cert_wait_seconds=5)

        assert code == 74, table
        assert document["refused"] == 1
        assert document["refused_lanes"] == [
            {"registry": str(drill.registry), "name": "stuck"},
        ]
        rows = _rows_by_name(document)
        assert rows["stuck"]["action"] == "refused"
        # The refusal names the planted cause; which revive check reports
        # it first depends on how the restored shell's cwd reads back.
        reason = cast(str, rows["stuck"]["reason"])
        assert "cwd" in reason or "starting directory" in reason, reason
        assert "stuck refused" in table
        for name in ("coord", "lane"):
            assert rows[name]["action"] == "revived", rows[name]
            assert _ps_comm(drill.harness_pid(name)) == FAKE_NAME, name
            assert len(drill.launches(sessions[name])) == 2, name
        assert len(drill.launches(sessions["stuck"])) == 1
        assert drill.queued("stuck") == []

        # The rerun keeps the recorded 74 class with replayed rows.
        code, document, table = drill.restore_teams(cert_wait_seconds=5)
        assert code == 74, table
        rows = _rows_by_name(document)
        assert rows["stuck"]["action"] == "refused"
        assert rows["stuck"]["replayed"] is True
        assert len(drill.launches(sessions["lane"])) == 2


def test_restore_drill_missing_slot_bind_refuses_only_that_lane(
    tmp_path: Path,
) -> None:
    """Bare path (D3): an unmounted image slot refuses its lane; others revive.

    The slot image is unmounted with the real slot manager and its mount
    point is left holding a stray file, so the remount every wrkslots
    command attempts is refused and ``image status`` reports the slot image
    not mounted. Restore must refuse that lane before revive instead of
    starting it on the bare mount point.
    """
    sessions = {
        "coord": "drill-session-coord",
        "lane": "drill-session-lane",
        "slotlane": "drill-session-slot",
    }
    with Drill(tmp_path, slot_representation="image") as drill:
        drill.start_server()
        # #1599 image-fuse-otrunc: this drill does not force a backend,
        # but auto selects fuse when ``sudo -n`` is unavailable (including
        # under the local sudo guard), so a truncate-ignoring fuse2fs can
        # refuse provision here too. Only that named refusal skips, and
        # its undo is checked before teardown's sweep could mask residue.
        try:
            drill.create_slot("slot01", "slotlane")
        except AssertionError as exc:
            if _OTRUNC_REFUSAL not in str(exc):
                raise
            _assert_otrunc_refusal_undid(tmp_path, str(exc))
            pytest.skip(
                "real missing-slot-bind restore coverage lost: the selected "
                f"fuse2fs {_OTRUNC_REFUSAL} and provision refused it "
                "(#1599 image-fuse-otrunc)"
            )
        assert "slot01" in drill.image_slots
        drill.start_lane("coord", "fakework", sessions["coord"])
        drill.start_lane("lane", "fakework", sessions["lane"])
        drill.start_lane(
            "slotlane", "fakework", sessions["slotlane"], slot="slot01",
        )
        drill.designate_coordinator()
        old_slot_pid = drill.harness_pid("slotlane")
        assert drill.slot_owner_pid("slot01") == old_slot_pid
        slot_dir = drill.project / "worktrees" / "slot01"

        def unmount_and_block() -> None:
            # No pane shell is alive while the scratch server is down, so
            # the unmount the restored shell's cwd would refuse succeeds.
            unmounted = drill.wrkslots_project("image", "unmount", "slot01")
            assert unmounted.returncode == 0, unmounted.stderr
            (slot_dir / "STRAY.txt").write_text("stray\n", encoding="utf-8")

        drill.reboot(list(sessions), while_down=unmount_and_block)

        code, document, table = drill.restore_teams(cert_wait_seconds=5)

        assert code == 74, table
        assert document["refused_lanes"] == [
            {"registry": str(drill.registry), "name": "slotlane"},
        ]
        rows = _rows_by_name(document)
        assert rows["slotlane"]["action"] == "refused"
        assert "slot bind not verified" in cast(str, rows["slotlane"]["reason"])
        report = _registry_report(document)
        agent_rows = {
            cast(str, row["name"]): row
            for row in cast(list[dict[str, object]], report["agents"])
        }
        assert cast(
            dict[str, object], agent_rows["slotlane"]["slot_bind"],
        )["action"] == "refused"
        for name in ("coord", "lane"):
            assert rows[name]["action"] == "revived", rows[name]
            assert _ps_comm(drill.harness_pid(name)) == FAKE_NAME, name
        # The refused lane never launched and its slot kept the dead owner.
        assert len(drill.launches(sessions["slotlane"])) == 1
        assert drill.slot_owner_pid("slot01") == old_slot_pid
        assert drill.queued("slotlane") == []
        # Leave the mount point mountable again for teardown.
        (slot_dir / "STRAY.txt").unlink()


# -- FUSE teardown proofs (#2965 restore-drill-fuse-teardown) -----------------


def _force_fuse_backend(monkeypatch: pytest.MonkeyPatch) -> None:
    """Pin the FUSE image backend for a FUSE teardown proof.

    The proofs below assert a FUSE mount is visible and then gone; on
    a host where the kernel backend is usable (passwordless sudo) the
    auto backend mounts ext4 instead and the premise silently
    vanishes, so the backend is forced. The proof skips where FUSE
    itself is unavailable, and -- below -- where the forced fuse2fs
    ignores O_TRUNC and provision therefore refuses it.
    """

    if not slotimage.fuse_available():
        pytest.skip("no fuse2fs or /dev/fuse on this host")
    monkeypatch.setenv("WRKSLOTS_IMAGE_BACKEND", "fuse")


# #1599 image-fuse-otrunc, as in the slot-image lifecycle tests: fuse is
# forced here even where the kernel backend is usable, and a
# truncate-ignoring fuse2fs makes provision correctly refuse the fresh
# image, so no real FUSE mount can be exercised. The two proofs that
# provision through the forced backend (the failing drill and the SIGTERM
# child) assert that named refusal undid everything, then skip naming the
# lost coverage; a failed undo or any residue still fails. The
# missing-slot-bind drill above does not force fuse, but the auto backend
# can still select it when ``sudo -n`` is unavailable, so it makes the
# same check and skip; no fake-host twin covers that real restore path.
# The same failing and SIGTERM teardown runs on every host against a
# fake mount table (test_fake_host_drill_failing_test_leaves_no_fuse_mount and
# test_fake_host_drill_sigterm_mid_run_leaves_no_fuse_mount). The
# deliberate-leak proof below mounts directly, without provisioning, so
# the O_TRUNC probe never runs and it stays real on such a host.
_OTRUNC_REFUSAL = "ignores O_TRUNC"


def _assert_otrunc_refusal_undid(root: Path, message: str) -> None:
    """The refusal itself is the product working; residue still fails."""
    assert "it was unmounted again" in message, message
    assert sorted(root.rglob("*.img")) == [], message
    assert _fuse_mounts_under([root]) == [], message


@pytest.mark.parametrize("failure", [AssertionError, TimeoutError])
def test_drill_failing_test_leaves_no_fuse_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, failure: type[BaseException],
) -> None:
    """A drill test that fails after mounting leaves no FUSE mount behind.

    ``TimeoutError`` stands in for a pytest timeout, which likewise raises
    in-test: both exit through the context manager, whose teardown must
    unmount unconditionally rather than only on the orderly path.
    """

    _force_fuse_backend(monkeypatch)
    root = tmp_path / "drill"
    root.mkdir()
    previous_handler = signal.getsignal(signal.SIGTERM)
    refusal: str | None = None
    forced = False
    try:
        with Drill(root, slot_representation="image") as drill:
            try:
                drill.create_slot("slot01", "slotlane")
            except AssertionError as exc:
                if _OTRUNC_REFUSAL not in str(exc):
                    raise
                refusal = str(exc)
                # Before teardown's sweep could mask a leftover mount.
                _assert_otrunc_refusal_undid(root, refusal)
            if refusal is None:
                assert "slot01" in drill.image_slots
                assert _fuse_mounts_under([root]), "image slot mount not visible"
                assert signal.getsignal(signal.SIGTERM) == drill._handle_sigterm
                forced = True
                raise failure("forced failure after mount")
    except Exception as exc:
        # Only the forced failure itself is expected: a bare
        # pytest.raises(AssertionError) also swallowed the create
        # assertion above, so the AssertionError case passed with no
        # mount ever made (#1599 image-fuse-otrunc).
        if not forced or type(exc) is not failure or str(exc) != "forced failure after mount":
            raise
    if refusal is not None:
        pytest.skip(
            "real failing-drill FUSE teardown coverage lost: the forced "
            f"fuse2fs {_OTRUNC_REFUSAL} and provision refused it "
            "(#1599 image-fuse-otrunc)"
        )
    assert forced
    assert _fuse_mounts_under([root]) == []
    # Teardown restored whatever handler preceded the drill, even on
    # the failure path.
    assert signal.getsignal(signal.SIGTERM) == previous_handler


def test_session_mount_sweep_catches_a_deliberate_leak(tmp_path: Path) -> None:
    """The session sweep cleans a deliberately leaked mount (#2965).

    The scratch image is mounted through slotimage directly, outside any
    drill tracking, so only the sweep can release it. The pre-sweep scan
    is the state the session check would fail on, naming the mount point.
    """

    if not slotimage.fuse_available():
        pytest.skip("no fuse2fs or /dev/fuse on this host")
    root = tmp_path / "leak"
    root.mkdir()
    _register_drill_root(root)
    image = root / "scratch.img"
    mount_point = root / "mnt"
    mount_point.mkdir()
    slotimage.make_image_file(image, 256 * 1024 * 1024)
    assert slotimage.mount(image, mount_point, "fuse") == "fuse"
    descriptor: int | None = None
    try:
        leaked = _fuse_mounts_under([root])
        # The fail-naming path, proven exactly: the scan the session
        # check would fail on names this scratch mount point, not
        # merely some mount.
        assert [entry.mount_point for entry in leaked] == [mount_point]
        # Hold a reader open across the sweep: the plain unmount refuses
        # a busy mount, so only the lazy-detach fallback can release it,
        # and the image must then report not mounted.
        (mount_point / "held.txt").write_text("held open\n", encoding="utf-8")
        descriptor = os.open(mount_point / "held.txt", os.O_RDONLY)
        assert _sweep_fuse_mounts([root]) == []
        assert _fuse_mounts_under([root]) == []
        assert slotimage.mount_state(image, mount_point)[0] == "absent"
        assert slotimage.mounted_backend(image, mount_point) is None
        assert os.read(descriptor, 64) == b"held open\n"
    finally:
        if descriptor is not None:
            os.close(descriptor)
        _sweep_fuse_mounts([root])


def _bare_drill(root: Path) -> Drill:
    """A Drill with only its teardown state: no server, lanes, or mounts.

    The close/signal/sweep guards are exercised against this, with the
    pieces they consult stubbed per test, so a teardown-ordering proof
    needs no terminal server or mounted image.
    """

    drill = object.__new__(Drill)
    drill.root = root
    drill.registry = root / "registry"
    drill.server = None
    drill._server_log = None
    drill.image_slots = []
    drill._closed = False
    drill._session_created = False
    drill._handling_signal = False
    drill._sigterm_installed = False
    drill._previous_sigterm = None
    drill.home = None
    drill.session = "bare"
    return drill


@contextmanager
def _fake_fuse_drill(root: Path) -> Iterator[Drill]:
    """A bare drill whose slot and state images are mounted in a fake table.

    #1599 image-fuse-otrunc: for hosts where the forced fuse2fs refuses
    provision. Only the mount seams are fake -- the verification table
    (a JSON file under ``root``, so a SIGTERM child's mounts are visible
    to its parent) and ``slotimage.unmount`` -- plus the slot-manager
    call and the session probe a bare drill has no server for. The slot
    manager releases only the slot image, so the state mount survives it
    and teardown's sweep is what must release that one. Close, the
    SIGTERM handler, the tracked unmount, and the sweep are the drill's
    own. A real fuse2fs server and lazy detach stay with the real tests.
    """

    images = root / "images"
    slot_point = root / "slot01"
    state_point = images / "state-mount"
    for directory in (images, slot_point, state_point):
        directory.mkdir(parents=True, exist_ok=True)
    for image in (images / "slot.img", images / "state.img"):
        image.write_bytes(b"image")
    table_path = root / "fake-mounts.json"

    def write_table(entries: Sequence[slotimage.MountEntry]) -> None:
        table_path.write_text(
            json.dumps([[str(e.mount_point), e.fstype, e.source] for e in entries]),
            encoding="utf-8",
        )

    def table(fresh: bool = False, *, timeout: float | None = None) -> list[slotimage.MountEntry]:
        del fresh, timeout  # the file is read on every call, so every read is fresh
        rows = cast(list[list[str]], json.loads(table_path.read_text(encoding="utf-8")))
        return [slotimage.MountEntry(Path(row[0]), row[1], row[2]) for row in rows]

    def fake_unmount(image_file: Path, mount_point: Path) -> list[str]:
        entries = table()
        assert all(
            entry.source == str(image_file)
            for entry in entries
            if entry.mount_point == mount_point
        )
        write_table([entry for entry in entries if entry.mount_point != mount_point])
        return []

    write_table([
        slotimage.MountEntry(slot_point, "fuse.ext4", str(images / "slot.img")),
        slotimage.MountEntry(state_point, "fuse.ext4", str(images / "state.img")),
    ])
    drill = _bare_drill(root)
    drill.image_slots = ["slot01"]

    def wrkslots_project(
        *args: str, timeout: float = 900,
    ) -> subprocess.CompletedProcess[str]:
        del timeout
        assert args == ("image", "unmount", "slot01"), args
        slotimage.unmount(images / "slot.img", slot_point)
        return subprocess.CompletedProcess(args=list(args), returncode=0, stdout="", stderr="")

    setattr(drill, "wrkslots_project", wrkslots_project)
    setattr(drill, "_session_socket_probe", lambda: (True, None))
    original_table = slotimage.verification_table
    original_unmount = slotimage.unmount
    original_forget = slotimage._forget_host_table
    slotimage.verification_table = table
    slotimage.unmount = fake_unmount
    slotimage._forget_host_table = lambda: None
    drill._install_sigterm_handler()
    try:
        yield drill
    finally:
        drill._restore_sigterm_handler()
        slotimage.verification_table = original_table
        slotimage.unmount = original_unmount
        slotimage._forget_host_table = original_forget


@pytest.mark.parametrize("failure", [AssertionError, TimeoutError])
def test_fake_host_drill_failing_test_leaves_no_fuse_mount(
    tmp_path: Path, failure: type[BaseException],
) -> None:
    """#1599: the failing-drill teardown on a host with no safe forced fuse.

    Both failures exit through the context manager after the slot and
    state mounts are visible; ``match`` pins the forced failure, so a
    teardown assertion cannot satisfy the AssertionError case.
    """

    root = tmp_path / "drill"
    previous_handler = signal.getsignal(signal.SIGTERM)
    with _fake_fuse_drill(root) as drill:
        assert len(_fuse_mounts_under([root])) == 2
        assert signal.getsignal(signal.SIGTERM) == drill._handle_sigterm
        with pytest.raises(failure, match="forced failure after mount"):
            with drill:
                raise failure("forced failure after mount")
        assert _fuse_mounts_under([root]) == []
    assert signal.getsignal(signal.SIGTERM) == previous_handler


def test_drill_close_lane_listing_failure_still_unmounts_and_restores_handler(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2965: a ``_lane_names`` failure in close() must not skip the
    unmount sweep or leak the SIGTERM handler. The failure is collected
    and named, the sweep runs, the handler is restored, and the steps
    after the sweep still run."""

    root = tmp_path / "drill"
    root.mkdir()
    drill = _bare_drill(root)
    previous_handler = signal.getsignal(signal.SIGTERM)
    drill._install_sigterm_handler()
    assert signal.getsignal(signal.SIGTERM) == drill._handle_sigterm
    swept: list[bool] = []
    session_checked: list[bool] = []

    def recording_unmount() -> list[str]:
        swept.append(True)
        return []

    def recording_probe() -> tuple[bool, None]:
        session_checked.append(True)
        return True, None

    monkeypatch.setattr(drill, "_unmount_tracked", recording_unmount)
    monkeypatch.setattr(drill, "_session_socket_probe", recording_probe)

    def raising_lane_names() -> list[str]:
        raise OSError("iterdir exploded")

    monkeypatch.setattr(drill, "_lane_names", raising_lane_names)

    with pytest.raises(AssertionError, match="iterdir exploded"):
        drill.close()

    assert swept == [True]
    assert session_checked == [True]
    assert signal.getsignal(signal.SIGTERM) == previous_handler


def test_drill_close_unmount_failure_still_restores_and_continues(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A sweep failure escaping ``_unmount_tracked`` is collected, not
    propagated: the handler is restored and the remaining teardown
    steps (the session check) still run."""

    from wrkslots import supervise

    root = tmp_path / "drill"
    root.mkdir()
    drill = _bare_drill(root)
    previous_handler = signal.getsignal(signal.SIGTERM)
    drill._install_sigterm_handler()
    session_checked: list[bool] = []

    def recording_probe() -> tuple[bool, None]:
        session_checked.append(True)
        return True, None

    monkeypatch.setattr(drill, "_session_socket_probe", recording_probe)

    def failing_unmount() -> list[str]:
        raise supervise.SupervisedFailure("mountinfo read timed out")

    monkeypatch.setattr(drill, "_unmount_tracked", failing_unmount)

    with pytest.raises(AssertionError, match="mountinfo read timed out"):
        drill.close()

    assert session_checked == [True]
    assert signal.getsignal(signal.SIGTERM) == previous_handler


def test_unmount_tracked_sweep_failure_is_collected_not_raised(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """``_unmount_tracked`` turns a sweep escape into a named problem
    (a supervised scan failure is neither ImageError nor OSError), so
    close()'s remaining steps are never skipped by it."""

    from wrkslots import supervise

    root = tmp_path / "drill"
    root.mkdir()
    drill = _bare_drill(root)

    def failing_sweep(_roots: Sequence[Path]) -> list[str]:
        raise supervise.SupervisedFailure("mountinfo read timed out")

    monkeypatch.setattr(sys.modules[__name__], "_sweep_fuse_mounts", failing_sweep)

    problems = drill._unmount_tracked()

    assert problems == [
        f"sweeping FUSE mounts under {root}: mountinfo read timed out"
    ]


def test_drill_sigterm_callable_previous_returning_still_terminates_as_signalled(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A previous SIGTERM handler that returns must not swallow the
    signal: after the sweep and the previous handler, the default
    disposition is restored and the process re-kills itself."""

    drill = _bare_drill(tmp_path)
    calls: list[str] = []

    def previous(signum: int, _frame: FrameType | None) -> None:
        calls.append(f"previous:{signum}")

    drill._previous_sigterm = previous
    drill._sigterm_installed = True
    monkeypatch.setattr(drill, "_kill_harnesses", lambda: calls.append("kill"))

    def recording_unmount() -> list[str]:
        calls.append("unmount")
        return []

    monkeypatch.setattr(drill, "_unmount_tracked", recording_unmount)
    signal_calls: list[tuple[int, object]] = []
    monkeypatch.setattr(
        signal, "signal", lambda sig, handler: signal_calls.append((sig, handler))
    )
    kill_calls: list[tuple[int, int]] = []
    monkeypatch.setattr(os, "kill", lambda pid, sig: kill_calls.append((pid, sig)))

    drill._handle_sigterm(signal.SIGTERM, None)

    assert calls == ["kill", "unmount", f"previous:{signal.SIGTERM}"]
    assert signal_calls[-1] == (signal.SIGTERM, signal.SIG_DFL)
    assert kill_calls == [(os.getpid(), signal.SIGTERM)]


def test_sweep_timeout_on_one_mount_still_processes_the_others(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2965: a ``fusermount -uz`` timeout is caught per mount. The
    other mount is still released, and the sweep returns the timed-out
    mount's name instead of escaping unnamed."""

    root = tmp_path / "sweep"
    root.mkdir()
    image_a = root / "a.img"
    image_b = root / "b.img"
    image_a.write_bytes(b"")
    image_b.write_bytes(b"")
    point_a = root / "mnt-a"
    point_b = root / "mnt-b"
    table = {
        point_a: slotimage.MountEntry(point_a, "fuse.ext4", str(image_a)),
        point_b: slotimage.MountEntry(point_b, "fuse.ext4", str(image_b)),
    }
    monkeypatch.setattr(
        sys.modules[__name__],
        "_fuse_mounts_under",
        lambda _roots: sorted(table.values(), key=lambda e: str(e.mount_point)),
    )

    def refusing_unmount(_image: Path, _point: Path) -> list[str]:
        raise slotimage.ImageError("unmount refused")

    monkeypatch.setattr(slotimage, "unmount", refusing_unmount)
    fusermount_calls: list[Path] = []

    def fake_run(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        point = Path(argv[-1])
        fusermount_calls.append(point)
        if point == point_a:
            raise subprocess.TimeoutExpired(cmd=argv, timeout=120)
        table.pop(point, None)
        return subprocess.CompletedProcess(args=argv, returncode=0)

    monkeypatch.setattr(subprocess, "run", fake_run)

    remaining = _sweep_fuse_mounts([root])

    # The timed-out mount did not stop the sweep: the next mount was
    # attempted in the same pass (later passes retry the timed-out one).
    assert fusermount_calls[:2] == [point_a, point_b]
    assert fusermount_calls.count(point_b) == 1
    assert remaining == [f"{point_a} (fuse.ext4 from {image_a})"]


def test_sweep_scan_failure_returns_the_last_seen_mount_names(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2965: a mount scan raising ``SupervisedFailure`` mid-sweep does
    not escape or stop the sweep unnamed: the mounts last seen are
    returned, so the session check fails naming them."""

    from wrkslots import supervise

    root = tmp_path / "sweep"
    root.mkdir()
    image = root / "scratch.img"
    image.write_bytes(b"")
    point = root / "mnt"
    entry = slotimage.MountEntry(point, "fuse.ext4", str(image))
    scans = 0

    def flaky_scan(_roots: Sequence[Path]) -> list[slotimage.MountEntry]:
        nonlocal scans
        scans += 1
        if scans == 1:
            return [entry]
        raise supervise.SupervisedFailure("mountinfo read timed out")

    monkeypatch.setattr(sys.modules[__name__], "_fuse_mounts_under", flaky_scan)

    def refusing_unmount(_image: Path, _point: Path) -> list[str]:
        raise slotimage.ImageError("unmount refused")

    monkeypatch.setattr(slotimage, "unmount", refusing_unmount)
    monkeypatch.setattr(
        subprocess,
        "run",
        lambda argv, **_kwargs: subprocess.CompletedProcess(args=argv, returncode=0),
    )

    remaining = _sweep_fuse_mounts([root])

    assert remaining == [f"{point} (fuse.ext4 from {image})"]


_SIGTERM_CHILD = """
import sys
import time
from pathlib import Path

from tests.test_agentctl_restore_drill import Drill

root = Path(sys.argv[1])
ready = Path(sys.argv[2])
with Drill(root, slot_representation="image") as drill:
    drill.create_slot("slot01", "slotlane")
    ready.write_text("ready\\n", encoding="utf-8")
    while True:
        time.sleep(3600)
"""


def _start_sigterm_child(
    tmp_path: Path, root: Path, script: str,
) -> tuple[subprocess.Popen[str], Path]:
    ready = tmp_path / "ready"
    child_script = tmp_path / "sigterm_child.py"
    child_script.write_text(script, encoding="utf-8")
    env = dict(os.environ)
    env["PYTHONPATH"] = str(REPO_ROOT / "py")
    process = subprocess.Popen(
        [sys.executable, str(child_script), str(root), str(ready)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    return process, ready


def _sigterm_child_early_output(
    process: subprocess.Popen[str], ready: Path,
) -> str | None:
    """None once the child signals readiness; its output if it exited first."""
    deadline = time.monotonic() + 600
    while not ready.is_file():
        if process.poll() is not None:
            return process.stdout.read() if process.stdout is not None else ""
        assert time.monotonic() < deadline, "sigterm child never became ready"
        time.sleep(0.1)
    return None


def test_drill_sigterm_mid_run_leaves_no_fuse_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """SIGTERM to a drill test process unmounts its image slots (#2965).

    The child drill signals readiness through a file once its slot image
    is mounted; the parent then sends SIGTERM, and the child must still
    terminate as signalled (exit by SIGTERM, not a clean exit) with no
    FUSE mount left under its root.
    """

    _require_prerequisites()
    _force_fuse_backend(monkeypatch)
    root = tmp_path / "sigterm-drill"
    root.mkdir()
    _register_drill_root(root)
    process, ready = _start_sigterm_child(tmp_path, root, _SIGTERM_CHILD)
    try:
        early = _sigterm_child_early_output(process, ready)
        if early is not None:
            if _OTRUNC_REFUSAL not in early:
                raise AssertionError(f"sigterm child exited early: {early}")
            # Provision refused before readiness. The named undo must be
            # complete -- no images, no mount -- or this fails instead.
            _assert_otrunc_refusal_undid(root, early)
            pytest.skip(
                "real SIGTERM FUSE teardown coverage lost: the forced "
                f"fuse2fs {_OTRUNC_REFUSAL} and provision refused it "
                "(#1599 image-fuse-otrunc)"
            )
        assert _fuse_mounts_under([root]), "child image slot mount not visible"
        process.send_signal(signal.SIGTERM)
        output, _ = process.communicate(timeout=300)
        assert process.returncode == -signal.SIGTERM, output
        assert _fuse_mounts_under([root]) == [], output
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=30)
        _sweep_fuse_mounts([root])


_FAKE_SIGTERM_CHILD = """
import sys
import time
from pathlib import Path

from tests.test_agentctl_restore_drill import _fake_fuse_drill

root = Path(sys.argv[1])
ready = Path(sys.argv[2])
with _fake_fuse_drill(root):
    ready.write_text("ready\\n", encoding="utf-8")
    while True:
        time.sleep(3600)
"""


def test_fake_host_drill_sigterm_mid_run_leaves_no_fuse_mount(tmp_path: Path) -> None:
    """#1599: the SIGTERM teardown on a host with no safe forced fuse.

    A real child process, so the handler really runs from a signal
    rather than a call: the fake table on disk shows both mounts before
    SIGTERM and none after, and the child still terminates as signalled.
    """

    root = tmp_path / "sigterm-drill"
    root.mkdir()
    process, ready = _start_sigterm_child(tmp_path, root, _FAKE_SIGTERM_CHILD)
    try:
        early = _sigterm_child_early_output(process, ready)
        assert early is None, f"sigterm child exited early: {early}"
        table_path = root / "fake-mounts.json"
        assert len(json.loads(table_path.read_text(encoding="utf-8"))) == 2
        process.send_signal(signal.SIGTERM)
        output, _ = process.communicate(timeout=300)
        assert process.returncode == -signal.SIGTERM, output
        assert json.loads(table_path.read_text(encoding="utf-8")) == [], output
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=30)
