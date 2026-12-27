"""Routed links and provisioning snapshots, flat slots and finish's status in the Rust edition (#3472).

What the first Rust tests (`test_targetroute_rust.py`) did not reach, from the third cold review:

* an exact routed link is never recorded as provisioned output, at create (the documented
  post-checkout or post-provision route during `git worktree add`) and at recycle, so the next
  lane that cleans a target can still finish; a FOREIGN link a hook makes at a path that merely
  looks routed is recorded, and the existing changed-provisioned refusal still catches it;
* a flat-layout slot (the checkout is the slot directory) routes, finishes, audits, recycles and
  removes like a nested one;
* finish drops an exact link that git reports as untracked (its ignore line was lost), and refuses
  a foreign symlink that sits at a path a cache glob names.

Every sequence runs the Rust edition's own commands; the routes come from the tool's `ensure`.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from wrkslots import targetroute
from wrkslots.tests.test_build_cache_roots_rust import _rust
from wrkslots.tests.test_create_write_rust import _empty_fixture, _rust_create
from wrkslots.tests.test_lifecycle import command, commit_task, control_directory, git
from wrkslots.tests.test_recycle import row
from wrkslots.tests.test_targetroute_rust import (
    ROUTES,
    _audit,
    _die,
    _finish,
    _links,
    _no_host_gates,  # noqa: F401  (an autouse fixture, imported so it applies here too)
    _recycle,
    _remove,
    _routed_slot,
)

pytestmark = pytest.mark.ordinary_environment(
    reason="remove and recycle run the live slot-use census over /proc (#2946)"
)

PY_DIR = Path(targetroute.__file__).resolve().parent.parent


def _hook(*routes: str, extra: str = "") -> str:
    """A post-provision hook that routes the slot while create is still running."""

    flags = " ".join(f"--route {route}" for route in routes)
    return (
        f"{extra}mkdir -p {' '.join(sorted({route.split('/')[0] for route in routes}))} && "
        f"WRKSLOTS_TARGET_ROUTE_ALLOW_SAME_FILESYSTEM=1 PYTHONPATH={PY_DIR} "
        f'{sys.executable} -m wrkslots.targetroute ensure --checkout "$PWD" {flags}'
    )


def _hooked_root(tmp_path: Path, hook: str, *, extra_config: str = "") -> Path:
    root = _empty_fixture(tmp_path / "hooked")
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text(encoding="utf-8")
        + f"build_cache_root: {tmp_path / 'targets'}\npost_provision_hooks:\n  - '{hook}'\n{extra_config}",
        encoding="utf-8",
    )
    return root


def _provisioned_paths(root: Path, slot: str) -> list[str]:
    document = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text(encoding="utf-8"))
    (record,) = [item for item in document["slots"] if item["slot"] == slot]
    return [entry["path"] for entry in record["checkouts"][0].get("provisioned", [])]


def _finish_b(root: Path, generation: str = "1") -> subprocess.CompletedProcess[str]:
    return _rust(
        root, "finish", "slot-b", "--agent", "agent-new", "--owner-pid", str(os.getpid()),
        "--expected-generation", generation, "--validation", "pytest",
    )


def test_a_slot_routed_during_create_finishes_after_a_target_is_cleaned(tmp_path: Path) -> None:
    """Hook at create -> `cargo clean` -> finish. The routes the hook made are kept cache links, so
    provisioning records none of them, and removing one the way `cargo clean` does leaves nothing
    recorded to be found changed."""

    root = _hooked_root(tmp_path, _hook("rs/target", "vibe-talk/target"))
    created = _rust_create(root)
    assert created.returncode == 0, created.stdout + created.stderr
    tree = root / "worktrees" / "slot-b" / "repo"
    assert (tree / "rs" / "target").is_symlink() and (tree / "vibe-talk" / "target").is_symlink()
    assert not any("target" in path for path in _provisioned_paths(root, "slot-b")), _provisioned_paths(
        root, "slot-b"
    )
    (tree / "rs" / "target").unlink()  # what `cargo clean` does to a link
    finished = _finish_b(root)
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert (tree / "vibe-talk" / "target").is_symlink()


def test_a_foreign_link_a_hook_makes_at_a_routed_looking_path_is_recorded_and_guarded(tmp_path: Path) -> None:
    """Only an EXACT link is kept out of the snapshot. A link a hook makes to a path shaped like a
    store (`.../trees/<key>/routes/rs/target`) under some other base is provisioned output, so its
    removal is caught by the changed-provisioned refusal as before."""

    lookalike = tmp_path / "foreign" / "trees" / "key-0000" / "routes" / "rs" / "target"
    lookalike.mkdir(parents=True)
    root = _hooked_root(tmp_path, f"mkdir -p rs && ln -s {lookalike} rs/target")
    created = _rust_create(root)
    assert created.returncode == 0, created.stdout + created.stderr
    tree = root / "worktrees" / "slot-b" / "repo"
    assert "rs/target" in _provisioned_paths(root, "slot-b")
    (tree / "rs" / "target").unlink()
    refused = _finish_b(root)
    assert refused.returncode != 0
    assert "provisioned path changed: rs/target" in refused.stdout + refused.stderr, refused.stdout + refused.stderr


def test_recycle_then_adopt_then_clean_then_finish_in_the_rust_edition(tmp_path: Path) -> None:
    """The next lane adopts generation 2 of a recycled routed slot (all three routes, a populated
    submodule route included), cleans one target, and finishes: recycle recorded none of the links
    as provisioned output."""

    project, repository, tree, plan = _routed_slot(tmp_path, submodule=True)
    commit_task(repository, tree, "suite/one")
    _die(project)
    done = _recycle(project)
    assert done.returncode == 0, done.stdout + done.stderr
    current = row(project)
    assert current["generation"] == 2
    checkouts = current["checkouts"]
    assert isinstance(checkouts, list)
    recorded = [item["path"] for item in checkouts[0].get("provisioned", [])]
    assert not any("target" in path for path in recorded), recorded
    adopted = command(
        project, "adopt", "slot01", "--agent", "muse-2", "--owner-pid", str(os.getpid()),
        "--expected-generation", "2",
    )
    assert adopted.returncode == 0, adopted.stdout + adopted.stderr
    (tree / "rs" / "target").unlink()
    finished = _rust(
        project, "finish", "slot01", "--agent", "muse-2", "--owner-pid", str(os.getpid()),
        "--expected-generation", "2", "--validation", "pytest",
    )
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert (tree / "vibe-talk" / "target").is_symlink() and (tree / "ext" / "minibeads" / "target").is_symlink()
    assert (plan.store("vibe-talk/target") / "debug" / "artifact").is_file()


@pytest.mark.parametrize("state", ["populated", "dangling"])
def test_a_flat_layout_slot_audits_finishes_and_removes(tmp_path: Path, state: str) -> None:
    """The checkout is the slot directory, so its logical path is the slot's own with no trailing
    separator: the marker names it, and the links are exact."""

    project, _repository, tree, plan = _routed_slot(tmp_path, layout="flat")
    assert tree.name == "slot01" and plan.checkout == tree
    if state == "dangling":
        import shutil

        shutil.rmtree(plan.tree_root)
    before = _links(tree)
    assert set(before) == set(ROUTES)
    audited = _audit(project, tmp_path)
    assert audited.returncode == 0, audited.stdout + audited.stderr
    finished = _finish(project)
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert _links(tree) == before
    _die(project)
    removed = _remove(project)
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not tree.exists() and not plan.cache_slot_root.exists()


def test_a_flat_layout_slot_recycles_keeping_its_links(tmp_path: Path) -> None:
    project, repository, tree, plan = _routed_slot(tmp_path, layout="flat")
    commit_task(repository, tree, "suite/one")
    _die(project)
    before = _links(tree)
    for argument in (("--dry-run",), ()):
        done = _recycle(project, *argument)
        assert done.returncode == 0, done.stdout + done.stderr
    assert _links(tree) == before
    for route in ROUTES:
        assert (plan.store(route) / "debug" / "artifact").is_file()
    assert control_directory(project).is_dir()


def _drop_exclude_lines(tree: Path) -> None:
    common = Path(git(tree, "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip())
    exclude = common / "info" / "exclude"
    kept = [line for line in exclude.read_text(encoding="utf-8").splitlines() if "target" not in line]
    exclude.write_text("\n".join(kept) + "\n", encoding="utf-8")


def test_finish_takes_an_exact_link_whose_ignore_rule_was_lost(tmp_path: Path) -> None:
    """With no rule ignoring it, git reports the link as untracked (`? rs/target`). It is still the kept
    cache link it was; a fact both editions know does not depend on an ignore file surviving."""

    project, _repository, tree, _plan = _routed_slot(tmp_path)
    _drop_exclude_lines(tree)
    assert "?? rs/target" in git(tree, "status", "--porcelain", "--untracked-files=all").stdout
    finished = _finish(project)
    assert finished.returncode == 0, finished.stdout + finished.stderr


def test_finish_refuses_a_foreign_link_untracked_by_a_lost_ignore_rule(tmp_path: Path) -> None:
    project, _repository, tree, _plan = _routed_slot(tmp_path)
    _drop_exclude_lines(tree)
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (tree / "rs" / "target").unlink()
    (tree / "rs" / "target").symlink_to(foreign)
    refused = _finish(project)
    assert refused.returncode != 0 and "rs/target" in refused.stdout + refused.stderr


def test_finish_refuses_a_foreign_symlink_at_a_cache_glob_and_takes_an_exact_one(tmp_path: Path) -> None:
    """The status pathspecs exclude a cache glob's paths before anyone judges them, so a foreign link
    there used to finish clean. It is refused by name now, and an exact link at the same glob passes."""

    project, _repository, tree, _plan = _routed_slot(
        tmp_path, config={"cache_globs": ["rs/target", "vibe-talk/target"]}
    )
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    link = tree / "vibe-talk" / "target"
    exact_target = os.readlink(link)
    link.unlink()
    link.symlink_to(foreign)
    refused = _finish(project)
    text = refused.stdout + refused.stderr
    assert refused.returncode != 0 and "vibe-talk/target" in text and "not a routed link" in text, text
    assert os.readlink(link) == str(foreign), "a refusal changes nothing"
    link.unlink()
    link.symlink_to(exact_target)
    finished = _finish(project)
    assert finished.returncode == 0, finished.stdout + finished.stderr


def test_finish_keeps_a_cache_symlink_provisioning_recorded(tmp_path: Path) -> None:
    """A hook links `.mypy_cache` to a shared cache and the host lists it in `cache_globs`. Provisioning
    recorded the link, so refusing it as a foreign cache link would leave no legal next step (removing
    it is a changed provisioned path): an unchanged provisioned symlink is exempt."""

    shared = tmp_path / "shared-mypy"
    shared.mkdir()
    root = _hooked_root(tmp_path, f"ln -s {shared} .mypy_cache", extra_config="cache_globs:\n  - .mypy_cache\n")
    created = _rust_create(root)
    assert created.returncode == 0, created.stdout + created.stderr
    tree = root / "worktrees" / "slot-b" / "repo"
    assert (tree / ".mypy_cache").is_symlink() and ".mypy_cache" in _provisioned_paths(root, "slot-b")
    finished = _finish_b(root)
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert (tree / ".mypy_cache").is_symlink() and not any(shared.iterdir())


@pytest.mark.parametrize("discard", [False, True])
def test_finish_refuses_a_foreign_link_under_an_ignored_parent_directory(tmp_path: Path, discard: bool) -> None:
    """Git collapses an ignored parent (`build/`) into one status line and never names a link below it;
    the cache path is found on the filesystem as the Python edition does, so the refusal holds with
    and without --discard-ignored, and nothing is recorded or removed."""

    project, _repository, tree, _plan = _routed_slot(tmp_path, config={"cache_globs": ["build/cache"]})
    exclude = Path(git(tree, "rev-parse", "--path-format=absolute", "--git-path", "info/exclude").stdout.strip())
    with exclude.open("a", encoding="utf-8") as handle:
        handle.write("build/\n")
    foreign = tmp_path / "elsewhere"
    foreign.mkdir()
    (foreign / "keep").write_text("mine\n", encoding="utf-8")
    (tree / "build").mkdir()
    (tree / "build" / "cache").symlink_to(foreign)
    extra = ("--discard-ignored",) if discard else ()
    refused = _rust(
        project, "finish", "slot01", "--agent", "agent-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1", "--validation", "pytest", *extra,
    )
    text = refused.stdout + refused.stderr
    assert refused.returncode != 0 and "build/cache" in text and "not a routed link" in text, text
    assert (foreign / "keep").read_text(encoding="utf-8") == "mine\n"
    assert (tree / "build" / "cache").is_symlink()

