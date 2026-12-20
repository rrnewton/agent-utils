"""CI lane decisions from the JSON plan (#3243), against real selection."""

from __future__ import annotations

import contextlib
import io
import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import ci_plan  # noqa: E402
import validate  # noqa: E402


def _decide(paths: list[str], monkeypatch: pytest.MonkeyPatch) -> dict[str, str]:
    monkeypatch.setattr(validate, "changed_paths", lambda _base: paths)
    monkeypatch.setattr(validate, "changed_file_diffs", lambda _base, _paths: {})
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        assert validate.main(["--base", "pinned", "--json"]) == 0
    return ci_plan.decide(json.loads(out.getvalue()))


def test_a_step_group_is_not_a_package(monkeypatch: pytest.MonkeyPatch) -> None:
    slack = _decide(["rs/chat-subscription-slack/src/lib.rs"], monkeypatch)
    assert "chat-subscription-slack" in slack["crates"]
    dagrun = _decide(["rs/dagrun-model/src/lib.rs"], monkeypatch)
    for package in ("dagrun", "dagrun-model", "testrun-core"):
        assert f"-p {package}" in dagrun["crates"], dagrun


def test_shared_pytest_infrastructure_keeps_python_310(
        monkeypatch: pytest.MonkeyPatch) -> None:
    assert _decide(["py/tests/conftest.py"], monkeypatch)["python"] == "true"


def test_rust_only_and_docs_only_do_not_buy_python_shards(
        monkeypatch: pytest.MonkeyPatch) -> None:
    for paths in (["rs/agentctl/src/main.rs"], ["rs/wrkslotsd/src/lib.rs"],
                  ["common/docs/dagrun/USER_GUIDE.template.md"]):
        assert _decide(paths, monkeypatch)["python"] == "false", paths


def test_one_crate_and_a_global_plan(monkeypatch: pytest.MonkeyPatch) -> None:
    assert _decide(["rs/farmd/src/lib.rs"], monkeypatch)["crates"] == "-p farmd -p wrkslotsd"  # the RUST group carries the wrkslots debug test
    broad = _decide(["rs/Cargo.toml"], monkeypatch)
    # Every package the graph tests, not 21 of 27.
    assert len(broad["crates"].split("-p ")) - 1 >= 27, broad


def test_a_plan_it_does_not_recognise_refuses() -> None:
    with pytest.raises(SystemExit):
        ci_plan.decide({})


def test_a_pull_request_names_its_own_range() -> None:
    """#3242: the merge commit isn't the target, and the verb comes first."""
    workflow = (Path(__file__).resolve().parents[2]
                / ".github" / "workflows" / "cross-dagrun.yml").read_text()
    assert 'args="range $PULL_BASE...$PULL_HEAD"' in workflow
    assert 'args="range $PUSH_BASE..$GITHUB_SHA"' in workflow
    import yaml
    jobs = yaml.safe_load(workflow)["jobs"]
    for name, job in jobs.items():
        checkouts = [x for x in job["steps"]
                     if str(x.get("uses", "")).startswith("actions/checkout@")]
        assert checkouts and all(
            x["with"]["ref"] == "${{ github.event.pull_request.head.sha }}"
            for x in checkouts), name
    assert "npm install --no-package-lock" in workflow
    assert "validate.py $VALIDATE_ARGS --keep-going" in workflow
    assert "--base $PULL_BASE" not in workflow


def test_no_crates_is_not_the_whole_workspace(monkeypatch: pytest.MonkeyPatch) -> None:
    """#1253: narrowing rustfmt to its fmt steps removed the only
    cargo-test step from its plan, and an empty scope used to read as
    full, so CI would have tested every crate on the MSRV."""
    for path in ("rustfmt.toml", "scripts/check_no_any.py", "cross/differential.py"):
        decision = _decide([path], monkeypatch)
        assert decision["crates"] == "" and decision["full"] == "false", (path, decision)
    assert _decide(["scripts/validate.py"], monkeypatch)["full"] == "true"
    workflow = (Path(__file__).resolve().parents[2]
                / ".github" / "workflows" / "cross-dagrun.yml").read_text()
    assert "full: ${{ steps.select.outputs.full }}" in workflow
    assert 'if [[ "$FULL" == "true" ]]' in workflow
