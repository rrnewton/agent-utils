"""Tests for the pr-landing-planner CLI surface (in-process, stdlib capture)."""

from __future__ import annotations

import contextlib
import io
import json
import re
import subprocess
import sys
from pathlib import Path

import pytest

from pr_landing_planner import __version__
from pr_landing_planner.cli import PROG, _load_userguide, main


def _capture(args: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = main(args)
    return rc, out.getvalue(), err.getvalue()


def _example(name: str) -> str:
    return str(Path(__file__).resolve().parent.parent / "pr_landing_planner" / "examples" / name)


DEMO = _example("pr-landing-demo.yaml")
FLAKY = _example("flaky-signatures.yaml")


def test_no_args_prints_help() -> None:
    rc, out, _ = _capture([])
    assert rc == 0
    assert PROG in out and "quickstart" in out


def test_quickstart_is_self_contained() -> None:
    rc, out, _ = _capture(["quickstart"])
    assert rc == 0
    for marker in ("five red classifications", "Per-PR actions", "Output formats", "Exit codes", "Demo fixture"):
        assert marker in out
    assert "none,labels,command" in out
    assert "beads" not in out.lower()


def test_quickstart_emit_demo_is_loadable() -> None:
    rc, out, _ = _capture(["quickstart", "--emit-demo"])
    assert rc == 0 and "prs:" in out


def test_priority_hook_errors_are_controlled() -> None:
    rc, out, err = _capture(["plan", "--fixture", DEMO, "--priority-source", "command"])
    assert rc == 2 and out == ""
    assert "requires a non-empty command" in err

    rc, out, err = _capture(
        [
            "plan",
            "--fixture",
            DEMO,
            "--priority-source",
            "command",
            "--priority-cmd",
            "printf 9223372036854775808",
        ]
    )
    assert rc == 2 and out == ""
    assert "signed 64-bit ASCII integer" in err


def test_userguide_prints_embedded_guide() -> None:
    rc, out, _ = _capture(["--userguide"])
    assert rc == 0
    assert out == _load_userguide()
    assert len(out) > 3000
    assert "pr-landing-planner" in out


def test_plan_human_all_classes() -> None:
    rc, out, _ = _capture(
        [
            "plan",
            "--fixture",
            DEMO,
            "--flaky-signatures",
            FLAKY,
            "--freshness-max-behind",
            "0",
        ]
    )
    assert rc == 0
    assert "land-now" in out
    assert "rebase-then-land" in out
    assert "refire-stale-gate" in out
    assert "refire-ci" in out
    assert "escalate-runner-outage" in out
    assert "SYSTEMIC RUNNER OUTAGE" in out
    assert "Parallel-safe groups" in out


def test_plan_json_is_valid_and_has_schema() -> None:
    rc, out, _ = _capture(["plan", "--fixture", DEMO, "--flaky-signatures", FLAKY, "--format", "json"])
    assert rc == 0
    obj = json.loads(out)
    assert obj["repository"] == "OWNER/NAME"
    assert set(obj["plan"]) >= {"parallel_safe_groups", "land_now", "order", "per_pr_actions"}
    assert 1043 in obj["plan"]["land_now"]
    # Behind the base is not a reroute reason by default...
    behind = next(item for item in obj["plan"]["per_pr_actions"] if item["pr"] == 987)
    assert behind["action"] == "land-now"
    # ...but a caller that asks for a freshness bound still gets the reroute and
    # its wording, so this keeps that path covered rather than dropping it.
    rc_strict, out_strict, _ = _capture(
        ["plan", "--fixture", DEMO, "--flaky-signatures", FLAKY, "--format", "json",
         "--freshness-max-behind", "0"]
    )
    assert rc_strict == 0
    behind_strict = next(
        item for item in json.loads(out_strict)["plan"]["per_pr_actions"] if item["pr"] == 987
    )
    assert behind_strict["action"] == "rebase-then-land"
    assert "rebase before landing" in behind_strict["why"]
    assert 1049 in obj["diagnostics"]["flaky_reds"]
    assert obj["diagnostics"]["outage_suspected"] is True
    # Deterministic: identical bytes on a second run.
    _, out2, _ = _capture(["plan", "--fixture", DEMO, "--flaky-signatures", FLAKY, "--format", "json"])
    assert out == out2


def test_plan_archives_json_to_disk_when_archive_dir_set(tmp_path: Path) -> None:
    archive = tmp_path / "plans"
    rc, out, err = _capture(
        ["plan", "--fixture", DEMO, "--format", "json", "--archive-dir", str(archive)]
    )
    assert rc == 0
    # The path is announced on STDERR (stdout stays pure JSON) and the file really exists.
    assert "NOTE: plan archived to" in err
    written = sorted(archive.glob("plan-*.json"))
    assert len(written) == 1
    announced = err.split("NOTE: plan archived to", 1)[1].strip().splitlines()[0]
    assert Path(announced) == written[0]
    # The archived artifact is the canonical machine schema, byte-identical to stdout json.
    assert written[0].read_text(encoding="utf-8") == out


def test_plan_archives_even_for_human_format(tmp_path: Path) -> None:
    archive = tmp_path / "plans"
    rc, _, err = _capture(
        ["plan", "--fixture", DEMO, "--format", "human", "--archive-dir", str(archive)]
    )
    assert rc == 0
    written = sorted(archive.glob("plan-*.json"))
    assert len(written) == 1
    obj = json.loads(written[0].read_text(encoding="utf-8"))
    assert obj["repository"] == "OWNER/NAME"
    assert "NOTE: plan archived to" in err


def test_plan_no_archive_and_fixture_default_leave_no_files(tmp_path: Path) -> None:
    # --no-archive suppresses archiving even with an explicit dir.
    rc, _, err = _capture(
        ["plan", "--fixture", DEMO, "--archive-dir", str(tmp_path), "--no-archive"]
    )
    assert rc == 0
    assert list(tmp_path.glob("plan-*.json")) == []
    assert "NOTE: plan archived to" not in err
    # A bare --fixture run (no --archive-dir) archives nothing and stays stderr-clean.
    rc2, _, err2 = _capture(["plan", "--fixture", DEMO, "--format", "json"])
    assert rc2 == 0
    assert "NOTE: plan archived to" not in err2


def test_plan_context_exact_head_bypasses_stale_gate(tmp_path: Path) -> None:
    context = tmp_path / "landing-context.json"
    context.write_text(
        json.dumps(
            {
                "prs": [
                    {
                        "pr": 942,
                        "head_sha": "sha-942",
                        "base_sha": "basesha-integration",
                        "validation_evidence": "clean-validate-record",
                        "validation_authority": "hard-green",
                        "policy_class": "ci-hygiene",
                        "assigned_agent": "agent-a",
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    rc, out, err = _capture(
        [
            "plan",
            "--fixture",
            DEMO,
            "--landing-context",
            str(context),
            "--format",
            "json",
        ]
    )
    assert rc == 0, err
    obj = json.loads(out)
    node = next(item for item in obj["nodes"] if item["pr"] == 942)
    decision = next(item for item in obj["plan"]["per_pr_actions"] if item["pr"] == 942)
    assert node["assigned_agent"] == "agent-a"
    assert node["validation_evidence"] == "clean-validate-record"
    assert node["validation_authority"] == "hard-green"
    assert decision["action"] == "land-now"
    assert "no merge-gate wait" in decision["why"]


def test_plan_actions_has_capturable_summary_and_loud_lines() -> None:
    rc, out, _ = _capture(
        [
            "plan",
            "--fixture",
            DEMO,
            "--flaky-signatures",
            FLAKY,
            "--freshness-max-behind",
            "0",
            "--format",
            "actions",
        ]
    )
    assert rc == 0
    lines = out.splitlines()
    # Bare key=value summary lines (tick-hub `capture: true` lifts these).
    assert "land_now=1" in lines
    assert "outage=1" in lines
    assert any(line.startswith("stale_gates=") for line in lines)
    # Loud diagnostics + per-PR ACTION lines parseable by leading token.
    assert any(line.startswith("ERROR: ci-hosted-runner-outage-systemic") for line in lines)
    assert any(line.startswith("ACTION: land-now pr=1043") for line in lines)
    assert any(line.startswith("NOTE: evaluate-once-race pr=1050") for line in lines)


def test_graph_view() -> None:
    rc, out, _ = _capture(["graph", "--fixture", DEMO])
    assert rc == 0
    assert "Real conflicts" in out and "Stacks" in out
    rc, out, _ = _capture(["graph", "--fixture", DEMO, "--format", "json"])
    obj = json.loads(out)
    assert "conflict_edges" in obj and "plan" not in obj


_MECHANISM_FIXTURE = (
    "repo: OWNER/NAME\n"
    "base: integration\n"
    "prs:\n"
    "  - number: 1567\n"
    "    title: cancel-in-progress on the privileged workflow\n"
    "    head_ref: feat-priv\n"
    "    labels: [mechanism:cancel-in-progress]\n"
    "    changed_files: [.github/workflows/ci-privileged.yml]\n"
    "    checks:\n"
    "      - {name: CI, status: COMPLETED, conclusion: SUCCESS}\n"
    "      - {name: merge-gate, status: COMPLETED, conclusion: SUCCESS}\n"
    "  - number: 1575\n"
    "    title: cancel-in-progress on the portable workflow\n"
    "    head_ref: feat-port\n"
    "    labels: [mechanism:cancel-in-progress]\n"
    "    changed_files: [.github/workflows/ci-portable.yml]\n"
    "    checks:\n"
    "      - {name: CI, status: COMPLETED, conclusion: SUCCESS}\n"
    "      - {name: merge-gate, status: COMPLETED, conclusion: SUCCESS}\n"
)


def test_mechanism_overlap_surfaces_same_slug_without_file_conflict(tmp_path: Path) -> None:
    # #1567 and #1575 both declare mechanism:cancel-in-progress but edit DIFFERENT workflow files:
    # git sees no conflict and no file overlap, yet they change the same mechanism (the real
    # #1567-vs-#1575 near-miss). The semantic dimension must surface the pair anyway.
    fixture = tmp_path / "mechanism.yaml"
    fixture.write_text(_MECHANISM_FIXTURE)
    rc, out, _ = _capture(["plan", "--fixture", str(fixture), "--format", "json"])
    assert rc == 0
    obj = json.loads(out)
    assert obj["mechanism_overlap_edges"] == [
        {"a": 1567, "b": 1575, "mechanisms": ["cancel-in-progress"]}
    ]
    # Invisible to the file-based dimensions — that is exactly why the semantic edge is needed.
    assert obj["conflict_edges"] == []
    assert obj["file_overlap_edges"] == []


def test_mechanism_overlap_is_loud_in_actions_and_human(tmp_path: Path) -> None:
    fixture = tmp_path / "mechanism.yaml"
    fixture.write_text(_MECHANISM_FIXTURE)
    rc, actions, _ = _capture(["plan", "--fixture", str(fixture), "--format", "actions"])
    assert rc == 0
    lines = actions.splitlines()
    assert "mechanism_overlaps=1" in lines
    assert any(
        line.startswith("NOTE: mechanism-overlap prs=1567,1575") for line in lines
    )
    rc, human, _ = _capture(["plan", "--fixture", str(fixture)])
    assert rc == 0
    assert "Mechanism overlaps" in human
    assert "#1567 <-> #1575: cancel-in-progress" in human


def test_no_mechanism_overlap_when_slugs_differ(tmp_path: Path) -> None:
    # Distinct slugs must NOT be paired; only a shared mechanism links two PRs.
    fixture = tmp_path / "distinct.yaml"
    fixture.write_text(
        _MECHANISM_FIXTURE.replace(
            "labels: [mechanism:cancel-in-progress]\n"
            "    changed_files: [.github/workflows/ci-portable.yml]",
            "labels: [mechanism:CI_DAG_JOBS]\n"
            "    changed_files: [.github/workflows/ci-portable.yml]",
        )
    )
    rc, out, _ = _capture(["plan", "--fixture", str(fixture), "--format", "json"])
    assert rc == 0
    assert json.loads(out)["mechanism_overlap_edges"] == []


# A PR declares no mechanism: label at all; the mechanism candidate arrives ONLY as a diff-derived
# symbol, under a DIFFERENT SPELLING in each PR, in DIFFERENT files. The three-stage pipeline must
# still cluster them into ONE bucket by NORMALISING to the same enum value — the collision that raw
# per-string clustering (and every file-based dimension) misses.
_MECHANISM_SYMBOLS_FIXTURE = (
    "repo: OWNER/NAME\n"
    "base: integration\n"
    "prs:\n"
    "  - number: 2001\n"
    "    title: guard concurrency in the workflow\n"
    "    head_ref: feat-workflow\n"
    "    mechanism_symbols: [concurrency.cancel-in-progress]\n"
    "    changed_files: [.github/workflows/ci-a.yml]\n"
    "    checks:\n"
    "      - {name: merge-gate, status: COMPLETED, conclusion: SUCCESS}\n"
    "  - number: 2002\n"
    "    title: add a cancel env var to the runner\n"
    "    head_ref: feat-runner\n"
    "    mechanism_symbols: [CANCEL_IN_PROGRESS]\n"
    "    changed_files: [rs/src/runner.rs]\n"
    "    checks:\n"
    "      - {name: merge-gate, status: COMPLETED, conclusion: SUCCESS}\n"
)


def test_mechanism_overlap_clusters_different_spellings_in_different_files(tmp_path: Path) -> None:
    # THE MONEY TEST for the enum redesign: no shared label, no shared file, and the two mechanism
    # candidates are spelled differently (concurrency.cancel-in-progress vs CANCEL_IN_PROGRESS).
    # CLASSIFY normalises both to Mechanism.CANCEL_IN_PROGRESS, so CLUSTER lands them in one edge.
    fixture = tmp_path / "symbols.yaml"
    fixture.write_text(_MECHANISM_SYMBOLS_FIXTURE)
    rc, out, _ = _capture(["plan", "--fixture", str(fixture), "--format", "json"])
    assert rc == 0
    obj = json.loads(out)
    assert obj["mechanism_overlap_edges"] == [
        {"a": 2001, "b": 2002, "mechanisms": ["cancel-in-progress"]}
    ]
    # Different spellings normalised to the same enum: nothing was left UNCLASSIFIED here.
    assert obj["unclassified_mechanism_candidates"] == []
    # Invisible to git: the pair shares no file and does not conflict.
    assert obj["conflict_edges"] == []
    assert obj["file_overlap_edges"] == []


def test_unclassified_mechanism_candidate_is_surfaced_loudly(tmp_path: Path) -> None:
    # A derived symbol that maps to NO enum member must be surfaced (not silently dropped): it is the
    # signal that the enum may need a new member. It must NOT create a mechanism edge.
    fixture = tmp_path / "unclassified.yaml"
    fixture.write_text(
        _MECHANISM_SYMBOLS_FIXTURE.replace(
            "mechanism_symbols: [CANCEL_IN_PROGRESS]",
            "mechanism_symbols: [SOME_BRAND_NEW_FLAG]",
        )
    )
    rc, out, _ = _capture(["plan", "--fixture", str(fixture), "--format", "json"])
    assert rc == 0
    obj = json.loads(out)
    # #2001 still classifies; #2002's SOME_BRAND_NEW_FLAG does not -> no shared mechanism, no edge.
    assert obj["mechanism_overlap_edges"] == []
    assert {"pr": 2002, "candidates": ["SOME_BRAND_NEW_FLAG"]} in obj[
        "unclassified_mechanism_candidates"
    ]
    # Loud in the actions view too.
    rc, actions, _ = _capture(["plan", "--fixture", str(fixture), "--format", "actions"])
    assert rc == 0
    lines = actions.splitlines()
    assert "unclassified_mechanisms=1" in lines
    assert any(
        line.startswith("NOTE: unclassified-mechanism pr=2002") for line in lines
    )


def test_classify_recognises_spellings_and_returns_none_for_unknown() -> None:
    from pr_landing_planner.mechanism import Mechanism, classify

    # Recognition across spellings for one mechanism.
    assert classify("CANCEL_IN_PROGRESS") is Mechanism.CANCEL_IN_PROGRESS
    assert classify("concurrency.cancel-in-progress") is Mechanism.CANCEL_IN_PROGRESS
    assert classify("cancel_in_progress") is Mechanism.CANCEL_IN_PROGRESS
    # Other seeded members via their aliases.
    assert classify("CI_DAG_JOBS") is Mechanism.DAG_SCHEDULER_WIDTH
    assert classify("merge-gate") is Mechanism.MERGE_GATE_REQUIRED_CHECKS
    # UNCLASSIFIED is a valid, load-bearing output.
    assert classify("SOME_BRAND_NEW_FLAG") is None
    assert classify("") is None
    # Boundary-aware: a bare token must not match a longer unrelated identifier it is a substring of.
    assert classify("dag-jobsworth") is None


def test_derive_symbols_from_diff_pulls_consts_and_yaml_keys() -> None:
    from pr_landing_planner.mechanism import derive_symbols_from_diff

    diff = (
        "--- a/x\n"
        "+++ b/x\n"
        "+CANCEL_IN_PROGRESS = true\n"
        "+  cancel-in-progress: true\n"
        "+SOME_NEW_FLAG=1\n"
        "-REMOVED_CONST = 0\n"
        " CONTEXT_CONST = 2\n"
    )
    symbols = derive_symbols_from_diff(diff)
    # Added lines only: SCREAMING_SNAKE consts + YAML-ish keys; removed/context lines ignored.
    assert symbols == ("CANCEL_IN_PROGRESS", "SOME_NEW_FLAG", "cancel-in-progress")


def test_status_view_and_threshold_warning() -> None:
    rc, out, _ = _capture(["status", "--fixture", DEMO, "--warn-threshold", "3"])
    assert rc == 0
    assert "Open PR health" in out
    assert "WARNING" in out  # 9 open PRs exceeds 3
    rc, out, _ = _capture(["status", "--fixture", DEMO, "--format", "json"])
    obj = json.loads(out)
    assert obj["summary"]["open"] == 9


def test_missing_fixture_exits_2() -> None:
    rc, _, err = _capture(["plan", "--fixture", "/nonexistent/nope.yaml"])
    assert rc == 2
    assert PROG in err


def test_version_via_module() -> None:
    py_root = Path(__file__).resolve().parent.parent
    result = subprocess.run(
        [sys.executable, "-m", "pr_landing_planner", "--version"],
        capture_output=True,
        text=True,
        check=True,
        cwd=str(py_root),
    )
    assert re.fullmatch(
        rf"{re.escape(PROG)} {re.escape(__version__)}\n"
        r"commit (?:[0-9a-f]{40}|unknown)\n", result.stdout)


def test_help_waits_for_the_whole_line() -> None:
    # Argparse's help action used to fire on sight, so a missing value
    # behind --help printed help at exit 0 where Rust's flat parser
    # refuses it at 2. Help is a flag main honours after parsing now,
    # which leaves ordinary help exactly where it was.
    for args, marker in (
        (["--help"], "quickstart"),
        (["-h"], "quickstart"),
        (["--help", "plan"], "<command>"),
        (["plan", "--help"], "--gh-cmd"),
        (["plan", "-h"], "--gh-cmd"),
        (["graph", "--help"], "--fixture"),
        (["clusters", "--help"], "--fixture"),
        (["status", "--help"], "--warn-threshold"),
        (["quickstart", "--help"], "--emit-demo"),
        # An explicitly empty --gh-cmd parses in either spelling or
        # order, which is the timing its first-call refusal needs.
        (["plan", "--help", "--gh-cmd", ""], "--gh-cmd"),
        (["plan", "--gh-cmd=", "--help"], "--gh-cmd"),
        (["plan", "--help", "--gh-cmd="], "--gh-cmd"),
    ):
        rc, out, err = _capture(args)
        assert rc == 0 and marker in out and err == "", args

    for args in (
        ["plan", "--help", "--gh-cmd"],
        ["plan", "--gh-cmd"],
        ["plan", "-h", "--repo"],
        ["--help", "--gh-cmd"],
        ["--help", "--repo"],
        ["plan", "--help", "--bogus"],
        ["plan", "--help", "--gh", ""],
        ["plan", "--help", "--format", "nope"],
        ["plan", "--help", "--outage-min-prs", "x"],
        ["plan", "--help", "extra"],
        ["quickstart", "--help", "--gh-cmd", ""],
        ["--help", "--gh-cmd", ""],
        ["plan", "--help=foo"],
    ):
        with pytest.raises(SystemExit) as exit_:
            _capture(args)
        assert exit_.value.code == 2, args

    # --version stays immediate in both editions, and the guide still
    # loses to help here.
    with pytest.raises(SystemExit) as version:
        _capture(["--help", "--version"])
    assert version.value.code == 0
    rc, out, _ = _capture(["--userguide", "--help"])
    assert rc == 0 and "usage:" in out


def test_a_space_named_gh_cmd_is_a_bare_name_like_any_other(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Whitespace isn't trimmed or split, so " " refuses a live plan
    # only while no nonempty entry holds that name. An executable
    # literally named a space runs, in this edition and in Rust's,
    # because that's the bare-name reading working as designed.
    tools = tmp_path / "tools"
    tools.mkdir()
    record = tmp_path / "record"
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", f":{tools}")
    plan = ["plan", "--repo", "o/r", "--git-dir", str(tmp_path), "--no-archive"]

    rc, _, err = _capture([*plan, "--gh-cmd", " "])
    assert rc == 2 and "nonempty PATH" in err

    space = tools / " "
    space.write_text(
        f"#!{sys.executable}\nimport json, sys\n"
        f"open({str(record)!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n"
        "print('[]')\n"
    )
    space.chmod(0o755)
    rc, out, _ = _capture([*plan, "--gh-cmd", " "])
    assert rc == 0 and "0 open PR(s)" in out
    assert json.loads(record.read_text().splitlines()[0])[:2] == ["pr", "list"]


# The parser table in the user guide. The guide's "Parser shapes"
# section promises exact answers for --version in every position, empty
# values by flag kind, a flag-shaped next word, and the flat parser's
# other neighbours seen from here. Those sentences were exact when a
# review probed about 110 spellings in both editions, and nothing
# shipped asserted any of them, so a parser change could leave the
# table quietly wrong. The Rust half of the same list lives in
# rs/pr-landing-planner/tests/parser_table.rs. The version number
# isn't pinned in either place, because a bump shouldn't have to edit
# a parser table.


def _printed(args: list[str]) -> tuple[str, str, str]:
    """What a spelling printed, in the guide's own terms, with its text."""
    out, err = io.StringIO(), io.StringIO()
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = main(args)
    except SystemExit as exit_:
        code = exit_.code if isinstance(exit_.code, int) else 2
    text = out.getvalue()
    if code == 2:
        assert text == "", args
        return "refused", text, err.getvalue()
    assert code == 0, (args, code, err.getvalue())
    if text.startswith(f"{PROG} ") and "\ncommit " in text and len(text) < 200:
        return "version", text, err.getvalue()
    if text == _load_userguide():
        return "guide", text, err.getvalue()
    if text.startswith("usage:"):
        return "help", text, err.getvalue()
    if "ADVISORY" in text or "five red classifications" in text:
        return "quickstart", text, err.getvalue()
    raise AssertionError(f"{args}: printed {text[:200]!r}")


def _hermetic_parser_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    tools = tmp_path / "tools"
    tools.mkdir()
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", str(tools))
    monkeypatch.setenv("HOME", str(tmp_path))
    for name in ("GH_PACED_ACCOUNT", "GH_HOST", "GH_TEAM_HOST", "AGENT_UTILS_GH"):
        monkeypatch.delenv(name, raising=False)
    return tools


def test_the_version_and_guide_table_answers_as_documented(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _hermetic_parser_env(tmp_path, monkeypatch)
    # --version is argparse's immediate action at the top level alone,
    # and argparse defers an unknown word where Rust refuses it on
    # sight, so the neighbours differ in both directions.
    for args in (
        ["--version"],
        ["--version", "--bogus"],
        ["--version", "plan"],
        ["--bogus", "--version"],
        ["--gh-cmd", "--version"],
        ["--help", "--version"],
        ["--version", "--help"],
        ["-h", "--version"],
        ["--version", "-h"],
        ["--userguide", "--version"],
        ["--version", "--userguide"],
        ["--version", "--userguide", "--bogus"],
        ["-hh", "--version"],
    ):
        assert _printed(args)[0] == "version", args
    for args in (["--userguide"], ["--userguide", "plan"]):
        assert _printed(args)[0] == "guide", args
    # Help beats the guide here, in either order, and argparse bundles
    # a repeated short flag where Rust refuses -hh outright.
    for args in (
        ["--help", "--userguide"],
        ["--userguide", "--help"],
        ["--help", "plan"],
        ["-hh"],
        ["plan", "-hh"],
        ["--help", "-hh"],
    ):
        assert _printed(args)[0] == "help", args
    # --help plan still prints the top help, which is the narrower
    # claim that holds beside --help --version having flipped.
    assert _printed(["--help", "plan"])[1] == _printed(["--help"])[1]
    kind, _, err = _printed(["bogus", "--version"])
    assert kind == "refused" and "invalid choice" in err
    for args in (
        ["plan", "--version"],
        ["quickstart", "--version"],
        ["plan", "--help", "--version"],
        ["--version=foo"],
        ["plan", "--version=foo"],
        ["plan", "--help", "--userguide"],
        ["quickstart", "--userguide"],
        ["--userguide=foo"],
        ["--userguide", "--bogus"],
        ["--userguide=foo", "--bogus"],
        ["--bogus"],
        ["--vers"],
        ["--ver"],
        ["--user"],
        ["--hel"],
        ["plan", "--hel"],
        ["plan", "--repo=o/r", "--hel"],
        ["-v"],
        ["--"],
        ["plan", "--", "--help"],
        ["--help", "--"],
        ["--help", "--bogus"],
        ["--bogus", "--help"],
        ["plan", "graph", "--help"],
        ["graph", "plan", "--help"],
        ["plan", "plan", "--help"],
        ["--help", "plan", "graph"],
        ["plan", "extra"],
        ["extra"],
        ["plan", "--help", "extra"],
        ["Plan"],
        ["QUICKSTART"],
    ):
        assert _printed(args)[0] == "refused", args


def test_the_subcommand_parser_keeps_flags_in_their_places(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _hermetic_parser_env(tmp_path, monkeypatch)
    # Five different subcommand helps beside the top-level one, where
    # every Rust line that prints help prints the same general help.
    helps = {
        name: _printed(args)[1]
        for name, args in (
            ("top", ["--help"]),
            ("plan", ["plan", "--help"]),
            ("graph", ["graph", "--help"]),
            ("clusters", ["clusters", "--help"]),
            ("status", ["status", "--help"]),
            ("quickstart", ["quickstart", "--help"]),
        )
    }
    assert len(set(helps.values())) == len(helps), helps.keys()
    assert _printed([])[1] == helps["top"]
    assert _printed(["-h"])[1] == helps["top"]
    assert _printed(["plan", "-h"])[1] == helps["plan"]
    for args in (
        ["status", "--prs", "1", "--help"],
        ["plan", "--help", "--conflict-detector", "merge-tree"],
    ):
        assert _printed(args)[0] == "help", args
    # The flat parser's neighbours, from here: a flag in a position
    # this parser doesn't recognize refuses, inline boolean values
    # included, and help waits for the whole line either way.
    for args in (
        ["status", "--help", "--batch"],
        ["graph", "--help", "--warn-threshold", "3"],
        ["--help=foo"],
        ["plan", "--help=foo"],
        ["--batch=foo"],
        ["plan", "--help", "--batch=foo"],
        ["-h=foo"],
        ["--batch", "plan", "--help"],
        ["--warn-threshold", "3", "plan", "--help"],
        ["--format", "json", "status", "--help"],
        ["--repo", "o/r", "--help"],
        ["--gh-cmd=gh", "--help"],
        ["quickstart", "--gh-cmd", "x", "--help"],
        ["quickstart", "--batch", "--help"],
        ["quickstart", "--gh-cmd", ""],
        ["--userguide", "--gh-cmd", ""],
        ["--gh-cmd", "", "--help"],
        ["plan", "--help", "--gh-cmd"],
        ["plan", "--gh-cmd"],
        ["plan", "--help", "--freshness-max-behind", "-1"],
        ["plan", "--help", "--freshness-max-behind", "1.5"],
        ["plan", "--help", "--freshness-max-behind", "3x"],
        ["graph", "--help", "--format", "JSON"],
        ["plan", "--help", "--format", "nope"],
    ):
        assert _printed(args)[0] == "refused", args
    assert _printed(["quickstart"])[0] == "quickstart"


def test_empty_values_split_by_flag_kind_beside_help(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _hermetic_parser_env(tmp_path, monkeypatch)
    # Typed and choices flags exit 2 beside help in both editions, in
    # both spellings, with this one naming the type or the choice.
    typed = (
        ("plan", "--freshness-max-behind"),
        ("plan", "--outage-min-prs"),
        ("status", "--warn-threshold"),
        ("graph", "--format"),
        ("plan", "--format"),
        ("clusters", "--format"),
        ("status", "--format"),
        ("plan", "--conflict-detector"),
        ("plan", "--priority-source"),
    )
    for command, flag in typed:
        for tail in ([flag, ""], [f"{flag}="]):
            args = [command, "--help", *tail]
            kind, _, err = _printed(args)
            assert kind == "refused", args
            assert flag in err, (args, err)
    # String flags print help here where Rust exits 2, including the
    # ones the table leaves to the rule. An empty --gh-cmd parses in
    # both, and refuses only at the first call.
    for flag in (
        "--gh-cmd",
        "--repo",
        "--net-wrapper",
        "--gate-check",
        "--prs",
        "--base",
        "--git-dir",
        "--remote",
        "--fixture",
        "--landing-context",
        "--flaky-signatures",
        "--priority-cmd",
        "--priority-label-pattern",
        "--archive-dir",
    ):
        for tail in ([flag, ""], [f"{flag}="]):
            args = ["plan", "--help", *tail]
            assert _printed(args)[0] == "help", args


def test_an_option_like_spaced_value_refuses_and_a_real_run_validates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    tools = _hermetic_parser_env(tmp_path, monkeypatch)
    # Argparse refuses an option-like spaced value, although an inline
    # = value stands in both editions. A recorder under the names a
    # live plan could reach shows that none of these spawned anything.
    record = tmp_path / "record"
    for name in ("gh", "git", "--help"):
        program = tools / name
        program.write_text(
            f"#!{sys.executable}\nimport sys\n"
            f"open({str(record)!r}, 'a').write(' '.join(sys.argv) + '\\n')\n"
            "print('[]')\n"
        )
        program.chmod(0o755)
    for args, marker in (
        (["plan", "--repo", "--help"], "expected one argument"),
        (["plan", "--gh-cmd", "--help", "--repo", "o/r"], "expected one argument"),
        (["plan", "--gh-cmd", "--version", "--repo", "o/r"], "expected one argument"),
        (["plan", "--format", "--help"], "expected one argument"),
        (["plan", "--help", "--format", "--bogus"], "expected one argument"),
        (["graph", "--format", "--help"], "expected one argument"),
    ):
        kind, _, err = _printed(args)
        assert kind == "refused" and marker in err, (args, err)
    for args in (
        ["--help", "--gh-cmd", "--bogus"],
        ["plan", "--help", "--gh-cmd", "--bogus"],
        ["plan", "--help", "--gh-cmd", "--help"],
        ["plan", "--help", "--gh-cmd", "--version"],
    ):
        assert _printed(args)[0] == "refused", args
    for args in (
        ["plan", "--gh-cmd=--help", "--help"],
        ["plan", "--gh-cmd=--version", "--help"],
        ["plan", "--help", "--prs", "x"],
        ["plan", "--help", "--prs=0"],
        ["plan", "--help", "--prs", "-1"],
        ["plan", "--help", "--gate-check", " "],
    ):
        assert _printed(args)[0] == "help", args
    # --prs and a whitespace gate check validate on a real run, and an
    # empty --gh-cmd refuses at the first call. A fixture plan with
    # the same empty flag runs, because nothing calls gh.
    for args in (
        ["plan", "--prs", "x", "--repo", "o/r"],
        ["plan", "--prs", "0", "--repo", "o/r"],
        ["plan", "--gate-check", " ", "--repo", "o/r"],
        ["plan", "--repo", "o/r", "--no-archive", "--gh-cmd", ""],
    ):
        rc, _, _ = _capture(args)
        assert rc == 2, args
    rc, out, _ = _capture(["plan", "--fixture", DEMO, "--gh-cmd", ""])
    assert rc == 0 and "open PR(s)" in out
    assert not record.exists()
