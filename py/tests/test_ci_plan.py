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


def _crates(plan: dict[str, str]) -> str:
    return " ".join(x["crates"] for x in json.loads(plan["msrv_shards"]))


# The MSRV test step whole, because a substring survives the shapes
# that matter here: the stamped branch quietly becoming the bare one,
# a trailing `|| true`, or the bare shards losing --all-targets.
MSRV_TEST_SCRIPT = (
    'if [ -n "$STAMP_PACKAGE" ]; then\n'
    '  python3 scripts/case_timings.py run-cargo --stamp-package "$STAMP_PACKAGE" -- '
    'cargo test --locked --no-fail-fast $CRATES --all-targets --manifest-path rs/Cargo.toml\n'
    'else\n'
    '  cargo test --locked --no-fail-fast $CRATES --all-targets --manifest-path rs/Cargo.toml\n'
    'fi\n')


def test_a_step_group_is_not_a_package(monkeypatch: pytest.MonkeyPatch) -> None:
    slack = _decide(["rs/chat-subscription-slack/src/lib.rs"], monkeypatch)
    assert "chat-subscription-slack" in _crates(slack)
    dagrun = _decide(["rs/dagrun-model/src/lib.rs"], monkeypatch)
    for package in ("dagrun", "dagrun-model", "testrun-core"):
        assert f"-p {package}" in _crates(dagrun), dagrun


def test_shared_pytest_infrastructure_keeps_python_310(
        monkeypatch: pytest.MonkeyPatch) -> None:
    assert _decide(["py/tests/conftest.py"], monkeypatch)["python"] == "true"


def test_rust_only_and_docs_only_do_not_buy_python_shards(
        monkeypatch: pytest.MonkeyPatch) -> None:
    for paths in (["rs/agentctl/src/main.rs"], ["rs/wrkslotsd/src/lib.rs"],
                  ["common/docs/dagrun/USER_GUIDE.template.md"]):
        assert _decide(paths, monkeypatch)["python"] == "false", paths


def test_one_crate_and_a_global_plan(monkeypatch: pytest.MonkeyPatch) -> None:
    assert _crates(_decide(["rs/farmd/src/lib.rs"], monkeypatch)) == "-p farmd"  # wrkslots debug tests belong to wrkslots
    broad = _decide(["rs/Cargo.toml"], monkeypatch)
    # Every package the graph tests, not 21 of 27.
    assert len(_crates(broad).split("-p ")) - 1 >= 27, broad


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


def test_msrv_shards_partition_the_workspace(monkeypatch: pytest.MonkeyPatch,
                                              tmp_path: Path) -> None:
    ci_plan.check_partition()
    root = Path(__file__).resolve().parents[2]
    members = [c for _, g in ci_plan.MSRV_SHARDS for c in g] + ["new-crate"]
    bad = tmp_path / "Cargo.toml"; bad.write_text(f"[workspace]\nmembers={members!r}\n".replace("'", '"'))
    with pytest.raises(SystemExit): ci_plan.check_partition(bad)
    farm = json.loads(_decide(["rs/farmd/src/lib.rs"], monkeypatch)["msrv_shards"])
    assert farm == [{"name": "small", "crates": "-p farmd", "stamp": ""}]
    # The suite that spawns donors carries its stamp, alone or in a
    # full plan, and no other shard does: a bare `cargo test` left
    # every donor case in 50850395178 waiting for a job the unstamped
    # queue had already refused to publish.
    donor = json.loads(_decide(["rs/merge-queue/src/lib.rs"], monkeypatch)["msrv_shards"])
    assert donor == [{"name": "merge-queue", "crates": "-p merge-queue",
                      "stamp": "merge-queue"}]
    broad = json.loads(_decide(["rs/Cargo.toml"], monkeypatch)["msrv_shards"])
    assert len(broad) == 6
    assert sum(x["crates"].count("-p ") for x in broad) == 27
    assert {x["name"]: x["stamp"] for x in broad} == {
        "agentctl": "", "merge-queue": "merge-queue", "wrkslotsd": "",
        "viz-planning": "", "dagrun": "", "small": ""}
    plan = {"needs": {"rs_workspace": True, "browser": False}, "phases": {"main": ["x"], "gate_exclusive": []},
            "groups": [], "graph": {"x": {"packages": ["new-crate"]}}}
    with pytest.raises(SystemExit): ci_plan.decide(plan)
    import yaml
    jobs = yaml.safe_load((root/".github/workflows/cross-dagrun.yml").read_text())["jobs"]
    assert jobs["plan"]["outputs"]["msrv_shards"] == "${{ steps.select.outputs.msrv_shards }}" and "crates" not in jobs["plan"]["outputs"]
    check, tests = jobs["rust-msrv"], jobs["rust-msrv-tests"]
    assert check["timeout-minutes"] == tests["timeout-minutes"] == 45
    assert tests["strategy"]["fail-fast"] is False
    assert tests["strategy"]["matrix"]["include"] == "${{ fromJSON(needs.plan.outputs.msrv_shards) }}"
    for job in (check, tests):
        assert any(x.get("uses") == "dtolnay/rust-toolchain@1.85.0" for x in job["steps"])
    [reg] = [x for x in check["steps"] if "check_rust_packages" in str(x.get("run",""))]
    assert reg["if"] == "${{ !cancelled() }}"
    assert not any("check_rust_packages" in str(x.get("run","")) for x in tests["steps"])
    [step] = [x for x in tests["steps"] if "cargo test" in str(x.get("run",""))]
    assert step["run"] == MSRV_TEST_SCRIPT
    assert step["env"] == {"CRATES": "${{ matrix.crates }}",
                           "STAMP_PACKAGE": "${{ matrix.stamp }}"}
    assert any("cargo check --locked --workspace --all-targets" in str(x.get("run","")) for x in check["steps"])


def test_a_shard_needing_two_stamps_refuses(monkeypatch: pytest.MonkeyPatch) -> None:
    """The runner stamps one package, so regrouping can't pick one quietly."""
    monkeypatch.setattr(ci_plan, "MSRV_STAMP_PACKAGES", ("merge-queue", "farmd"))
    monkeypatch.setattr(ci_plan, "MSRV_SHARDS",
                        (("both", ("merge-queue", "farmd")),))
    plan: dict[str, object] = {
        "needs": {"rs_workspace": False, "browser": False}, "all_contract": True,
        "phases": {"main": [], "gate_exclusive": []}, "groups": [], "graph": {}}
    with pytest.raises(SystemExit, match="runner stamps one package"):
        ci_plan.decide(plan)
    # Selecting only one of them is still a shard the runner can stamp.
    plan["all_contract"] = False
    plan["phases"] = {"main": ["x"], "gate_exclusive": []}
    plan["graph"] = {"x": {"packages": ["farmd"], "unnamed_crates": False}}
    assert json.loads(ci_plan.decide(plan)["msrv_shards"]) == [
        {"name": "both", "crates": "-p farmd", "stamp": "farmd"}]


@pytest.mark.parametrize("full", [True, False])
def test_a_stamp_package_in_no_shard_refuses(
        monkeypatch: pytest.MonkeyPatch, full: bool) -> None:
    """A typo here mustn't evaporate in the shard intersection.

    The tuple is the sole record of which suites need provenance, and
    decide has to be the one that refuses: only main calls
    check_partition, and a scoped plan that selects nothing is still
    a plan built on a broken record.
    """
    monkeypatch.setattr(ci_plan, "MSRV_STAMP_PACKAGES", ("merge-queu", "farmd"))
    plan: dict[str, object] = {
        "needs": {"rs_workspace": False, "browser": False}, "all_contract": full,
        "phases": {"main": [], "gate_exclusive": []}, "groups": [], "graph": {}}
    with pytest.raises(SystemExit, match=r"stamp packages in no shard \['merge-queu'\]"):
        ci_plan.decide(plan)


def test_no_crates_is_not_the_whole_workspace(monkeypatch: pytest.MonkeyPatch) -> None:
    for path in ("rustfmt.toml", "scripts/check_no_any.py", "cross/differential.py"):
        assert json.loads(_decide([path], monkeypatch)["msrv_shards"]) == [], path


def test_an_unnamed_cargo_test_step_fails_closed_to_full() -> None:
    for cmd in ("cargo test --workspace --manifest-path rs/Cargo.toml", "cargo test --manifest-path rs/farmd/Cargo.toml", "cargo test --locked --all-targets"):
        assert validate._cargo_test_packages("rust.new.test", cmd) == ([], True)
    for cmd in ("cargo test -p farmd", "cargo test -p=farmd", "cargo test --package farmd", "cargo test --package=farmd"):
        assert validate._cargo_test_packages("rust.farmd.test", cmd) == (["farmd"], False)
    plan: dict[str, object] = {"needs": {"rs_workspace": True, "browser": False}, "all_contract": False, "phases": {"main": ["x"], "gate_exclusive": []}, "groups": [], "graph": {"x": {"packages": [], "unnamed_crates": True}}}
    assert len(json.loads(ci_plan.decide(plan)["msrv_shards"])) == 6
    with pytest.raises(SystemExit): ci_plan.decide({**plan, "all_contract": "false"})


def test_nearby_cargo_shapes_cannot_hide_crates() -> None:
    cases = {"cargo test -p farmd && cargo test --workspace": (["farmd"], True), "cargo test -p farmd --workspace": (["farmd"], True), "mkdir -p farmd && cargo test --workspace": ([], True), "cargo  test -p farmd": (["farmd"], False), "cargo +stable test -p farmd": (["farmd"], False), "cargo --color=always test --workspace": ([], True), "cargo -q test -p farmd | tee log": (["farmd"], False)}
    for cmd, want in cases.items(): assert validate._cargo_test_packages("rust.new.test", cmd) == want, cmd
    assert validate._cargo_test_packages("repository.check.new", "scripts/run-rust-tests.sh", "cargo-test") == ([], True)
    plan: dict[str, object] = {"needs": {"rs_workspace": False, "browser": False}, "all_contract": False, "phases": {"main": ["x"], "gate_exclusive": []}, "groups": [], "graph": {"x": {"packages": [], "unnamed_crates": True}}}
    d = ci_plan.decide(plan); assert d["rust"] == "true" and len(json.loads(d["msrv_shards"])) == 6
    graphs: list[dict[str, object]] = [{}, {"x": {"packages": []}}, {"x": {"packages": [], "unnamed_crates": "true"}}]
    for graph in graphs:
        with pytest.raises(SystemExit): ci_plan.decide({**plan, "graph": graph})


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


def test_workflow_wiring_cannot_skip_lanes() -> None:
    import yaml
    root = Path(__file__).resolve().parents[2]
    jobs = yaml.safe_load((root/".github/workflows/cross-dagrun.yml").read_text())["jobs"]
    for n in ("validate_args", "browser", "python", "rust", "msrv_shards"):
        assert jobs["plan"]["outputs"][n] == f"${{{{ steps.select.outputs.{n} }}}}"
    select = next(s for s in jobs["plan"]["steps"] if s.get("id") == "select")
    assert select["env"] == {"PULL_BASE": "${{ github.event.pull_request.base.sha }}", "PULL_HEAD": "${{ github.event.pull_request.head.sha }}", "PUSH_BASE": "${{ github.event.before }}"}
    for line in ('if [[ "$GITHUB_EVENT_NAME" == pull_request ]]; then', 'elif [[ "$GITHUB_EVENT_NAME" == push', 'args="range $PULL_BASE...$PULL_HEAD"', 'args="range $PUSH_BASE..$GITHUB_SHA"', 'args="--all"', 'echo "validate_args=$args" >> "$GITHUB_OUTPUT"', "python3 scripts/validate.py $args --json > /tmp/validation-plan.json", "scripts/ci_plan.py /tmp/validation-plan.json", 'cat /tmp/ci-plan.txt >> "$GITHUB_OUTPUT"'):
        assert line in select["run"], line
    assert jobs["rust-msrv"]["needs"] == "plan"
    assert jobs["rust-msrv"]["if"] == "needs.plan.outputs.rust == 'true'"
    assert jobs["rust-msrv-tests"]["needs"] == "plan"
    assert jobs["rust-msrv-tests"]["if"] == "needs.plan.outputs.rust == 'true' && needs.plan.outputs.msrv_shards != '[]'"
    for n in ("python-minimum", "python-minimum-tests"):
        assert jobs[n]["needs"] == "plan" and jobs[n]["if"] == "needs.plan.outputs.python == 'true'"
    assert jobs["validate"]["needs"] == "plan" and "if" not in jobs["validate"]
    steps = jobs["validate"]["steps"]
    cond = {s.get("name"): s.get("if") for s in steps}
    assert cond["install Chromium only when the selected graph needs it"] == "needs.plan.outputs.browser == 'true'"
    assert not any("npm ci --prefix vibe-talk/contract" in str(s.get("run", "")) for s in steps)
    run = next(s for s in steps if s.get("name") == "run the selected flattened validation graph")
    assert run["env"]["VALIDATE_ARGS"] == "${{ needs.plan.outputs.validate_args }}"
    assert run["run"] == "python3 scripts/validate.py $VALIDATE_ARGS --keep-going"
    for job, cmd in (("rust-msrv", "cargo check --locked --workspace --all-targets --manifest-path rs/Cargo.toml"), ("rust-msrv-tests", MSRV_TEST_SCRIPT)):
        [s] = [x for x in jobs[job]["steps"] if x.get("run") == cmd]
        assert "if" not in s and "continue-on-error" not in s
    # Decisions: whole contract, unnamed beside named, named outside allowlist.
    def plan(graph: dict[str, object], full: bool = False) -> dict[str, object]:
        return {"needs": {"rs_workspace": False, "browser": False}, "all_contract": full, "phases": {"main": list(graph), "gate_exclusive": []}, "groups": [], "graph": graph}
    assert len(json.loads(ci_plan.decide(plan({}, True))["msrv_shards"])) == 6
    both = plan({"a": {"packages": ["farmd"], "unnamed_crates": False}, "b": {"packages": [], "unnamed_crates": True}})
    assert len(json.loads(ci_plan.decide(both)["msrv_shards"])) == 6
    named = ci_plan.decide(plan({"x": {"packages": ["farmd"], "unnamed_crates": False}}))
    assert named["rust"] == "true" and json.loads(named["msrv_shards"]) == [{"name": "small", "crates": "-p farmd", "stamp": ""}]


def test_graph_jobs_have_history_and_locked_deps() -> None:
    import yaml
    root = Path(__file__).resolve().parents[2]
    ci = yaml.safe_load((root/".github/workflows/cross-dagrun.yml").read_text())["jobs"]
    nightly = yaml.safe_load((root/".github/workflows/nightly-all.yml").read_text())["jobs"]
    for job in (ci["validate"], ci["python-minimum-tests"], nightly["contract"]):
        checkout = next(s for s in job["steps"] if s.get("uses") == "actions/checkout@v5")
        assert checkout["with"]["fetch-depth"] == 0
    for job in (ci["validate"], nightly["contract"]):
        checkout = next(s for s in job["steps"] if s.get("uses") == "actions/checkout@v5")
        assert checkout["with"]["submodules"] is True
        [fetch] = [s for s in job["steps"] if s.get("run") == "cargo fetch --locked --manifest-path rs/Cargo.toml"]
        assert "if" not in fetch and "continue-on-error" not in fetch
        graph = next(s for s in job["steps"] if "scripts/validate.py" in str(s.get("run", "")))
        assert job["steps"].index(fetch) < job["steps"].index(graph)
