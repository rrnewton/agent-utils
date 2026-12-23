"""The wrkslots tests' git stand-in (#2065): nothing a git call leaves behind outlives it.

Each case compiles the stand-in around a fake "real git" script and runs it for real.
"""

from __future__ import annotations

import json
import os
import select
import signal
import subprocess
import sys
from pathlib import Path

import pytest

from wrkslots.tests import git_stand_in

#: A generous backstop for a condition the kernel settles at once; never a timing budget.
BACKSTOP_S = 60


def _build(tmp_path: Path, fake: str) -> tuple[Path, Path]:
    compiler = git_stand_in._compiler()
    if compiler is None:
        pytest.skip("no C compiler (cc, gcc, or clang) is on PATH")
    real = tmp_path / "real-git"
    real.write_text("#!/bin/sh\n" + fake, encoding="utf-8")
    real.chmod(0o755)
    log = tmp_path / "calls.log"
    binary = tmp_path / "git"
    subprocess.run(
        [compiler, "-O2", "-Wall", "-Wextra", "-Werror",
         "-DREAL_GIT=" + json.dumps(str(real)), "-DCALL_LOG=" + json.dumps(str(log)),
         "-o", str(binary), str(git_stand_in.SOURCE)],
        check=True, capture_output=True, text=True, timeout=120,
    )
    return binary, log


def _refusing_shim(tmp_path: Path) -> Path:
    """An LD_PRELOAD shim that refuses one ``open``, named by ``STAND_IN_REFUSE``.

    The hosted failure can't be summoned any other way here. This host grants
    unprivileged namespaces and their maps alike, while the runner granted
    the namespace and then refused ``uid_map`` with EPERM. The shim leaves
    the stand-in binary itself untouched, so the binary takes its own
    fallback rather than a rewritten condition.
    """
    compiler = git_stand_in._compiler()
    assert compiler is not None  # _build already skipped the case without one
    source = tmp_path / "refuse.c"
    source.write_text(
        "#define _GNU_SOURCE\n"
        "#include <dlfcn.h>\n#include <errno.h>\n#include <fcntl.h>\n"
        "#include <stdarg.h>\n#include <stdlib.h>\n#include <string.h>\n"
        "int open(const char *path, int flags, ...) {\n"
        "    static int (*real_open)(const char *, int, ...);\n"
        '    if (!real_open) real_open = dlsym(RTLD_NEXT, "open");\n'
        '    const char *refuse = getenv("STAND_IN_REFUSE");\n'
        "    if (refuse && strcmp(path, refuse) == 0) { errno = EPERM; return -1; }\n"
        "    if ((flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE) {\n"
        "        va_list ap; va_start(ap, flags);\n"
        "        mode_t mode = va_arg(ap, mode_t); va_end(ap);\n"
        "        return real_open(path, flags, mode);\n"
        "    }\n"
        "    return real_open(path, flags);\n"
        "}\n",
        encoding="utf-8",
    )
    shim = tmp_path / "refuse.so"
    subprocess.run(
        [compiler, "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
         "-o", str(shim), str(source), "-ldl"],
        check=True, capture_output=True, text=True, timeout=120,
    )
    return shim


def _refused_env(shim: Path, path: str) -> dict[str, str]:
    return {**os.environ, "LD_PRELOAD": str(shim), "STAND_IN_REFUSE": path}


def _require_namespace(log: Path) -> None:
    first = log.read_text(encoding="utf-8").split() if log.exists() else []
    if first[:1] != ["ns"]:
        pytest.skip(f"unprivileged user namespaces are refused here ({' '.join(first)})")


def test_a_detached_grandchild_is_gone_when_the_call_returns(tmp_path: Path) -> None:
    """The fake git leaves a detached sleeper holding the write end of a pipe and
    exits 7. When the stand-in returns, every writer is gone, so the pipe reads
    EOF at once; the sleeper would hold it for 300 s."""
    binary, log = _build(tmp_path, "setsid sleep 300 &\nexit 7\n")
    read_end, write_end = os.pipe()
    try:
        done = subprocess.run([str(binary)], stdout=write_end, timeout=BACKSTOP_S, check=False)
        os.close(write_end)
        write_end = -1
        _require_namespace(log)
        assert done.returncode == 7
        ready, _, _ = select.select([read_end], [], [], BACKSTOP_S)
        assert ready, "a process the git call left behind still holds its output"
        assert os.read(read_end, 1) == b""
    finally:
        os.close(read_end)
        if write_end >= 0:
            os.close(write_end)
    assert log.read_text(encoding="utf-8").split() == ["ns", "0"]


def test_a_signal_death_and_the_arguments_pass_through(tmp_path: Path) -> None:
    binary, log = _build(tmp_path, 'printf "%s|" "$@"\nkill -USR1 $$\n')
    done = subprocess.run(
        [str(binary), "log", "--format=%H x", ""], capture_output=True, text=True,
        timeout=BACKSTOP_S, check=False,
    )
    _require_namespace(log)
    assert done.stdout == "log|--format=%H x||"
    assert done.returncode == -signal.SIGUSR1


def test_sigterm_reaches_git_and_its_own_exit_status_comes_back(tmp_path: Path) -> None:
    """A SIGTERM to the call reaches the real git, whose own handler decides the outcome.

    "ready" proves only that the fake git installed its trap. The outer process, the
    namespace child and the init may not have been scheduled since their forks, so the
    stand-in holds the signal blocked in each forwarder until its handler exists, instead of
    this case waiting out a guessed delay or polling handler masks.
    """
    binary, log = _build(tmp_path, "trap 'exit 42' TERM\necho ready\nsleep 300 & wait\n")
    call = subprocess.Popen([str(binary)], stdout=subprocess.PIPE, text=True)
    try:
        assert call.stdout is not None
        assert call.stdout.readline() == "ready\n"
        _require_namespace(log)
        call.send_signal(signal.SIGTERM)
        assert call.wait(timeout=BACKSTOP_S) == 42
    finally:
        if call.poll() is None:
            call.kill()
            call.wait()


def test_a_refused_map_still_runs_plain_git(tmp_path: Path) -> None:
    """A namespace the host grants but won't let the stand-in map runs plain git.

    Hosted run 50932902175 took exactly this shape: ``unshare`` succeeded,
    ``uid_map`` answered EPERM, and the stand-in returned 127 without ever
    running git, because a process that has unshared can't simply go back.
    The fallback has to cover every write that finishes the mapping, not
    only the first one the runner happened to refuse. The errno in the log
    isn't pinned, since a host that refuses ``unshare`` itself reaches the
    same plain call by the older path.
    """
    binary, log = _build(tmp_path, 'printf "%s|" "$@"\nexit 7\n')
    shim = _refusing_shim(tmp_path)
    for path in ("/proc/self/uid_map", "/proc/self/setgroups", "/proc/self/gid_map"):
        log.unlink(missing_ok=True)
        done = subprocess.run(
            [str(binary), "status", "--porcelain"], capture_output=True, text=True,
            timeout=BACKSTOP_S, check=False, env=_refused_env(shim, path),
        )
        assert (done.returncode, done.stdout, done.stderr) == (7, "status|--porcelain|", ""), path
        noted = log.read_text(encoding="utf-8").split()
        assert noted[:1] == ["plain"] and int(noted[1]) > 0, (path, noted)


def test_sigterm_on_the_plain_fallback_reaches_git(tmp_path: Path) -> None:
    """The hosted SIGTERM case in miniature: a refused map, then a live call.

    Plain git replaces the stand-in, so the signal needs no forwarder, but
    that only holds if the stand-in restored the caller's mask before the
    exec and noted the plain call before git could print "ready".
    """
    binary, log = _build(
        tmp_path,
        "sleep 300 & sleeper=$!\n"
        "trap 'kill \"$sleeper\"; exit 42' TERM\necho ready\nwait\n",
    )
    shim = _refusing_shim(tmp_path)
    call = subprocess.Popen(
        [str(binary)], stdout=subprocess.PIPE, text=True,
        env=_refused_env(shim, "/proc/self/uid_map"),
    )
    try:
        assert call.stdout is not None
        assert call.stdout.readline() == "ready\n"
        assert log.read_text(encoding="utf-8").split()[:1] == ["plain"]
        call.send_signal(signal.SIGTERM)
        assert call.wait(timeout=BACKSTOP_S) == 42
    finally:
        if call.poll() is None:
            call.kill()
            call.wait()


def test_the_session_stand_in_is_first_on_path() -> None:
    """The suite's own session runs this stand-in, or says why not."""
    if not git_stand_in.GitStandIn.start().on:  # nested start: reports the outer stand-in
        pytest.skip("the session's git stand-in is off; the terminal summary says why")
    active = os.environ[git_stand_in.ACTIVE_ENV]
    found = subprocess.run(
        [sys.executable, "-c", "import shutil; print(shutil.which('git'))"],
        capture_output=True, text=True, check=True, timeout=BACKSTOP_S,
    ).stdout.strip()
    assert Path(found).parent == Path(active)
