"""Required real-process end-to-end smoke test."""

from __future__ import annotations

import importlib.util
import json
import os
import shutil
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path
from types import ModuleType

import pytest

SYSTEM_GIT = Path("/usr/bin/git")


def _prefer_system_git(directory: Path) -> dict[str, str]:
    """Return the inherited environment with only Git redirected to the system executable."""

    environment = os.environ.copy()
    # Optional host wrappers may detach telemetry after their foreground Git exits. Inside the
    # PID namespace that child is adopted by the init, which must then reap a process this
    # workload never started within a grace period sized for the workload's own descendants.
    # Where there is no system Git, keep the inherited one rather than skip the check.
    if not SYSTEM_GIT.exists():
        return environment
    directory.mkdir()
    (directory / "git").symlink_to(SYSTEM_GIT)
    inherited_path = environment.get("PATH", "")
    environment["PATH"] = os.pathsep.join((str(directory), inherited_path))
    resolved_git = shutil.which("git", path=environment["PATH"])
    assert resolved_git is not None
    assert Path(resolved_git).resolve() == SYSTEM_GIT.resolve()
    assert shutil.which("python3", path=environment["PATH"]) == shutil.which(
        "python3", path=inherited_path
    )
    return environment


def test_real_process_and_git_invariants(tmp_path: Path) -> None:
    environment = _prefer_system_git(tmp_path / "system-git")
    runner = Path(__file__).with_name("e2e_stress.py")
    command = [
        sys.executable,
        str(runner),
        "--seed",
        "7",
        "--workers",
        "2",
        "--seconds",
        "0.15",
    ]
    namespace = subprocess.run(
        ["unshare", "--user", "--map-root-user", "--pid", "--fork", "--mount-proc", "true"],
        text=True,
        capture_output=True,
        check=False,
        env=environment,
    )
    if namespace.returncode == 0:
        init = Path(__file__).resolve().parents[3] / "scripts" / "pid_namespace_init.py"
        command = [
            "unshare",
            "--user",
            "--map-root-user",
            "--pid",
            "--fork",
            "--mount-proc",
            str(Path(sys.executable).resolve()),
            str(init),
            "--",
            *command,
        ]
    completed = subprocess.run(
        command,
        text=True,
        capture_output=True,
        check=False,
        timeout=600,
        env=environment,
    )

    assert completed.returncode == 0, f"{completed.stdout}\n{completed.stderr}"
    assert "wrkslots e2e passed; seed=7" in completed.stdout


# The harness's own command line (#3432 wrkslots-e2e-cli). The real
# case above is the only one that runs scenarios for real; every case
# below either refuses a line in a child process or stubs the two
# scenarios that aren't skipped, so nothing here mounts an image.

HARNESS = Path(__file__).with_name("e2e_stress.py")
_SKIPPED = ["dirty-death", "unpublished-death", "crashed-descendant",
            "concurrent-stress"]
_WORKER = (
    "--worker-project", "/x/project", "--worker-slot", "stress00",
    "--worker-agent", "codex-stress00", "--worker-result", "/x/worker-0.json",
)


def _load_harness() -> ModuleType:
    spec = importlib.util.spec_from_file_location("_wrkslots_e2e_test", HARNESS)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _harness_run(*words: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(HARNESS), *words],
        capture_output=True, text=True, timeout=60,
    )


@pytest.mark.parametrize("word", ["-h", "--help"])
def test_e2e_help_runs_nothing(word: str) -> None:
    done = _harness_run(word)
    assert done.returncode == 0, done.stderr
    assert done.stderr == ""
    assert "86400" in done.stdout
    assert "Exit codes:" in done.stdout
    assert not done.stdout.startswith("wrkslots e2e passed")


@pytest.mark.parametrize(
    ("words", "message"),
    [
        (("--worker-slot", "s"), "the worker line needs --worker-project"),
        (("--worker-agent", "a"), "the worker line needs --worker-project"),
        (("--worker-result", "/x/r.json"), "the worker line needs --worker-project"),
        (("--worker-project", "/x/p"), "the worker line needs --worker-slot"),
        ((*_WORKER, "--seed", "9"), "--seed isn't part of the worker line"),
        ((*_WORKER, "--workers", "0"), "--workers isn't part of the worker line"),
        ((*_WORKER, "--keep"), "--keep isn't part of the worker line"),
        ((*_WORKER, "--seconds", "-3"), "--seconds may not be negative"),
        ((*_WORKER, "--seconds", "nan"), "--seconds must be a plain decimal"),
        (("--worker-project", "", "--worker-slot", "s", "--worker-agent", "a",
          "--worker-result", "/x/r.json"), "--worker-project needs a value that isn't empty"),
        (("--worker-project", "/x/p", "--worker-slot", "s", "--worker-agent", "a",
          "--worker-result", "/"), "--worker-result needs a file name"),
        (("--worker-project", "/x/p", "--worker-slot", "s", "--worker-agent", "a",
          "--worker-result", "."), "--worker-result needs a file name"),
        (("--seconds", "nan"), "--seconds must be a plain decimal"),
        (("--seconds", "inf"), "--seconds must be a plain decimal"),
        (("--seconds", "1e999"), "--seconds may be at most 86400"),
        (("--seconds", "86400.1"), "--seconds may be at most 86400"),
        (("--seconds", "-1"), "--seconds may not be negative"),
        (("--seconds", "1_0"), "--seconds must be a plain decimal"),
        (("--seconds", ".5"), "--seconds must be a plain decimal"),
        (("--seconds", "+1"), "--seconds must be a plain decimal"),
        (("--workers", "0"), "--workers must be positive"),
        (("--workers", "257"), "--workers may be at most 256"),
        (("--workers", "١"), "--workers must be plain decimal digits"),
        (("--seed", " 7 "), "--seed must be plain decimal digits"),
        (("--seed", "9223372036854775808"), "--seed is outside the signed 64-bit range"),
        (("--seed", "9" * 5000), "--seed is outside the signed 64-bit range"),
        (("--sec", "1"), "doesn't take '--sec'"),
        (("--seed", "1", "--seed=2"), "--seed was given more than once"),
        (("--keep", "--keep"), "--keep was given more than once"),
        (("--json", "--json"), "--json was given more than once"),
        (("--help", "extra"), "help takes no other arguments"),
        (("extra",), "doesn't take 'extra'"),
        (("--",), "doesn't take '--'"),
        (("--seed",), "--seed needs a value"),
        (("--keep=1",), "--keep takes no value"),
        (("--json=yes",), "--json takes no value"),
        (("--seed=",), "--seed must be plain decimal digits"),
    ],
)
def test_e2e_refuses_a_line_it_doesnt_take(words: tuple[str, ...], message: str) -> None:
    done = _harness_run(*words)
    assert done.returncode == 2, (done.stdout, done.stderr)
    assert message in done.stderr
    assert "Traceback" not in done.stderr
    if "--json" not in words:
        assert done.stdout == ""


def test_e2e_defaults_bounds_and_the_worker_seconds_spelling() -> None:
    harness = _load_harness()
    options = harness._parse([])
    assert (options.seed, options.workers, options.seconds, options.keep) == (1, 4, 20.0, False)
    assert harness._parse(["--seed=-5", "--workers", "256", "--seconds", "86400"]).seed == -5
    # Leading zeros aren't digits of the value, however many arrive.
    assert harness._parse(["--seed", "0" * 5000 + "7"]).seed == 7
    assert harness._parse(["--seconds", "0"]).seconds == 0.0
    # The parent hands a worker str(seconds), so every spelling that
    # produces has to come back as the same float.
    for seconds in (0.15, 20.0, 1e-05, 1e-300, 86399.5):
        worker = harness._parse([*_WORKER, "--seconds", str(seconds)])
        assert worker.seconds == seconds
        assert worker.worker is not None


def test_e2e_json_refusal_needs_an_exact_flag() -> None:
    done = _harness_run("--bogus", "--json")
    assert done.returncode == 2
    document = json.loads(done.stdout)
    assert document["schema"] == "wrkslots-e2e-error/v1"
    assert document["exit_code"] == 2
    assert "doesn't take '--bogus'" in document["message"]
    # A --json handed to --worker-slot as its value isn't a flag.
    swallowed = _harness_run("--worker-slot", "--json")
    assert swallowed.returncode == 2
    assert swallowed.stdout == ""
    assert "the worker line needs" in swallowed.stderr


def _stub_suite(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    happy: Callable[[Path, object], None] | None = None,
    forgotten: Callable[[Path, object], None] | None = None,
) -> tuple[ModuleType, Path, list[Path]]:
    harness = _load_harness()
    root = tmp_path / "wrkslots-e2e-7-stub"
    root.mkdir(parents=True)
    detached: list[Path] = []
    monkeypatch.setattr(harness, "_temporary_root", lambda seed: root)
    monkeypatch.setattr(harness, "_happy_path", happy or (lambda base, trace: None))
    monkeypatch.setattr(
        harness, "_forgotten_clean", forgotten or (lambda base, trace: None)
    )
    def detach(project: Path, trace: object) -> list[str]:
        detached.append(project)
        return []

    monkeypatch.setattr(harness, "_detach_project_images", detach)
    monkeypatch.setattr(harness, "_mount_points_under", lambda root: [])
    return harness, root, detached


def _with_project(base: Path, trace: object) -> None:
    (base / "project").mkdir(parents=True, exist_ok=True)


def test_e2e_text_pass_is_unchanged_and_the_root_goes(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, detached = _stub_suite(monkeypatch, tmp_path, happy=_with_project)
    assert harness.main(["--seed", "7", "--workers", "2", "--seconds", "0.15"]) == 0
    assert capfd.readouterr().out == "wrkslots e2e passed; seed=7\n"
    assert not root.exists()
    assert detached == [root / "happy" / "project"]


def test_e2e_json_names_what_ran_and_what_was_skipped(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(monkeypatch, tmp_path)
    assert harness.main(["--seed=7", "--workers=2", "--seconds", "0.15", "--keep", "--json"]) == 0
    assert json.loads(capfd.readouterr().out) == {
        "schema": "wrkslots-e2e/v1",
        "ok": True,
        "exit_code": 0,
        "seed": 7,
        "workers": 2,
        "seconds": 0.15,
        "passed": ["happy", "forgotten-clean"],
        "skipped": ["dirty-death", "unpublished-death", "crashed-descendant",
                    "concurrent-stress"],
        "not_run": [],
        "failures": [],
        "root": str(root),
        "retained": True,
    }
    trace = [json.loads(line) for line in (root / "trace.jsonl").read_text().splitlines()]
    assert trace[0]["event"] == "suite-start"
    assert trace[-1]["event"] == "suite-pass"


def test_e2e_failure_retains_the_root_in_both_spellings(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    def fail(base: Path, trace: object) -> None:
        _with_project(base, trace)
        raise RuntimeError("slot never landed")

    harness, root, detached = _stub_suite(monkeypatch, tmp_path, happy=fail)
    assert harness.main(["--seed", "7"]) == 1
    captured = capfd.readouterr()
    assert captured.out == ""
    assert captured.err == (
        f"wrkslots e2e FAILED; seed=7 retained={root}:\n- happy: slot never landed\n"
    )
    assert root.is_dir()
    assert detached == [root / "happy" / "project"]
    assert harness.main(["--seed", "7", "--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert document["ok"] is False
    assert document["failures"] == ["happy: slot never landed"]
    assert document["passed"] == ["forgotten-clean"]
    assert document["retained"] is True


def test_e2e_teardown_trouble_is_a_failure_not_a_traceback(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(monkeypatch, tmp_path, happy=_with_project)

    def explode(project: Path, trace: object) -> list[str]:
        raise OSError("unmount census timed out")

    monkeypatch.setattr(harness, "_detach_project_images", explode)
    monkeypatch.setattr(harness, "_mount_points_under", lambda root: [str(root / "happy")])
    assert harness.main(["--seed", "7", "--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert document["failures"] == [
        "teardown happy: unmount census timed out",
        f"teardown: mounts remain under scratch root: {root / 'happy'}",
    ]
    assert root.is_dir()


def test_e2e_interrupt_still_detaches_and_is_130(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    def interrupted(base: Path, trace: object) -> None:
        _with_project(base, trace)
        raise KeyboardInterrupt

    harness, root, detached = _stub_suite(monkeypatch, tmp_path, happy=interrupted)
    assert harness.main(["--seed", "7", "--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["exit_code"] == 130
    assert document["failures"] == ["happy: interrupted"]
    # The roster doesn't depend on where the interrupt landed: the
    # skipped policy is known up front, and the runnable scenario
    # the suite never started is named rather than absent.
    assert document["passed"] == []
    assert document["skipped"] == _SKIPPED
    assert document["not_run"] == ["forgotten-clean"]
    assert detached == [root / "happy" / "project"]
    assert root.is_dir()


def test_e2e_a_teardown_interrupt_still_detaches_the_rest(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(
        monkeypatch, tmp_path, happy=_with_project, forgotten=_with_project
    )
    calls: list[str] = []

    def interrupt_first(project: Path, trace: object) -> list[str]:
        calls.append(project.parent.name)
        if project.parent.name == "forgotten":  # sorted, so this runs first
            raise KeyboardInterrupt
        return []

    monkeypatch.setattr(harness, "_detach_project_images", interrupt_first)
    monkeypatch.setattr(
        harness, "_mount_points_under",
        lambda root: [str(root / "forgotten" / "project")],
    )
    assert harness.main(["--json"]) == 130
    # The second project's detach is the assertion that matters, and
    # the mount check judges what the interrupted one left rather
    # than teardown retrying a hung unmount.
    assert calls == ["forgotten", "happy"]
    document = json.loads(capfd.readouterr().out)
    assert document["passed"] == ["happy", "forgotten-clean"]
    assert document["skipped"] == _SKIPPED
    assert document["not_run"] == []
    assert document["failures"] == [
        "teardown forgotten: interrupted",
        f"teardown: mounts remain under scratch root: {root / 'forgotten' / 'project'}",
    ]
    assert root.is_dir()


def test_e2e_every_teardown_step_answers_for_its_own_interrupt(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(
        monkeypatch, tmp_path, happy=_with_project, forgotten=_with_project
    )
    calls: list[str] = []

    def interrupt_always(project: Path, trace: object) -> list[str]:
        calls.append(project.parent.name)
        raise KeyboardInterrupt

    monkeypatch.setattr(harness, "_detach_project_images", interrupt_always)
    monkeypatch.setattr(
        harness, "_mount_points_under",
        lambda root: (_ for _ in ()).throw(KeyboardInterrupt()),
    )
    # A second and third interrupt meet the same answer as the first:
    # each step is named, and the suite document still comes back.
    assert harness.main(["--json"]) == 130
    assert calls == ["forgotten", "happy"]
    document = json.loads(capfd.readouterr().out)
    assert document["schema"] == "wrkslots-e2e/v1"
    assert document["root"] == str(root)
    assert document["passed"] == ["happy", "forgotten-clean"]
    assert document["skipped"] == _SKIPPED
    assert document["failures"] == [
        "teardown forgotten: interrupted",
        "teardown happy: interrupted",
        "teardown: mount check interrupted",
    ]
    assert root.is_dir()


def test_e2e_an_interrupt_in_the_removal_still_answers_with_the_document(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(monkeypatch, tmp_path, happy=_with_project)
    monkeypatch.setattr(
        harness.shutil, "rmtree",
        lambda path: (_ for _ in ()).throw(KeyboardInterrupt()),
    )
    assert harness.main(["--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["schema"] == "wrkslots-e2e/v1"
    assert document["root"] == str(root)
    assert document["passed"] == ["happy", "forgotten-clean"]
    assert document["skipped"] == _SKIPPED
    assert document["not_run"] == []
    assert document["failures"] == [f"teardown: interrupted while removing {root}"]
    assert document["retained"] is True


def test_e2e_teardown_proves_nothing_by_staying_silent(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    # A root teardown can't list still gets its mount check, and a
    # mount table that isn't UTF-8 is a named failure, not a
    # traceback past the suite.
    harness = _load_harness()
    unlistable = tmp_path / "not-a-dir"
    unlistable.write_text("x")
    monkeypatch.setattr(harness, "_mount_points_under", lambda root: [str(root / "happy")])
    failures, interrupted = harness._teardown(unlistable, harness.Trace(tmp_path / "t", 1))
    assert interrupted is False
    assert "cannot list" in failures[0]
    assert "mounts remain" in failures[1]
    harness, root, _ = _stub_suite(monkeypatch, tmp_path, happy=_with_project)

    def not_utf8(root: Path) -> list[str]:
        raise UnicodeDecodeError("utf-8", b"\xff", 0, 1, "invalid start byte")

    monkeypatch.setattr(harness, "_mount_points_under", not_utf8)
    assert harness.main(["--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert "cannot check mounts" in document["failures"][0]
    assert root.is_dir()


def test_e2e_a_root_it_cant_make_or_remove_is_exit_1(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(monkeypatch, tmp_path)
    monkeypatch.setattr(
        harness, "_temporary_root",
        lambda seed: (_ for _ in ()).throw(OSError("no space left")),
    )
    assert harness.main(["--json"]) == 1
    assert json.loads(capfd.readouterr().out)["exit_code"] == 1
    monkeypatch.setattr(harness, "_temporary_root", lambda seed: root)
    monkeypatch.setattr(
        harness.shutil, "rmtree",
        lambda path: (_ for _ in ()).throw(OSError("device busy")),
    )
    assert harness.main(["--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert document["failures"] == [f"teardown: cannot remove {root}: device busy"]
    assert document["retained"] is True


def _detach_with_a_fake_slotimage(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    code: str,
    mounts: Callable[[Path], list[str]],
    sleeps: list[float] | None = None,
) -> tuple[ModuleType, Path, list[str]]:
    """The real helper and its real snippet, over a fake slotimage.

    The snippet is a child process, so stubbing the helper whole
    wouldn't pin what it reports. The fake answers an image nobody
    holds unless the case says otherwise, and nothing mounts.
    """
    harness = _load_harness()
    fake = tmp_path / "fake"
    (fake / "wrkslots").mkdir(parents=True)
    (fake / "wrkslots" / "__init__.py").write_text("")
    (fake / "wrkslots" / "slotimage.py").write_text(
        "def still_attached(image):\n    return ()\n"
        "def fuse_servers(image):\n    return []\n" + code
    )
    project = tmp_path / "project"
    (project / "worktrees/slot-images/agent/s1").mkdir(parents=True)
    monkeypatch.setattr(
        harness, "_environment",
        lambda: {**os.environ, "PYTHONPATH": str(fake),
                 "PYTHONDONTWRITEBYTECODE": "1"},
    )
    monkeypatch.setattr(harness, "_mount_points_under", mounts)

    def sleep(seconds: float) -> None:
        if sleeps is not None:
            sleeps.append(seconds)

    monkeypatch.setattr(harness.time, "sleep", sleep)
    problems: list[str] = harness._detach_project_images(
        project, harness.Trace(tmp_path / "trace.jsonl", 1)
    )
    return harness, project, problems


def test_e2e_a_failed_unmount_survives_a_clean_mount_table(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # The snippet catches each image's exception itself, so this is
    # the real shape of an unmount that raises. A clean-looking
    # table used to erase it, and a passing suite then deleted the
    # image the snippet had just said it couldn't release.
    harness, project, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path,
        "def unmount(image, mount):\n"
        "    raise RuntimeError(f'ImageError: {mount} is still mounted')\n",
        lambda root: [],
    )
    assert problems == [
        f"agent/s1: slot.img: ImageError: {project / 'worktrees/slots/s1'}"
        " is still mounted",
        f"agent/s1: state.img: ImageError: "
        f"{project / 'worktrees/slot-images/agent/s1/state'} is still mounted",
    ]
    # A verdict the helper can't read isn't a clean one either,
    # whichever way the snippet exited.
    monkeypatch.setattr(
        harness, "_run",
        lambda *a, **k: subprocess.CompletedProcess(
            [], 1, stdout="agent/s1: slot.img: ImageError", stderr=""),
    )
    trace = harness.Trace(tmp_path / "trace.jsonl", 1)
    assert harness._detach_project_images(project, trace) == [
        "detach snippet: agent/s1: slot.img: ImageError"
    ]
    monkeypatch.setattr(
        harness, "_run",
        lambda *a, **k: subprocess.CompletedProcess([], 0, stdout="", stderr=""),
    )
    assert harness._detach_project_images(project, trace) == [
        "detach snippet: no verdict, exit 0"
    ]


def test_e2e_a_residual_device_is_a_problem_and_the_retries_cant_hide_it(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    _, _, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path / "clean",
        "def unmount(image, mount):\n"
        "    return ['/dev/loop42 (7:42)'] if image.name == 'slot.img' else []\n",
        lambda root: [],
    )
    assert problems == [
        "agent/s1: slot.img: loop devices still hold it: /dev/loop42 (7:42)"
    ]
    # The state image clears on the second attempt, while the slot
    # image reads as absent by then and only the device check can
    # see what the first attempt reported.
    looks: list[int] = []

    def mounts_then_clean(root: Path) -> list[str]:
        looks.append(1)
        return [str(root / "worktrees/slots/s1")] if len(looks) == 1 else []

    _, _, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path / "retried",
        "from collections import namedtuple\n"
        "from pathlib import Path\n"
        "_counter = Path(__file__).with_name('attempts')\n"
        "_attempt = int(_counter.read_text()) if _counter.exists() else 0\n"
        "_counter.write_text(str(_attempt + 1))\n"
        "def unmount(image, mount):\n"
        "    if _attempt == 0 and image.name == 'slot.img':\n"
        "        return ['/dev/loop42 (7:42)']\n"
        "    if _attempt == 0:\n"
        "        raise RuntimeError('state image busy')\n"
        "    return []\n"
        "def still_attached(image):\n"
        "    if image.name == 'slot.img':\n"
        "        return (namedtuple('E', 'label')('/dev/loop42 (7:42)'),)\n"
        "    return ()\n",
        mounts_then_clean,
    )
    assert problems == [
        "agent/s1: slot.img: loop devices still hold it: /dev/loop42 (7:42)"
    ]
    # The clean table no longer ends it at the second look: the
    # residual that survived the mounts keeps the rest of the attempts.
    assert len(looks) == 6


def test_e2e_a_residual_over_a_clean_table_gets_its_attempts(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # Slotimage waits for a released device to clear only outside a
    # coordinator box, and its relocate gives the same question five
    # seconds because the detach is asynchronous. A clean table used
    # to end the attempts at once here, so a device that hadn't
    # finished detaching failed a teardown that had worked.
    looks: list[int] = []
    sleeps: list[float] = []

    def clean(root: Path) -> list[str]:
        looks.append(1)
        return []

    # The device clears for the second attempt and the server's
    # reader closes before the third, so neither stands at the end.
    _, _, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path / "clears",
        "from collections import namedtuple\n"
        "from pathlib import Path\n"
        "_counter = Path(__file__).with_name('attempts')\n"
        "_attempt = int(_counter.read_text()) if _counter.exists() else 0\n"
        "_counter.write_text(str(_attempt + 1))\n"
        "def unmount(image, mount):\n"
        "    if _attempt == 0 and image.name == 'slot.img':\n"
        "        return ['/dev/loop42 (7:42)']\n"
        "    return []\n"
        "def still_attached(image):\n"
        "    if _attempt == 0 and image.name == 'slot.img':\n"
        "        return (namedtuple('E', 'label')('/dev/loop42 (7:42)'),)\n"
        "    return ()\n"
        "def fuse_servers(image):\n"
        "    return [4242] if _attempt < 2 and image.name == 'state.img' else []\n",
        clean,
        sleeps,
    )
    assert problems == []
    assert len(looks) == 3
    assert sleeps == [2, 2]
    # A failed unmount beside the residual keeps stopping where it
    # stopped. Some of those failures arrive only after unmount has
    # already waited two minutes for a server, and running that five
    # more times isn't obviously a win.
    looks.clear()
    sleeps.clear()
    _, _, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path / "failed",
        "def unmount(image, mount):\n"
        "    if image.name == 'state.img':\n"
        "        raise RuntimeError('state image busy')\n"
        "    return ['/dev/loop42 (7:42)']\n",
        clean,
        sleeps,
    )
    assert problems == [
        "agent/s1: state.img: state image busy",
        "agent/s1: slot.img: loop devices still hold it: /dev/loop42 (7:42)",
    ]
    assert len(looks) == 1
    assert sleeps == []


def test_e2e_detach_names_what_still_holds_an_absent_image(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # unmount answers [] for an image that isn't mounted there, so
    # a device or a lazily detached fuse2fs an earlier detach left
    # holding the file needs its own question. Ones that stay held
    # through every attempt are still the failure they were.
    looks: list[int] = []
    sleeps: list[float] = []

    def clean(root: Path) -> list[str]:
        looks.append(1)
        return []

    _, _, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path / "linger",
        "from collections import namedtuple\n"
        "def unmount(image, mount):\n"
        "    return []\n"
        "def still_attached(image):\n"
        "    if image.name == 'slot.img':\n"
        "        return (namedtuple('E', 'label')('/dev/loop7 (7:7)'),)\n"
        "    return ()\n"
        "def fuse_servers(image):\n"
        "    return [4242] if image.name == 'state.img' else []\n",
        clean,
        sleeps,
    )
    assert problems == [
        "agent/s1: slot.img: loop devices still hold it: /dev/loop7 (7:7)",
        "agent/s1: state.img: fuse2fs processes still serve it: 4242",
    ]
    assert len(looks) == 6
    assert sleeps == [2, 2, 2, 2, 2]
    # Mounts the snippet calls clean still get reported after the
    # attempts, and so does a project with no images to detach.
    _, project, problems = _detach_with_a_fake_slotimage(
        monkeypatch, tmp_path / "stuck",
        "def unmount(image, mount):\n    return []\n",
        lambda root: [str(root / "worktrees/slots/s1")],
    )
    assert problems == [
        f"mounts remain under the project: {project / 'worktrees/slots/s1'}"
    ]
    harness = _load_harness()
    bare = tmp_path / "bare"
    bare.mkdir()
    monkeypatch.setattr(
        harness, "_mount_points_under", lambda root: [str(root / "worktrees/slots/s1")]
    )
    assert harness._detach_project_images(bare, harness.Trace(tmp_path / "t", 1))


def test_e2e_the_worker_line_reaches_the_worker_exactly(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    harness = _load_harness()
    calls: list[tuple[object, ...]] = []

    def worker(*args: object) -> int:
        calls.append(args)
        return 0

    monkeypatch.setattr(harness, "_worker", worker)
    assert harness.main([*_WORKER, "--seconds", "0.15"]) == 0
    assert calls == [(
        Path("/x/project"), "stress00", "codex-stress00", 0.15,
        Path("/x/worker-0.json"),
    )]


def test_e2e_a_worker_that_never_got_the_go_still_writes_its_result(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    harness = _load_harness()
    project = tmp_path / "project"
    project.mkdir()
    result = tmp_path / "worker-0.json"
    ticks = iter([0.0, 31.0])
    monkeypatch.setattr(harness.time, "monotonic", lambda: next(ticks))
    assert harness._worker(project, "stress00", "codex-stress00", 0.15, result) == 1
    document = json.loads(result.read_text())
    assert document["ok"] is False
    assert "start barrier timed out" in document["error"]


def test_e2e_the_roster_and_teardown_survive_a_trace_interrupt(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    # A note between scenarios used to raise straight to main(),
    # which skipped teardown and answered with a bare document.
    harness, root, detached = _stub_suite(monkeypatch, tmp_path, happy=_with_project)
    original = harness.Trace.add

    def interrupt_on_pass(self: object, event: str, **fields: object) -> None:
        if event == "scenario-pass":
            raise KeyboardInterrupt
        original(self, event, **fields)

    monkeypatch.setattr(harness.Trace, "add", interrupt_on_pass)
    assert harness.main(["--json"]) == 130
    assert detached == [root / "happy" / "project"]
    document = json.loads(capfd.readouterr().out)
    assert document["passed"] == ["happy"]
    assert document["skipped"] == _SKIPPED
    assert document["not_run"] == ["forgotten-clean"]
    assert document["failures"] == ["suite: interrupted"]
    # The other runnable position: everything started, so not_run is
    # empty and the interrupted scenario is in the failure lines.
    monkeypatch.undo()

    def interrupted(base: Path, trace: object) -> None:
        _with_project(base, trace)
        raise KeyboardInterrupt

    harness, root, _ = _stub_suite(
        monkeypatch, tmp_path / "second", happy=_with_project, forgotten=interrupted
    )
    assert harness.main(["--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["passed"] == ["happy"]
    assert document["skipped"] == _SKIPPED
    assert document["not_run"] == []
    assert document["failures"] == ["forgotten-clean: interrupted"]


def test_e2e_a_late_trace_failure_doesnt_lose_its_root(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness, root, _ = _stub_suite(monkeypatch, tmp_path)
    original = harness.Trace.add

    def full_on_pass(self: object, event: str, **fields: object) -> None:
        if event == "suite-pass":
            raise OSError("no space left")
        original(self, event, **fields)

    monkeypatch.setattr(harness.Trace, "add", full_on_pass)
    assert harness.main(["--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert document["retained"] is True
    assert root.is_dir()


@pytest.mark.parametrize("words", [("--keep", "--json"), ("--keep",)])
def test_e2e_a_kept_pass_it_cant_write_still_names_the_root(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, words: tuple[str, ...]
) -> None:
    harness, root, _ = _stub_suite(monkeypatch, tmp_path)
    errors = tmp_path / "stderr"
    saved = (os.dup(1), os.dup(2))
    full = os.open("/dev/full", os.O_WRONLY)
    err = os.open(errors, os.O_WRONLY | os.O_CREAT | os.O_TRUNC)
    os.dup2(full, 1)
    os.dup2(err, 2)
    try:
        code = harness.main(list(words))
    finally:
        os.dup2(saved[0], 1)
        os.dup2(saved[1], 2)
        for descriptor in (full, err, *saved):
            os.close(descriptor)
    assert code == 2
    assert f"retained={root}" in errors.read_text()
    assert root.is_dir()


def test_e2e_a_direct_worker_with_a_nameless_result_is_one_line(
    tmp_path: Path, capfd: pytest.CaptureFixture[str]
) -> None:
    harness = _load_harness()
    assert harness._worker(tmp_path, "s", "a", 0.1, Path("/")) == 1
    assert "cannot write the worker result /" in capfd.readouterr().err


def test_e2e_unwritable_stdout_refuses_before_the_suite(tmp_path: Path) -> None:
    # A real suite mounts images and runs for minutes, so finishing
    # inside the timeout with an empty temp dir is the evidence that
    # stdout was judged before anything was made.
    descriptor = os.open(HARNESS, os.O_RDONLY)
    try:
        done = subprocess.run(
            [sys.executable, str(HARNESS)],
            stdout=descriptor, stderr=subprocess.PIPE, text=True, timeout=30,
            env={**os.environ, "TMPDIR": str(tmp_path)},
        )
    finally:
        os.close(descriptor)
    assert done.returncode == 2
    assert "cannot write the answer to stdout" in done.stderr
    assert list(tmp_path.iterdir()) == []
