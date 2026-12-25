"""The report-only translator (#3148), judged from spool fixtures."""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import validate_request as vr  # noqa: E402

SHA = "a" * 40


def _entry(**changes: object) -> dict[str, object]:
    entry: dict[str, object] = {
        "schema": vr.SPOOL_SCHEMA,
        "run_id": "r1",
        "kind": "gate",
        "argv": ["python3", "scripts/validate.py", "--keep-going",
                 "--evidence-dir", "/state/evidence/r1"],
        "gate_options": {"class": "shared", "rerun": False, "priority": "normal"},
        "environment": {"modelled": {}, "present": [], "invalid": [],
                        "validate_env": {"keys": [], "values_sha256": None}},
        "identity": {"head_sha": SHA, "tree_at_start": "c" * 40,
                     "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40},
        "head_tree_sha": "c" * 40,
        "spool_facts": {"recognised_validate": True, "effective_base": "origin/main",
                        "effective_base_ref_sha": "b" * 40,
                        "effective_merge_base_sha": "d" * 40,
                        "duplicate_options": []},
        "plan": {"mode": "path", "options": {"keep_going": True},
                 "phases": {"main": ["a.step"], "gate_exclusive": []}},
        "gate_date": "2026-12-16",
        "ledger_row": {"preflight": "passed", "verdict": "pass", "exit_code": 0, "known_red_list_blob": "blob",
                       "failed_steps": []},
    }
    entry.update(changes)
    return entry


def test_the_common_landing_shape_translates_without_a_literal_base() -> None:
    request = vr.translate(_entry())
    assert request["kind"] == "shadow-gate" and request["selection"] == "path"
    assert request["identity"]["base_ref_sha"] == "b" * 40  # type: ignore[index]
    assert "credited" not in json.dumps(request)


def test_refusals_name_the_shape_they_cannot_carry() -> None:
    cases = [
        (_entry(argv=["python3", "scripts/validate.py", "--all"]), "unsupported-option:--all"),
        (_entry(head_tree_sha="e" * 40), "dirty-tree"),
        (_entry(spool_facts={}), "unsupported-command"),
        (_entry(plan={"mode": "path", "phases": {
            "main": ["cross.dagrun.live-scope"], "gate_exclusive": []}}),
         "ineligible-step:cross.dagrun.live-scope"),
        (_entry(environment={"modelled": {}, "present": ["VALIDATE_DAGRUN_FLAGS"],
                             "invalid": [], "validate_env": {}}),
         "unsupported-environment:VALIDATE_DAGRUN_FLAGS"),
    ]
    for entry, reason in cases:
        with pytest.raises(vr.Refusal, match=reason.replace(".", r"\.")):
            vr.translate(entry)


def test_reruns_preflight_and_free_text(tmp_path: Path) -> None:
    rerun = _entry(
        kind="exclusive-rerun", plan=None, rescues_run_id="gate-1",
        gate_options={"class": "exclusive", "rerun": True,
                      "priority_reason": "owner asked in words"},
        argv=["/repo/common/bin/dagrun", "run", "--dag", "/repo/validation.dag.yaml",
              "--keep-going", "--selected=a.step,b.step"])
    request = vr.translate(rerun)
    assert request["selected_steps"] == ["a.step", "b.step"]
    assert "owner asked" not in json.dumps(request)
    with pytest.raises(vr.Refusal, match="unsupported-rerun-option"):
        vr.translate(_entry(
            rescues_run_id="gate-1", gate_options={"rerun": True},
            argv=["dagrun", "run", "--dag", "validation.dag.yaml",
                  "--no-profile", "--selected", "a.step"]))

    refused = _entry(kind="preflight-refused", plan=None,
                     ledger_row={"preflight": "failed", "failed_steps": ["x.check"]})
    assert vr.translate(refused)["stop_after_preflight"] is True
    for name, entry in (("a", _entry()), ("b", refused), ("c", _entry(spool_facts={}))):
        (tmp_path / f"{name}.json").write_text(json.dumps(entry), encoding="utf-8")
    (tmp_path / "counters.json").write_text('{"dropped_bounds": 2}', encoding="utf-8")
    result = vr.report(tmp_path)
    assert result["entries"] == 3 and result["translated"] == 2
    assert result["refusals"] == {"unsupported-command": 1}
    assert vr.main(["report", str(tmp_path)]) == 0


def test_identity_disagreement_refuses() -> None:
    cases = [
        _entry(spool_facts={"recognised_validate": True,
                            "effective_base_ref_sha": "e" * 40}),
        _entry(spool_facts={"recognised_validate": True,
                            "effective_merge_base_sha": "e" * 40}),
        _entry(receipt={"identity": {"head_sha": SHA, "tree_at_start": "c" * 40,
                                     "base_ref_sha": "e" * 40}}),
        _entry(receipt={"identity": {"head_sha": "e" * 40}}),
        _entry(ledger_row={"head_sha": "e" * 40}),
        _entry(ledger_row={"base_ref_sha": "e" * 40}),
    ]
    for entry in cases:
        with pytest.raises(vr.Refusal, match="identity-disagreement"):
            vr.translate(entry)
    agreeing = _entry(receipt={"identity": {
        "head_sha": SHA, "tree_at_start": "c" * 40,
        "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40}})
    assert vr.translate(agreeing)["identity"]["merge_base_sha"] == "d" * 40  # type: ignore[index]
    old = _entry(identity={"head_sha": SHA, "tree_at_start": "c" * 40,
                           "base_ref_sha": None, "merge_base_sha": None})
    with pytest.raises(vr.Refusal, match="identity-unbound"):
        vr.translate(old)


def _strict(text: str) -> object:
    def _bad(name: str) -> object:
        raise ValueError(name)
    value = json.loads(text, parse_constant=_bad)
    assert not any(0xD800 <= ord(c) <= 0xDFFF for c in text)
    return value


def test_a_malformed_entry_is_a_counted_refusal_never_a_crash() -> None:
    """#3443 validate-request-cli: the argv length check compared a list
    with itself, and neighbours crashed or silently dropped the field
    that should have refused. The sampler inherits translate(), so one
    poison entry blocked its ingest rather than counting an exclusion."""
    facts = {"recognised_validate": True, "duplicate_options": [123]}
    cases = [
        (_entry(argv=["python3", 123, "scripts/validate.py"]), "argv-not-strings"),
        (_entry(argv=["python3", "v.py", "--keep-going=true"]),
         "unsupported-option:--keep-going"),
        (_entry(argv=["python3", "v.py", "--base"]), "malformed-option:--base"),
        (_entry(argv=["python3", "v.py", "--evidence-dir="]),
         "malformed-option:--evidence-dir"),
        (_entry(environment={"modelled": {}, "present": "VALIDATE_DAGRUN_FLAGS",
                             "invalid": [], "validate_env": {}}),
         "malformed-entry:environment.present"),
        (_entry(environment={"modelled": {}, "present": [], "invalid": [123],
                             "validate_env": {}}),
         "malformed-entry:environment.invalid"),
        (_entry(spool_facts=facts), "malformed-entry:duplicate_options"),
        (_entry(plan={"mode": "path", "phases": {"main": ["a.step"],
                                                 "gate_exclusive": [123]}}),
         "malformed-entry:plan.phases"),
        (_entry(plan={"mode": "path", "phases": {"main": [123],
                                                 "gate_exclusive": []}}),
         "malformed-entry:plan.phases"),
        (_entry(run_id=123), "missing-run-id"),
        (_entry(environment={"modelled": "heavy", "present": [], "invalid": [],
                             "validate_env": {}}),
         "malformed-entry:environment.modelled"),
        (_entry(identity={"head_sha": SHA, "tree_at_start": "c" * 40,
                          "base_ref_sha": "b" * 40, "merge_base_sha": {"x": 1}},
                spool_facts={"recognised_validate": True}),
         "missing-identity:merge_base_sha"),
        (_entry(gate_options={"class": "shared", "memory_need_gib": float("nan")}),
         "request-not-json"),
        (_entry(run_id="\ud800"), "request-not-json"),
        (_entry(kind="preflight-refused", plan=None,
                ledger_row={"preflight": "failed", "failed_steps": [123]}),
         "malformed-entry:failed_steps"),
    ]
    for entry, reason in cases:
        with pytest.raises(vr.Refusal) as caught:
            vr.translate(entry)
        assert caught.value.reason == reason
    # Free text is hashed away, so a lone surrogate there isn't a crash
    # and doesn't reach the request.
    hashed = vr.translate(_entry(gate_options={
        "class": "shared", "priority_reason": "\ud800owner"}))
    _strict(json.dumps(hashed, allow_nan=False))
    # A reason is one bounded token: an entry can't forge report lines.
    for entry in (
            _entry(plan={"mode": "all\n  refused 999: fake",
                         "phases": {"main": [], "gate_exclusive": []}}),
            _entry(argv=["python3", "v.py", "--x\n  refused 999: fake"]),
            _entry(plan={"mode": {"deep": "x" * 500},
                         "phases": {"main": [], "gate_exclusive": []}})):
        with pytest.raises(vr.Refusal) as caught:
            vr.translate(entry)
        assert "\n" not in caught.value.reason
        assert len(caught.value.reason) <= 120
    # Neighbours of every field above: a request or a Refusal, nothing else.
    junk: list[object] = [None, True, 123, 1.5, float("inf"), "x", [123],
                          {"x": float("nan")}, ["--all"], "\ud800"]
    for value in junk:
        for field in ("argv", "gate_options", "environment", "identity",
                      "spool_facts", "plan", "ledger_row", "run_id", "kind"):
            try:
                request = vr.translate(_entry(**{field: value}))
            except vr.Refusal:
                continue
            _strict(json.dumps(request, allow_nan=False))


def test_report_counts_unreadable_entries_without_hanging(tmp_path: Path) -> None:
    import os
    import subprocess
    (tmp_path / "good.json").write_text(json.dumps(_entry()), encoding="utf-8")
    (tmp_path / "deep.json").write_text(
        '{"a":' * 10000 + "1" + "}" * 10000, encoding="utf-8")
    (tmp_path / "big.json").write_text("9" * 6000, encoding="utf-8")
    (tmp_path / "nan.json").write_text(
        '{"schema": NaN}', encoding="utf-8")
    (tmp_path / "poison.json").write_text(json.dumps(_entry(environment={
        "modelled": {}, "present": [], "invalid": [123], "validate_env": {}})),
        encoding="utf-8")
    os.mkfifo(tmp_path / "fifo.json")
    os.mkfifo(tmp_path / "counters.json")
    script = Path(__file__).resolve().parents[2] / "scripts/validate_request.py"
    done = subprocess.run(
        [sys.executable, str(script), "report", str(tmp_path), "--json"],
        capture_output=True, text=True, timeout=10)
    assert done.returncode == 0, done.stderr
    result = _strict(done.stdout)
    assert isinstance(result, dict)
    assert result["schema"] == "validate-request-report/v1"
    assert result["command"] == "report"
    assert result["entries"] == 6 and result["translated"] == 1
    assert result["refusals"] == {
        "malformed-entry:environment.invalid": 1, "unreadable-entry": 4}
    assert result["spool_counters"] == {}


def test_the_json_cli_answers_a_refusal_too(tmp_path: Path) -> None:
    import os
    import subprocess
    script = Path(__file__).resolve().parents[2] / "scripts/validate_request.py"

    def run(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, str(script), *args],
                              capture_output=True, text=True, timeout=10,
                              cwd=tmp_path)
    (tmp_path / "a.json").write_text(json.dumps(_entry()), encoding="utf-8")
    for args in (("report", "", "--json"),          # empty isn't the cwd
                 ("report", str(tmp_path / "missing"), "--json"),
                 ("report", str(tmp_path / "a.json"), "--json"),
                 ("report", "--json"),               # the parser's own error
                 ("bogus", str(tmp_path), "--json")):
        done = run(*args)
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        document = _strict(done.stdout)
        assert isinstance(document, dict)
        assert document["schema"] == "validate-request-error/v1"
        assert document["exit_code"] == 2
        assert document["message"] in done.stderr
    assert _strict(run("report", "--json").stdout)["command"] == "report"  # type: ignore[index]
    assert _strict(run("bogus", "x", "--json").stdout)["command"] is None  # type: ignore[index]
    # --json behind --, or as a value, earns no document.
    plain = run("report", "--", "--json")
    assert plain.returncode == 2 and plain.stdout == ""
    # Abbreviations don't exist, so --jso can't print a document with a
    # spool and refuse with prose alone without one. A doubled --json
    # still reads as written, the way validate's own switches do.
    short = run("report", str(tmp_path), "--jso")
    assert short.returncode == 2 and short.stdout == ""
    named = run("report", str(tmp_path), "--jso", "--json")
    assert named.returncode == 2
    assert _strict(named.stdout)["schema"] == "validate-request-error/v1"  # type: ignore[index]
    assert run("report", str(tmp_path), "--json", "--json").returncode == 0
    # An unreadable spool refuses rather than reporting an empty one.
    if os.geteuid() != 0:
        locked = tmp_path / "locked"; locked.mkdir()
        os.chmod(locked, 0)
        try:
            done = run("report", str(locked), "--json")
        finally:
            os.chmod(locked, 0o755)
        assert done.returncode == 2
        assert _strict(done.stdout)["schema"] == "validate-request-error/v1"  # type: ignore[index]
    # Plain success keeps its shape, and a write nobody receives exits 2.
    done = run("report", str(tmp_path))
    assert done.returncode == 0 and "1 entries, 1 translated" in done.stdout
    if Path("/dev/full").exists():
        with open("/dev/full", "w", encoding="utf-8") as full:
            lost = subprocess.run(
                [sys.executable, str(script), "report", str(tmp_path), "--json"],
                stdout=full, capture_output=False, stderr=subprocess.PIPE,
                text=True, timeout=10)
        assert lost.returncode == 2 and "cannot write" in lost.stderr


def _refusal(entry: dict[str, object]) -> str:
    with pytest.raises(vr.Refusal) as caught:
        vr.translate(entry)
    return caught.value.reason


def test_a_null_isnt_an_absent_field_and_a_newline_isnt_a_token() -> None:
    """The cold review's spellings of the original bug. A null phase
    read as an empty one because the list check couldn't tell absence
    from a present null, and ``$`` let one trailing newline past the
    token, hash and tag patterns alike, the ineligible rerun tag
    included."""
    def plan(phases: object, mode: object = "path") -> dict[str, object]:
        return _entry(plan={"mode": mode, "phases": phases})
    cases = [
        (plan({"main": ["a.step"], "gate_exclusive": None}),
         "malformed-entry:plan.phases"),
        (plan({"main": None, "gate_exclusive": []}),
         "malformed-entry:plan.phases"),
        (plan(None), "malformed-entry:plan.phases"),
        # An extra phase can't carry the ineligible step whole: the
        # nightly partition already judges exactly these two keys.
        (plan({"main": ["a.step"], "gate_exclusive": [],
               "other": ["cross.dagrun.live-scope"]}),
         "malformed-entry:plan.phases"),
        # The sampler counts phase lengths toward its broad-green
        # threshold, so a step repeated 200 times isn't inert.
        (plan({"main": ["a.step"] * 200, "gate_exclusive": []}),
         "malformed-entry:plan.phases"),
        (plan({"main": ["a.step"], "gate_exclusive": ["a.step"]}),
         "malformed-entry:plan.phases"),
        (plan({"main": ["cross.dagrun.live-scope\n"], "gate_exclusive": []}),
         "malformed-entry:plan.phases"),
        (plan({"main": [""], "gate_exclusive": []}),
         "malformed-entry:plan.phases"),
        (plan({"main": ["a,step"], "gate_exclusive": []}),
         "malformed-entry:plan.phases"),
        (_entry(environment={"present": None}),
         "malformed-entry:environment.present"),
        (_entry(environment={"invalid": None}),
         "malformed-entry:environment.invalid"),
        (_entry(environment={"modelled": None}),
         "malformed-entry:environment.modelled"),
        (_entry(environment={"validate_env": None}),
         "malformed-entry:environment.validate_env"),
        (_entry(environment=None), "malformed-entry:environment"),
        (_entry(spool_facts={"recognised_validate": True,
                             "duplicate_options": None}),
         "malformed-entry:duplicate_options"),
        (_entry(kind="preflight-refused", plan=None,
                ledger_row={"preflight": "failed", "failed_steps": None}),
         "malformed-entry:failed_steps"),
        (_entry(kind="preflight-refused", plan="gone",
                ledger_row={"preflight": "failed", "failed_steps": []}),
         "malformed-entry:plan"),
        (_entry(ledger_row=None), "malformed-entry:ledger_row"),
        (_entry(gate_options=None), "malformed-entry:gate_options"),
        (_entry(spool_facts=None), "malformed-entry:spool_facts"),
        (_entry(receipt="gone"), "malformed-entry:receipt"),
        (_entry(receipt={"identity": None}),
         "malformed-entry:receipt.identity"),
        # One trailing newline, with nothing after it to forge a line.
        (plan({"main": [], "gate_exclusive": []}, mode="all\n"),
         "selection-not-landing-shaped:unprintable"),
        (_entry(argv=["python3", "v.py", "--all\n"]),
         "unsupported-option:unprintable"),
        (_entry(identity={"head_sha": SHA + "\n", "tree_at_start": "c" * 40,
                          "base_ref_sha": "b" * 40,
                          "merge_base_sha": "d" * 40}),
         "missing-identity:head_sha"),
        (_entry(identity={"head_sha": SHA, "tree_at_start": "c" * 40,
                          "base_ref_sha": "b" * 40,
                          "merge_base_sha": "d" * 40 + "\n"},
                spool_facts={"recognised_validate": True}),
         "missing-identity:merge_base_sha"),
    ]
    for entry, reason in cases:
        assert _refusal(entry) == reason
    for tag in ("cross.dagrun.live-scope\n", "a.step\n"):
        rerun = _entry(kind="exclusive-rerun", plan=None,
                       rescues_run_id="gate-1", gate_options={"rerun": True},
                       argv=["dagrun", "run", "--dag", "validation.dag.yaml",
                             f"--selected={tag}"])
        assert _refusal(rerun) == "rerun-step-tag"
    # Absence still means absence where the writer may not have written
    # the field at all, and a receipt may be null by the writer's hand.
    bare = _entry(environment={}, spool_facts={"recognised_validate": True},
                  receipt=None)
    assert vr.translate(bare)["kind"] == "shadow-gate"
    without = _entry()
    del without["environment"]
    assert vr.translate(without)["kind"] == "shadow-gate"
    refused = _entry(kind="preflight-refused", plan=None,
                     ledger_row={"preflight": "failed"})
    assert vr.translate(refused)["preflight_failed_steps"] == []
    # A huge integer the decoder wouldn't produce still reaches
    # translate() through the sampler, so judging it can't stringify it.
    huge = _entry(ledger_row={"preflight": "passed",
                              "local_preflight": 10 ** 6000})
    assert _refusal(huge) == "request-not-json"
    # Strict doesn't mean only Python. serde_json refuses the 128th
    # container, so 127 is its deepest readable document, and the
    # report wraps a request in a root and a list on top of that. The
    # request's own three levels sit above the modelled environment
    # here, which leaves 122 more before the wrapped report is full.
    def nested(levels: int) -> dict[str, object]:
        deep: dict[str, object] = {}
        current = deep
        for _ in range(levels):
            child: dict[str, object] = {}
            current["a"] = child
            current = child
        return _entry(environment={"modelled": deep})
    _strict(json.dumps(vr.translate(nested(122)), allow_nan=False))
    assert _refusal(nested(123)) == "request-not-json"
    # Integers stay where serde's Number holds them exactly. Past
    # u64 it reads a lossy f64 until 10**309, which it refuses
    # outright, and the report's own decoder happily produces both.
    for value in (2 ** 64 - 1, -(2 ** 63)):
        assert vr.translate(_entry(granted_cpus=value))["kind"] == "shadow-gate"
    for value in (2 ** 64, -(2 ** 63) - 1, 10 ** 309, 10 ** 4000):
        assert _refusal(_entry(granted_cpus=value)) == "request-not-json"
        assert _refusal(_entry(ledger_row={"local_preflight": value})) == \
            "request-not-json"
    assert _refusal(_entry(environment={"modelled": {1: "x"}})) == \
        "request-not-json"
    # Neighbours of the nested fields themselves, not only the top
    # level: a request a strict caller can read back, or a Refusal.
    import copy
    junk: list[object] = [None, True, 123, 1.5, float("inf"), float("nan"),
                          "x", "x\n", [123], [None], {"x": float("nan")},
                          "\ud800", ["\ud800"], 10 ** 6000]
    paths = [("argv",), ("run_id",), ("kind",), ("plan",), ("receipt",),
             ("gate_options", "class"), ("environment", "present"),
             ("environment", "invalid"), ("environment", "modelled"),
             ("environment", "validate_env"), ("identity", "head_sha"),
             ("identity", "merge_base_sha"),
             ("spool_facts", "duplicate_options"),
             ("ledger_row", "failed_steps"),
             ("ledger_row", "local_preflight"), ("plan", "mode"),
             ("plan", "phases"), ("plan", "phases", "main"),
             ("plan", "phases", "gate_exclusive")]
    for junk_value in junk:
        for path in paths:
            entry = copy.deepcopy(_entry())
            target = entry
            for key in path[:-1]:
                target = target[key]  # type: ignore[assignment]
            target[path[-1]] = copy.deepcopy(junk_value)
            try:
                request = vr.translate(entry)
            except vr.Refusal:
                continue
            _strict(json.dumps(request, allow_nan=False))


def test_a_run_that_couldnt_have_run_doesnt_translate() -> None:
    """Short options are the real parser's, and so are the verbs. It
    prints help for -h, refuses -x, and won't take either as a separate
    value, while a bare - and a negative number aren't options to it
    at all — which makes them unexpected arguments once the verb split
    has had its say, not runs that ran."""
    cases = [
        (["python3", "v.py", "-h"], "unsupported-option:-h"),
        (["python3", "v.py", "-x"], "unsupported-option:-x"),
        (["python3", "v.py", "-1x"], "unsupported-option:-1x"),
        (["python3", "v.py", "-?"], "unsupported-option:unprintable"),
        (["python3", "v.py", "--"], "unsupported-option:--"),
        # The verb forms aren't permissive positionals. _split_verb
        # turns all into --all, commit and range demand a value that
        # may not start with a dash, and anything positional that
        # survives the split is unexpected. A preflight refusal is
        # where this bites, because no plan exists to save it.
        (["python3", "v.py", "all"], "unsupported-option:--all"),
        (["python3", "v.py", "all", "--keep-going"],
         "unsupported-option:--all"),
        (["python3", "v.py", "adv", "all"], "unexpected-argument:all"),
        (["python3", "v.py", "adv", "--all"], "unsupported-option:--all"),
        (["python3", "v.py", "commit"], "missing-verb-value:commit"),
        (["python3", "v.py", "range"], "missing-verb-value:range"),
        (["python3", "v.py", "commit", "-"], "missing-verb-value:commit"),
        (["python3", "v.py", "commit", "-1"], "missing-verb-value:commit"),
        (["python3", "v.py", "commit", "abc", "extra"],
         "unexpected-argument:extra"),
        (["python3", "v.py", "commit", "abc", "--base", "x"],
         "verb-combination:--base"),
        (["python3", "v.py", "range", "a..b", "--base=x"],
         "verb-combination:--base"),
        (["python3", "v.py", "bogus"], "unexpected-argument:bogus"),
        (["python3", "v.py", "--keep-going", "bogus"],
         "unexpected-argument:bogus"),
        (["python3", "v.py", "-"], "unexpected-argument:-"),
        (["python3", "v.py", "-1"], "unexpected-argument:-1"),
        (["python3", "v.py", ""], "unexpected-argument:unprintable"),
        (["python3", "v.py", "--base", "-."], "malformed-option:--base"),
        # The matcher every supported parser accepts, not the newest
        # one's. 3.14 reads a negative number by its prefix, 3.10 and
        # 3.12 don't, and an entry often can't prove its interpreter,
        # so the ambiguous spellings refuse by name. The evidence
        # directory is the one with no identity guard behind it.
        (["python3", "v.py", "--base", "-1x"], "malformed-option:--base"),
        (["python3", "v.py", "--base", "-1e5"], "malformed-option:--base"),
        (["python3", "v.py", "--base", "-1."], "malformed-option:--base"),
        (["python3", "v.py", "--base", "-.5x"], "malformed-option:--base"),
        (["python3", "v.py", "--base", "-1_0"], "malformed-option:--base"),
        (["python3", "v.py", "--evidence-dir", "-1x"],
         "malformed-option:--evidence-dir"),
        (["/opt/platform/bin/python3.12", "v.py",
          "--evidence-dir", "-1x"], "malformed-option:--evidence-dir"),
        # The interpreter scan takes the same intersection: -P and -L
        # aren't cluster letters on every supported CPython, and the
        # hash option has exactly three values.
        (["python3", "-P", "v.py"], "unsupported-command"),
        (["python3", "-L", "v.py"], "unsupported-command"),
        (["python3.10", "-P", "scripts/validate.py"],
         "unsupported-command"),
        (["python3.15", "-L", "scripts/validate.py"],
         "unsupported-command"),
        (["python3", "-uP", "v.py"], "unsupported-command"),
        (["python3", "--check-hash-based-pycs", "bogus", "v.py"],
         "unsupported-command"),
        (["python3", "--check-hash-based-pycs", "ALWAYS", "v.py"],
         "unsupported-command"),
        (["python3", "v.py", "commit", "abc", "-h"],
         "unsupported-option:-h"),
        (["python3", "v.py", "--base", "-h"], "malformed-option:--base"),
        (["python3", "v.py", "--base", "-x"], "malformed-option:--base"),
        (["python3", "v.py", "--evidence-dir", "-h"],
         "malformed-option:--evidence-dir"),
        (["python3", "v.py", "--base", "--keep-going"],
         "malformed-option:--base"),
        (["python3"], "unsupported-command"),
        (["python3", "-u"], "unsupported-command"),
        (["python3", "-c", "v.py"], "unsupported-command"),
    ]
    for argv, reason in cases:
        assert _refusal(_entry(argv=argv)) == reason
    # What the parser does take keeps translating, the interpreter's
    # own options included: gate.py recognised those launches, so
    # refusing every single dash would lose real runs.
    for argv in (
            ["python3", "v.py", "--base", "-"],
            ["python3", "v.py", "--base", "-1", "--keep-going"],
            ["python3", "v.py", "--base=-h"],
            # Values on every supported parser, the trailing newline
            # included: the old matcher's $ sees to that one, which is
            # why this pattern keeps it.
            ["python3", "v.py", "--base", "-1.5"],
            ["python3", "v.py", "--base", "-.5"],
            ["python3", "v.py", "--base", "-1\n"],
            ["python3", "v.py", "--base", "-١"],
            ["python3", "--check-hash-based-pycs", "never", "v.py"],
            ["python3", "--check-hash-based-pycs", "default", "v.py"],
            ["python3", "-X", "dev", "v.py"],
            ["python3", "v.py", "commit", "abc", "--keep-going"],
            ["python3", "v.py", "range", "a..b", "--cross-all"],
            ["python3", "v.py", "adv", "--keep-going"],
            # An empty commit value leaves _main with no change at
            # all, so --base beside it is the run the parser accepted.
            ["python3", "v.py", "commit", "", "--base", "x"],
            ["python3", "-u", "scripts/validate.py", "--keep-going"],
            ["/usr/bin/python3.12", "-W", "ignore", "scripts/validate.py"],
            ["python3", "--check-hash-based-pycs", "always",
             "scripts/validate.py"],
            ["python3", "--", "scripts/validate.py", "--keep-going"],
            ["scripts/validate.py", "--keep-going"]):
        assert vr.translate(_entry(argv=argv))["kind"] == "shadow-gate", argv
    # The two spellings of one preflight refusal land on the same
    # side of the sampler's denominator now.
    for argv in (["python3", "v.py", "all"], ["python3", "v.py", "--all"],
                 ["python3", "v.py", "bogus"]):
        refused = _entry(kind="preflight-refused", plan=None, argv=argv,
                         ledger_row={"preflight": "failed",
                                     "failed_steps": ["x.check"]})
        with pytest.raises(vr.Refusal):
            vr.translate(refused)


def test_the_regular_file_check_and_the_open_are_the_same_act(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """A name swapped for a FIFO between a path check and a blocking
    open would hang the report the check set out to protect, and lanes
    replace entries in that directory as a matter of course. The swap
    here happens inside the open itself, which is the latest moment
    a race could choose."""
    import os
    target = tmp_path / "a.json"
    target.write_text(json.dumps(_entry()), encoding="utf-8")
    real_open = os.open
    swapped = False

    def swapping(path: object, flags: int, *args: object,
                 **kwargs: object) -> int:
        nonlocal swapped
        if Path(str(path)) == target and not swapped:
            swapped = True
            assert flags & os.O_NONBLOCK
            target.unlink()
            os.mkfifo(target)
        return real_open(path, flags, *args, **kwargs)  # type: ignore[arg-type]
    monkeypatch.setattr(os, "open", swapping)
    result = vr.report(tmp_path)
    assert swapped
    assert result["entries"] == 1 and result["translated"] == 0
    assert result["refusals"] == {"unreadable-entry": 1}


def test_the_wrapped_report_is_the_strict_document(tmp_path: Path) -> None:
    """Judging a request and the counters in isolation isn't enough,
    because the report wraps both and calls the result strict. A
    request at its deepest and counters at theirs still leave one
    document serde_json can read, and counters past their bound, or
    carrying an integer it can't hold, read as none."""
    def deep(levels: int) -> dict[str, object]:
        root: dict[str, object] = {}
        current = root
        for _ in range(levels):
            child: dict[str, object] = {}
            current["a"] = child
            current = child
        return root

    def depth(value: object) -> int:
        if isinstance(value, dict):
            return 1 + max([depth(child) for child in value.values()]
                           or [0])
        if isinstance(value, list):
            return 1 + max([depth(child) for child in value] or [0])
        return 0
    # 122 modelled levels under the request's three, and counters
    # 126 containers deep on their own.
    entry = _entry(environment={"modelled": deep(122)})
    (tmp_path / "a.json").write_text(json.dumps(entry), encoding="utf-8")
    (tmp_path / "counters.json").write_text(
        json.dumps(deep(125)), encoding="utf-8")
    import subprocess
    script = Path(__file__).resolve().parents[2] / "scripts/validate_request.py"
    done = subprocess.run(
        [sys.executable, str(script), "report", str(tmp_path), "--json"],
        capture_output=True, text=True, timeout=10)
    assert done.returncode == 0, done.stderr
    document = _strict(done.stdout)
    assert isinstance(document, dict)
    assert document["translated"] == 1 and document["spool_counters"]
    assert depth(document) == 127
    for counters in (json.dumps(deep(126)), '{"x": ' + str(10 ** 309) + "}",
                     '{"x": ' + str(2 ** 64) + "}"):
        (tmp_path / "counters.json").write_text(counters, encoding="utf-8")
        assert vr.report(tmp_path)["spool_counters"] == {}
