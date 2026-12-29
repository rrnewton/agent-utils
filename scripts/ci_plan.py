#!/usr/bin/env python3
"""Turn validate's JSON plan into CI lane decisions (#3243).

The workflow used to grep group names out of the human plan. This reads
the chosen steps and the run groups instead, and it refuses a plan it
doesn't recognise rather than quietly turning every lane off.
"""

from __future__ import annotations

import json
import sys
if sys.version_info >= (3, 11):
    import tomllib
else:  # Python 3.10: the tomli package provides the same API
    import tomli as tomllib
from pathlib import Path

PYTHON_GROUPS = {"python", "python-component-tests", "pytest-shards",
                 "python-packages", "workspace"}
#: The one declared requirement (#3460): a step that needs the namespace shape of a runner that
#: allows unprivileged user namespaces. Either it refuses without one, with no skip and no
#: host-census opt-in set (the standalone wrkslots check, the wrkslotsd library tests), or it is a
#: namespace shard, which on this base still falls back to the host shape and which #2685 slice 2
#: stops letting fall back. A hosted job that chooses such a step runs scripts/ci_runner_userns.py
#: first. It is a label of its own, not the group label that selects the namespace shards, so
#: declaring a need never changes what a path selects. A step that merely creates a namespace
#: when it can is not labelled; those are listed below, with how each copes, so relaxing a runner
#: for them stays a decision someone made. The contract tests derive the labelled set from the
#: commands, from the crates and from the refusal idiom, and make every tracked file that
#: creates a namespace in a spelling they know say which kind it is. The spellings are
#: `--map-root-user`, `--map-current-user`, `--map-auto`, `CLONE_NEWUSER`, `os.unshare`,
#: `unshare -r`, `-U` or `-c` spaced or as a quoted argv word, and dagrun's `--pid-namespaces`:
#: a creator in one of those can't be forgotten, while a numeric clone flag, bubblewrap or Podman
#: are outside the inventory. They can't see a refusal written some new way inside a test, which
#: is why the first hosted run is read whole.
USER_NAMESPACE_LABEL = "needs-user-namespace"
#: Crates whose own tests refuse without a user namespace: `real_python_fixtures_run_in_a_pid_
#: namespace` in rs/wrkslotsd/src/tests.rs panics unless WRKSLOTS_TEST_ALLOW_HOST_CENSUS=1, which
#: no workflow sets. Every cargo step that runs one carries the label, and the MSRV test job
#: runs the setup for the crate shard that holds it (and only that shard).
NAMESPACE_CRATES = ("wrkslotsd",)
#: The refusal idiom the required routes share: a test that refuses without a namespace and
#: offers the host-census opt-in. Only these files may carry it.
HOST_CENSUS_OPT_IN = "ALLOW_HOST_CENSUS"
HOST_CENSUS_FILES = frozenset({
    "rs/wrkslotsd/src/tests.rs",        # required: the crate route above
    "scripts/check_standalone.py",      # required: packages.standalone.wrkslots
    "py/tests/test_packaging_infrastructure.py",   # drives check_standalone's own refusal
})
#: Required creators that are not steps' own commands: the standalone check (its subsets that
#: ask for a PID namespace) and the crate above.
NAMESPACE_REQUIRED_FILES = frozenset({"scripts/check_standalone.py", "rs/wrkslotsd/src/tests.rs"})
#: Files that create a user namespace and are allowed to skip or fall back without one. Not
#: labelled: a job that relaxes the runner runs them in their namespace where they used to skip.
NAMESPACE_ALLOWANCES: dict[str, str] = {
    "Makefile": "`make test` falls back to the ordinary full-suite path",
    "py/tests/test_pid_namespace_init.py": "skips when the unshare probe fails",
    "py/tests/test_proccpu.py": "skips when the PID-namespace probe fails",
    "py/wrkslots/tests/test_sandbox_root_spec.py": "skips: user namespaces unavailable on this host",
    "py/wrkslots/tests/test_ownerless_clone.py": "skipif: unprivileged mount namespaces unavailable",
    "py/wrkslots/tests/test_proc_status.py": "skips: no user or network namespace, or no mount",
    "py/wrkslots/tests/test_unit_proof_teardown.py": "one named capability skip when "
                                                     "`unshare -Urmpf true` fails",
    "py/wrkslots/tests/test_validate_batch_seal_ownership.py":
        "skips: user and PID namespaces unavailable",
    "py/wrkslots/tests/test_e2e_stress.py": "runs in the host shape when the probe fails",
    "py/wrkslots/tests/test_lifecycle.py":
        "the cases that probe skip; the pidns holder and the private-mount recovery cases assert, "
        "but they carry no ordinary_environment mark, so they run inside the labelled namespace "
        "shards and in no job of their own (the minimum-Python lanes run the whole tree bare and "
        "aren't relaxed)",
    "py/wrkslots/tests/e2e_coordinator_images.sh": "skips without a user namespace; not a graph "
                                                   "step",
    "py/wrkslots/tests/e2e_foreign_namespace.sh": "skips without a user namespace; not a graph "
                                                  "step",
    "py/wrkslots/tests/git_stand_in.c": "execs plain git when the namespaces are refused",
    "rs/agentctl/tests/console_pty.rs": "falls back to a direct launch; never skipped for want "
                                        "of a namespace",
    "cross/differential.py": "the live pid-namespace check skips only under the pid-namespace "
                             "allowance both workflows set",
    "py/tests/test_pid_namespaces.py": "the live cases skip when the host refuses; the refusal "
                                       "cases drive fakes",
    "rs/dagrun/tests/pid_namespace_smoke.rs": "skips its in-namespace legs when unavailable and "
                                              "asserts dagrun's loud refusal",
    "py/wrkslots/tests/test_remove_write_rust.py": "skips: cannot hold the slot through its "
                                                   "mapped root here",
    "py/wrkslots/tests/test_slot_images.py": "skips: unprivileged user and mount namespaces "
                                             "unavailable",
    "py/wrkslots/tests/test_handoff_write_rust.py": "skips: unprivileged mount namespaces are "
                                                    "unavailable",
    "scripts/suite10_drills.py": "skips the PID-namespace and masked-/proc drills when the unshare probe fails",
}
#: Files that carry one of the inventory's spellings without a test creating a namespace there:
#: production code that creates one when asked, and test files that assert, build or describe the
#: text (privexec's comments about map rows are one; it is a test file that creates none).
NAMESPACE_NOT_TESTS: dict[str, str] = {
    "py/wrkslots/cli.py": "production: creates namespaces on request",
    "py/wrkslots/sandbox.py": "production: the sandbox's namespaces",
    "py/wrkslots/sockdiag.py": "production",
    "rs/agentctl/src/masked.rs": "production: the mask namespace launcher",
    "py/tests/test_validation_graph_contract.py": "asserts the shard commands' text",
    "py/tests/test_packaging_infrastructure.py": "builds check_standalone's probe text for its "
                                                 "own tests",
    "py/wrkslots/tests/test_privexec.py": "describes the map rows the shards' namespace gives "
                                          "(#2685 slice 2's parser tests); creates none",
    "py/dagrun/capabilities.py": "production: dagrun's capability report",
    "py/dagrun/cli.py": "production: dagrun's --pid-namespaces option",
    "py/dagrun/model.py": "production: dagrun's step model",
    "py/dagrun/pid_namespace.py": "production: dagrun's namespace wrapper",
    "rs/dagrun/src/capabilities.rs": "production: dagrun's capability report",
    "rs/dagrun/src/cli.rs": "production: dagrun's --pid-namespaces option",
    "rs/dagrun/src/pid_namespace.rs": "production: dagrun's namespace wrapper",
    "rs/dagrun/src/scheduler.rs": "production: dagrun's scheduler",
    "rs/dagrun-model/src/model.rs": "production: dagrun's step model",
    "py/tests/test_cross_skip_accounting.py": "drives fake pid-namespace refusals through the "
                                              "skip accounting",
    "py/tests/test_enforcement_manifest.py": "asserts the enforcement manifest's text",
    "rs/agentctl/src/subagents/headless/takeover.rs": "argv test data for reading a launch; "
                                                      "creates none",
}
# Full MSRV tests in one job timed out at 45 minutes before seven crates
# ran (50742502371). Groups are explicit, never everything-else: a new
# workspace member must fail the contract until someone places it.
MSRV_SHARDS = (
    ("agentctl", ("agentctl",)),
    ("merge-queue", ("merge-queue",)),
    ("wrkslotsd", ("wrkslotsd",)),
    ("viz-planning", ("wrkviz", "tick-hub", "pr-landing-planner")),
    ("dagrun", ("dagrun", "dagrun-model", "testrun-core")),
    ("small", ("build-stamp", "herdr-run", "agent-queue", "agent-harness",
               "claude-stream-session", "term-backend", "chat-subscription",
               "chat-subscription-plugin", "chat-subscription-fake",
               "chat-subscription-slack", "chat-subscription-discord",
               "gh-paced", "agent-usage", "agent-teams", "change-classifier",
               "local-ci-hub", "dirsize", "farmd")),
)


def _strings(value: object) -> list[str]:
    return [x for x in value if isinstance(x, str)] if isinstance(value, list) else []


def _object(value: object) -> dict[str, object]:
    return value if isinstance(value, dict) else {}


def decide(plan: dict[str, object]) -> dict[str, str]:
    needs = _object(plan.get("needs"))
    phases = _object(plan.get("phases"))
    groups = plan.get("groups")
    if (not isinstance(needs.get("rs_workspace"), bool)
            or not isinstance(needs.get("browser"), bool)
            or not isinstance(plan.get("all_contract"), bool)
            or not isinstance(groups, list)
            or not all(isinstance(g, dict) and isinstance(g.get("name"), str)
                       and isinstance(g.get("state"), str) for g in groups)
            or not isinstance(plan.get("graph"), dict)
            or any(not isinstance(phases.get(key), list)
                   or not all(isinstance(x, str) for x in phases[key])  # type: ignore[attr-defined]
                   for key in ("main", "gate_exclusive"))):
        raise SystemExit("ci_plan: this isn't a validate --json plan; refusing to guess")
    steps = {x for key in ("main", "gate_exclusive") for x in _strings(phases.get(key))}
    graph = _object(plan.get("graph"))
    if any(not isinstance(graph.get(tag), dict)
           or not isinstance(_object(graph.get(tag)).get("unnamed_crates"), bool)
           or not isinstance(_object(graph.get(tag)).get("packages"), list)
           or len(_strings(_object(graph.get(tag)).get("packages"))) != len(
               _object(graph.get(tag)).get("packages") or [])  # type: ignore[arg-type]
           for tag in steps):
        raise SystemExit("ci_plan: a chosen step has no crate scope; refusing to guess")
    # Labels are how a step declares it needs a user namespace; a plan whose steps don't carry
    # them would quietly turn the runner setup off, so it refuses like any other unknown plan.
    if any(not isinstance(_object(graph.get(tag)).get("labels"), list)
           or len(_strings(_object(graph.get(tag)).get("labels"))) != len(
               _object(graph.get(tag)).get("labels") or [])  # type: ignore[arg-type]
           for tag in steps):
        raise SystemExit("ci_plan: a chosen step has no labels; refusing to guess")
    raw_groups = plan.get("groups")
    run_groups = {str(g["name"]) for g in (raw_groups if isinstance(raw_groups, list) else [])
                  if isinstance(g, dict) and g.get("state") == "run"}
    crates = {p for tag in steps for p in _strings(_object(graph.get(tag)).get("packages"))}
    unnamed = any(_object(graph.get(tag)).get("unnamed_crates") is True for tag in steps)
    full = bool(plan["all_contract"]) or unnamed
    known = {c for _, group in MSRV_SHARDS for c in group}
    if crates - known:
        raise SystemExit(f"ci_plan: ungrouped MSRV crates {sorted(crates - known)}")
    # `userns` is per shard: only the shard that runs a crate listed in NAMESPACE_CRATES asks the
    # job to allow namespaces on its runner (#3460).
    shards = [{"name": name,
               "crates": " ".join(f"-p {c}" for c in group if full or c in crates),
               "userns": str(any(c in NAMESPACE_CRATES for c in group
                                 if full or c in crates)).lower()}
              for name, group in MSRV_SHARDS if full or set(group) & crates]
    return {
        "browser": str(bool(needs.get("browser"))).lower(),
        # Crates or unnamed cargo work turn the lane on by themselves,
        # since rs_workspace is a tag allowlist a new repository step
        # could sit outside while still testing the workspace.
        "rust": str(bool(needs.get("rs_workspace")) or bool(crates) or full).lower(),
        # Run groups, not components: shared pytest infrastructure selects
        # groups with no component, and a Rust-only change to a tool with
        # Python steps shouldn't buy six shards.
        "python": str(bool(run_groups & PYTHON_GROUPS)).lower(),
        "msrv_shards": json.dumps(shards),
        # Whether any chosen step needs a user namespace, and so whether the job that runs the
        # graph must first allow them on its disposable runner (#3460).
        "userns": str(any(USER_NAMESPACE_LABEL in _strings(_object(graph.get(tag)).get("labels"))
                          for tag in steps)).lower(),
    }


def check_partition(manifest: Path | None = None) -> None:
    path = manifest or Path(__file__).resolve().parents[1] / "rs/Cargo.toml"
    members = tomllib.loads(path.read_text(encoding="utf-8"))["workspace"]["members"]
    grouped = [c for _, group in MSRV_SHARDS for c in group]
    if sorted(grouped) != sorted(members) or len(grouped) != len(set(grouped)):
        raise SystemExit("ci_plan: MSRV shards don't partition workspace members; "
                         f"missing={sorted(set(members)-set(grouped))} "
                         f"extra={sorted(set(grouped)-set(members))}")


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        print("usage: ci_plan.py PLAN.json", file=sys.stderr)
        return 2
    check_partition()
    plan: object = json.loads(Path(argv[0]).read_text(encoding="utf-8"))
    if not isinstance(plan, dict):
        print("ci_plan: the plan isn't an object", file=sys.stderr)
        return 2
    for key, value in decide(plan).items():
        print(f"{key}={value}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
