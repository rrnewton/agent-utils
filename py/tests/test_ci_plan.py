"""CI lane decisions from the JSON plan (#3243), against real selection."""

from __future__ import annotations

import contextlib
import io
import json
import re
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
    assert "validate.py $args --json > /tmp/validation-plan.json" in workflow
    assert "--base $PULL_BASE" not in workflow


def test_msrv_shards_partition_the_workspace(monkeypatch: pytest.MonkeyPatch,
                                              tmp_path: Path) -> None:
    ci_plan.check_partition()
    root = Path(__file__).resolve().parents[2]
    members = [c for _, g in ci_plan.MSRV_SHARDS for c in g] + ["new-crate"]
    bad = tmp_path / "Cargo.toml"; bad.write_text(f"[workspace]\nmembers={members!r}\n".replace("'", '"'))
    with pytest.raises(SystemExit): ci_plan.check_partition(bad)
    farm = json.loads(_decide(["rs/farmd/src/lib.rs"], monkeypatch)["msrv_shards"])
    assert farm == [{"name": "small", "crates": "-p farmd", "userns": "false"}]
    broad = json.loads(_decide(["rs/Cargo.toml"], monkeypatch)["msrv_shards"])
    assert len(broad) == 6
    assert sum(x["crates"].count("-p ") for x in broad) == 27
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
    assert any("cargo test --locked --no-fail-fast $CRATES --all-targets" in str(x.get("run","")) for x in tests["steps"])
    [reg] = [x for x in check["steps"] if "check_rust_packages" in str(x.get("run",""))]
    assert reg["if"] == "${{ !cancelled() }}"
    assert not any("check_rust_packages" in str(x.get("run","")) for x in tests["steps"])
    [step] = [x for x in tests["steps"] if "cargo test" in str(x.get("run",""))]
    assert step["env"]["CRATES"] == "${{ matrix.crates }}"
    assert any("cargo check --locked --workspace --all-targets" in str(x.get("run","")) for x in check["steps"])


def test_no_crates_is_not_the_whole_workspace(monkeypatch: pytest.MonkeyPatch) -> None:
    for path in ("rustfmt.toml", "scripts/check_no_any.py", "cross/differential.py"):
        assert json.loads(_decide([path], monkeypatch)["msrv_shards"]) == [], path


def test_an_unnamed_cargo_test_step_fails_closed_to_full() -> None:
    for cmd in ("cargo test --workspace --manifest-path rs/Cargo.toml", "cargo test --manifest-path rs/farmd/Cargo.toml", "cargo test --locked --all-targets"):
        assert validate._cargo_test_packages("rust.new.test", cmd) == ([], True)
    for cmd in ("cargo test -p farmd", "cargo test -p=farmd", "cargo test --package farmd", "cargo test --package=farmd"):
        assert validate._cargo_test_packages("rust.farmd.test", cmd) == (["farmd"], False)
    plan: dict[str, object] = {"needs": {"rs_workspace": True, "browser": False}, "all_contract": False, "phases": {"main": ["x"], "gate_exclusive": []}, "groups": [], "graph": {"x": {"packages": [], "unnamed_crates": True, "labels": []}}}
    assert len(json.loads(ci_plan.decide(plan)["msrv_shards"])) == 6
    with pytest.raises(SystemExit): ci_plan.decide({**plan, "all_contract": "false"})


def test_nearby_cargo_shapes_cannot_hide_crates() -> None:
    cases = {"cargo test -p farmd && cargo test --workspace": (["farmd"], True), "cargo test -p farmd --workspace": (["farmd"], True), "mkdir -p farmd && cargo test --workspace": ([], True), "cargo  test -p farmd": (["farmd"], False), "cargo +stable test -p farmd": (["farmd"], False), "cargo --color=always test --workspace": ([], True), "cargo -q test -p farmd | tee log": (["farmd"], False)}
    for cmd, want in cases.items(): assert validate._cargo_test_packages("rust.new.test", cmd) == want, cmd
    assert validate._cargo_test_packages("repository.check.new", "scripts/run-rust-tests.sh", "cargo-test") == ([], True)
    plan: dict[str, object] = {"needs": {"rs_workspace": False, "browser": False}, "all_contract": False, "phases": {"main": ["x"], "gate_exclusive": []}, "groups": [], "graph": {"x": {"packages": [], "unnamed_crates": True, "labels": []}}}
    d = ci_plan.decide(plan); assert d["rust"] == "true" and len(json.loads(d["msrv_shards"])) == 6
    graphs: list[dict[str, object]] = [{}, {"x": {"packages": []}}, {"x": {"packages": [], "unnamed_crates": "true", "labels": []}}]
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
    for n in ("python", "rust", "msrv_shards", "validate_base", "validate_shards"):
        assert jobs["plan"]["outputs"][n] == f"${{{{ steps.select.outputs.{n} }}}}"
    select = next(s for s in jobs["plan"]["steps"] if s.get("id") == "select")
    assert select["env"] == {"PULL_BASE": "${{ github.event.pull_request.base.sha }}", "PULL_HEAD": "${{ github.event.pull_request.head.sha }}", "PUSH_BASE": "${{ github.event.before }}"}
    for line in ('if [[ "$GITHUB_EVENT_NAME" == pull_request ]]; then', 'elif [[ "$GITHUB_EVENT_NAME" == push', 'args="range $PULL_BASE...$PULL_HEAD"', 'args="range $PUSH_BASE..$GITHUB_SHA"', 'args="--all"', "python3 scripts/validate.py $args --json > /tmp/validation-plan.json", "scripts/ci_plan.py /tmp/validation-plan.json", 'cat /tmp/ci-plan.txt >> "$GITHUB_OUTPUT"', "python3 scripts/nightly_partition.py --change /tmp/validation-plan.json > /tmp/validate-shards.txt", 'cat /tmp/validate-shards.txt >> "$GITHUB_OUTPUT"'):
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
    assert cond["install Chromium only when the selected graph needs it"] == "matrix.shard.browser == 'true'"
    assert jobs["validate"]["strategy"] == {"fail-fast": False, "matrix": {"shard": "${{ fromJSON(needs.plan.outputs.validate_shards) }}"}}
    assert not any("npm ci --prefix vibe-talk/contract" in str(s.get("run", "")) for s in steps)
    run = next(s for s in steps if s.get("name") == "run the selected flattened validation graph")
    assert run["env"]["BASE"] == "${{ needs.plan.outputs.validate_base }}"
    assert run["env"]["STEPS"] == "${{ matrix.shard.steps }}"
    assert run["run"] == 'python3 scripts/validate.py --base "$BASE" --steps "$STEPS" --keep-going'
    for job, cmd in (("rust-msrv", "cargo check --locked --workspace --all-targets --manifest-path rs/Cargo.toml"), ("rust-msrv-tests", "cargo test --locked --no-fail-fast $CRATES --all-targets --manifest-path rs/Cargo.toml")):
        [s] = [x for x in jobs[job]["steps"] if x.get("run") == cmd]
        assert "if" not in s and "continue-on-error" not in s
    # Decisions: whole contract, unnamed beside named, named outside allowlist.
    def plan(graph: dict[str, object], full: bool = False) -> dict[str, object]:
        return {"needs": {"rs_workspace": False, "browser": False}, "all_contract": full, "phases": {"main": list(graph), "gate_exclusive": []}, "groups": [], "graph": graph}
    assert len(json.loads(ci_plan.decide(plan({}, True))["msrv_shards"])) == 6
    both = plan({"a": {"packages": ["farmd"], "unnamed_crates": False, "labels": []}, "b": {"packages": [], "unnamed_crates": True, "labels": []}})
    assert len(json.loads(ci_plan.decide(both)["msrv_shards"])) == 6
    named = ci_plan.decide(plan({"x": {"packages": ["farmd"], "unnamed_crates": False, "labels": []}}))
    assert named["rust"] == "true" and json.loads(named["msrv_shards"]) == [{"name": "small", "crates": "-p farmd", "userns": "false"}]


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



def test_a_graph_choosing_a_step_that_cannot_pass_without_a_namespace_asks_for_the_setup(
        monkeypatch: pytest.MonkeyPatch) -> None:
    """#3460: the requirement is declared by one label, and read from the real plan."""
    for paths in (["py/wrkslots/tests/test_lifecycle.py"],   # the namespace shards
                  ["scripts/check_standalone.py"],           # the standalone wrkslots check
                  ["scripts/pid_namespace_init.py"],         # the launcher the shards run under
                  ["rs/wrkslotsd/src/tests.rs"],             # the crate whose test refuses
                  [".github/workflows/cross-dagrun.yml"]):   # a workflow edit selects everything
        assert _decide(paths, monkeypatch)["userns"] == "true", paths
    for paths in (["rs/agentctl/src/main.rs"], ["rs/farmd/src/lib.rs"],
                  ["common/docs/dagrun/USER_GUIDE.template.md"], ["scripts/ci_plan.py"]):
        assert _decide(paths, monkeypatch)["userns"] == "false", paths


def _graph(*labels: list[str]) -> dict[str, object]:
    graph = {f"s{i}": {"packages": [], "unnamed_crates": False, "labels": x}
             for i, x in enumerate(labels)}
    return {"needs": {"rs_workspace": False, "browser": False}, "all_contract": False,
            "phases": {"main": list(graph), "gate_exclusive": []}, "groups": [], "graph": graph}


def test_the_setup_is_asked_for_by_the_label_alone_and_unreadable_labels_refuse() -> None:
    label = ci_plan.USER_NAMESPACE_LABEL
    assert label == "needs-user-namespace"
    assert ci_plan.decide(_graph([]))["userns"] == "false"
    assert ci_plan.decide(_graph(["component-wrkslots"], ["validation-python"]))["userns"] == "false"
    # The group label that selects the shards declares nothing: only the dedicated label does.
    assert ci_plan.decide(_graph(["validation-python-namespace-tests"]))["userns"] == "false"
    assert ci_plan.decide(_graph(["component-wrkslots"], [label]))["userns"] == "true"
    # A plan that doesn't say what its steps are must not quietly turn the setup off.
    plan = _graph([label])
    graph = plan["graph"]
    assert isinstance(graph, dict)
    for bad in (None, "needs-user-namespace", [label, 1], [None]):
        with pytest.raises(SystemExit):
            ci_plan.decide({**plan, "graph": {"s0": {**graph["s0"], "labels": bad}}})
    with pytest.raises(SystemExit):
        ci_plan.decide({**plan, "graph": {"s0": {"packages": [], "unnamed_crates": False}}})


def test_only_the_crate_shard_that_holds_a_refusing_test_asks_for_the_setup(
        monkeypatch: pytest.MonkeyPatch) -> None:
    """The MSRV test job runs the setup for the wrkslotsd shard and no other."""
    def shards(paths: list[str]) -> dict[str, str]:
        return {x["name"]: x["userns"] for x in json.loads(_decide(paths, monkeypatch)["msrv_shards"])}

    assert shards(["rs/wrkslotsd/src/lib.rs"]) == {"wrkslotsd": "true"}
    assert shards(["rs/farmd/src/lib.rs"]) == {"small": "false"}
    assert set(shards(["rs/agentctl/src/main.rs"]).values()) == {"false"}
    broad = shards(["rs/Cargo.toml"])
    assert len(broad) == 6 and [k for k, v in broad.items() if v == "true"] == ["wrkslotsd"]
    assert ci_plan.NAMESPACE_CRATES == ("wrkslotsd",)
    # The shard table and the registry agree: every registered crate sits in some shard.
    in_shards = {c for _, group in ci_plan.MSRV_SHARDS for c in group}
    assert set(ci_plan.NAMESPACE_CRATES) <= in_shards


def _words(command: str) -> list[list[str]]:
    """The command's simple commands, each as shell words, through quotes and operators."""
    import shlex
    lexer = shlex.shlex(command, posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    segments: list[list[str]] = [[]]
    for word in lexer:
        if word and set(word) <= set(";&|()"):
            segments.append([])
        else:
            segments[-1].append(word)
    return [x for x in segments if x]


#: unshare options that take the next word as their value.
_UNSHARE_VALUE_OPTIONS = {"--propagation", "--setgroups", "-S", "--setuid", "-G", "--setgid",
                          "--map-user", "--map-group", "--map-users", "--map-groups", "--root",
                          "-R", "--wd", "-w", "--monotonic", "--boottime", "--argv0"}
#: Each of these asks for a user namespace, alone or by implying `--user`.
_UNSHARE_USER_OPTIONS = ("--user", "--map-root-user", "--map-current-user", "--map-auto",
                         "--map-user", "--map-users", "--map-group", "--map-groups")
#: The short spellings: -U (--user), -r (--map-root-user), -c (--map-current-user).
_UNSHARE_USER_LETTERS = "Urc"


def _unshare_makes_a_user_namespace(words: list[str]) -> bool:
    """Whether this `unshare` word list asks for a user namespace, in any spelling."""
    index = 0
    while index < len(words):
        word = words[index]
        if word == "--":
            return False
        if not word.startswith("-"):
            return False                          # the program it runs
        name = word.split("=", 1)[0]
        if name.startswith("--"):
            if name in _UNSHARE_USER_OPTIONS:
                return True
        elif any(letter in word[1:] for letter in _UNSHARE_USER_LETTERS):
            return True
        if name in _UNSHARE_VALUE_OPTIONS and "=" not in word:
            index += 1
        index += 1
    return False


def _creates_a_user_namespace(command: str) -> bool:
    """Through quotes, `&&`, `;` and a nested `sh -c`, in the spellings `unshare` accepts."""
    try:
        segments = _words(command)
    except ValueError:                            # unbalanced: be conservative, not silent
        import re
        return bool(re.search(r"\bunshare\b[^;&|\n]*(--user|--map-root-user|\s-[A-Za-z]*[rU])",
                              command))
    for words in segments:
        if words[0] in ("echo", "printf"):
            continue
        for index, word in enumerate(words):
            if word.rsplit("/", 1)[-1] == "unshare" and _unshare_makes_a_user_namespace(
                    words[index + 1:]):
                return True
            if " " in word and "unshare" in word and _creates_a_user_namespace(word):
                return True                       # sh -c '... unshare --user ...'
    return False


def test_the_derivation_reads_every_spelling_of_a_user_namespace() -> None:
    """The review's spellings, each fed to the derivation directly."""
    yes = ["unshare --user true", "unshare  --user true", "unshare -U -r true", "unshare -Urmpf true",
           "unshare --map-root-user true", "unshare -r -m sh -c x", "/usr/bin/unshare --user true",
           "cd py && unshare --user --map-root-user --pid --fork --mount-proc python3 x",
           "if command -v unshare >/dev/null && unshare --user --map-root-user true; then x; fi",
           "bash -c 'exec unshare --user --map-user=1000 -- true'",
           "unshare --propagation private -U true", "unshare --user=x true",
           # dagrun's own spelling, and the others util-linux accepts for a user namespace
           "unshare --user --map-current-user -- true", "unshare --map-current-user true",
           "unshare -c true", "unshare --map-auto --pid true", "unshare -mc true",
           "unshare --argv0 foo --user true", "unshare --setuid 0 --map-root-user true"]
    no = ["echo \"unshare --user\"", "unshare --mount true", "unshare -m -p true",
          "unshare --pid --fork true", "scripts/run -r --user", "unshare true --user",
          "podman unshare rm -rf x", "systemctl --user start x", "cargo test -p wrkslotsd"]
    for command in yes:
        assert _creates_a_user_namespace(command), command
    for command in no:
        # `podman unshare` is its own subcommand: no user-namespace flag follows `unshare`.
        assert not _creates_a_user_namespace(command), command


def _standalone_needs_a_namespace(command: str) -> bool:
    """Any `check_standalone.py` run in the command that includes a subset asking for a PID
    namespace. `--list` and help check nothing; `--json` only changes the output of a run."""
    import check_standalone
    for words in _words(command):
        if words[0] in ("echo", "printf") or not any(
                w.rsplit("/", 1)[-1] == "check_standalone.py" for w in words):
            continue
        if any(w in ("--list", "--help", "-h") for w in words):
            continue
        chosen: list[str] = []
        for index, word in enumerate(words):
            if word == "--subset":
                chosen += [w for w in words[index + 1:] if not w.startswith("-")][:1]
            elif word.startswith("--subset="):
                chosen.append(word.split("=", 1)[1])
        if any(s.pid_namespace_scenario and (not chosen or s.name in chosen)
               for s in check_standalone.SUBSETS):
            return True
    return False


def test_the_standalone_route_reads_its_subsets_through_shell_syntax() -> None:
    assert _standalone_needs_a_namespace("python3 scripts/check_standalone.py --subset wrkslots")
    assert _standalone_needs_a_namespace("python3 scripts/check_standalone.py --subset wrkslots; echo x")
    assert _standalone_needs_a_namespace("python3 scripts/check_standalone.py --subset=wrkslots")
    assert _standalone_needs_a_namespace("python3 scripts/check_standalone.py")
    assert not _standalone_needs_a_namespace("python3 scripts/check_standalone.py --list")
    # --json runs the scenario and only changes the output; a --list segment doesn't hide a run.
    assert _standalone_needs_a_namespace("python3 scripts/check_standalone.py --subset wrkslots --json")
    assert _standalone_needs_a_namespace(
        "python3 scripts/check_standalone.py --list; python3 scripts/check_standalone.py --subset wrkslots")
    assert not _standalone_needs_a_namespace(
        "python3 scripts/check_standalone.py --list && python3 scripts/check_standalone.py --help")
    assert not _standalone_needs_a_namespace("echo check_standalone.py --subset wrkslots")


def _crate_tests_need_a_namespace(tag: str, step: dict[str, object]) -> bool:
    """A cargo test step that runs a registered crate, or the whole workspace."""
    cmd = str(step.get("cmd", ""))
    packages, unnamed = validate._cargo_test_packages(tag, cmd, step.get("cmdtype"))
    return bool(set(packages) & set(ci_plan.NAMESPACE_CRATES)) or unnamed


def test_the_label_marks_exactly_the_steps_that_cannot_pass_without_a_user_namespace() -> None:
    """#3460: the labelled set is derived three ways, from the steps' own commands, from the
    standalone subsets and from the crate registry, and must equal them."""
    steps, _ = validate.selected_graph(frozenset(), frozenset(), all_contract=True)

    def labels(step: dict[str, object]) -> list[object]:
        raw = step.get("labels")
        return list(raw) if isinstance(raw, list) else []

    labelled = {tag for tag, step in steps.items() if ci_plan.USER_NAMESPACE_LABEL in labels(step)}
    by_command = {tag for tag, step in steps.items()
                  if _creates_a_user_namespace(str(step.get("cmd", "")))}
    by_subset = {tag for tag, step in steps.items()
                 if _standalone_needs_a_namespace(str(step.get("cmd", "")))}
    by_crate = {tag for tag, step in steps.items() if _crate_tests_need_a_namespace(tag, step)}
    assert by_command and by_subset and by_crate
    assert labelled == by_command | by_subset | by_crate, sorted(
        labelled ^ (by_command | by_subset | by_crate))
    assert "packages.standalone.wrkslots" in labelled
    assert {"rust.wrkslots.test", "repository.check.wrkslots-debug-test"} <= labelled
    assert any(t.startswith("python-lifecycle.namespace.") for t in labelled)
    assert any(t.startswith("python.wrkslots.shard-") for t in labelled)


_CREATION = re.compile(
    r"--map-root-user|--map-current-user|--map-auto|--pid-namespaces|CLONE_NEWUSER|os\.unshare"
    r"|unshare\s+-[A-Za-z]*[rUc]"
    r"|[\"']unshare[\"']\s*,\s*[\"']-[A-Za-z]*[rUc][A-Za-z]*[\"']")


def test_the_inventory_reads_every_spelling_it_claims_and_nothing_nearby() -> None:
    """Each spelling alone, so that dropping one can't hide behind a file that also has another."""
    for text in ("unshare --map-root-user true", "unshare --map-current-user true",
                 "unshare --map-auto --pid x", "unshare(CLONE_NEWUSER)", "os.unshare(os.CLONE_NEWUSER)",
                 "dagrun run --pid-namespaces", "unshare -r sh", "unshare -U sh", "unshare -c sh",
                 "unshare -rm true", "unshare  -Urmpf true", '["unshare", "-r", "x"]',
                 '["unshare", "-rm", "true"]', "vec![\"unshare\", \"-c\", \"sh\"]",
                 "['unshare', '-U']"):
        assert _CREATION.search(text), text
    for text in ("systemctl --user start x", "podman unshare rm -rf x", "a file unshared upstream",
                 "unshare -m true", "unshare -p -f true", '["unshare", "-m", "x"]',
                 '["unshare", "--mount", "x"]', "unshared", "the unshare(1) program"):
        assert not _CREATION.search(text), text


def _tracked_creators() -> set[str]:
    """Every tracked source file that carries a spelling of creating a user namespace that this
    inventory knows (see ci_plan.USER_NAMESPACE_LABEL). A numeric clone flag, bubblewrap and
    Podman are not among them."""
    import subprocess
    root = Path(__file__).resolve().parents[2]
    listed = subprocess.run(["git", "ls-files", "-z", "--", "py", "rs", "scripts", "cross",
                             "vibe-talk", "Makefile"], cwd=root, capture_output=True, text=True,
                            check=True).stdout.split("\0")
    skip = {"scripts/ci_plan.py", "scripts/ci_runner_userns.py", "py/tests/test_ci_plan.py",
            "py/tests/test_ci_runner_userns.py"}
    found: set[str] = set()
    for name in listed:
        if (not name or name in skip or not name.endswith((".py", ".rs", ".sh", ".c", "Makefile"))
                or "/target/" in name):
            continue
        if _CREATION.search((root / name).read_text(encoding="utf-8", errors="replace")):
            found.add(name)
    return found


def test_every_file_that_creates_a_user_namespace_says_which_kind_it_is() -> None:
    """A new creator fails here until someone decides: required (label its steps), allowed to
    skip or fall back (list it with how), or not a test. A required or allowed file that stops
    creating one fails too, so those lists can't rot; the not-a-test list only describes files
    that mention namespaces, and another change may add or drop such a mention."""
    required = set(ci_plan.NAMESPACE_REQUIRED_FILES)
    allowed = set(ci_plan.NAMESPACE_ALLOWANCES)
    not_tests = set(ci_plan.NAMESPACE_NOT_TESTS)
    assert not (required & allowed or required & not_tests or allowed & not_tests)
    found = _tracked_creators()
    declared = required | allowed | not_tests
    assert found <= declared, {"undeclared": sorted(found - declared)}
    assert required | allowed <= found, {"no longer creating": sorted((required | allowed) - found)}
    assert all(ci_plan.NAMESPACE_ALLOWANCES.values()) and all(ci_plan.NAMESPACE_NOT_TESTS.values())
    # Every required Rust file belongs to a registered crate, and every registered crate to a file.
    crates = {name.split("/")[1] for name in required if name.startswith("rs/")}
    assert crates == set(ci_plan.NAMESPACE_CRATES)


def test_the_refusal_idiom_is_confined_to_the_routes_that_are_labelled() -> None:
    """Both required routes refuse without a namespace and offer the host-census opt-in, so a new
    file carrying that opt-in is a new required route that must be labelled before it lands."""
    import subprocess
    root = Path(__file__).resolve().parents[2]
    hits = {line for line in subprocess.run(
        ["git", "grep", "-l", ci_plan.HOST_CENSUS_OPT_IN, "--", "py", "rs", "scripts", "cross",
         "vibe-talk", "Makefile", ":!scripts/ci_plan.py", ":!py/tests/test_ci_plan.py"],
        cwd=root, capture_output=True, text=True, check=False).stdout.split("\n") if line}
    assert hits == set(ci_plan.HOST_CENSUS_FILES), sorted(hits ^ set(ci_plan.HOST_CENSUS_FILES))
    assert set(ci_plan.NAMESPACE_REQUIRED_FILES) <= set(ci_plan.HOST_CENSUS_FILES)
    for workflow in (root / ".github" / "workflows").glob("*.yml"):
        assert "ALLOW_HOST_CENSUS" not in workflow.read_text(), workflow.name


def test_the_runner_setup_runs_only_where_the_plan_asks_for_it() -> None:
    import yaml
    root = Path(__file__).resolve().parents[2]
    flow = yaml.safe_load((root/".github/workflows/cross-dagrun.yml").read_text())["jobs"]
    steps = flow["validate"]["steps"]
    names = [s.get("name") for s in steps]
    [setup] = [s for s in steps if "ci_runner_userns.py" in str(s.get("run", ""))]
    assert setup["run"] == "python3 scripts/ci_runner_userns.py"
    assert setup["if"] == "matrix.shard.userns == 'true'"
    assert "continue-on-error" not in setup and "env" not in setup
    # Before the graph, after the checkout and Python it runs on.
    graph = names.index("run the selected flattened validation graph")
    assert names.index(setup["name"]) == graph - 1
    assert any(str(s.get("uses", "")).startswith("actions/setup-python@") for s in steps[:graph])
    # The MSRV test job asks per crate shard, from the matrix the plan emits.
    msrv = flow["rust-msrv-tests"]["steps"]
    [shard_setup] = [s for s in msrv if "ci_runner_userns.py" in str(s.get("run", ""))]
    assert shard_setup["run"] == "python3 scripts/ci_runner_userns.py"
    assert shard_setup["if"] == "matrix.userns == 'true'"
    assert "continue-on-error" not in shard_setup and "env" not in shard_setup
    test_step = next(i for i, s in enumerate(msrv) if "cargo test" in str(s.get("run", "")))
    assert msrv.index(shard_setup) == test_step - 1
    assert any(str(s.get("uses", "")).startswith("actions/setup-python@") for s in msrv[:test_step])
    # The minimum lane shards the complete tree, including namespace users.
    minimum = flow["python-minimum-tests"]["steps"]
    [preflight] = [s for s in minimum if "ci_runner_userns.py" in str(s.get("run", ""))]
    assert preflight["run"] == "python3 scripts/ci_runner_userns.py"
    assert not {"if", "continue-on-error", "env"} & preflight.keys()
    assert flow["python-minimum-tests"]["runs-on"] == "ubuntu-latest"
    assert "run_pytest_shard.py" in minimum[minimum.index(preflight) + 1]["run"]
    # No other job of this workflow touches the runner's sysctl.
    for name, job in flow.items():
        if name not in ("validate", "rust-msrv-tests", "python-minimum-tests"):
            assert "ci_runner_userns" not in str(job), name
    night = yaml.safe_load((root/".github/workflows/nightly-all.yml").read_text())["jobs"]
    contract = night["contract"]["steps"]
    cnames = [s.get("name") for s in contract]
    [nsetup] = [s for s in contract if "ci_runner_userns.py" in str(s.get("run", ""))]
    assert nsetup["run"] == "python3 scripts/ci_runner_userns.py"
    assert nsetup["if"] == "matrix.shard.userns == 'true'"
    assert "continue-on-error" not in nsetup and "env" not in nsetup
    assert cnames.index(nsetup["name"]) == cnames.index(
        "the entire portable current-toolchain contract") - 1
    for name, job in night.items():
        if name != "contract":
            assert "ci_runner_userns" not in str(job), name
