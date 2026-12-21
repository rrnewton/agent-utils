#!/usr/bin/env python3
"""Run the checks this change actually needs, and say what was skipped and why.

The portable, current-toolchain repository contract is expensive. A full run builds and tests all
workspace code, runs the cross-language differential over every paired tool, and then packages and
smoke-installs eight distributions and seven crates. That is the right price for a broad or
unclassified change. It is the wrong price for a change to an independent tool or to
repository-only prose: checks that cannot observe the edit only make the author wait.

So this maps changed paths onto the checks that could plausibly go red because of them and reports
the plan by name. Broad groups say RUN or skip; when component labels select only part of a broad
group, the report says narrow rather than falsely claiming that group cannot observe the edit.
A selector that quietly does less is indistinguishable from one that is broken, so expected work
is always reported explicitly rather than dropped in silence.

Two safety properties, both tested in `--self-test`:

* **An unrecognised path selects EVERYTHING.** Adding a new top-level directory must not silently
  opt out of validation. Unknown means unknown, and unknown means run the lot. Two files are
  routed by what their diff actually says rather than by their path alone (#3054
  validate-selection-precision): ``rs/Cargo.lock`` selects the components its changed packages
  can reach, and ``validation/components.json`` selects the components whose entries changed.
  Anything that diff cannot prove — an added or deleted file, a parse failure, a new workspace
  member, a structural manifest change, or no diff at all — keeps the broad path rule. A crate's
  own paths close over the current lock's dependents as well, because a library change earns its
  *user* the version bump and the manifest's reverse dependencies have forgotten a real user
  before; a lock that can't prove those dependents runs everything.
* **`--all` is always available**. It runs the entire main-phase contract; since #1190 its
  gate-exclusive cross steps are still path-filtered (fail-closed, named in the plan), because
  at gate prices half of all heads were paying ~22 minutes for differentials their paths
  cannot affect (#1180 Part B). **`--all --cross-all`** is the unfiltered contract the nightly
  and release paths use (`make validate-all`). Selection is a convenience for the edit-run
  loop, not a new definition of "validated".
* **The five cross differentials run in the main phase** (#1249 cross-differentials-robust
  brought each back de-timed, with load proof, after the owner disabled the real-time-sensitive
  versions on 2026-11-10, reply 346). They carry only their component's label, so one tool's
  cross edit doesn't buy another tool's differential; a shared input — the differential runner
  itself or a workspace manifest — plans the whole cross fragment (#3241). No step
  carries `gate-exclusive` today. The label and `--cross-differentials` stay for a future step
  that needs isolation, and the flags force the cross fragment into a selected plan.
* **Real-time-sensitive steps labelled `disabled-optin` are disabled by default** (same
  owner decision; #1250 vibe-talk-timing-robust and #1252 timeline-benchmark-optin track
  bringing them back as behaviour-only checks): no default or `--all` run selects them, and
  every plan names them as skipped. `--include-disabled` (or
  `AGENT_UTILS_INCLUDE_DISABLED=1`) is the explicit opt-in that runs them on demand.

Usage:
    python3 scripts/validate.py                 # this tree, against origin/main
    python3 scripts/validate.py commit REV      # one commit, exactly (#3242)
    python3 scripts/validate.py range A..B      # the net diff
    python3 scripts/validate.py range A...B     # since the merge base: the pull request
    python3 scripts/validate.py all             # the entire portable contract
    python3 scripts/validate.py adv ...         # groups, opt-ins, evidence, the self-test

  A commit or range is judged with no working tree in it, using that tree's
  manifest, lock and graph, so a dirty checkout can plan any commit honestly
  and an old commit keeps its own steps while its
  components still match this planner; older trees refuse by name. Running one needs it checked out
  cleanly. `--list` prints the plan, `--json` prints it as JSON with nothing
  else on stdout, and `--keep-going` reports every independent failure. The
  older flag spellings still parse, because gate.py and the workflows read
  them; `--base HEAD~1` in particular still means this tree against a base,
  uncommitted work included, which is why it was never a commit.

  Older spellings, kept as aliases:
    python3 scripts/validate.py --base HEAD~1
    python3 scripts/validate.py --all           # the entire portable contract (cross steps path-filtered, #1190)
    python3 scripts/validate.py --all --cross-all  # the entire contract, no cross path filter
    python3 scripts/validate.py --cross-differentials  # also plan every cross differential, and any gate-exclusive step
    python3 scripts/validate.py --include-disabled --all  # on demand only: also run steps disabled until robust (#1250, #1252)
    python3 scripts/validate.py --keep-going    # report every independent failure, not just the first
    python3 scripts/validate.py --list          # print the plan, run nothing
    python3 scripts/validate.py --self-test     # check the mapping itself, offline

EVIDENCE. ``--evidence-dir DIR`` (#3143 validate-evidence-handover) hands one run's
evidence to a caller-owned directory outside the checkout, because the cross-coverage
and per-case timing records otherwise live in temporary directories this process
deletes, and the plan exists only as printed lines. ``plan.json`` carries the selection
before anything runs, the runners write their raw records into ``cross-coverage/`` and
``case-timings/``, and ``records.json`` closes the handover with the verdict, what was
expected and missing, and a hash of every file. A run that dies before that last file
has a plan and partial records, which is exactly what it should leave. With ``--list``
only the plan is written.

HOST SETTINGS. A host may need to tell the graph which npm binary to run, a package registry
mirror, or a Node release mirror -- facts about the machine that the repository must not name.
They go in ${XDG_CONFIG_HOME:-~/.config}/agent-utils/validate.env, one KEY=VALUE per line ('#'
comments and blank lines allowed, VALUE taken literally), and only these keys are accepted:
AGENT_UTILS_NPM, AGENT_UTILS_NODE_DIST_URL, npm_config_registry. Any other key, a malformed or
repeated line, or an empty value stops validation before it starts. The values reach the
validation graph's environment and nothing else; a variable already set in the caller's
environment wins. Each run prints the file and the keys it set, never their values.
"""

from __future__ import annotations

import argparse
import ast
import atexit
import contextlib
import copy
import functools
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
from collections.abc import Iterator, Mapping, Sequence
from pathlib import Path
from types import FrameType
from typing import NamedTuple, TextIO

import case_timings
import private_tmp
import slot_root
from run_component_tests import (
    Manifest,
    ManifestError,
    components_for_paths,
    load_manifest,
    load_manifest_at,
    separate_suites_for_paths,
)

REPO_ROOT = Path(__file__).resolve().parent.parent

#: The variable pytest reads for the root of its numbered temp directories (#941
#: gate-pytest-basetemp-leak). Without it every pytest process numbers its own basetemp under
#: the shared ``/tmp/pytest-of-USER``, where its keep-three retention never catches up.
PYTEST_TEMPROOT_ENV = "PYTEST_DEBUG_TEMPROOT"
#: Prefix of one validation run's private pytest temp root, in the system temp directory.
PYTEST_ROOT_PREFIX = "validate-pytest-"
#: How long a root a killed run left behind must stand untouched before a later run removes it.
STALE_PYTEST_ROOT_SECONDS = 24 * 3600


DOCS = "docs"
# Full-impact wiring (the root graph and authoritative workflows) activates every
# group, including this umbrella for component-only nodes. It deliberately has no narrow emitter.
WORKSPACE = "workspace"
PYTHON = "python"
PYTHON_COMPONENT_TESTS = "python-component-tests"
PYTEST_SHARDS = "pytest-shards"
PYTHON_NAMESPACE_TESTS = "python-namespace-tests"
RUST = "rust"
RUST_WORKSPACE_TESTS = "rust-workspace-tests"
CROSS = "cross"
PACKAGES = "packages"
PYTHON_PACKAGES = "python-packages"
RUST_PACKAGES = "rust-packages"
VIBE_TALK = "vibe-talk"
VIBE_TALK_PAGE = "vibe-talk-page"
TIMELINE_BROWSER = "timeline-browser"
HYGIENE = "hygiene"

#: Logical selection groups map one-to-one onto labels in the flattened validation DAG. A full
#: run omits label selection and therefore executes every node exactly once.
GROUPS: tuple[str, ...] = (
    HYGIENE,
    DOCS,
    PYTHON,
    PYTHON_COMPONENT_TESTS,
    PYTEST_SHARDS,
    PYTHON_NAMESPACE_TESTS,
    RUST,
    RUST_WORKSPACE_TESTS,
    WORKSPACE,
    CROSS,
    PACKAGES,
    PYTHON_PACKAGES,
    RUST_PACKAGES,
    TIMELINE_BROWSER,
    VIBE_TALK,
    VIBE_TALK_PAGE,
)

GROUP_LABELS: dict[str, str] = {
    HYGIENE: "validation-hygiene",
    DOCS: "validation-docs",
    PYTHON: "validation-python",
    PYTHON_COMPONENT_TESTS: "validation-python-component-tests",
    PYTEST_SHARDS: "validation-pytest-shards",
    PYTHON_NAMESPACE_TESTS: "validation-python-namespace-tests",
    RUST: "validation-rust",
    RUST_WORKSPACE_TESTS: "validation-rust-workspace-tests",
    WORKSPACE: "validation-workspace",
    CROSS: "validation-cross",
    PACKAGES: "validation-packages",
    PYTHON_PACKAGES: "validation-python-packages",
    RUST_PACKAGES: "validation-rust-packages",
    TIMELINE_BROWSER: "validation-timeline",
    VIBE_TALK: "validation-vibe-talk",
    VIBE_TALK_PAGE: "validation-vibe-talk-page",
}

ALL_GROUPS: frozenset[str] = frozenset(GROUPS)

#: Groups that run for EVERY change, whatever the paths. A group belongs here only if a change
#: anywhere could break it -- which for a repo-wide text scan is the literal truth.
ALWAYS: frozenset[str] = frozenset({HYGIENE})

#: Why a group runs, phrased so the reason survives being read months later.
WHY: dict[str, str] = {
    DOCS: "a document that is embedded into packaged user guides changed",
    PYTHON: "Python source or its validation configuration changed",
    PYTHON_COMPONENT_TESTS: "shared Python component-test infrastructure changed",
    PYTEST_SHARDS: "the pytest sharding implementation changed",
    PYTHON_NAMESPACE_TESTS: "the mapped-namespace test launcher changed",
    RUST: "Rust source or its validation configuration changed",
    RUST_WORKSPACE_TESTS: "shared Rust workspace manifests or locks changed",
    WORKSPACE: "shared workspace configuration changed",
    CROSS: "code with a paired cross-language implementation changed",
    PACKAGES: "something that ships inside a distribution changed",
    PYTHON_PACKAGES: "Python packaging inputs or checks changed",
    RUST_PACKAGES: "Rust packaging inputs or checks changed",
    VIBE_TALK: "vibe-talk changed (it is outside the Rust workspace and has its own suite)",
    VIBE_TALK_PAGE: "page assets changed: all browser, page, embedded-page Rust, and build checks",
    TIMELINE_BROWSER: (
        "the timeline's browser-facing assets or its browser suite changed; these drive a real"
        " Chromium and are the only checks that can see a rendering or interaction regression"
    ),
    HYGIENE: (
        "always: a consuming project's name can be typed into any file, a documented default"
        " can be broken from either the prose or the code side, and renaming any file or"
        " rewording any heading can break a website link"
    ),
}

#: Longest prefix wins, so `scripts/embed_userguides.py` beats the bare `scripts/` catch-all.
PREFIX_RULES: tuple[tuple[str, frozenset[str]], ...] = (
    # Page inputs cannot change Rust formatting/lints or the Python operator tools.
    # Keep all Rust tests: several read page source or serve its embedded assets.
    ("vibe-talk/web/", frozenset({VIBE_TALK_PAGE})),
    # The tool's own gate includes strict typing for its Python operator scripts. Keeping that
    # check beside the scripts means a one-line helper fix no longer drags in the unrelated Rust
    # and Python workspaces merely to reach the repository-wide mypy invocation.
    ("vibe-talk/scripts/", frozenset({VIBE_TALK})),
    # Two graph steps invoke its targets (see PATH_STEPS); the focused
    # workflow triggers on the whole directory and runs container-smoke.
    ("vibe-talk/Makefile", frozenset()),
    # The focused workflow builds the image; a unit test reads the file.
    ("vibe-talk/Containerfile", frozenset()),
    # Prose hygiene judges, plus the files unit tests read (PATH_STEPS).
    *((f"vibe-talk/{name}", frozenset()) for name in (
        "README.md", "SETUP.md", "CHANGELOG.md", "RELATED_WORK.md",
        "QUICKSTART.md", "AGENTS.md", "docs/ui-rules.md",
        "systemd/vibe-talk-local-tts.service.example",
        "vibe-talk.example.toml", "vibe-talk.env.example")),
    ("vibe-talk/", frozenset({VIBE_TALK})),
    # The root container-context filter exists only for the vibe-talk image build.
    (".dockerignore", frozenset({VIBE_TALK})),
    # Shared workspace manifests and test configuration can affect every component. Tool-owned
    # source below these paths is resolved through validation/components.json instead.
    # Workspace dependency, feature, and profile changes can alter both implementations' runtime
    # behavior even when no paired source file changed, so they owe the parity contract too.
    (
        "rs/Cargo.toml",
        frozenset({RUST, RUST_WORKSPACE_TESTS, CROSS, RUST_PACKAGES}),
    ),
    # This broad lock rule is the fallback, not the usual answer. When the
    # caller supplies the lock's diff, `_lock_selection` selects only the
    # components the changed packages can reach (#3054); a one-line version
    # bump for one crate was buying every Rust test, the cross group and
    # every Rust package. Without a diff, or with one it cannot prove, the
    # selector keeps exactly this.
    (
        "rs/Cargo.lock",
        frozenset({RUST, RUST_WORKSPACE_TESTS, CROSS, RUST_PACKAGES}),
    ),
    # Every public Rust launcher dispatches through this one script. A change can affect every
    # tool, package smoke, and cross-runtime invocation, so treating it as one component would be
    # false precision; run the complete portable contract explicitly.
    ("rs/bin/wrkslotsd", frozenset({RUST, RUST_WORKSPACE_TESTS, RUST_PACKAGES})),
    ("rs/bin/wrkvizd", frozenset({RUST, RUST_WORKSPACE_TESTS, RUST_PACKAGES})),
    ("rs/bin/cargo-runner", frozenset(GROUPS)),
    # Step-level rules below (#1253): the two fmt steps, not both suites.
    ("rustfmt.toml", frozenset()),
    (
        "py/pyproject.toml",
        frozenset({PYTHON, PYTHON_COMPONENT_TESTS, PYTEST_SHARDS}),
    ),
    # These are imported by tests across component and lifecycle lanes. No single tool owns their
    # effects, so use the conservative all-workspace test boundary.
    ("py/tests/__init__.py", frozenset({PYTHON, PYTHON_COMPONENT_TESTS})),
    ("py/tests/conftest.py", frozenset({PYTHON, PYTHON_COMPONENT_TESTS})),
    # Browser assets are also owned by wrkviz through the component manifest; this group adds the
    # real browser checks to that component's unit/package/cross closure.
    ("py/wrkviz/static/", frozenset({TIMELINE_BROWSER, PYTHON})),
    ("py/tests/js/", frozenset({TIMELINE_BROWSER, PYTHON})),
    # The language indexes are package-check inputs: each checker verifies that its public index
    # names exactly the distributions it ships. These exact rules must not bleed into a future
    # `py/README.md.generated`, which `_rule_matches` prevents.
    ("py/README.md", frozenset({PYTHON_PACKAGES})),
    ("rs/README.md", frozenset({RUST_PACKAGES})),
    # Rust-only components have crate-owned test labels, including embedded guide edits.
    ("rs/gh-paced/", frozenset({RUST})),
    ("common/docs/gh-paced/", frozenset({DOCS, RUST})),
    ("rs/agent-usage/", frozenset({RUST})),
    ("common/docs/agent-usage/", frozenset({DOCS, RUST})),
    ("rs/agent-teams/", frozenset({RUST})),
    ("common/docs/agent-teams/", frozenset({DOCS, RUST})),
    ("rs/merge-queue/", frozenset({RUST})),
    ("rs/change-classifier/", frozenset({RUST})),
    ("common/docs/change-classifier/", frozenset({DOCS, RUST})),
    ("rs/dirsize/", frozenset({RUST})),
    ("rs/farmd/", frozenset({RUST})),
    ("common/docs/farmd/", frozenset({DOCS, RUST})),
    ("common/docs/dirsize/", frozenset({DOCS, RUST})),
    ("common/docs/merge-queue/", frozenset({DOCS, RUST})),
    ("cross/", frozenset({CROSS})),
    ("common/docs/", frozenset({DOCS})),
    ("common/README.md", frozenset()),
    ("skills/agentctl/", frozenset({DOCS})),
    # Dagrun owns the examples, and its component steps include both
    # example runs; the cross group only added unrelated differentials.
    ("examples/", frozenset()),
    # The log fetcher and its shell wrapper. Type-checked by `make check` (mypy walks the repo)
    # and covered by `py/tests/test_agent_log_archive_fetcher.py`, so it owes the workspace
    # group -- and nothing else: it ships in no distribution and has no cross-language twin.
    # Before this rule it read as unclassified and selected EVERY group, which is the safe
    # direction to be wrong in but meant a one-line fetcher change ran vibe-talk's Rust suite.
    ("scripts/agent-log-archive/", frozenset({PYTHON})),
    ("scripts/embed_userguides.py", frozenset({DOCS, PACKAGES})),
    ("scripts/check_python_packages.py", frozenset({PYTHON_PACKAGES})),
    ("scripts/check_rust_packages.py", frozenset({RUST_PACKAGES})),
    # Its subsets install Python distributions and run beside the package smoke checks.
    ("scripts/check_standalone.py", frozenset({PYTHON_PACKAGES})),
    ("scripts/with-node22", frozenset({TIMELINE_BROWSER})),
    ("scripts/provision-node-packages", frozenset({TIMELINE_BROWSER, VIBE_TALK})),
    ("scripts/provision-node22", frozenset({TIMELINE_BROWSER})),
    # These define the planner or executable graph itself; only the complete portable contract can prove a
    # change to them. The exact rules beat the repository-infrastructure component mapping.
    ("scripts/validate.py", frozenset(GROUPS)),
    ("scripts/gate.py", frozenset({PYTHON_COMPONENT_TESTS})),
    ("scripts/validate_receipt.py", frozenset({PYTHON_COMPONENT_TESTS})),
    ("scripts/validate_request.py", frozenset({PYTHON_COMPONENT_TESTS})),
    ("scripts/validate_sampler.py", frozenset({PYTHON_COMPONENT_TESTS})),
    ("scripts/run_component_tests.py", frozenset({PYTHON_COMPONENT_TESTS})),
    ("scripts/run_pytest_shard.py", frozenset({PYTEST_SHARDS})),
    ("scripts/pid_namespace_init.py", frozenset({PYTHON_NAMESPACE_TESTS})),
    # The root file stays global on evidence, not habit: its learned
    # memory ceiling bounds every step, its after edges order five
    # fragments, and removing an include removes that work entirely.
    ("validation.dag.yaml", frozenset(GROUPS)),
    # Generated schemas (#2808): exact rules, so the owning component in
    # components.json and always-on hygiene freshness checks run, not
    # every group. A new schema falls through to validation/ below.
    ("validation/schemas/queue-item.schema.json", frozenset()),
    ("validation/schemas/tombstone.schema.json", frozenset()),
    ("validation/schemas/quarantine-sidecar.schema.json", frozenset()),
    ("validation/schemas/wrkslots-active-state.schema.json", frozenset()),
    ("validation/schemas/wrkslots-archived-state.schema.json", frozenset()),
    ("validation/schemas/wrkslots-handoff-sidecar.schema.json", frozenset()),
    ("validation/schemas/wrkslots-handoff-sidecar-v1.schema.json", frozenset()),
    ("validation/schemas/wrkviz-timeline-v3-bootstrap.schema.json", frozenset()),
    ("validation/schemas/local-ci-hub-run-v1.schema.json", frozenset()),
    # A routed fragment runs its own steps (#3247, see FRAGMENTS below):
    # registering one light Rust step was planning about 410 steps, 247 of
    # them vibe-talk. The primary group beside each fragment is what CI's
    # compatibility lanes read, and the graph contract arrives through
    # repository-infrastructure's ownership of validation/.
    ("validation/rust.dag.yaml", frozenset({RUST})),
    ("validation/cross.dag.yaml", frozenset({CROSS})),
    ("validation/examples.dag.yaml", frozenset({CROSS})),
    ("validation/packages.dag.yaml", frozenset({PYTHON_PACKAGES})),
    ("validation/rust-packages.dag.yaml", frozenset({RUST_PACKAGES})),
    ("validation/python-components.dag.yaml", frozenset({PYTHON})),
    ("validation/python-lifecycle.dag.yaml", frozenset({PYTHON})),
    ("validation/timeline.dag.yaml", frozenset({TIMELINE_BROWSER})),
    # Its dependents ride along (see fragment_steps). Python is the group
    # CI reads; Rust it derives from the chosen crates.
    ("validation/repository.dag.yaml", frozenset({PYTHON, RUST})),
    # Two registries have a checker that judges them whole (#3247): the
    # signal allowlist runs in always-on hygiene, and a gate test loads
    # the real known-red list, which nothing judged before. Their
    # component still brings the graph contract. Editions stays global,
    # because the resolver dispatches every tool through it at runtime.
    # The functional smoke and its fixtures have one observer, the
    # rust-only check in the Rust group. Nothing builds the Containerfile
    # today, so the global rule wasn't covering it either.
    ("validation/rust-only/", frozenset({RUST})),
    ("validation/known-red.toml", frozenset()),
    ("validation/signal-targets.toml", frozenset()),
    # The rest of validation/ stays global, and a new fragment must be
    # routed on purpose. Editions can switch the primary dagrun that runs
    # every step, while hosted jobs install python-tools before planning,
    # so a pin can break pytest, mypy, packaging or either browser suite.
    # components.json is the one member whose diff can prove less:
    # `_manifest_selection` selects the changed entries and their
    # dependents when the caller supplies the diff (#3054). No diff, or a
    # structural one, lands here.
    ("validation/", frozenset(GROUPS)),
    # Their own group is always-on, so naming them here only stops them reading as unclassified.
    ("scripts/check_editions.py", frozenset()),
    ("scripts/check_agent_queue_schemas.py", frozenset()),
    ("scripts/check_local_ci_hub_schemas.py", frozenset()),
    ("scripts/check_wrkslots_schemas.py", frozenset()),
    ("scripts/check_wrkviz_schemas.py", frozenset()),
    ("scripts/check_rust_only.py", frozenset()),
    ("scripts/check_client_names.py", frozenset()),
    ("scripts/check_confidential_names.py", frozenset()),
    ("scripts/check_tool_versions.py", frozenset()),
    ("scripts/check_documented_defaults.py", frozenset()),
    ("scripts/check_issue_numbers.py", frozenset()),
    ("scripts/check_issue_parse.py", frozenset()),
    ("scripts/check_signal_targets.py", frozenset()),
    # Shared by the shard supervisor, the component runner and gate.py, so a
    # change owes both the component-test and sharded-pytest selections.
    ("scripts/orphan_custody.py", frozenset({PYTHON_COMPONENT_TESTS, PYTEST_SHARDS})),
    ("scripts/check_site.py", frozenset()),
    # The public website is static HTML and CSS that nothing builds or embeds. Its checker runs in
    # the always-on hygiene group because the site links into the whole tree: a renamed document
    # or a reworded heading ANYWHERE can break it, so a site-only rule here could not be complete.
    # site/demos/ holds the Python that records the site's media clips; a Python file there owes
    # repository-wide strict typing, which the root-mypy rule in selection_for adds.
    ("site/", frozenset()),
    # Its component still adds PYTHON; PATH_STEPS adds the other callers.
    ("scripts/check_no_any.py", frozenset()),
    # Submodules: each project under ext/ has its own repository, CI and releases, and nothing in
    # this repository builds, embeds or tests it, so a pin bump owes only the always-on hygiene
    # group. Exact rules, not "ext/": a new submodule must be classified on purpose.
    (".gitmodules", frozenset()),
    ("ext/minibeads", frozenset()),
    # Prose and agent-facing material. Not embedded anywhere, so nothing can go red for it.
    (".minibeads/", frozenset()),
    ("ai_docs/", frozenset()),
    ("reviews/", frozenset()),
    ("skills/", frozenset()),
    ("bin/", frozenset()),
    # A tool's launcher link belongs to that tool (#1253). Most are symlinks
    # to the resolver, and dispatch-wiring, which asserts every link's
    # target and the exact inventory, arrives through
    # repository-infrastructure's ownership of the directory. Ownership
    # also means a launcher edit now owes its tool a version bump, as
    # four launchers already did. Three files
    # stay global below: the resolver every tool dispatches through, the
    # dagrun link validate itself runs, and the source fingerprint every
    # Rust snapshot trusts. A new launcher falls through to them too.
    *((f"common/bin/{name}", frozenset()) for name in (
        "agent-scratch", "agentctl", "cpuset-alloc", "dirsize", "herdr-agent",
        "herdr-chat", "herdr-run", "herdr-subagents", "local-ci-hub",
        "parallel-experiment-runner", "pr-landing-planner", "run-agent-prompt",
        "tick-hub", "wrkslots", "wrkviz")),
    # The group turns on CI's Python 3.10 lanes, where the shadow tests
    # load the suffix-less helper directly; mypy never scans it. The soak
    # dispatcher carries inline Python and drives py/bin/wrkslots, so it
    # keeps those lanes too rather than losing them to a narrowing.
    ("common/bin/wrkslots-shadow", frozenset({PYTHON})),
    ("common/bin/wrkslots-soak", frozenset({PYTHON})),
    ("common/bin/", frozenset(GROUPS)),
    # Three graph steps invoke root make targets, all in the Python lane,
    # and repository-infrastructure's tests read the rest of the file.
    # Targets no step runs weren't covered by the global rule either.
    ("Makefile", frozenset({PYTHON})),
    # The launcher build runs setup rs, and its dependents ride along
    # through PATH_STEPS; the Python lane covers setup py's own checks.
    ("setup", frozenset({PYTHON})),
    ("README.md", frozenset()),
    ("CHANGELOG.md", frozenset()),
    ("QUICKSTART.md", frozenset()),
    ("RELATED_WORK.md", frozenset()),
    ("scripts/README.md", frozenset()),
    ("cross/README.md", frozenset()),
    ("AGENTS.md", frozenset()),
    ("CLAUDE.md", frozenset()),
    ("LICENSE", frozenset({PACKAGES})),
    (".gitignore", frozenset()),
    # A workflow nobody has routed can change any conditional compatibility job or scheduled
    # behavior, so the catch-all exercises the complete portable graph and makes every plan
    # output true. A new workflow is therefore global until it's routed on purpose, exactly
    # like a new submodule. The workflows below are routed by what they actually run (#3054
    # validate-selection-precision): a Windows farmd lane was buying vibe-talk's whole suite.
    (".github/", frozenset(GROUPS)),
    # The authoritative repository gate and the nightly that runs everything keep the complete
    # graph on purpose. The first consumes this selector's plan outputs to decide its own
    # compatibility jobs, so a narrowed plan would skip the lanes the edit may have broken.
    (".github/workflows/cross-dagrun.yml", frozenset(GROUPS)),
    (".github/workflows/nightly-all.yml", frozenset(GROUPS)),
    # Each farmd workflow builds and tests only farmd, on a target the portable graph can't
    # reach (musl, Windows). RUST keeps the shared static gate, workspace clippy included,
    # and WORKFLOW_COMPONENTS adds farmd's own tests; the workflow itself proves the target.
    (".github/workflows/farmd-static.yml", frozenset({RUST})),
    (".github/workflows/farmd-windows.yml", frozenset({RUST})),
    # The focused vibe-talk workflow retains that tool's MSRV and container checks, so it
    # owes the vibe-talk suite and nothing from the rs/ or py/ workspaces.
    (".github/workflows/vibe-talk.yml", frozenset({VIBE_TALK})),
    # The weekly drift report runs scripts/check_client_names.py --drift-report, and the
    # always-on hygiene group runs that checker on every change.
    (".github/workflows/name-drift.yml", frozenset()),
    # The Pages workflow has no compatibility lane and no validation of its own.
    # It checks and stages site/ (minus demos/ and README.md) with scripts/check_site.py and
    # uploads the staged copy, and the hygiene group already runs that checker on every change.
    # The component manifest still selects the infrastructure tests for every workflow above.
    (".github/workflows/pages.yml", frozenset()),
)

#: The component a routed workflow exercises, beside the repository-infrastructure tests the
#: manifest's `.github/` prefix already selects. Only the farmd lanes need an entry: their
#: crate's tests carry a component label, not the shared Rust one.
WORKFLOW_COMPONENTS: dict[str, str] = {
    ".github/workflows/farmd-static.yml": "farmd",
    ".github/workflows/farmd-windows.yml": "farmd",
}


#: A routed graph fragment and the namespace its steps load under (#3247).
#: Groups alone can't express this, because the cross differentials and two
#: CLI smokes carry only component labels, while the groups covering the
#: Python fragment's labels would plan 372 steps for 53 of its own. Editing
#: a fragment therefore runs every step in it, closed over dependencies,
#: beside its primary group, closed over dependents too: the repository
#: fragment has 59 of them across five namespaces, and its own steps
#: alone wouldn't prove a change to a step they consume.
FRAGMENTS: dict[str, str] = {
    "validation/rust.dag.yaml": "rust",
    "validation/cross.dag.yaml": "cross",
    "validation/examples.dag.yaml": "examples",
    "validation/packages.dag.yaml": "packages",
    "validation/rust-packages.dag.yaml": "rust-packages",
    "validation/python-components.dag.yaml": "python",
    "validation/python-lifecycle.dag.yaml": "python-lifecycle",
    "validation/timeline.dag.yaml": "timeline",
    "validation/repository.dag.yaml": "repository",
}


#: Exact paths and the only steps that can observe them (#1253
#: validate-selection-narrow). Groups were the wrong unit here: a
#: rustfmt policy change planned 285 steps, 247 of them vibe-talk browser
#: checks, because the vibe-talk fmt step shares their label, and the
#: no-Any checker planned 306 for the same reason three times over. Each
#: tag below is a step that actually observes the path, which the
#: graph contract pins from commands or the reading test itself. A
#: tag the graph no longer has fails closed to the whole graph, because a
#: renamed step mustn't quietly narrow a selection nobody re-reasoned.
PATH_STEPS: dict[str, tuple[str, ...]] = {
    "rustfmt.toml": ("repository.format.rust", "vibe-talk.check.fmt"),
    "scripts/check_no_any.py": (
        "repository.check.python-types", "cross.check.mypy",
        "vibe-talk.check.scripts"),
    # One unowned skill a Rust test reads at runtime (#2762).
    "skills/agentctl-chat/SKILL.md": ("rust.agentctl.test",),
    # The pin-set test parses the real script with strict regexes.
    "scripts/provision-node22": ("python.repository-infrastructure.test",),
    "vibe-talk/Makefile": (
        "vibe-talk.check.contract", "vibe-talk.check.scripts",
        "python.repository-infrastructure.validation-graph"),
    # The other two mypy invocations that read the shared config.
    "py/pyproject.toml": ("cross.check.mypy", "vibe-talk.check.scripts"),
    "scripts/run_pytest_shard.py": ("cross.dagrun.cpu-footprint",),
    "vibe-talk/README.md": ("vibe-talk.test.unit",
        *(f"vibe-talk.test.page-{i}" for i in range(6))),
    "vibe-talk/vibe-talk.example.toml": ("vibe-talk.test.unit",),
    "vibe-talk/Containerfile": ("vibe-talk.test.unit",),
    "vibe-talk/QUICKSTART.md": ("vibe-talk.test.unit",),
    "vibe-talk/vibe-talk.env.example": ("vibe-talk.test.unit",),
    "vibe-talk/CHANGELOG.md": ("vibe-talk.test.unit",),
}

#: Paths whose named step's dependents also observe the change.
PATH_DEPENDENTS: dict[str, tuple[str, ...]] = {
    "setup": ("repository.build.rust-launchers",),
    # Generated guides feed the launcher build, so Rust and cross steps
    # downstream observe the embed script too.
    "scripts/embed_userguides.py": ("repository.docs.embedded-userguides",),
    # Both Node scripts were timeline-only, though vibe-talk's builds and
    # farmd's dashboard run them too. The setup steps' dependents cover
    # every with-node22 command in the graph.
    "scripts/provision-node22": (
        "timeline.setup.node22", "vibe-talk.setup.node22",
        "rust.farmd.dashboard-js"),
    "scripts/with-node22": (
        "timeline.setup.node22", "vibe-talk.setup.node22",
        "rust.farmd.dashboard-js"),
}


def _close_over_deps(
    steps: dict[str, dict[str, object]], chosen: set[str]
) -> set[str]:
    pending = list(chosen)
    while pending:
        step = steps[pending.pop()]
        deps = step.get("deps")
        # Dagrun's --selected also pulls artifact producers, so a plan
        # following deps alone could name less work than the run does.
        artifacts = step.get("artifact_deps")
        producers = [d.get("step") for d in artifacts if isinstance(d, dict)] \
            if isinstance(artifacts, list) else []
        for dependency in [*(deps if isinstance(deps, list) else []), *producers]:
            if isinstance(dependency, str) and dependency in steps \
                    and dependency not in chosen:
                chosen.add(dependency)
                pending.append(dependency)
    return chosen


def _script_references(text: str) -> set[str]:
    """Sibling modules a script imports at any depth or names as text,
    Other shapes need a table entry."""
    names: set[str] = set()
    try:
        tree = ast.parse(text)
    except (SyntaxError, ValueError):
        tree = None
    if tree is not None:
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                names |= {a.name.split(".")[0] for a in node.names}
            elif isinstance(node, ast.ImportFrom) and node.module:
                names.add(node.module.split(".")[0])
            elif isinstance(node, ast.Constant) and isinstance(node.value, str):
                # Path-shaped only: prose naming a file isn't an edge.
                if re.fullmatch(r"[\w./-]*([A-Za-z_]\w*)\.py", node.value):
                    names.add(node.value.rsplit("/", 1)[-1][:-3])
                elif re.fullmatch(r"[A-Za-z_]\w*", node.value):
                    names.add(node.value)
    else:  # shell wrappers
        names |= set(re.findall(r"([A-Za-z_]\w*)\.py\b", text))
    return names


def path_steps(
    steps: dict[str, dict[str, object]], paths: list[str], chosen: set[str],
    *, root: Path = REPO_ROOT,
) -> set[str]:
    """Add exact steps, plus every step whose command names a changed
    path or a script that reaches it. Tables kept missing wrappers like
    case_timings; the graph and target tree's scripts say who uses what."""
    scripts = list(paths)
    directory = root / "scripts"
    texts = {f"scripts/{f.name}": f.read_text(errors="ignore")
             for f in directory.iterdir()
             if f.is_file()} if directory.is_dir() else {}
    references: dict[str, set[str]] = {}
    pending = list(scripts)
    while pending:
        path = pending.pop()
        # Validate's self-test runs, but its text names half the tree.
        if path.startswith("scripts/") and path.endswith(".py") \
                and path not in {"scripts/validate.py", "scripts/gate.py"}:
            if not references:
                references = {n: _script_references(x) for n, x in texts.items()}
            module = path[8:-3]
            for name in texts:
                if name not in scripts and module in references[name]:
                    scripts.append(name)
                    pending.append(name)
    tags = {tag for path in scripts for tag in PATH_STEPS.get(path, ())}
    downstream = {tag for path in scripts for tag in PATH_DEPENDENTS.get(path, ())}
    tags |= {tag for tag, step in steps.items()
             if any("/" in p and re.search(rf"(?:(?<![\w./-])|\.\./|\./){re.escape(p)}(?![\w./-])",
                              str(step.get("cmd", ""))) for p in scripts)}
    if not tags and not downstream:
        return chosen
    if not (tags | downstream) <= set(steps):
        return set(steps)
    return _close_over_deps(
        steps, set(chosen) | tags | _dependents(steps, downstream))


def _groups_of_steps(
    steps: dict[str, dict[str, object]], tags: set[str]
) -> set[str]:
    """The groups whose labels the chosen steps carry."""
    by_label = {label: group for group, label in GROUP_LABELS.items()}
    return {by_label[label] for tag in tags if tag in steps
            for label in (steps[tag].get("labels") or [])  # type: ignore[attr-defined]
            if isinstance(label, str) and label in by_label}


def _cargo_test_packages(
    tag: str, text: str, cmdtype: object = None
) -> tuple[list[str], bool]:
    """(the crates a step tests, whether it tests crates it doesn't name).

    The second half matters as much as the first (#3243). An empty list
    used to mean both "this step tests no crate" and "nobody could tell
    what it tests", and CI read either as the whole workspace until a
    rustfmt plan made that absurd.

    This tokenizes rather than matching spellings, because each regex
    round found another one. Every cargo invocation answers for itself:
    a named package beside `--workspace`, a variable or glob package, an
    unknown subcommand, or a `cmdtype: cargo-test` step whose work hides
    in a script all read as unnamed, which is the fail-closed answer.
    Only a plain package name on every invocation narrows anything.
    Vibe-talk is a separate workspace the MSRV lane never covered, so
    its packages don't leak into the rs/ lane at all.
    """
    if tag.startswith("vibe-talk."):
        return [], False
    # A bare newline becomes ';', since shlex would otherwise discard it
    # and the next shell command would read as cargo arguments.
    spaced = re.sub(r"(&&|\|\||[;|&()])", r" \1 ",
                    text.replace("\\\n", " ").replace("\n", " ; "))
    try:
        tokens = shlex.split(spaced)
    except ValueError:
        tokens = spaced.split()
    separators = {"&&", "||", ";", "|", "&", "(", ")"}
    packages: set[str] = set()
    unnamed = False
    invocations = 0
    i = 0
    in_vibe_talk = False
    while i < len(tokens):
        # Only a cd in command position counts. One inside a comment or
        # after `--` mustn't suppress rs/ tests, while a missed
        # `if cd vibe-talk` leaks a package rs/ doesn't contain and
        # fails loudly instead.
        if (tokens[i] == "cd" and i + 1 < len(tokens)
                and (i == 0 or tokens[i - 1] in separators)):
            in_vibe_talk = tokens[i + 1].strip("./") == "vibe-talk"
            i += 2
            continue
        if tokens[i] == ")":
            in_vibe_talk = False
        if tokens[i].rsplit("/", 1)[-1] not in ("cargo", "cargo-nextest"):
            i += 1
            continue
        j = i + 1
        if tokens[i].rsplit("/", 1)[-1] == "cargo-nextest":
            subcommand = "nextest"
        else:
            while j < len(tokens) and tokens[j] not in separators:
                word = tokens[j]
                if word.startswith("+") or word in (
                        "-q", "-v", "-vv", "--quiet", "--verbose", "--frozen",
                        "--locked", "--offline") or word.startswith(
                        ("--color=", "--config=", "-Z")):
                    j += 1
                elif word in ("--color", "--config", "-Z"):
                    j += 2
                else:
                    break
            subcommand = tokens[j] if j < len(tokens) else ""
            j += 1
        if subcommand in ("fmt", "clippy", "build", "b", "check", "c", "clean",
                          "run", "r", "doc", "metadata", "tree", "fetch",
                          "update", "init", "new", "add", "remove",
                          "--version", "-V", "--help", "-h", "deny", "audit"):
            i = j
            continue
        if subcommand not in ("test", "t", "nextest", "bench"):
            unnamed = unnamed or not in_vibe_talk
            i = j
            continue
        if subcommand == "nextest" and j < len(tokens) and tokens[j] == "run":
            j += 1
        invocations += 1
        named: set[str] = set()
        bad = False
        while j < len(tokens) and tokens[j] not in separators:
            word = tokens[j]
            j += 1
            if word == "--":
                break
            if word in ("--workspace", "--all", "--exclude") or word.startswith(
                    ("--workspace=", "--exclude=")):
                bad = True
                continue
            value: str | None = None
            if word in ("-p", "--package"):
                value = tokens[j] if j < len(tokens) else ""
                j += 1
            elif word.startswith(("-p=", "--package=")):
                value = word.split("=", 1)[1]
            elif re.fullmatch(r"-p.+", word):
                value = word[2:]
            elif word.startswith("--package") or re.fullmatch(
                    r"-[A-Za-z]*p[A-Za-z0-9=_-]*", word):
                # A short cluster like -qp really does name a package, and
                # this reader won't pretend it parsed one.
                bad = True
            if value is not None:
                if re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", value):
                    named.add(value)
                else:
                    bad = True
        if in_vibe_talk:
            invocations -= 1
        else:
            packages |= named
            unnamed = unnamed or bad or not named
        i = j
    if cmdtype in ("cargo-test", "cargo-nextest"):
        # The graph says this step tests Rust. Work the tokenizer can't
        # see — a script beside a named run included — stays unnamed.
        # Extensionless helpers under scripts/ count too, apart from
        # the two the current graph genuinely wraps its runs in; one
        # elsewhere, a make run or a bash -c still isn't visible here.
        # A wrapper step
        # without cmdtype still reports no work; the graph contract
        # requires cmdtype wherever cargo tests visibly, and a wholly
        # hidden wrapper needs that structural rule, not this reader.
        scripts = [x for x in tokens
                   if (x.endswith((".sh", ".py")) or "scripts/" in x)
                   and not any(known in x for known in
                               ("case_timings.py", "with-private-tmp"))]
        unnamed = unnamed or not invocations or bool(scripts)
    return sorted(packages), unnamed

def _dependents(steps: dict[str, dict[str, object]], own: set[str]) -> set[str]:
    """Own steps plus everything downstream, artifact edges included."""
    def edges(step: dict[str, object]) -> set[str]:
        deps, artifacts = step.get("deps"), step.get("artifact_deps")
        return ({d for d in deps if isinstance(d, str)} if isinstance(deps, list) else set()) \
            | ({str(d["step"]) for d in artifacts
                if isinstance(d, dict) and isinstance(d.get("step"), str)}
               if isinstance(artifacts, list) else set())

    reached = set(own)
    while True:
        added = {tag for tag, step in steps.items()
                 if tag not in reached and edges(step) & reached}
        if not added:
            return reached
        reached |= added


def fragment_steps(
    steps: dict[str, dict[str, object]], paths: list[str], chosen: set[str]
) -> set[str]:
    """Add every step of each routed fragment the change touched."""

    namespaces = {FRAGMENTS[path] for path in paths if path in FRAGMENTS}
    if not namespaces:
        return chosen
    own = {tag for tag in steps
           if any(tag.startswith(f"{namespace}.") for namespace in namespaces)}
    # Caps a fragment declares whose holders can live elsewhere. A blanket
    # rule would pull vibe-talk's browser steps into a timeline edit, and
    # that cap can't change without editing its matching declaration too.
    for namespace, resource in (("repository", "cargo-target"),
                                ("python-lifecycle", "host-lifecycle")):
        if namespace in namespaces:
            own |= {tag for tag, step in steps.items()
                    if _step_resources(step).get(resource)}
    return _close_over_deps(steps, set(chosen) | _dependents(steps, own))

def _rule_matches(path: str, prefix: str) -> bool:
    """Match a directory prefix or an exact file rule without prefix bleed.

    Directory rules end in ``/`` deliberately. Every other rule names one exact path: treating
    ``AGENTS.md`` as a string prefix also exempted paths such as ``AGENTS.md.generated`` from the
    fail-safe all-checks behavior.
    """
    return path.startswith(prefix) if prefix.endswith("/") else path == prefix


def _longest_prefix_groups(path: str) -> frozenset[str] | None:
    """The groups named by the longest matching prefix rule for `path`."""

    best: frozenset[str] | None = None
    best_len = -1
    for prefix, groups in PREFIX_RULES:
        if _rule_matches(path, prefix) and len(prefix) > best_len:
            best, best_len = groups, len(prefix)
    return best


#: The two files a path can't judge on its own (#3054 validate-selection-precision).
#: `rs/Cargo.lock` moves on every crate's version bump, and
#: `validation/components.json` moves whenever a lane registers a test file, so
#: routing either by path alone made the most ordinary change in the repository
#: look like a workspace-wide one. Their diffs say exactly which crates or
#: entries moved, and the helpers below read only that.
CARGO_LOCK = "rs/Cargo.lock"
COMPONENT_MANIFEST = "validation/components.json"
DIFF_ROUTED_PATHS: frozenset[str] = frozenset({CARGO_LOCK, COMPONENT_MANIFEST})


class FileDiff(NamedTuple):
    """One file before and after the change; `None` is a side that doesn't stand."""

    before: str | None
    after: str | None


class _Precise(NamedTuple):
    """What a proved diff selects, and the words the plan gives as its reason."""

    groups: frozenset[str]
    components: frozenset[str]
    note: str


def _object(value: object) -> dict[str, object] | None:
    """`value` as a string-keyed object, or `None` when it isn't one."""

    if not isinstance(value, dict):
        return None
    result: dict[str, object] = {}
    for key, item in value.items():
        if not isinstance(key, str):
            return None
        result[key] = item
    return result


def _strings(value: object) -> list[str] | None:
    """`value` as a list of strings, or `None` when it isn't one."""

    if not isinstance(value, list):
        return None
    result: list[str] = []
    for item in value:
        if not isinstance(item, str):
            return None
        result.append(item)
    return result


def _closure(seeds: set[str], edges: Mapping[str, set[str]]) -> set[str]:
    """`seeds` plus everything reachable through `edges`."""

    reached = set(seeds)
    pending = list(seeds)
    while pending:
        for name in edges.get(pending.pop(), set()):
            if name not in reached:
                reached.add(name)
                pending.append(name)
    return reached


def _reverse_edges(manifest: Manifest) -> dict[str, set[str]]:
    return {
        name: set(component.reverse_dependencies)
        for name, component in manifest.components.items()
    }


class _Lock(NamedTuple):
    """One parsed lockfile: its records by package name, and its path packages."""

    version: int
    records: dict[str, list[dict[str, object]]]
    workspace: frozenset[str]


#: The header Cargo writes, and `scripts/check_rust_packages.py` requires.
_LOCK_HEADER = (
    "# This file is automatically @generated by Cargo.\n"
    "# It is not intended for manual editing.\n"
)


@functools.lru_cache(maxsize=4)
def _parse_lock(text: str) -> _Lock | None:
    """A lockfile this selector understands completely, or `None`.

    Memoised on the text itself (#3241), because the self-test inventory
    asks about every repository path in turn and each of the roughly 1,200
    crate paths expands over the same current lock. Memoising it took the
    self-test from 9.9s to 1.5s when I measured both trees, inside a
    hygiene step that runs on every change. A path or mtime key would be wrong for the before side
    of a diff, and four entries cover both sides of a diff beside the
    current lock. The result is shared, so callers must not mutate its
    records; none does, since the sorting below happens before the value
    escapes.

    `None` is the fail-closed answer, so it covers everything unproved rather
    than everything invalid: an absent TOML parser on an old Python, a key
    Cargo added in a newer format, a duplicated package identity, a checksum
    on a path package, or a dependency naming a package the lock doesn't hold.
    The workspace is the set of packages with no source, which is how the lock
    itself distinguishes path packages from registry and git ones. A path
    dependency from outside the workspace would land in that set too, and then
    `_lock_selection` refuses it because no component owns `rs/<name>/`.

    The text has to stand in Cargo's generated shape too, not merely parse as
    TOML with the right keys. Another checker reads the text:
    `check_rust_packages.py` requires the generated header and a
    `\\n[[package]]\\n` marker and reads each field off its own line, and its
    package nodes aren't in the RUST group (farmd has no package node at
    all). A stripped header, CRLF endings, or a reformatted field beside a
    version line would otherwise land a lock that checker refuses. So this
    renders the parsed records back the way Cargo writes them — same package
    and dependency order, since ordering isn't what any reader depends on —
    and refuses anything that doesn't round-trip. That one comparison covers
    the header, the line endings, the quoting and spacing, and a lock version
    like `4.0`, which Python would call equal to `4` and Cargo rejects.
    """

    try:
        if sys.version_info >= (3, 11):
            import tomllib
        else:  # Python 3.10: the tomli package provides the same API
            import tomli as tomllib
    except ImportError:
        return None
    try:
        parsed: object = tomllib.loads(text)
    except (ValueError, TypeError):
        return None
    raw = _object(parsed)
    if raw is None or set(raw) != {"version", "package"}:
        return None
    lock_version = raw["version"]
    if not isinstance(lock_version, int) or isinstance(lock_version, bool):
        return None
    packages = raw["package"]
    if not isinstance(packages, list) or not packages:
        return None
    ordered: list[dict[str, object]] = []
    records: dict[str, list[dict[str, object]]] = {}
    identities: set[tuple[str, str, str]] = set()
    workspace: set[str] = set()
    for value in packages:
        record = _object(value)
        if record is None or not {"name", "version"} <= set(record):
            return None
        if not set(record) <= {"name", "version", "source", "checksum", "dependencies"}:
            return None
        name, version = record["name"], record["version"]
        if not isinstance(name, str) or not name or not isinstance(version, str) or not version:
            return None
        for key in ("source", "checksum"):
            if key in record and (not isinstance(record[key], str) or not record[key]):
                return None
        if "dependencies" in record:
            dependencies = _strings(record["dependencies"])
            if not dependencies or not all(dependencies):
                return None
        source = record.get("source")
        identity = (name, version, source if isinstance(source, str) else "")
        if identity in identities:
            return None
        identities.add(identity)
        if "source" not in record:
            if "checksum" in record:
                return None
            workspace.add(name)
        ordered.append(record)
        records.setdefault(name, []).append(record)
    blocks: list[str] = []
    for record in ordered:
        lines = ["[[package]]"]
        for key in ("name", "version", "source", "checksum"):
            if key in record:
                lines.append(f'{key} = "{record[key]}"')
        if "dependencies" in record:
            lines.append("dependencies = [")
            lines += [
                f' "{dependency}",'
                for dependency in _strings(record["dependencies"]) or []
            ]
            lines.append("]")
        blocks.append("\n".join(lines))
    if text != f"{_LOCK_HEADER}version = {lock_version}\n\n" + "\n\n".join(blocks) + "\n":
        return None
    for named in records.values():
        named.sort(key=lambda record: (str(record["version"]), str(record.get("source", ""))))
    if not workspace:
        return None
    for named in records.values():
        for record in named:
            for dependency in _strings(record.get("dependencies", [])) or []:
                # "name", "name version", or "name version (source)".
                if dependency.split(" ", 1)[0] not in records:
                    return None
    return _Lock(lock_version, records, frozenset(workspace))


def _lock_dependents(lock: _Lock) -> dict[str, set[str]]:
    """Package name to the package names that depend on it, in one lock.

    Names rather than identities, on purpose. Where a lock holds two versions
    of one package, closing over the name may select a crate that only uses
    the version nobody touched. That's the safe direction, and it's cheaper
    than proving which identity each dependency string resolved to.
    """

    dependents: dict[str, set[str]] = {}
    for name, named in lock.records.items():
        for record in named:
            for dependency in _strings(record.get("dependencies", [])) or []:
                dependents.setdefault(dependency.split(" ", 1)[0], set()).add(name)
    return dependents


def _components_for_crates(crates: set[str], manifest: Manifest) -> set[str] | None:
    """The components owning `crates`, or `None` when nobody owns one.

    The manifest owns `rs/<crate>/` for every workspace crate today, and
    asking it keeps one ownership map rather than a second table here. It
    also brings the reverse dependencies along. A crate whose directory
    isn't its name, or that nobody owns, proves nothing; the contract test
    over every workspace member is what catches that drift by name.
    """

    components: set[str] = set()
    for crate in sorted(crates):
        owners, _because = components_for_paths([f"rs/{crate}/Cargo.toml"], manifest)
        if not owners:
            return None
        components |= set(owners)
    return components


def _lock_selection(diff: FileDiff, manifest: Manifest) -> _Precise | None:
    """What a proved `rs/Cargo.lock` diff selects, or `None` for the broad rule.

    Both cases close over the changed package names through both locks'
    dependency graphs and keep the workspace crates that closure reaches,
    since a crate that dropped a dependency is as affected as one that
    gained it. The version-only case can't trust the manifest instead,
    tempting as that looks. A version line doesn't travel alone: the source
    change that earned the bump travels with it, so a gap in the manifest's
    hand-declared reverse dependencies would become a gap in the gate. The
    gap is real today — wrkviz depends on agent-harness, and
    `rs/agent-harness/` resolves to agentctl and agent-teams only — while the
    lock graph is already parsed and sitting here. The manifest still says
    who owns each crate the closure reaches, and its reverse dependencies
    ride along on top; it just doesn't get to say who uses a crate.

    RUST stays in both cases, though it proves less than it first seemed.
    That group carries workspace clippy over every target and the launcher
    build, so a lock that no longer compiles still goes red here. Clippy
    isn't `--locked`, though, and the builds that are come from the launcher
    in `rs/bin/cargo-runner`, whose tool list excludes farmd. Cargo should
    still check the whole workspace lock for a single-package build, but
    that's Cargo's habit rather than a check this selector can point at. What
    goes away either way is every other crate's tests, the cross group, and
    every other Rust package. A component's own cross and package nodes
    carry its label, so they still run.

    `None` covers an added or deleted lock, a lock this selector can't parse
    whole or that isn't in Cargo's generated shape, a changed lock format,
    packages that didn't move while the text did, a workspace member added,
    removed, or shadowed by a registry package of the same name, a changed
    package no workspace crate can reach, and a crate no component owns. Only
    two identical texts select nothing: a true revert is fine, but a
    reformat isn't the same thing, and the empty selection doesn't even carry
    RUST, so no build would read the file. `rs/Cargo.toml`
    isn't judged here at all: edition, lints, features and profiles really
    can change every crate, so its broad rule stands even beside a proved
    lock.
    """

    if diff.before is None or diff.after is None:
        return None
    before, after = _parse_lock(diff.before), _parse_lock(diff.after)
    if before is None or after is None or before.version != after.version:
        return None
    if before.workspace != after.workspace:
        return None
    if any(
        len(lock.records[name]) != 1 for lock in (before, after) for name in lock.workspace
    ):
        return None
    changed = {
        name
        for name in set(before.records) | set(after.records)
        if before.records.get(name) != after.records.get(name)
    }
    if not changed:
        if diff.before != diff.after:
            return None  # same packages, different text: a reformat, not a revert
        return _Precise(frozenset(), frozenset(), "the lock's packages didn't change")

    def without_version(record: dict[str, object]) -> dict[str, object]:
        return {key: value for key, value in record.items() if key != "version"}

    version_only = changed <= before.workspace and all(
        without_version(before.records[name][0]) == without_version(after.records[name][0])
        for name in changed
    )
    # The kind only names the plan's reason. The closure is the same either
    # way, which is the point: a version line earns its users from the lock
    # graph, not from the manifest's reverse dependencies.
    kind = "version only" if version_only else "dependency change"
    crates: set[str] = set()
    for name in changed:
        reached: set[str] = set()
        for lock in (before, after):
            reached |= _closure({name}, _lock_dependents(lock))
        if not reached & set(before.workspace):
            return None  # a package no crate reaches isn't a lock Cargo wrote
        crates |= reached & set(before.workspace)
    components = _components_for_crates(crates, manifest)
    if components is None:
        return None
    shown = ", ".join(sorted(changed)[:4])
    if len(changed) > 4:
        shown += f", and {len(changed) - 4} more"
    return _Precise(
        frozenset({RUST}),
        frozenset(components),
        f"lock diff ({kind}: {shown})",
    )


def _manifest_entries(
    text: str,
) -> tuple[dict[str, dict[str, list[str]]], dict[str, str]] | None:
    """One manifest's component entries and separate files, or `None`.

    This judges shape, not the inventory: `load_manifest` already refused a
    current manifest whose prefixes don't exist, whose test files don't cover
    the tree, or whose names aren't the expected ones, before selection
    started. The base side gets the same shape check because comparing an
    entry this selector couldn't read would prove nothing.
    """

    try:
        parsed: object = json.loads(text)
    except ValueError:
        return None
    raw = _object(parsed)
    if raw is None or set(raw) != {"schema_version", "components", "separate_test_files"}:
        return None
    if raw["schema_version"] != 1 or isinstance(raw["schema_version"], bool):
        return None
    raw_components, raw_separate = _object(raw["components"]), _object(raw["separate_test_files"])
    if raw_components is None or raw_separate is None or not raw_components:
        return None
    entries: dict[str, dict[str, list[str]]] = {}
    for name, value in raw_components.items():
        entry = _object(value)
        if entry is None or set(entry) != {
            "source_prefixes",
            "reverse_dependencies",
            "test_files",
        }:
            return None
        fields: dict[str, list[str]] = {}
        for key, item in entry.items():
            strings = _strings(item)
            if strings is None or len(strings) != len(set(strings)):
                return None
            fields[key] = strings
        entries[name] = fields
    separate: dict[str, str] = {}
    for path, suite in raw_separate.items():
        if not isinstance(suite, str) or not suite:
            return None
        separate[path] = suite
    for name, fields in entries.items():
        if not set(fields["reverse_dependencies"]) <= set(entries):
            return None
        if name in fields["reverse_dependencies"]:
            return None
    return entries, separate


def _manifest_selection(diff: FileDiff) -> _Precise | None:
    """What a proved `validation/components.json` diff selects, or `None`.

    The changed entries and everything that depends on them, closing through
    both sides' reverse dependencies: a dependent the edit just removed is
    exactly the one a new-manifest closure would forget, and a test file or a
    prefix moved between two components changes both entries, so both run.
    No group rides along, because schema and inventory are already the
    always-on hygiene group's — the component-manifest self-test, this
    selector's own inventory of every repository path, and the tool-version
    check that reads the manifest.

    Repository-infrastructure stays, though, and that's the part hygiene
    doesn't cover. The graph-contract suite is that component's, and it's the
    suite that judges manifests: rerouting `py/tick_hub/` from tick-hub to
    farmd changes both entries, keeps every path classified, and passes the
    hygiene self-test, while the contract test that pins `py/tick_hub/cli.py`
    goes red in a plan that wouldn't have included it. The component has no
    reverse dependencies, so keeping it can't cascade. An edit that changed
    no entry is the one case that drops it, since the loader already judged
    the current text and there's no new routing for the contract to judge.

    `None` keeps the whole contract for an added or deleted manifest, a side
    that isn't the schema this selector knows, a component added or removed,
    and any move in `separate_test_files`. That last one is deliberate
    bluntness: a separate file belongs to a named suite rather than a
    component, so there's no component whose tests could prove the move.
    """

    if diff.before is None or diff.after is None:
        return None
    before, after = _manifest_entries(diff.before), _manifest_entries(diff.after)
    if before is None or after is None:
        return None
    (old_entries, old_separate), (new_entries, new_separate) = before, after
    if set(old_entries) != set(new_entries) or old_separate != new_separate:
        return None
    if "repository-infrastructure" not in old_entries:
        return None  # no contract suite to keep isn't a manifest this selector knows
    changed = {name for name in old_entries if old_entries[name] != new_entries[name]}
    if not changed:
        return _Precise(frozenset(), frozenset(), "the manifest's entries didn't change")
    edges: dict[str, set[str]] = {}
    for entries in (old_entries, new_entries):
        for name, fields in entries.items():
            edges.setdefault(name, set()).update(fields["reverse_dependencies"])
    return _Precise(
        frozenset(),
        frozenset(_closure(changed | {"repository-infrastructure"}, edges)),
        f"manifest diff ({', '.join(sorted(changed))})",
    )


def _working_tree_lock_text() -> str | None:
    """The current lock's text, or `None` when it doesn't stand readable."""

    with contextlib.suppress(OSError, UnicodeDecodeError):
        return (REPO_ROOT / CARGO_LOCK).read_text(encoding="utf-8")
    return None


def _crate_source_expansion(
    paths: list[str],
    manifest: Manifest,
    diffs: Mapping[str, FileDiff] | None,
    lock_text: str | None,
) -> tuple[dict[str, set[str]], dict[str, str]]:
    """Lock-graph components for each `rs/<crate>/` path, and the unproved.

    Closing a lock diff over its graph wasn't enough on its own, because
    the crate whose users the manifest forgets never moves its own line.
    `agent-harness` has sat at 0.1.0 since it was created and the version
    checker doesn't know it as a tool, so a behaviour change under
    `rs/agent-harness/` earns an *agentctl* bump — `a96fac3ef6` is that
    shape in history, with agentctl's line the only one that moved — and
    wrkviz, a real user of the harness, stayed out of the local gate. A
    source-only change was exposed the same way before #3054, when the
    broad lock rule only masked the gap whenever a bump rode along. So a
    crate's own paths close over the current lock's dependents too, and
    the manifest keeps saying only who owns each crate that closure
    reaches. Today `agent-harness` is the one crate whose answer changes;
    the contract test walks every workspace member, so the next library
    crate can't drift the same way in silence.

    `lock_text` is the current lock when the caller holds it. Without one,
    the lock diff's after side stands in when there is a diff — in
    production that's the working tree `changed_file_diffs` read, and a
    deleted lock stays deleted rather than falling back to a stale file —
    and otherwise this reads the working tree itself, since that's the
    tree validation is about to run. It parses the lock only when a crate
    path needs it.

    Anything unproved fails closed rather than keeping the manifest's
    answer, because that answer is precisely the one shown to be wrong.
    The second result names the reason for each such path, and
    `selection_for` runs everything for it, exactly as it does for an
    unclassified path: a missing or unreadable lock, a lock this selector
    can't parse whole or that isn't in Cargo's generated shape, a
    workspace name a registry package shadows, a directory under `rs/`
    that isn't a workspace crate in the current lock, and a dependent
    crate nobody owns. A missing or misshapen lock costs the whole
    contract, which sounds blunt until you notice the tree can't land
    that way either — workspace clippy and the package checker both read
    the file — while the broad lock groups wouldn't do: they carry no
    Python component tests, and wrkviz's shards are the hole this closes.
    `rs/bin/` is the one directory let through, since the launchers there
    aren't crate source and their own rules already judge them.
    """

    directories: dict[str, str] = {}
    for path in paths:
        parts = path.split("/")
        if len(parts) >= 3 and parts[0] == "rs" and parts[1] not in ("", "bin") and parts[2]:
            directories[path] = parts[1]
    if not directories:
        return {}, {}
    text: str | None
    if lock_text is not None:
        text = lock_text
    elif diffs is not None and CARGO_LOCK in diffs:
        text = diffs[CARGO_LOCK].after
    else:
        text = _working_tree_lock_text()
    if text is None:
        return {}, {path: "the current lock is missing or unreadable" for path in directories}
    lock = _parse_lock(text)
    if lock is None or any(len(lock.records[name]) != 1 for name in lock.workspace):
        reason = "the current lock isn't one this selector can prove whole"
        return {}, {path: reason for path in directories}
    dependents = _lock_dependents(lock)
    expansion: dict[str, set[str]] = {}
    unproved: dict[str, str] = {}
    by_crate: dict[str, set[str] | None] = {}
    for path, crate in directories.items():
        if crate not in lock.workspace:
            unproved[path] = f"rs/{crate}/ isn't a workspace crate in the current lock"
            continue
        if crate not in by_crate:
            reached = _closure({crate}, dependents) & set(lock.workspace)
            by_crate[crate] = _components_for_crates(reached, manifest)
        components = by_crate[crate]
        if components is None:
            unproved[path] = f"a crate that uses {crate} has no owning component"
        else:
            expansion[path] = set(components)
    return expansion, unproved


def _proved_diffs(
    paths: list[str],
    diffs: Mapping[str, FileDiff] | None,
    manifest: Manifest,
) -> dict[str, _Precise]:
    """The diff-routed paths in `paths` whose diffs proved a narrow selection.

    A path missing from the result keeps its prefix rule whole, which is what
    every doubtful case does. Callers that hold only paths pass no diffs and
    keep both broad rules, so nothing here can narrow a selection nobody
    gave it the evidence for.
    """

    proved: dict[str, _Precise] = {}
    if diffs is None:
        return proved
    for path in paths:
        diff = diffs.get(path)
        if diff is None or path not in DIFF_ROUTED_PATHS:
            continue
        precise = (
            _lock_selection(diff, manifest)
            if path == CARGO_LOCK
            else _manifest_selection(diff)
        )
        if precise is not None:
            proved[path] = precise
    return proved


def _cross_shared_trigger(
    paths: list[str],
    selected: frozenset[str],
    *,
    manifest: Manifest | None = None,
    diffs: Mapping[str, FileDiff] | None = None,
) -> bool:
    """Whether the cross group was triggered by an input shared by every tool.

    A trigger from another tool's files under `cross/` isn't shared, so
    that tool's component steps are all it buys. A trigger from outside `cross/` — workspace
    manifests and shared launchers — can change every paired
    implementation at once, as can the shared differential runner itself. A
    diff the selector proved narrow (#3054) isn't shared by definition: the
    components it can reach are named, and their own cross nodes carry their
    labels. The same file with an unproved diff still counts, since it kept
    its broad prefix rule.
    """

    if CROSS not in selected:
        return False
    proved = (
        _proved_diffs(paths, diffs, manifest if manifest is not None else load_manifest())
        if diffs is not None
        else {}
    )
    for path in paths:
        if path == "cross/differential.py":
            return True
        if path.startswith("cross/") or path in proved:
            continue
        groups = _longest_prefix_groups(path)
        if groups is not None and CROSS in groups:
            return True
    return False


def cross_filter_for_all(
    paths: list[str],
    *,
    manifest: Manifest | None = None,
    diffs: Mapping[str, FileDiff] | None = None,
    lock_text: str | None = None,
) -> tuple[frozenset[str] | None, str]:
    """Which components' gate-exclusive steps an `--all` run keeps (#1190).

    Returns (components, plan note) for `partition_gate_exclusive`, where
    components `None` means keep every gate-exclusive step. The filter is
    the existing path selection, fail-closed: a path `selection_for` would
    fail-safe on (no prefix rule and no owning component), a shared cross
    trigger, or any selection that came back running everything keeps all
    five, because each can change every paired implementation at once. That
    last one matters for a crate path whose dependents the current lock
    couldn't prove: its groups say everything while its components still
    name only the manifest's owners, so returning them would filter on
    exactly the answer the selector just refused to trust. A change that
    selects no paired tool's component — a page-only edit above all — keeps none of them: on
    2026-11-09 that was half of all gated heads, at ~22 minutes of
    whole-host serialization each (#1180 Part B).
    """

    active_manifest = manifest if manifest is not None else load_manifest()
    selected, _because, components, _component_because = selection_for(
        paths, manifest=active_manifest, diffs=diffs, lock_text=lock_text
    )
    unclassified = [
        path
        for path in paths
        if _longest_prefix_groups(path) is None
        and not components_for_paths([path], active_manifest)[0]
        and not separate_suites_for_paths([path], active_manifest)
    ]
    if unclassified:
        shown = ", ".join(sorted(unclassified)[:3])
        return None, f"unclassified path(s) ({shown}) — keeping all gate-exclusive steps"
    if _cross_shared_trigger(paths, selected, manifest=active_manifest, diffs=diffs):
        return None, "shared cross trigger — keeping all gate-exclusive steps"
    if selected == ALL_GROUPS:
        return None, "selection runs everything — keeping all gate-exclusive steps"
    return components, "path-filtered by changed paths"


def selection_for(
    paths: list[str],
    *,
    manifest: Manifest | None = None,
    diffs: Mapping[str, FileDiff] | None = None,
    lock_text: str | None = None,
) -> tuple[frozenset[str], dict[str, str], frozenset[str], dict[str, str]]:
    """Map changed paths onto validation groups and tool components.

    A component match selects that tool and its declared reverse dependencies,
    and a crate's own paths add whoever the current lock says uses it. A
    separate test file with no component lane (a frozen suite) is classified to its
    named suite and selects no running group. An unrecognised path still selects
    every group and names itself as the reason.

    `diffs` carries the before and after text of the diff-routed files
    (#3054), when the caller has them. A proved diff replaces that file's
    prefix rule and its manifest ownership together, since leaving either
    behind would put the broad selection straight back, and a caller with
    no diffs gets the old answer for those files. Crate source is the one
    place a path-only caller now gets more than it used to: an
    `rs/<crate>/` path also closes over the current lock's dependents
    (`_crate_source_expansion`, which says where `lock_text` comes from
    and what fails closed), because the manifest's reverse dependencies
    have already forgotten a real user once.
    """
    active_manifest = manifest if manifest is not None else load_manifest()
    proved = _proved_diffs(paths, diffs, active_manifest)
    crate_components, crate_unproved = _crate_source_expansion(
        paths, active_manifest, diffs, lock_text
    )
    components, component_because = components_for_paths(
        [path for path in paths if path not in proved], active_manifest
    )
    merged = set(components)
    for path in sorted(paths):
        precise = proved.get(path)
        if precise is not None:
            for component in sorted(precise.components):
                merged.add(component)
                component_because.setdefault(component, f"{path} ({precise.note})")
        elif path in WORKFLOW_COMPONENTS:
            # The lane's own crate, with its reverse dependencies, beside the
            # infrastructure tests the `.github/` prefix already selected.
            seed = {WORKFLOW_COMPONENTS[path]}
            for component in sorted(_closure(seed, _reverse_edges(active_manifest))):
                merged.add(component)
                component_because.setdefault(component, path)
        for component in sorted(crate_components.get(path, set())):
            merged.add(component)
            component_because.setdefault(component, f"{path} (current lock graph)")
    components = frozenset(merged)
    selected: set[str] = set(ALWAYS)
    because: dict[str, str] = {group: "always" for group in ALWAYS}
    for path in sorted(paths):
        precise = proved.get(path)
        if precise is not None:
            for group in sorted(precise.groups):
                because.setdefault(group, f"{path} ({precise.note})")
            selected |= set(precise.groups)
            continue
        unproved = crate_unproved.get(path)
        if unproved is not None:
            # The dependents of this crate are unknown, and unknown means
            # run the lot, as it does for an unclassified path below.
            for group in sorted(ALL_GROUPS):
                because.setdefault(group, f"{path} ({unproved} — running everything)")
            selected |= set(ALL_GROUPS)
            continue
        path_components, _ = components_for_paths([path], active_manifest)
        path_separate = separate_suites_for_paths([path], active_manifest)
        best = _longest_prefix_groups(path)
        # Root `make mypy` scans the whole checkout, not only `py/`. A Python helper stored in an
        # otherwise prose-only directory is executable validation input and must not inherit the
        # directory's exemption. That includes the website's demo recorders under site/demos/, and
        # it includes the Python that lives beside a Rust tool under rs/ (the farmd registration
        # portal reached main with 17 typing errors because rs/farmd/ selected Rust alone).
        # Vibe-talk's operator scripts are the one explicit exception: its own selected gate runs
        # the same strict mypy contract over that directory, and the cross gate does the same for
        # cross/ and examples/.
        root_mypy_observes = (
            Path(path).suffix in {".py", ".pyi"}
            and path.startswith(("ai_docs/", "reviews/", "skills/", "common/docs/", "site/", "rs/", "validation/"))
            and (best is None or WORKSPACE not in best)
        )
        if root_mypy_observes:
            selected.add(PYTHON)
            because.setdefault(PYTHON, path)
            # No `best = frozenset()` here. Every other directory above has a prefix rule of its
            # own, but bare rs/ doesn't, so clearing an absent rule would turn a Python file in an
            # unclassified Rust tree from "run everything" into "run typing only".
        if path_components:
            # Component ownership answers WHICH tool. These labels cover shared language-level
            # checks that are intentionally not duplicated in every tool fragment.
            if path.startswith("py/") or path.startswith("scripts/"):
                selected.add(PYTHON)
                because.setdefault(PYTHON, path)
            if path.startswith("rs/"):
                selected.add(RUST)
                because.setdefault(RUST, path)
            if path.startswith("common/docs/"):
                selected.add(DOCS)
                because.setdefault(DOCS, path)
        if best is None:
            if path_components:
                continue
            if path_separate:
                # Classified to a separate suite with no component lane of its
                # own (the frozen planner Python edition): no DAG node runs
                # it, so it owes only the always-on hygiene group.
                continue
            # Fail safe. A path nobody has classified is a path nobody has reasoned about.
            for group in sorted(ALL_GROUPS):
                because.setdefault(group, f"{path} (unclassified path — running everything)")
            selected |= set(ALL_GROUPS)
            continue
        for group in sorted(best):
            because.setdefault(group, path)
        selected |= set(best)
    return frozenset(selected), because, components, component_because


def groups_for(
    paths: list[str],
    *,
    manifest: Manifest | None = None,
    diffs: Mapping[str, FileDiff] | None = None,
    lock_text: str | None = None,
) -> tuple[frozenset[str], dict[str, str]]:
    """Compatibility surface for tests and callers interested only in broad groups."""

    selected, because, _components, _component_because = selection_for(
        paths, manifest=manifest, diffs=diffs, lock_text=lock_text
    )
    return selected, because


def _base_ref(base: str, repo_root: Path) -> str:
    """The merge base `changed_paths` compares against, or `base` itself."""

    merge_base = subprocess.run(
        ("git", "merge-base", base, "HEAD"), cwd=repo_root, capture_output=True, text=True, check=False
    )
    return merge_base.stdout.strip() if merge_base.returncode == 0 and merge_base.stdout.strip() else base


def changed_file_diffs(
    base: str, paths: list[str], *, repo_root: Path = REPO_ROOT
) -> dict[str, FileDiff]:
    """Before and after text for the diff-routed files in `paths` (#3054).

    Before is the blob at the same merge base `changed_paths` used. After is
    the working tree, because that's the tree validation is about to run:
    a lock committed on the branch and then edited again is judged on the
    text that stands, and one reverted in the working tree reads as no package
    change, which is what it is. A side git or the filesystem can't produce —
    an added or deleted file, an unknown base, text that isn't UTF-8 — is
    `None`, and every `None` keeps the broad path rule rather than narrowing
    on a guess. Only the two diff-routed files are read, so an ordinary change
    doesn't touch git here at all.
    """

    wanted = [path for path in paths if path in DIFF_ROUTED_PATHS]
    if not wanted:
        return {}
    ref = _base_ref(base, repo_root)
    diffs: dict[str, FileDiff] = {}
    for path in wanted:
        shown = subprocess.run(
            ("git", "show", f"{ref}:{path}"), cwd=repo_root, capture_output=True, check=False
        )
        before: str | None = None
        if shown.returncode == 0:
            with contextlib.suppress(UnicodeDecodeError):
                before = shown.stdout.decode("utf-8")
        after: str | None = None
        with contextlib.suppress(OSError, UnicodeDecodeError):
            after = (repo_root / path).read_text(encoding="utf-8")
        diffs[path] = FileDiff(before, after)
    return diffs


def changed_paths(base: str, *, repo_root: Path = REPO_ROOT) -> list[str]:
    """Paths differing from `base`, including uncommitted and untracked work."""
    out: set[str] = set()
    ref = _base_ref(base, repo_root)
    for argv in (
        # Disable rename collapsing deliberately. A move can cross component boundaries, so the
        # source and destination must both participate in selection: a rename from a package into
        # prose still owes the checks which could observe the removed package file, and vice versa.
        ("git", "diff", "--no-renames", "--name-only", f"{ref}...HEAD"),
        ("git", "diff", "--no-renames", "--name-only", "HEAD"),
        ("git", "ls-files", "--others", "--exclude-standard"),
    ):
        done = subprocess.run(argv, cwd=repo_root, capture_output=True, text=True, check=False)
        if done.returncode != 0:
            raise SystemExit(f"validate: `{' '.join(argv)}` failed:\n{done.stderr.strip()}")
        out.update(line for line in done.stdout.splitlines() if line)
    return sorted(out)

class ChangeRange(NamedTuple):
    """One exact change to judge, with no working tree in it (#3242)."""

    before: str | None  # None for a root commit, whose before is the empty tree
    target: str
    description: str


def _git_text(argv: tuple[str, ...], repo_root: Path, *, what: str) -> str:
    done = subprocess.run(argv, cwd=repo_root, capture_output=True, text=True, check=False)
    if done.returncode != 0:
        raise SystemExit(f"validate: cannot {what}:\n{done.stderr.strip()}")
    return done.stdout.strip()


def _resolve_commit(revision: str, repo_root: Path) -> str:
    return _git_text(
        ("git", "rev-parse", "--verify", "--quiet", f"{revision}^{{commit}}"),
        repo_root,
        what=f"resolve {revision!r} to a commit",
    )


def change_range(verb: str, value: str, *, repo_root: Path = REPO_ROOT) -> ChangeRange:
    """Resolve `commit REV`, `range A..B` or `range A...B` exactly (#3242).

    A merge is judged against its first parent, which is the question a
    person asking about that commit means, and a root commit diffs against
    the empty tree. `A...B` starts at the merge base, so it's the pull
    request's own change even when main moved after the branch point.
    """

    if verb == "commit":
        target = _resolve_commit(value, repo_root)
        parents = _git_text(
            ("git", "rev-list", "--parents", "-n", "1", target), repo_root,
            what=f"read the parents of {value!r}",
        ).split()[1:]
        if not parents:
            return ChangeRange(None, target, f"root commit {target[:12]}")
        merge = " (merge, judged against its first parent)" if len(parents) > 1 else ""
        return ChangeRange(parents[0], target, f"commit {target[:12]}{merge}")
    for spelling, from_merge_base in (("...", True), ("..", False)):
        if spelling in value:
            left, _, right = value.partition(spelling)
            break
    else:
        raise SystemExit(
            f"validate: {value!r} isn't a range; write A..B for the net diff "
            "or A...B for the change since the merge base"
        )
    if not left or not right or ".." in right:
        raise SystemExit(f"validate: {value!r} isn't a range with two ends")
    target = _resolve_commit(right, repo_root)
    before = _resolve_commit(left, repo_root)
    if from_merge_base:
        before = _git_text(
            ("git", "merge-base", before, target), repo_root,
            what=f"find the merge base of {value!r}",
        )
        return ChangeRange(before, target, f"range {value} (since {before[:12]})")
    return ChangeRange(before, target, f"range {value}")


def range_paths(change: ChangeRange, *, repo_root: Path = REPO_ROOT) -> list[str]:
    """The range's paths only. Uncommitted and untracked work isn't in it."""

    argv = (
        ("git", "diff-tree", "--no-commit-id", "--no-renames",
         "--name-only", "-r", "--root", change.target)
        if change.before is None
        else ("git", "diff", "--no-renames", "--name-only",
              f"{change.before}..{change.target}")
    )
    out = _git_text(argv, repo_root, what=f"list the paths in {change.description}")
    return sorted({line for line in out.splitlines() if line})


def _blob_text(revision: str | None, path: str, repo_root: Path) -> str | None:
    if revision is None:
        return None
    shown = subprocess.run(
        ("git", "show", f"{revision}:{path}"), cwd=repo_root,
        capture_output=True, check=False,
    )
    if shown.returncode != 0:
        return None
    with contextlib.suppress(UnicodeDecodeError):
        return shown.stdout.decode("utf-8")
    return None


def range_file_diffs(
    change: ChangeRange, paths: list[str], *, repo_root: Path = REPO_ROOT
) -> dict[str, FileDiff]:
    """Both sides from blobs, where a tree change reads its after from disk."""

    return {
        path: FileDiff(
            _blob_text(change.before, path, repo_root),
            _blob_text(change.target, path, repo_root),
        )
        for path in paths if path in DIFF_ROUTED_PATHS
    }


def target_manifest(change: ChangeRange, *, repo_root: Path = REPO_ROOT) -> Manifest:
    """The target tree's manifest, or a refusal naming why it won't load."""

    text = _blob_text(change.target, COMPONENT_MANIFEST, repo_root)
    if text is None:
        raise SystemExit(
            f"validate: {change.description} has no readable {COMPONENT_MANIFEST}, "
            "so there's nothing honest to route its paths with"
        )
    listing = _git_text(
        ("git", "ls-tree", "-r", "--name-only", change.target), repo_root,
        what=f"list {change.description}",
    )
    try:
        return load_manifest_at(
            text,
            frozenset(line for line in listing.splitlines() if line),
            source=f"{change.target[:12]}:{COMPONENT_MANIFEST}",
        )
    except ManifestError as error:
        raise SystemExit(
            f"validate: the manifest in {change.description} won't load under "
            f"this planner, so it can't be planned honestly:\n{error}"
        ) from error


#: What the graph loader needs from a tree. Everything else a step names is
#: a command string the loader doesn't open.
GRAPH_INPUTS = ("validation.dag.yaml", "validation", "vibe-talk/tests.dag.yaml",
                "vibe-talk/tests/dag.d", "scripts")


def target_graph_dir(change: ChangeRange, *, repo_root: Path = REPO_ROOT) -> Path:
    """The target tree's graph, extracted, so an old commit keeps its steps."""

    root = Path(tempfile.mkdtemp(prefix="validate-target-graph-"))
    archive = subprocess.run(
        ("git", "archive", change.target, *GRAPH_INPUTS), cwd=repo_root,
        capture_output=True, check=False,
    )
    if archive.returncode != 0:
        raise SystemExit(
            f"validate: cannot extract the graph from {change.description}:\n"
            f"{archive.stderr.decode('utf-8', 'replace').strip()}"
        )
    with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as tar:
        tar.extractall(root, filter="data")
    return root

#: The cross-language differential writes one JSON verdict record per tool into this directory
#: (``COVERAGE_DIR_ENV`` in ``cross/differential.py``). dagrun reports a node that passed with
#: allowed skips as a plain PASS, so these records are the only way this summary can tell a
#: PARTIAL cross node from a complete one.
CROSS_COVERAGE_ENV = "AGENT_UTILS_CROSS_COVERAGE_DIR"

#: dagrun overwrites the file named by this variable with the tags of its
#: NO_RESULT steps, one per line (#2207 dagrun-oom-learned-cap-no-result-masks-failure).
#: A no-signal NO_RESULT run exits 3 (INCOMPLETE), never 0, and this channel
#: lets validate name the unmeasured steps in its own PARTIAL line instead of
#: ever printing "validate: OK" over them.
DAGRUN_NO_RESULT_FILE_ENV = "DAGRUN_NO_RESULT_FILE"
#: Dagrun reports its failed steps with reasons here (#3244), so a later
#: reader routes reds from records rather than scraping a transcript.
DAGRUN_FAILED_FILE_ENV = "DAGRUN_FAILED_FILE"


def _read_no_result_steps(path: Path) -> list[str]:
    """Read (and clear) the dagrun NO_RESULT report file (#2207).

    A missing file means the runner never reported (an older dagrun, or a
    stubbed run in tests): that is "no information", not a crash. Clearing
    after each phase keeps one phase's steps from being reported twice.
    """
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeDecodeError):
        return []
    tags = [line.strip() for line in lines if line.strip()]
    try:
        path.write_text("", encoding="utf-8")
    except OSError:
        pass
    return tags

def _read_failed_steps(path: Path) -> list[dict[str, object]] | None:
    """Read (and clear) dagrun's failed-step report (#3244).

    `None` means the runner never reported, which isn't the same as
    reporting no failures. Collapsing the two would leave a FAILED
    verdict beside an empty list, and a nightly would read that as clean.
    """
    try:
        raw: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, UnicodeDecodeError):
        return None
    with contextlib.suppress(OSError):
        path.write_text("", encoding="utf-8")
    if isinstance(raw, dict):
        # A malformed report is unreported, never partly trusted: a
        # tagless runtime skip once read as the step "None" (#3244).
        if not all(isinstance(raw.get(k), list)
                   for k in ("failed", "not_launched", "aborted")):
            return None
        if "runtime_skips" in raw and not isinstance(raw.get("runtime_skips"), list):
            return None
        failed = raw["failed"]
        skips = raw.get("runtime_skips") or []
        assert isinstance(failed, list) and isinstance(skips, list)
        if not all(isinstance(x, dict) and isinstance(x.get("tag"), str) and x["tag"]
                   for x in failed):
            return None
        if not all(isinstance(x, dict) and isinstance(x.get("tag"), str) and x["tag"]
                   and isinstance(x.get("reason"), str) for x in skips):
            return None
        unrun: list[str] = []
        for key in ("not_launched", "aborted"):
            value = raw[key]
            assert isinstance(value, list)
            if not all(isinstance(x, str) and x for x in value):
                return None
            unrun.extend(value)
        unrun.extend(str(x["tag"]) for x in skips)
        tags = [x for x in failed if isinstance(x, dict)]
        return tags + ([{"tag": "", "not_launched": sorted(set(unrun)),
                         "runtime_skips": [x for x in skips if isinstance(x, dict)]}]
                       if unrun else [])
    if not isinstance(raw, list):
        return None
    return [x for x in raw if isinstance(x, dict) and isinstance(x.get("tag"), str)]

#: The host settings validate.env may supply (see HOST SETTINGS in the module docstring).
HOST_ENV_KEYS = ("AGENT_UTILS_NPM", "AGENT_UTILS_NODE_DIST_URL", "npm_config_registry")


class HostEnvError(ValueError):
    """validate.env is malformed or names a setting validation does not accept."""


def host_env_path(environ: Mapping[str, str]) -> Path:
    """Where this user's host settings live: $XDG_CONFIG_HOME, else ~/.config."""
    config = environ.get("XDG_CONFIG_HOME") or str(Path(environ.get("HOME") or "~").expanduser() / ".config")
    return Path(config) / "agent-utils" / "validate.env"


def parse_host_env(text: str, source: str) -> dict[str, str]:
    """Parse validate.env, refusing rather than ignoring anything it does not understand."""
    values: dict[str, str] = {}
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        key, sep, value = line.partition("=")
        key, value = key.strip(), value.strip()
        where = f"{source}:{number}"
        if not sep or not key:
            raise HostEnvError(f"{where}: expected KEY=VALUE, got {line!r}")
        if key not in HOST_ENV_KEYS:
            raise HostEnvError(f"{where}: {key!r} is not a host setting; allowed: {', '.join(HOST_ENV_KEYS)}")
        if key in values:
            raise HostEnvError(f"{where}: {key} is set twice")
        if not value:
            raise HostEnvError(f"{where}: {key} has an empty value")
        values[key] = value
    return values


def host_env(environ: Mapping[str, str]) -> dict[str, str]:
    """The settings validate.env adds to the graph's environment, announced by key only."""
    path = host_env_path(environ)
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}
    values = parse_host_env(text, str(path))
    added = {key: value for key, value in values.items() if key not in environ}
    kept = sorted(set(values) - set(added))
    line = f"validate: host settings {path} set {', '.join(sorted(added)) or 'nothing'}"
    if kept:
        line += f"; already in the environment, kept: {', '.join(kept)}"
    print(line, flush=True)
    return added


class CrossCoverage(NamedTuple):
    """What the cross verdict records of one validation run show."""

    #: Lines to print, one per record that skipped checks, record that could not be read, or
    #: selected cross node that left no readable record.
    lines: list[str]
    #: Skipped checks across all readable records.
    skipped: int
    #: Records that could not be read or did not have the expected shape.
    unreadable: int
    #: Selected cross nodes, in the order given, with no valid record naming them.
    missing: list[str]
    #: Skipped checks across all readable records, counted per skip kind and sorted by kind.
    by_kind: tuple[tuple[str, int], ...] = ()
    #: Lines to print, one per record whose ``delegated-live-scope`` skips a passing live-scope
    #: record of the same run measured (#2388). Those skips are not counted in ``skipped``.
    measured: tuple[str, ...] = ()
    #: (tool, label, kind) another lane must prove. A red node's skips aren't
    #: here: the red is the measurement (#3244).
    obligations: tuple[tuple[str, str, str], ...] = ()
    #: (tool, label) this run proved. Red, stranded and contradictory nodes
    #: prove nothing, however their records read.
    passed: tuple[tuple[str, str], ...] = ()
    recorded: tuple[str, ...] = ()
    #: Records that contradict the lane context the caller supplied.
    problems: tuple[str, ...] = ()


#: The skip kind a ``cross/differential.py --only-kind`` record can measure: the live
#: systemd-scope cases a parent-owned delegated cgroup forbids, which the validation node
#: ``cross.dagrun.live-scope`` runs outside it (#2388).
LIVE_SCOPE_KIND = "delegated-live-scope"
# Tied to cross/differential.py and cross/herdr_differential.py by a contract
# test, so a producer kind, tool or verdict can't drift from this reader.
CROSS_SKIP_KINDS = frozenset({"boxing", "eight-cpu", "pid-namespace", "delegated-live-scope", "hard-cpuset", "multi-cpu", "c-compiler", "system-herdr"})
CROSS_VERDICTS = ("OK", "PARTIAL", "INCOMPLETE", "FAILED")
CROSS_TOOLS = ("dagrun", "cpuset-alloc", "herdr-run", "herdr-agent", "agentctl")
_CROSS_RED = ("FAILED", "INCOMPLETE")


def _cross_record_problem(
    value: dict[str, object], *, bound: bool, planned: frozenset[str] | None,
    expected_tools: Mapping[str, Sequence[str]] | None,
    only_kind_nodes: frozenset[str] = frozenset(),
) -> str | None:
    """The first field that isn't what the producer writes, or None.

    Unbound is validate's own summary, which still reads pre-stack records
    without ``passed`` or ``allowed``. Bound is evidence another lane will
    compose with, so it requires every field the producer always writes,
    a real tool, and a node the plan planned. Types come before hashing
    throughout: a list kind used to traceback out of validate itself.
    """
    skipped = value.get("skipped")
    if not isinstance(skipped, list):
        return "skipped"
    tool, node, verdict = value.get("tool"), value.get("node"), value.get("verdict")
    if not isinstance(tool, str) or not tool.strip() or (bound and tool not in CROSS_TOOLS):
        return "tool"
    if not isinstance(verdict, str) or verdict not in CROSS_VERDICTS:
        return "verdict"
    if "node" in value and node is not None and not isinstance(node, str):
        return "node"
    if bound and (not isinstance(node, str) or (planned is not None and node not in planned)):
        # planned here is the expected cross nodes: a record from any other
        # planned step is unattributed evidence, not a proof.
        return "node"
    if bound and expected_tools is not None and isinstance(node, str) \
            and node in expected_tools and tool not in expected_tools[node]:
        return "tool"
    if ("schema" in value or bound) and value.get("schema") != 1:
        return "schema"
    if bound and "checks" not in value:
        return "checks"
    checks = value.get("checks")
    if checks is not None and (type(checks) is not int or checks < 0):
        return "checks"
    if bound and "passed" not in value:
        return "passed"
    passed = value.get("passed", [])
    if not isinstance(passed, list) or any(not isinstance(x, str) or not x for x in passed):
        return "passed"
    if "only_kind" in value and (value.get("only_kind") != LIVE_SCOPE_KIND
                                  or (bound and (tool not in ("dagrun", "cpuset-alloc")
                                                 or node not in only_kind_nodes))):
        return "only_kind"
    if bound and tool in ("agentctl", "herdr-agent") and (
            checks is not None or passed or skipped or verdict not in ("OK", "FAILED")):
        return "checks"
    if bound and tool not in ("agentctl", "herdr-agent") and (
            type(checks) is not int or checks < len(set(passed)) or len(set(passed)) != len(passed)):
        return "checks"
    for item in skipped:
        if not isinstance(item, dict):
            return "skipped"
        label, kind = item.get("label"), item.get("kind")
        if not isinstance(label, str) or not label:
            return "label"
        if not isinstance(kind, str) or kind not in CROSS_SKIP_KINDS:
            return "kind"
        if (bound or "allowed" in item) and type(item.get("allowed")) is not bool:
            return "allowed"
        if (bound or "reason" in item) and not isinstance(item.get("reason"), str):
            return "reason"
    # The record against itself, in coverage_verdict()'s terms.
    allowed = [x["allowed"] for x in skipped if isinstance(x, dict) and type(x.get("allowed")) is bool]
    if verdict == "OK" and skipped:
        return "verdict"
    if verdict == "PARTIAL" and (not skipped or False in allowed):
        return "verdict"
    if verdict == "INCOMPLETE" and (not skipped or (len(allowed) == len(skipped) and False not in allowed)):
        return "verdict"
    if {(str(x["label"])) for x in skipped if isinstance(x, dict)} & set(passed):
        return "passed"
    return None


def _live_scope_coverage(
    records: Sequence[Mapping[str, object]],
) -> tuple[dict[tuple[str, str], str], set[tuple[str, str]]]:
    """What valid live-scope records measured, and what they skipped themselves.

    Only records the caller already judged valid and in context reach this,
    so a stranded or malformed live record subtracts nothing; a red live
    record's passes really happened and still measure.
    """
    measured: dict[tuple[str, str], str] = {}
    superseded: set[tuple[str, str]] = set()
    for value in records:
        if value.get("only_kind") != LIVE_SCOPE_KIND or value.get("verdict") not in ("OK", "PARTIAL"):
            continue
        tool, node = str(value["tool"]), str(value.get("node") or "top level")
        passed, skipped = value.get("passed", []), value.get("skipped", [])
        if isinstance(passed, list):
            for label in passed:
                if isinstance(label, str):
                    measured[(tool, label)] = node
        if isinstance(skipped, list):
            for item in skipped:
                if isinstance(item, dict) and isinstance(item.get("label"), str):
                    superseded.add((tool, str(item["label"])))
    return measured, superseded - set(measured)


def _kind_counts(counts: Mapping[str, int]) -> str:
    """``kind N`` for each skip kind, sorted by kind: ``boxing 3, delegated-live-scope 2``."""

    return ", ".join(f"{kind} {counts[kind]}" for kind in sorted(counts))


def cross_coverage_report(
    directory: Path, expected_nodes: Sequence[str], *,
    bound: bool = False, planned: frozenset[str] | None = None,
    failed_nodes: frozenset[str] = frozenset(),
    stranded_nodes: frozenset[str] = frozenset(),
    expected_tools: Mapping[str, Sequence[str]] | None = None,
    only_kind_nodes: frozenset[str] = frozenset(),
) -> CrossCoverage:
    """Describe cross records against expected nodes and, when bound, the lane.

    The one cross authority: validate's summary and the nightly report read
    records only here. Records are judged whole before delegated subtraction,
    so an erased skip can't escape and a bad record satisfies no node.

    Bound context decides red nights. A red node owes nothing, its passes
    prove (they really happened), and passing-only records are a crash or
    timeout rather than a contradiction. A stranded or no-result node left no
    honest record, and a FAILED or INCOMPLETE record whose node isn't red
    contradicts the lane, whatever another lane proves.
    """
    lines: list[str] = []
    measured_lines: list[str] = []
    problems: list[str] = []
    skipped_total = unreadable = 0
    by_kind: dict[str, int] = {}
    obligations: list[tuple[str, str, str]] = []
    passed_labels: list[tuple[str, str]] = []
    # (filename, record or error line, problem field or None)
    entries: list[tuple[str, dict[str, object] | str, str | None]] = []
    for path in sorted(directory.glob("*.json")) if directory.is_dir() else []:
        try:
            value: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError) as exc:
            entries.append((path.name, f"  unreadable cross coverage record {path.name}: {exc}", "json"))
            continue
        if not isinstance(value, dict):
            entries.append((path.name, f"  malformed cross coverage record {path.name}: not an object", "record"))
            continue
        entries.append((path.name, value, _cross_record_problem(
            value, bound=bound, planned=frozenset(expected_nodes) if bound else planned, expected_tools=expected_tools, only_kind_nodes=only_kind_nodes)))
    valid = [v for _, v, bad in entries if isinstance(v, dict) and bad is None]
    # Context per node, before any label travels.
    by_node: dict[str, list[dict[str, object]]] = {}
    for value in valid:
        if isinstance(value.get("node"), str):
            by_node.setdefault(str(value["node"]), []).append(value)
    contradictory: set[str] = set()
    if bound:
        for node, records in sorted(by_node.items()):
            red = any(r.get("verdict") in _CROSS_RED for r in records)
            # Asymmetric on purpose: live-scope joins tools with &&, so a
            # crash or timeout leaves passing records under a red honestly.
            if node in stranded_nodes:
                problems.append(f"{node}: record from a node that never ran")
            elif node not in failed_nodes and red:
                problems.append(f"{node}: FAILED or INCOMPLETE record, node not red")
            else:
                tools_here = [str(r["tool"]) for r in records]
                if len(set(tools_here)) != len(tools_here):
                    problems.append(f"{node}: duplicate tool record")
                elif expected_tools is not None and node not in failed_nodes \
                        and set(tools_here) != set(expected_tools.get(node, ())):
                    problems.append(f"{node}: passing node missing an expected tool")
                # Tool-count problems refuse the night, but the records that
                # arrived still really passed what they passed.
                continue
            contradictory.add(node)
    trustworthy = [v for v in valid if str(v.get("node")) not in contradictory]
    measured, superseded = _live_scope_coverage(trustworthy if bound else valid)
    recorded_nodes: set[str] = set()
    for name, value, bad in entries:
        if isinstance(value, str):
            unreadable += 1
            lines.append(value)
            continue
        raw_skipped = value.get("skipped")
        skipped_items = raw_skipped if isinstance(raw_skipped, list) else []
        if bad is not None:
            unreadable += 1
            lines.append(f"  malformed cross coverage record {name}: bad {bad}")
            # Still name its skips below; it satisfies no node and carries no labels.
            remaining: list[object] = list(skipped_items)
        else:
            record_node: object = value.get("node")
            if isinstance(record_node, str):
                recorded_nodes.add(record_node)
            tool = str(value["tool"])
            remaining = []
            measured_here: dict[str, list[str]] = {}
            left_to_live: list[str] = []
            for item in skipped_items:
                assert isinstance(item, dict)
                if item.get("kind") == LIVE_SCOPE_KIND and value.get("only_kind") != LIVE_SCOPE_KIND \
                        and str(record_node) not in contradictory:
                    key = (tool, str(item["label"]))
                    if key in measured:
                        measured_here.setdefault(measured[key], []).append(key[1])
                        continue
                    if key in superseded:
                        left_to_live.append(key[1])
                        continue
                remaining.append(item)
            where0 = record_node or "top level"
            for live_node, labels_m in measured_here.items():
                measured_lines.append(
                    f"  {where0} ({tool}): {len(labels_m)} {LIVE_SCOPE_KIND} skip(s) measured "
                    f"by {live_node}: {', '.join(labels_m)}")
            if left_to_live:
                lines.append(
                    f"  {where0} ({tool}): {len(left_to_live)} {LIVE_SCOPE_KIND} skip(s) counted "
                    f"once, in the live-scope record that skipped them too: {', '.join(left_to_live)}")
            if value in trustworthy or not bound:
                raw_passed = value.get("passed", [])
                if isinstance(raw_passed, list):
                    passed_labels += [(tool, x) for x in raw_passed if isinstance(x, str)]
                if str(record_node) not in failed_nodes:
                    obligations += [(tool, str(x["label"]), str(x["kind"]))
                                    for x in remaining if isinstance(x, dict)]
        if not remaining:
            continue
        labels: list[str] = []
        kinds: dict[str, int] = {}
        for item in remaining:
            if isinstance(item, dict) and isinstance(item.get("label"), str) \
                    and isinstance(item.get("kind"), str):
                labels.append(str(item["label"]))
                kind = str(item["kind"])
            else:
                labels.append(repr(item)[:80])
                kind = "malformed"
            kinds[kind] = kinds.get(kind, 0) + 1
            by_kind[kind] = by_kind.get(kind, 0) + 1
        skipped_total += len(remaining)
        where = str(value["node"]) if isinstance(value.get("node"), str) else "top level"
        lines.append(
            f"  {where} ({value.get('tool')}, {value.get('verdict')}): {value.get('checks')} "
            f"check(s) ran; {len(remaining)} skipped [{_kind_counts(kinds)}]: "
            f"{', '.join(labels)}")
    # A delegated skip measured in-lane is still proved by the live record's
    # passed label; an obligation a record in this lane passed isn't owed
    # elsewhere only through that subtraction, so self-satisfaction outside
    # live scope stays visible to the caller as overlap.
    missing = [node for node in expected_nodes if node not in recorded_nodes]
    for node in missing:
        lines.append(
            f"  {node}: no readable coverage record, so its coverage could not be confirmed")
    return CrossCoverage(
        lines, skipped_total, unreadable, missing,
        tuple(sorted(by_kind.items())), tuple(measured_lines),
        tuple(obligations), tuple(passed_labels), tuple(sorted(recorded_nodes)),
        tuple(problems))


def _workflow_command_data(text: str) -> str:
    """Escape `text` as the message of a GitHub Actions workflow command."""

    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def announce_partial(verdict: str, lines: Sequence[str], environ: Mapping[str, str]) -> None:
    """Surface a PARTIAL verdict where a hosted job would otherwise show only a green tick.

    A PARTIAL run exits 0, so GitHub Actions marks its step as passed. Under Actions this emits a
    warning annotation and appends the verdict and its per-node lines to the job summary. Outside
    Actions it does nothing. A summary that cannot be written is reported, not fatal: the caller
    still prints the verdict and exits 0.
    """

    detail = "\n".join([verdict, *lines])
    if environ.get("GITHUB_ACTIONS") == "true":
        print(f"::warning title=validate PARTIAL::{_workflow_command_data(detail)}", flush=True)
    summary_path = environ.get("GITHUB_STEP_SUMMARY")
    if not summary_path:
        return
    body = "\n".join(lines)
    try:
        with open(summary_path, "a", encoding="utf-8") as handle:
            handle.write(f"### validate: PARTIAL\n\n{verdict}\n\n```text\n{body}\n```\n")
    except OSError as exc:
        print(f"validate: cannot append the PARTIAL verdict to GITHUB_STEP_SUMMARY: {exc}",
              file=sys.stderr)


#: Cross tools whose differential reports through ``Report`` and therefore
#: emits per-check timings. The remaining tools (herdr-agent, agentctl) keep
#: their own counts and emit no per-check record; expecting one would be a
#: false inventory. Kept beside the selector so the boundary is explicit.
TIMING_CROSS_TOOLS = frozenset(
    {"dagrun", "cpuset-alloc", "herdr-run"}
)

#: Command fragments that mark a gate as timing-capable. A selected gate
#: whose command carries one must leave a primary timing record; a missing
#: record is reported like a missing cross coverage record, not absorbed
#: into a smaller report.
TIMING_COMMAND_MARKERS = (
    "run_component_tests.py --component",
    "run_pytest_shard.py --shard",
    "-p run_pytest_shard",
    "check_dagrun_examples.py",
    "check_python_packages.py --project",
    "check_rust_packages.py --crate",
    "case_timings.py run-cargo",
    "playwright test",
    "--test-reporter=tap",
)


#: A step labelled `gate-exclusive` is disabled unless the caller opts in
#: with `--cross-differentials`. The owner disabled the real-time-sensitive
#: differentials on 2026-11-10 (reply 346: nothing real-time-sensitive
#: gates, checks stay robust on a hot host, and a change to one tool
#: shouldn't run another's tests), and #1249 cross-differentials-robust
#: brought each of the five back de-timed, so no step carries the label
#: today and this note shouldn't print. If one regains it, note the trap:
#: `--all --cross-all` still won't run that step, because the partition
#: drops labelled steps without the opt-in. The note below is what keeps
#: that visible rather than silent.
CROSS_DIFFERENTIALS_DISABLED_NOTE = (
    "cross differentials disabled by default (owner reply 346, 2026-11-10; "
    "#1249 cross-differentials-robust); --cross-differentials runs them on demand"
)

#: DAG label for steps that run alone on the host when opted in with
#: `--cross-differentials`: after the main
#: phase, under one fresh `gate.py --exclusive` admission per gate, one step
#: at a time. These steps assert exact outcomes of small wall clocks inside
#: the tools they compare (agentctl's Herdr probes against a Python fake
#: Herdr), so sharing the box with another gate's steps — not the step
#: budgets — turns them red; exclusive reruns pass. Running the five in
#: parallel inside the one admission also diverged (a verified-idle-composer
#: probe timed out beside its four siblings), so the phase is serial within
#: the admission: still one queue slot per gate. See
#: validation/cross.dag.yaml. #1067 cross-differential-load-aware makes the
#: comparisons load-aware so a host may run them in the main phase instead
#: (``CROSS_MAIN_PHASE_ENV``); the label stays as the partition's marker in
#: both positions and never affects which steps are selected.
GATE_EXCLUSIVE_LABEL = "gate-exclusive"

#: Caller-environment switch for the five `gate-exclusive` differentials
#: (#1067 cross-differential-load-aware). Unset, or any value other than
#: ``"1"``, keeps today's exclusive phase, so landing the load-aware change
#: is safe on its own. ``AGENT_UTILS_CROSS_IN_MAIN_PHASE=1`` runs the kept
#: steps in the main (shared) phase instead; a host flips only after its own
#: paired timing record passes. Selection is identical in both positions:
#: a step whose component was not selected runs in neither phase.
CROSS_MAIN_PHASE_ENV = "AGENT_UTILS_CROSS_IN_MAIN_PHASE"

#: Marker set on the gate.py exclusive-phase invocation when this run
#: deliberately selected its gate-exclusive steps (a labelled step only
#: reaches the phase via `--cross-differentials`): gate.py records it on
#: the ticket, so a deliberate phase is never reaped as a stale phase
#: from a tree that predates the disable (#1249).
CROSS_DIFFERENTIALS_ENV = "AGENT_UTILS_CROSS_DIFFERENTIALS"


def cross_in_main_phase(environ: Mapping[str, str] | None = None) -> bool:
    """Whether the caller opted the gate-exclusive differentials into the main phase."""
    return (os.environ if environ is None else environ).get(CROSS_MAIN_PHASE_ENV) == "1"


def partition_gate_exclusive(
    steps: dict[str, dict[str, object]],
    chosen: set[str],
    *,
    components: frozenset[str] | None = None,
    keep_all: bool = False,
    exclusive_phase: bool | None = None,
    differentials_enabled: bool = False,
) -> tuple[list[str], list[str]]:
    """Split chosen tags into the main phase and the gate-exclusive phase.

    Both lists keep graph order. A chosen step that depends on an exclusive
    step joins the exclusive phase too: running it in the main phase would
    pull its exclusive dependency in beside everything else.

    Unless `keep_all`, an exclusive step is kept only when one of its
    `component-*` labels names a selected component: the selection map
    (validation/components.json) says which paths can change each tool's
    behaviour, and a change that cannot affect a tool must not pay for its
    wall-clock-sensitive differential — above all not at exclusive-admission
    prices. `keep_all` is for `--cross-all`, the unclassified-path fail-safe
    (which selects every group), and cross-group triggers from outside
    `cross/` (workspace manifests, shared launchers) that can change every
    paired implementation at once. Since #1190, `--all` passes the
    fail-closed `cross_filter_for_all` components instead of keeping all.

    `exclusive_phase` chooses where the kept steps run, never which steps
    are kept: the component filter and the dropped-dependent cascade are
    identical in both positions, so a filtered-out step runs in neither
    phase. `None` (the default) reads ``CROSS_MAIN_PHASE_ENV``: unset keeps
    the exclusive phase; ``"1"`` puts every kept step in the main phase and
    returns an empty exclusive list (#1067 cross-differential-load-aware).
    Tests pass it explicitly so the ambient environment cannot flip them.

    Unless `differentials_enabled` (the `--cross-differentials` opt-in),
    every labelled step is dropped regardless of `keep_all`, `components`,
    or `exclusive_phase`. No step carries the label today (#1249 brought
    the five back de-timed), so this partitions nothing until a step
    needs isolation again.
    """
    if exclusive_phase is None:
        exclusive_phase = not cross_in_main_phase()

    def labels(tag: str) -> set[str]:
        raw = steps[tag].get("labels")
        return {label for label in raw if isinstance(label, str)} if isinstance(raw, list) else set()

    labelled = {tag for tag in chosen if GATE_EXCLUSIVE_LABEL in labels(tag)}
    exclusive = set(labelled)
    if not differentials_enabled:
        # Disabled by default (#1249): no caller selection — not the
        # component filter, not keep_all (--cross-all), not the main-phase
        # position — runs a labelled step. Only --cross-differentials does.
        exclusive = set()
    elif not keep_all and components is not None:
        # A filtered-out exclusive step is not selected at all: it must not
        # fall back into the main phase, where it would run beside every
        # other step — the exact condition the label exists to avoid.
        exclusive = {
            tag
            for tag in exclusive
            if any(
                label.removeprefix("component-") in components
                for label in labels(tag)
                if label.startswith("component-")
            )
        }
    dropped = labelled - exclusive
    changed = True
    while changed:
        changed = False
        for tag in chosen - dropped:
            raw_deps = steps[tag].get("deps")
            deps = raw_deps if isinstance(raw_deps, list) else []
            if any(dep in dropped for dep in deps if isinstance(dep, str)):
                # A step that depends on a filtered-out exclusive step cannot
                # run either: dagrun would pull the dependency in beside
                # everything else, or fail for its absence.
                dropped.add(tag)
                exclusive.discard(tag)
                changed = True
            elif tag not in exclusive and any(
                dep in exclusive for dep in deps if isinstance(dep, str)
            ):
                exclusive.add(tag)
                changed = True
    if not exclusive_phase:
        # Main-phase position (#1067): every kept step — labelled or not,
        # dependent or not — runs in the main phase in graph order. The
        # `dropped` set above is the whole selection story in both
        # positions, so a filtered-out step still runs nowhere.
        return ([tag for tag in steps if tag in chosen and tag not in dropped], [])
    return (
        [
            tag
            for tag in steps
            if tag in chosen and tag not in labelled and tag not in exclusive and tag not in dropped
        ],
        [tag for tag in steps if tag in exclusive],
    )


#: DAG label for real-time-sensitive steps DISABLED by default. Owner
#: decision (2026-11-10, reply 346, 3:23 PM ET), (one consuming-project
#: name redacted): "Insane. I hate tests that are real time sensitive.
#: We fought this battle with [redacted]. Disable those tests and have
#: an agent work to bring them back when they're robust. Each product
#: lane must make its tests fast, high signal, and robust to running on
#: a hot machine (>75% cpu on 316 HW threads). AND there should be good
#: test selection so we are not running tests for agent-util A when only
#: B is modified. Anything else should be disabled until we can improve
#: it." #1250 vibe-talk-timing-robust (vibe-talk/tests.dag.yaml) and
#: #1252 timeline-benchmark-optin (validation/timeline.dag.yaml) track
#: bringing each labelled step back as a behaviour-only check; the
#: comment above each labelled step names its issue. Until then no
#: default or `--all` run selects them; `--include-disabled` (or
#: ``AGENT_UTILS_INCLUDE_DISABLED=1``) runs them on demand. This is the
#: sibling of the cross-differential disable above (#1249), which keeps
#: its own label and opt-in because those steps also need an exclusive
#: phase; labelled steps here need only exclusion.
DISABLED_OPTIN_LABEL = "disabled-optin"

#: Caller-environment switch for the `disabled-optin` steps. Only ``"1"``
#: opts in, exactly like ``CROSS_MAIN_PHASE_ENV``.
INCLUDE_DISABLED_ENV = "AGENT_UTILS_INCLUDE_DISABLED"

DISABLED_OPTIN_NOTE = (
    "timing-sensitive steps disabled by default (owner reply 346, "
    "2026-11-10; #1250 vibe-talk-timing-robust, "
    "#1252 timeline-benchmark-optin); --include-disabled runs them on demand"
)


def include_disabled_steps(environ: Mapping[str, str] | None = None) -> bool:
    """Whether the caller opted the `disabled-optin` steps into the run."""
    return (os.environ if environ is None else environ).get(INCLUDE_DISABLED_ENV) == "1"


def drop_disabled_optin(
    steps: dict[str, dict[str, object]],
    chosen: set[str],
    *,
    include_disabled: bool = False,
) -> tuple[set[str], list[str]]:
    """Drop `disabled-optin` steps (and their dependents) unless opted in.

    Returns the kept tags and, in graph order, the dropped labelled tags
    (dependents dropped by cascade are not listed: the plan names the
    disabled checks themselves). A chosen step that depends on a dropped
    step is dropped too: dagrun would otherwise pull the disabled step
    back in as a dependency, or fail for its absence. Dependencies OF a
    disabled step (shared setup and build steps) are unaffected.
    """

    def labels(tag: str) -> set[str]:
        raw = steps[tag].get("labels")
        return {label for label in raw if isinstance(label, str)} if isinstance(raw, list) else set()

    labelled = [tag for tag in steps if tag in chosen and DISABLED_OPTIN_LABEL in labels(tag)]
    if include_disabled or not labelled:
        return set(chosen), []
    dropped = set(labelled)
    changed = True
    while changed:
        changed = False
        for tag in chosen - dropped:
            raw_deps = steps[tag].get("deps")
            deps = raw_deps if isinstance(raw_deps, list) else []
            if any(dep in dropped for dep in deps if isinstance(dep, str)):
                dropped.add(tag)
                changed = True
    return set(chosen) - dropped, labelled


def _is_timing_gate(command: str) -> bool:
    if "cross/differential.py" in command:
        tokens = command.split()
        tools = [
            tokens[index + 1]
            for index, token in enumerate(tokens[:-1])
            if token == "--tool"
        ]
        return any(tool in TIMING_CROSS_TOOLS for tool in tools)
    return any(marker in command for marker in TIMING_COMMAND_MARKERS)


def timing_contradictions(verified: case_timings.TimingReport,
                          failed_gates: frozenset[str]) -> list[str]:
    return [f"{gate}: failing timing case, gate not red" for gate in sorted(
        {case.gate for case in verified.primary_cases
         if case.outcome in ("fail", "error")} - failed_gates)]


def case_timing_report(
    directory: Path, expected_gates: Sequence[str] = (),
    failed_gates: frozenset[str] | None = None,
) -> tuple[list[str], list[str], list[str]]:
    """Verify the per-case timing records of one run and render the bounded report.

    Returns the report lines, the inventory problems, and the expected gates
    that left no record, separately: a mismatched record means per-case
    counts from this run cannot be trusted (a failure), while a missing one
    means coverage could not be confirmed (PARTIAL, like cross coverage).
    """

    verified = case_timings.verify_directory(directory, expected_gates=expected_gates,
                                             failed_gates=failed_gates or frozenset())
    return (
        case_timings.render_report(verified),
        verified.problems + (timing_contradictions(verified, failed_gates)
                             if failed_gates is not None else []),
        list(verified.missing_gates),
    )


def _print_failed_run_coverage(
    coverage_state: CrossCoverage,
    timing_lines: Sequence[str],
    timing_problems: Sequence[str],
    timing_missing: Sequence[str],
) -> None:
    """Coverage a failed run left (#2407), informational only.

    Validate knows the DAG code, not each step's outcome, so a node with
    no record is named without guessing which of those it was.
    """
    print(
        "\nvalidate: the run failed; cross-language coverage and case "
        "timings below are informational and do not change its exit code:"
    )
    for line in timing_lines:
        print(line)
    for problem in timing_problems[:50]:
        print(f"validate: case timings: {problem}", file=sys.stderr)
    if len(timing_problems) > 50:
        print(
            f"validate: case timings: ... and {len(timing_problems) - 50} more",
            file=sys.stderr,
        )
    for gate in timing_missing:
        print(
            f"  {gate}: no primary timing record; it failed, was cancelled, "
            "or never started, or left no record"
        )
    if coverage_state.measured:
        print("validate: delegated-live-scope skips measured by the live-scope node:")
        for line in coverage_state.measured:
            print(line)
    for problem in coverage_state.problems:
        print(f"  {problem}")
    missing = set(coverage_state.missing)
    for line in coverage_state.lines:
        if any(line.startswith(f"  {node}: no readable") for node in missing):
            continue
        print(line)
    for node in coverage_state.missing:
        print(
            f"  {node}: no readable coverage record; it failed, was "
            "cancelled, or never started, or left no record"
        )
    if coverage_state.skipped:
        print(
            f"  {coverage_state.skipped} cross check(s) were skipped "
            f"({_kind_counts(dict(coverage_state.by_kind))})"
        )
    if coverage_state.unreadable:
        print(f"  {coverage_state.unreadable} coverage record(s) could not be read")


def _node22_runtime_skips(chosen_tags: set[str], env: Mapping[str, str]) -> list[str]:
    """--skip arguments for the Node 22 setup steps when it can't be provisioned (#867).

    Provisioning is attempted first (it is cheap when already installed);
    only a failed attempt on a host whose own node is too old (or absent)
    turns the setup step into a runtime skip with the reason named, so its
    dependents dependency-skip instead of failing the gate.
    """

    # The graph namespaces its setup steps by fragment, so a bare
    # "setup.node22" matched nothing and this skip never fired.
    # Farmd's dashboard step provisions Node itself, because a farmd-only
    # selection doesn't pull in a fragment that owns a setup step.
    setup_tags = sorted(tag for tag in chosen_tags
                        if tag == "setup.node22" or tag.endswith(".setup.node22")
                        or tag == "rust.farmd.dashboard-js")
    if not setup_tags:
        return []
    try:
        provisioned = subprocess.run(
            [str(REPO_ROOT / "scripts" / "provision-node22")],
            capture_output=True,
            text=True,
            # The graph environment, mirror included, and the setup step's
            # own budget: a shorter preflight would kill a slow download
            # the step would've finished, every time.
            env=dict(env),
            timeout=2400,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        provisioned = None
        provision_detail = str(exc)
    if provisioned is not None and provisioned.returncode == 0:
        return []
    if provisioned is not None:
        lines = (provisioned.stderr or provisioned.stdout).strip().splitlines()
        provision_detail = lines[-1] if lines else f"exit {provisioned.returncode}"
    try:
        host_node = subprocess.run(
            ["node", "--version"], capture_output=True, text=True, timeout=30,
            env=dict(env),
        ).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        host_node = ""
    major = None
    if host_node.startswith("v"):
        try:
            major = int(host_node[1:].split(".")[0])
        except ValueError:
            major = None
    if major is not None and major >= 20:
        # Not a usable node by itself, since with-node22 wants exactly 22
        # and dagrun reruns the failing setup step. That red predates this
        # skip; it only covers a host whose node is too old or absent.
        return []
    reason = (
        f"host node {host_node or 'missing'} < 20; Node 22 not provisioned "
        f"({provision_detail})"
    )
    for tag in setup_tags:
        print(f"validate: runtime-skip {tag}: {reason}")
    return [f"{tag}={reason}" for tag in setup_tags]


def run(
    selected: frozenset[str],
    components: frozenset[str],
    *,
    all_contract: bool,
    coverage_dir: Path | None = None,
    timing_dir: Path | None = None,
    host: Mapping[str, str] | None = None,
    keep_going: bool = False,
    gate_exclusive_phases: tuple[list[str], list[str]] | None = None,
    pytest_root: Path | None = None,
    failed_out: list[list[dict[str, object]] | None] | None = None,
    no_result_out: list[str] | None = None,
) -> int:
    """Execute one flattened dagrun graph for the selected contract.

    With `coverage_dir`, every cross differential node writes its verdict record there. With
    `timing_dir`, every timing-capable runner writes its normalized per-case record there
    (see ``scripts/case_timings.py``). `host` is the validate.env settings, added to the
    graph's environment only. With `keep_going`, a failed step no longer aborts the steps
    that do not depend on it (dagrun --keep-going), so one run reports every independent
    failure. `#362 ci-failure-masking`. Steps labelled `gate-exclusive` run after the
    main phase, one at a time under one fresh `gate.py --exclusive` admission, so no
    other gate's steps — and none of their own siblings — share the host with them —
    unless the caller opted them into the main phase (`CROSS_MAIN_PHASE_ENV`,
    #1067 cross-differential-load-aware), in which case the partition puts them in
    `main_tags` and this run is a single dagrun invocation.
    With `pytest_root`, every pytest process in the graph keeps its temp directories there
    (``pytest_temp_root``).
    """

    cpu_count = os.cpu_count() or 1
    max_cpus = os.environ.get("VALIDATE_MAX_CPUS", str(min(32, cpu_count)))
    max_steps = os.environ.get("VALIDATE_MAX_STEPS", str(min(24, cpu_count)))

    def dagrun_command(max_steps_override: str | None = None) -> list[str]:
        return [
            str(REPO_ROOT / "common" / "bin" / "dagrun"),
            "run",
            "--dag",
            str(REPO_ROOT / "validation.dag.yaml"),
            "--max-steps",
            max_steps_override or max_steps,
            "--max-cpus",
            max_cpus,
            "--planner",
            "critical-path",
            "--profile",
            # #2339: raise-only, because validation didn't ask the shared store to
            # lower caps. The graph's ceiling bounds the installed cap.
            "--zero-test-memory-raises",
        ]

    extra = os.environ.get("VALIDATE_DAGRUN_FLAGS", os.environ.get("BOX_FLAGS", ""))
    env = dict(os.environ)
    env.update(host or {})
    # #2494: every step's `python3` starts this interpreter directly, never through a launcher
    # parent that could hang the step; a no-op where python3 is the interpreter itself.
    env = private_tmp.direct_python_environment(env)
    # Scratch trees this run makes (the gitconfig home and the agentctl
    # registry below) are removed when the run ends (#1917); a failed run
    # keeps them only under AGENT_UTILS_KEEP_TEST_TMP=1, and says where.
    scratch: list[Path] = []
    scratch_done = False

    def _finish_scratch(failed: bool) -> None:
        nonlocal scratch_done
        if scratch_done:
            return
        scratch_done = True
        if failed and os.environ.get("AGENT_UTILS_KEEP_TEST_TMP") == "1":
            for path in scratch:
                print(
                    f"validate: kept test temp tree at {path} "
                    "(AGENT_UTILS_KEEP_TEST_TMP=1)",
                    file=sys.stderr,
                )
            return
        for path in scratch:
            try:
                remove_test_tree(path)
            except OSError as error:
                print(
                    f"validate: could not remove test temp tree {path}: {error}",
                    file=sys.stderr,
                )

    atexit.register(_finish_scratch, True)
    _previous_term: object = None

    def _on_term(signum: int, _frame: FrameType | None) -> None:
        _finish_scratch(True)
        raise SystemExit(128 + signum)

    try:
        _previous_term = signal.signal(signal.SIGTERM, _on_term)
    except (ValueError, OSError):
        pass  # Not the main thread: the finally below still applies.
    # Every step in the graph -- pytest shards and the Rust test harnesses
    # alike -- inherits a throwaway global git config, so no test can write
    # the operator's real ~/.gitconfig (#1474 tests-rewrite-global-gitconfig).
    # The pytest conftest guard installs the same redirect per session and
    # fails the session if the real file's content changes. A caller-provided
    # GIT_CONFIG_GLOBAL is kept.
    if "GIT_CONFIG_GLOBAL" not in env:
        gitconfig_dir = Path(tempfile.mkdtemp(prefix="agent-utils-validate-gitconfig-"))
        scratch.append(gitconfig_dir)
        gitconfig_sentinel = gitconfig_dir / "gitconfig"
        gitconfig_sentinel.write_bytes(
            b"[user]\n\tname = Agent Utils Tests\n"
            b"\temail = agent-utils-tests@example.invalid\n"
            b"[uploadpack]\n\tallowfilter = true\n"
        )
        gitconfig_sentinel.chmod(0o600)
        env["GIT_CONFIG_GLOBAL"] = str(gitconfig_sentinel)
    env.setdefault("GIT_CONFIG_NOSYSTEM", "1")
    # Tests must never resolve the live harness registry (#1499
    # tests-touch-live-registry): default agentctl to a per-run scratch
    # with auto-migrate off, unless the caller already chose a registry.
    if "AGENTCTL_REGISTRY" not in env:
        registry_base = Path(tempfile.mkdtemp(prefix="agent-utils-validate-agentctl-"))
        scratch.append(registry_base)
        env["AGENTCTL_REGISTRY"] = str(registry_base / "registry")
    env.setdefault("AGENTCTL_LAYOUT_AUTO_MIGRATE", "0")
    if coverage_dir is not None:
        env[CROSS_COVERAGE_ENV] = str(coverage_dir)
    if pytest_root is not None:
        env[PYTEST_TEMPROOT_ENV] = str(pytest_root)
    if timing_dir is not None:
        env[case_timings.TIMING_DIR_ENV] = str(timing_dir)
        # An ambient nested marker would classify the whole run as an
        # alternate-environment rerun and empty the primary report.
        env.pop(case_timings.TIMING_NESTED_ENV, None)
    # #2207: dagrun reports its NO_RESULT steps into this file (both phases
    # share it; each phase's report is read and cleared before the next).
    no_result_dir = Path(tempfile.mkdtemp(prefix="agent-utils-validate-no-result-"))
    scratch.append(no_result_dir)
    no_result_path = no_result_dir / "no-result-steps.txt"
    env[DAGRUN_NO_RESULT_FILE_ENV] = str(no_result_path)
    failed_path = no_result_dir / "failed-steps.json"
    env[DAGRUN_FAILED_FILE_ENV] = str(failed_path)
    env["AGENT_UTILS_INSIDE_VALIDATE"] = "1"
    no_result_steps: list[str] = []

    # `main` computes the phase split from the canonical graph and passes it
    # in; without it (direct callers, the graph-contract tests) the run is
    # the historical single dagrun invocation. "Phases given" must stay
    # distinguishable from "no phases": in the main-phase position the
    # exclusive list is empty by design, and falling back to `--labels`
    # would silently skip force-added differentials that carry no
    # `validation-cross` label while the caller still expects their
    # coverage records (#1067 cross-differential-load-aware).
    if gate_exclusive_phases is not None:
        phases_given = True
        main_tags, exclusive_tags = gate_exclusive_phases
    else:
        phases_given = False
        main_tags, exclusive_tags = [], []
    result = 0
    if exclusive_tags:
        # Steps labelled gate-exclusive run afterwards, one at a time under
        # ONE fresh exclusive gate admission (see partition_gate_exclusive):
        # one queue slot per gate, nothing from any other gate beside them.
        print(
            f"\nvalidate: {len(exclusive_tags)} gate-exclusive step(s) run alone "
            f"after the main phase, one at a time under one admission: {', '.join(exclusive_tags)}",
            flush=True,
        )
    node_skips = _node22_runtime_skips(set(main_tags) | set(exclusive_tags), env)
    if main_tags or not exclusive_tags:
        command = dagrun_command()
        if exclusive_tags or (phases_given and main_tags):
            command.extend(("--selected", ",".join(main_tags)))
        elif not all_contract:
            labels = {GROUP_LABELS[group] for group in selected}
            labels.update(f"component-{name}" for name in components)
            command.extend(("--labels", ",".join(sorted(labels))))
        for skip in node_skips:
            if skip.split("=", 1)[0] in main_tags:
                command.extend(("--skip", skip))
        if keep_going:
            command.append("--keep-going")
        command.extend(shlex.split(extra))
        print(f"\n=== flattened validation DAG ({len(command)} argv entries) ===", flush=True)
        done = subprocess.run(command, cwd=REPO_ROOT, check=False, env=env)
        result = done.returncode
        no_result_steps.extend(_read_no_result_steps(no_result_path))
        if failed_out is not None:
            failed_out.append(_read_failed_steps(failed_path))
    exclusive_ran = False
    if exclusive_tags and (result == 0 or keep_going):
        exclusive_ran = True
        # gate.py releases this run's own admission slot before queueing
        # (the parent is blocked here), then these steps run under the one
        # exclusive admission: no other gate's steps share the host while
        # they run. One admission per gate, however many steps it has.
        # --max-steps 1 keeps the steps serial inside the admission: run
        # together, the five still diverged (a verified-idle-composer probe
        # timed out beside its siblings), so alone means alone.
        command = [
            sys.executable,
            str(Path(__file__).with_name("gate.py")),
            "--exclusive",
            "--",
            *dagrun_command(max_steps_override="1"),
            "--selected",
            ",".join(exclusive_tags),
        ]
        for skip in node_skips:
            if skip.split("=", 1)[0] in exclusive_tags:
                command.extend(("--skip", skip))
        if keep_going:
            command.append("--keep-going")
        command.extend(shlex.split(extra))
        print(
            f"\n=== gate-exclusive phase ({len(exclusive_tags)} step(s), one admission, serial) ===",
            flush=True,
        )
        # This run deliberately selected these steps (the disabled five
        # only reach here via --cross-differentials): mark the phase so
        # gate.py never reaps it as stale (#1249).
        phase_env = {**env, CROSS_DIFFERENTIALS_ENV: "1"}
        done = subprocess.run(command, cwd=REPO_ROOT, check=False, env=phase_env)
        if done.returncode != 0 and result == 0:
            result = done.returncode
        no_result_steps.extend(_read_no_result_steps(no_result_path))
        if failed_out is not None:
            failed_out.append(_read_failed_steps(failed_path))
    if exclusive_tags and not exclusive_ran and failed_out is not None:
        # Only a phase that never started strands its steps. One that ran
        # and failed already reported what failed and what that stranded,
        # and naming the whole phase again put the red in both lists.
        failed_out.append([{"tag": "", "not_launched": sorted(exclusive_tags)}])
    if no_result_out is not None:
        no_result_out.extend(no_result_steps)
    if no_result_steps and result == 0:
        # A runner that reports NO_RESULT steps must never leave validate
        # reading OK over unmeasured steps, even if it exited 0 (#2207).
        result = 3
    if result == 3:
        names = ", ".join(no_result_steps) if no_result_steps else "names unavailable"
        verdict = f"validate: PARTIAL (incomplete: {names})"
        announce_partial(
            verdict,
            [f"dagrun no-result step: {tag}" for tag in no_result_steps],
            os.environ,
        )
        print(f"\n{verdict}", flush=True)
    elif result != 0:
        print("\nvalidate: FAILED in flattened validation DAG", file=sys.stderr)
    _finish_scratch(result != 0)
    if _previous_term is not None:
        try:
            signal.signal(signal.SIGTERM, _previous_term)  # type: ignore[arg-type]
        except (ValueError, OSError):
            pass
    return result


def _restore_owner_access(path: Path) -> None:
    """Make a test-written tree removable without following its symlinks."""
    if path.is_symlink() or not path.exists():
        return
    path.chmod(path.stat().st_mode | stat.S_IRWXU)
    if path.is_dir():
        for child in path.iterdir():
            _restore_owner_access(child)


def remove_test_tree(path: Path) -> None:
    """Remove a tree tests wrote, including parts a permissions test made read-only."""
    if not path.exists():
        return
    try:
        shutil.rmtree(path)
    except OSError:
        _restore_owner_access(path)
        shutil.rmtree(path)


def sweep_stale_pytest_roots(now: float | None = None) -> list[Path]:
    """Remove the pytest temp roots killed runs left behind; returns what was removed.

    A root is stale once it is this user's, has stood untouched for
    ``STALE_PYTEST_ROOT_SECONDS``, and the process its name records is gone. A live run's
    root is never touched, whatever its age.
    """
    moment = time.time() if now is None else now
    removed: list[Path] = []
    for path in sorted(Path(tempfile.gettempdir()).glob(f"{PYTEST_ROOT_PREFIX}*")):
        try:
            metadata = path.lstat()
        except OSError:
            continue
        if (
            not stat.S_ISDIR(metadata.st_mode)
            or metadata.st_uid != os.getuid()
            or moment - metadata.st_mtime < STALE_PYTEST_ROOT_SECONDS
        ):
            continue
        owner = path.name[len(PYTEST_ROOT_PREFIX):].split("-", 1)[0]
        if owner.isdigit() and Path("/proc", owner).exists():
            continue
        try:
            remove_test_tree(path)
        except OSError as error:
            print(f"validate: could not remove stale pytest root {path}: {error}", file=sys.stderr)
            continue
        removed.append(path)
    return removed


@contextlib.contextmanager
def pytest_temp_root() -> Iterator[Path]:
    """A private root for one run's pytest temp directories, removed when the run ends.

    `#941 gate-pytest-basetemp-leak`. Every pytest process of the run, shards and nested
    sessions alike, numbers its basetemp under ``ROOT/pytest-of-USER`` (pytest's numbering
    and locking keep concurrent processes apart), so no run numbers, prunes or deletes
    another's. The root goes when the run ends, passed or failed, including directories a
    test made read-only. A SIGTERM ends the run through the same cleanup; a root that a
    harder kill left behind is removed by a later run once it is stale.
    """
    sweep_stale_pytest_roots()
    root = Path(tempfile.mkdtemp(prefix=f"{PYTEST_ROOT_PREFIX}{os.getpid()}-"))

    def terminate(signum: int, _frame: FrameType | None) -> None:
        raise SystemExit(128 + signum)

    previous = signal.signal(signal.SIGTERM, terminate)
    try:
        yield root
    finally:
        signal.signal(signal.SIGTERM, previous)
        try:
            remove_test_tree(root)
        except OSError as error:
            print(f"validate: could not remove pytest root {root}: {error}", file=sys.stderr)


def parse_groups(value: str) -> frozenset[str]:
    """Parse explicit validation groups, refusing empty or unknown names."""
    groups = [group.strip() for group in value.split(",")]
    unknown = sorted({group for group in groups if group not in ALL_GROUPS})
    if not groups or "" in groups or unknown:
        raise SystemExit(
            "validate: --groups needs comma-separated known groups "
            f"({', '.join(GROUPS)}); unknown: {', '.join(unknown) or 'empty'}"
        )
    return frozenset(groups)


def explicit_group_steps(
    steps: dict[str, dict[str, object]], selected: frozenset[str], chosen: set[str]
) -> set[str]:
    """Add component-only cross steps to an explicit cross group.

    Path selection deliberately selects those differentials by component.
    An explicit nightly cross job owns the whole cross group, so it must not
    lose them merely because they carry no validation-cross label.
    """
    chosen = set(chosen)
    if CROSS in selected:
        chosen |= {tag for tag in steps if tag.startswith("cross.")}
    return _close_over_deps(steps, chosen)

def report(
    selected: frozenset[str],
    because: dict[str, str],
    components: frozenset[str],
    component_because: dict[str, str],
    paths: list[str],
    chosen_groups: set[str] | None = None,
) -> None:
    print(f"validate: {len(paths)} changed path(s)")
    for group in sorted(ALL_GROUPS):
        if group in selected:
            print(f"  RUN   {group:<11} — {WHY[group]} [{because.get(group, '?')}]")
        elif components or group in (chosen_groups or set()):
            print(
                f"  narrow {group:<11} — no all-component sweep; matching component nodes "
                "may still run below"
            )
        else:
            print(f"  skip  {group:<11} — nothing changed that it can observe")
    for component in sorted(components):
        print(
            f"  RUN   component:{component:<20} — owned tool and reverse-dependency checks "
            f"[{component_because.get(component, '?')}]"
        )
    if selected <= ALWAYS and not components and not ((chosen_groups or set()) - ALWAYS):
        print("  (nothing selected by path: every changed path is prose or configuration)")


def selected_graph(
    selected: frozenset[str],
    components: frozenset[str],
    *,
    all_contract: bool,
    graph_root: Path = REPO_ROOT,
) -> tuple[dict[str, dict[str, object]], set[str]]:
    """Load the canonical graph with the public loader and select what `run` would run.

    Returns every step by tag, in graph order, and the tags selected by the same labels `run`
    passes to dagrun, closed over dependencies.
    """

    completed = subprocess.run(
        (
            str(REPO_ROOT / "common" / "bin" / "dagrun"),
            "json",
            "--dag",
            str(graph_root / "validation.dag.yaml"),
        ),
        cwd=graph_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if completed.returncode != 0:
        raise SystemExit(f"validate: cannot load canonical DAG:\n{completed.stderr.strip()}")
    raw_value: object = json.loads(completed.stdout)
    if not isinstance(raw_value, dict) or not isinstance(raw_value.get("steps"), list):
        raise SystemExit("validate: canonical DAG JSON has no steps list")
    steps: dict[str, dict[str, object]] = {}
    for index, value in enumerate(raw_value["steps"]):
        if not isinstance(value, dict):
            raise SystemExit(f"validate: canonical DAG step {index} is not an object")
        record: dict[str, object] = {}
        for key, item in value.items():
            if not isinstance(key, str):
                raise SystemExit(f"validate: canonical DAG step {index} has a non-string key")
            record[key] = item
        group, job = record.get("group"), record.get("job")
        if not isinstance(group, str) or not isinstance(job, str):
            raise SystemExit(f"validate: canonical DAG step {index} has no string group/job")
        steps[f"{group}.{job}"] = record

    chosen = set(steps)
    if not all_contract:
        labels = {GROUP_LABELS[group] for group in selected} | {
            f"component-{component}" for component in components
        }
        chosen = set()
        for tag, step in steps.items():
            raw_labels = step.get("labels")
            if not isinstance(raw_labels, list) or not all(
                isinstance(label, str) for label in raw_labels
            ):
                raise SystemExit(f"validate: canonical DAG step {tag} has invalid labels")
            if labels.intersection(label for label in raw_labels if isinstance(label, str)):
                chosen.add(tag)
        matched = {
            label for step in steps.values()
            for label in (step.get("labels") or [])  # type: ignore[attr-defined]
            if isinstance(label, str)
        }
        missing = sorted(labels - matched)
        if missing:
            raise SystemExit(
                "validate: the graph has no step for selected label(s) "
                f"{', '.join(missing)}; refusing a plan that would drop them silently")
        pending = list(chosen)
        while pending:
            tag = pending.pop()
            raw_deps = steps[tag].get("deps")
            if not isinstance(raw_deps, list) or not all(
                isinstance(dep, str) for dep in raw_deps
            ):
                raise SystemExit(f"validate: canonical DAG step {tag} has invalid dependencies")
            for dependency in (dep for dep in raw_deps if isinstance(dep, str)):
                if dependency not in steps:
                    raise SystemExit(
                        f"validate: canonical DAG step {tag} names missing dependency {dependency}"
                    )
                if dependency not in chosen:
                    chosen.add(dependency)
                    pending.append(dependency)
    return steps, chosen


def selected_cross_nodes(
    selected: frozenset[str],
    components: frozenset[str],
    *,
    all_contract: bool,
    chosen_tags: set[str] | None = None,
    steps: dict[str, dict[str, object]] | None = None,
) -> list[str]:
    """Tags of the selected nodes that run ``cross/differential.py``, in graph order.

    Each of them writes a coverage record when it reaches a verdict, so after a passing run a
    missing record means that node's coverage cannot be confirmed. `chosen_tags`
    overrides the graph selection when the caller has already applied the
    gate-exclusive phase split, so the expectation names exactly the nodes
    that will run.
    """

    if steps is None:
        steps, chosen = selected_graph(selected, components, all_contract=all_contract)
    else:
        chosen = set(steps)
    if chosen_tags is not None:
        chosen = set(chosen_tags)
    return [
        tag
        for tag, step in steps.items()
        if tag in chosen
        and isinstance(command := step.get("cmd"), str)
        and "cross/differential.py" in command
    ]


def selected_timing_gates(
    selected: frozenset[str],
    components: frozenset[str],
    *,
    all_contract: bool,
    chosen_tags: set[str] | None = None,
    steps: dict[str, dict[str, object]] | None = None,
) -> list[str]:
    """Tags of the selected timing-capable nodes, in graph order.

    Each of them emits a normalized per-case record when it runs, so after a
    passing run a missing record means that gate's cases cannot be confirmed.
    `chosen_tags` overrides the graph selection when the caller has already
    applied the gate-exclusive phase split.
    """

    if steps is None:
        steps, chosen = selected_graph(selected, components, all_contract=all_contract)
    else:
        chosen = set(steps)
    if chosen_tags is not None:
        chosen = set(chosen_tags)
    return [
        tag
        for tag, step in steps.items()
        if tag in chosen
        and isinstance(command := step.get("cmd"), str)
        and _is_timing_gate(command)
    ]


def report_selected_graph(
    selected: frozenset[str],
    components: frozenset[str],
    *,
    all_contract: bool,
    chosen_tags: set[str] | None = None,
    steps: dict[str, dict[str, object]] | None = None,
) -> None:
    """Print the exact flattened nodes and resources selected by the public graph loader.

    CI consumes the ``NEED resource:*`` lines when provisioning optional runtimes. Deriving them
    from the selected graph prevents a component label from activating (for example) a browser
    gate while a second, coarser group-name heuristic incorrectly skips browser installation.
    `chosen_tags` overrides the graph selection when the caller has already
    applied the gate-exclusive phase split, so the plan names exactly the
    nodes that will run.
    """

    if steps is None:
        steps, chosen = selected_graph(selected, components, all_contract=all_contract)
    else:
        chosen = set(steps)
    if chosen_tags is not None:
        chosen = set(chosen_tags)
    resources = sorted(
        {
            resource
            for tag in chosen
            for resource, amount in _step_resources(steps[tag]).items()
            if amount > 0
        }
    )
    for resource in resources:
        print(f"  NEED  resource:{resource}")
    for tag in steps:
        if tag in chosen:
            print(f"  STEP  {tag}")


def _step_resources(step: dict[str, object]) -> dict[str, int]:
    """Return one canonical JSON step's checked resource demand."""

    hint = step.get("hint")
    if not isinstance(hint, dict):
        raise SystemExit("validate: canonical DAG step has no hint object")
    raw_resources = hint.get("resources")
    if not isinstance(raw_resources, dict):
        raise SystemExit("validate: canonical DAG step has no resources object")
    resources: dict[str, int] = {}
    for key, value in raw_resources.items():
        if not isinstance(key, str) or not isinstance(value, int) or isinstance(value, bool):
            raise SystemExit("validate: canonical DAG step has an invalid resource demand")
        resources[key] = value
    return resources


EVIDENCE_PLAN_SCHEMA = "agent-utils-validate-plan/v1"
EVIDENCE_RECORDS_SCHEMA = "agent-utils-validate-records/v1"
EVIDENCE_CROSS_DIR = "cross-coverage"
EVIDENCE_TIMING_DIR = "case-timings"
_EVIDENCE_IDENTITY: tuple[str | None, bool | None] = (None, None)


def _evidence_identity() -> tuple[str | None, bool | None]:
    """Head and dirtiness together; git refusing either records None."""
    head = subprocess.run(("git", "rev-parse", "HEAD"), cwd=REPO_ROOT,
                          capture_output=True, text=True, check=False)
    sha = head.stdout.strip()
    return (sha if head.returncode == 0 and re.fullmatch(r"[0-9a-f]{40}", sha) else None,
            _dirty_or_none())


def _evidence_dir(raw: str) -> Path:
    """The caller-owned evidence directory, refused when it can't be one (#3143).

    It lives outside the checkout, because records written inside it would
    move the working tree the run is measuring. It is new or empty, because
    a second run's records beside a first run's plan is evidence about
    neither. Nothing is created here; a run refused earlier leaves no
    directory behind."""
    root = Path(raw).expanduser().resolve()
    if root == REPO_ROOT.resolve() or root.is_relative_to(REPO_ROOT.resolve()):
        raise ValueError(
            f"--evidence-dir {root} is inside the checkout; records there would "
            "move the tree the run measures"
        )
    if root.exists() and (not root.is_dir() or any(root.iterdir())):
        raise ValueError(f"--evidence-dir {root} exists and is not an empty directory")
    return root


def _write_json_atomic(path: Path, value: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    temporary.write_text(
        json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(temporary, path)


def _dropped_steps(
    steps: dict[str, dict[str, object]],
    *,
    before_disabled: set[str],
    disabled_labelled: Sequence[str],
    after_disabled: set[str],
    before_partition: set[str],
    final: set[str],
    differentials_enabled: bool,
) -> list[dict[str, object]]:
    """Every chosen step the plan won't run, in graph order, with the reason.

    The human plan names the labelled steps and leaves the dependents they
    took with them implicit. A reader comparing two plans can't afford
    that implication, so the cascade gets its own reason."""
    reasons: dict[str, str] = {}
    for tag in disabled_labelled:
        reasons[tag] = "disabled-optin"
    for tag in before_disabled - after_disabled - set(disabled_labelled):
        reasons[tag] = "dependent-of-disabled-step"
    for tag in before_partition - final:
        raw = steps[tag].get("labels")
        labels = {x for x in raw if isinstance(x, str)} if isinstance(raw, list) else set()
        if GATE_EXCLUSIVE_LABEL not in labels:
            reasons[tag] = "dependent-of-dropped-cross-step"
        elif not differentials_enabled:
            reasons[tag] = "cross-differentials-disabled"
        else:
            reasons[tag] = "cross-filtered"
    return [{"step": tag, "reason": reasons[tag]} for tag in steps if tag in reasons]


def _cross_tools(steps: dict[str, dict[str, object]], tags: Sequence[str]) -> dict[str, list[str]]:
    return {tag: sorted({t for t in re.findall(r"--tool ([a-z-]+)", str(steps[tag].get("cmd", "")))
                         if t != "all"} or set(CROSS_TOOLS))
            for tag in tags if tag in steps}


def _structured_plan(
    *,
    mode: str,
    base: str,
    changed: list[str] | None,
    options: dict[str, object],
    selected: frozenset[str],
    because: dict[str, str],
    components: frozenset[str],
    component_because: dict[str, str],
    all_contract: bool,
    steps: dict[str, dict[str, object]],
    phases: tuple[list[str], list[str]],
    dropped: list[dict[str, object]],
    cross: dict[str, object],
    expected_cross: list[str],
    expected_timing: list[str],
) -> dict[str, object]:
    """The plan `--list` prints, as JSON validate.py itself owns (#3143).

    One graph snapshot feeds the phases, the dropped steps and the record
    expectations, so the plan can't describe a selection the run then
    reloads differently. `changed_paths` is null when the selection didn't
    read the paths, which isn't the same as reading none. Runtime skips
    aren't here: nobody knows them until the graph runs, and a plan that
    guessed would be worse than one that says what it selected."""
    chosen_tags = set(phases[0]) | set(phases[1])
    chosen_groups = _groups_of_steps(steps, chosen_tags)
    groups: list[dict[str, object]] = []
    for group in GROUPS:
        if group in selected:
            state, reason = "run", WHY[group]
        elif components or group in chosen_groups:
            state = "narrow"
            reason = "no all-component sweep; matching component nodes may still run"
        else:
            state, reason = "skip", "nothing changed that it can observe"
        groups.append({
            "name": group,
            "state": state,
            "reason": reason,
            "because": because.get(group),
        })
    chosen = set(phases[0]) | set(phases[1])

    def deps(tag: str) -> list[str]:
        raw = steps[tag].get("deps")
        return [x for x in raw if isinstance(x, str)] if isinstance(raw, list) else []

    return {
        "schema": EVIDENCE_PLAN_SCHEMA,
        "mode": mode,
        "base": base,
        "changed_paths": changed,
        "all_contract": all_contract,
        "options": options,
        "groups": groups,
        "components": [
            {"name": name, "because": component_because.get(name)}
            for name in sorted(components)
        ],
        "cross": cross,
        "phases": {"main": list(phases[0]), "gate_exclusive": list(phases[1])},
        # Edges and declared data from the same snapshot (#3185), so a
        # replay or partitioner doesn't reload a graph that may have moved.
        "graph": {
            tag: {
                "after": sorted(dep for dep in deps(tag) if dep in chosen),
                "resources": _step_resources(steps[tag]),
                "publishes": steps[tag].get("publishes") or [],
                "artifact_deps": steps[tag].get("artifact_deps") or [],
                "write_domains": steps[tag].get("write_domains") or [],
                "unchosen_after": sorted(dep for dep in deps(tag) if dep not in chosen),
            } for tag in sorted(chosen)},
        "dropped_steps": dropped,
        "expected_cross_nodes": expected_cross,
        # Which tools each node runs, from the same command snapshot, so a
        # later reader can attribute records instead of trusting names.
        "expected_cross_tools": _cross_tools(steps, expected_cross),
        "cross_only_kind_nodes": [tag for tag in expected_cross if tag in steps
                                  and "--only-kind" in str(steps[tag].get("cmd", ""))],
        "expected_timing_gates": expected_timing,
        "resources": sorted({
            resource
            for tag in chosen
            for resource, amount in _step_resources(steps[tag]).items()
            if amount > 0
        }),
    }


def _evidence_inventory(root: Path) -> list[dict[str, object]]:
    """The raw record files, hashed where they're regular files.

    A symlink is named and never followed: a step could point one at
    anything the run could read, and the inventory mustn't bless it."""
    files: list[dict[str, object]] = []
    for sub in (EVIDENCE_CROSS_DIR, EVIDENCE_TIMING_DIR):
        directory = root / sub
        if not directory.is_dir():
            continue
        for path in sorted(directory.rglob("*")):
            relative = path.relative_to(root).as_posix()
            if path.is_symlink():
                files.append({"path": relative, "symlink": True})
            elif path.is_file():
                digest = hashlib.sha256()
                size = 0
                with path.open("rb") as handle:
                    for chunk in iter(lambda: handle.read(1 << 20), b""):
                        digest.update(chunk)
                        size += len(chunk)
                files.append({
                    "path": relative,
                    "bytes": size,
                    "sha256": digest.hexdigest(),
                })
    return files


def _dirty_or_none() -> bool | None:
    r=subprocess.run(("git","status","--porcelain"),cwd=REPO_ROOT,capture_output=True,text=True,check=False)
    return bool(r.stdout.strip()) if r.returncode==0 else None


def _write_evidence_records(
    root: Path,
    *,
    verdict: str,
    exit_code: int,
    dag_exit_code: int,
    expected_cross: list[str],
    coverage: CrossCoverage,
    expected_timing: list[str],
    timing_lines: list[str],
    timing_problems: list[str],
    timing_missing: list[str],
    failed: list[dict[str, object]] | None = None,
    failed_reported: bool = False,
    no_result: list[str] | None = None,
) -> None:
    """Close the handover: what the records show, and exactly which files.

    The raw records stay beside this file unchanged. The summary is what
    validate.py printed, kept structured so a later reader doesn't have
    to scrape the transcript to learn what was missing."""
    _write_json_atomic(root / "records.json", {
        "schema": EVIDENCE_RECORDS_SCHEMA,
        "commit": _EVIDENCE_IDENTITY[0],
        # Start identity, confirmed at the end: a head that moved, or a
        # tree that changed dirtiness, isn't the tree that was measured.
        "dirty": (_EVIDENCE_IDENTITY[1] if _evidence_identity() == _EVIDENCE_IDENTITY
                  and _EVIDENCE_IDENTITY[0] is not None else None),
        "verdict": verdict,
        "exit_code": exit_code,
        "dag_exit_code": dag_exit_code,
        "failed_steps": (sorted(str(x["tag"]) for x in failed or [] if x.get("tag"))
                         if failed_reported else None),
        "failed": ([x for x in failed if x.get("tag")] if failed else [])
        if failed_reported else None,
        # A failure beats incompleteness for the exit code, so without
        # this a mixed lane hides its unmeasured steps (#3244).
        "no_result_steps": sorted(no_result or []),
        "not_launched": sorted({
            x for entry in failed or []
            for x in (entry["not_launched"] if isinstance(entry.get("not_launched"), list) else [])  # type: ignore[attr-defined]
            if isinstance(x, str)}),
        # The reasons, not only the tags they stranded (#3244).
        "runtime_skips": [
            {"tag": tag, "reason": reason} for tag, reason in sorted({
                (str(x["tag"]), str(x["reason"])) for entry in failed or []
                for x in (entry["runtime_skips"]  # type: ignore[attr-defined]
                          if isinstance(entry.get("runtime_skips"), list) else [])
                if isinstance(x, dict) and isinstance(x.get("tag"), str)
                and isinstance(x.get("reason"), str)})],
        "cross_coverage": {
            "expected_nodes": expected_cross,
            "missing_nodes": coverage.missing,
            "skipped_checks": coverage.skipped,
            "skipped_by_kind": dict(coverage.by_kind),
            "unreadable_records": coverage.unreadable,
            "lines": coverage.lines,
            "measured_lines": list(coverage.measured),
            "problems": list(coverage.problems),
        },
        "case_timings": {
            "expected_gates": expected_timing,
            "missing_gates": timing_missing,
            "problems": timing_problems,
            "lines": timing_lines,
        },
        "files": _evidence_inventory(root),
    })


def self_test() -> int:
    """Check mapping and rename semantics offline, without running the build."""
    failures: list[str] = []
    manifest = load_manifest()

    synthetic_steps: dict[str, dict[str, object]] = {
        "cross.solo": {"labels": [GATE_EXCLUSIVE_LABEL], "deps": []},
        "cross.dependent": {"labels": [], "deps": ["cross.solo"]},
        "cross.plain": {"labels": [], "deps": []},
    }
    main_tags, exclusive_tags = partition_gate_exclusive(
        synthetic_steps,
        {"cross.solo", "cross.dependent", "cross.plain"},
        exclusive_phase=True,
        differentials_enabled=True,
    )
    if main_tags != ["cross.plain"] or exclusive_tags != ["cross.solo", "cross.dependent"]:
        failures.append(
            "gate-exclusive partition: a dependent of an exclusive step must "
            f"join the exclusive phase; got main={main_tags} exclusive={exclusive_tags}"
        )

    main_tags, exclusive_tags = partition_gate_exclusive(
        synthetic_steps,
        {"cross.solo", "cross.dependent", "cross.plain"},
        exclusive_phase=False,
        differentials_enabled=True,
    )
    if main_tags != ["cross.solo", "cross.dependent", "cross.plain"] or exclusive_tags != []:
        failures.append(
            "gate-exclusive partition (main-phase position, #1067): every kept "
            "step must run in the main phase in graph order; got "
            f"main={main_tags} exclusive={exclusive_tags}"
        )

    scoped_steps: dict[str, dict[str, object]] = {
        "cross.mine": {"labels": [GATE_EXCLUSIVE_LABEL, "component-agentctl"], "deps": []},
        "cross.theirs": {"labels": [GATE_EXCLUSIVE_LABEL, "component-herdr-run"], "deps": []},
        "cross.plain": {"labels": [], "deps": []},
        "cross.blocked": {"labels": [], "deps": ["cross.theirs"]},
    }
    scoped_main, scoped_exclusive = partition_gate_exclusive(
        scoped_steps,
        {"cross.mine", "cross.theirs", "cross.plain", "cross.blocked"},
        components=frozenset({"agentctl"}),
        exclusive_phase=True,
        differentials_enabled=True,
    )
    if scoped_main != ["cross.plain"] or scoped_exclusive != ["cross.mine"]:
        failures.append(
            "gate-exclusive partition: a step whose component was not selected "
            "must be dropped entirely, not run in the main phase; got "
            f"main={scoped_main} exclusive={scoped_exclusive}"
        )

    scoped_main, scoped_exclusive = partition_gate_exclusive(
        scoped_steps,
        {"cross.mine", "cross.theirs", "cross.plain", "cross.blocked"},
        components=frozenset({"agentctl"}),
        exclusive_phase=False,
        differentials_enabled=True,
    )
    if scoped_main != ["cross.mine", "cross.plain"] or scoped_exclusive != []:
        failures.append(
            "gate-exclusive partition (main-phase position, #1067): selection "
            "must not change with the phase — a step whose component was not "
            "selected, and its dependents, must still run nowhere; got "
            f"main={scoped_main} exclusive={scoped_exclusive}"
        )

    # #1249: disabled by default — no keep_all, component, or phase
    # selection runs a labelled step or its dependent; exclusive is empty.
    disabled_partitions = [
        partition_gate_exclusive(
            synthetic_steps, {"cross.solo", "cross.dependent", "cross.plain"},
            exclusive_phase=True,
        ),
        partition_gate_exclusive(
            synthetic_steps, {"cross.solo", "cross.dependent", "cross.plain"},
            exclusive_phase=False,
        ),
        partition_gate_exclusive(
            synthetic_steps, {"cross.solo", "cross.dependent", "cross.plain"},
            exclusive_phase=True, keep_all=True,
        ),
        partition_gate_exclusive(
            synthetic_steps, {"cross.solo", "cross.dependent", "cross.plain"},
            exclusive_phase=True, keep_all=True,
            components=frozenset({"agentctl", "herdr-run"}),
        ),
    ]
    for off_main, off_exclusive in disabled_partitions:
        if off_main != ["cross.plain"] or off_exclusive != []:
            failures.append(
                "cross differentials disabled by default (#1249): labelled "
                "steps and their dependents must run nowhere and the "
                f"exclusive phase must be empty; got main={off_main} "
                f"exclusive={off_exclusive}"
            )

    # #1250/#1252: steps labelled disabled-optin (and their dependents)
    # run nowhere by default; the opt-in restores them unchanged. Their
    # own dependencies (shared setup) stay selected either way.
    timing_steps: dict[str, dict[str, object]] = {
        "timing.setup": {"labels": [], "deps": []},
        "timing.solo": {"labels": [DISABLED_OPTIN_LABEL], "deps": ["timing.setup"]},
        "timing.dependent": {"labels": [], "deps": ["timing.solo"]},
        "timing.plain": {"labels": [], "deps": ["timing.setup"]},
    }
    timing_chosen = {"timing.setup", "timing.solo", "timing.dependent", "timing.plain"}
    kept_off, skipped_off = drop_disabled_optin(timing_steps, timing_chosen)
    if kept_off != {"timing.setup", "timing.plain"} or skipped_off != ["timing.solo"]:
        failures.append(
            "disabled-optin by default (#1250/#1252): labelled steps and "
            "their dependents must be dropped and named, shared setup kept; "
            f"got kept={sorted(kept_off)} skipped={skipped_off}"
        )
    kept_on, skipped_on = drop_disabled_optin(
        timing_steps, timing_chosen, include_disabled=True
    )
    if kept_on != timing_chosen or skipped_on != []:
        failures.append(
            "disabled-optin opt-in (#1250/#1252): --include-disabled must "
            f"restore every step; got kept={sorted(kept_on)} skipped={skipped_on}"
        )
    if include_disabled_steps({INCLUDE_DISABLED_ENV: "1"}) is not True or (
        include_disabled_steps({}) is not False
    ) or include_disabled_steps({INCLUDE_DISABLED_ENV: "0"}) is not False:
        failures.append(
            "disabled-optin switch (#1250/#1252): only "
            f"{INCLUDE_DISABLED_ENV}=1 may opt in"
        )

    if cross_in_main_phase({CROSS_MAIN_PHASE_ENV: "1"}) is not True or (
        cross_in_main_phase({}) is not False
    ) or cross_in_main_phase({CROSS_MAIN_PHASE_ENV: "0"}) is not False:
        failures.append(
            "gate-exclusive switch (#1067): only "
            f"{CROSS_MAIN_PHASE_ENV}=1 may opt into the main phase"
        )

    for shared_paths, want_shared in (
        (["cross/dagrun/cli.py"], False),
        (["cross/dagrun/cli.py", "rs/Cargo.toml"], True),
        (["cross/differential.py"], True),
        (["rs/Cargo.toml"], True),
        (["examples/demo.py"], False),
    ):
        shared_selected, _, _, _ = selection_for(shared_paths, manifest=manifest)
        if _cross_shared_trigger(shared_paths, shared_selected) != want_shared:
            failures.append(
                "gate-exclusive selection: shared cross inputs must keep every "
                f"differential while another tool's cross files must not; paths={shared_paths}"
            )

    def expect(
        paths: list[str], want: set[str], why: str, want_components: set[str] | None = None
    ) -> None:
        """`want` is what the PATHS select. Always-on groups are added here and checked below."""
        got, _, components, _ = selection_for(paths, manifest=manifest)
        expected = want | ALWAYS
        if set(got) != expected:
            failures.append(
                f"{why}\n    paths={paths}\n    want={sorted(expected)}\n    got ={sorted(got)}"
            )
        expected_components = want_components or set()
        if set(components) != expected_components:
            failures.append(
                f"{why} (components)\n    paths={paths}\n"
                f"    want={sorted(expected_components)}\n    got ={sorted(components)}"
            )

    expect(["vibe-talk/src/ops.rs"], {VIBE_TALK}, "a vibe-talk change must not drag in the workspace contract")
    expect([".dockerignore"], {VIBE_TALK}, "the root container-context filter belongs to the vibe-talk image build")
    expect(["vibe-talk/web/voice.js", "vibe-talk/src/ops.rs"], {VIBE_TALK, VIBE_TALK_PAGE}, "a page file plus vibe-talk source selects both groups")
    expect(["vibe-talk/web/src/present/card.js"], {VIBE_TALK_PAGE}, "a page-only change selects the page group, not the operator and formatting checks")
    expect(["vibe-talk/web/voice.js", "rs/tick-hub/src/lib.rs"], {VIBE_TALK_PAGE, RUST}, "a cross-area change is the union of both areas", {"tick-hub"})
    expect(
        ["vibe-talk/scripts/smoke-agent.py"],
        {VIBE_TALK},
        "vibe-talk's own gate type-checks its Python without selecting unrelated workspaces",
    )
    expect(
        ["rs/tick-hub/src/lib.rs"],
        {RUST},
        "a Rust tool change needs its static gate and component closure",
        {"tick-hub"},
    )
    expect(
        ["py/dagrun/sizing.py"],
        {PYTHON},
        "a Python tool change needs its static gate and reverse dependencies",
        {"dagrun", "experiment-runner"},
    )
    expect(
        ["rs/testrun-core/src/proccpu.rs"],
        {RUST},
        "the library dagrun re-exports re-tests dagrun and everything that depends on it",
        {"dagrun", "experiment-runner"},
    )
    expect(
        ["rs/agent-harness/src/lib.rs"],
        {RUST},
        "the current lock says who uses a crate: wrkviz re-tests beside agentctl, "
        "which the manifest's reverse dependencies never learned (#3054)",
        {"agentctl", "agent-teams", "wrkviz"},
    )
    expect(
        ["rs/agentctl/src/lib.rs"],
        {RUST},
        "the lock graph stays precise, so an ordinary agentctl lane doesn't pay for wrkviz",
        {"agentctl", "agent-teams"},
    )
    expect(
        ["cross/differential.py"],
        {CROSS},
        "the differential harness also selects its direct environment-regression tests",
        {"repository-infrastructure"},
    )
    expect(
        ["common/docs/herdr-run/README.template.md"],
        {DOCS},
        "embedded docs select their owning component",
        {"herdr-run"},
    )
    expect(
        ["rs/gh-paced/src/wrapper.rs"],
        {RUST},
        "the Rust-only gh-paced tool selects the Rust gate and the crate tests, not everything",
        {"gh-paced"},
    )
    expect(
        ["common/docs/gh-paced/USER_GUIDE.md"],
        {DOCS, RUST},
        "gh-paced compiles its guides into the binary, so a guide edit re-tests the crate",
        {"gh-paced"},
    )
    expect(
        ["rs/agent-usage/src/burn.rs"],
        {RUST},
        "the Rust-only agent-usage tool selects the Rust gate and the crate tests, not everything",
        {"agent-usage"},
    )
    expect(
        ["common/docs/agent-usage/USER_GUIDE.md"],
        {DOCS, RUST},
        "agent-usage compiles its guides into the binary, so a guide edit re-tests the crate",
        {"agent-usage"},
    )
    expect(
        ["rs/agent-teams/src/ledger.rs"],
        {RUST},
        "the Rust-only agent-teams tool selects the Rust gate and the crate tests, not everything",
        {"agent-teams"},
    )
    expect(
        ["common/docs/agent-teams/USER_GUIDE.md"],
        {DOCS, RUST},
        "agent-teams compiles its guides into the binary, so a guide edit re-tests the crate",
        {"agent-teams"},
    )
    expect(
        ["skills/agentctl/SKILL.md"],
        {DOCS},
        "the bundled agentctl skill selects its owning component",
        {"agentctl", "agent-teams"},
    )
    expect(
        ["skills/herdr-run/SKILL.md"],
        set(),
        "the bundled herdr-run skill selects the tests that read it",
        {"herdr-run"},
    )
    expect(
        ["skills/parallel-experiment-runner/SKILL.md"],
        set(),
        "the bundled experiment-runner skill selects the tests that read it",
        {"experiment-runner"},
    )
    expect(
        ["skills/dagrun/SKILL.md", "skills/cpuset-alloc/SKILL.md"],
        set(),
        "bundled dagrun-family skills select their owning component",
        {"dagrun", "experiment-runner"},
    )
    expect(
        ["skills/pr-landing-planner/SKILL.md", "skills/pr-landing-operations/SKILL.md"],
        set(),
        "bundled landing skills select their owning component; the merge queue builds on the planner",
        {"planner", "merge-queue"},
    )
    expect(
        ["rs/merge-queue/src/plan.rs"],
        {RUST},
        "the Rust-only merge-queue tool selects the Rust gate and the crate tests, not everything",
        {"merge-queue"},
    )
    expect(
        ["rs/change-classifier/testdata/vectors.json"],
        {RUST},
        "the shared change classifier re-tests itself and the merge queue that embeds it",
        {"change-classifier", "merge-queue"},
    )
    expect(
        ["rs/dirsize/src/lib.rs"],
        {RUST},
        "the Rust-only dirsize tool selects the Rust gate and the crate tests, not everything",
        {"dirsize"},
    )
    expect(
        ["rs/farmd/src/server.rs"],
        {RUST},
        "the Rust-only farmd tool selects the Rust gate and the crate tests, not everything",
        {"farmd"},
    )
    expect(
        ["common/docs/farmd/USER_GUIDE.md"],
        {DOCS, RUST},
        "farmd compiles its guides into the binary, so a guide edit re-tests the crate",
        {"farmd"},
    )
    expect(
        ["rs/bin/dirsize"],
        {RUST},
        "the tracked dirsize Cargo launcher selects the Rust gate and the dirsize crate tests",
        {"dirsize"},
    )
    expect(
        ["common/docs/merge-queue/USER_GUIDE.md"],
        {DOCS, RUST},
        "merge-queue compiles its guides into the binary, so a guide edit re-tests the crate",
        {"merge-queue"},
    )
    expect(
        ["skills/tick-hub/SKILL.md", "skills/wrkslots/SKILL.md", "skills/wrkviz/SKILL.md"],
        set(),
        "remaining bundled tool skills select their owning components",
        {"tick-hub", "wrkslots", "wrkviz"},
    )
    expect(["AGENTS.md"], set(), "the agent guide is embedded nowhere")
    expect(["ai_docs/note.md", "reviews/x.md"], set(), "prose selects nothing")
    expect(
        ["ai_docs/transient/audit.py", "reviews/check.py"],
        {PYTHON},
        "Python audit helpers are inputs to repository-wide strict typing",
    )
    expect(
        ["skills/new-skill/helper.py"],
        {PYTHON},
        "Python code cannot inherit a surrounding prose-only exemption",
    )
    expect(
        ["reviews/types.pyi"],
        {PYTHON},
        "Python typing stubs cannot inherit a surrounding prose-only exemption",
    )
    expect(
        ["common/docs/example.py"],
        {DOCS, PYTHON},
        "a Python file under embedded docs owes both generation and strict typing",
    )
    expect(
        ["rs/farmd/portal/auth.py"],
        {PYTHON, RUST},
        "Python beside a Rust tool owes repository-wide strict typing beside the crate gate",
        {"farmd"},
    )
    expect(
        ["rs/farmd/portal/test_portal.py", "rs/farmd/dashboard-screenshots.py"],
        {PYTHON, RUST},
        "root mypy scans every Python file under rs/, tests and scripts included",
        {"farmd"},
    )
    expect(
        ["rs/local-ci-hub/scripts/acceptance.py"],
        {PYTHON, RUST},
        "a Rust tool's Python selects typing even where no prefix rule names the tool",
        {"local-ci-hub"},
    )
    expect(
        ["rs/something_new/tool.py"],
        set(ALL_GROUPS),
        "Python in an unclassified Rust tree still selects EVERYTHING, not typing alone",
    )
    expect([".minibeads/issues/agent-utils-1.md"], set(), "issue metadata is not executable input")
    expect(
        ["README.md", "CHANGELOG.md", "RELATED_WORK.md", "common/README.md", "scripts/README.md"],
        set(),
        "repository overview documents are not packaged inputs",
    )
    expect(
        ["py/README.md"],
        {PYTHON_PACKAGES},
        "the Python package index selects only Python artifact checks",
    )
    expect(
        ["rs/README.md"],
        {RUST_PACKAGES},
        "the Rust package index selects only Rust artifact checks",
    )
    expect(
        ["LICENSE"],
        {PACKAGES},
        "the repository license is copied into every published artifact",
    )
    expect(
        ["rs/Cargo.toml", "rs/Cargo.lock"],
        {RUST, RUST_WORKSPACE_TESTS, CROSS, RUST_PACKAGES},
        "Rust workspace manifests and locks affect builds, runtime parity, and package archives",
    )
    expect(
        ["rs/bin/cargo-runner"],
        set(ALL_GROUPS),
        "the shared Rust launcher affects every tool and must select the complete portable contract",
        {"repository-infrastructure"},
    )
    expect(
        ["rustfmt.toml"],
        set(),
        "the formatting policy names its two fmt steps, not both Rust suites",
    )
    expect(
        ["py/tests/__init__.py", "py/tests/conftest.py"],
        {PYTHON, PYTHON_COMPONENT_TESTS},
        "shared pytest infrastructure selects typing and Python component tests without Rust",
    )
    expect(
        ["py/pyproject.toml"],
        {PYTHON, PYTHON_COMPONENT_TESTS, PYTEST_SHARDS},
        "shared mypy and pytest config, while packages carry their own manifests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/run_component_tests.py"],
        {PYTHON, PYTHON_COMPONENT_TESTS},
        "the component runner selects every component test without Rust",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/run_pytest_shard.py"],
        {PYTHON, PYTEST_SHARDS},
        "the sharder selects exactly its component and lifecycle consumers",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/pid_namespace_init.py"],
        {PYTHON, PYTHON_NAMESPACE_TESTS},
        "the namespace launcher selects only mapped-namespace lifecycle consumers",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_python_packages.py"],
        {PYTHON, PYTHON_PACKAGES},
        "the Python package checker selects no Rust package gates",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_rust_packages.py"],
        {PYTHON, RUST_PACKAGES},
        "the Rust package checker selects no Python package gates",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_standalone.py"],
        {PYTHON, PYTHON_PACKAGES},
        "the standalone-subset checker selects no Rust package gates",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/embed_userguides.py"],
        {DOCS, PACKAGES, PYTHON},
        "the docs generator selects docs, artifacts, typing, and its owned tests",
        {"repository-infrastructure"},
    )
    expect(
        ["py/tests/test_tickhub_cli.py"],
        {PYTHON},
        "an archived but still executed Python tick-hub test selects its component lane",
        {"tick-hub"},
    )
    expect(
        ["py/tests/test_planner_cli.py"],
        set(),
        "a frozen planner separate test is classified to its frozen suite and selects no running lane",
    )
    expect(["scripts/something_new.py"], set(ALL_GROUPS), "an unclassified script must select EVERYTHING")
    expect(["brand_new_toplevel/x"], set(ALL_GROUPS), "an unclassified top level must select EVERYTHING")
    expect(["AGENTS.md.generated"], set(ALL_GROUPS), "an exact-file exemption must not bleed into a prefix")
    expect(
        ["scripts/embed_userguides.py.backup"],
        set(ALL_GROUPS),
        "an exact script rule must not exempt a similarly named file",
    )
    expect(["ai_docs_extra/note.md"], set(ALL_GROUPS), "a directory rule must stop at its boundary")
    expect(
        ["scripts/with-node22"],
        {TIMELINE_BROWSER},
        "the pinned Node launcher is an input to the browser contract",
    )
    expect(
        ["scripts/provision-node-packages"],
        {TIMELINE_BROWSER, VIBE_TALK},
        "the npm provisioning step is an input to both suites that install packages",
    )
    expect(
        ["scripts/provision-node22"],
        {TIMELINE_BROWSER},
        "the pinned Node 22 release is an input to the browser contract",
    )
    expect(
        [".github/workflows/cross-dagrun.yml"],
        set(ALL_GROUPS),
        "the authoritative gate consumes this plan, so its edit runs every compatibility lane",
        {"repository-infrastructure"},
    )
    expect(
        [".github/workflows/nightly-all.yml"],
        set(ALL_GROUPS),
        "the nightly runs everything, so editing it proves everything",
        {"repository-infrastructure"},
    )
    for farmd_lane in ("farmd-static", "farmd-windows"):
        expect(
            [f".github/workflows/{farmd_lane}.yml"],
            {RUST},
            f"the {farmd_lane} lane builds only farmd and owes its tests, not vibe-talk",
            {"farmd", "repository-infrastructure"},
        )
    expect(
        [".github/workflows/vibe-talk.yml"],
        {VIBE_TALK},
        "the focused vibe-talk lane owes the vibe-talk suite alone",
        {"repository-infrastructure"},
    )
    expect(
        [".github/workflows/name-drift.yml"],
        set(),
        "the drift report runs a checker hygiene already runs",
        {"repository-infrastructure"},
    )
    expect(
        [".github/workflows/pages.yml"],
        set(),
        "the Pages deploy workflow runs only the website checker, which hygiene always runs",
        {"repository-infrastructure"},
    )
    expect(
        [".github/workflows/pages.yml.disabled"],
        set(ALL_GROUPS),
        "the Pages exemption names one exact file and must not bleed into other workflows",
        {"repository-infrastructure"},
    )
    expect(
        [".github/workflows/brand-new.yml", ".github/dependabot.yml"],
        set(ALL_GROUPS),
        "a workflow nobody routed, and the rest of .github/, still select EVERYTHING",
        {"repository-infrastructure"},
    )
    expect(
        ["validation/components.json"],
        set(ALL_GROUPS),
        "the manifest with no diff to judge keeps the complete contract",
        {"repository-infrastructure"},
    )
    expect(
        ["validation/rust.dag.yaml", "validation/editions.json"],
        set(ALL_GROUPS),
        "the graph fragments and their registries define the contract and stay global",
        {"repository-infrastructure"},
    )
    expect(
        ["rust-toolchain.toml"],
        set(ALL_GROUPS),
        "a toolchain pin nobody routed is unclassified and selects EVERYTHING",
    )
    expect(
        ["site/index.html", "site/style.css", "site/.nojekyll"],
        set(),
        "website files are checked by the always-on hygiene group and owe nothing else",
    )
    expect(["site.html"], set(ALL_GROUPS), "the site/ directory rule must stop at its boundary")
    expect(
        [".gitmodules", "ext/minibeads"],
        set(),
        "a submodule pin is validated in its own repository and owes only the hygiene group",
    )
    expect(
        ["ext/another-project"],
        set(ALL_GROUPS),
        "a new submodule is unclassified until it is routed on purpose",
    )
    expect(
        ["site/demos/vibe-talk/record_demo.py", "site/demos/vibe-talk/gchat_bridge_mock.py"],
        {PYTHON},
        "the website's demo recorders are inputs to repository-wide strict typing",
    )
    expect(
        [
            "site/demos/vibe-talk/README.md",
            "site/demos/vibe-talk/vibe-talk.toml.template",
            "site/demos/vibe-talk/fonts.conf",
            "site/media/vibe-talk/live-message.gif",
        ],
        set(),
        "demo prose, configuration and published clips are checked by the always-on hygiene group",
    )
    expect(
        ["py/tests/js/browser/new-benchmark.test.cjs"],
        {TIMELINE_BROWSER, PYTHON},
        "a new browser test selects both its runtime and the graph inventory guard",
        {"repository-infrastructure", "wrkviz"},
    )
    expect(
        ["vibe-talk/tests/js/new-page.test.mjs"],
        {VIBE_TALK},
        "a new vibe page suite selects the service and the graph inventory guard",
        {"repository-infrastructure"},
    )
    expect(
        ["vibe-talk/src/ops.rs", "rs/tick-hub/src/lib.rs"],
        {VIBE_TALK, RUST},
        "a change spanning two areas is the UNION, never the smaller of the two",
        {"tick-hub"},
    )
    expect(
        ["scripts/check_client_names.py"],
        {PYTHON},
        "a hygiene implementation change also runs its owned infrastructure tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_confidential_names.py"],
        {PYTHON},
        "a confidential-names guard change also runs its owned infrastructure tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_documented_defaults.py"],
        {PYTHON},
        "a documented-default implementation change also runs its owned tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_site.py"],
        {PYTHON},
        "a website-checker change runs strict typing and the infrastructure tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_issue_numbers.py"],
        {PYTHON},
        "an issue-number guard change also runs its owned infrastructure tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_issue_parse.py"],
        {PYTHON},
        "an issue-parse guard change also runs its owned infrastructure tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_signal_targets.py"],
        {PYTHON},
        "a signal-target guard change also runs its owned infrastructure tests",
        {"repository-infrastructure"},
    )
    expect(
        ["scripts/check_no_any.py"],
        {PYTHON},
        "the no-Any checker names the steps that invoke it, not their suites",
        {"repository-infrastructure"},
    )
    # #2808: generated schemas have one owner each; the always-on hygiene
    # group carries their freshness checks, and the component label carries
    # the owner (and its reverse dependencies). A new schema is unrouted.
    for schema, owners in (
        ("queue-item", {"agentctl", "agent-teams"}),
        ("tombstone", {"agentctl", "agent-teams"}),
        ("quarantine-sidecar", {"agentctl", "agent-teams"}),
        ("wrkslots-active-state", {"wrkslots"}),
        ("wrkslots-archived-state", {"wrkslots"}),
        ("wrkslots-handoff-sidecar", {"wrkslots"}),
        ("wrkslots-handoff-sidecar-v1", {"wrkslots"}),
        ("wrkviz-timeline-v3-bootstrap", {"wrkviz"}),
        ("local-ci-hub-run-v1", {"local-ci-hub"}),
    ):
        expect(
            [f"validation/schemas/{schema}.schema.json"],
            set(),
            f"the {schema} schema selects only its owner and hygiene",
            owners,
        )
    expect(
        ["validation/schemas/brand-new.schema.json"],
        set(ALL_GROUPS),
        "a new schema with no exact rule still selects EVERYTHING",
        {"repository-infrastructure"},
    )
    expect(
        ["py/dagrun/gh_resolve.py"],
        {PYTHON},
        "an exact shared file keeps its containing consumer component",
        {"dagrun", "experiment-runner", "repository-infrastructure"},
    )
    expect(
        ["common/bin/local-ci-hub"],
        set(),
        "an exact launcher selects its tool and the dispatch infrastructure",
        {"local-ci-hub", "repository-infrastructure"},
    )
    expect([], set(), "no changes selects nothing by path")

    # ALWAYS is the property the table above cannot state, because it folds it in silently.
    for paths, why in (
        ([], "no changes at all"),
        (["ai_docs/note.md"], "a prose path that selects nothing else"),
        (["AGENTS.md"], "a file mapped to the empty set"),
        (["rs/tick-hub/src/lib.rs"], "an ordinary source change"),
    ):
        got, because = groups_for(paths, manifest=manifest)
        if not ALWAYS <= set(got):
            failures.append(f"an always-on group must run for {why}: got {sorted(got)}")
        for group in ALWAYS:
            if group not in because:
                failures.append(f"an always-on group must state a reason for {why}")

    # Every group named by a rule must exist, or the selector silently runs nothing for it.
    for prefix, groups in PREFIX_RULES:
        for group in groups:
            if group not in GROUPS:
                failures.append(f"rule {prefix!r} names unknown group {group!r}")
    for group in GROUPS:
        if group not in WHY:
            failures.append(f"group {group!r} has no stated reason in WHY")
    for workflow, component in WORKFLOW_COMPONENTS.items():
        if component not in manifest.components:
            failures.append(f"workflow {workflow!r} names unknown component {component!r}")
        if _longest_prefix_groups(workflow) == ALL_GROUPS:
            failures.append(f"workflow {workflow!r} has a component but no routed rule")

    # Unknown paths run everything at execution time, but repository files should not remain
    # permanently unknown: that would turn the fail-safe fallback into an undocumented routing
    # policy and make selective-validation claims impossible to audit.
    inventory = subprocess.run(
        ("git", "ls-files", "--cached", "--others", "--exclude-standard"),
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if inventory.returncode != 0:
        failures.append(f"cannot inventory repository paths: {inventory.stderr.strip()}")
    else:
        unclassified: list[str] = []
        for path in sorted(line for line in inventory.stdout.splitlines() if line):
            _selected, path_because, _components, _component_because = selection_for(
                [path], manifest=manifest
            )
            if any("unclassified path" in reason for reason in path_because.values()):
                unclassified.append(path)
        if unclassified:
            failures.append(
                "every repository path must have explicit validation ownership; "
                f"unclassified={unclassified}"
            )

    # A rename is both a deletion from the old validation boundary and an addition to the new
    # one. Git's default --name-only output collapses it to the destination and can thereby skip
    # the source's tests, so exercise the real Git behavior rather than merely inspecting argv.
    with tempfile.TemporaryDirectory(prefix="agent-utils-validate-rename-") as raw:
        repository = Path(raw)
        (repository / "old-component").mkdir()
        old_path = repository / "old-component" / "source.py"
        old_path.write_text("before\n", encoding="utf-8")
        setup_commands = (
            ("git", "init", "-q"),
            ("git", "add", "old-component/source.py"),
            (
                "git",
                "-c",
                "user.name=validation self-test",
                "-c",
                "user.email=validation-self-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                "fixture",
            ),
        )
        for command in setup_commands:
            done = subprocess.run(command, cwd=repository, capture_output=True, text=True, check=False)
            if done.returncode != 0:
                failures.append(
                    f"rename-safety fixture setup failed: {' '.join(command)}: {done.stderr.strip()}"
                )
                break
        else:
            (repository / "new-component").mkdir()
            moved = subprocess.run(
                ("git", "mv", "old-component/source.py", "new-component/source.py"),
                cwd=repository,
                capture_output=True,
                text=True,
                check=False,
            )
            if moved.returncode != 0:
                failures.append(f"rename-safety fixture move failed: {moved.stderr.strip()}")
            else:
                committed = subprocess.run(
                    (
                        "git",
                        "-c",
                        "user.name=validation self-test",
                        "-c",
                        "user.email=validation-self-test@example.invalid",
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "core.hooksPath=/dev/null",
                        "commit",
                        "-qm",
                        "rename fixture",
                    ),
                    cwd=repository,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if committed.returncode != 0:
                    failures.append(
                        f"rename-safety fixture commit failed: {committed.stderr.strip()}"
                    )
                else:
                    expected = ["new-component/source.py", "old-component/source.py"]
                    committed_paths = changed_paths("HEAD~1", repo_root=repository)
                    if committed_paths != expected:
                        failures.append(
                            "changed_paths must retain both sides of a committed rename\n"
                            f"    want={expected}\n    got ={committed_paths}"
                        )

    good = parse_host_env(
        "# host\n\nAGENT_UTILS_NPM = /usr/bin/npm\nnpm_config_registry=https://r.example/\n", "t"
    )
    if good != {"AGENT_UTILS_NPM": "/usr/bin/npm", "npm_config_registry": "https://r.example/"}:
        failures.append(f"validate.env: a valid file parsed as {good!r}")
    for bad, why in (
        ("PATH=/tmp/evil\n", "an unknown key"),
        ("AGENT_UTILS_NPM\n", "a line without '='"),
        ("AGENT_UTILS_NPM=a\nAGENT_UTILS_NPM=b\n", "a repeated key"),
        ("npm_config_registry=\n", "an empty value"),
    ):
        try:
            parse_host_env(bad, "t")
        except HostEnvError:
            continue
        failures.append(f"validate.env: {why} was accepted instead of refused")
    if host_env_path({"XDG_CONFIG_HOME": "/x", "HOME": "/h"}) != Path("/x/agent-utils/validate.env"):
        failures.append("validate.env: XDG_CONFIG_HOME was not honoured")
    if host_env_path({"XDG_CONFIG_HOME": "", "HOME": "/h"}) != Path("/h/.config/agent-utils/validate.env"):
        failures.append("validate.env: an empty XDG_CONFIG_HOME did not fall back to ~/.config")
    with tempfile.TemporaryDirectory(prefix="validate-host-env-") as config:
        if host_env({"XDG_CONFIG_HOME": config}) != {}:
            failures.append("validate.env: a missing file added settings")
        (Path(config) / "agent-utils").mkdir()
        (Path(config) / "agent-utils" / "validate.env").write_text(
            "AGENT_UTILS_NPM=/opt/npm\nnpm_config_registry=https://r.example/\n", encoding="utf-8"
        )
        added = host_env({"XDG_CONFIG_HOME": config, "AGENT_UTILS_NPM": "/caller/npm"})
        if added != {"npm_config_registry": "https://r.example/"}:
            failures.append(f"validate.env: the caller's own setting did not win: {added!r}")

    for failure in failures:
        print(f"FAIL  {failure}", file=sys.stderr)
    if failures:
        print(f"\n{len(failures)} self-test failure(s)", file=sys.stderr)
        return 1
    print("validate --self-test: PASSED")
    return 0


#: Local-pass record for the gate's local preflight (#1262
#: gate-local-preflight): a successful real run writes one JSON file per
#: working-tree hash in this directory, which `gate.py` checks before
#: queueing a full gate. Override with $AGENT_UTILS_LOCAL_PREFLIGHT_DIR.
LOCAL_PREFLIGHT_DIR_ENV = "AGENT_UTILS_LOCAL_PREFLIGHT_DIR"


def _working_tree_hash(root: Path) -> str | None:
    """Hash of the working tree (staged, unstaged, and untracked), or None.

    Computed with a throwaway index, so the caller's real index is never
    touched. `gate.py` computes the identical hash for the identical tree."""
    try:
        with tempfile.TemporaryDirectory(prefix="validate-tree-") as tmp:
            env = {**os.environ, "GIT_INDEX_FILE": str(Path(tmp) / "index")}
            def git(*argv: str) -> str:
                done = subprocess.run(
                    ["git", "-C", str(root), *argv],
                    capture_output=True, text=True, env=env, check=False,
                )
                if done.returncode != 0:
                    raise OSError(done.stderr.strip())
                return done.stdout.strip()
            git("read-tree", "HEAD")
            git("add", "-A")
            return git("write-tree")
    except Exception:
        return None


def record_local_validate_pass(root: Path | None = None) -> None:
    """Record this successful run as a local pass for its tree (#1262).

    Best effort: a record failure must never change the run's result."""
    try:
        root = root or REPO_ROOT
        tree = _working_tree_hash(root)
        if tree is None:
            return
        override = os.environ.get(LOCAL_PREFLIGHT_DIR_ENV)
        directory = (
            Path(override) if override
            else Path("~/.local/state/agent-utils/local-validate-passes").expanduser()
        )
        directory.mkdir(parents=True, exist_ok=True)
        (directory / f"{tree}.json").write_text(json.dumps({
            "tree": tree, "finished_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        }))
    except Exception:
        pass


def record_local_validate(
    started: float, verdict: str, exit_code: int, steps: int,
    failed: list[str], mode: str,
) -> None:
    """Append this local run's duration and verdict (#3246).

    The pass marker beside it answers "may this tree queue", which is a
    different question from what local validation costs, and it only
    ever recorded passes. Gated runs don't belong here, since the gate
    ledger already has them. Best effort throughout.
    """
    if os.environ.get("GATE_ADMISSION_RUN_ID") \
            or os.environ.get("AGENT_UTILS_INSIDE_VALIDATE"):
        return
    try:
        override = os.environ.get("AGENT_UTILS_LOCAL_VALIDATE_LEDGER")
        path = Path(override) if override else Path(
            "~/.local/state/agent-utils/local-validate.jsonl").expanduser()
        path.parent.mkdir(parents=True, exist_ok=True)
        finished = time.time()
        with path.open("a") as handle:
            handle.write(json.dumps({
                "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ",
                                             time.gmtime(started)),
                "finished_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ",
                                              time.gmtime(finished)),
                "duration_s": round(finished - started, 2),
                "verdict": verdict, "exit_code": exit_code, "planned_steps": steps,
                "failed_steps": failed, "mode": mode,
                "tree": _working_tree_hash(REPO_ROOT),
                "checkout": str(REPO_ROOT),
            }, sort_keys=True) + "\n")
    except Exception:
        pass


def _terminate(signum: int, _frame: FrameType | None) -> None:
    raise SystemExit(128 + signum)


def main(argv: list[str] | None = None) -> int:
    """Run validation inside one private temp root (`#2383 private-run-tmpdir`).

    Every step, and this process's own scratch, gets `TMPDIR`/`TMP`/`TEMP` pointing at a root
    under `private_tmp.base_dir()` (default ``~/.aut``), never the host temp dir; the root is
    removed when the run ends, passed, failed or SIGTERMed (kept after a failure only under
    AGENT_UTILS_KEEP_TEST_TMP=1, and named). A root an outer gate made is reused.
    ``AGENT_UTILS_PRIVATE_TMP=0`` opts out.
    """
    keep = os.environ.get("AGENT_UTILS_KEEP_TEST_TMP") == "1"
    previous: object = None
    with contextlib.suppress(ValueError, OSError):
        previous = signal.signal(signal.SIGTERM, _terminate)
    try:
        with private_tmp.activate(keep_on_failure=keep) as private:
            if private.root is not None:
                how = "made" if private.owned else "reused"
                print(
                    f"validate: private temp root {private.root} ({how}; #2383, "
                    f"{private_tmp.SWITCH_ENV}=0 opts out)",
                    file=sys.stderr if "--json" in (argv if argv is not None else sys.argv[1:]) else sys.stdout,
                    flush=True,
                )
            if "--json" in (argv if argv is not None else sys.argv[1:]):
                stream = sys.stdout
                with contextlib.redirect_stdout(sys.stderr):
                    code = _main(argv, private.root, json_stream=stream)
            else:
                code = _main(argv, private.root)
            private.failed = code != 0
            return code
    finally:
        if previous is not None:
            with contextlib.suppress(ValueError, OSError):
                signal.signal(signal.SIGTERM, previous)  # type: ignore[arg-type]


def _split_verb(argv: list[str] | None) -> tuple[str | None, str | None, list[str] | None]:
    """`commit REV`, `range A..B`, `all` and `adv`, ahead of the flags (#3242).

    The old spellings stay as aliases, because gate.py, the workflows and
    merge-queue all read them. `adv` is where the obscure options live in
    the help; it doesn't change what parses.
    """

    if not argv or argv[0] not in ("commit", "range", "all", "adv"):
        return None, None, argv
    verb, rest = argv[0], argv[1:]
    if verb == "adv":
        return None, None, rest
    if verb == "all":
        return None, None, ["--all", *rest]
    if not rest or rest[0].startswith("-"):
        raise SystemExit(f"validate: {verb} needs a {'revision' if verb == 'commit' else 'range'}")
    return verb, rest[0], rest[1:]


def _main(argv: list[str] | None, run_root: Path | None, json_stream: TextIO | None = None) -> int:
    run_started = time.time()
    # Exact flags only: gate.py sniffs this command for --steps, --groups,
    # --json and --base, and an abbreviation like --st would slip past it.
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter,
                                     allow_abbrev=False)
    parser.add_argument("--base", default=None, help="compare against this ref (default: origin/main)")
    parser.add_argument(
        "--all",
        action="store_true",
        help="run the entire portable, current-toolchain contract, selecting nothing "
        "(the gate-exclusive cross steps are still path-filtered, #1190; see --cross-all)",
    )
    parser.add_argument(
        "--cross-all",
        action="store_true",
        help="plan the whole cross fragment regardless of path selection (#1190, #3241): "
        "with --all it drops the gate-exclusive path filter (`make validate-all`); without "
        "--all it adds every cross step on top of path selection. The differentials run in "
        "the main phase either way (#1249). Example: python3 scripts/validate.py --all --cross-all",
    )
    parser.add_argument(
        "--cross-differentials",
        action="store_true",
        help="plan the whole cross fragment, plus any step labelled gate-exclusive. No step "
        "carries that label today (#1249 cross-differentials-robust brought the five back to "
        "the main phase, de-timed); a future labelled step would run in the exclusive phase, "
        "or in the main phase when AGENT_UTILS_CROSS_IN_MAIN_PHASE=1. Example: "
        "python3 scripts/validate.py --cross-differentials",
    )
    parser.add_argument(
        "--include-disabled",
        action="store_true",
        help="explicit opt-in: run the real-time-sensitive steps labelled disabled-optin on "
        "demand (#1250 vibe-talk-timing-robust, #1252 timeline-benchmark-optin). They are "
        "disabled by default (owner reply 346, 2026-11-10) and are selected by no default "
        "or --all run; AGENT_UTILS_INCLUDE_DISABLED=1 is the same opt-in. Example: "
        "python3 scripts/validate.py --include-disabled --all",
    )
    parser.add_argument(
        "--groups",
        metavar="GROUP[,GROUP...]",
        help="run only these explicit validation groups, with dependencies; cross also owns "
        "its component-only differentials. For sharded CI, not a local validate pass. "
        "Example: python3 scripts/validate.py --groups rust,rust-workspace-tests",
    )
    parser.add_argument(
        "--steps", metavar="TAG[,TAG...]",
        help="run only these exact steps, with dependencies (#3244). For "
        "partitioned sharding, where groups overlap and can't cover the "
        "contract once; unknown tags refuse. Not a local validate pass. "
        "Example: python3 scripts/validate.py --steps rust.farmd.test",
    )
    parser.add_argument("--list", action="store_true", help="print the plan and exit without running")
    parser.add_argument(
        "--json", action="store_true",
        help="print the structured plan as JSON and exit, with nothing else on stdout "
        "(#3242); the human plan goes to stderr. Example: validate.py commit HEAD --json",
    )
    parser.add_argument("verb", nargs=argparse.REMAINDER, help=argparse.SUPPRESS)
    parser.add_argument(
        "--keep-going",
        action="store_true",
        help="after a failed step, keep running every step that does not depend on it (dagrun "
        "--keep-going), so one run reports every independent failure; default: stop at the "
        "first failure, for fast feedback while editing",
    )
    parser.add_argument("--self-test", action="store_true", help="check the mapping offline, then exit")
    parser.add_argument(
        "--allow-slot-root", action="store_true",
        help="run from a checkout hosting nested worktrees (#2044); without it that "
        "slot root is refused, because its own branch may be stale",
    )
    parser.add_argument(
        "--evidence-dir", metavar="DIR",
        help="hand the run's evidence to a caller-owned directory outside the "
        "checkout (#3143): plan.json holds the structured plan before anything "
        "runs, cross-coverage/ and case-timings/ keep the raw records the "
        "runners write, and records.json closes the handover with the verdict "
        "and a hash of every file. The directory must be new or empty, and "
        "with --list only the plan is written. Example: python3 "
        "scripts/validate.py --list --evidence-dir ~/evidence/run-1",
    )
    verb, verb_value, argv = _split_verb(list(sys.argv[1:]) if argv is None else argv)
    args = parser.parse_args(argv)
    if args.verb:
        parser.error(f"unexpected argument(s): {' '.join(args.verb)}")
    change = change_range(verb, verb_value) if verb and verb_value else None
    if change is not None and (args.all or args.groups or args.steps or args.self_test or args.base):
        parser.error(f"{verb} can't combine with --all, --groups, --steps, --self-test or --base")
    if args.json and args.self_test:
        parser.error("--json and --self-test cannot be combined")
    args.base = args.base or "origin/main"
    if args.json:
        args.list = True
    # Hygiene judges the change that was named, not this checkout's main.
    # A root commit has no before, so its own target makes those checks
    # read an empty range rather than somebody else's commits.
    os.environ["VALIDATE_BASE"] = (
        (change.before or change.target) if change is not None else args.base)
    # The gate's allowance is for this process only; steps must not inherit it.
    allowed_by_gate = os.environ.pop("AGENT_UTILS_ALLOW_SLOT_ROOT", None) == "1"

    evidence: Path | None = None
    if args.evidence_dir:
        if args.self_test:
            parser.error("--evidence-dir and --self-test cannot be combined")
        try:
            evidence = _evidence_dir(args.evidence_dir)
            globals()["_EVIDENCE_IDENTITY"] = _evidence_identity()
        except (OSError, ValueError) as error:
            print(f"validate: {error}", file=sys.stderr)
            return 2
    if args.self_test:
        return self_test()
    if not args.list:
        print(f"validate: checkout {REPO_ROOT} at {slot_root.checkout_head(REPO_ROOT)}", flush=True)
        problem = slot_root.slot_root_problem(
            REPO_ROOT,
            allow=args.allow_slot_root or allowed_by_gate,
        )
        if problem:
            print(f"validate: refusing a slot root: {problem}", flush=True)
            return 2

    selected: frozenset[str]
    because: dict[str, str]
    components: frozenset[str]
    component_because: dict[str, str]
    paths: list[str]
    # What the selection read, for the structured plan: null when it read
    # no paths at all, which isn't the same as reading an empty change.
    plan_paths: list[str] | None = None
    diffs: dict[str, FileDiff] = {}
    mode = "steps" if args.steps else "groups" if args.groups else \
        "all" if args.all else "path"
    if sum(bool(x) for x in (args.groups, args.all, args.steps)) > 1:
        parser.error("--groups, --all and --steps cannot be combined")
    if args.groups:
        selected = parse_groups(args.groups)
        because, components, component_because, paths = (
            {g: "--groups" for g in selected}, frozenset(), {}, []
        )
        print(f"validate: --groups {','.join(sorted(selected))}")
    elif args.all:
        selected, because, components, component_because, paths = (
            ALL_GROUPS,
            {g: "--all" for g in ALL_GROUPS},
            frozenset(),
            {},
            [],
        )
        print("validate: --all, running the entire portable, current-toolchain contract")
    graph_root = REPO_ROOT
    active_manifest: Manifest | None = None
    if change is not None:
        paths = range_paths(change)
        plan_paths = paths
        diffs = range_file_diffs(change, paths)
        active_manifest = target_manifest(change)
        selected, because, components, component_because = selection_for(
            paths,
            manifest=active_manifest,
            diffs=diffs,
            # "" rather than None: a missing target lock isn't "no lock
            # supplied", and it mustn't fall back to this tree's.
            lock_text=_blob_text(change.target, CARGO_LOCK, REPO_ROOT) or "",
        )
        graph_root = target_graph_dir(change)
        print(f"validate: {change.description}, {len(paths)} changed path(s), "
              "with that tree's manifest, lock and graph")
        if not args.list:
            head = _resolve_commit("HEAD", REPO_ROOT)
            dirty = _git_text(("git", "status", "--porcelain"), REPO_ROOT,
                              what="read this tree's status")
            if head != change.target or dirty:
                print(
                    "validate: refusing to run a tree that isn't checked out cleanly; "
                    f"HEAD is {head[:12]}, the target is {change.target[:12]}"
                    + (" and this tree is dirty" if dirty else "")
                    + f". Plan it with --list, or check it out first: git checkout {change.target}",
                    file=sys.stderr,
                )
                return 2
    elif not args.groups and not args.all and not args.steps:
        paths = changed_paths(args.base)
        plan_paths = paths
        diffs = changed_file_diffs(args.base, paths)
        selected, because, components, component_because = selection_for(
            paths, diffs=diffs, lock_text=_working_tree_lock_text()
        )
    if args.steps:
        selected, because, components, component_because, paths = frozenset(), {}, frozenset(), {}, []
    all_contract = args.all or selected == ALL_GROUPS
    graph_steps, graph_chosen = selected_graph(
        selected, components, all_contract=all_contract, graph_root=graph_root
    )
    if args.groups:
        graph_chosen = explicit_group_steps(graph_steps, selected, graph_chosen)
    if args.steps:
        wanted = {x.strip() for x in args.steps.split(",") if x.strip()}
        if not wanted or not wanted <= set(graph_steps):
            parser.error(f"unknown step(s): {sorted(wanted - set(graph_steps))}")
        graph_chosen = _close_over_deps(graph_steps, set(wanted))
        print(f"validate: --steps {len(wanted)} named, {len(graph_chosen)} with dependencies")
    # A cross-group trigger from a shared input — the differential runner
    # itself, a workspace manifest, examples — can change every paired
    # implementation at once, so it plans the whole cross fragment, the
    # way an explicit cross group does (#3241). This used to force in the
    # steps carrying `gate-exclusive`, which stopped meaning anything
    # when the five differentials came back to the main phase with only
    # component labels (#1249): editing cross/differential.py planned
    # none of the steps that execute through it. One tool's own cross
    # files aren't a shared trigger, so they still buy only that tool's
    # component steps. The addition happens before the disabled drop
    # below, so it can't resurrect a step that's off until it's robust.
    cross_shared_trigger = _cross_shared_trigger(paths, selected, manifest=active_manifest, diffs=diffs)
    # What the plan displays, which can differ from what selection chose:
    # forcing cross mustn't make `selected` equal every group and turn a
    # selected plan into the all-contract one, but the plan also mustn't
    # call cross skipped beside its steps (#3241 review).
    plan_selected, plan_because = selected, because
    if (
        (cross_shared_trigger or args.cross_all or args.cross_differentials)
        and not all_contract and not args.steps
    ):
        graph_chosen = explicit_group_steps(
            graph_steps, frozenset({CROSS}), graph_chosen
        )
        if CROSS not in selected:
            flag = "--cross-all" if args.cross_all else "--cross-differentials"
            print(
                f"validate: cross forced by {flag} — the whole cross fragment "
                "runs although no changed path selected it",
                flush=True,
            )
            plan_selected = selected | {CROSS}
            plan_because = {**because, CROSS: f"forced by {flag}"}
    if not all_contract:
        graph_chosen = fragment_steps(graph_steps, paths, graph_chosen)
        graph_chosen = path_steps(graph_steps, paths, graph_chosen, root=graph_root)
    if mode == "path":
        # After the forcing above, so the header and the steps agree.
        report(plan_selected, plan_because, components, component_because, paths,
               chosen_groups=_groups_of_steps(graph_steps, graph_chosen))
    # Steps labelled `disabled-optin` are disabled by default in every
    # mode (owner reply 346; see DISABLED_OPTIN_LABEL): drop them (and
    # their dependents) before the gate-exclusive partition, and name
    # them in the plan so the skip is never silent. Only the explicit
    # opt-in runs them.
    before_disabled = set(graph_chosen)
    include_disabled = bool(args.include_disabled or include_disabled_steps())
    graph_chosen, disabled_skipped = drop_disabled_optin(
        graph_steps,
        graph_chosen,
        include_disabled=include_disabled,
    )
    after_disabled = set(graph_chosen)
    if disabled_skipped:
        print(
            f"validate: {DISABLED_OPTIN_NOTE}; skipped "
            f"[{', '.join(disabled_skipped)}]",
            flush=True,
        )
    # Since #1190, --all path-filters any gate-exclusive step: the main
    # phase still runs the entire contract, but an exclusive step whose
    # component no changed path (against --base) selects is skipped and
    # named below, fail-closed per cross_filter_for_all. No step carries
    # the label today — the five differentials run in the main phase
    # (#1249) — so this filters nothing until a step needs isolation
    # again.
    cross_components = components
    cross_filtered = False
    cross_note: str | None = None
    if args.all and not args.cross_all:
        try:
            all_paths = changed_paths(args.base)
        except SystemExit as exc:  # undeterminable paths: fail closed
            cross_note = f"changed paths unavailable ({exc.code}) — keeping all"
        else:
            plan_paths = all_paths
            filtered_components, cross_note = cross_filter_for_all(
                all_paths,
                diffs=changed_file_diffs(args.base, all_paths),
                lock_text=_working_tree_lock_text(),
            )
            if filtered_components is not None:
                cross_components = filtered_components
                cross_filtered = True
    before_partition = set(graph_chosen)
    phases = partition_gate_exclusive(
        graph_steps,
        graph_chosen,
        components=cross_components,
        keep_all=args.cross_differentials
        or args.cross_all
        or cross_shared_trigger
        or (all_contract and not cross_filtered),
        differentials_enabled=args.cross_differentials,
    )
    if not args.cross_differentials and any(
        isinstance(graph_steps[tag].get("labels"), list)
        and GATE_EXCLUSIVE_LABEL in graph_steps[tag]["labels"]  # type: ignore[operator]
        for tag in graph_chosen
    ):
        # Only when a labelled step really was dropped (#3241): the five
        # differentials run in the main phase now, and a plan shouldn't
        # call steps disabled that it's about to run.
        print(f"validate: {CROSS_DIFFERENTIALS_DISABLED_NOTE}", flush=True)
    final_chosen = set(phases[0]) | set(phases[1])
    if args.steps:
        wanted_final = {x.strip() for x in args.steps.split(",") if x.strip()}
        if not wanted_final <= final_chosen:
            parser.error("named step(s) won't run: "
                         f"{sorted(wanted_final - final_chosen)}")
    if args.all:
        labelled_all = []
        for tag in sorted(graph_chosen):
            raw_labels = graph_steps[tag].get("labels")
            if isinstance(raw_labels, list) and GATE_EXCLUSIVE_LABEL in {
                label for label in raw_labels if isinstance(label, str)
            }:
                labelled_all.append(tag)
        kept = [tag for tag in labelled_all if tag in final_chosen]
        skipped = [tag for tag in labelled_all if tag not in final_chosen]
        if not args.cross_differentials:
            print(
                f"validate: --all cross filter (#1190 cross-path-filter): keeping "
                f"{len(kept)} of {len(labelled_all)} gate-exclusive step(s)"
                + (
                    f"; skipped [{', '.join(skipped)}] — disabled by default "
                    "(#1249 cross-differentials-robust; "
                    "--cross-differentials runs them on demand)"
                    if skipped
                    else "; skipped none"
                ),
                flush=True,
            )
        elif args.cross_all:
            print(
                f"validate: --cross-all, keeping all {len(kept)} gate-exclusive "
                "step(s) (#1190 cross-path-filter)",
                flush=True,
            )
        elif cross_filtered:
            print(
                f"validate: --all cross filter (#1190 cross-path-filter): keeping "
                f"{len(kept)} of {len(labelled_all)} gate-exclusive step(s)"
                + (f" [{', '.join(kept)}]" if kept else "")
                + (
                    f"; skipped [{', '.join(skipped)}] — no changed path (vs {args.base}) "
                    "selects their component; --cross-differentials runs them on demand"
                    if skipped
                    else "; skipped none"
                ),
                flush=True,
            )
        else:
            print(
                f"validate: --all cross filter (#1190 cross-path-filter): keeping all "
                f"{len(kept)} gate-exclusive step(s) — {cross_note}",
                flush=True,
            )
    if cross_in_main_phase():
        print(
            f"validate: {CROSS_MAIN_PHASE_ENV}=1, gate-exclusive differentials "
            "run in the main phase (#1067 cross-differential-load-aware)",
            flush=True,
        )
    # Every selected cross node must leave a record; one that does not cannot be confirmed.
    # The expectations come from the graph snapshot above, so the plan, the
    # printed steps and the record check all describe one selection.
    expected = selected_cross_nodes(
        selected, components, all_contract=all_contract, chosen_tags=final_chosen,
        steps=graph_steps,
    )
    expected_timing = selected_timing_gates(
        selected, components, all_contract=all_contract, chosen_tags=final_chosen,
        steps=graph_steps,
    )
    if evidence is not None or args.json:
        plan = _structured_plan(
                mode=verb or mode,
                base=(change.before or change.target) if change else args.base,
                changed=plan_paths,
                options={
                    "all": bool(args.all),
                    "groups": sorted(selected) if args.groups else None,
                    "keep_going": bool(args.keep_going),
                    "cross_all": bool(args.cross_all),
                    "cross_differentials": bool(args.cross_differentials),
                    "include_disabled": include_disabled,
                    "cross_in_main_phase": cross_in_main_phase(),
                },
                selected=plan_selected,
                because=plan_because,
                components=components,
                component_because=component_because,
                all_contract=all_contract,
                steps=graph_steps,
                phases=phases,
                dropped=_dropped_steps(
                    graph_steps,
                    before_disabled=before_disabled,
                    disabled_labelled=disabled_skipped,
                    after_disabled=after_disabled,
                    before_partition=before_partition,
                    final=final_chosen,
                    differentials_enabled=bool(args.cross_differentials),
                ),
                cross={
                    "filtered": cross_filtered,
                    "note": cross_note,
                    "components": sorted(cross_components),
                    "shared_trigger": cross_shared_trigger,
                },
                expected_cross=expected,
                expected_timing=expected_timing,
        )
        json_plan = copy.deepcopy(plan) if args.json else plan
        if args.json:
            # --json only, and on a copy: the evidence plan is a closed
            # schema another tool parses strictly, and gate.py appends an
            # evidence directory to a gated --json run by itself.
            json_plan["needs"] = {
                "rs_workspace": any(
                    tag.startswith(("rust.", "rust-packages.", "cross."))
                    or tag in ("repository.check.rust-clippy", "repository.format.rust",
                               "repository.build.rust-launchers",
                               "repository.check.wrkslots-debug-test", "examples.run.rust")
                    for tag in final_chosen),
                "browser": any(_step_resources(graph_steps[tag]).get("browser", 0) > 0
                               for tag in final_chosen),
                "components": sorted(components),
            }
            graph = json_plan.get("graph")
            if isinstance(graph, dict):
                for tag, step in graph.items():
                    raw = graph_steps[str(tag)].get("labels")
                    step["labels"] = sorted(
                        x for x in raw if isinstance(x, str)) if isinstance(raw, list) else []
                    # The packages this step actually tests, from its own
                    # command (#3243). A step group isn't a package: dagrun
                    # tests three and chat-subscription five.
                    cmd = graph_steps[str(tag)].get("cmd")
                    text = cmd if isinstance(cmd, str) else ""
                    step["packages"], step["unnamed_crates"] = _cargo_test_packages(
                        str(tag), text, graph_steps[str(tag)].get("cmdtype"))
        if args.json:
            json_plan["change"] = (None if change is None else {
                "before": change.before, "target": change.target,
                "description": change.description})
        if args.json and json_stream is not None:
            print(json.dumps(json_plan, indent=2, sort_keys=True), file=json_stream)
        if evidence is None:
            plan = {}
        try:
            if evidence is not None:
                _write_json_atomic(evidence / "plan.json", plan)
        except OSError as error:
            # Evidence was asked for, so running without it isn't an option.
            print(f"validate: cannot write the evidence plan: {error}", file=sys.stderr)
            return 2
        if evidence is not None:
            print(f"validate: evidence plan {evidence / 'plan.json'}", flush=True)
    if args.list:
        report_selected_graph(
            selected,
            components,
            all_contract=all_contract,
            chosen_tags=final_chosen,
            steps=graph_steps,
        )
        return 0
    try:
        host = host_env(os.environ)
    except HostEnvError as error:
        print(f"validate: {error}", file=sys.stderr)
        return 2
    with contextlib.ExitStack() as stack:
        if evidence is not None:
            # The runners write straight into the caller's directory, so
            # the raw records are the ones they made, not a copy this
            # process remembered to take before deleting them.
            coverage_dir = evidence / EVIDENCE_CROSS_DIR
            timing_dir = evidence / EVIDENCE_TIMING_DIR
            try:
                coverage_dir.mkdir(mode=0o700)
                timing_dir.mkdir(mode=0o700)
            except OSError as error:
                print(f"validate: cannot make the evidence record directories: {error}",
                      file=sys.stderr)
                return 2
        else:
            coverage_dir = Path(stack.enter_context(
                tempfile.TemporaryDirectory(prefix="validate-cross-coverage-")))
            timing_dir = Path(stack.enter_context(
                tempfile.TemporaryDirectory(prefix="validate-case-timings-")))
        # #2383: inside a private root, pytest numbers its basetemps there directly (no extra
        # nesting, so socket paths stay as short as before); otherwise the #941 private root.
        pytest_root = stack.enter_context(
            pytest_temp_root() if run_root is None else contextlib.nullcontext(run_root))
        failed_steps: list[list[dict[str, object]] | None] = []
        no_result_steps: list[str] = []
        code = run(
            selected,
            components,
            all_contract=all_contract,
            coverage_dir=coverage_dir,
            timing_dir=timing_dir,
            host=host,
            keep_going=args.keep_going,
            gate_exclusive_phases=phases,
            pytest_root=pytest_root,
            failed_out=failed_steps,
            no_result_out=no_result_steps,
        )
        stranded = sorted({
            x for phase in failed_steps for entry in phase or []
            for x in (entry["not_launched"]  # type: ignore[attr-defined]
                      if isinstance(entry.get("not_launched"), list) else [])
            if isinstance(x, str)})
        skip_reasons: dict[str, list[str]] = {}
        for phase in failed_steps:
            for entry in phase or []:
                raw_skips = entry.get("runtime_skips")
                for skip in raw_skips if isinstance(raw_skips, list) else []:
                    if isinstance(skip, dict):
                        skip_reasons.setdefault(str(skip.get("tag")), []).append(
                            str(skip.get("reason")))

        timing_lines, timing_problems, timing_missing = case_timing_report(
            timing_dir, expected_timing,
            frozenset(str(x["tag"]) for phase in failed_steps
                      for x in phase or [] if x.get("tag")))
        # The bound reading, so evidence summaries are the judgment the
        # nightly reader checks rather than a second, context-free one.
        coverage_state = cross_coverage_report(
            coverage_dir, expected, bound=True,
            planned=frozenset(final_chosen),
            failed_nodes=frozenset(str(x["tag"]) for phase in failed_steps
                                   for x in phase or [] if x.get("tag")),
            stranded_nodes=frozenset(stranded) | frozenset(no_result_steps),
            expected_tools=_cross_tools(graph_steps, expected),
            only_kind_nodes=frozenset(tag for tag in expected if tag in graph_steps
                                      and "--only-kind" in str(graph_steps[tag].get("cmd", ""))))

        def finish(final_code: int, verdict: str) -> int:
            if verdict == "pass" and stranded:
                verdict = "partial"
            record_local_validate(
                run_started, verdict, final_code, len(final_chosen),
                sorted({str(x["tag"]) for phase in failed_steps
                        for x in phase or [] if x.get("tag")}), mode)
            if evidence is None:
                return final_code
            try:
                _write_evidence_records(
                    evidence,
                    verdict=verdict,
                    exit_code=final_code,
                    dag_exit_code=code,
                    expected_cross=expected,
                    coverage=coverage_state,
                    expected_timing=expected_timing,
                    timing_lines=timing_lines,
                    timing_problems=timing_problems,
                    timing_missing=timing_missing,
                    failed=[x for phase in failed_steps for x in phase or []],
                    failed_reported=bool(failed_steps) and all(x is not None for x in failed_steps),
                    no_result=no_result_steps,
                )
            except OSError as error:
                print(f"validate: cannot close the evidence handover: {error}",
                      file=sys.stderr)
                return final_code or 2
            return final_code

        if code != 0:
            _print_failed_run_coverage(
                coverage_state, timing_lines, timing_problems, timing_missing
            )
            return finish(code, "partial" if code == 3 else "failed")
    print()
    for line in timing_lines:
        print(line)
    if timing_problems:
        for problem in timing_problems[:50]:
            print(f"validate: case timings: {problem}", file=sys.stderr)
        if len(timing_problems) > 50:
            print(
                f"validate: case timings: ... and {len(timing_problems) - 50} more",
                file=sys.stderr,
            )
        print(
            "\nvalidate: FAILED - per-case timing records do not match their "
            "collected inventories",
            file=sys.stderr,
        )
        return finish(1, "failed")
    if timing_missing:
        for gate in timing_missing:
            print(
                f"  {gate}: no primary timing record, so its per-case coverage "
                "could not be confirmed"
            )
    if coverage_state.measured:
        # The live systemd-scope cases a delegated node skips ran, and passed, in this run's
        # live-scope node outside the delegated cgroup (#2388).
        print("\nvalidate: delegated-live-scope skips measured by the live-scope node:")
        for line in coverage_state.measured:
            print(line)
    if (
        coverage_state.skipped
        or coverage_state.unreadable
        or coverage_state.missing
        or timing_missing
        or stranded
        or coverage_state.problems
    ):
        # Nothing failed, but a cross node that declared itself partial passes
        # with checks that never ran, and a runtime skip strands its
        # dependents while dagrun still exits 0. Say so here, where "OK"
        # would otherwise be the last word and gate would ledger a pass.
        if (coverage_state.skipped or coverage_state.unreadable
                or coverage_state.missing or timing_missing or coverage_state.problems):
            unconfirmed = coverage_state.unreadable or coverage_state.missing or timing_missing
            state = "PARTIAL or could not be confirmed" if unconfirmed else "PARTIAL"
            print(f"\nvalidate: cross-language coverage was {state}:")
            for line in coverage_state.lines:
                print(line)
            for problem in coverage_state.problems:
                print(f"  {problem}")
        stranded_lines = [
            f"  {tag}: never ran"
            + (f" (runtime-skip: {'; '.join(sorted(set(skip_reasons[tag])))})"
               if skip_reasons.get(tag) else "")
            for tag in stranded]
        if stranded_lines:
            print("\nvalidate: selected steps that never ran:")
            for line in stranded_lines:
                print(line)
        reasons: list[str] = []
        if coverage_state.skipped:
            reasons.append(
                f"{coverage_state.skipped} cross check(s) were skipped and are UNVERIFIED "
                f"({_kind_counts(dict(coverage_state.by_kind))})"
            )
        if coverage_state.unreadable:
            reasons.append(f"{coverage_state.unreadable} coverage record(s) could not be read")
        if coverage_state.missing:
            reasons.append(
                f"{len(coverage_state.missing)} selected cross node(s) left no readable "
                "coverage record"
            )
        if timing_missing:
            reasons.append(
                f"{len(timing_missing)} selected timing gate(s) left no primary "
                "timing record"
            )
        if coverage_state.problems:
            reasons.append("; ".join(coverage_state.problems))
        if stranded:
            reasons.append(
                f"{len(stranded)} selected step(s) never ran ({', '.join(stranded)})")
        verdict = ("validate: PARTIAL - nothing failed, but " if stranded
                   else "validate: PARTIAL - every selected node passed, but ")
        verdict += "; ".join(reasons)
        announce_partial(
            verdict, [*coverage_state.lines, *stranded_lines], os.environ)
        print(f"\n{verdict}")
        if not args.groups and not args.steps and not stranded and not coverage_state.problems:
            # A tree whose selected steps didn't all run hasn't passed
            # locally, whatever the exit code says.
            record_local_validate_pass()
        return finish(0, "partial")
    print("\nvalidate: OK")
    if not args.groups and not args.steps:
        record_local_validate_pass()
    return finish(0, "pass")


if __name__ == "__main__":
    raise SystemExit(main())
