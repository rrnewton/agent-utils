"""The standalone check's command line (#3408 standalone-check-cli).

The scenarios here are fakes standing in for the installation, because
a real subset builds wheels and runs a slot lifecycle; the farm's
``packages.standalone.wrkslots`` step is what proves that half.  What
these cases pin is everything around it: a line that contradicts
itself does no work, ``--json`` carries the verdict a caller used to
have to scrape out of prose, and the exits the help names are the
exits the code returns.
"""

from __future__ import annotations

import importlib.util
import io
import itertools
import json
import os
import shutil
import signal
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path
from types import ModuleType

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "check_standalone.py"
_LOADS = itertools.count()


def _load() -> ModuleType:
    name = f"check_standalone_cli_{next(_LOADS)}"
    spec = importlib.util.spec_from_file_location(name, SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def _strict(text: str) -> object:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")

    return json.loads(text, parse_constant=refuse)


def _run(*words: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *words],
        cwd=REPO_ROOT, text=True, capture_output=True, check=False, timeout=60,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
    )


def _subsets(module: ModuleType, behaviours: dict[str, BaseException | None]) -> tuple[object, ...]:
    made: list[object] = []
    for name, failure in behaviours.items():
        def scenario(_box: object, failure: BaseException | None = failure) -> None:
            if failure is not None:
                raise failure

        made.append(module.Subset(
            name=name, summary=f"the {name} subset", projects=(name,),
            dependencies=(), commands=(), scenario=scenario,
        ))
    return tuple(made)


def _install_subsets(
    module: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    subsets: tuple[object, ...],
    ran: list[str] | None = None,
    *,
    real_runner: bool = False,
) -> None:
    """Subsets whose sandboxes are plain directories under tmp_path."""
    monkeypatch.setattr(module, "SUBSETS", subsets)
    counter = itertools.count()

    def mkdtemp(prefix: str = "") -> str:
        root = tmp_path / f"{prefix}{next(counter)}"
        root.mkdir()
        return str(root)

    monkeypatch.setattr(module.tempfile, "mkdtemp", mkdtemp)

    def sandbox(_subset: object, root: Path) -> object:
        (root / "work").mkdir(exist_ok=True)
        box: object = module.Sandbox(root, root, {})
        return box

    monkeypatch.setattr(module, "_sandbox", sandbox)
    if real_runner:
        return

    def run_scenario(box: object, subset: object) -> None:
        if ran is not None:
            ran.append(subset.name)  # type: ignore[attr-defined]
        subset.scenario(box)  # type: ignore[attr-defined]

    monkeypatch.setattr(module, "_run_scenario", run_scenario)


def _fake_install(
    module: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    behaviours: dict[str, BaseException | None],
    ran: list[str] | None = None,
) -> None:
    _install_subsets(module, monkeypatch, tmp_path, _subsets(module, behaviours), ran)


def _subset(
    module: ModuleType,
    name: str,
    scenario: Callable[[object], None],
    *,
    namespace: bool = False,
) -> object:
    subset: object = module.Subset(
        name=name, summary=f"the {name} subset", projects=(name,),
        dependencies=(), commands=(), scenario=scenario,
        pid_namespace_scenario=namespace)
    return subset


class _FakeRunner:
    """The namespace child, answering with one chosen ending."""

    def __init__(self, returncode: int, stdout: str = "", stderr: str = "") -> None:
        self.returncode = returncode
        self.pid = 4242
        self._output = (stdout, stderr)
        self.stdout = io.StringIO()
        self.stderr = io.StringIO()

    def communicate(self, timeout: float | None = None) -> tuple[str, str]:
        return self._output

    def wait(self, timeout: float | None = None) -> int:
        return self.returncode


def _runner_install(
    module: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    process: _FakeRunner,
) -> None:
    """Subset a through the real runner path, with ``process`` as its child."""
    _install_subsets(
        module, monkeypatch, tmp_path,
        (_subset(module, "a", lambda _box: None, namespace=True),
         _subset(module, "b", lambda _box: None)),
        real_runner=True)
    monkeypatch.setattr(
        module, "_namespace_probe",
        lambda _python: (Path("/usr/bin/unshare"), Path(sys.executable)))
    monkeypatch.setattr(module.subprocess, "Popen", lambda *_a, **_k: process)


# Generous bounds for real processes on a hot machine. None of these is
# an assertion about how fast anything happened: each only says how
# long a condition gets to become true before the case calls it false.
_START_SECONDS = 120.0
_DEAD_SECONDS = 60.0
_HARNESS_SECONDS = 120.0


def _wait_for(condition: Callable[[], bool], seconds: float, what: str) -> None:
    deadline = time.monotonic() + seconds
    while not condition():
        if time.monotonic() >= deadline:
            raise AssertionError(f"{what} didn't happen within {seconds}s")
        time.sleep(0.02)


def _cmdline(pid: int) -> bytes:
    try:
        return Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return b""


def _proved_alive(pid: int, marker: str) -> bool:
    return marker.encode() in _cmdline(pid)


def _stop_proved(pid: int, marker: str) -> None:
    """Kill one sleeper this case started, proved by its own marker.

    The pid came from a file, so it names nothing by itself. A pidfd
    binds the send to the process instance, and the marker is checked
    on that instance before anything is sent.
    """
    if not _proved_alive(pid, marker):
        return
    try:
        descriptor = os.pidfd_open(pid)
    except OSError:
        return
    try:
        if _proved_alive(pid, marker):
            signal.pidfd_send_signal(descriptor, signal.SIGKILL)
    except OSError:
        pass
    finally:
        os.close(descriptor)


def _command_script(tmp_path: Path) -> Path:
    """A command that leaves a child behind, then sleeps.

    In ``group`` mode the child stays in the command's process group;
    in ``detached`` mode it starts its own session and keeps the
    command's pipes. The pidfile is written only once the child
    exists, so a case never races the command's startup.
    """
    command = tmp_path / "command.py"
    command.write_text(
        "import os, subprocess, sys, time\n"
        "from pathlib import Path\n"
        "mode, pidfile, marker = sys.argv[1], Path(sys.argv[2]), sys.argv[3]\n"
        "child = subprocess.Popen(\n"
        "    [sys.executable, '-c', 'import time; time.sleep(300)', marker + '-child'],\n"
        "    start_new_session=mode == 'detached')\n"
        "pidfile.write_text(f'{os.getpid()}\\n{child.pid}\\n')\n"
        "time.sleep(300)\n",
        encoding="utf-8")
    return command


def _harness(tmp_path: Path, name: str, body: str) -> Path:
    """A subprocess running the real module over fake installations."""
    path = tmp_path / f"{name}.py"
    path.write_text(
        "import importlib.util, itertools, os, subprocess, sys, time\n"
        "from pathlib import Path\n"
        f"BASE = Path({str(tmp_path)!r})\n"
        f"spec = importlib.util.spec_from_file_location('cs', {str(SCRIPT)!r})\n"
        "m = importlib.util.module_from_spec(spec); sys.modules['cs'] = m\n"
        "spec.loader.exec_module(m)\n"
        "def subset(name, scenario, **kw):\n"
        "    return m.Subset(name=name, summary=name, projects=(), dependencies=(),\n"
        "                    commands=(), scenario=scenario, **kw)\n"
        "def install(subsets, run_scenario=None):\n"
        "    m.SUBSETS = subsets\n"
        "    counter = itertools.count()\n"
        "    def mkdtemp(prefix=''):\n"
        "        root = BASE / f'{prefix}{next(counter)}'\n"
        "        root.mkdir(); return str(root)\n"
        "    m.tempfile.mkdtemp = mkdtemp\n"
        "    def sandbox(_s, root):\n"
        "        (root / 'work').mkdir(exist_ok=True)\n"
        "        return m.Sandbox(root, root, dict(os.environ))\n"
        "    m._sandbox = sandbox\n"
        "    if run_scenario is not None:\n"
        "        m._run_scenario = run_scenario\n"
        "def wait_ready(pidfile):\n"
        "    deadline = time.monotonic() + 120\n"
        "    while not (pidfile.exists()\n"
        "               and len(pidfile.read_text().splitlines()) == 2):\n"
        "        if time.monotonic() >= deadline:\n"
        "            raise SystemExit('the fixture never started')\n"
        "        time.sleep(0.02)\n"
        + body,
        encoding="utf-8")
    return path


def _runner_harness_body(command: Path, mode: str, pidfile: Path, marker: str,
                         extra: str = "") -> str:
    """Subset a through the real runner path, with a real child standing in.

    Only the namespace itself is stood in for, since that's the farm's
    to prove: the child is a real process in a session of its own,
    holding real pipes, which is everything the wait can observe.
    """
    return (
        f"PIDFILE = Path({str(pidfile)!r})\n"
        "install((subset('a', lambda _b: None, pid_namespace_scenario=True),\n"
        "         subset('b', lambda _b: None)))\n"
        "m._namespace_probe = lambda _p: (Path('/usr/bin/unshare'), Path(sys.executable))\n"
        "real_popen = subprocess.Popen\n"
        "def popen(_argv, **kw):\n"
        f"    return real_popen([sys.executable, {str(command)!r}, {mode!r},\n"
        f"                       str(PIDFILE), {marker!r}], **kw)\n"
        "m.subprocess.Popen = popen\n"
        + extra
        + "sys.exit(m.main(['--json']))\n")


def test_help_names_the_exits_and_the_ordinary_lines() -> None:
    done = _run("--help")
    assert done.returncode == 0 and done.stderr == ""
    for wanted in ("--json", "75", "130", "check_standalone.py --list",
                   "--subset wrkslots", "does no work"):
        assert wanted in done.stdout, wanted
    # The runner is the script's own protocol, not a third public mode.
    assert "namespace" in done.stdout


def test_list_keeps_its_text_and_gains_a_document() -> None:
    text = _run("--list")
    assert text.returncode == 0 and text.stderr == ""
    assert text.stdout == (
        "wrkslots: worktree slots for any agents, with no agentctl, Herdr, "
        "systemd, or sudo\n"
    )
    done = _run("--list", "--json")
    assert done.returncode == 0 and done.stderr == ""
    document = _strict(done.stdout)
    assert isinstance(document, dict)
    assert document["schema"] == "standalone-check/v1"
    assert document["command"] == "list" and document["ok"] is True
    subsets = document["subsets"]
    assert isinstance(subsets, list) and len(subsets) == 1
    only = subsets[0]
    assert isinstance(only, dict)
    assert only["name"] == "wrkslots" and only["commands"] == ["wrkslots"]
    assert only["projects"] == ["wrkslots"]
    assert only["pid_namespace_scenario"] is True
    assert "sudo" in only["withheld"]
    # An abbreviation argparse parsed keeps working.
    assert _run("--lis", "--jso").stdout == done.stdout


def test_a_line_that_contradicts_itself_does_no_work(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    ran: list[str] = []
    _fake_install(module, monkeypatch, tmp_path, {"a": None, "b": None}, ran)
    root = tmp_path / "sandbox"
    root.mkdir()
    a_file = tmp_path / "a-file"
    a_file.write_text("not a sandbox\n", encoding="utf-8")
    fifo = tmp_path / "a-fifo"
    os.mkfifo(fifo)
    lines = [
        ["--list", "--subset", "a"],
        ["--list", "--keep"],
        ["--list", "--root", str(root)],
        ["--list", "--run-scenario", "a", "--root", str(root)],
        ["--root", str(root)],
        ["--keep", "--root", str(root)],
        ["--run-scenario", "a", "--root", str(root), "--subset", "a"],
        ["--run-scenario", "a", "--root", str(root), "--keep"],
        ["--run-scenario", "a", "--root", str(root), "--json"],
        ["--run-scenario", "a"],
        ["--run-scenario", "a", "--root="],
        ["--run-scenario", "a", "--root", str(tmp_path / "missing")],
        ["--run-scenario", "a", "--root", str(a_file)],
        ["--run-scenario", "a", "--root", str(fifo)],
        ["--run-scenario", "a", "--run-scenario", "b", "--root", str(root)],
        ["--run-scenario", "a", "--root", str(root), "--root", str(tmp_path)],
    ]
    for line in lines:
        with pytest.raises(SystemExit) as caught:
            module.main(line)
        assert caught.value.code == 2, line
        out, err = capfd.readouterr()
        assert out == "" or _strict(out), line
        assert "error:" in err, line
    assert ran == []
    # No sandbox was made for a check nobody asked for, either.
    assert sorted(p.name for p in tmp_path.iterdir()) == ["a-fifo", "a-file", "sandbox"]
    # A contradiction main judges itself keeps an abbreviated --jso,
    # because argparse finished parsing that line.
    with pytest.raises(SystemExit) as caught:
        module.main(["--list", "--keep", "--jso"])
    assert caught.value.code == 2
    out, _err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    assert document["schema"] == "standalone-check-error/v1"
    # The ordinary lines beside them still answer.
    assert module.main(["--list"]) == 0
    out, _err = capfd.readouterr()
    assert out == "a: the a subset\nb: the b subset\n"


def test_usage_errors_answer_json_only_for_the_exact_flag() -> None:
    done = _run("--bogus", "--json")
    assert done.returncode == 2
    document = _strict(done.stdout)
    assert isinstance(document, dict)
    assert document["schema"] == "standalone-check-error/v1"
    assert document["exit_code"] == 2
    assert "--bogus" in document["message"] and document["message"] in done.stderr
    for line in (["--json=1"], ["--bogus", "--", "--json"], ["--subset", "nope", "--jso"]):
        refused = _run(*line)
        assert refused.returncode == 2 and refused.stdout == "", line
    # A word that isn't UTF-8 keeps one spelling in both streams, and a
    # literal spelling of that escape isn't the same argument.
    raw = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT), b"--bogus-\xff", b"--json"],
        cwd=REPO_ROOT, capture_output=True, check=False, timeout=60,
    )
    assert raw.returncode == 2
    document = _strict(raw.stdout.decode("utf-8"))
    assert isinstance(document, dict)
    assert "\\udcff" in document["message"]
    assert b"\\udcff" in raw.stderr and b"\xff" not in raw.stderr


def test_check_json_carries_the_verdict_and_what_didnt_run(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    ran: list[str] = []
    _fake_install(
        module, monkeypatch, tmp_path,
        {"a": None, "b": module.CheckError("the lifecycle broke"), "c": None}, ran)
    assert module.main(["--json"]) == 1
    out, err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    assert document["schema"] == "standalone-check/v1"
    assert document["command"] == "check"
    assert document["ok"] is False and document["exit_code"] == 1
    assert document["requested"] == ["a", "b", "c"]
    assert document["not_run"] == ["c"]
    results = document["results"]
    assert isinstance(results, list) and len(results) == 2
    first, second = results
    assert isinstance(first, dict) and isinstance(second, dict)
    assert first["subset"] == "a" and first["status"] == "ok"
    assert first["message"] is None and first["kept"] is False
    assert isinstance(first["elapsed_s"], float) and first["elapsed_s"] >= 0
    assert not Path(first["sandbox_root"]).exists()
    assert second["subset"] == "b" and second["status"] == "fail"
    assert second["message"] == "the lifecycle broke"
    assert "check_standalone: FAIL: b: the lifecycle broke\n" in err
    assert ran == ["a", "b"]

    # The text shape callers read hasn't moved, and 75 still means only
    # that a backstop ran out.
    _fake_install(
        module, monkeypatch, tmp_path,
        {"a": None, "b": module.NoResultError("no result within the backstop")}, ran)
    assert module.main([]) == 75
    out, err = capfd.readouterr()
    assert out.startswith("check_standalone: a: OK (") and out.rstrip().endswith("s)")
    assert "check_standalone: NO_RESULT: b: no result within the backstop\n" in err
    assert module.main(["--subset", "b", "--json"]) == 75
    out, _err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict) and document["exit_code"] == 75
    results = document["results"]
    assert isinstance(results, list)
    assert isinstance(results[0], dict) and results[0]["status"] == "no_result"


def test_named_subsets_run_once_in_table_order_and_kept_roots_are_named(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    ran: list[str] = []
    _fake_install(module, monkeypatch, tmp_path, {"a": None, "b": None, "c": None}, ran)
    assert module.main(
        ["--subset", "c", "--subset", "a", "--subset", "c", "--keep", "--json"]) == 0
    out, err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    assert document["requested"] == ["a", "c"] and document["not_run"] == []
    assert document["ok"] is True and document["exit_code"] == 0
    assert ran == ["a", "c"]
    results = document["results"]
    assert isinstance(results, list)
    for result in results:
        assert isinstance(result, dict) and result["kept"] is True
        assert Path(result["sandbox_root"]).is_dir()
        assert f"check_standalone: kept {result['sandbox_root']}\n" in err


def test_cleanup_that_fails_is_named_rather_than_hidden(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    _fake_install(module, monkeypatch, tmp_path, {"a": None})

    def busy(_root: object, **_kwargs: object) -> None:
        raise OSError("the sandbox is busy")

    monkeypatch.setattr(module.shutil, "rmtree", busy)
    assert module.main(["--json"]) == 0
    out, err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    results = document["results"]
    assert isinstance(results, list) and isinstance(results[0], dict)
    assert results[0]["status"] == "ok" and results[0]["kept"] is True
    assert "busy" in results[0]["cleanup_error"]
    assert Path(results[0]["sandbox_root"]).is_dir()
    assert "could not remove" in err and results[0]["sandbox_root"] in err


def test_a_sandbox_that_couldnt_be_made_still_has_a_result(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    _fake_install(module, monkeypatch, tmp_path, {"a": None, "b": None})

    def no_temp(prefix: str = "") -> str:
        raise OSError("no temporary directory")

    monkeypatch.setattr(module.tempfile, "mkdtemp", no_temp)
    assert module.main(["--json"]) == 1
    out, _err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict) and document["not_run"] == ["b"]
    results = document["results"]
    assert isinstance(results, list) and isinstance(results[0], dict)
    assert results[0]["status"] == "fail"
    assert results[0]["sandbox_root"] is None and results[0]["kept"] is False


def test_an_interrupt_has_no_verdict_and_still_cleans_up(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    _fake_install(
        module, monkeypatch, tmp_path, {"a": KeyboardInterrupt(), "b": None})
    assert module.main(["--json"]) == 130
    out, err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    assert document["exit_code"] == 130 and document["ok"] is False
    assert document["not_run"] == ["b"]
    results = document["results"]
    assert isinstance(results, list) and isinstance(results[0], dict)
    assert results[0]["status"] == "interrupted"
    assert not Path(results[0]["sandbox_root"]).exists()
    assert "interrupted" in err and "Traceback" not in err


def test_output_that_cant_be_written_is_exit_two(tmp_path: Path) -> None:
    for words in (["--help"], ["--list"], ["--list", "--json"]):
        done = subprocess.run(
            [sys.executable, "-c",
             "import os, sys; os.close(1); "
             f"os.execv(sys.executable, [sys.executable, {str(SCRIPT)!r}, *sys.argv[1:]])",
             *words],
            cwd=REPO_ROOT, text=True, capture_output=True, check=False, timeout=60)
        assert done.returncode == 2, (words, done.stderr)
        assert "cannot write" in done.stderr
    # A text check whose first OK line can't land doesn't spend the
    # next subset's installation on a caller who isn't there.
    harness = tmp_path / "harness.py"
    harness.write_text(
        "import importlib.util, itertools, os, sys\n"
        "from pathlib import Path\n"
        f"spec = importlib.util.spec_from_file_location('cs', {str(SCRIPT)!r})\n"
        "m = importlib.util.module_from_spec(spec); sys.modules['cs'] = m\n"
        "spec.loader.exec_module(m)\n"
        "ran = []\n"
        "m.SUBSETS = tuple(m.Subset(name=n, summary=n, projects=(), dependencies=(),\n"
        "    commands=(), scenario=lambda _b, n=n: ran.append(n)) for n in 'ab')\n"
        "counter = itertools.count()\n"
        "def mkdtemp(prefix=''):\n"
        f"    root = Path({str(tmp_path)!r}) / f'{{prefix}}{{next(counter)}}'\n"
        "    root.mkdir(); return str(root)\n"
        "m.tempfile.mkdtemp = mkdtemp\n"
        "m._sandbox = lambda _s, root: m.Sandbox(root, root, {})\n"
        "m._run_scenario = lambda box, subset: subset.scenario(box)\n"
        "os.close(1)\n"
        "code = m.main([])\n"
        "print(f'rc={code} ran={ran}', file=sys.stderr)\n",
        encoding="utf-8")
    done = subprocess.run(
        [sys.executable, str(harness)], text=True, capture_output=True,
        check=False, timeout=60)
    assert "rc=2 ran=['a']" in done.stderr, done.stderr


def test_malformed_inputs_fail_by_name_instead_of_a_traceback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    # A manifest that isn't UTF-8: the inventory can't be read, which
    # is a failed check naming the file, not a codec traceback.
    repo = tmp_path / "repo"
    (repo / "py" / "bin").mkdir(parents=True)
    (repo / "rs" / "tool").mkdir(parents=True)
    (repo / "rs" / "tool" / "Cargo.toml").write_bytes(b'name = "\xff"\n')
    (repo / "vibe-talk").mkdir()
    (repo / "vibe-talk" / "Cargo.toml").write_text("", encoding="utf-8")
    monkeypatch.setattr(module, "REPO_ROOT", repo)
    monkeypatch.setattr(module, "PY_ROOT", repo / "py")
    with pytest.raises(module.CheckError, match="Cargo.toml"):
        module.suite_commands()
    # An installed command that's empty, or isn't UTF-8, has no shebang
    # to judge; it doesn't get an IndexError either.
    empty = tmp_path / "empty"
    empty.write_bytes(b"")
    raw = tmp_path / "raw"
    raw.write_bytes(b"#!\xff\n")
    fifo = tmp_path / "fifo"
    os.mkfifo(fifo)
    for path in (empty, raw, fifo, tmp_path / "missing"):
        with pytest.raises(module.CheckError):
            module._command_shebang(path)
    good = tmp_path / "good"
    good.write_text("#!/x/python\nprint(1)\n", encoding="utf-8")
    assert module._command_shebang(good) == "#!/x/python"
    # A scenario command that prints bad bytes and fails: the check
    # reports its exit and its output, decoded with replacements.
    (tmp_path / "work").mkdir()
    box = module.Sandbox(tmp_path, tmp_path, dict(os.environ))
    with pytest.raises(module.CheckError, match="exit 3"):
        box.run([sys.executable, "-c",
                 "import sys; sys.stdout.buffer.write(b'\\xffbad'); sys.exit(3)"])
    # The namespace runner's own interpreter probe is inside the
    # failure boundary too.
    monkeypatch.setattr(module.os, "getppid", lambda: 1)

    def no_site(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.CalledProcessError(1, argv, output="", stderr="no site\n")

    monkeypatch.setattr(module.subprocess, "run", no_site)
    assert module._scenario_main("wrkslots", tmp_path) == 1
    _out, err = capfd.readouterr()
    assert "FAIL" in err and "Traceback" not in err


def test_the_runner_protocol_keeps_its_shape(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # Outside a namespace the exact caller line still refuses at 1,
    # with nothing on stdout for the parent to mistake for a verdict.
    done = _run("--run-scenario", "wrkslots", "--root", str(tmp_path))
    assert done.returncode == 1 and done.stdout == ""
    assert "not in its PID namespace" in done.stderr
    module = _load()
    monkeypatch.setattr(module.os, "getppid", lambda: 1)
    _fake_install(
        module, monkeypatch, tmp_path,
        {"a": None, "b": module.NoResultError("late"), "c": module.CheckError("broke")})
    assert module._scenario_main("a", tmp_path) == 0
    assert module._scenario_main("b", tmp_path) == 75
    assert module._scenario_main("c", tmp_path) == 1
    out, err = capfd.readouterr()
    assert out == ""
    assert "NO_RESULT: b: late" in err and "FAIL: c: broke" in err


@pytest.mark.skipif(sys.platform != "linux", reason="the case proves processes by /proc")
def test_a_real_interrupt_stops_the_command_and_the_runner(tmp_path: Path) -> None:
    # A scenario fake that raises KeyboardInterrupt in-process passes
    # whether or not any child was stopped, so this sends a real
    # SIGINT to the harness alone while a real child, in a session of
    # its own beside a child of its own, is the thing being waited on.
    # The command and the namespace runner get the case separately,
    # since they're the two waits that orphaned their children.
    command = _command_script(tmp_path)
    for mode in ("command", "runner"):
        base = tmp_path / mode
        base.mkdir()
        pidfile = base / "pids"
        marker = f"standalone-interrupt-{mode}-{os.getpid()}"
        if mode == "command":
            body = (
                "def scenario(box):\n"
                f"    box.run([sys.executable, {str(command)!r}, 'group',\n"
                f"             {str(pidfile)!r}, {marker!r}])\n"
                "install((subset('a', scenario), subset('b', lambda _b: None)),\n"
                "        run_scenario=lambda box, s: s.scenario(box))\n"
                "sys.exit(m.main(['--json']))\n")
        else:
            body = _runner_harness_body(command, "group", pidfile, marker)
        harness = _harness(base, "harness", body)
        process = subprocess.Popen(
            [sys.executable, str(harness)], text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
        pids: list[int] = []
        try:
            _wait_for(
                lambda: pidfile.exists()
                and len(pidfile.read_text(encoding="utf-8").splitlines()) == 2,
                _START_SECONDS, f"the {mode} fixture")
            pids = [int(line) for line in pidfile.read_text(encoding="utf-8").splitlines()]
            assert _proved_alive(pids[0], marker) and _proved_alive(pids[1], marker)
            process.send_signal(signal.SIGINT)
            out, err = process.communicate(timeout=_HARNESS_SECONDS)
            assert process.returncode == 130, (mode, out, err)
            document = _strict(out)
            assert isinstance(document, dict) and document["not_run"] == ["b"]
            results = document["results"]
            assert isinstance(results, list) and isinstance(results[0], dict)
            assert results[0]["status"] == "interrupted"
            assert not Path(results[0]["sandbox_root"]).exists()
            # The sandbox is gone, so nothing may still be running in it.
            _wait_for(lambda: not any(_proved_alive(pid, marker) for pid in pids),
                      _DEAD_SECONDS, f"the {mode} children dying")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=_DEAD_SECONDS)
            for pid in pids:
                _stop_proved(pid, marker)


def test_a_runner_that_took_the_interrupt_isnt_a_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # The other direction: 130 is the runner answering the interrupt,
    # and -2 is the namespace machinery dying by SIGINT first. The
    # caller shouldn't meet either as FAIL at exit 1.
    module = _load()
    for returncode in (130, -signal.SIGINT):
        _runner_install(
            module, monkeypatch, tmp_path,
            _FakeRunner(returncode, stderr="check_standalone: interrupted\n"))
        assert module.main(["--json"]) == 130, returncode
        out, err = capfd.readouterr()
        document = _strict(out)
        assert isinstance(document, dict)
        assert document["exit_code"] == 130 and document["not_run"] == ["b"]
        results = document["results"]
        assert isinstance(results, list) and isinstance(results[0], dict)
        assert results[0]["status"] == "interrupted"
        assert not Path(results[0]["sandbox_root"]).exists()
        assert "interrupted while checking a" in err and "FAIL" not in err


def test_runner_diagnostics_are_shown_once_on_the_way_to_the_document(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # The runner shows its verdict lines itself, so a raw byte arrives
    # as its escape and the literal text naming one arrives with its
    # backslash escaped. An in-process fake can't see the parent
    # escaping both again, which is why this drives the captured text
    # all the way into stderr and the document.
    module = _load()
    shown = r"root \udcff literal \u005cudcff"
    endings = [
        (75, "", f"check_standalone: NO_RESULT: a: {shown}\n", 75, "no_result"),
        (1, "some output\n", f"check_standalone: FAIL: a: {shown}\n", 1, "fail"),
    ]
    for returncode, stdout, stderr, exit_code, status in endings:
        _runner_install(module, monkeypatch, tmp_path,
                        _FakeRunner(returncode, stdout, stderr))
        assert module.main(["--json"]) == exit_code
        out, err = capfd.readouterr()
        document = _strict(out)
        assert isinstance(document, dict)
        results = document["results"]
        assert isinstance(results, list) and isinstance(results[0], dict)
        assert results[0]["status"] == status
        expected = (stdout + stderr if returncode == 75 else
                    f"a scenario in its PID namespace: exit 1\nstdout:\n{stdout}"
                    f"\nstderr:\n{stderr}")
        assert results[0]["message"] == expected
        assert shown in err and r"\u005cu005c" not in err and r"\u005cudcff literal" not in err
    # A failure that didn't come from the runner still gets shown, in
    # the message and beside it in the cleanup error.
    raw = "root \udcff literal \\udcff"
    _fake_install(module, monkeypatch, tmp_path, {"a": module.CheckError(raw)})

    def busy(_root: object, **_kwargs: object) -> None:
        raise OSError(f"busy {raw}")

    monkeypatch.setattr(module.shutil, "rmtree", busy)
    assert module.main(["--json"]) == 1
    out, err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    results = document["results"]
    assert isinstance(results, list) and isinstance(results[0], dict)
    assert results[0]["message"] == shown
    assert results[0]["cleanup_error"] == f"busy {shown}"
    assert shown in err


@pytest.mark.skipif(sys.platform != "linux", reason="the case proves processes by /proc")
def test_a_timeout_doesnt_wait_for_a_detached_pipe_holder(tmp_path: Path) -> None:
    # A descendant in a session of its own isn't in the killed group,
    # and if it holds the pipes an unbounded reap waits for it rather
    # than for the command that timed out. The proof is that the
    # check answers while the detached sleeper is still alive, which
    # says it without asserting anything about the clock. The Popen
    # wrapper only delays the harness until the fixture exists, so
    # the one-second backstop isn't racing a Python startup.
    command = _command_script(tmp_path)
    ready = (
        "started = m.subprocess.Popen\n"
        "def ready(*a, **kw):\n"
        "    process = started(*a, **kw); wait_ready(PIDFILE); return process\n"
        "m.subprocess.Popen = ready\n")
    for mode, exit_code, status in (("command", 1, "fail"), ("runner", 75, "no_result")):
        base = tmp_path / mode
        base.mkdir()
        pidfile = base / "pids"
        marker = f"standalone-timeout-{mode}-{os.getpid()}"
        if mode == "command":
            body = (
                f"PIDFILE = Path({str(pidfile)!r})\n"
                "def scenario(box):\n"
                f"    box.run([sys.executable, {str(command)!r}, 'detached',\n"
                f"             {str(pidfile)!r}, {marker!r}], timeout=1)\n"
                "install((subset('a', scenario), subset('b', lambda _b: None)),\n"
                "        run_scenario=lambda box, s: s.scenario(box))\n"
                + ready
                + "sys.exit(m.main(['--json']))\n")
        else:
            body = _runner_harness_body(
                command, "detached", pidfile, marker,
                extra=ready + "m._RUNNER_BACKSTOP_SECONDS = 1\n")
        harness = _harness(base, "harness", body)
        pids: list[int] = []
        try:
            done = subprocess.run(
                [sys.executable, str(harness)], text=True, capture_output=True,
                check=False, timeout=_HARNESS_SECONDS,
                env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
            pids = [int(line) for line in pidfile.read_text(encoding="utf-8").splitlines()]
            assert done.returncode == exit_code, (mode, done.stdout, done.stderr)
            document = _strict(done.stdout)
            assert isinstance(document, dict) and document["not_run"] == ["b"]
            results = document["results"]
            assert isinstance(results, list) and isinstance(results[0], dict)
            assert results[0]["status"] == status
            assert "timed out after 1s" in done.stderr or "1s runner backstop" in done.stderr
            # Answered, with the command dead and its detached pipe
            # holder still running: the backstop returned on its own.
            _wait_for(lambda: not _proved_alive(pids[0], marker),
                      _DEAD_SECONDS, f"the {mode} command dying")
            assert _proved_alive(pids[1], marker), mode
        finally:
            if pidfile.exists() and not pids:
                pids = [int(line) for line in
                        pidfile.read_text(encoding="utf-8").splitlines()]
            for pid in pids:
                _stop_proved(pid, marker)


def test_an_unexpected_exception_still_cleans_up(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # Cleanup shouldn't depend on the exception's family. A KeyError
    # isn't a verdict and still propagates, but the sandbox it was
    # running in doesn't stay behind unnamed.
    module = _load()
    roots: list[Path] = []

    def broken(box: object) -> None:
        roots.append(box.root)  # type: ignore[attr-defined]
        raise KeyError("x")

    _install_subsets(module, monkeypatch, tmp_path, (_subset(module, "a", broken),))
    with pytest.raises(KeyError):
        module.main(["--json"])
    _out, _err = capfd.readouterr()
    assert roots and not roots[0].exists()
    # Under --keep the finally names it instead, as the base did.
    with pytest.raises(KeyError):
        module.main(["--keep", "--json"])
    _out, err = capfd.readouterr()
    assert roots[1].is_dir() and f"kept {roots[1]}" in err
    shutil.rmtree(roots[1])
    # The installation path calls the library code whose families
    # nobody wants to bet on, and a cleanup that fails there is named
    # on stderr even though no document follows.
    def broken_install(_subset: object, root: Path) -> object:
        roots.append(root)
        raise RuntimeError("the library did something unnamed")

    monkeypatch.setattr(module, "_sandbox", broken_install)

    def busy(_root: object, **_kwargs: object) -> None:
        raise OSError("the sandbox is busy")

    monkeypatch.setattr(module.shutil, "rmtree", busy)
    with pytest.raises(RuntimeError, match="unnamed"):
        module.main(["--json"])
    _out, err = capfd.readouterr()
    assert roots[2].is_dir() and "could not remove" in err and str(roots[2]) in err


def test_the_interpreter_probe_backstop_is_no_result(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    # The interpreter probe is a probe, like the namespace one beside
    # it, so a sysconfig call that can't answer on a hot machine
    # isn't a verdict. Work that didn't finish keeps failing.
    module = _load()

    def timed_out(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        timeout = kwargs.get("timeout")
        raise subprocess.TimeoutExpired(argv, timeout if isinstance(timeout, int) else 0)

    monkeypatch.setattr(module.subprocess, "run", timed_out)
    with pytest.raises(module.NoResultError, match="60s backstop"):
        module._site_packages("/x/python")
    with pytest.raises(module.CheckError, match="timed out after 300s") as caught:
        module._run_host(["x"], "building a")
    assert not isinstance(caught.value, module.NoResultError)
    # Inside the runner it answers 75, which the parent already maps
    # to no result rather than to a failed subset.
    monkeypatch.setattr(module.os, "getppid", lambda: 1)
    assert module._scenario_main("wrkslots", tmp_path) == 75
    out, err = capfd.readouterr()
    assert out == "" and "NO_RESULT" in err and "FAIL" not in err


def test_cleanup_endings_keep_their_meaning(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
) -> None:
    module = _load()
    target = tmp_path / "elsewhere"
    target.mkdir()
    (target / "sentinel").write_text("not the sandbox\n", encoding="utf-8")
    roots: list[Path] = []

    def vanish(box: object) -> None:
        roots.append(box.root)  # type: ignore[attr-defined]
        shutil.rmtree(box.root)  # type: ignore[attr-defined]

    def replace_with_link(box: object) -> None:
        roots.append(box.root)  # type: ignore[attr-defined]
        shutil.rmtree(box.root)  # type: ignore[attr-defined]
        box.root.symlink_to(target)  # type: ignore[attr-defined]

    def replace_with_file(box: object) -> None:
        roots.append(box.root)  # type: ignore[attr-defined]
        shutil.rmtree(box.root)  # type: ignore[attr-defined]
        box.root.write_text("a file now\n", encoding="utf-8")  # type: ignore[attr-defined]

    for scenario in (vanish, replace_with_link, replace_with_file):
        _install_subsets(module, monkeypatch, tmp_path, (_subset(module, "a", scenario),))
        assert module.main(["--json"]) == 0, scenario.__name__
        out, err = capfd.readouterr()
        document = _strict(out)
        assert isinstance(document, dict)
        results = document["results"]
        assert isinstance(results, list) and isinstance(results[0], dict)
        # A sandbox that's gone isn't a cleanup error, and a link is
        # unlinked as itself rather than followed or reported in
        # rmtree's raw words.
        assert results[0]["cleanup_error"] is None and results[0]["kept"] is False
        assert "could not remove" not in err
        assert not os.path.lexists(roots[-1])
    assert (target / "sentinel").read_text(encoding="utf-8") == "not the sandbox\n"
    # --keep doesn't claim a sandbox the scenario already deleted.
    _install_subsets(module, monkeypatch, tmp_path, (_subset(module, "a", vanish),))
    assert module.main(["--keep", "--json"]) == 0
    out, err = capfd.readouterr()
    document = _strict(out)
    assert isinstance(document, dict)
    results = document["results"]
    assert isinstance(results, list) and isinstance(results[0], dict)
    assert results[0]["kept"] is False and "kept " not in err

    real_rmtree = shutil.rmtree
    # An interrupt during cleanup keeps a verdict already earned and
    # only explains the sandbox; with none earned, it's the interrupt.
    def interrupted_cleanup(_root: object, **_kwargs: object) -> None:
        raise KeyboardInterrupt

    endings = [
        (None, 130, "interrupted"),
        (module.CheckError("broke"), 1, "fail"),
        (module.NoResultError("late"), 75, "no_result"),
    ]
    for failure, exit_code, status in endings:
        _fake_install(module, monkeypatch, tmp_path, {"a": failure})
        monkeypatch.setattr(module.shutil, "rmtree", interrupted_cleanup)
        assert module.main(["--json"]) == exit_code, status
        out, err = capfd.readouterr()
        document = _strict(out)
        assert isinstance(document, dict)
        results = document["results"]
        assert isinstance(results, list) and isinstance(results[0], dict)
        assert results[0]["status"] == status
        assert results[0]["cleanup_error"] == "cleanup was interrupted"
        assert results[0]["kept"] is True and "could not remove" in err
        real_rmtree(Path(results[0]["sandbox_root"]))
