"""Shared host memory floor (#2062): floors only in the file, need per caller."""
from __future__ import annotations

import importlib.util
import json
import os
import select
import subprocess
import sys
from pathlib import Path
from typing import cast
from types import ModuleType

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "memory_floor.py"


def _load() -> ModuleType:
    spec = importlib.util.spec_from_file_location("memory_floor", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # dataclasses look their module up there
    spec.loader.exec_module(module)
    return module


mf = _load()


def _meminfo(tmp_path: Path, total_gib: float, avail_gib: float) -> Path:
    path = tmp_path / "meminfo"
    staging = tmp_path / "meminfo.staging"
    staging.write_text(
        f"MemTotal:       {int(total_gib * 1024 * 1024)} kB\n"
        f"MemAvailable:   {int(avail_gib * 1024 * 1024)} kB\n")
    os.replace(staging, path)
    return path


def _config(tmp_path: Path, text: str) -> Path:
    path = tmp_path / "memory-floor.toml"
    path.write_text(text)
    return path


def test_heavy_floor_is_max_of_gib_and_percent(tmp_path: Path) -> None:
    cfg = mf.load_config(str(_config(tmp_path, "")))
    assert cfg is not None
    # 100 GiB total: 10% = 10 GiB, so the 64 GiB floor wins.
    assert cfg.floor_gib("heavy", 100.0) == 64.0
    # 1000 GiB total: 10% = 100 GiB wins.
    assert cfg.floor_gib("heavy", 1000.0) == 100.0
    assert cfg.floor_gib("light", 1000.0) == 16.0


def test_admit_is_available_minus_need_at_or_above_floor(tmp_path: Path) -> None:
    cfg = mf.load_config(str(_config(tmp_path, "")))
    info = _meminfo(tmp_path, 200.0, 100.0)
    # 100 - 36 = 64, exactly the heavy floor: admit.
    verdict = mf.check("heavy", 36.0, cfg, str(info))
    assert verdict["admit"] is True and verdict["margin_gib"] == 0.0
    # One GiB more need leaves the host below the floor: not yet.
    verdict = mf.check("heavy", 37.0, cfg, str(info))
    assert verdict["admit"] is False and verdict["margin_gib"] == -1.0
    # Light floor is 16 GiB flat.
    assert mf.check("light", 84.0, cfg, str(info))["admit"] is True
    assert mf.check("light", 85.0, cfg, str(info))["admit"] is False


def test_custom_floors_from_file(tmp_path: Path) -> None:
    cfg = mf.load_config(str(_config(
        tmp_path, "heavy_min_gib = 10\nheavy_percent_of_total = 0\nlight_floor_gib = 2\n")))
    assert cfg is not None
    assert cfg.floor_gib("heavy", 500.0) == 10.0
    assert cfg.floor_gib("light", 500.0) == 2.0


def test_absent_file_means_defaults_and_malformed_refuses(tmp_path: Path) -> None:
    cfg = mf.load_config(str(tmp_path / "absent.toml"))
    assert cfg.floor_gib("heavy", 100.0) == 64.0 and cfg.floor_gib("light", 100.0) == 16.0
    verdict = mf.check("heavy", 9999.0, cfg, str(_meminfo(tmp_path, 10.0, 1.0)))
    assert verdict["admit"] is False and verdict["floor_gib"] == 64.0
    with pytest.raises(mf.MemoryFloorError):
        mf.load_config(str(_config(tmp_path, "heavy_min_gib = 'lots'\n")))
    with pytest.raises(mf.MemoryFloorError):
        mf.load_config(str(_config(tmp_path, "bogus_key = 1\n")))
    bad = tmp_path / "bad-meminfo"
    bad.write_text("MemTotal: 100 kB\n")
    with pytest.raises(mf.MemoryFloorError):
        mf.check("heavy", 1.0, mf.load_config(str(_config(tmp_path, ""))), str(bad))


def _cli(tmp_path: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, str(SCRIPT), *args],
                          capture_output=True, text=True)


def test_cli_check_exit_codes_and_json(tmp_path: Path) -> None:
    cfg = _config(tmp_path, "")
    info = _meminfo(tmp_path, 200.0, 100.0)
    ok = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "10",
              "--config", str(cfg), "--meminfo", str(info))
    assert ok.returncode == 0, ok.stdout + ok.stderr
    assert json.loads(ok.stdout)["floor_gib"] == 64.0
    no = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "90",
              "--config", str(cfg), "--meminfo", str(info))
    assert no.returncode == 78, no.stdout + no.stderr
    bad = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "1",
               "--config", str(_config(tmp_path, "nope = [\n")), "--meminfo", str(info))
    assert bad.returncode == 2


@pytest.mark.parametrize("value", ["nan", "inf", "-inf", "-1"])
def test_config_non_finite_or_negative_refuses(tmp_path: Path, value: str) -> None:
    """A consumer's review: nan compares false against every floor and
    would silently weaken it; inf would block forever. Both refuse."""
    with pytest.raises(mf.MemoryFloorError):
        mf.load_config(str(_config(tmp_path, f"heavy_min_gib = {value}\n")))
    with pytest.raises(mf.MemoryFloorError):
        mf.load_config(str(_config(tmp_path, f"light_floor_gib = {value}\n")))


@pytest.mark.parametrize("value", ["nan", "inf", "-inf", "-5"])
def test_meminfo_and_need_non_finite_refuse(tmp_path: Path, value: str) -> None:
    cfg = mf.load_config(str(_config(tmp_path, "")))
    bad = tmp_path / "meminfo-bad"
    bad.write_text(f"MemTotal:       {value} kB\nMemAvailable:   1024 kB\n")
    with pytest.raises(mf.MemoryFloorError):
        mf.check("heavy", 1.0, cfg, str(bad))
    with pytest.raises(mf.MemoryFloorError):
        mf.check("heavy", float(value), cfg, str(_meminfo(tmp_path, 200.0, 100.0)))


def test_cli_nan_need_exits_2(tmp_path: Path) -> None:
    result = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "nan",
                  "--config", str(_config(tmp_path, "")),
                  "--meminfo", str(_meminfo(tmp_path, 200.0, 100.0)))
    assert result.returncode == 2, result.stdout + result.stderr


def test_never_admissible_flag(tmp_path: Path) -> None:
    cfg = mf.load_config(str(_config(tmp_path, "")))
    info = _meminfo(tmp_path, 200.0, 190.0)
    # 200 total, heavy floor 64: a 137 GiB need can never fit.
    assert mf.check("heavy", 137.0, cfg, str(info))["never_admissible"] is True
    assert mf.check("heavy", 136.0, cfg, str(info))["never_admissible"] is False


def _strict(text: str) -> dict[str, object]:
    """JSON as a strict caller reads it: Python alone accepts Infinity
    and hands a lone surrogate escape back as a character."""
    def refuse(name: str) -> object:
        raise AssertionError(f"non-JSON constant {name}")
    document: object = json.loads(text, parse_constant=refuse)
    stack: list[object] = [document]
    while stack:
        value = stack.pop()
        if isinstance(value, str):
            assert not any(0xD800 <= ord(c) <= 0xDFFF for c in value), value
        elif isinstance(value, dict):
            stack += [x for pair in value.items() for x in pair]
        elif isinstance(value, list):
            stack += value
    assert isinstance(document, dict)
    return cast("dict[str, object]", document)


def _check(tmp_path: Path, *extra: str, config: str = "",
           total: float = 200.0, avail: float = 100.0,
           need: str = "10") -> subprocess.CompletedProcess[str]:
    return _cli(tmp_path, "check", "--class", "heavy", "--need-gib", need,
                "--config", str(_config(tmp_path, config)),
                "--meminfo", str(_meminfo(tmp_path, total, avail)), *extra)


def test_json_verdict_is_versioned_and_default_is_unchanged(tmp_path: Path) -> None:
    plain = _check(tmp_path)
    assert plain.returncode == 0 and plain.stderr == ""
    old = _strict(plain.stdout)
    assert "schema" not in old and "command" not in old
    assert set(old) == {"admit", "class", "floor_gib", "margin_gib",
                        "mem_available_gib", "mem_total_gib", "need_gib",
                        "never_admissible", "source"}
    for need, code, admit in (("10", 0, True), ("90", 78, False)):
        done = _check(tmp_path, "--json", need=need)
        assert done.returncode == code and done.stderr == "", done.stdout + done.stderr
        doc = _strict(done.stdout)
        assert doc["schema"] == "memory-floor-verdict/v1"
        assert doc["command"] == "check" and doc["admit"] is admit
        assert {k: v for k, v in doc.items() if k not in ("schema", "command")} == \
            _strict(_check(tmp_path, need=need).stdout)


def test_json_refusals_carry_the_stderr_words(tmp_path: Path) -> None:
    done = _check(tmp_path, "--json", config="nope = [\n")
    assert done.returncode == 2
    doc = _strict(done.stdout)
    assert set(doc) == {"schema", "command", "message", "exit_code"}
    assert doc["schema"] == "memory-floor-error/v1"
    assert doc["command"] == "check" and doc["exit_code"] == 2
    assert done.stderr == f"memory-floor: {doc['message']}\n"
    # A usage error the parser raises itself answers the same way.
    bad = _cli(tmp_path, "check", "--json", "--bogus")
    assert bad.returncode == 2 and "usage:" in bad.stderr
    doc = _strict(bad.stdout)
    assert doc["command"] == "check" and str(doc["message"]) in bad.stderr
    # No command at all: the document says so rather than guessing.
    none = _cli(tmp_path, "--json")
    assert none.returncode == 2 and _strict(none.stdout)["command"] is None
    # Only the exact flag before -- earns a document.
    for args in (("check", "--json=1"), ("check", "--", "--json"),
                 ("check", "--config=--json", "--bogus")):
        done = _cli(tmp_path, *args)
        assert done.returncode == 2 and done.stdout == "", args


def test_empty_named_paths_refuse_together(tmp_path: Path) -> None:
    """--config= used to read the host file and --meminfo= the real
    /proc, so a script with an empty variable judged another host."""
    done = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "1",
                "--config=", "--meminfo=", "--json")
    assert done.returncode == 2
    message = str(_strict(done.stdout)["message"])
    assert "--config" in message and "--meminfo" in message
    plain = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "1",
                 "--config=")
    assert plain.returncode == 2 and plain.stdout == "" and "--config" in plain.stderr
    with pytest.raises(mf.MemoryFloorError):
        mf.load_config("")
    with pytest.raises(mf.MemoryFloorError):
        mf.read_meminfo("")


@pytest.mark.parametrize("config", [
    "heavy_min_gib = 1" + "0" * 400 + "\n",          # int past float
    "heavy_min_gib = " + "1" * 5000 + "\n",          # tomllib ValueError
    "heavy_percent_of_total = 1e308\n",              # floor overflows
], ids=["huge-int", "digit-limit", "percent-overflow"])
def test_unrepresentable_floors_refuse_at_exit_2(tmp_path: Path, config: str) -> None:
    """The contract says a malformed file exits 2; these raised a
    traceback at 1, or printed Infinity in a line called JSON."""
    done = _check(tmp_path, "--json", config=config)
    assert done.returncode == 2, done.stdout + done.stderr
    assert _strict(done.stdout)["schema"] == "memory-floor-error/v1"
    assert "Traceback" not in done.stderr and len(done.stderr) < 1000


def test_margin_that_overflows_refuses_rather_than_printing_infinity(
        tmp_path: Path) -> None:
    done = _check(tmp_path, "--json", config="heavy_min_gib = 1e308\n",
                  need="1e308")
    assert done.returncode == 2 and "Infinity" not in done.stdout
    _strict(done.stdout)


def test_undecodable_files_refuse_at_exit_2(tmp_path: Path) -> None:
    cfg = tmp_path / "cfg"; cfg.write_bytes(b"\xff\xfe")
    info = _meminfo(tmp_path, 200.0, 100.0)
    for c, m in ((cfg, info), (_config(tmp_path, ""), cfg)):
        done = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "1",
                    "--config", str(c), "--meminfo", str(m), "--json")
        assert done.returncode == 2, done.stdout + done.stderr
        assert "Traceback" not in done.stderr
        _strict(done.stdout)


def test_a_name_that_is_not_utf8_stays_strict_json(tmp_path: Path) -> None:
    raw = os.fsencode(tmp_path) + b"/cfg-\xff"
    Path(os.fsdecode(raw)).write_text("")
    done = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT), b"check",
         b"--class", b"heavy", b"--need-gib", b"1", b"--config", raw,
         b"--meminfo", os.fsencode(_meminfo(tmp_path, 200.0, 100.0)), b"--json"],
        capture_output=True)
    assert done.returncode == 0, done.stdout + done.stderr
    doc = _strict(done.stdout.decode("utf-8"))
    assert str(doc["source"]).endswith("cfg-\\udcff")


def test_wait_streams_verdict_lines_then_admits(tmp_path: Path) -> None:
    cfg = _config(tmp_path, "poll_s = 0.01\n")
    info = _meminfo(tmp_path, 200.0, 70.0)
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPT), "wait", "--class", "heavy",
         "--need-gib", "10", "--config", str(cfg), "--meminfo", str(info),
         "--json"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert proc.stdout is not None
    try:
        first = _strict(proc.stdout.readline())
        assert first["command"] == "wait" and first["admit"] is False
        _meminfo(tmp_path, 200.0, 100.0)  # atomic replace, as the fixture does
        rest, err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            proc.kill()
    assert proc.returncode == 0 and err == ""
    lines = [_strict(x) for x in rest.splitlines() if x]
    assert lines and lines[-1]["admit"] is True
    assert all(x["schema"] == "memory-floor-verdict/v1" for x in lines)


def test_wait_that_loses_its_floor_ends_with_the_error_document(
        tmp_path: Path) -> None:
    cfg = _config(tmp_path, "poll_s = 0.01\n")
    info = _meminfo(tmp_path, 200.0, 70.0)
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPT), "wait", "--class", "heavy",
         "--need-gib", "10", "--config", str(cfg), "--meminfo", str(info),
         "--json"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert proc.stdout is not None
    try:
        assert _strict(proc.stdout.readline())["admit"] is False
        staging = tmp_path / "staging"; staging.write_text("nope = [\n")
        os.replace(staging, cfg)
        rest, err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            proc.kill()
    assert proc.returncode == 2 and "memory-floor:" in err
    lines = [_strict(x) for x in rest.splitlines() if x]
    assert lines[-1]["schema"] == "memory-floor-error/v1"


def test_help_names_json_and_the_exits(tmp_path: Path) -> None:
    for args in (("--help",), ("check", "--help"), ("wait", "--help")):
        done = _cli(tmp_path, *args)
        assert done.returncode == 0, done.stdout + done.stderr
    check = _cli(tmp_path, "check", "--help").stdout
    assert "--json" in check and "78" in check and "memory-floor-error/v1" in check

def test_a_corrupt_file_does_not_choose_the_refusal_length(tmp_path: Path) -> None:
    for config in ('version = "' + "x" * 5000 + '"\n',
                   "\n".join(f"bogus{i} = 1" for i in range(500)) + "\n"):
        done = _check(tmp_path, "--json", config=config)
        assert done.returncode == 2 and len(done.stdout) < 1000
        assert len(done.stderr) < 1000


def test_poll_s_is_normalized_where_the_gate_reads_it(tmp_path: Path) -> None:
    """load_config is where both waits inherit the interval: the gate
    caches poll_s once at startup and sleeps on it itself, so a value
    Python can't sleep, or one that isn't pacing at all, must not
    reach either of them. A check keeps judging either file, since
    an interval it never uses isn't a malformed floor."""
    for text, expected in (("1e308", 60.0), ("1e9", 60.0), ("61", 60.0),
                           ("60", 60.0), ("30", 30.0), ("0", 5.0),
                           ("0.1", 0.1), ("0.01", 0.1), ("5e-324", 0.1)):
        cfg = mf.load_config(str(_config(tmp_path, f"poll_s = {text}\n")))
        assert cfg.poll_s == expected, text
    for text in ("1e308", "5e-324"):
        done = _check(tmp_path, "--json", config=f"poll_s = {text}\n", avail=70.0)
        assert done.returncode == 78, done.stdout + done.stderr


def test_wait_survives_a_huge_poll_turned_on_mid_wait(tmp_path: Path) -> None:
    """The reload landed before the sleep, so OverflowError used to
    end the stream with no error document, and the gate's own wait
    raised the same way out of code no caller translates."""
    cfg = _config(tmp_path, "poll_s = 0.01\nheavy_percent_of_total = 0\n")
    info = _meminfo(tmp_path, 200.0, 70.0)
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPT), "wait", "--class", "heavy",
         "--need-gib", "10", "--config", str(cfg), "--meminfo", str(info),
         "--json"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert proc.stdout is not None
    try:
        assert _strict(proc.stdout.readline())["admit"] is False
        # A changed verdict first, then the huge poll, so the second
        # line can't be stranded behind the sleep it's testing. The
        # reload that picks the poll up is that poll's or the next
        # one's, a tenth of a second later at the latest.
        _meminfo(tmp_path, 200.0, 71.0)
        staging = tmp_path / "staging"
        staging.write_text("poll_s = 1e308\nheavy_percent_of_total = 0\n")
        os.replace(staging, cfg)
        assert _strict(proc.stdout.readline())["mem_available_gib"] == 71.0
        # Sleeping the clamped minute, not gone: nothing arrives and
        # the process doesn't exit. The reviewed code raised at once.
        with pytest.raises(subprocess.TimeoutExpired):
            proc.communicate(timeout=2)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.communicate()


def test_nesting_past_the_parser_refuses_at_exit_2(tmp_path: Path) -> None:
    """RecursionError out of tomllib isn't a ValueError, so arrays and
    inline tables 500 deep traced back at exit 1 on any key, bogus
    included, and the same file mid-wait just stopped the stream."""
    for text in ("version = " + "[" * 500 + "1" + "]" * 500 + "\n",
                 "bogus = " + "{a=" * 500 + "1" + "}" * 500 + "\n"):
        done = _check(tmp_path, "--json", config=text)
        assert done.returncode == 2, done.stdout + done.stderr
        assert _strict(done.stdout)["schema"] == "memory-floor-error/v1"
        assert "Traceback" not in done.stderr
    cfg = _config(tmp_path, "poll_s = 0.01\n")
    info = _meminfo(tmp_path, 200.0, 70.0)
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPT), "wait", "--class", "heavy",
         "--need-gib", "10", "--config", str(cfg), "--meminfo", str(info),
         "--json"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert proc.stdout is not None
    try:
        assert _strict(proc.stdout.readline())["admit"] is False
        staging = tmp_path / "staging"
        staging.write_text("version = " + "[" * 500 + "1" + "]" * 500 + "\n")
        os.replace(staging, cfg)
        rest, err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            proc.kill()
    assert proc.returncode == 2 and "Traceback" not in err
    lines = [_strict(x) for x in rest.splitlines() if x]
    assert lines[-1]["schema"] == "memory-floor-error/v1"


def test_a_home_that_cannot_be_determined_refuses_at_exit_2(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """expanduser raises RuntimeError for a user who doesn't exist,
    behind either flag or either environment variable."""
    missing = "~nosuchuser999/x"
    info = _meminfo(tmp_path, 200.0, 100.0)
    for args in (("--config", missing, "--meminfo", str(info)),
                 ("--config", str(_config(tmp_path, "")), "--meminfo", missing)):
        done = _cli(tmp_path, "check", "--class", "heavy", "--need-gib", "1",
                    *args, "--json")
        assert done.returncode == 2, done.stdout + done.stderr
        assert "Traceback" not in done.stderr
        assert _strict(done.stdout)["schema"] == "memory-floor-error/v1"
    monkeypatch.setenv("MEMORY_FLOOR_CONFIG", missing)
    with pytest.raises(mf.MemoryFloorError):
        mf.load_config()
    monkeypatch.setenv("MEMORY_FLOOR_MEMINFO", missing)
    with pytest.raises(mf.MemoryFloorError):
        mf.read_meminfo()


def _full(*args: str) -> tuple[int, str]:
    """Run the script with stdout on /dev/full, where every write fails."""
    if not Path("/dev/full").exists():
        pytest.skip("this platform has no /dev/full")
    with open("/dev/full", "wb") as full:
        done = subprocess.run([sys.executable, str(SCRIPT), *args],
                              stdout=full, stderr=subprocess.PIPE, text=True)
    return done.returncode, done.stderr


def _broken(*args: str) -> tuple[int, str]:
    read_end, write_end = os.pipe()
    os.close(read_end)
    try:
        done = subprocess.run([sys.executable, str(SCRIPT), *args],
                              stdout=write_end, stderr=subprocess.PIPE, text=True)
    finally:
        os.close(write_end)
    return done.returncode, done.stderr


def test_output_that_cannot_be_written_is_not_a_success(tmp_path: Path) -> None:
    """A verdict, a document or the help is the product, so a write
    that fails exits 2 with the reason on stderr. The reviewed code
    traced back at 1 for documents -- losing the refusal's ordinary
    stderr form with it -- while help exited 0 for text nobody got."""
    cfg = _config(tmp_path, "")
    info = _meminfo(tmp_path, 200.0, 100.0)
    low_dir = tmp_path / "lowdir"; low_dir.mkdir()
    low = _meminfo(low_dir, 200.0, 70.0)
    bad_dir = tmp_path / "baddir"; bad_dir.mkdir()
    bad = _config(bad_dir, "nope = [\n")
    def check(config: Path, meminfo: Path, *extra: str) -> tuple[str, ...]:
        return ("check", "--class", "heavy", "--need-gib", "10",
                "--config", str(config), "--meminfo", str(meminfo), *extra)
    cases = (
        ("admit", check(cfg, info, "--json")),
        ("not yet", check(cfg, low, "--json")),
        ("plain verdict", check(cfg, info)),
        ("wait verdict", ("wait", "--class", "heavy", "--need-gib", "10",
                          "--config", str(cfg), "--meminfo", str(low),
                          "--json")),
        ("error document", check(bad, info, "--json")),
        ("usage document", ("check", "--json", "--bogus")),
        ("help", ("--help",)),
        ("check help", ("check", "--help")),
        ("wait help", ("wait", "--help")),
    )
    for label, args in cases:
        rc, err = _full(*args)
        assert rc == 2, (label, err)
        assert "cannot write" in err and "Traceback" not in err, label
    # The refusal itself still reaches stderr in its ordinary form.
    rc, err = _full(*check(bad, info, "--json"))
    assert rc == 2 and "is not TOML" in err
    rc, err = _full("check", "--json", "--bogus")
    assert rc == 2 and "usage:" in err and "error:" in err
    for label, args in (("verdict", check(cfg, info, "--json")),
                        ("help", ("--help",))):
        rc, err = _broken(*args)
        assert rc == 2 and "cannot write" in err, (label, err)
    # Stderr failing doesn't move an exit the document already earned.
    if Path("/dev/full").exists():
        with open("/dev/full", "wb") as full:
            done = subprocess.run([sys.executable, str(SCRIPT),
                                   *check(bad, info, "--json")],
                                  stdout=subprocess.PIPE, stderr=full, text=True)
        assert done.returncode == 2
        assert _strict(done.stdout)["schema"] == "memory-floor-error/v1"


def test_wait_streams_a_line_per_changed_verdict_whole(tmp_path: Path) -> None:
    """The stream compared (admit, margin_gib) alone, so MemTotal
    moving on its own changed the verdict and no line followed."""
    cfg = _config(tmp_path, "poll_s = 0.01\nheavy_percent_of_total = 0\n")
    info = _meminfo(tmp_path, 200.0, 70.0)
    proc = subprocess.Popen(
        [sys.executable, str(SCRIPT), "wait", "--class", "heavy",
         "--need-gib", "10", "--config", str(cfg), "--meminfo", str(info),
         "--json"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert proc.stdout is not None
    try:
        first = _strict(proc.stdout.readline())
        assert first["mem_total_gib"] == 200.0 and first["admit"] is False
        _meminfo(tmp_path, 300.0, 70.0)  # margin where it was, total moved
        ready, _, _ = select.select([proc.stdout], [], [], 30)
        assert ready, "no line followed a verdict whose total changed"
        second = _strict(proc.stdout.readline())
        assert second["mem_total_gib"] == 300.0
        assert second["margin_gib"] == first["margin_gib"]
        assert second["admit"] is False
        _meminfo(tmp_path, 300.0, 100.0)
        rest, err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            proc.kill()
    assert proc.returncode == 0 and err == ""
    assert [_strict(x) for x in rest.splitlines() if x][-1]["admit"] is True


def test_the_error_document_names_the_command_the_parser_parsed(
        tmp_path: Path) -> None:
    """Argparse parsed check behind a bad word and only refused the
    extra one, so null was less than the tool knew. A bad positional
    in front is different, and only the parser's own state can tell
    the two apart."""
    valid = ("--class", "heavy", "--need-gib", "1",
             "--config", str(_config(tmp_path, "")),
             "--meminfo", str(_meminfo(tmp_path, 200.0, 100.0)))
    for args, command in (
            (("--json", "check", *valid), "check"),
            (("--bogus", "check", "--json", *valid), "check"),
            (("--bogus", "wait", "--json", *valid), "wait"),
            (("bogus", "check", "--json"), None),
            (("", "check", "--json"), None),
            (("--json",), None)):
        done = _cli(tmp_path, *args)
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        assert _strict(done.stdout)["command"] == command, args


def test_an_unrecognized_word_that_is_not_utf8_keeps_stderr_spelling(
        tmp_path: Path) -> None:
    """Argparse writes an unrecognized word as it arrived, unlike a bad
    command or class, which it reprs first. The document escapes the
    lone surrogate, so stderr has to carry that same spelling rather
    than the raw byte -- in plain mode too, where there's no document
    to disagree with and the ordinary form simply wasn't UTF-8."""
    valid = [b"--class", b"heavy", b"--need-gib", b"1",
             b"--config", os.fsencode(_config(tmp_path, "")),
             b"--meminfo", os.fsencode(_meminfo(tmp_path, 200.0, 100.0))]
    for args in ([b"check", *valid, b"--json", b"--\xff"],
                 [b"check", *valid, b"--json", b"\xff"],
                 [b"--\xff", b"check", *valid, b"--json"]):
        done = subprocess.run(
            [os.fsencode(sys.executable), os.fsencode(SCRIPT), *args],
            capture_output=True)
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        message = str(_strict(done.stdout.decode("utf-8"))["message"])
        assert "\\udcff" in message, message
        assert message.encode("utf-8") in done.stderr, done.stderr
        assert b"\xff" not in done.stderr
        done.stderr.decode("utf-8")  # stderr is text a caller can read
    plain = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"check", *valid, b"--\xff"], capture_output=True)
    assert plain.returncode == 2 and plain.stdout == b""
    assert b"--\\udcff" in plain.stderr and b"\xff" not in plain.stderr
    plain.stderr.decode("utf-8")
