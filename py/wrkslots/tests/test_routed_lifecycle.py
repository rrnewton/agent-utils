"""A routed slot completes its whole lifecycle in the Python edition (#3472 target-output-enforcement).

A routed checkout keeps no `target` directory, only a link into the central build cache. The
lifecycle commands know that link as a fact: its lexical target is the store the configuration
derives for that checkout and route, in a tree root whose marker names the checkout. Nothing is
configured for it (no `provisioned_allowlist`, no `pre_remove_hooks`, nothing in `cache_globs`), the
populated submodule route `ext/minibeads/target` is routed too, and every other symlink keeps today's
refusal. The Rust edition's commands are pinned in `test_targetroute_rust.py`.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

import pytest

from wrkslots import cli, targetroute
from wrkslots.tests.test_lifecycle import (
    checkout,
    command,
    commit_task,
    create,
    finish,
    git,
    make_project,
    mark_owner_dead,
    raw_command_with_census_authority_stub,
    remove,
    set_liveness,
    update_configuration,
)

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2946)"
)

ROUTES = targetroute.DEFAULT_ROUTES


@pytest.fixture(autouse=True)
def no_host_gates(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "gate-admission"))


@dataclass(frozen=True)
class Routed:
    project: Path
    repository: Path
    tree: Path
    plan: targetroute.Plan


def add_minibeads_submodule(tmp_path: Path, project: Path, repository: Path) -> None:
    """The submodule this repository really has at `ext/minibeads`, populated in every new slot."""

    remote = tmp_path / "minibeads.git"
    source = tmp_path / "minibeads-source"
    subprocess.run(["git", "init", "--bare", "--initial-branch=main", str(remote)], check=True, capture_output=True, text=True)
    subprocess.run(["git", "clone", str(remote), str(source)], check=True, capture_output=True, text=True)
    git(source, "config", "user.name", "Wrkslots Test")
    git(source, "config", "user.email", "wrkslots@example.invalid")
    (source / "mb.txt").write_text("minibeads sentinel\n", encoding="utf-8")
    git(source, "add", "mb.txt")
    git(source, "commit", "-m", "minibeads base")
    git(source, "push", "-u", "origin", "main")
    (repository / "ext").mkdir()
    git(repository, "-c", "protocol.file.allow=always", "submodule", "add", str(remote), "ext/minibeads")
    git(repository, "commit", "-am", "add minibeads")
    git(repository, "push", "origin", "main")
    update_configuration(
        project, post_provision_hooks=["git -c protocol.file.allow=always submodule update --init --recursive"]
    )
    git(repository, "-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive")


def routed_project(tmp_path: Path, *, cache_globs: tuple[str, ...] = ()) -> Routed:
    """slot01 with a populated `ext/minibeads` submodule and all three default routes created and built
    into, with the lifecycle configuration of a plain host: only a build cache base."""

    project, repository, _remote = make_project(tmp_path, cache_globs=cache_globs)
    add_minibeads_submodule(tmp_path, project, repository)
    update_configuration(project, build_cache_root=str(tmp_path / "targets"))
    assert create(project).returncode == 0
    tree = checkout(project)
    for directory in ("rs", "vibe-talk"):
        (tree / directory).mkdir(exist_ok=True)
    plan = targetroute.plan_from_config(tree, project)
    results = targetroute.ensure(plan, ROUTES, allow_same_filesystem=True)
    assert [item.state for item in results] == ["created"] * 3, results
    for route in ROUTES:
        (plan.store(route) / "debug").mkdir()
        (plan.store(route) / "debug" / "artifact").write_bytes(b"x" * 8192)
        assert (tree / route).is_symlink()
    return Routed(project, repository, tree, plan)


def links_intact(routed: Routed) -> None:
    for route in ROUTES:
        link = routed.tree / route
        assert link.is_symlink() and Path(os.readlink(link)) == routed.plan.store(route), route
        assert (routed.plan.store(route) / "debug" / "artifact").read_bytes() == b"x" * 8192, route


def status_lines(tree: Path) -> list[str]:
    return git(tree, "status", "--porcelain").stdout.splitlines()


def test_the_checkout_reads_clean_with_every_route_in_place(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    assert status_lines(routed.tree) == []
    assert (routed.tree / "ext" / "minibeads" / "mb.txt").is_file()


def test_audit_and_clean_caches_know_the_links_and_count_the_stores(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    audit = command(routed.project, "audit")
    assert audit.returncode == 0, audit.stdout + audit.stderr
    assert "crosses a symlink" not in audit.stdout + audit.stderr
    dry = command(routed.project, "clean-caches", "--dry-run", "--format", "json")
    assert dry.returncode == 0, dry.stdout + dry.stderr
    (row,) = json.loads(dry.stdout)["slots"]
    assert row["paths"] == [] and row["cache_error"] is None and row["action"] == "REPORT", row
    assert row["routed_target_bytes"] >= 3 * 8192, row
    links_intact(routed)


def test_clean_caches_with_the_hosts_cache_globs_skips_the_links_and_removes_nothing_through_them(tmp_path: Path) -> None:
    """A host that still lists the routed paths in `cache_globs` (the old documented shape) neither
    refuses nor deletes through the link."""

    routed = routed_project(tmp_path, cache_globs=("rs/target", "vibe-talk/target"))
    audit = command(routed.project, "audit")
    assert audit.returncode == 0, audit.stdout + audit.stderr
    dry = command(routed.project, "clean-caches", "--dry-run", "--format", "json")
    assert dry.returncode == 0, dry.stdout + dry.stderr
    (row,) = json.loads(dry.stdout)["slots"]
    assert row["paths"] == [] and row["cache_error"] is None, row
    mark_owner_dead(routed.project)
    set_liveness(routed.project, "dead")
    applied = command(routed.project, "clean-caches", "--only", "slot01", "--format", "json")
    assert applied.returncode == 0, applied.stdout + applied.stderr
    links_intact(routed)


def test_finish_accepts_the_links_with_no_configuration_and_still_refuses_a_foreign_link(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (foreign / "keep").write_text("mine\n", encoding="utf-8")
    link = routed.tree / "rs" / "target"
    link.unlink()
    link.symlink_to(foreign)
    refused = finish(routed.project)
    assert refused.returncode != 0 and "rs/target" in refused.stdout + refused.stderr, refused.stdout + refused.stderr
    assert (foreign / "keep").read_text(encoding="utf-8") == "mine\n"
    link.unlink()
    link.symlink_to(routed.plan.store("rs/target"))
    done = finish(routed.project)
    assert done.returncode == 0, done.stdout + done.stderr
    links_intact(routed)


def test_a_link_whose_marker_names_another_checkout_is_foreign(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    marker = routed.plan.tree_root / targetroute.MARKER
    recorded = json.loads(marker.read_text(encoding="utf-8"))
    recorded["checkout"] = str(tmp_path / "some-other-checkout")
    marker.write_text(json.dumps(recorded), encoding="utf-8")
    refused = finish(routed.project)
    assert refused.returncode != 0 and "target" in refused.stdout + refused.stderr, refused.stdout + refused.stderr


@pytest.mark.parametrize("mode", ["healthy", "dangling", "switch-off"])
def test_a_finished_routed_slot_removes_with_no_hook_whatever_the_store_or_the_switch(tmp_path: Path, mode: str) -> None:
    routed = routed_project(tmp_path)
    env: dict[str, str] | None = None
    if mode == "dangling":
        # The store is gone (a reclaimed cache root): the links dangle, and remove still drops them.
        import shutil

        shutil.rmtree(routed.plan.tree_root)
        assert all(not (routed.tree / route).exists() and (routed.tree / route).is_symlink() for route in ROUTES)
    if mode == "switch-off":
        env = {targetroute.SWITCH: "off"}
    done = finish(routed.project, env=env)
    assert done.returncode == 0, done.stdout + done.stderr
    mark_owner_dead(routed.project)
    set_liveness(routed.project, "dead")
    removed = command(
        routed.project, "remove", "slot01", "--coordinator-pid", str(os.getpid()), "--expected-generation", "1", env=env
    )
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not routed.tree.exists()
    assert not routed.plan.cache_slot_root.exists(), "the slot's cache root, tree roots included, went with the slot"


def test_a_refused_remove_leaves_every_route_in_place(tmp_path: Path) -> None:
    """Nothing unroutes a slot before a refusal: one foreign link at a routed path refuses the removal,
    and the exact links and every store beside it are exactly as they were."""

    routed = routed_project(tmp_path)
    assert finish(routed.project).returncode == 0
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (foreign / "keep").write_text("mine\n", encoding="utf-8")
    link = routed.tree / "vibe-talk" / "target"
    link.unlink()
    link.symlink_to(foreign)
    mark_owner_dead(routed.project)
    set_liveness(routed.project, "dead")
    refused = remove(routed.project)
    assert refused.returncode != 0, refused.stdout + refused.stderr
    assert "vibe-talk/target" in refused.stdout + refused.stderr
    assert routed.tree.is_dir() and link.is_symlink() and (foreign / "keep").is_file()
    for route in ("rs/target", "ext/minibeads/target"):
        assert (routed.tree / route).is_symlink() and Path(os.readlink(routed.tree / route)) == routed.plan.store(route)
        assert (routed.plan.store(route) / "debug" / "artifact").is_file()


def commit_and_recycle(routed: Routed, *extra: str) -> subprocess.CompletedProcess[str]:
    commit_task(routed.repository, routed.tree, "codex/task")
    mark_owner_dead(routed.project)
    return raw_command_with_census_authority_stub(
        routed.project, "recycle", "slot01", "--agent", "codex-1", "--to-agent", "muse-2", "--task", "task-next",
        "--purpose", "the next lane's work", "--expected-generation", "1", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()), *extra,
    )


def test_recycle_preflights_and_keeps_every_link_including_the_submodule_route(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    preflight = commit_and_recycle(routed, "--preflight", "--json")
    assert preflight.returncode == 0, preflight.stdout + preflight.stderr
    links_intact(routed)
    done = commit_and_recycle_again(routed)
    assert done.returncode == 0, done.stdout + done.stderr
    links_intact(routed)
    assert status_lines(routed.tree) == []
    payload = json.loads(done.stdout)
    archived = [name for item in payload["ignored"]["archives"] for name in [item["path"]]]
    assert not any("target" in name for name in archived), archived


def commit_and_recycle_again(routed: Routed) -> subprocess.CompletedProcess[str]:
    return raw_command_with_census_authority_stub(
        routed.project, "recycle", "slot01", "--agent", "codex-1", "--to-agent", "muse-2", "--task", "task-next",
        "--purpose", "the next lane's work", "--expected-generation", "1", "--coordinator-authorized",
        "--coordinator-pid", str(os.getpid()), "--json",
    )


def test_recycle_still_refuses_a_foreign_link_at_a_routed_path(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    link = routed.tree / "ext" / "minibeads" / "target"
    link.unlink()
    link.symlink_to(foreign)
    refused = commit_and_recycle(routed, "--preflight", "--json")
    assert refused.returncode != 0, refused.stdout + refused.stderr
    assert "target" in refused.stdout + refused.stderr
    assert link.is_symlink() and Path(os.readlink(link)) == foreign


def test_the_loaded_configuration_agrees_with_the_tool_on_what_an_exact_link_is(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    config = cli._load_config(str(routed.project), "testhost")
    for route in ROUTES:
        assert cli._exact_routed_link(config, routed.tree / route), route
    outside = tmp_path / "plain-target"
    outside.mkdir()
    foreign = routed.tree / "rs" / "other" / "target"
    foreign.parent.mkdir()
    foreign.symlink_to(outside)
    assert not cli._exact_routed_link(config, foreign)
    assert not cli._exact_routed_link(config, routed.tree / "seed.txt")


def test_a_corrupt_marker_is_foreign_and_a_missing_one_is_still_exact(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    config = cli._load_config(str(routed.project), "testhost")
    link = routed.tree / "rs" / "target"
    marker = routed.plan.tree_root / targetroute.MARKER
    assert cli._exact_routed_link(config, link)
    marker.write_text("{not json", encoding="utf-8")
    assert not cli._exact_routed_link(config, link) and not targetroute.exact_routed_link(link, routed.plan)
    marker.write_text(json.dumps(["checkout", str(routed.tree)]), encoding="utf-8")
    assert not cli._exact_routed_link(config, link), "a marker that is not an object names no checkout"
    marker.unlink()
    assert cli._exact_routed_link(config, link), "a reclaimed marker leaves the link exact: dangling is exact"


def test_a_fenced_slot_is_judged_by_the_slot_it_was_routed_under(tmp_path: Path) -> None:
    """A removal renames the slot to `.<slot>.fenced.<generation>.<hash>` before it looks again; the store
    and the marker name the original slot, so the plan folds the fence back and keeps the physical path."""

    slots = tmp_path / "worktrees"
    logical_checkout = slots / "slot01" / "product"
    fenced_checkout = slots / f".slot01.fenced.3.{'a' * 32}" / "product"
    fenced_checkout.mkdir(parents=True)
    base = tmp_path / "targets"
    fenced = targetroute.derive_plan(fenced_checkout, base=base, project_slug="project-1", slots=slots)
    logical = targetroute.derive_plan(logical_checkout, base=base, project_slug="project-1", slots=slots)
    assert fenced.slot == "slot01" and fenced.checkout == logical.checkout
    assert fenced.tree_root == logical.tree_root and fenced.store("rs/target") == logical.store("rs/target")
    assert fenced.where == Path(os.path.realpath(fenced_checkout)) and logical.where == logical.checkout


# ---- the sequences a real deployment runs --------------------------------------------------------

PY_DIR = Path(__file__).resolve().parents[2]


def hooked_project(tmp_path: Path, *, layout: str | None = None) -> tuple[Path, Path, Path]:
    """A project whose post-provision hook routes every new slot, as the guide tells a host to (the
    documented deployment): `rs/` and `vibe-talk/` exist in the repository, `ext/minibeads` is a
    populated submodule, and the hook runs `targetroute ensure` on the checkout during create."""

    project, repository, _remote = make_project(tmp_path, layout=layout)
    for directory in ("rs", "vibe-talk"):
        (repository / directory).mkdir()
        (repository / directory / ".keep").write_text("", encoding="utf-8")
    git(repository, "add", "rs", "vibe-talk")
    git(repository, "commit", "-m", "route parents")
    git(repository, "push", "origin", "main")
    add_minibeads_submodule(tmp_path, project, repository)
    hook = (
        f"{targetroute.FIXTURE_SWITCH}=1 PYTHONPATH={PY_DIR} {sys.executable} -m wrkslots.targetroute "
        'ensure --checkout "$WRKSLOTS_CHECKOUT"'
    )
    update_configuration(
        project,
        build_cache_root=str(tmp_path / "targets"),
        post_provision_hooks=["git -c protocol.file.allow=always submodule update --init --recursive", hook],
    )
    assert create(project).returncode == 0
    return project, repository, checkout(project)


def provisioned_paths(project: Path) -> list[str]:
    config = cli._load_config(str(project), "testhost")
    (record,) = cli._load_active(config).slots
    return [entry.path for item in record.checkouts for entry in item.provisioned]


@pytest.mark.parametrize("layout", ["nested", "flat"])
def test_a_slot_routed_while_it_is_created_finishes_after_a_clean(tmp_path: Path, layout: str) -> None:
    """The documented hook routes a slot during create; a later `cargo clean` removes a link, and the
    provisioning snapshot must not have recorded it (finish would refuse a changed provisioned path)."""

    project, _repository, tree = hooked_project(tmp_path, layout=layout)
    links = [tree / route for route in ROUTES]
    assert all(link.is_symlink() for link in links), [str(link) for link in links]
    assert not [path for path in provisioned_paths(project) if path.endswith("target")]
    for link in links[:2]:
        link.unlink()
    done = finish(project)
    assert done.returncode == 0, done.stdout + done.stderr


def test_recycle_then_adopt_then_a_clean_then_finish(tmp_path: Path) -> None:
    routed = routed_project(tmp_path)
    done = commit_and_recycle(routed, "--json")
    assert done.returncode == 0, done.stdout + done.stderr
    links_intact(routed)
    assert not [path for path in provisioned_paths(routed.project) if path.endswith("target")]
    adopted = command(
        routed.project, "adopt", "slot01", "--agent", "muse-2", "--owner-pid", str(os.getpid()), "--expected-generation", "2"
    )
    assert adopted.returncode == 0, adopted.stdout + adopted.stderr
    (routed.tree / "rs" / "target").unlink()
    finished = command(
        routed.project, "finish", "slot01", "--agent", "muse-2", "--owner-pid", str(os.getpid()),
        "--expected-generation", "2", "--validation", "pytest",
    )
    assert finished.returncode == 0, finished.stdout + finished.stderr


def test_an_untracked_exact_link_does_not_block_finish(tmp_path: Path) -> None:
    """The ignore rule `ensure` wrote can be lost; the link is still a fact, not untracked work."""

    routed = routed_project(tmp_path)
    exclude = Path(git(routed.tree, "rev-parse", "--path-format=absolute", "--git-path", "info/exclude").stdout.strip())
    exclude.write_text("", encoding="utf-8")
    assert any(line.startswith("? ") or line.startswith("?? ") for line in status_lines(routed.tree)), status_lines(routed.tree)
    done = finish(routed.project)
    assert done.returncode == 0, done.stdout + done.stderr


def test_finish_keeps_an_exact_link_at_a_configured_cache_path(tmp_path: Path) -> None:
    routed = routed_project(tmp_path, cache_globs=("rs/target", "vibe-talk/target"))
    done = finish(routed.project)
    assert done.returncode == 0, done.stdout + done.stderr
    links_intact(routed)


def test_finish_refuses_a_foreign_link_at_a_configured_cache_path(tmp_path: Path) -> None:
    """The status pathspecs exclude a configured cache glob before anyone judges what sits there; a
    foreign symlink under a glob finished clean while audit, recycle and remove refused it."""

    routed = routed_project(tmp_path, cache_globs=("rs/target", "vibe-talk/target"))
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    link = routed.tree / "vibe-talk" / "target"
    link.unlink()
    link.symlink_to(foreign)
    refused = finish(routed.project)
    text = refused.stdout + refused.stderr
    assert refused.returncode != 0 and "vibe-talk/target" in text and "not a routed link" in text, text
    assert link.is_symlink() and not any(foreign.iterdir())


def test_finish_keeps_a_cache_symlink_provisioning_recorded(tmp_path: Path) -> None:
    """A post-provision hook links `.mypy_cache` to a shared cache and the host lists it in `cache_globs`.
    Provisioning recorded the link, so refusing it as a foreign cache link would leave no legal next step
    (removing it is a changed provisioned path): an unchanged provisioned symlink is exempt."""

    project, _repository, _remote = make_project(tmp_path, cache_globs=(".mypy_cache",))
    shared = tmp_path / "shared-mypy"
    shared.mkdir()
    update_configuration(project, post_provision_hooks=[f"ln -s {shared} .mypy_cache"])
    assert create(project).returncode == 0
    tree = checkout(project)
    assert (tree / ".mypy_cache").is_symlink()
    assert ".mypy_cache" in provisioned_paths(project)
    done = finish(project)
    assert done.returncode == 0, done.stdout + done.stderr
    assert (tree / ".mypy_cache").is_symlink() and not any(shared.iterdir())


@pytest.mark.parametrize("discard", [False, True])
def test_finish_refuses_a_foreign_link_under_an_ignored_parent_directory(tmp_path: Path, discard: bool) -> None:
    """Git collapses an ignored parent (`build/`) into one status line and never names a link below it;
    the cache path is found on the filesystem, so the refusal holds with and without --discard-ignored."""

    project, _repository, _remote = make_project(tmp_path, cache_globs=("build/cache",))
    assert create(project).returncode == 0
    tree = checkout(project)
    exclude = Path(git(tree, "rev-parse", "--path-format=absolute", "--git-path", "info/exclude").stdout.strip())
    exclude.write_text("build/\n", encoding="utf-8")
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (foreign / "keep").write_text("mine\n", encoding="utf-8")
    (tree / "build").mkdir()
    (tree / "build" / "cache").symlink_to(foreign)
    extra = ("--discard-ignored",) if discard else ()
    refused = command(
        project, "finish", "slot01", "--agent", "codex-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1", "--validation", "pytest", *extra,
    )
    text = refused.stdout + refused.stderr
    assert refused.returncode != 0 and "build/cache" in text and "not a routed link" in text, text
    assert (foreign / "keep").read_text(encoding="utf-8") == "mine\n"

