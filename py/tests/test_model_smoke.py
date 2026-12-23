"""The model smoke probe (#3100), driven over fake binaries only.

Nothing here spends a model turn: every case names a script the case
wrote, or a binary that doesn't exist.
"""
from __future__ import annotations

import importlib.util
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path
from types import ModuleType
from typing import cast

import pytest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/model_smoke.py"


def _load() -> ModuleType:
    spec = importlib.util.spec_from_file_location("model_smoke", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # dataclasses look their module up there
    spec.loader.exec_module(module)
    return module


ms = _load()


def _strict(text: str) -> object:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")
    parsed = json.loads(text, parse_constant=refuse)
    text.encode("utf-8")  # a lone surrogate can't
    return parsed


def _fake(tmp_path: Path, body: str, name: str = "muse") -> Path:
    fake = tmp_path / name
    fake.write_text(f"#!{sys.executable}\n" + body)
    fake.chmod(0o755)
    return fake


def _run(*args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    environ = dict(os.environ)
    environ.pop("AGENTCTL_MUSE_BIN", None)
    environ.update(env or {})
    return subprocess.run([sys.executable, str(SCRIPT), *args],
                          capture_output=True, text=True, env=environ)


def _rows(text: str) -> list[dict[str, object]]:
    return cast("list[dict[str, object]]", _strict(text))


def _document(text: str) -> dict[str, object]:
    return cast("dict[str, object]", _strict(text))


def _wait_for(path: Path) -> str:
    """A fake's ready file, waited for as an event rather than slept on."""
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if path.exists() and path.read_text():
            return path.read_text()
        time.sleep(0.02)
    raise AssertionError(f"the fake never wrote {path.name}")


def _dead(pid: int) -> bool:
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            os.kill(pid, 0)
        except (ProcessLookupError, PermissionError):
            return True
        time.sleep(0.05)
    return False


def _reap(*pids: int) -> None:
    for pid in pids:
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass


# Answers the sum for every model, lists two, and records each probe it
# was asked for beside itself, so a case can prove nothing was spent.
_COUNTING = """
import pathlib, sys
if "--list-models" in sys.argv:
    print("live"); print("dead")
else:
    here = pathlib.Path(__file__).parent
    (here / "probes").write_text((here / "probes").read_text() + "x"
                                 if (here / "probes").exists() else "x")
    model = sys.argv[sys.argv.index("--model") + 1]
    if model == "dead":
        print("gateway exploded", file=sys.stderr); sys.exit(3)
    print("42")
"""


def test_smoke_sum_words(tmp_path: Path) -> None:
    fake = tmp_path / "muse"
    fake.write_text('#!/bin/sh\ncase "$*" in *list*) echo live;; *dead*) echo nope; exit 1;; *) echo 42;; esac\n')
    fake.chmod(0o755)
    done = subprocess.run([sys.executable, str(ROOT / "scripts/model_smoke.py"),
        "--binary", str(fake), "live", "dead"], capture_output=True, text=True)
    rows = json.loads(done.stdout)
    assert [r["ok"] for r in rows] == [True, False]
    assert rows[0]["words_in"] > 0 and rows[0]["words_out"] == 1


def test_the_array_stays_and_json_names_the_document(tmp_path: Path) -> None:
    """The bare array is the shape the rescue plan reads, so it doesn't
    move; --json names it, and a failed model's stderr finally reaches
    the row instead of an empty detail."""
    fake = _fake(tmp_path, _COUNTING)
    done = _run("--binary", str(fake), "live", "dead")
    assert done.returncode == 0 and done.stderr == ""
    rows = _rows(done.stdout)
    assert [list(row) for row in rows] == [
        ["model", "ok", "seconds", "words_in", "words_out", "exit", "detail"]] * 2
    assert rows[0]["ok"] is True and rows[0]["detail"] == "42"
    assert rows[1] == {**rows[1], "model": "dead", "ok": False, "words_in": 8,
                       "words_out": 0, "exit": 3, "detail": "gateway exploded"}
    done = _run("--json", "--binary", str(fake), "live", "dead")
    assert done.returncode == 0
    document = _document(done.stdout)
    assert document["schema"] == "model-smoke/v1" and document["ok"] is True
    named = cast("list[dict[str, object]]", document["models"])
    assert [{k: v for k, v in row.items() if k != "seconds"} for row in named] == \
        [{k: v for k, v in row.items() if k != "seconds"} for row in rows]
    # No model working is exit 1 in both spellings, with the rows whole.
    for args in ((), ("--json",)):
        done = _run(*args, "--binary", str(fake), "dead")
        assert done.returncode == 1
    # The catalogue works the same way, and listing spends no probe of
    # its own: two models, two probes.
    (tmp_path / "probes").unlink()
    done = _run("--json", "--binary", str(fake))
    assert done.returncode == 0 and (tmp_path / "probes").read_text() == "xx"


def test_a_refusal_answers_json_and_abbreviations_wait_for_the_parse(
        tmp_path: Path) -> None:
    fake = _fake(tmp_path, _COUNTING)
    done = _run("--json", "--binary", str(fake), "--bogus")
    assert done.returncode == 2
    document = _document(done.stdout)
    assert document["schema"] == "model-smoke-error/v1"
    assert document["exit_code"] == 2
    assert str(document["message"]) in done.stderr and "usage:" in done.stderr
    # Only the exact flag before -- earns a document for a line the
    # parser refused, wherever the bad word sits; an inline value and a
    # model named --json aren't the flag.
    for args in (("--jso", "--bogus"), ("--bogus", "--jso"),
                 ("--jso", "--timeout", "x"), ("--timeout", "x", "--jso"),
                 ("--jso=1",), ("--json=1",), ("--binary=--json", "--bogus")):
        done = _run(*args)
        assert done.returncode == 2 and done.stdout == "", args
    # A finished parse keeps the flag it parsed, abbreviation included,
    # for the checks that run after it.
    for later in (("--jso", "--timeout=nan", "m"), ("--jso", "--binary="),
                 ("--jso", "--binary", str(fake), "a", "a"),
                 ("--jso", "--binary", "/no/such/muse")):
        done = _run(*later)
        assert done.returncode == 2, (later, done.stderr)
        assert _document(done.stdout)["schema"] == "model-smoke-error/v1", later
        assert "Traceback" not in done.stderr
    # -- ends the flags, so a model may carry a leading dash.
    done = _run("--binary", str(fake), "--", "--json")
    assert done.returncode == 0 and _rows(done.stdout)[0]["model"] == "--json"
    done = _run("--binary", str(fake), "--", "--odd-model")
    assert done.returncode == 0 and _rows(done.stdout)[0]["model"] == "--odd-model"
    # A very long bad word doesn't choose how long the refusal is.
    done = _run("--json", "--" + "x" * 100_000)
    assert done.returncode == 2 and len(done.stdout) < 1000
    assert len(done.stderr) < 2000


def test_a_bad_line_spends_nothing(tmp_path: Path) -> None:
    """A NaN timeout traced back, zero and negative ones timed every
    model out at once, and a duplicate model bought the same turn
    twice. The line is judged whole before anything spends."""
    fake = _fake(tmp_path, _COUNTING)
    for args in (("--timeout=nan", "m"), ("--timeout=inf", "m"),
                 ("--timeout=-1", "m"), ("--timeout=0", "m"),
                 ("--timeout=1e999", "m"), ("--binary=", "m"),
                 ("--binary", str(fake), ""), ("--binary", str(fake), "  "),
                 ("--binary", str(fake), "a", "b", "a"),
                 ("--binary", "~nosuchuser999/muse", "m")):
        done = _run("--json", *args)
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        assert _document(done.stdout)["schema"] == "model-smoke-error/v1"
        assert "Traceback" not in done.stderr
    assert not (tmp_path / "probes").exists()
    # A huge finite timeout is a real one: the child answers at once,
    # and no wait overflows on its way there.
    done = _run("--binary", str(fake), "--timeout=1e308", "live")
    assert done.returncode == 0 and _rows(done.stdout)[0]["ok"] is True
    # An empty environment binary reads as unset, the way timers export
    # blanks they never meant; a named one is honoured. The empty case
    # names no binary at all and puts the counting fake on PATH as
    # `muse`, since passing --binary beside it would prove nothing
    # about the variable: honouring the blank would spawn "" instead.
    done = _run("live", env={"AGENTCTL_MUSE_BIN": str(fake)})
    assert done.returncode == 0
    (tmp_path / "probes").unlink()
    done = _run("live", env={"AGENTCTL_MUSE_BIN": "",
                             "PATH": str(tmp_path)})
    assert done.returncode == 0 and _rows(done.stdout)[0]["ok"] is True
    assert (tmp_path / "probes").read_text() == "x"
    # A home that doesn't exist is blamed on whatever named it, not
    # always on a flag the caller may never have passed.
    done = _run("--json", "m",
                env={"AGENTCTL_MUSE_BIN": "~nosuchuser999/muse"})
    assert done.returncode == 2
    assert "$AGENTCTL_MUSE_BIN" in str(_document(done.stdout)["message"])
    done = _run("--json", "--binary", "~nosuchuser999/muse", "m")
    assert "--binary" in str(_document(done.stdout)["message"])


def test_the_catalogue_refuses_rather_than_tracing_back(tmp_path: Path) -> None:
    missing = _run("--json", "--binary", "/no/such/muse")
    assert missing.returncode == 2 and "Traceback" not in missing.stderr
    assert "/no/such/muse" in str(_document(missing.stdout)["message"])
    cases = {
        "explodes": ("import sys\nprint('gateway exploded', file=sys.stderr); sys.exit(3)\n",
                     "gateway exploded"),
        "empty": ("pass\n", "empty"),
        "blank": ("print('\\n  \\n')\n", "empty"),
        "dup": ("print('a\\nb\\na')\n", "twice"),
        "many": ("print('\\n'.join(f'm{i}' for i in range(1001)))\n", "1000"),
        "huge": ("print('x' * 2_000_000)\n", "bytes"),
        "null": ("import os\nos.write(1, b'a\\x00b\\n')\n", "NUL"),
    }
    for name, (body, wanted) in cases.items():
        fake = _fake(tmp_path, body, name)
        done = _run("--json", "--binary", str(fake))
        assert done.returncode == 2, (name, done.stdout[:200], done.stderr)
        document = _document(done.stdout)
        assert wanted in str(document["message"]), (name, document)
        assert "Traceback" not in done.stderr and len(done.stdout) < 1000
    # Plain mode keeps the ordinary form on stderr alone.
    done = _run("--binary", str(tmp_path / "empty"))
    assert done.returncode == 2 and done.stdout == "" and "empty" in done.stderr


def test_a_name_no_command_line_can_carry_spends_nothing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """The catalogue is the only door for this one, since a caller's own
    exec refuses an over-long argument before the script ever runs. A
    good model listed first used to buy its turn, and only then did the
    huge name come back as an E2BIG row, echoed whole."""
    for label, listing in (("plain", "'live\\n' + 'x' * 200_000"),
                           # 70,000 characters, but 140,000 bytes once
                           # encoded: the limit is on the bytes.
                           ("wide", "'live\\n' + '\\u00e9' * 70_000")):
        fake = _fake(tmp_path, f"""
import pathlib, sys
if "--list-models" in sys.argv:
    print({listing})
else:
    pathlib.Path({str(tmp_path / ("probes-" + label))!r}).write_text("x")
    print("42")
""", label)
        done = _run("--json", "--binary", str(fake))
        assert done.returncode == 2, (label, done.stdout[:200], done.stderr)
        message = str(_document(done.stdout)["message"])
        assert "command line" in message and "131071" in message, message
        assert not (tmp_path / f"probes-{label}").exists()
        assert len(done.stdout) < 1000 and "Traceback" not in done.stderr
    # Exactly at the limit still runs, where the host spells the limit
    # this way; one byte past it is the refusal above. A small stack
    # limit beside a large environment would make the counted spawn
    # itself too close to SC_ARG_MAX, though, and then a refusal is
    # the product being right rather than this case failing, so the
    # case says what it assumes and stands aside where it doesn't
    # hold. The rest of this test still runs either way.
    if sys.platform.startswith("linux"):
        assert ms.MAX_MODEL_NAME_BYTES == 131_071
        monkeypatch.delenv("AGENTCTL_MUSE_BIN", raising=False)
        fake = _fake(tmp_path, """
import sys
print("x" * 131_071 if "--list-models" in sys.argv else "42")
""", "exact")
        limit = ms._arg_max()
        counted = ms._spawn_bytes(ms._probe_command(str(fake), "x" * 131_071))
        if limit is None or counted <= limit:
            done = _run("--binary", str(fake))
            assert done.returncode == 0, done.stderr[:500]
            (row,) = _rows(done.stdout)
            assert row["ok"] is True and len(str(row["model"])) == 131_071
    # A cut escape isn't published either: truncation backs off to
    # before it, while one that fits whole stays. The published
    # detail has its own case below, since this helper backing off
    # wasn't enough while a pre-slice fed it exactly the bound.
    assert ms._bounded("x" * 198 + "\\udcff", 200) == "x" * 198
    assert ms._bounded("x" * 194 + "\\udcff", 200) == "x" * 194 + "\\udcff"
    # The total limit is the same shape with a different cause: an
    # environment tuned near it would let a short model buy its turn
    # and a long one come back E2BIG. Shrinking the limit is that
    # environment without six megabytes of it in the test.
    room = ms._spawn_bytes(ms._probe_command("muse", "live")) + 100
    monkeypatch.setattr(ms, "_arg_max", lambda: room)
    ms._checked_spawns("muse", ["live"])
    with pytest.raises(ms._Refusal, match="environment together"):
        ms._checked_spawns("muse", ["live", "x" * 1000])


def test_catalogue_overflow_beside_a_holder_blames_the_bytes_promptly(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """A listing that wrote past a megabyte, exited, and left a
    grandchild holding stderr used to wait out all thirty seconds and
    then blame the clock, because the holder branch never looked at
    the overflow again. Whether the old code took that branch depended
    on where a fifty-millisecond poll happened to fall, so the runner
    case widens the poll until the child certainly dies inside one
    wait, and the script case after it pins the message. Widening
    the one poll is what does that now, since the loop has no second
    interval to disagree with it."""
    fake = _fake(tmp_path, f"""
import os, pathlib, subprocess, sys
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pathlib.Path({str(tmp_path / "holder-pid")!r}).write_text(str(child.pid))
data = b"x" * (1048576 + 1)
while data:
    data = data[os.write(1, data):]
""")
    monkeypatch.setattr(ms, "_POLL_SECONDS", 10.0)
    started = time.monotonic()
    runner = ms._run([str(fake)], timeout=60.0, retained=4096,
                     max_bytes=1048576)
    assert time.monotonic() - started < 15
    assert runner.code is not None and runner.stdout.total_bytes > 1048576
    monkeypatch.undo()
    started = time.monotonic()
    done = _run("--json", "--binary", str(fake))
    elapsed = time.monotonic() - started
    assert done.returncode == 2, (done.stdout, done.stderr)
    message = str(_document(done.stdout)["message"])
    assert "bytes" in message and "timed out" not in message, message
    # Generous on a hot host, and still nothing like the thirty
    # seconds the old holder branch spent before answering.
    assert elapsed < 15, elapsed
    pid = int(_wait_for(tmp_path / "holder-pid"))
    try:
        assert _dead(pid), "the pipe holder outlived the refusal"
    finally:
        _reap(pid)


def test_raw_bytes_and_a_huge_answer_stay_strict_and_exact(tmp_path: Path) -> None:
    """Text-mode capture traced back on a byte that isn't UTF-8, after
    the turn had already been spent, and it held a whole answer in
    memory to count its words."""
    fake = _fake(tmp_path, """
import os, sys
if "--list-models" in sys.argv:
    os.write(1, b"m" + bytes([255, 10]))
else:
    os.write(1, b"  " * 50_000 + b"x " * 200_000 + b"42 " + bytes([255, 10]))
""")
    done = _run("--binary", str(fake))
    assert done.returncode == 0, done.stderr
    (row,) = _rows(done.stdout)
    assert row["model"] == "m\\udcff"
    assert row["ok"] is True and row["words_out"] == 200_002
    assert str(row["detail"]).startswith("x x") and len(str(row["detail"])) <= 200
    # A raw byte and the literal characters naming it stay two models.
    raw = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT), b"--binary",
         os.fsencode(tmp_path / "muse"), b"m" + bytes([255]), rb"m\udcff"],
        capture_output=True)
    names = [row["model"] for row in _rows(raw.stdout.decode("utf-8"))]
    assert len(set(names)) == 2, names
    # 42 has to stand as a word, the way it always did.
    fake = _fake(tmp_path, "print('the sum is 42.')\n", "punct")
    done = _run("--binary", str(fake), "m")
    assert done.returncode == 1 and _rows(done.stdout)[0]["ok"] is False


def test_a_timeout_keeps_the_partial_words_and_ends_the_group(
        tmp_path: Path) -> None:
    fake = _fake(tmp_path, f"""
import pathlib, subprocess, sys, time
print("partial words here", flush=True)
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pathlib.Path({str(tmp_path / "grandchild")!r}).write_text(str(child.pid))
time.sleep(60)
""")
    # Ten seconds, not one: the fake is a Python program that has to
    # start, print, spawn a grandchild and record its pid, and on a hot
    # host one second reads as zero partial words or a missing pid file
    # rather than as a product failure. The timeout still ends the run,
    # since the fake sleeps for a minute.
    done = _run("--binary", str(fake), "--timeout=10", "m")
    assert done.returncode == 1, done.stderr
    (row,) = _rows(done.stdout)
    assert row["exit"] == -1 and row["words_out"] == 3
    assert "timed out" in str(row["detail"])
    if hasattr(os, "killpg"):
        pid = int(_wait_for(tmp_path / "grandchild"))
        try:
            assert _dead(pid), "the grandchild outlived the timeout"
        finally:
            _reap(pid)
    # A child that answered and left a grandchild holding the pipe
    # gets the rest of its timeout, not forever, with the same room.
    holder = _fake(tmp_path, f"""
import pathlib, subprocess, sys
print("42", flush=True)
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pathlib.Path({str(tmp_path / "holder")!r}).write_text(str(child.pid))
""", "holder")
    done = _run("--binary", str(holder), "--timeout=10", "m")
    assert done.returncode == 1 and _rows(done.stdout)[0]["exit"] == -1
    if hasattr(os, "killpg"):
        pid = int(_wait_for(tmp_path / "holder"))
        try:
            assert _dead(pid), "the pipe holder outlived the timeout"
        finally:
            _reap(pid)
    # A binary that can't start is a row per named model, with no words
    # invented for an answer nobody gave.
    done = _run("--binary", "/no/such/muse", "m")
    (row,) = _rows(done.stdout)
    assert done.returncode == 1 and row["exit"] == -1 and row["words_out"] == 0
    assert "/no/such/muse" in str(row["detail"])


def test_a_holder_cannot_shorten_a_long_timeout(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Each wait is one short poll so a huge timeout can't overflow one
    and a recorded signal gets noticed, but the poll isn't the
    deadline. The holder branch used to join once per thread and call
    whatever was alive a timeout, so `--timeout=7200` with a lingering
    grandchild would have answered "timed out after 7200 seconds"
    after about an hour. The holder here outlives many polls at a
    stated width and then lets go, which is a finished child, not a
    timeout, however slowly the host starts its Pythons."""
    monkeypatch.setattr(ms, "_POLL_SECONDS", 0.2)
    fake = _fake(tmp_path, """
import subprocess, sys
print("42", flush=True)
subprocess.Popen([sys.executable, "-c", "import time; time.sleep(3)"])
""")
    done = ms._run([str(fake)], timeout=60.0, retained=4096)
    assert done.code == 0 and done.stdout.words == 1 and done.stdout.has_sum


@pytest.mark.skipif(not hasattr(os, "killpg"), reason="needs process groups")
def test_an_escapee_does_not_change_the_word_count(tmp_path: Path) -> None:
    """A grandchild that starts its own session can't be killed with
    the group, so the drains never see the pipes close. The words that
    did arrive are still the count, final unterminated one included;
    it used to vanish, which meant `one two 42` read as two words or
    three depending on who happened to hold the pipe."""
    fake = _fake(tmp_path, f"""
import pathlib, subprocess, sys, time
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"],
                         start_new_session=True)
pathlib.Path({str(tmp_path / "escapee")!r}).write_text(str(child.pid))
sys.stdout.write("one two 42")
sys.stdout.flush()
time.sleep(60)
""")
    try:
        done = _run("--binary", str(fake), "--timeout=10", "m")
        assert done.returncode == 1, done.stderr
        (row,) = _rows(done.stdout)
        assert row["exit"] == -1 and row["words_out"] == 3, row
    finally:
        _reap(int(_wait_for(tmp_path / "escapee")))


def test_an_interrupt_ends_the_child_and_says_so(tmp_path: Path) -> None:
    """An interrupt and an operator's SIGTERM both end the child's
    group, since the child now sits in a session of its own and a
    plain termination would leave a paid turn running. A signal whose
    error document can't be written exits 2, though, the way every
    other unwritable output does; that shape was the missing one."""
    def sleeper(label: str) -> Path:
        return _fake(tmp_path, f"""
import os, pathlib, subprocess, sys, time
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pathlib.Path({str(tmp_path / ("ready-" + label))!r}).write_text(
    f"{{os.getpid()}} {{child.pid}}")
time.sleep(60)
""", label)

    def signalled(label: str, sig: signal.Signals,
                  full: bool = False) -> tuple[int, str, str, list[int]]:
        fake = sleeper(label)
        sink = open("/dev/full", "wb") if full else None
        try:
            child = subprocess.Popen(
                [sys.executable, str(SCRIPT), "--json", "--binary", str(fake), "m"],
                stdout=sink if sink is not None else subprocess.PIPE,
                stderr=subprocess.PIPE, text=True)
            pids = [int(pid) for pid in
                    _wait_for(tmp_path / f"ready-{label}").split()]
            child.send_signal(sig)
            out, err = child.communicate(timeout=60)
        finally:
            if sink is not None:
                sink.close()
        return child.returncode, out or "", err, pids

    for label, sig, wanted in (("int", signal.SIGINT, 130),
                               ("term", signal.SIGTERM, 143)):
        code, out, err, pids = signalled(label, sig)
        try:
            assert code == wanted, (label, out, err)
            document = _document(out)
            assert document["schema"] == "model-smoke-error/v1"
            assert document["exit_code"] == wanted
            assert "Traceback" not in err
            if hasattr(os, "killpg"):
                assert all(_dead(pid) for pid in pids), \
                    f"a {label} left the child's group running"
        finally:
            _reap(*pids)
        if Path("/dev/full").exists():
            code, _out, err, pids = signalled(f"{label}-full", sig, full=True)
            try:
                assert code == 2, (label, err)
                assert "cannot write the error document" in err
                assert "Traceback" not in err
            finally:
                _reap(*pids)


def test_output_that_cannot_be_written_is_not_a_verdict(tmp_path: Path) -> None:
    if not Path("/dev/full").exists():
        pytest.skip("no /dev/full")
    fake = _fake(tmp_path, _COUNTING)
    shapes = (("rows", ["--binary", str(fake), "live"]),
              ("json", ["--json", "--binary", str(fake), "live"]),
              ("dead", ["--binary", str(fake), "dead"]),
              ("help", ["--help"]),
              ("usage", ["--json", "--bogus"]))
    for label, args in shapes:
        with open("/dev/full", "wb") as full:
            done = subprocess.run([sys.executable, str(SCRIPT), *args],
                                  stdout=full, stderr=subprocess.PIPE, text=True)
        assert done.returncode == 2, (label, done.stderr)
        assert "cannot write" in done.stderr and "Traceback" not in done.stderr
        read_end, write_end = os.pipe()
        os.close(read_end)
        try:
            done = subprocess.run([sys.executable, str(SCRIPT), *args],
                                  stdout=write_end, stderr=subprocess.PIPE, text=True)
        finally:
            os.close(write_end)
        assert done.returncode == 2, (label, done.stderr)
    for args in (["--binary", str(fake), "live"], ["--help"]):
        done = subprocess.run([sys.executable, str(SCRIPT), *args],
                              stderr=subprocess.PIPE, text=True,
                              preexec_fn=lambda: os.close(1))
        assert done.returncode == 2 and "cannot write" in done.stderr
    # Stderr failing doesn't move an exit the product already earned.
    with open("/dev/full", "wb") as full:
        done = subprocess.run([sys.executable, str(SCRIPT), "--binary", str(fake), "live"],
                              stdout=subprocess.PIPE, stderr=full, text=True)
        assert done.returncode == 0 and _rows(done.stdout)[0]["ok"] is True
        done = subprocess.run([sys.executable, str(SCRIPT), "--json", "--bogus"],
                              stdout=subprocess.PIPE, stderr=full, text=True)
        assert done.returncode == 2
        assert _document(done.stdout)["schema"] == "model-smoke-error/v1"


def test_help_states_the_cost_the_documents_and_the_exits() -> None:
    # The width this case assumes, stated: at thirty columns argparse
    # wraps "positive finite" apart and the case fails on layout
    # rather than on anything the help says.
    done = _run("--help", env={"COLUMNS": "80"})
    assert done.returncode == 0 and done.stderr == ""
    for wanted in ("one tiny model turn per model", "never a watcher pass",
                   "model-smoke/v1", "model-smoke-error/v1", "Exit 0",
                   "exit 1", "exit 2", "130", "143", "positive finite",
                   "twice", "AGENTCTL_MUSE_BIN", "~", "too close to",
                   "may exist", "Examples:"):
        assert wanted in done.stdout, wanted

def _small_stack_arg_max() -> int:
    """SC_ARG_MAX under a 1 MiB stack, or a skip where it isn't 256 KiB.

    The exec cases tune an environment near the limit, and a small
    stack is what keeps those environments small. Where the host
    doesn't spell the arithmetic this way the cases have nothing to
    prove, so they stand aside rather than fail on the host.
    """
    done = subprocess.run(
        [sys.executable, "-c",
         "import os, resource\n"
         "resource.setrlimit(resource.RLIMIT_STACK, (1048576, 1048576))\n"
         "print(os.sysconf('SC_ARG_MAX'))\n"],
        capture_output=True, text=True)
    limit = int(done.stdout.strip()) if done.returncode == 0 else 0
    if limit != 262144:
        pytest.skip(f"SC_ARG_MAX is {limit} under a 1 MiB stack here")
    return limit


@pytest.mark.skipif(not sys.platform.startswith("linux"),
                    reason="needs Linux exec accounting")
def test_a_path_resolved_script_cannot_slip_past_the_exec_limit(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """The kernel copies the filename it resolved twice where the
    binary is a script, and a binary found on PATH spells four bytes
    of that in argv. An allowance counted from command[0] therefore
    let a catalogue of a live model and a huge one buy the live turn
    and answer the huge one as an E2BIG row, which is the original
    spent-first shape with a longer directory in front of it."""
    limit = _small_stack_arg_max()
    directory = tmp_path
    while len(str(directory)) < 3700:
        directory = directory / ("d" * 200)
        directory.mkdir()
    fake = directory / "muse"
    fake.write_text(f"#!{sys.executable}\n" + f"""
import pathlib, sys
if "--list-models" in sys.argv:
    print("live"); print("x" * 100_000)
else:
    pathlib.Path({str(tmp_path / "probes")!r}).write_text("x")
    print("42")
""")
    fake.chmod(0o755)
    assert len(str(fake)) > 3700
    command = ["muse", "exec", "--model", "x" * 100_000,
               "--reasoning-effort", "low", "--no-session-log", ms.PROMPT]
    environ = {"PATH": str(directory), "LANG": "C.UTF-8",
               "HOME": str(tmp_path)}

    def countable(env: dict[str, str]) -> int:
        # Only what a caller can count: both string lists and their
        # pointers, with no allowance of the product's in it.
        return (sum(len(os.fsencode(w)) + 1 for w in command)
                + sum(len(os.fsencode(k)) + len(os.fsencode(v)) + 2
                      for k, v in env.items())
                + (len(command) + len(env) + 2) * 8)

    # Six kilobytes short of the limit as a caller would count it,
    # which the resolved filename alone takes the kernel well past.
    need = limit - 6000 - countable(environ)
    index = 0
    while need > 0:
        key, index = f"F{index}", index + 1
        value = min(120_000, need - len(key) - 2 - 8)
        assert value >= 0
        environ[key] = "y" * value
        need -= len(key) + 2 + 8 + value
    assert countable(environ) == limit - 6000
    wrapper = tmp_path / "wrapper.py"
    wrapper.write_text(f"""
import os, resource, subprocess, sys
resource.setrlimit(resource.RLIMIT_STACK, (1048576, 1048576))
if sys.argv[1] == "direct":
    try:
        done = subprocess.run({command!r}, env=os.environ,
                              capture_output=True)
        print(done.returncode)
    except OSError as exc:
        print(exc.errno)
else:
    os.execve(sys.executable,
              [sys.executable, {str(SCRIPT)!r}, "--json"], os.environ)
""")
    # The tuned spawn really is past the kernel, so this case isn't
    # only the product's arithmetic agreeing with itself.
    direct = subprocess.run([sys.executable, str(wrapper), "direct"],
                            capture_output=True, text=True, env=environ)
    assert direct.stdout.strip() == "7", (direct.stdout, direct.stderr)
    assert not (tmp_path / "probes").exists()
    done = subprocess.run([sys.executable, str(wrapper), "product"],
                          capture_output=True, text=True, env=environ,
                          timeout=60)
    assert done.returncode == 2, (done.stdout[:200], done.stderr)
    message = str(_document(done.stdout)["message"])
    # "Too close to", because refusing inside an allowance isn't the
    # same claim as passing the limit, and a short script counted a
    # little past it does start directly.
    assert "too close to 262144" in message, message
    assert not (tmp_path / "probes").exists(), "the live turn was spent"
    # The candidates Popen tries, pinned without a kernel: the
    # longest PATH entry, an empty one, the default path, a binary
    # with a directory tried as spelled, and PATH_MAX as the cap.
    monkeypatch.setenv("PATH", "/" + "d" * 3000 + ":/short")
    assert ms._filename_bytes("muse") == 3006
    assert ms._filename_bytes("a/b") == 3
    assert ms._filename_bytes("/" + "d" * 5000) == 4096
    monkeypatch.setenv("PATH", "")
    assert ms._filename_bytes("muse") == 4
    monkeypatch.delenv("PATH")
    assert ms._filename_bytes("muse") == max(
        len(os.path.join(d, "muse")) for d in os.get_exec_path({}))



@pytest.mark.skipif(not sys.platform.startswith("linux"),
                    reason="needs a raw execve and Linux exec accounting")
def test_the_child_gets_the_environment_that_was_counted(
        tmp_path: Path) -> None:
    """os.environ collapses duplicate keys and drops entries with no
    "=", while an inherited exec carries both. Leaving env= unset
    therefore let about 191 KB ride along uncounted, with no tuned
    visible environment at all, and the live model bought its turn
    before the huge one came back E2BIG. A raw execve is the only
    way to spell that environment, which is why this case has one."""
    _small_stack_arg_max()
    fake = _fake(tmp_path, f"""
import pathlib, sys
if "--list-models" in sys.argv:
    print("live"); print("x" * 100_000)
else:
    here = pathlib.Path({str(tmp_path / "probes")!r})
    here.write_text((here.read_text() if here.exists() else "")
                    + str(len(sys.argv[sys.argv.index("--model") + 1])) + " ")
    print("42")
""")
    wrapper = tmp_path / "wrapper.py"
    wrapper.write_text(f"""
import ctypes, os, resource, sys
resource.setrlimit(resource.RLIMIT_STACK, (1048576, 1048576))
libc = ctypes.CDLL(None, use_errno=True)
argv = [sys.executable.encode(), {str(SCRIPT)!r}.encode(), b"--json",
        b"--binary", {str(fake)!r}.encode()]
environ = [b"PATH=" + {str(tmp_path)!r}.encode(), b"LANG=C.UTF-8",
           b"DUP=x", b"DUP=" + b"y" * 130_000, b"DUP=" + b"z" * 60_000,
           b"NOEQUALS" + b"w" * 1000]
def array(items):
    return (ctypes.c_char_p * (len(items) + 1))(*items, None)
libc.execve(argv[0], array(argv), array(environ))
raise OSError(ctypes.get_errno(), "execve")
""")
    done = subprocess.run([sys.executable, str(wrapper)],
                          capture_output=True, text=True, timeout=60,
                          env={"PATH": str(tmp_path), "LANG": "C.UTF-8"})
    assert done.returncode == 0, (done.stdout[:200], done.stderr)
    models = cast("list[dict[str, object]]",
                  _document(done.stdout)["models"])
    assert [row["ok"] for row in models] == [True, True], models[1]["detail"]
    assert (tmp_path / "probes").read_text() == "4 100000 "


def test_a_signal_in_any_window_of_the_runner_ends_the_child(
        tmp_path: Path) -> None:
    """A handler installed after the drains started, and a cleanup
    that covered only the deadline loop, left a live child behind in
    both small windows around the runner: a SIGTERM in the first kept
    its default disposition with the child already in a session of
    its own, and one between an overflow break and the kill never
    ended a child that was still flooding. Each signal below is
    delivered at the named point rather than raced, since the
    injection only chooses when an operator's kill lands, and the
    kill injection signals again on every call: a handler that
    raised would cut across the cleanup's own retry."""
    if not hasattr(os, "killpg"):
        pytest.skip("needs process groups")
    header = f"""
import importlib.util, os, signal, subprocess, sys, threading, time
from pathlib import Path
spec = importlib.util.spec_from_file_location("ms", {str(SCRIPT)!r})
ms = importlib.util.module_from_spec(spec); sys.modules["ms"] = ms
spec.loader.exec_module(ms)
def ready(name):
    path = Path(name)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if path.exists() and path.read_text():
            return
        time.sleep(0.02)
    raise AssertionError(name)
"""
    sleeper = """
import os, pathlib, time
pathlib.Path({pid!r}).write_text(str(os.getpid()))
time.sleep(60)
"""
    flooder = """
import os, pathlib, sys, time
pathlib.Path({pid!r}).write_text(str(os.getpid()))
sys.stdout.write("x" * 100_000); sys.stdout.flush(); time.sleep(60)
"""
    cases: list[tuple[str, str, str, str, str]] = []
    for name, signum, raised in (("term", "SIGTERM", "_Terminated"),
                                 ("int", "SIGINT", "KeyboardInterrupt")):
        cases.append((
            f"spawn-{name}", sleeper, f"""
real = subprocess.Popen
def popen(*args, **kwargs):
    child = real(*args, **kwargs)
    ready({{pid!r}}); os.kill(os.getpid(), signal.{signum})
    return child
ms.subprocess.Popen = popen
""", "ms._run([{fake!r}], timeout=60.0, retained=100)", raised))
        cases.append((
            f"drains-{name}", sleeper, f"""
real = threading.Thread.start; first = [True]
def start(self):
    if first[0]:
        first[0] = False
        ready({{pid!r}}); os.kill(os.getpid(), signal.{signum})
    real(self)
threading.Thread.start = start
""", "ms._run([{fake!r}], timeout=60.0, retained=100)", raised))
        cases.append((
            f"kill-{name}", flooder, f"""
real = ms._end_group
def at_the_door(child):
    os.kill(os.getpid(), signal.{signum})
    real(child)
ms._end_group = at_the_door
""", "ms._run([{fake!r}], timeout=60.0, retained=100, max_bytes=1000)",
            raised))
    # The grace after the kill, where the old handler had already
    # gone back, and a spawn that couldn't start beside a kill, where
    # answering a row would go on to buy the next model's turn.
    cases.append((
        "grace-term", f"""
import os, pathlib, subprocess, sys, time
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"],
                         start_new_session=True)
pathlib.Path({str(tmp_path / "escapee")!r}).write_text(str(child.pid))
pathlib.Path({{pid!r}}).write_text(str(os.getpid()))
sys.stdout.write("x" * 100_000); sys.stdout.flush(); time.sleep(60)
""", """
real = threading.Thread.join; first = [True]
def join(self, timeout=None):
    if first[0]:
        first[0] = False
        os.kill(os.getpid(), signal.SIGTERM)
    return real(self, timeout)
threading.Thread.join = join
""", "ms._run([{fake!r}], timeout=60.0, retained=100, max_bytes=1000)",
        "_Terminated"))
    for label, body, injection, call, raised in cases:
        pidfile = tmp_path / f"{label}-pid"
        fake = _fake(tmp_path, body.format(pid=str(pidfile)), label)
        runner = tmp_path / f"run-{label}.py"
        runner.write_text(header + injection.format(pid=str(pidfile)) + f"""
try:
    done = {call.format(fake=str(fake))}
    print("returned", done.code)
except BaseException as exc:
    print("raised", type(exc).__name__)
""")
        done = subprocess.run(
            [sys.executable, str(runner)], capture_output=True, text=True,
            timeout=90, env={"PATH": str(tmp_path), "LANG": "C.UTF-8",
                             "HOME": str(tmp_path)})
        pid = int(_wait_for(pidfile))
        try:
            assert done.stdout.strip() == f"raised {raised}", \
                (label, done.returncode, done.stdout, done.stderr)
            assert _dead(pid), f"{label} left the child running"
        finally:
            _reap(pid)
            if label == "grace-term":
                _reap(int(_wait_for(tmp_path / "escapee")))
    runner = tmp_path / "run-spawn-failure.py"
    runner.write_text(header + """
def popen(*args, **kwargs):
    os.kill(os.getpid(), signal.SIGTERM)
    raise FileNotFoundError(2, "no such binary")
ms.subprocess.Popen = popen
try:
    ms._run(["muse"], timeout=60.0, retained=100)
    print("returned")
except BaseException as exc:
    print("raised", type(exc).__name__)
""")
    done = subprocess.run([sys.executable, str(runner)], capture_output=True,
                          text=True, timeout=60,
                          env={"PATH": str(tmp_path), "LANG": "C.UTF-8"})
    assert done.stdout.strip() == "raised _Terminated", \
        (done.returncode, done.stdout, done.stderr)
    # Between children the caller's handlers are the caller's again,
    # a custom one and an ignored one alike, and an ignored SIGTERM
    # isn't turned into a termination while a child runs either.
    quick = _fake(tmp_path, "print('42')\n", "quick")
    runner = tmp_path / "run-handlers.py"
    runner.write_text(header + f"""
seen = []
def mine(signum, frame):
    seen.append(signum)
signal.signal(signal.SIGTERM, mine)
print(ms._run([{str(quick)!r}], timeout=30.0, retained=100).code,
      signal.getsignal(signal.SIGTERM) is mine, seen)
signal.signal(signal.SIGTERM, signal.SIG_IGN)
real = threading.Thread.start; first = [True]
def start(self):
    if first[0]:
        first[0] = False
        os.kill(os.getpid(), signal.SIGTERM)
    real(self)
threading.Thread.start = start
print(ms._run([{str(quick)!r}], timeout=30.0, retained=100).code,
      signal.getsignal(signal.SIGTERM) == signal.SIG_IGN)
""")
    done = subprocess.run([sys.executable, str(runner)], capture_output=True,
                          text=True, timeout=60,
                          env={"PATH": str(tmp_path), "LANG": "C.UTF-8"})
    assert done.stdout.splitlines() == ["0 True []", "0 True"], \
        (done.stdout, done.stderr)


def test_a_detail_never_publishes_half_an_escape(tmp_path: Path) -> None:
    """_bounded backs off correctly on its own, but a pre-slice at
    exactly its bound handed it a string of that length for it to
    return untouched, half an escape and all. Identity fields were
    never truncated, so this was cosmetic; the successor claimed it
    was handled, though, and the catalogue refusal shares the path."""
    fake = _fake(tmp_path, """
import sys
sys.stdout.write("x" * 198 + chr(92) + "udcff" + "y" * 50)
""", "cut")
    done = _run("--binary", str(fake), "m")
    assert _rows(done.stdout)[0]["detail"] == "x" * 198
    fake = _fake(tmp_path, """
import sys
sys.stderr.write("x" * 198 + chr(92) + "udcff" + "y" * 50)
sys.exit(3)
""", "cut-listing")
    done = _run("--json", "--binary", str(fake))
    assert done.returncode == 2
    message = str(_document(done.stdout)["message"])
    assert message.endswith("\\u005cudcff" + "y" * 50), message[-80:]
