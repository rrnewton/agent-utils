"""The Rust edition and the routed-link lifecycle (#3472 target-output-enforcement).

The target-route tool is Python; what this file pins is how the Rust edition treats the links
the tool makes, with NO host configuration at all (no `provisioned_allowlist`, no `cache_globs`,
no `pre_remove_hooks`): a routed `target` is an exact link, the kept cache link it is, in every
command the Rust edition has -- `audit-text`, `finish`, `recycle` and `remove` -- and it reports
the same slot cache root the tool derives its tree roots under. Every other symlink keeps
today's refusal. Rust has no `clean-caches`; that command is Python's.

Each lifecycle case routes all three default routes (`rs/target`, `vibe-talk/target` and
`ext/minibeads/target`), through the tool's own `ensure`, in a real slot checkout. The recycle
cases populate `ext/minibeads` as a real submodule, because a populated submodule route is the
shape a host-configuration answer could not handle.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from wrkslots import cli, targetroute
from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_build_cache_roots_rust import _rust
from wrkslots.tests.test_lifecycle import (
    checkout,
    commit_task,
    control_directory,
    create,
    git,
    make_project,
    mark_owner_dead,
    set_liveness,
    update_configuration,
)
from wrkslots.tests.test_recycle import ignore
from wrkslots.tests.test_recycle_write_rust import _rust_recycle

pytestmark = pytest.mark.ordinary_environment(
    reason="remove and recycle run the live slot-use census over /proc (#2946)"
)

ROUTES = targetroute.DEFAULT_ROUTES
OFF = {targetroute.SWITCH: "off"}


@pytest.fixture(autouse=True)
def _no_host_gates(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Recycle's gate check is strict, so the host's own admission tickets stay out."""
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "gate-admission"))
    monkeypatch.setenv("GIT_AUTHOR_DATE", "978307200 +0000")
    monkeypatch.setenv("GIT_COMMITTER_DATE", "978307200 +0000")


def _add_minibeads_submodule(tmp_path: Path, project: Path, repository: Path) -> None:
    """`ext/minibeads` as a real submodule the slot's hook populates, as in the agent-utils slots."""

    remote = tmp_path / "minibeads.git"
    source = tmp_path / "minibeads-source"
    for command in (
        ["git", "init", "-q", "--bare", "--initial-branch=main", str(remote)],
        ["git", "clone", "-q", str(remote), str(source)],
    ):
        subprocess.run(command, check=True, capture_output=True, text=True)
    git(source, "config", "user.name", "Wrkslots Test")
    git(source, "config", "user.email", "wrkslots@example.invalid")
    (source / "mb.txt").write_text("minibeads sentinel\n", encoding="utf-8")
    git(source, "add", "mb.txt")
    git(source, "commit", "-m", "minibeads base")
    git(source, "push", "-u", "origin", "main")
    git(repository, "-c", "protocol.file.allow=always", "submodule", "add", str(remote), "ext/minibeads")
    git(repository, "commit", "-am", "add minibeads")
    git(repository, "push", "origin", "main")
    update_configuration(
        project,
        post_provision_hooks=["git -c protocol.file.allow=always submodule update --init --recursive"],
    )


def _routed_slot(
    tmp_path: Path,
    *,
    submodule: bool = False,
    config: dict[str, object] | None = None,
    layout: str | None = None,
) -> tuple[Path, Path, Path, targetroute.Plan]:
    """A slot configured for a build cache root and NOTHING else, its checkout routed on all
    three default routes with populated stores. Returns (project, repository, checkout, plan)."""

    project, repository, _remote = make_project(tmp_path, layout=layout)
    ignore(repository, "*.log")
    update_configuration(project, build_cache_root=str(tmp_path / "targets"), **(config or {}))
    if submodule:
        _add_minibeads_submodule(tmp_path, project, repository)
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    tree = checkout(project)
    for name in ("rs", "vibe-talk"):
        (tree / name).mkdir(exist_ok=True)
    (tree / "ext" / "minibeads").mkdir(parents=True, exist_ok=True)
    plan = targetroute.plan_from_config(tree, project)
    results = targetroute.ensure(plan, ROUTES, allow_same_filesystem=True)
    assert [item.state for item in results] == ["created"] * 3, results
    for route in ROUTES:
        (plan.store(route) / "debug").mkdir()
        (plan.store(route) / "debug" / "artifact").write_bytes(route.encode())
        assert (tree / route).is_symlink()
    return project, repository, tree, plan


def _dangle(tree: Path, plan: targetroute.Plan) -> None:
    """Reclaim the whole tree root, as a cache cleanup or a lost scratch image would."""
    shutil.rmtree(plan.tree_root)
    assert not plan.tree_root.exists()
    assert all((tree / route).is_symlink() and not (tree / route).exists() for route in ROUTES)


def _finish(project: Path, **env: str) -> subprocess.CompletedProcess[str]:
    return _rust(
        project, "finish", "slot01", "--agent", "agent-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1", "--validation", "pytest", env_extra=env,
    )


def _remove(project: Path, **env: str) -> subprocess.CompletedProcess[str]:
    return _rust(
        project, "remove", "slot01", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", env_extra=env,
    )


def _audit(project: Path, tmp_path: Path, **env: str) -> subprocess.CompletedProcess[str]:
    return _rust(
        project, "audit-text", "--format", "json", "--cache-census-state", str(tmp_path / "census.json"),
        env_extra=env,
    )


def _recycle(project: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    return _rust_recycle(project, *extra, agent="agent-1")


def _die(project: Path) -> None:
    mark_owner_dead(project)
    set_liveness(project, "dead")


def _links(tree: Path) -> dict[str, str]:
    return {route: os.readlink(tree / route) for route in ROUTES if (tree / route).is_symlink()}


def test_rust_status_reports_the_slot_root_the_tree_roots_live_under(tmp_path: Path) -> None:
    project, _repository, tree, plan = _routed_slot(tmp_path)
    root = cli._slot_build_cache_root(cli._load_config(str(project), "testhost"), "slot01")
    assert root is not None and plan.cache_slot_root == root
    reported = _rust(project, "status", "--slot", "slot01", "--format", "json")
    assert reported.returncode == 0, reported.stdout + reported.stderr
    assert str(plan.cache_slot_root) in reported.stdout
    assert rust_wrkslotsd().is_file()
    assert plan.tree_root.parent.parent == root and tree.is_dir()


@pytest.mark.parametrize("state", ["populated", "dangling", "switch-off"])
def test_rust_finish_audit_and_remove_take_exact_routed_links_with_no_configuration(
    tmp_path: Path, state: str
) -> None:
    """With no allowlist, no cache glob and no hook: audit and finish pass, remove drops the links with
    their checkout and the whole tree root with the slot. A reclaimed store (dangling) and the
    rollback switch change none of it: cleanup is never disabled by either."""

    project, _repository, tree, plan = _routed_slot(tmp_path)
    env = OFF if state == "switch-off" else {}
    if state == "dangling":
        _dangle(tree, plan)
    before = _links(tree)
    assert set(before) == set(ROUTES)
    audited = _audit(project, tmp_path, **env)
    assert audited.returncode == 0, audited.stdout + audited.stderr
    assert "crosses a symlink" not in audited.stdout + audited.stderr
    finished = _finish(project, **env)
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert _links(tree) == before, "finish keeps the links"
    _die(project)
    removed = _remove(project, **env)
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not tree.exists(), "the checkout, and the links with it, are gone"
    assert not plan.cache_slot_root.exists(), "the slot's cache root, tree roots included, goes with the slot"


def test_rust_remove_takes_the_links_without_a_finish_and_refuses_a_foreign_one(tmp_path: Path) -> None:
    """Remove's own ignored-file judgement: exact links are not ignored content; a foreign link at a
    routed path still is, and refuses before anything is salvaged or removed."""

    project, _repository, tree, plan = _routed_slot(tmp_path)
    _die(project)
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (tree / "vibe-talk" / "target").unlink()
    (tree / "vibe-talk" / "target").symlink_to(foreign)
    refused = _remove(project)
    text = refused.stdout + refused.stderr
    assert refused.returncode != 0, text
    assert "vibe-talk/target (" in text and "gitignored file(s)" in text, text
    assert "rs/target (" not in text and "ext/minibeads/target (" not in text, text
    assert tree.is_dir() and plan.tree_root.is_dir(), "a refusal removes nothing and unlinks nothing"
    assert (tree / "rs" / "target").is_symlink() and (tree / "ext" / "minibeads" / "target").is_symlink()
    (tree / "vibe-talk" / "target").unlink()
    (tree / "vibe-talk" / "target").symlink_to(plan.store("vibe-talk/target"))
    removed = _remove(project)
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not tree.exists() and not plan.cache_slot_root.exists()


def test_rust_audit_judges_a_routed_path_listed_in_cache_globs_only_for_an_exact_link(
    tmp_path: Path,
) -> None:
    """A host that still lists the routed paths in `cache_globs` (every host that routed under the
    first design does): an exact link is not a cache directory of the checkout, so audit no longer
    refuses it as a symlink crossing; a foreign link at the same path still does."""

    project, _repository, tree, _plan = _routed_slot(
        tmp_path, config={"cache_globs": ["rs/target", "vibe-talk/target"]}
    )
    audited = _audit(project, tmp_path)
    assert audited.returncode == 0, audited.stdout + audited.stderr
    assert "crosses a symlink" not in audited.stdout + audited.stderr
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (tree / "rs" / "target").unlink()
    (tree / "rs" / "target").symlink_to(foreign)
    refused = _audit(project, tmp_path)
    assert "crosses a symlink" in refused.stdout + refused.stderr, refused.stdout + refused.stderr


def _dead_routed_slot(tmp_path: Path, *, submodule: bool) -> tuple[Path, Path, targetroute.Plan]:
    project, repository, tree, plan = _routed_slot(tmp_path, submodule=submodule)
    commit_task(repository, tree, "suite/one")
    _die(project)
    return project, tree, plan


@pytest.mark.parametrize("dry_run", [True, False])
def test_rust_recycle_keeps_exact_links_through_the_clean_submodule_route_included(
    tmp_path: Path, dry_run: bool
) -> None:
    """Recycle of a slot whose `ext/minibeads` is a populated submodule with a routed `target`:
    it neither refuses (preflight and actual alike) nor archives the links, the clean leaves them
    and their stores exactly as they were, and the tool reports no real target afterwards."""

    project, tree, plan = _dead_routed_slot(tmp_path, submodule=True)
    assert (tree / "ext" / "minibeads" / ".git").exists(), "a populated submodule"
    before = _links(tree)
    assert set(before) == set(ROUTES)
    argument = ("--dry-run",) if dry_run else ()
    done = _recycle(project, *argument)
    assert done.returncode == 0, done.stdout + done.stderr
    assert "neither archived" not in done.stdout + done.stderr
    assert _links(tree) == before, "every link survives, pointing where it did"
    for route in ROUTES:
        assert (plan.store(route) / "debug" / "artifact").read_bytes() == route.encode(), "stores untouched"
    assert targetroute.find_real_targets(tree) == []
    if not dry_run:
        # The clean's own manifest is all recycle records: no entry and no file for any repository,
        # so nothing was deleted or archived from the links.
        (manifest,) = (control_directory(project) / "wrkslots-salvage").glob("**/recycle-clean-manifest.json")
        recorded = json.loads(manifest.read_text(encoding="utf-8"))
        assert [(item["name"], item["entries"], item["files"]) for item in recorded["repositories"]] == [
            ("product", [], []),
            ("product/ext/minibeads", [], []),
        ]
        assert not list(control_directory(project).glob("**/*.tar*")), "no ignored-files archive"
        assert (tree / "ext" / "minibeads" / "mb.txt").is_file()


def test_rust_recycle_still_refuses_a_foreign_link_and_a_link_with_a_corrupt_marker(tmp_path: Path) -> None:
    project, tree, plan = _dead_routed_slot(tmp_path, submodule=True)
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    link = tree / "ext" / "minibeads" / "target"
    link.unlink()
    link.symlink_to(foreign)
    refused = _recycle(project)
    assert refused.returncode != 0 and "neither archived, provisioned" in refused.stdout + refused.stderr
    assert link.is_symlink() and os.readlink(link) == str(foreign), "a refusal changed nothing"
    link.unlink()
    link.symlink_to(plan.store("ext/minibeads/target"))
    (plan.tree_root / targetroute.MARKER).write_text("{not json", encoding="utf-8")
    corrupt = _recycle(project, "--dry-run")
    assert corrupt.returncode != 0, "a corrupt marker is not an exact link"
    (plan.tree_root / targetroute.MARKER).write_text(
        json.dumps({"checkout": str(plan.checkout), "schema": targetroute.SCHEMA}), encoding="utf-8"
    )
    assert _recycle(project, "--dry-run").returncode == 0
