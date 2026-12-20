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
    assert _decide(["rs/farmd/src/lib.rs"], monkeypatch)["crates"] == "-p farmd"  # wrkslots debug tests belong to wrkslots (#1253)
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
    # The wiring whose loss would silently skip MSRV tests on a full run,
    # parsed rather than grepped: decide clears crates when full, so a
    # broken FULL mapping degrades to no tests, not to named ones.
    import yaml
    jobs = yaml.safe_load((Path(__file__).resolve().parents[2]
                           / ".github" / "workflows" / "cross-dagrun.yml").read_text())["jobs"]
    for name in ("validate_args", "crates", "full", "rust", "python", "browser"):
        assert jobs["plan"]["outputs"][name] == f"${{{{ steps.select.outputs.{name} }}}}"
    assert jobs["rust-msrv"]["needs"] == "plan"
    assert jobs["rust-msrv"]["if"] == "needs.plan.outputs.rust == 'true'"
    select = next(s for s in jobs["plan"]["steps"] if s.get("id") == "select")
    assert "scripts/ci_plan.py /tmp/validation-plan.json" in select["run"]
    assert 'cat /tmp/ci-plan.txt >> "$GITHUB_OUTPUT"' in select["run"]
    assert 'echo "validate_args=$args" >> "$GITHUB_OUTPUT"' in select["run"]
    for line in ('args="range $PULL_BASE...$PULL_HEAD"',
                 'args="range $PUSH_BASE..$GITHUB_SHA"', 'args="--all"',
                 "python3 scripts/validate.py $args --json > /tmp/validation-plan.json"):
        assert line in select["run"], line
    for line in ('if [[ "$GITHUB_EVENT_NAME" == pull_request ]]; then',
                 'elif [[ "$GITHUB_EVENT_NAME" == push'):
        assert line in select["run"], line
    assert any(s.get("uses") == "dtolnay/rust-toolchain@1.85.0"
               for s in jobs["rust-msrv"]["steps"])
    assert select["env"] == {
        "PULL_BASE": "${{ github.event.pull_request.base.sha }}",
        "PULL_HEAD": "${{ github.event.pull_request.head.sha }}",
        "PUSH_BASE": "${{ github.event.before }}"}
    for job in ("python-minimum", "python-minimum-tests"):
        assert jobs[job]["needs"] == "plan"
        assert jobs[job]["if"] == "needs.plan.outputs.python == 'true'"
    validate_steps = jobs["validate"]["steps"]
    assert jobs["validate"]["needs"] == "plan"
    conditions = {s.get("name"): s.get("if") for s in validate_steps}
    # The graph brings its own contract tools and stamps the pin, so a
    # workflow npm ci only bought the same install twice.
    assert not any("npm ci --prefix vibe-talk/contract" in str(s.get("run", ""))
                   for s in validate_steps)
    assert conditions["install Chromium only when the selected graph needs it"] == \
        "needs.plan.outputs.browser == 'true'"
    run_step = next(s for s in validate_steps
                    if s.get("name") == "run the selected flattened validation graph")
    assert run_step["env"]["VALIDATE_ARGS"] == "${{ needs.plan.outputs.validate_args }}"
    assert run_step["run"] == "python3 scripts/validate.py $VALIDATE_ARGS --keep-going"
    msrv_names = [s.get("name") for s in jobs["rust-msrv"]["steps"]]
    assert msrv_names.index("check the declared Rust 1.85 MSRV") < \
        msrv_names.index("test all targets on the declared MSRV")
    check = next(s for s in jobs["rust-msrv"]["steps"]
                 if s.get("name") == "check the declared Rust 1.85 MSRV")
    assert "if" not in check and "continue-on-error" not in check
    assert check["run"] == \
        "cargo check --locked --workspace --all-targets --manifest-path rs/Cargo.toml"
    step = next(s for s in jobs["rust-msrv"]["steps"] if s.get("id") == "msrv-tests")
    assert "if" not in step and "continue-on-error" not in step
    assert step["env"] == {"CRATES": "${{ needs.plan.outputs.crates }}",
                            "FULL": "${{ needs.plan.outputs.full }}"}
    # Exact, because ordering alone would let a full branch that also
    # demands crates stay green while running nothing.
    assert step["run"].strip() == (
        'if [[ "$FULL" == "true" ]]; then\n'
        "  cargo test --locked --no-fail-fast --workspace --all-targets "
        "--manifest-path rs/Cargo.toml\n"
        'elif [[ -n "$CRATES" ]]; then\n'
        "  cargo test --locked --no-fail-fast $CRATES --all-targets "
        "--manifest-path rs/Cargo.toml\n"
        "else\n"
        '  echo "no chosen step tests a crate; the workspace check above '
        'is this lane\'s work"\n'
        "fi")


def test_an_unnamed_cargo_test_step_fails_closed_to_full() -> None:
    """#3243: empty can't tell "none" from "unknown", so the plan says
    which. A --workspace step, a crate-local manifest, or a spelling the
    reader doesn't know keeps the whole-workspace MSRV tests, including
    beside named crates, where it used to be dropped in silence."""
    for cmd in ("cargo test --workspace --manifest-path rs/Cargo.toml",
                "cargo test --manifest-path rs/farmd/Cargo.toml",
                "cargo test --locked --all-targets"):
        assert validate._cargo_test_packages("rust.new.test", cmd) == ([], True), cmd
    for cmd in ("cargo test -p farmd", "cargo test -p=farmd",
                "cargo test --package farmd", "cargo test --package=farmd"):
        assert validate._cargo_test_packages("rust.farmd.test", cmd) == (["farmd"], False)
    assert validate._cargo_test_packages(
        "vibe-talk.test.unit", "cd vibe-talk && cargo test --release") == ([], False)
    plan: dict[str, object] = {
        "needs": {"rs_workspace": True, "browser": False}, "all_contract": False,
        "phases": {"main": ["rust.farmd.test", "rust.new.test"], "gate_exclusive": []}, "groups": [],
        "graph": {"rust.farmd.test": {"packages": ["farmd"], "unnamed_crates": False},
                  "rust.new.test": {"packages": [], "unnamed_crates": True}}}
    assert ci_plan.decide(plan)["full"] == "true"
    for broken in ({k: v for k, v in plan.items() if k != "all_contract"},
                   {**plan, "all_contract": "false"}):
        with pytest.raises(SystemExit):
            ci_plan.decide(broken)


def test_nearby_cargo_shapes_cannot_hide_crates() -> None:
    """#3243 review: each invocation answers for itself, and cmdtype
    covers the spellings text can't."""
    cases = {
        "cargo test -p farmd && cargo test --workspace": (["farmd"], True),
        "cargo test -p farmd --workspace": (["farmd"], True),
        "mkdir -p farmd && cargo test --workspace": ([], True),
        "cargo  test -p farmd": (["farmd"], False),
        "cargo +stable test -p farmd": (["farmd"], False),
        "cargo --color=always test --workspace": ([], True),
        "cargo -q test -p farmd | tee log": (["farmd"], False),
    }
    for cmd, want in cases.items():
        assert validate._cargo_test_packages("rust.new.test", cmd) == want, cmd
    assert validate._cargo_test_packages(
        "repository.check.new", "scripts/run-rust-tests.sh", "cargo-test") == ([], True)
    # A step outside the rs_workspace allowlist still turns the lane on.
    plan: dict[str, object] = {
        "needs": {"rs_workspace": False, "browser": False}, "all_contract": False,
        "phases": {"main": ["repository.check.new-rs-test"], "gate_exclusive": []}, "groups": [],
        "graph": {"repository.check.new-rs-test": {
            "packages": [], "unnamed_crates": True}}}
    decision = ci_plan.decide(plan)
    assert decision["rust"] == "true" and decision["full"] == "true"
    named = {**plan, "graph": {"repository.check.new-rs-test": {
        "packages": ["farmd"], "unnamed_crates": False}}}
    assert ci_plan.decide(named)["rust"] == "true"
    broken_graphs: list[dict[str, object]] = [
        {}, {"repository.check.new-rs-test": {"packages": []}},
        {"repository.check.new-rs-test": {"packages": [], "unnamed_crates": "true"}}]
    for broken_graph in broken_graphs:
        with pytest.raises(SystemExit):
            ci_plan.decide({**plan, "graph": broken_graph})


def test_the_cargo_class_fails_closed_by_construction() -> None:
    """#3243: a tokenizer, not another spelling. Only a plain name on
    every invocation narrows anything."""
    cases = {
        "cargo test -p farmd --all-targets --all-features": (["farmd"], False),
        "cargo test -p $P -p farmd": (["farmd"], True),
        "cargo test -p 'chat*' -p farmd": (["farmd"], True),
        'cargo test -p "wrkslotsd" -p farmd': (["farmd", "wrkslotsd"], False),
        "cargo test -pwrkslotsd -p farmd": (["farmd", "wrkslotsd"], False),
        "cargo test -p farmd & cargo test --workspace": (["farmd"], True),
        "cargo test -p farmd \\\n -p wrkslotsd": (["farmd", "wrkslotsd"], False),
        "cargo test -p farmd -- --workspace": (["farmd"], False),
        "cargo t -p farmd": (["farmd"], False),
        "cargo --color always test -p farmd": (["farmd"], False),
        "cargo --config x=1 test -p farmd": (["farmd"], False),
        "cargo nextest run -p farmd": (["farmd"], False),
        "cargo bench -p farmd": (["farmd"], False),
        "cargo miri test": ([], True),
        "cargo fmt --all -- --check": ([], False),
    }
    for cmd, want in cases.items():
        assert validate._cargo_test_packages("rust.new.test", cmd) == want, cmd
    assert validate._cargo_test_packages(
        "rust.new.test", "cargo test -p farmd && scripts/run-more.sh",
        "cargo-test") == (["farmd"], True)
    assert validate._cargo_test_packages(
        "rust.new.test", "scripts/run.sh", "cargo-nextest") == ([], True)
    assert validate._cargo_test_packages(
        "vibe-talk.test.unit", "cd vibe-talk && cargo test -p vibe-talk") == ([], False)
    plan: dict[str, object] = {
        "needs": {"rs_workspace": False, "browser": False}, "all_contract": True,
        "phases": {"main": [], "gate_exclusive": []}, "groups": [], "graph": {}}
    assert ci_plan.decide(plan)["rust"] == "true"
    broken: list[dict[str, object]] = [
        {**plan, "phases": {"main": []}},
        {**plan, "phases": {"main": [], "gate_exclusive": "x"}},
        {**plan, "phases": {"main": [1], "gate_exclusive": []}},
        {**plan, "needs": {"rs_workspace": False}},
        {**plan, "groups": [{"state": "run"}]},
        {**plan, "groups": ["python"]},
    ]
    for bad in broken:
        with pytest.raises(SystemExit):
            ci_plan.decide(bad)


def test_cheap_cargo_shapes_stay_honest() -> None:
    cases = {
        "cargo test -qp wrkslotsd -p farmd": (["farmd"], True),
        "cargo test -p farmd\nmkdir -p build/out": (["farmd"], False),
        "cargo test -p farmd\ncargo clippy -p wrkslotsd": (["farmd"], False),
        "cargo --version": ([], False),
        "cargo deny check": ([], False),
        "cd vibe-talk && cargo test -p vibe-talk": ([], False),
        "cd vibe-talk && cargo test -p vibe-talk && cd .. && cargo test -p farmd":
            (["farmd"], False),
    }
    for cmd, want in cases.items():
        assert validate._cargo_test_packages("repository.check.new", cmd) == want, cmd
    assert validate._cargo_test_packages(
        "rust.x.test", "scripts/with-private-tmp cargo test -p farmd",
        "cargo-test") == (["farmd"], False)
    assert validate._cargo_test_packages(
        "rust.x.test", "cargo test -p farmd && scripts/run-more",
        "cargo-test") == (["farmd"], True)


def test_only_a_cd_command_suppresses_rs_tests() -> None:
    cases = {
        "# cd vibe-talk\ncargo test --workspace": ([], True),
        "cargo test -p farmd -- cd vibe-talk && cargo test --workspace":
            (["farmd"], True),
        "(cd vibe-talk && cargo test -p vibe-talk) && cargo test -p farmd":
            (["farmd"], False),
    }
    for cmd, want in cases.items():
        assert validate._cargo_test_packages(
            "repository.check.new", cmd, "cargo-test") == want, cmd
    assert validate._cargo_test_packages(
        "repository.check.new", "cd vibe-talk && cargo miri test") == ([], False)
