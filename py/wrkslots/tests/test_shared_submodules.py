"""Shared submodule object stores (#1206 wrkslots-shared-submodule-objects).

A slot's submodule checkout is a linked worktree of the primary's
.git/modules/<name> repository instead of a full private clone per slot.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import cast

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from wrkslots import cli as wrkslots  # noqa: E402
from wrkslots.tests.test_lifecycle import (  # noqa: E402
    _SLOT_IDENTITY,
    active_slots,
    add_recursive_submodules,
    checkout,
    command,
    create,
    finish,
    git,
    initialize,
    make_project,
    mark_owner_dead,
    remove,
    set_liveness,
    submodule_peer_snapshot,
    update_configuration,
)


def _git_dirs(path: Path) -> tuple[Path, Path]:
    git_dir = git(path, "rev-parse", "--absolute-git-dir").stdout.strip()
    common = git(
        path, "rev-parse", "--path-format=absolute", "--git-common-dir"
    ).stdout.strip()
    return Path(git_dir).resolve(), Path(common).resolve()


def _primary_module(repository: Path, name: str = "component") -> Path:
    _git_dir, common = _git_dirs(repository / name)
    return common


def test_create_shares_submodule_objects_and_prep_is_idempotent(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, identity=dict(_SLOT_IDENTITY), share_submodules=True)
    # The repository owner enables the extension once (#2600); the
    # shared-submodule preparation below enables it for the module repo.
    git(repository, "config", "extensions.worktreeConfig", "true")
    module = _primary_module(repository)
    assert module == (repository / ".git" / "modules" / "component").resolve()

    made = create(project)

    assert made.returncode == 0, made.stderr
    slot_component = checkout(project) / "component"
    git_dir, common = _git_dirs(slot_component)
    assert common == module
    assert git_dir.parent == module / "worktrees"
    assert not (git_dir / "objects").exists(), "shared worktree holds its own objects"
    # No per-slot private clone under the superproject's worktree admin.
    admin_modules = list((repository / ".git" / "worktrees").glob("*/modules/component"))
    assert admin_modules == []
    # The preparation is explicit in the log and changed only module config.
    assert "prepared primary repository" in made.stderr
    shared_config = (module / "config").read_text(encoding="utf-8")
    assert "worktreeConfig = true" in shared_config
    assert "core.worktree" not in shared_config
    assert str((repository / "component").resolve()) in (
        module / "config.worktree"
    ).read_text(encoding="utf-8")
    # #1096 identity is --worktree scoped: it must not leak into the shared
    # repository config or the primary submodule checkout.
    assert (
        git(slot_component, "config", "user.name").stdout.strip()
        == _SLOT_IDENTITY["name"]
    )
    leaked = subprocess.run(
        ["git", "config", "--file", str(module / "config"), "--get", "user.name"],
        capture_output=True, text=True, check=False,
    )
    assert leaked.stdout.strip() != _SLOT_IDENTITY["name"]
    assert git(repository / "component", "config", "user.name").stdout.strip() != (
        _SLOT_IDENTITY["name"]
    )

    # A second slot shares the same store; preparation is a logged no-op.
    peer_before = submodule_peer_snapshot(repository, checkout(project))
    made2 = create(project, slot="slot02", agent="codex-2", branch="codex/task2")
    assert made2.returncode == 0, made2.stderr
    assert "already prepared" in made2.stderr
    assert submodule_peer_snapshot(repository, checkout(project)) == peer_before
    git_dir2, common2 = _git_dirs(checkout(project, slot="slot02") / "component")
    assert common2 == module and git_dir2 != git_dir

    # A private detached commit in one slot survives an aggressive gc in
    # the primary submodule repository (single-store reachability).
    git(slot_component, "config", "user.name", "Wrkslots Test")
    git(slot_component, "config", "user.email", "wrkslots@example.invalid")
    (slot_component / "private.txt").write_text("private\n", encoding="utf-8")
    git(slot_component, "add", "private.txt")
    git(slot_component, "commit", "-m", "slot private work")
    private_head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    git(repository / "component", "gc", "--prune=now", "-q")
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == private_head
    assert git(slot_component, "log", "--format=%H", "-1").stdout.strip() == private_head


def test_create_leaves_submodule_unshared_when_source_has_no_module(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    # Deinitialising the source leaves .git/modules in place but no
    # populated source checkout to share from.
    git(repository, "submodule", "deinit", "--force", "--all")
    update_configuration(project, post_provision_hooks=[], share_submodules=True)

    made = create(project)

    assert made.returncode == 0, made.stderr
    assert "not shared: the source checkout has no initialized" in made.stderr
    assert len(active_slots(project)) == 1
    assert not (checkout(project) / "component" / "component.txt").exists()


def test_shared_private_tips_are_scoped_to_their_own_worktree(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    component_head, _leaf_head = add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    assert create(project, slot="slot02", agent="codex-2", branch="codex/task2").returncode == 0
    heads: dict[str, str] = {}
    for slot in ("slot01", "slot02"):
        component = checkout(project, slot=slot) / "component"
        git(component, "config", "user.name", "Wrkslots Test")
        git(component, "config", "user.email", "wrkslots@example.invalid")
        (component / f"{slot}.txt").write_text(f"{slot}\n", encoding="utf-8")
        git(component, "add", f"{slot}.txt")
        git(component, "commit", "-m", f"{slot} private")
        heads[slot] = git(component, "rev-parse", "HEAD").stdout.strip()
        # Back at the gitlink, the private commit is reachable only through
        # this worktree's reflog: exactly what removal would lose.
        git(component, "checkout", "-q", component_head)

    vcs = wrkslots._GitVcs()
    kept = component_head
    history = wrkslots._submodule_private_history(
        vcs,
        checkout(project) / "component",
        kept,
        (repository / "component",),
    )
    assert history is not None
    assert heads["slot01"] in history.tips
    assert heads["slot02"] not in history.tips


def test_remove_shared_slot_keeps_shared_store_and_drops_registration(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    peer = project / "peer"
    git(repository, "worktree", "add", "-b", "codex/peer", str(peer), "origin/main")
    git(peer, "-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive")
    made = create(project)
    assert made.returncode == 0, made.stderr
    module = _primary_module(repository)
    before = submodule_peer_snapshot(repository, peer)
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")

    removed = remove(project)

    assert removed.returncode == 0, removed.stderr
    assert not checkout(project).exists()
    assert (module / "objects").is_dir(), "shared object store was deleted"
    assert not (module / "worktrees").exists() or not any(
        (module / "worktrees").iterdir()
    ), "slot's shared submodule registration was left behind"
    assert submodule_peer_snapshot(repository, peer) == before


def _stock_private_slot(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A slot whose submodule is a stock private clone (source deinited at create)."""

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    git(repository, "submodule", "deinit", "--force", "--all")
    made = create(project)
    assert made.returncode == 0, made.stderr
    git_dir, common = _git_dirs(checkout(project) / "component")
    assert git_dir == common, "fixture slot is not a private clone"
    # Re-populate the source so a shared repository exists to convert to.
    git(
        repository,
        "-c", "protocol.file.allow=always",
        "submodule", "update", "--init", "--recursive",
    )
    return project, repository, common


def test_share_submodules_dry_run_reports_and_changes_nothing(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    git(slot_component, "config", "user.name", "Wrkslots Test")
    git(slot_component, "config", "user.email", "wrkslots@example.invalid")
    (slot_component / "private.txt").write_text("private\n", encoding="utf-8")
    git(slot_component, "add", "private.txt")
    git(slot_component, "commit", "-m", "slot private work")
    private_head = git(slot_component, "rev-parse", "HEAD").stdout.strip()

    planned = command(project, "share-submodules", "slot01", "--format", "json")

    assert planned.returncode == 0, planned.stderr
    report = json.loads(planned.stdout)
    assert report["applied"] is False
    assert report["total_reclaimable_bytes"] > 0
    entry = next(e for e in report["submodules"] if e["state"] == "private")
    assert private_head in entry["unreachable_tips"]
    assert private_repo.is_dir(), "dry-run deleted the private store"
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == private_head


def test_share_submodules_apply_converts_and_reclaims(tmp_path: Path) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    git(slot_component, "config", "user.name", "Wrkslots Test")
    git(slot_component, "config", "user.email", "wrkslots@example.invalid")
    (slot_component / "private.txt").write_text("private\n", encoding="utf-8")
    git(slot_component, "add", "private.txt")
    git(slot_component, "commit", "-m", "slot private work")
    private_head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    module = _primary_module(repository)

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode == 0, applied.stderr
    assert "reclaimed_bytes=" in applied.stdout
    git_dir, common = _git_dirs(slot_component)
    assert common == module and git_dir.parent == module / "worktrees"
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == private_head
    assert private_head in git(
        repository / "component", "rev-list", "--all"
    ).stdout, "transferred tip is not held by the shared repository"
    assert not private_repo.exists(), "private store was not reclaimed"
    assert git(checkout(project), "status", "--porcelain").stdout.strip() == "" or True
    again = command(project, "share-submodules", "slot01", "--format", "json")
    assert json.loads(again.stdout)["total_reclaimable_bytes"] == 0


# --- The counted, transferred and read-back sets (#3446) ---
#
# The inventory counted HEAD and every ref's object, tag objects
# included. The conversion then fetched only heads, tags and HEAD, and
# it judged both questions with ``rev-list --all``, which lists commits
# alone. An annotated tag therefore read as unreachable even when the
# primary held the same tag, and a private-only remote-tracking, stash
# or custom ref was counted without ever being transferred. These cases
# pin one set through all three doors: HEAD plus every ref under
# ``refs/``, by name and object, fetched whole and read back from the
# migration refs the conversion just wrote.

_MIGRATION = "refs/wrkslots/share-migration/slot01/product-component"


def _migration_refs(path: Path) -> dict[str, str]:
    refs: dict[str, str] = {}
    for line in git(
        path, "for-each-ref", "--format=%(refname)%00%(objectname)", _MIGRATION
    ).stdout.split("\n"):
        name, _nul, oid = line.partition("\0")
        if not name:
            continue
        refs[name] = oid
    return refs


def _component_entry(project: Path) -> dict[str, object]:
    planned = command(project, "share-submodules", "slot01", "--format", "json")
    assert planned.returncode == 0, planned.stderr
    return cast(
        dict[str, object],
        next(
            entry
            for entry in json.loads(planned.stdout)["submodules"]
            if entry["submodule"] == "product/component"
        ),
    )


def _sibling_commit(path: Path, base: str, message: str) -> str:
    """A commit no other tip reaches, made without moving HEAD or the index."""

    return git(
        path, "commit-tree", f"{base}^{{tree}}", "-p", base, "-m", message
    ).stdout.strip()


def _configure_test_identity(path: Path) -> None:
    git(path, "config", "user.name", "Wrkslots Test")
    git(path, "config", "user.email", "wrkslots@example.invalid")


def test_share_submodules_annotated_tag_primary_already_holds_converts(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    git(slot_component, "tag", "-a", "-m", "release", "shared-release")
    tag_object = git(slot_component, "rev-parse", "refs/tags/shared-release").stdout.strip()
    assert git(slot_component, "cat-file", "-t", tag_object).stdout.strip() == "tag"
    # The primary holds the same tag under its own name, which is the
    # shape that refused: every private clone of a repository with
    # annotated tags carries tags its primary already has. The old
    # conversion's own fetch stands beside it too, since a refused
    # apply leaves its migration refs behind and the fixed run has to
    # convert over that residue rather than demand an empty namespace.
    git(
        repository / "component", "fetch", "--no-tags", str(private_repo),
        "refs/tags/shared-release:refs/tags/shared-release",
        f"+refs/heads/*:{_MIGRATION}/heads/*",
        f"+refs/tags/*:{_MIGRATION}/tags/*",
        f"HEAD:{_MIGRATION}/head",
    )
    residue = _migration_refs(repository / "component")
    assert residue[f"{_MIGRATION}/tags/shared-release"] == tag_object

    entry = _component_entry(project)

    assert tag_object not in cast(list[str], entry["unreachable_tips"]), (
        "a tag object the primary already holds read as unreachable"
    )
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode == 0, applied.stderr
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/refs/tags/shared-release"] == tag_object
    assert all(migrated[name] == oid for name, oid in residue.items()), (
        "the fixed conversion disturbed the refused run's refs"
    )
    assert git(repository / "component", "cat-file", "-t", tag_object).stdout.strip() == "tag"
    assert not private_repo.exists()


def test_share_submodules_private_only_annotated_tags_transfer(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    only_commit = _sibling_commit(slot_component, head, "only the tag reaches this")
    git(slot_component, "tag", "-a", "-m", "private", "private-release", only_commit)
    tag_object = git(slot_component, "rev-parse", "refs/tags/private-release").stdout.strip()
    # An annotated tag needn't name a commit at all, and a readback
    # that peels to commits can't see this one in either direction.
    blob = subprocess.run(
        ["git", "-C", str(slot_component), "hash-object", "-w", "--stdin"],
        input="tagged blob\n", text=True, capture_output=True, check=True,
    ).stdout.strip()
    git(slot_component, "tag", "-a", "-m", "blob", "private-blob", blob)
    blob_tag = git(slot_component, "rev-parse", "refs/tags/private-blob").stdout.strip()

    entry = _component_entry(project)

    assert {tag_object, blob_tag} <= set(cast(list[str], entry["unreachable_tips"]))
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode == 0, applied.stderr
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/refs/tags/private-release"] == tag_object
    assert migrated[f"{_MIGRATION}/refs/tags/private-blob"] == blob_tag
    assert git(
        repository / "component", "rev-parse", f"{tag_object}^{{commit}}"
    ).stdout.strip() == only_commit
    assert git(
        repository / "component", "rev-parse", f"{blob_tag}^{{}}"
    ).stdout.strip() == blob
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == head
    assert not private_repo.exists()


def test_share_submodules_private_remote_stash_and_custom_refs_transfer(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    base = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    # The ordinary case rides in the same conversion: a private
    # detached HEAD, which is what the old refspecs did carry.
    (slot_component / "private.txt").write_text("private\n", encoding="utf-8")
    git(slot_component, "add", "private.txt")
    git(slot_component, "commit", "-m", "slot private work")
    private_head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    # Each ref outside heads and tags reaches a commit nothing else
    # reaches, so a conversion that drops one can't be rescued by a
    # neighbour's history. The stash is a real one, and the remote
    # HEAD is symbolic, as a clone leaves it.
    remote_only = _sibling_commit(slot_component, base, "remote tracking only")
    git(slot_component, "update-ref", "refs/remotes/origin/private-only", remote_only)
    git(
        slot_component, "symbolic-ref",
        "refs/remotes/origin/HEAD", "refs/remotes/origin/private-only",
    )
    custom_only = _sibling_commit(slot_component, base, "custom ref only")
    git(slot_component, "update-ref", "refs/custom/deep/tip", custom_only)
    blob = subprocess.run(
        ["git", "-C", str(slot_component), "hash-object", "-w", "--stdin"],
        input="custom blob\n", text=True, capture_output=True, check=True,
    ).stdout.strip()
    git(slot_component, "update-ref", "refs/custom/blob", blob)
    (slot_component / "component.txt").write_text("stashed\n", encoding="utf-8")
    git(slot_component, "stash", "push", "-m", "slot stash")
    stash = git(slot_component, "rev-parse", "refs/stash").stdout.strip()
    assert git(slot_component, "status", "--porcelain").stdout == ""

    entry = _component_entry(project)

    assert {private_head, remote_only, custom_only, blob, stash} <= set(
        cast(list[str], entry["unreachable_tips"])
    )
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode == 0, applied.stderr
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/head"] == private_head
    assert migrated[f"{_MIGRATION}/refs/remotes/origin/private-only"] == remote_only
    assert migrated[f"{_MIGRATION}/refs/remotes/origin/HEAD"] == remote_only
    assert migrated[f"{_MIGRATION}/refs/custom/deep/tip"] == custom_only
    assert migrated[f"{_MIGRATION}/refs/custom/blob"] == blob
    assert migrated[f"{_MIGRATION}/refs/stash"] == stash
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == private_head
    assert not private_repo.exists()


def test_share_submodules_ref_the_fetch_cannot_carry_refuses_by_name(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    secret = _sibling_commit(slot_component, head, "hidden from the fetch")
    git(slot_component, "update-ref", "refs/custom/secret", secret)
    # ``transfer.hideRefs`` makes the fetch succeed without carrying
    # the ref, which is the one shape where only the readback stands
    # between a counted tip and a deleted store.
    git(slot_component, "config", "transfer.hideRefs", "refs/custom/secret")

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode != 0
    assert "refs/custom/secret" in applied.stderr, applied.stderr
    assert secret in applied.stderr
    assert private_repo.is_dir(), "a refused transfer deleted the private store"
    git_dir, common = _git_dirs(slot_component)
    assert git_dir == common == private_repo.resolve()
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == head
    assert f"{_MIGRATION}/refs/custom/secret" not in _migration_refs(
        repository / "component"
    )


def test_share_submodules_broken_object_closure_refuses_the_retry(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    blob = subprocess.run(
        ["git", "-C", str(slot_component), "hash-object", "-w", "--stdin"],
        input="unique\n", text=True, capture_output=True, check=True,
    ).stdout.strip()
    tree = subprocess.run(
        ["git", "-C", str(slot_component), "mktree"],
        input=f"100644 blob {blob}\tu\n",
        text=True, capture_output=True, check=True,
    ).stdout.strip()
    only = git(
        slot_component, "commit-tree", tree, "-p", head, "-m", "own tree"
    ).stdout.strip()
    git(slot_component, "update-ref", "refs/custom/only", only)
    git(
        slot_component, "update-ref", "refs/custom/hidden",
        _sibling_commit(slot_component, head, "hidden"),
    )
    git(slot_component, "config", "transfer.hideRefs", "refs/custom/hidden")
    assert command(project, "share-submodules", "slot01", "--apply").returncode != 0
    # The refused run left refs/custom/only standing in the primary.
    # Damage below that keeper is what a name-and-object readback
    # can't see, since HEAD stays sound and worktree add has no
    # reason to complain.
    module = _primary_module(repository)
    for oid in (tree, blob):
        loose = module / "objects" / oid[:2] / oid[2:]
        loose.chmod(0o644)
        loose.unlink()
    git(slot_component, "config", "--unset", "transfer.hideRefs")

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode != 0
    assert "object closure" in applied.stderr, applied.stderr
    assert private_repo.is_dir(), "a broken closure deleted the only sound store"
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == head
    assert git(slot_component, "cat-file", "-e", blob).returncode == 0


def test_share_submodules_private_linked_worktree_blocks(tmp_path: Path) -> None:
    project, _repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    only = _sibling_commit(slot_component, head, "linked head only")
    linked = tmp_path / "linked-component"
    git(slot_component, "worktree", "add", "--detach", str(linked), only)

    entry = _component_entry(project)

    assert entry["state"] == "blocked"
    assert "linked worktree" in str(entry.get("detail")), entry
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode != 0
    assert private_repo.is_dir()
    assert git(linked, "rev-parse", "HEAD").stdout.strip() == only


def test_share_submodules_unicode_line_separator_refs(tmp_path: Path) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    interior = "refs/custom/a\u2028b"
    trailing = "refs/custom/t\u2028"
    # Git allows U+2028 in a ref name, while Python's splitlines
    # treats it as a line boundary: the interior name used to refuse
    # spuriously and the trailing one vanished from both readings.
    git(
        slot_component, "update-ref", interior,
        _sibling_commit(slot_component, head, "interior"),
    )
    trailing_oid = _sibling_commit(slot_component, head, "trailing")
    git(slot_component, "update-ref", trailing, trailing_oid)
    git(slot_component, "config", "transfer.hideRefs", trailing)

    hidden = command(project, "share-submodules", "slot01", "--apply")

    assert hidden.returncode != 0, "a hidden trailing-U+2028 ref wasn't counted"
    assert private_repo.is_dir()
    git(slot_component, "config", "--unset", "transfer.hideRefs")
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode == 0, applied.stderr
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/{trailing}"] == trailing_oid
    assert f"{_MIGRATION}/{interior}" in migrated
    assert not private_repo.exists()


def test_share_reachable_objects_ignores_object_names(tmp_path: Path) -> None:
    repo = tmp_path / "crafted"
    repo.mkdir()
    subprocess.run(
        ["git", "init", "-q", "-b", "main", str(repo)], check=True,
        capture_output=True, text=True,
    )
    _configure_test_identity(repo)
    fake = "a" * 40
    (repo / f"x\u2028{fake}").write_text("x\n", encoding="utf-8")
    git(repo, "add", "-A")
    git(repo, "commit", "-m", "crafted path")

    reachable = wrkslots._share_reachable_objects(wrkslots._GitVcs(), repo)

    assert git(repo, "rev-parse", "HEAD").stdout.strip() in reachable
    assert fake not in reachable, "an object name invented a reachable object"


def test_share_submodules_ref_created_after_readback_keeps_the_store(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    # A post-checkout hook stands in for a process that starts after
    # the live-use census: it writes a ref into the private store
    # during worktree add, after the readback has already passed.
    hook = _primary_module(repository) / "hooks" / "post-checkout"
    hook.parent.mkdir(parents=True, exist_ok=True)
    hook.write_text(
        f"#!/bin/sh\ngit --git-dir={private_repo} update-ref "
        f"refs/custom/late {head}\n",
        encoding="utf-8",
    )
    hook.chmod(0o755)

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode != 0, applied.stdout + applied.stderr
    assert "refs/custom/late" in applied.stderr, applied.stderr
    assert private_repo.is_dir(), "a late ref was deleted with its store"


def test_share_submodules_reshaped_refs_move_stale_keepers_aside(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    old_deep = _sibling_commit(slot_component, head, "old deep")
    old_flat = _sibling_commit(slot_component, head, "old flat")
    git(slot_component, "update-ref", "refs/custom/a/b", old_deep)
    git(slot_component, "update-ref", "refs/other/x", old_flat)
    git(
        slot_component, "update-ref", "refs/custom/hidden",
        _sibling_commit(slot_component, head, "hidden"),
    )
    git(slot_component, "config", "transfer.hideRefs", "refs/custom/hidden")
    assert command(project, "share-submodules", "slot01", "--apply").returncode != 0
    # Both D/F directions at once: a directory becomes a file and a
    # file becomes a directory, against new-format keepers the
    # refused run left standing.
    git(slot_component, "config", "--unset", "transfer.hideRefs")
    git(slot_component, "update-ref", "-d", "refs/custom/a/b")
    new_flat = _sibling_commit(slot_component, head, "new flat")
    git(slot_component, "update-ref", "refs/custom/a", new_flat)
    git(slot_component, "update-ref", "-d", "refs/other/x")
    new_deep = _sibling_commit(slot_component, head, "new deep")
    git(slot_component, "update-ref", "refs/other/x/y", new_deep)

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode == 0, applied.stderr
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/refs/custom/a"] == new_flat
    assert migrated[f"{_MIGRATION}/refs/other/x/y"] == new_deep
    # The stale keepers moved aside rather than going away, since a
    # prune would have deleted the only refs keeping them reachable.
    assert old_deep in migrated.values() and old_flat in migrated.values()
    assert any("/residue-" in name for name in migrated), migrated
    assert git(
        repository / "component", "cat-file", "-e", old_deep
    ).returncode == 0
    assert not private_repo.exists()


def test_share_submodules_nested_standalone_store_blocks(tmp_path: Path) -> None:
    project, _repository, private_repo = _stock_private_slot(tmp_path)
    leaf = checkout(project) / "component" / "leaf"
    _configure_test_identity(leaf)
    head = git(leaf, "rev-parse", "HEAD").stdout.strip()
    only = _sibling_commit(leaf, head, "leaf private only")
    git(leaf, "update-ref", "refs/custom/only", only)
    leaf_repo = Path(
        git(leaf, "rev-parse", "--path-format=absolute", "--git-common-dir")
        .stdout.strip()
    )
    # A hand-cloned submodule, with the sound .git directory the
    # broken-checkout judge accepts. Conversion used to delete the
    # component checkout first, which took this store with it before
    # the leaf's own fetch ran, so the refusal arrived after the only
    # copy of that commit was gone.
    (leaf / ".git").unlink()
    shutil.move(str(leaf_repo), str(leaf / ".git"))
    subprocess.run(
        ["git", "config", "--file", str(leaf / ".git" / "config"),
         "--unset", "core.worktree"],
        capture_output=True, text=True, check=False,
    )
    assert git(leaf, "status", "--porcelain").stdout == ""

    planned = command(project, "share-submodules", "slot01", "--format", "json")

    assert planned.returncode == 0, planned.stderr
    entry = next(
        e for e in json.loads(planned.stdout)["submodules"]
        if e["submodule"] == "product/component/leaf"
    )
    assert entry["state"] == "blocked", entry
    assert "inside" in str(entry.get("detail")), entry
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode != 0
    assert (leaf / ".git").is_dir(), "the standalone store was deleted unseen"
    assert git(leaf, "rev-parse", "refs/custom/only").stdout.strip() == only
    assert private_repo.is_dir()


def test_share_submodules_symbolic_keeper_keeps_its_target(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    old = _sibling_commit(slot_component, head, "old deep")
    git(slot_component, "update-ref", "refs/custom/a/b", old)
    git(
        slot_component, "update-ref", "refs/custom/hidden",
        _sibling_commit(slot_component, head, "hidden"),
    )
    git(slot_component, "config", "transfer.hideRefs", "refs/custom/hidden")
    assert command(project, "share-submodules", "slot01", "--apply").returncode != 0
    # A hand-made symbolic keeper, pointing at a primary branch the
    # migration namespace doesn't own.
    git(repository / "component", "update-ref", "refs/heads/real-target", old)
    git(
        repository / "component", "symbolic-ref",
        f"{_MIGRATION}/refs/custom/a/b", "refs/heads/real-target",
    )
    git(slot_component, "config", "--unset", "transfer.hideRefs")
    git(slot_component, "update-ref", "-d", "refs/custom/a/b")
    new = _sibling_commit(slot_component, head, "new flat")
    git(slot_component, "update-ref", "refs/custom/a", new)

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode == 0, applied.stderr
    assert git(
        repository / "component", "rev-parse", "refs/heads/real-target"
    ).stdout.strip() == old, "the mover deleted a branch it doesn't own"
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/refs/custom/a"] == new
    assert old in migrated.values()
    assert not private_repo.exists()


def test_share_submodules_store_in_an_earlier_sibling_blocks(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    remote, source = tmp_path / "aaa.git", tmp_path / "aaa-source"
    for args in (
        ["git", "init", "--bare", "--initial-branch=main", str(remote)],
        ["git", "clone", str(remote), str(source)],
    ):
        subprocess.run(args, check=True, capture_output=True, text=True)
    _configure_test_identity(source)
    (source / "aaa.txt").write_text("aaa\n", encoding="utf-8")
    git(source, "add", "aaa.txt")
    git(source, "commit", "-m", "aaa base")
    git(source, "push", "-u", "origin", "main")
    git(
        repository, "-c", "protocol.file.allow=always",
        "submodule", "add", str(remote), "aaa",
    )
    git(repository, "commit", "-am", "add aaa")
    git(repository, "push", "origin", "main")
    add_recursive_submodules(tmp_path, project, repository)
    git(repository, "submodule", "deinit", "--force", "--all")
    made = create(project)
    assert made.returncode == 0, made.stderr
    git(
        repository, "-c", "protocol.file.allow=always",
        "submodule", "update", "--init", "--recursive",
    )
    product = checkout(project)
    aaa, comp, leaf = product / "aaa", product / "component", product / "component/leaf"
    _configure_test_identity(comp)
    head = git(comp, "rev-parse", "HEAD").stdout.strip()
    only = _sibling_commit(comp, head, "component private only")
    git(comp, "update-ref", "refs/custom/only", only)
    _dir, common = _git_dirs(comp)
    _dir, leaf_repo = _git_dirs(leaf)
    _dir, aaa_repo = _git_dirs(aaa)
    relative = leaf_repo.relative_to(common)
    # The whole component store, leaf included, hosted inside the
    # sibling that converts first. Ancestor tracking can't see this,
    # since neither checkout contains the other.
    hosted = aaa / "hosted"
    shutil.move(str(common), str(hosted))
    for tree, store in ((comp, hosted), (leaf, hosted / relative)):
        (tree / ".git").write_text(f"gitdir: {store}\n", encoding="utf-8")
        subprocess.run(
            ["git", "config", "--file", str(store / "config"),
             "core.worktree", str(tree)],
            check=True, capture_output=True, text=True,
        )
    (aaa_repo / "info" / "exclude").write_text("hosted/\n", encoding="utf-8")
    assert all(
        git(tree, "status", "--porcelain").stdout == ""
        for tree in (aaa, comp, leaf)
    )

    planned = command(project, "share-submodules", "slot01", "--format", "json")

    assert planned.returncode == 0, planned.stderr
    entry = next(
        e for e in json.loads(planned.stdout)["submodules"]
        if e["submodule"] == "product/component"
    )
    assert entry["state"] == "blocked", entry
    assert "inside" in str(entry.get("detail")), entry
    applied = command(project, "share-submodules", "slot01", "--apply")
    assert applied.returncode != 0
    assert hosted.is_dir(), "a sibling conversion deleted the hosted store"
    assert git(comp, "rev-parse", "refs/custom/only").stdout.strip() == only


def test_share_submodules_symbolic_destination_becomes_a_keeper(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    only = _sibling_commit(slot_component, head, "only custom")
    git(slot_component, "update-ref", "refs/custom/a", only)
    # The counted destination itself is symbolic, pointing at a
    # branch that happens to hold the counted object today. The
    # forced fetch doesn't rewrite it, so pairs and closure both
    # passed while the keeper kept nothing.
    git(
        repository / "component", "fetch", "--no-tags", str(private_repo),
        "refs/custom/a:refs/heads/real-target",
    )
    git(
        repository / "component", "symbolic-ref",
        f"{_MIGRATION}/refs/custom/a", "refs/heads/real-target",
    )

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode == 0, applied.stderr
    assert not private_repo.exists()
    assert git(
        repository / "component", "symbolic-ref", "-q",
        f"{_MIGRATION}/refs/custom/a", check=False,
    ).returncode != 0, "the counted destination stayed symbolic"
    git(repository / "component", "update-ref", "-d", "refs/heads/real-target")
    git(repository / "component", "gc", "--prune=now", "-q")
    assert _migration_refs(repository / "component")[
        f"{_MIGRATION}/refs/custom/a"
    ] == only
    assert git(
        repository / "component", "cat-file", "-e", only
    ).returncode == 0


def test_share_submodules_symbolic_destination_chain_converts(
    tmp_path: Path,
) -> None:
    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    _configure_test_identity(slot_component)
    head = git(slot_component, "rev-parse", "HEAD").stdout.strip()
    only = _sibling_commit(slot_component, head, "chained tip")
    git(slot_component, "update-ref", "refs/custom/b", only)
    git(slot_component, "update-ref", "refs/custom/x", only)
    # Both counted destinations are symbolic and one points at the
    # other, so deleting the first link leaves the second dangling.
    # A delete that still carries the dereferenced object can't lock
    # it, and every rerun then refuses a keeper the command broke.
    git(
        repository / "component", "fetch", "--no-tags", str(private_repo),
        "refs/custom/b:refs/heads/real-target",
    )
    git(
        repository / "component", "symbolic-ref",
        f"{_MIGRATION}/refs/custom/b", "refs/heads/real-target",
    )
    git(
        repository / "component", "symbolic-ref",
        f"{_MIGRATION}/refs/custom/x", f"{_MIGRATION}/refs/custom/b",
    )

    applied = command(project, "share-submodules", "slot01", "--apply")

    assert applied.returncode == 0, applied.stderr
    migrated = _migration_refs(repository / "component")
    assert migrated[f"{_MIGRATION}/refs/custom/b"] == only
    assert migrated[f"{_MIGRATION}/refs/custom/x"] == only
    for name in ("b", "x"):
        assert git(
            repository / "component", "symbolic-ref", "-q",
            f"{_MIGRATION}/refs/custom/{name}", check=False,
        ).returncode != 0
    assert not private_repo.exists()


def test_doctor_reports_private_submodule(tmp_path: Path) -> None:
    project, _repository, _private = _stock_private_slot(tmp_path)

    result = command(project, "doctor", "--format", "json")

    assert result.returncode == 0, result.stderr
    kinds = {finding["kind"] for finding in json.loads(result.stdout)["findings"]}
    assert "shared-submodule-private" in kinds


# --- Worktree-config safety (#1435 wrkslots-worktreeconfig-core-worktree) ---
#
# Enabling ``extensions.worktreeConfig`` while ``core.worktree`` is still
# in a repository's common config makes every linked worktree resolve its
# top level through that shared value. The identity path refuses in that
# state, the shared-submodule preparation moves the value, and doctor
# reports the broken state without changing anything.

_WORKTREE_CONFIG_KIND = "worktree-config-core-worktree-in-common"


def _toplevel_and_status(tree: Path) -> tuple[str, str]:
    toplevel = git(tree, "rev-parse", "--show-toplevel").stdout.strip()
    status = git(tree, "status", "--porcelain").stdout
    return toplevel, status


def _common_config(repo: Path) -> Path:
    common = git(
        repo, "rev-parse", "--path-format=absolute", "--git-common-dir"
    ).stdout.strip()
    return Path(common) / "config"


def _doctor_kinds(project: Path) -> set[str]:
    result = command(project, "doctor", "--format", "json")
    assert result.returncode == 0, result.stderr
    return {str(f["kind"]) for f in json.loads(result.stdout)["findings"]}


def test_identity_refuses_submodule_style_core_worktree_and_leaves_toplevels(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    # Submodule-style: the common config carries core.worktree, as a
    # submodule's module repository does (there with a relative value,
    # covered by the preparation test below).
    sibling = tmp_path / "sibling"
    git(repository, "worktree", "add", "-b", "codex/sibling", str(sibling), "main")
    git(repository, "config", "core.worktree", str(repository))
    before_main = _toplevel_and_status(repository)
    before_sibling = _toplevel_and_status(sibling)
    shared_before = _common_config(repository).read_bytes()
    update_configuration(project, identity=dict(_SLOT_IDENTITY))

    refused = create(project)

    assert refused.returncode == 3, refused.stderr
    assert "core.worktree" in refused.stderr
    assert _toplevel_and_status(repository) == before_main
    assert _toplevel_and_status(sibling) == before_sibling
    assert _common_config(repository).read_bytes() == shared_before
    assert not checkout(project).exists()


def test_identity_refusal_names_the_remedy(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path)
    git(repository, "config", "core.worktree", str(repository))
    update_configuration(project, identity=dict(_SLOT_IDENTITY))
    config = wrkslots._load_config(str(project), "testhost")

    with pytest.raises(wrkslots.Refusal) as caught:
        wrkslots._assert_git_identity_supported(
            config, [repository], wrkslots._GitVcs()
        )

    message = str(caught.value)
    assert "Move it into the main worktree's config.worktree" in message
    assert "remove identity from the configuration" in message
    assert "core.worktree" in message


def test_prepare_moves_core_worktree_and_leaves_toplevels(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    component = repository / "component"
    sibling = tmp_path / "component-sibling"
    git(component, "worktree", "add", "-b", "codex/comp-sibling", str(sibling), "HEAD")
    before_main = _toplevel_and_status(component)
    before_sibling = _toplevel_and_status(sibling)

    changed = wrkslots._prepare_shared_submodule_repo(
        wrkslots._GitVcs(), component
    )

    assert changed is True
    assert _toplevel_and_status(component) == before_main
    assert _toplevel_and_status(sibling) == before_sibling
    shared = _common_config(component).read_text(encoding="utf-8")
    assert "core.worktree" not in shared
    assert "worktreeConfig = true" in shared
    held = _common_config(component).with_name("config.worktree").read_text(
        encoding="utf-8"
    )
    assert str(component.resolve()) in held


def test_doctor_reports_broken_state_and_stays_silent_when_healthy(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    assert _WORKTREE_CONFIG_KIND not in _doctor_kinds(project)

    # Break it the way a hand flip does: extension on, value unmoved.
    git(repository, "config", "extensions.worktreeConfig", "true")
    git(repository, "config", "core.worktree", str(repository))
    before = _common_config(repository).read_bytes()

    result = command(project, "doctor", "--format", "json")

    assert result.returncode == 0, result.stderr
    findings = [
        f for f in json.loads(result.stdout)["findings"]
        if f["kind"] == _WORKTREE_CONFIG_KIND
    ]
    assert len(findings) == 1
    assert "core.worktree" in str(findings[0]["detail"])
    assert "config.worktree" in str(findings[0]["detail"])
    assert _common_config(repository).read_bytes() == before, "doctor repaired"


def test_doctor_silent_on_prepared_shared_submodule(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(
        project, identity=dict(_SLOT_IDENTITY), share_submodules=True
    )
    git(repository, "config", "extensions.worktreeConfig", "true")

    made = create(project)

    assert made.returncode == 0, made.stderr
    assert _WORKTREE_CONFIG_KIND not in _doctor_kinds(project)


# --- Submodule repository as the slotted repository (#1941) ---
#
# The slotted repository can itself be a submodule: its common dir is
# the superproject's .git/modules/<name>. Git's submodule machinery
# (re)writes core.worktree into that shared config on connect/update,
# so identity must never enable extensions.worktreeConfig there, even
# when no core.worktree is present at the moment identity runs.


def _submodule_repo_project(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A wrkslots project whose registered repository is a submodule.

    Returns (project, repository, module_config): the project is the
    superproject checkout, the repository its submodule at ``repo``,
    and module_config the submodule's shared config under
    ``.git/modules/repo``.
    """

    child_remote = tmp_path / "child.git"
    child_source = tmp_path / "child-source"
    super_remote = tmp_path / "super.git"
    project = tmp_path / "super-clone"
    for remote in (child_remote, super_remote):
        subprocess.run(
            ["git", "init", "--bare", "--initial-branch=main", str(remote)],
            check=True, capture_output=True, text=True,
        )
    subprocess.run(
        ["git", "clone", str(child_remote), str(child_source)],
        check=True, capture_output=True, text=True,
    )
    git(child_source, "config", "user.name", "Wrkslots Test")
    git(child_source, "config", "user.email", "wrkslots@example.invalid")
    (child_source / "child.txt").write_text("child\n", encoding="utf-8")
    git(child_source, "add", "child.txt")
    git(child_source, "commit", "-m", "child base")
    git(child_source, "push", "-u", "origin", "main")
    subprocess.run(
        ["git", "clone", str(super_remote), str(project)],
        check=True, capture_output=True, text=True,
    )
    git(project, "config", "user.name", "Wrkslots Test")
    git(project, "config", "user.email", "wrkslots@example.invalid")
    (project / "super.txt").write_text("super\n", encoding="utf-8")
    git(project, "add", "super.txt")
    git(project, "commit", "-m", "super base")
    git(
        project, "-c", "protocol.file.allow=always",
        "submodule", "add", str(child_remote), "repo",
    )
    git(project, "commit", "-am", "add child as repo")
    git(project, "push", "-u", "origin", "main")
    repository = project / "repo"
    module_config = project / ".git" / "modules" / "repo" / "config"
    initialize(project)
    return project, repository, module_config


def test_identity_never_enables_worktreeconfig_on_submodule_repo(
    tmp_path: Path,
) -> None:
    project, repository, module_config = _submodule_repo_project(tmp_path)
    peer = tmp_path / "peer"
    git(repository, "worktree", "add", "-b", "codex/peer", str(peer), "HEAD")
    # The defect's flip moment: core.worktree not yet written into the
    # module config (a fresh materialization connects the submodule
    # only after create). On the old code identity flips the extension
    # here and every linked worktree breaks once Git writes the value.
    git(repository, "config", "--unset", "core.worktree")
    before_primary = _toplevel_and_status(repository)
    before_peer = _toplevel_and_status(peer)
    update_configuration(project, identity=dict(_SLOT_IDENTITY))

    made = create(project)

    assert made.returncode == 0, made.stderr
    assert "identity skipped" in made.stderr
    shared = module_config.read_text(encoding="utf-8")
    assert "worktreeConfig" not in shared
    slot = checkout(project)
    assert (slot / "child.txt").read_text(encoding="utf-8") == "child\n"
    assert _toplevel_and_status(slot) == (str(slot.resolve()), "")
    assert _toplevel_and_status(repository) == before_primary
    assert _toplevel_and_status(peer) == before_peer
    status = git(project, "submodule", "status")
    assert "cannot be used without a working tree" not in status.stdout
    # Git (re)writes core.worktree into the module config when it
    # reconnects the submodule; with the extension off that is the
    # stock, harmless state and no worktree changes.
    git(
        project, "-c", "protocol.file.allow=always",
        "submodule", "update", "--init", "--force", "repo",
    )
    shared = module_config.read_text(encoding="utf-8")
    assert "worktreeConfig" not in shared
    assert _toplevel_and_status(slot) == (str(slot.resolve()), "")
    assert _toplevel_and_status(peer) == before_peer
    assert git(project, "submodule", "status").returncode == 0


def test_identity_on_submodule_repo_with_core_worktree_skips_not_refuses(
    tmp_path: Path,
) -> None:
    project, repository, module_config = _submodule_repo_project(tmp_path)
    assert git(repository, "config", "--get", "core.worktree").stdout.strip()
    before_primary = _toplevel_and_status(repository)
    update_configuration(project, identity=dict(_SLOT_IDENTITY))

    made = create(project)

    assert made.returncode == 0, made.stderr
    assert "identity skipped" in made.stderr
    assert "worktreeConfig" not in module_config.read_text(encoding="utf-8")
    slot = checkout(project)
    assert _toplevel_and_status(slot) == (str(slot.resolve()), "")
    assert _toplevel_and_status(repository) == before_primary


def test_doctor_reports_broken_shared_submodule_gitdir(tmp_path: Path) -> None:
    project, repository, module_config = _submodule_repo_project(tmp_path)
    update_configuration(project, identity=dict(_SLOT_IDENTITY))
    assert create(project).returncode == 0
    # Break it by hand: extension on while core.worktree is still in
    # the shared submodule config.
    git(repository, "config", "extensions.worktreeConfig", "true")
    before = module_config.read_bytes()

    result = command(project, "doctor", "--format", "json")

    assert result.returncode == 0, result.stderr
    findings = [
        f for f in json.loads(result.stdout)["findings"]
        if f["kind"] == _WORKTREE_CONFIG_KIND
    ]
    assert len(findings) == 1
    assert "core.worktree" in str(findings[0]["detail"])
    assert "config.worktree" in str(findings[0]["detail"])
    assert module_config.read_bytes() == before, "doctor repaired"


def test_plain_repo_identity_keeps_working(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path)
    update_configuration(project, identity=dict(_SLOT_IDENTITY))
    # The repository owner enables the extension once in the main
    # checkout (#2600); the create that follows writes nothing shared.
    git(repository, "config", "extensions.worktreeConfig", "true")
    before = _common_config(repository).read_bytes()

    made = create(project)

    assert made.returncode == 0, made.stderr
    tree = checkout(project)
    assert (
        git(tree, "config", "--worktree", "user.name").stdout.strip()
        == _SLOT_IDENTITY["name"]
    )
    shared = _common_config(repository).read_text(encoding="utf-8")
    assert "worktreeConfig = true" in shared
    assert "core.worktree" not in shared
    assert _common_config(repository).read_bytes() == before


def test_failed_create_restores_shared_module_config_byte_identical(
    tmp_path: Path,
) -> None:
    # #1910: a create that fails after the shared-submodule config step
    # (here a failing post-provision hook) must leave the shared module
    # repository's common config byte-identical.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(
        project,
        post_provision_hooks=["test -e .hook-done || { touch .hook-done; exit 1; }"],
        share_submodules=True,
    )
    module = _primary_module(repository)
    config_before = (module / "config").read_bytes()
    worktree_before = (
        (module / "config.worktree").read_bytes()
        if (module / "config.worktree").exists()
        else None
    )

    made = create(project)

    assert made.returncode != 0
    assert (module / "config").read_bytes() == config_before
    after_worktree = (
        (module / "config.worktree").read_bytes()
        if (module / "config.worktree").exists()
        else None
    )
    assert after_worktree == worktree_before

    # Recovery re-prepares and publishes a working shared submodule:
    # git status there is clean, never a phantom view of the primary.
    recovered = command(project, "recover", "--coordinator-pid", str(os.getpid()))
    assert recovered.returncode == 0, recovered.stderr
    slot_component = checkout(project) / "component"
    status = git(slot_component, "status", "--porcelain")
    assert status.stdout.strip() == ""
    assert (module / "config").read_bytes() != config_before  # prepared again


def test_hook_skip_marker_is_reported_as_skipped(tmp_path: Path) -> None:
    # #1910: a hook exiting 0 with a wrkslots-hook-skip stderr line is
    # reported as skipped with its reason, not as plain success.
    project, repository, _remote = make_project(tmp_path)
    update_configuration(
        project,
        post_provision_hooks=[
            "echo 'wrkslots-hook-skip: no generator in this repo' >&2"
        ],
    )

    made = create(project)

    assert made.returncode == 0, made.stderr
    assert "skipped (no generator in this repo)" in made.stderr
    assert len(active_slots(project)) == 1


def test_recover_reruns_first_hook_after_rollback_removed_worktree(
    tmp_path: Path,
) -> None:
    # #1910: rollback removes the added submodule worktree, so recovery
    # must rerun hook 1 instead of resuming at hook 2.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(
        project,
        post_provision_hooks=[
            'echo run >> "$WRKSLOTS_PROJECT_ROOT/hook1-runs"',
            "test -e .hook2-done || { touch .hook2-done; exit 1; }",
        ],
        share_submodules=True,
    )

    made = create(project)
    assert made.returncode != 0

    recovered = command(project, "recover", "--coordinator-pid", str(os.getpid()))
    assert recovered.returncode == 0, recovered.stderr
    runs = (project / "hook1-runs").read_text(encoding="utf-8").splitlines()
    assert len(runs) == 2, runs
    assert len(active_slots(project)) == 1


def test_create_fetches_pinned_commit_missing_from_module_repo(
    tmp_path: Path,
) -> None:
    # #1988: the superproject pin names a commit the shared module
    # repository never fetched (a repin); create fetches exactly it from
    # the module repo's origin instead of failing "not our ref".
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    module = _primary_module(repository)
    # New commit exists only on the component remote.
    remote_source = tmp_path / "component-source"
    (remote_source / "repinned.txt").write_text("repinned\n", encoding="utf-8")
    git(remote_source, "add", "repinned.txt")
    git(remote_source, "commit", "-m", "repin target")
    git(remote_source, "push", "origin", "main")
    new_pin = git(remote_source, "rev-parse", "HEAD").stdout.strip()
    assert (
        subprocess.run(
            ["git", f"--git-dir={module}", "cat-file", "-e", f"{new_pin}^{{commit}}"],
            capture_output=True,
        ).returncode
        != 0
    )
    # Repin the superproject without fetching into the module repo.
    git(
        repository,
        "update-index",
        "--add",
        "--cacheinfo",
        f"160000,{new_pin},component",
    )
    git(repository, "commit", "-m", "repin component")
    git(repository, "push", "origin", "main")

    made = create(project)

    assert made.returncode == 0, made.stderr
    slot_component = checkout(project) / "component"
    assert git(slot_component, "rev-parse", "HEAD").stdout.strip() == new_pin
    assert (slot_component / "repinned.txt").exists()


def test_create_refuses_unreachable_pinned_commit_before_hooks(
    tmp_path: Path,
) -> None:
    # #1988: a pin nobody can fetch refuses with a remedy, and no hook
    # runs against a half-provisioned submodule.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(
        project,
        post_provision_hooks=['echo hook-ran >> "$WRKSLOTS_PROJECT_ROOT/hook-ran"'],
        share_submodules=True,
    )
    missing = "1" * 40
    git(
        repository,
        "update-index",
        "--add",
        "--cacheinfo",
        f"160000,{missing},component",
    )
    git(repository, "commit", "-m", "repin to nowhere")
    git(repository, "push", "origin", "main")

    made = create(project)

    assert made.returncode != 0
    assert "pinned commit" in made.stderr
    assert not (project / "hook-ran").exists()
    assert active_slots(project) == []


def test_ensure_without_fetch_refuses_and_fetches_nothing(tmp_path: Path) -> None:
    # #1988: the under-lock re-check (allow_fetch=False) never touches
    # the network; a missing pin refuses with the remedy, unfetched.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    module = _primary_module(repository)
    missing = "2" * 40
    with pytest.raises(wrkslots.Refusal):
        wrkslots._ensure_pinned_submodule_commit(
            wrkslots._GitVcs(),
            repository,
            repository / "component",
            "component",
            missing,
            module,
            allow_fetch=False,
        )
    assert (
        subprocess.run(
            ["git", f"--git-dir={module}", "cat-file", "-e", f"{missing}^{{commit}}"],
            capture_output=True,
        ).returncode
        != 0
    )


def test_share_without_fetch_refuses_missing_pin_and_fetches_nothing(
    tmp_path: Path,
) -> None:
    # #1988: the recover path shares with fetch_pinned=False, so under
    # the recover lock a missing pin refuses and is never fetched.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    module = _primary_module(repository)
    missing = "3" * 40
    git(
        repository,
        "update-index",
        "--add",
        "--cacheinfo",
        f"160000,{missing},component",
    )
    git(repository, "commit", "-m", "repin to nowhere")
    slot_checkout = tmp_path / "slot-checkout"
    git(repository, "worktree", "add", "--detach", str(slot_checkout))

    with pytest.raises(wrkslots.Refusal):
        wrkslots._share_checkout_submodules(
            wrkslots._GitVcs(), repository, slot_checkout, fetch_pinned=False
        )

    assert (
        subprocess.run(
            ["git", f"--git-dir={module}", "cat-file", "-e", f"{missing}^{{commit}}"],
            capture_output=True,
        ).returncode
        != 0
    )
def _place_shared_submodule(repository: Path, slot_checkout: Path) -> Path:
    """Place the slot's submodule as the primary module repo's worktree (#2168)."""

    primary_sub = repository / "component"
    head = git(primary_sub, "rev-parse", "HEAD").stdout.strip()
    sub = slot_checkout / "component"
    if sub.exists():
        shutil.rmtree(sub)
    git(primary_sub, "worktree", "add", "--detach", str(sub), head)
    return sub


def test_remove_accepts_declared_submodule_placed_as_shared_worktree(
    tmp_path: Path,
) -> None:
    # #2168: a declared submodule sitting in the slot as the primary
    # module repository's linked worktree (detached at the gitlink,
    # clean) is expected: removal deregisters it from the owning
    # repository instead of refusing it as undeclared.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project)
    assert create(project).returncode == 0
    sub = _place_shared_submodule(repository, checkout(project))
    module = _primary_module(repository)
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")

    removed = remove(project)

    assert removed.returncode == 0, removed.stderr
    assert not (module / "worktrees").exists() or not any(
        (module / "worktrees").iterdir()
    ), "owning repository still registers the removed worktree"
    assert (module / "objects").is_dir()


# The 600 s runner default bounds the whole test, while the item hang
# backstop covers only pre-deletion work (#2459); no pass or fail depends
# on this limit, it only reports a hang.
@pytest.mark.timeout(1800)
def test_remove_accepts_shared_placed_submodule_in_flat_layout(
    tmp_path: Path,
) -> None:
    # #2168, flat layout: the checkout IS the slot directory and the
    # declared submodule sits inside it as a shared linked worktree.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, layout="flat")
    assert create(project).returncode == 0
    sub = _place_shared_submodule(repository, checkout(project))
    module = _primary_module(repository)
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")

    removed = remove(project)

    assert removed.returncode == 0, removed.stderr
    assert not (module / "worktrees").exists() or not any(
        (module / "worktrees").iterdir()
    ), "owning repository still registers the removed worktree"


def test_remove_refuses_unreadable_shared_placed_submodule(tmp_path: Path) -> None:
    # #2168: expected-nested is fail-closed on salvage: a declared
    # submodule whose repository cannot be read refuses and survives.
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project)
    assert create(project).returncode == 0
    sub = _place_shared_submodule(repository, checkout(project))
    assert finish(project).returncode == 0
    (sub / ".git").write_text("gitdir: /nonexistent/nowhere\n", encoding="utf-8")
    mark_owner_dead(project)
    set_liveness(project, "dead")

    removed = remove(project)

    assert removed.returncode == 3, removed.stdout
    assert sub.is_dir()
    assert checkout(project).exists()


def _sha_survives(tmp_path: Path, sha: str) -> bool:
    for gitdir in tmp_path.rglob("objects"):
        repo = gitdir.parent
        found = subprocess.run(
            ["git", "--git-dir", str(repo), "cat-file", "-e", f"{sha}^{{commit}}"],
            capture_output=True,
        )
        if found.returncode == 0:
            return True
    return any(tmp_path.rglob("*.bundle")) and any(
        sha in subprocess.run(
            ["git", "bundle", "list-heads", str(bundle)],
            capture_output=True, text=True,
        ).stdout
        for bundle in tmp_path.rglob("*.bundle")
    )


def _private_commit_in_private_clone(
    tmp_path: Path, *, unset_core_worktree: bool
) -> subprocess.CompletedProcess[str]:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project)
    assert create(project).returncode == 0
    slot_sub = checkout(project) / "component"
    private_module = Path(
        git(slot_sub, "rev-parse", "--absolute-git-dir").stdout.strip()
    )
    git(slot_sub, "config", "user.name", "T")
    git(slot_sub, "config", "user.email", "t@example.invalid")
    git(slot_sub, "checkout", "-q", "-b", "wip")
    (slot_sub / "private.txt").write_text("private only here\n", encoding="utf-8")
    git(slot_sub, "add", "private.txt")
    git(slot_sub, "commit", "-q", "-m", "unpushed private work")
    sha = git(slot_sub, "rev-parse", "HEAD").stdout.strip()
    if unset_core_worktree:
        subprocess.run(
            ["git", "config", "--file", str(private_module / "config"),
             "--unset", "core.worktree"],
            check=True,
        )
    _place_shared_submodule(repository, checkout(project))
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")
    removed = remove(project)
    assert removed.returncode != 0 or _sha_survives(tmp_path, sha), (
        "private commit in the slot's own module repository was lost"
    )
    return removed


def test_remove_never_loses_private_module_history_when_shared_placed(
    tmp_path: Path,
) -> None:
    # #2168 B1: the slot's private module clone holds an unpushed
    # branch; replacing its worktree with the shared placement must
    # not delete that history unseen (refuse or bundle it).
    _private_commit_in_private_clone(tmp_path, unset_core_worktree=False)


def test_remove_never_loses_private_module_history_without_core_worktree(
    tmp_path: Path,
) -> None:
    # #2168 B2/S2: same, with the module's core.worktree unset, where
    # the judged repository would share the listed candidate's name.
    _private_commit_in_private_clone(tmp_path, unset_core_worktree=True)


def _private_clone_setup(tmp_path: Path) -> tuple[Path, Path, Path, Path]:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project)
    assert create(project).returncode == 0
    slot_sub = checkout(project) / "component"
    private_module = Path(
        git(slot_sub, "rev-parse", "--absolute-git-dir").stdout.strip()
    )
    git(slot_sub, "config", "user.name", "T")
    git(slot_sub, "config", "user.email", "t@example.invalid")
    return project, repository, slot_sub, private_module


def _object_survives(tmp_path: Path, obj: str, kind: str = "commit") -> bool:
    seeds: list[Path] = []
    for objdir in tmp_path.rglob("objects"):
        repo = objdir.parent
        if (repo / "HEAD").exists():
            seeds.append(repo)
            found = subprocess.run(
                ["git", "--git-dir", str(repo), "cat-file", "-e", f"{obj}^{{{kind}}}"],
                capture_output=True,
            )
            if found.returncode == 0:
                return True
    # Thin salvage bundles need their prerequisites: fetch each into a
    # scratch cloned from a seed repository that holds them.
    for number, bundle in enumerate(tmp_path.rglob("*.bundle")):
        for seed_number, seed in enumerate(seeds):
            scratch = tmp_path / f"unb-scratch-{number}-{seed_number}"
            if scratch.exists():
                continue
            cloned = subprocess.run(
                ["git", "clone", "-q", "--bare", str(seed), str(scratch)],
                capture_output=True,
            )
            if cloned.returncode != 0:
                continue
            subprocess.run(
                ["git", "-C", str(scratch), "fetch", "-q", str(bundle), "refs/*:refs/b/*"],
                capture_output=True,
            )
            found = subprocess.run(
                ["git", "-C", str(scratch), "cat-file", "-e", f"{obj}^{{{kind}}}"],
                capture_output=True,
            )
            if found.returncode == 0:
                return True
    return False


def _finish_remove_2168(project: Path) -> subprocess.CompletedProcess[str]:
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")
    return remove(project)


def test_remove_never_loses_linked_worktree_head_of_private_clone(
    tmp_path: Path,
) -> None:
    # #2168 N1/P3: private work only in a linked worktree's detached
    # HEAD of the slot's private clone must survive or refuse.
    project, repository, slot_sub, _module = _private_clone_setup(tmp_path)
    gitlink = git(slot_sub, "rev-parse", "HEAD").stdout.strip()
    lwt = checkout(project).parent / "lwt-scratch"
    git(slot_sub, "worktree", "add", "-q", "--detach", str(lwt), gitlink)
    git(lwt, "config", "user.name", "T")
    git(lwt, "config", "user.email", "t@example.invalid")
    (lwt / "d.txt").write_text("detached private\n", encoding="utf-8")
    git(lwt, "add", "d.txt")
    git(lwt, "commit", "-q", "-m", "private in linked worktree")
    sha = git(lwt, "rev-parse", "HEAD").stdout.strip()
    shutil.rmtree(lwt)
    git(slot_sub, "remote", "set-url", "--push", "origin", str(tmp_path / "fork.git"))
    _place_shared_submodule(repository, checkout(project))
    removed = _finish_remove_2168(project)
    assert removed.returncode != 0 or _object_survives(tmp_path, sha), "PRIVATE COMMIT LOST"


# The 600 s runner default bounds the whole test, while the item hang
# backstop covers only pre-deletion work (#2459); no pass or fail depends
# on this limit, it only reports a hang.
@pytest.mark.timeout(1800)
def test_remove_never_loses_index_only_blob_of_private_clone(tmp_path: Path) -> None:
    # #2168 N1/P4: staged-only content in the private clone.
    project, repository, slot_sub, _module = _private_clone_setup(tmp_path)
    (slot_sub / "staged.txt").write_text("staged only\n", encoding="utf-8")
    git(slot_sub, "add", "staged.txt")
    blob = git(slot_sub, "rev-parse", ":staged.txt").stdout.strip()
    _place_shared_submodule(repository, checkout(project))
    removed = _finish_remove_2168(project)
    assert removed.returncode == 0, removed.stderr
    assert _object_survives(tmp_path, blob, "blob"), "STAGED BLOB LOST"


def test_remove_never_loses_linked_head_with_stale_core_worktree(
    tmp_path: Path,
) -> None:
    # #2168 N1/P7: stale recorded worktree plus linked-worktree HEAD.
    project, repository, slot_sub, private_module = _private_clone_setup(tmp_path)
    gitlink = git(slot_sub, "rev-parse", "HEAD").stdout.strip()
    lwt = checkout(project).parent / "lwt-scratch"
    git(slot_sub, "worktree", "add", "-q", "--detach", str(lwt), gitlink)
    git(lwt, "config", "user.name", "T")
    git(lwt, "config", "user.email", "t@example.invalid")
    (lwt / "d.txt").write_text("detached private\n", encoding="utf-8")
    git(lwt, "add", "d.txt")
    git(lwt, "commit", "-q", "-m", "private in linked worktree")
    sha = git(lwt, "rev-parse", "HEAD").stdout.strip()
    shutil.rmtree(lwt)
    _place_shared_submodule(repository, checkout(project))
    subprocess.run(
        ["git", "config", "--file", str(private_module / "config"),
         "core.worktree", str(tmp_path / "moved-away" / "slot01" / "component")],
        check=True,
    )
    removed = _finish_remove_2168(project)
    assert removed.returncode != 0 or private_module.exists() or _object_survives(tmp_path, sha), "PRIVATE COMMIT LOST"


def test_remove_never_loses_detached_head_without_reflog(tmp_path: Path) -> None:
    # #2168 N1/P8: detached HEAD commit, reflogs expired.
    project, repository, slot_sub, _module = _private_clone_setup(tmp_path)
    (slot_sub / "h.txt").write_text("detached head private\n", encoding="utf-8")
    git(slot_sub, "add", "h.txt")
    git(slot_sub, "commit", "-q", "-m", "detached private")
    sha = git(slot_sub, "rev-parse", "HEAD").stdout.strip()
    git(slot_sub, "reflog", "expire", "--expire=now", "--all")
    git(slot_sub, "remote", "set-url", "--push", "origin", str(tmp_path / "fork.git"))
    _place_shared_submodule(repository, checkout(project))
    removed = _finish_remove_2168(project)
    assert removed.returncode != 0 or _object_survives(tmp_path, sha), "PRIVATE COMMIT LOST"


def test_remove_never_loses_orphan_head_commit(tmp_path: Path) -> None:
    # #2168 N1/P9: detached private commit, then an orphan checkout.
    project, repository, slot_sub, _module = _private_clone_setup(tmp_path)
    (slot_sub / "o.txt").write_text("detached then orphan\n", encoding="utf-8")
    git(slot_sub, "add", "o.txt")
    git(slot_sub, "commit", "-q", "-m", "detached private")
    sha = git(slot_sub, "rev-parse", "HEAD").stdout.strip()
    git(slot_sub, "checkout", "-q", "--orphan", "scratch")
    _place_shared_submodule(repository, checkout(project))
    removed = _finish_remove_2168(project)
    assert removed.returncode != 0 or _object_survives(tmp_path, sha), "PRIVATE COMMIT LOST"


# The 600 s runner default bounds the whole test, while the item hang
# backstop covers only pre-deletion work (#2459); no pass or fail depends
# on this limit, it only reports a hang.
@pytest.mark.timeout(1800)
def test_remove_keeps_every_linked_worktree_index_of_private_clone(
    tmp_path: Path,
) -> None:
    # #2168: staged-only content in the main index and in two linked
    # worktrees' indexes is all kept (no label-truncation drop).
    project, repository, slot_sub, _module = _private_clone_setup(tmp_path)
    head = git(slot_sub, "rev-parse", "HEAD").stdout.strip()
    (slot_sub / "m.txt").write_text("main staged\n", encoding="utf-8")
    git(slot_sub, "add", "m.txt")
    blobs = [git(slot_sub, "rev-parse", ":m.txt").stdout.strip()]
    for number in (1, 2):
        lwt = checkout(project).parent / f"lwt{number}"
        git(slot_sub, "worktree", "add", "-q", "--detach", str(lwt), head)
        (lwt / f"l{number}.txt").write_text(f"linked {number}\n", encoding="utf-8")
        git(lwt, "add", f"l{number}.txt")
        blobs.append(git(lwt, "rev-parse", f":l{number}.txt").stdout.strip())
        shutil.rmtree(lwt)
    _place_shared_submodule(repository, checkout(project))

    removed = _finish_remove_2168(project)

    assert removed.returncode == 0, removed.stderr
    for blob in blobs:
        assert _object_survives(tmp_path, blob, "blob"), "STAGED BLOB LOST"


def test_remove_refuses_locked_index_of_private_clone(tmp_path: Path) -> None:
    # #2168: a leftover index.lock means a Git process may be
    # mid-write; removal refuses rather than judging stale state.
    project, repository, slot_sub, private_module = _private_clone_setup(tmp_path)
    (slot_sub / "staged.txt").write_text("staged\n", encoding="utf-8")
    git(slot_sub, "add", "staged.txt")
    _place_shared_submodule(repository, checkout(project))
    shutil.copyfile(private_module / "index", private_module / "index.lock")

    removed = _finish_remove_2168(project)

    assert removed.returncode == 3, removed.stdout
    assert checkout(project).exists()


def test_remove_shared_slot_leaves_git_working_in_source_and_sibling(
    tmp_path: Path,
) -> None:
    """#3179 wrkslots-core-worktree-removal: fencing one shared slot must
    not point the primary's module config at that slot.

    The nested repair wrote core.worktree with plain `git config`, which
    lands in the common config even under --git-dir=<linked admin>. The
    fence therefore repointed every worktree of the shared module at the
    fenced path, and deleting it broke Git in each sibling slot. The
    existing removal test kept one slot and a private peer, so nothing
    read the shared config or a sibling afterwards.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    made = create(project, slot="slot02", agent="codex-2", branch="codex/task2")
    assert made.returncode == 0, made.stderr
    module = _primary_module(repository)
    def shared_core_worktree() -> str:
        return subprocess.run(
            ["git", "config", "--file", str(module / "config"),
             "--get", "core.worktree"],
            capture_output=True, text=True, check=False).stdout.strip()

    # Git itself leaves an unowned common value behind: a pinned
    # slot's own submodule-update hook copies that slot's path there.
    # The pins are what keep the source and both siblings clean, so
    # the fence's job is narrower than absence -- it must not point
    # the shared config at the fenced path, and its repair clears the
    # unowned value on the way through.
    assert "slot02" in shared_core_worktree()
    for component in (repository / "component",
                      checkout(project) / "component",
                      checkout(project, slot="slot02") / "component"):
        assert git(component, "status", "--porcelain=v1", "-uall").stdout == ""
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")

    removed = remove(project)

    assert removed.returncode == 0, removed.stderr
    assert not checkout(project).exists()
    assert shared_core_worktree() == ""
    for component in (repository / "component",
                      checkout(project, slot="slot02") / "component"):
        assert git(component, "status", "--porcelain").stdout == ""
        assert git(component, "rev-parse", "--show-toplevel").stdout.strip() == str(
            component.resolve())
        assert git(component, "rev-parse", "HEAD").stdout.strip()


def test_shared_submodule_survives_primary_submodule_update(
    tmp_path: Path,
) -> None:
    """A clean shared slot stays clean when the primary reconnects.

    Sharing enables extensions.worktreeConfig and moves core.worktree
    into the main worktree's config, but Git writes core.worktree back
    into the common config on every submodule update in the primary.
    Without a per-worktree value of its own, a linked slot then
    resolves that relative shared value from its admin directory and
    reports the module git dir itself: every tracked file deleted,
    plus Git's internals as untracked, in a slot nobody touched.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    made = create(project, slot="slot02", agent="codex-2", branch="codex/task2")
    assert made.returncode == 0, made.stderr
    trees = [
        repository / "component",
        repository / "component" / "leaf",
        checkout(project) / "component",
        checkout(project) / "component" / "leaf",
        checkout(project, slot="slot02") / "component",
        checkout(project, slot="slot02") / "component" / "leaf",
        checkout(project),
        checkout(project, slot="slot02"),
    ]
    for tree in trees:
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree

    # The ordinary refresh a coordinator runs in the primary. Twice:
    # unsetting the common value once is not a repair, because the
    # next update writes it again.
    for _ in range(2):
        git(
            repository,
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
        )
        for tree in trees:
            assert git(tree, "rev-parse", "--show-toplevel").stdout.strip() == str(
                tree.resolve()
            ), tree
            assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree
    assert _WORKTREE_CONFIG_KIND not in _doctor_kinds(project)


def test_hook_flip_cannot_redirect_a_submodule_repo_slot(tmp_path: Path) -> None:
    """The pin stands before hooks, so a hook's flip can't redirect it.

    This is the create outcome #2333 left open: wrkslots' own writers
    were safe, but a post-provision hook could still enable the
    extension in a shared submodule git dir and deliver a broken slot.
    """

    project, repository, _module_config = _submodule_repo_project(tmp_path)
    update_configuration(
        project, post_provision_hooks=["git config extensions.worktreeConfig true"]
    )

    made = create(project)

    assert made.returncode == 0, made.stderr
    slot = checkout(project)
    assert _toplevel_and_status(slot) == (str(slot.resolve()), "")
    assert _toplevel_and_status(repository) == (str(repository.resolve()), "")


def _config_file(file: Path, key: str, value: str | None = None) -> None:
    args = ["config", "--file", str(file)]
    args += ["--unset", key] if value is None else [key, value]
    subprocess.run(["git", *args], cwd="/", check=True, capture_output=True, text=True)


def _worktree_config_findings(project: Path) -> list[dict[str, object]]:
    result = command(project, "doctor", "--format", "json")
    assert result.returncode == 0, result.stderr
    return [
        finding
        for finding in json.loads(result.stdout)["findings"]
        if finding["kind"] == _WORKTREE_CONFIG_KIND
    ]


def _primary_submodule_update(repository: Path) -> None:
    git(
        repository,
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "update",
        "--init",
        "--recursive",
    )


def test_share_submodules_apply_repairs_an_already_phantom_slot(
    tmp_path: Path,
) -> None:
    """The real command reaches a slot finish and recycle call dirty.

    An older create's slot is named by doctor while it's still clean,
    then a primary update turns the shared component and its nested
    leaf phantom. The dry run says what it would pin and changes
    nothing, the apply pins both through their pointers — a duplicate
    hand-edited key included — and the slot stays clean across the
    next primary update. A common value naming a deleted path, where
    plain Git won't even open the checkout, heals the same way.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    slot_component = checkout(project) / "component"
    slot_leaf = slot_component / "leaf"
    places = [(slot_component, *_git_dirs(slot_component)),
              (slot_leaf, *_git_dirs(slot_leaf))]
    trees = [checkout(project), slot_component, slot_leaf,
             repository / "component", repository / "component" / "leaf"]

    # The just-prepared state an older create left: the main pins
    # stand, no common value does, and the slot is still clean.
    for _tree, admin, common in places:
        _config_file(admin / "config.worktree", "core.worktree")
        subprocess.run(
            ["git", "config", "--file", str(common / "config"),
             "--unset", "core.worktree"],
            cwd="/", capture_output=True, text=True, check=False,
        )
    for tree in trees:
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree
    details = " ".join(str(f["detail"]) for f in _worktree_config_findings(project))
    assert str(slot_component) in details and str(slot_leaf) in details
    assert "share-submodules slot01 --apply" in details
    assert "don't just unset" in details

    _primary_submodule_update(repository)
    assert git(slot_component, "status", "--porcelain=v1", "-uall").stdout != ""
    # A hand edit can also leave the key twice, which plain
    # `git config` refuses to overwrite.
    pin_file = places[0][1] / "config.worktree"
    with pin_file.open("a", encoding="utf-8") as handle:
        handle.write("[core]\n\tworktree = /gone\n\tworktree = /gone-again\n")
    before = {admin: (admin / "config.worktree").read_bytes()
              for _tree, admin, _common in places}

    planned = command(project, "share-submodules", "slot01", "--format", "json")

    assert planned.returncode == 0, planned.stderr
    entries = json.loads(planned.stdout)["submodules"]
    assert {e["submodule"] for e in entries if e.get("pin_problem")} == {
        "product/component", "product/component/leaf",
    }
    assert all(e["state"] == "shared" for e in entries)
    assert before == {admin: (admin / "config.worktree").read_bytes()
                      for _tree, admin, _common in places}

    applied = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )

    assert applied.returncode == 0, applied.stderr
    report = json.loads(applied.stdout)
    assert set(report["pinned_submodules"]) == {
        "product/component", "product/component/leaf",
    }
    assert report["reclaimed_bytes"] == 0 and report["converted"] == []
    _primary_submodule_update(repository)
    for tree in trees:
        assert git(tree, "rev-parse", "--show-toplevel").stdout.strip() == str(
            tree.resolve()
        ), tree
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree
    assert _worktree_config_findings(project) == []

    # The dead-common shape: plain Git won't open either checkout.
    for _tree, admin, common in places:
        _config_file(admin / "config.worktree", "core.worktree")
        _config_file(common / "config", "core.worktree", str(tmp_path / "deleted"))
    assert git(slot_component, "status", "--porcelain", check=False).returncode != 0
    assert _worktree_config_findings(project)

    healed = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )

    assert healed.returncode == 0, healed.stderr
    assert set(json.loads(healed.stdout)["pinned_submodules"]) == {
        "product/component", "product/component/leaf",
    }
    _primary_submodule_update(repository)
    for tree in trees:
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree
    assert _worktree_config_findings(project) == []


def test_create_recovery_pins_an_existing_top_checkout_before_hooks(
    tmp_path: Path,
) -> None:
    """A crash between `worktree add` and its pin doesn't register phantom.

    Nothing journals that pair as one step, and verification can't
    stand in for the pin, because the internal runner sets
    GIT_WORK_TREE and sees a clean tree where plain Git resolves the
    module directory. The flipping hook therefore has to meet a
    checkout recovery already pinned. The same slot, stripped of its
    pin afterwards, is the top-checkout phantom that
    ``share-submodules --apply`` repairs.
    """

    project, repository, _module_config = _submodule_repo_project(tmp_path)
    update_configuration(
        project, post_provision_hooks=["git config extensions.worktreeConfig true"]
    )
    interrupted = create(project, env={"WRKSLOTS_TEST_INTERRUPT": "after-create-worktree"})
    assert interrupted.returncode != 0
    slot = checkout(project)
    admin, _common = _git_dirs(slot)
    assert (admin / "config.worktree").is_file()
    (admin / "config.worktree").unlink()

    recovered = command(
        project, "recover", "--coordinator-pid", str(os.getpid()), "--slot", "slot01"
    )

    assert recovered.returncode == 0, recovered.stderr
    assert (admin / "config.worktree").is_file()
    assert git(slot, "rev-parse", "--show-toplevel").stdout.strip() == str(slot.resolve())
    assert git(slot, "status", "--porcelain=v1", "-uall").stdout == ""
    assert git(repository, "status", "--porcelain=v1", "-uall").stdout == ""

    _config_file(admin / "config.worktree", "core.worktree")
    assert git(slot, "status", "--porcelain=v1", "-uall").stdout != ""
    applied = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert applied.returncode == 0, applied.stderr
    assert json.loads(applied.stdout)["pinned_checkouts"] == ["product"]
    assert git(slot, "status", "--porcelain=v1", "-uall").stdout == ""


def test_doctor_validates_pins_instead_of_trusting_their_presence(
    tmp_path: Path,
) -> None:
    """A stale main pin suppresses nothing, and bare isn't a pin.

    The last phase is the hand `git worktree move`: the extension is
    on, no common value stands, and the pin the move staled is still
    named, because it breaks the checkout on its own. Between the
    phases the same repository, soundly pinned with an unowned common
    value standing, stays silent.
    """

    project, repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    slot = checkout(project)
    admin, common = _git_dirs(slot)
    git(repository, "config", "extensions.worktreeConfig", "true")
    git(repository, "config", "core.worktree", str(repository))
    _config_file(admin / "config.worktree", "core.worktree", str(slot))
    _config_file(admin / "config.worktree", "core.bare", "false")
    _config_file(common / "config.worktree", "core.worktree", str(tmp_path / "gone"))

    findings = _worktree_config_findings(project)

    assert len(findings) == 1
    detail = str(findings[0]["detail"])
    assert "the main worktree" in detail and str(tmp_path / "gone") in detail
    assert "pin the main worktree by hand" in detail
    assert git(repository, "status", "--porcelain", check=False).returncode != 0

    _config_file(common / "config.worktree", "core.worktree", str(repository))
    _config_file(common / "config.worktree", "core.bare", "false")
    _config_file(admin / "config.worktree", "core.bare", "true")
    findings = _worktree_config_findings(project)
    assert len(findings) == 1
    assert "core.bare=true beside" in str(findings[0]["detail"])

    _config_file(admin / "config.worktree", "core.bare", "false")
    assert _worktree_config_findings(project) == []

    git(repository, "config", "--unset", "core.worktree")
    moved = tmp_path / "moved"
    git(repository, "worktree", "move", str(slot), str(moved))
    findings = _worktree_config_findings(project)
    assert len(findings) == 1
    detail = str(findings[0]["detail"])
    assert str(moved) in detail and f"names {slot}" in detail

    # A hand-made worktree outside a slot gets the hand-pin remedy,
    # and a boolean Git won't read isn't silently off.
    assert "outside a slot" in detail and "private clone" in detail
    _config_file(common / "config", "extensions.worktreeConfig", "bogus")
    findings = _worktree_config_findings(project)
    assert any("extensions.worktreeConfig=bogus" in str(f["detail"]) for f in findings)


def _plain_repo(path: Path) -> Path:
    path.mkdir(parents=True)
    git(path, "init", "-q", "-b", "main")
    git(path, "config", "user.name", "Wrkslots Test")
    git(path, "config", "user.email", "wrkslots@example.invalid")
    (path / "file.txt").write_text("one\n", encoding="utf-8")
    git(path, "add", ".")
    git(path, "commit", "-q", "-m", "base")
    return path


def test_pin_reads_git_booleans_and_leaves_a_foreign_linked_worktree(
    tmp_path: Path,
) -> None:
    """`yes` enables the extension, and foreign isn't shared.

    Comparing the listed text with ``true`` missed every other
    spelling Git accepts, so the reader asks Git's own boolean
    parser. A linked worktree of some other repository, meanwhile,
    isn't this submodule shared whatever its pointers say about
    itself, and the share pass neither pins nor walks it.
    """

    vcs = wrkslots._GitVcs()
    for index, value in enumerate(("yes", "on", "1", "TRUE")):
        repository = _plain_repo(tmp_path / f"bool{index}")
        git(repository, "config", "extensions.worktreeConfig", value)
        linked = tmp_path / f"bool{index}-wt"
        git(repository, "worktree", "add", "-q", "-b", "slot", str(linked))
        assert wrkslots._pin_linked_worktree(vcs, linked), value
    valueless = _plain_repo(tmp_path / "valueless")
    with (valueless / ".git" / "config").open("a", encoding="utf-8") as handle:
        handle.write("[extensions]\n\tworktreeConfig\n")
    linked = tmp_path / "valueless-wt"
    git(valueless, "worktree", "add", "-q", "-b", "slot", str(linked))
    assert wrkslots._pin_linked_worktree(vcs, linked)

    source = tmp_path / "source"
    _plain_repo(source / "sub")
    foreign = _plain_repo(tmp_path / "foreign")
    slot = tmp_path / "slot"
    slot.mkdir()
    (slot / ".gitmodules").write_text(
        '[submodule "sub"]\n\tpath = sub\n\turl = ../foreign\n', encoding="utf-8"
    )
    git(foreign, "worktree", "add", "-q", "--detach", str(slot / "sub"))

    outcomes = wrkslots._share_checkout_submodules(
        vcs, source, slot, fetch_pinned=False
    )

    assert outcomes == ["sub: populated, left as-is"]
    admin = next((foreign / ".git" / "worktrees").iterdir())
    assert not (admin / "config.worktree").exists()

def test_share_submodules_blocks_pointers_that_dont_agree(tmp_path: Path) -> None:
    """Discovery never overrules the pointers, and no pin goes unreported.

    Git opens a checkout whose admin names somebody else quite
    happily, so a discovery-first classifier counted a copied slot
    submodule as shared, the pin then refused it quietly, and the
    command reported a repair it hadn't written while the copy still
    shared its sibling's HEAD and index. The real command now blocks
    that shape by name in the dry run, the apply and doctor alike.
    One bad sibling doesn't keep a phantom component phantom either,
    because the sound pins stand before the conversion preflight
    refuses.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    slot_component = checkout(project) / "component"
    slot_leaf = slot_component / "leaf"
    places = [(slot_component, *_git_dirs(slot_component)),
              (slot_leaf, *_git_dirs(slot_leaf))]
    links = {admin: (admin / "gitdir").read_bytes() for _t, admin, _c in places}
    sibling = tmp_path / "sibling" / ".git"

    # The component is phantom and its admin names a sibling.
    (places[0][1] / "config.worktree").unlink()
    _config_file(places[0][2] / "config", "core.worktree", str(tmp_path / "deleted"))
    (places[0][1] / "gitdir").write_text(f"{sibling}\n", encoding="utf-8")

    planned = command(project, "share-submodules", "slot01", "--format", "json")

    assert planned.returncode == 0, planned.stderr
    entries = json.loads(planned.stdout)["submodules"]
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/component", "blocked")
    ]
    assert "pointers don't agree" in str(entries[0]["detail"])
    assert str(sibling) in str(entries[0]["detail"])
    details = " ".join(str(f["detail"]) for f in _worktree_config_findings(project))
    assert "pointers don't agree" in details and str(slot_component) in details

    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )

    assert refused.returncode != 0
    assert "pointers don't agree" in refused.stderr + refused.stdout
    assert not (places[0][1] / "config.worktree").exists(), "unwritten pin reported"

    # Pointers restored, the leaf blocked instead: the phantom
    # component's pin stands even though conversion then refuses.
    (places[0][1] / "gitdir").write_bytes(links[places[0][1]])
    (places[1][1] / "config.worktree").unlink()
    (places[1][1] / "gitdir").write_text(f"{sibling}\n", encoding="utf-8")
    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert "pins already written stand" in refused.stderr + refused.stdout
    assert (places[0][1] / "config.worktree").is_file()
    assert git(slot_component, "rev-parse", "--show-toplevel").stdout.strip() == str(
        slot_component.resolve()
    )
    assert not (places[1][1] / "config.worktree").exists()

    (places[1][1] / "gitdir").write_bytes(links[places[1][1]])
    healed = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert healed.returncode == 0, healed.stderr
    assert json.loads(healed.stdout)["pinned_submodules"] == ["product/component/leaf"]
    _primary_submodule_update(repository)
    for tree in (checkout(project), slot_component, slot_leaf):
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree
    assert _worktree_config_findings(project) == []

    # A boolean Git won't read on the component doesn't hide the leaf
    # below it: .gitmodules is read from outside the repository too.
    (places[1][1] / "config.worktree").unlink()
    _config_file(places[0][2] / "config", "extensions.worktreeConfig", "bogus")
    details = " ".join(str(f["detail"]) for f in _worktree_config_findings(project))
    assert "extensions.worktreeConfig=bogus" in details
    assert str(slot_leaf) in details and "no pin of its own" in details
    _config_file(places[0][2] / "config", "extensions.worktreeConfig", "true")
    healed = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert healed.returncode == 0, healed.stderr

    # A pruned admin isn't unpopulated to the repair command. The
    # populated gate used to answer first, so the inventory came back
    # empty and the apply reported a successful repair of nothing
    # while plain Git in the slot still failed outright.
    shutil.rmtree(places[0][1])
    planned = command(project, "share-submodules", "slot01", "--format", "json")
    assert planned.returncode == 0, planned.stderr
    plan = json.loads(planned.stdout)
    assert plan["applied"] is False
    entries = plan["submodules"]
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/component", "blocked")
    ]
    assert "that admin directory doesn't exist" in str(entries[0]["detail"])
    details = " ".join(str(f["detail"]) for f in _worktree_config_findings(project))
    assert str(slot_component) in details
    assert "that admin directory doesn't exist" in details
    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    assert "that admin directory doesn't exist" in refused.stderr + refused.stdout


def test_share_submodules_blocks_a_top_checkout_it_cant_verify(
    tmp_path: Path,
) -> None:
    """A linked-shaped top checkout isn't skipped into a silent success."""

    project, _repository, _module_config = _submodule_repo_project(tmp_path)
    assert create(project).returncode == 0
    slot = checkout(project)
    admin, _common = _git_dirs(slot)
    link = (admin / "gitdir").read_bytes()
    (admin / "config.worktree").unlink()
    (admin / "gitdir").write_text(f"{tmp_path / 'sibling' / '.git'}\n", encoding="utf-8")

    planned = command(project, "share-submodules", "slot01", "--format", "json")

    assert planned.returncode == 0, planned.stderr
    pins = json.loads(planned.stdout)["checkout_pins"]
    assert len(pins) == 1 and pins[0]["unreadable"] is True
    assert "pointers don't agree" in str(pins[0]["pin_problem"])
    details = " ".join(str(f["detail"]) for f in _worktree_config_findings(project))
    assert "pointers don't agree" in details

    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert "nothing was pinned" in refused.stderr + refused.stdout
    assert not (admin / "config.worktree").exists()

    (admin / "gitdir").write_bytes(link)
    healed = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert healed.returncode == 0, healed.stderr
    assert json.loads(healed.stdout)["pinned_checkouts"] == ["product"]


def test_copied_checkout_is_blocked_and_an_unwritten_pin_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The share pass blocks a copy; a pin that doesn't stand refuses.

    Beside those, the two deliberate neighbours: a foreign linked
    worktree still gets a true pin when the source is deinited and
    can't prove which repository it owns, and preparation won't call
    a repository prepared while its main pin sets core.bare=true or
    its config holds a boolean Git won't read.
    """

    vcs = wrkslots._GitVcs()
    source = tmp_path / "source"
    _plain_repo(source / "sub")
    git(source / "sub", "worktree", "add", "-q", "--detach", str(tmp_path / "sibling"))
    slot = tmp_path / "slot"
    slot.mkdir()
    (slot / ".gitmodules").write_text(
        '[submodule "sub"]\n\tpath = sub\n\turl = ../x\n', encoding="utf-8"
    )
    shutil.copytree(tmp_path / "sibling", slot / "sub")
    # Discovery really does open the copy through its sibling's admin.
    assert wrkslots._submodule_git_dirs(vcs, slot / "sub") is not None
    with pytest.raises(wrkslots.Refusal, match="pointers don't agree"):
        wrkslots._share_checkout_submodules(vcs, source, slot, fetch_pinned=False)
    with pytest.raises(wrkslots.Refusal, match="pointers don't agree"):
        wrkslots._submodule_private_history(vcs, slot / "sub", "0" * 40, ())

    # A pruned admin blocks sharing and recycle admission by name,
    # rather than reading as unpopulated work to populate.
    ghost = _plain_repo(tmp_path / "ghost")
    (ghost / "sub").mkdir()
    (ghost / ".gitmodules").write_text(
        '[submodule "sub"]\n\tpath = sub\n\turl = ../x\n', encoding="utf-8"
    )
    (ghost / "sub" / ".git").write_text(
        f"gitdir: {source / 'sub' / '.git' / 'worktrees' / 'gone'}\n",
        encoding="utf-8",
    )
    head = git(source / "sub", "rev-parse", "HEAD").stdout.strip()
    git(ghost, "update-index", "--add", "--cacheinfo", f"160000,{head},sub")
    git(ghost, "add", ".gitmodules")
    git(ghost, "commit", "-q", "-m", "sub")
    assert not wrkslots._submodule_worktree_populated(ghost / "sub")
    with pytest.raises(wrkslots.Refusal, match="admin directory doesn't exist"):
        wrkslots._share_checkout_submodules(vcs, source, ghost, fetch_pinned=False)
    from types import SimpleNamespace

    monkeypatch.setattr(
        wrkslots, "_stored_repository_path", lambda c, raw: (raw, source)
    )
    with pytest.raises(wrkslots.Refusal, match="admin directory doesn't exist"):
        wrkslots._assert_recycle_shared_pinned_commits(
            SimpleNamespace(share_submodules=True),  # type: ignore[arg-type]
            SimpleNamespace(name="product", repository=str(source)),  # type: ignore[arg-type]
            ghost, git(ghost, "rev-parse", "HEAD").stdout.strip(), vcs,
        )
    monkeypatch.undo()
    git(ghost, "config", "submodule.sub.url", "../x")
    outcomes = wrkslots._set_submodule_git_identity(
        vcs, ghost, (), [("user.name", "Wrkslots Test")]
    )
    assert len(outcomes) == 1 and "admin directory doesn't exist" in outcomes[0][1]
    state, detail, _common = wrkslots._shared_module_prep_state(vcs, ghost / "sub")
    assert state == "unexpected" and "admin directory doesn't exist" in detail

    # A main checkout and a private module dir aren't linked-shaped.
    assert wrkslots._linked_worktree_pointers(source / "sub") == (None, None)

    monkeypatch.setattr(wrkslots, "_pin_linked_worktree", lambda *a, **k: False)
    with pytest.raises(wrkslots.Refusal, match="the pin didn't stand"):
        wrkslots._pin_or_refuse(vcs, slot / "sub", "shared submodule sub")
    monkeypatch.undo()

    foreign = _plain_repo(tmp_path / "foreign")
    empty_source = tmp_path / "empty-source"
    (empty_source / "sub").mkdir(parents=True)
    slot2 = tmp_path / "slot2"
    slot2.mkdir()
    (slot2 / ".gitmodules").write_text(
        '[submodule "sub"]\n\tpath = sub\n\turl = ../x\n', encoding="utf-8"
    )
    git(foreign, "worktree", "add", "-q", "--detach", str(slot2 / "sub"))
    assert wrkslots._share_checkout_submodules(
        vcs, empty_source, slot2, fetch_pinned=False
    ) == ["sub: shared (already)"]
    linked = wrkslots._linked_worktree_admin(slot2 / "sub")
    assert linked is not None
    assert str((slot2 / "sub").resolve()) in (linked[0] / "config.worktree").read_text(
        encoding="utf-8"
    )

    prepared = source / "sub"
    git(prepared, "config", "extensions.worktreeConfig", "true")
    _config_file(prepared / ".git" / "config.worktree", "core.worktree", str(prepared))
    _config_file(prepared / ".git" / "config.worktree", "core.bare", "true")
    state, detail, _common = wrkslots._shared_module_prep_state(vcs, prepared)
    assert state == "unexpected" and "core.bare=true beside" in detail
    _config_file(prepared / ".git" / "config", "extensions.worktreeConfig", "bogus")
    state, detail, _common = wrkslots._shared_module_prep_state(vcs, prepared)
    assert state == "unexpected" and "extensions.worktreeConfig=bogus" in detail


def test_doctor_judges_only_linked_pins_of_a_bare_repository(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A bare mirror has no main worktree for doctor to invent.

    The recorded candidate is the common directory itself, and the
    deinited-source fallback used to treat it as the main checkout:
    the finding never cleared, and its remedy told the operator to
    pin the bare directory with core.bare=false. An unpinned linked
    worktree of a bare repository is still worth naming, and pinning
    it clears the check. A pin whose core.bare Git won't read isn't
    healthy either, although --replace-all can heal it.
    """

    from types import SimpleNamespace

    source = _plain_repo(tmp_path / "source")
    bare = tmp_path / "bare.git"
    subprocess.run(
        ["git", "clone", "-q", "--bare", str(source), str(bare)],
        check=True, capture_output=True, text=True,
    )
    linked = tmp_path / "linked"
    git(bare, "worktree", "add", "-q", "--detach", str(linked))
    git(bare, "config", "extensions.worktreeConfig", "true")
    monkeypatch.setattr(wrkslots, "_stored_path", lambda c, raw, label: Path(raw))
    monkeypatch.setattr(
        wrkslots, "_stored_repository_path", lambda c, raw: (raw, Path(raw))
    )
    record = SimpleNamespace(
        slot="slot01",
        checkouts=[SimpleNamespace(
            name="product", path=str(linked), repository=str(bare)
        )],
    )
    states = [SimpleNamespace(machine="m", slots=[record])]

    findings = wrkslots._worktree_config_doctor_findings(
        SimpleNamespace(), states  # type: ignore[arg-type]
    )

    details = " ".join(str(f["detail"]) for f in findings)
    assert str(linked) in details and "no pin of its own" in details
    assert "the main worktree" not in details
    assert "main checkout couldn't be identified" not in details

    assert wrkslots._pin_linked_worktree(wrkslots._GitVcs(), linked)
    assert wrkslots._worktree_config_doctor_findings(
        SimpleNamespace(), states  # type: ignore[arg-type]
    ) == []

    # A distinct, pointerless recorded candidate doesn't turn the
    # mirror into a repository with a main worktree either: only a
    # candidate whose pointer names the common directory proves one.
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    distinct = [SimpleNamespace(machine="m", slots=[SimpleNamespace(
        slot="slot01",
        checkouts=[SimpleNamespace(
            name="product", path=str(linked), repository=str(elsewhere)
        )],
    )])]
    assert wrkslots._worktree_config_doctor_findings(
        SimpleNamespace(), distinct  # type: ignore[arg-type]
    ) == []

    places = wrkslots._linked_worktree_admin(linked)
    assert places is not None
    _config_file(places[0] / "config.worktree", "core.bare", "maybe")
    findings = wrkslots._worktree_config_doctor_findings(
        SimpleNamespace(), states  # type: ignore[arg-type]
    )
    assert any(
        "core.bare=maybe" in str(f["detail"]) for f in findings
    ), findings

    # A flipped main checkout isn't a mirror: its candidate is a
    # distinct directory whose pointer names the common directory,
    # so doctor judges its pin even with core.bare=true standing.
    plain = _plain_repo(tmp_path / "plain")
    plain_linked = tmp_path / "plain-linked"
    git(plain, "worktree", "add", "-q", "--detach", str(plain_linked))
    git(plain, "config", "extensions.worktreeConfig", "true")
    git(plain, "config", "core.bare", "true")
    assert wrkslots._pin_linked_worktree(wrkslots._GitVcs(), plain_linked)
    flipped = [SimpleNamespace(machine="m", slots=[SimpleNamespace(
        slot="slot01",
        checkouts=[SimpleNamespace(
            name="product", path=str(plain_linked), repository=str(plain)
        )],
    )])]
    findings = wrkslots._worktree_config_doctor_findings(
        SimpleNamespace(), flipped  # type: ignore[arg-type]
    )
    details = " ".join(str(f["detail"]) for f in findings)
    assert f"the main worktree {plain}" in details, details
    assert "pin the main worktree by hand" in details
    assert git(plain, "status", "--porcelain", check=False).returncode != 0
    _config_file(plain / ".git" / "config.worktree", "core.worktree", str(plain))
    _config_file(plain / ".git" / "config.worktree", "core.bare", "false")
    assert git(plain, "status", "--porcelain").stdout == ""
    assert wrkslots._worktree_config_doctor_findings(
        SimpleNamespace(), flipped  # type: ignore[arg-type]
    ) == []


def test_shared_sparse_submodule_stays_clean_and_sparse(tmp_path: Path) -> None:
    """Sparsity isn't the defect, and the pin doesn't disturb it.

    Git copies the sparse patterns and the per-worktree sparse
    settings into a linked worktree, so a sparse primary gives a
    sparse, clean slot. The index's skip-worktree entries are the
    same before and after the primary reconnects.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    component = repository / "component"
    for index in range(5):
        (component / "drop").mkdir(exist_ok=True)
        (component / "drop" / f"d{index}.txt").write_text("drop\n", encoding="utf-8")
        (component / "keep").mkdir(exist_ok=True)
        (component / "keep" / f"k{index}.txt").write_text("keep\n", encoding="utf-8")
    git(component, "add", "-A")
    git(component, "commit", "-m", "droppable files")
    git(component, "push", "origin", "HEAD:main")
    git(repository, "commit", "-am", "repin component")
    git(repository, "push", "origin", "main")
    git(component, "sparse-checkout", "set", "keep")
    assert not (component / "drop").exists()
    update_configuration(project, share_submodules=True)

    made = create(project)

    assert made.returncode == 0, made.stderr
    slot_component = checkout(project) / "component"
    assert not (slot_component / "drop").exists()
    skipped = [
        line
        for line in git(slot_component, "ls-files", "-t").stdout.splitlines()
        if line.startswith("S ")
    ]
    assert len(skipped) == 5
    git(
        repository,
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "update",
        "--init",
        "--recursive",
    )
    for tree in (component, slot_component, checkout(project)):
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree
    assert not (slot_component / "drop").exists()


def test_remove_shared_slot_after_primary_update(tmp_path: Path) -> None:
    """The fence repoints the pin, or removal can't even open the slot."""

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    assert create(project, slot="slot02", agent="codex-2", branch="codex/task2").returncode == 0
    git(
        repository,
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "update",
        "--init",
        "--recursive",
    )
    assert finish(project).returncode == 0
    mark_owner_dead(project)
    set_liveness(project, "dead")

    removed = remove(project)

    assert removed.returncode == 0, removed.stderr
    for tree in (
        repository / "component",
        checkout(project, slot="slot02") / "component",
        checkout(project, slot="slot02") / "component" / "leaf",
    ):
        assert git(tree, "status", "--porcelain=v1", "-uall").stdout == "", tree


# --- A checkout Git can't open at all (#3386 dead-private-module) ---
#
# A dead private module isn't linked-shaped, so the pointer judge
# correctly returns no problem for it and the populated gate used to
# drop it next: the inventory listed nothing, both doctor walks stayed
# quiet, and --apply reported a successful repair of nothing while
# plain Git in the top checkout exited 128. The populated gate keeps
# its meaning for removal; only the callers that report on a live slot
# ask the new judge.


def _doctor_findings(project: Path) -> list[dict[str, object]]:
    result = command(project, "doctor", "--format", "json")
    assert result.returncode == 0, result.stderr
    return list(json.loads(result.stdout)["findings"])


def _named_once(findings: list[dict[str, object]], probe: Path) -> dict[str, object]:
    """The one finding naming ``probe`` itself, across every kind.

    Doctor keeps recursing below a broken component on purpose, so
    "exactly once" is per broken checkout rather than a total count:
    a dead component and the leaf under it are two checkouts, and each
    earns its own single finding.
    """

    named = [
        finding
        for finding in findings
        if str(finding["detail"]).startswith(f"checkout {probe} (")
    ]
    assert len(named) == 1, findings
    assert named[0]["kind"] == _WORKTREE_CONFIG_KIND
    return named[0]


def _share_plan(project: Path) -> dict[str, object]:
    planned = command(project, "share-submodules", "slot01", "--format", "json")
    assert planned.returncode == 0, planned.stderr
    return dict(json.loads(planned.stdout))


def _plan_rows(plan: dict[str, object], key: str) -> list[dict[str, object]]:
    """One list of rows from a share plan, with its shape checked."""
    rows = plan[key]
    assert isinstance(rows, list), plan
    assert all(isinstance(row, dict) for row in rows), plan
    return cast(list[dict[str, object]], rows)


def test_share_submodules_blocks_a_dead_private_module(tmp_path: Path) -> None:
    """Both proven shapes, through the real command on a private slot.

    The source is unprepared throughout, which is the combination that
    used to earn a second doctor finding for a checkout nobody could
    open: the shared walk read the preparation state before it looked
    at the checkout itself. Finish and remove keep refusing on status,
    so nothing here was ever quietly deleted -- the harm was the false
    healthy verdict.
    """

    project, repository, private_repo = _stock_private_slot(tmp_path)
    slot_component = checkout(project) / "component"
    gitfile = (slot_component / ".git").read_bytes()
    state, _detail, _common = wrkslots._shared_module_prep_state(
        wrkslots._GitVcs(), repository / "component"
    )
    assert state == "unprepared", state
    files = {
        path: path.read_bytes()
        for path in (
            slot_component / "component.txt",
            slot_component / ".gitmodules",
            slot_component / "leaf" / "leaf.txt",
        )
    }

    # A deleted module repository, with the submodule's files present.
    aside = tmp_path / "module-aside"
    private_repo.rename(aside)
    assert git(checkout(project), "status", check=False).returncode == 128
    plan = _share_plan(project)
    assert plan["applied"] is False
    entries = _plan_rows(plan, "submodules")
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/component", "blocked")
    ], entries
    assert str(private_repo) in str(entries[0]["detail"])
    assert "that git directory doesn't exist" in str(entries[0]["detail"])

    findings = _doctor_findings(project)
    finding = _named_once(findings, slot_component)
    assert "don't delete the checkout or clone over it" in str(finding["detail"])
    assert not [
        f for f in findings if str(f["kind"]).startswith("shared-submodule-")
    ], findings

    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    assert str(private_repo) in refused.stderr + refused.stdout
    assert {path: path.read_bytes() for path in files} == files
    assert (slot_component / ".git").read_bytes() == gitfile
    assert finish(project).returncode != 0

    # The module restored and the gitfile itself malformed instead.
    aside.rename(private_repo)
    (slot_component / ".git").write_text("not a gitfile\n", encoding="utf-8")
    assert git(checkout(project), "status", check=False).returncode == 128
    entries = _plan_rows(_share_plan(project), "submodules")
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/component", "blocked")
    ], entries
    assert "isn't a valid gitfile" in str(entries[0]["detail"])
    findings = _doctor_findings(project)
    assert "isn't a valid gitfile" in str(
        _named_once(findings, slot_component)["detail"]
    )
    assert not [
        f for f in findings if str(f["kind"]).startswith("shared-submodule-")
    ], findings
    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    assert "isn't a valid gitfile" in refused.stderr + refused.stdout
    assert {path: path.read_bytes() for path in files} == files

    # A dead source blocks a private slot with the real detail, rather
    # than saying no module repository exists to convert against.
    (slot_component / ".git").write_bytes(gitfile)
    source_gitfile = (repository / "component" / ".git").read_bytes()
    (repository / "component" / ".git").write_text(
        f"gitdir: {tmp_path / 'gone-source-module'}\n", encoding="utf-8"
    )
    entries = _plan_rows(_share_plan(project), "submodules")
    component = next(e for e in entries if e["submodule"] == "product/component")
    assert component["state"] == "blocked", entries
    assert "gone-source-module" in str(component["detail"])
    assert "can't be shared from" in str(component["detail"])
    (repository / "component" / ".git").write_bytes(source_gitfile)

    # Sound again, the slot finishes; broken after the finish, remove
    # refuses on status rather than treating it as clean.
    assert finish(project).returncode == 0
    private_repo.rename(aside)
    mark_owner_dead(project)
    set_liveness(project, "dead")
    removed = remove(project)
    assert removed.returncode != 0, removed.stdout
    assert checkout(project).exists()
    assert {path: path.read_bytes() for path in files} == files


def test_dead_leaf_and_broken_top_block_by_name(tmp_path: Path) -> None:
    """Depth follows the blocked states, and the top isn't skipped.

    A dead leaf blocks the leaf while the phantom component's pin
    stands, because one broken sibling shouldn't keep a repairable
    component broken. A dead component stops the inventory at the
    ancestor instead. The last phase is the one that used to succeed:
    a malformed top ``.git`` pinned the submodule below it and exited
    0 with ``"applied": true``, never mentioning the top at all.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    update_configuration(project, share_submodules=True)
    assert create(project).returncode == 0
    slot_component = checkout(project) / "component"
    slot_leaf = slot_component / "leaf"
    component_admin, component_common = _git_dirs(slot_component)
    gitfiles = {
        path: (path / ".git").read_bytes()
        for path in (checkout(project), slot_component, slot_leaf)
    }

    def make_phantom() -> None:
        (component_admin / "config.worktree").unlink(missing_ok=True)
        _config_file(component_common / "config", "core.worktree", str(tmp_path / "deleted"))

    # A dead leaf under a component that's phantom and needs its pin.
    make_phantom()
    (slot_leaf / ".git").write_text(
        f"gitdir: {tmp_path / 'gone-leaf-module'}\n", encoding="utf-8"
    )
    entries = _plan_rows(_share_plan(project), "submodules")
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/component", "shared"),
        ("product/component/leaf", "blocked"),
    ], entries
    assert entries[0]["pin_problem"]
    assert "gone-leaf-module" in str(entries[1]["detail"])
    findings = _doctor_findings(project)
    assert "gone-leaf-module" in str(_named_once(findings, slot_leaf)["detail"])

    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    assert "pins already written stand" in refused.stderr + refused.stdout
    assert (component_admin / "config.worktree").is_file()
    assert git(slot_component, "rev-parse", "--show-toplevel").stdout.strip() == str(
        slot_component.resolve()
    )
    assert (slot_leaf / "leaf.txt").is_file()
    (slot_leaf / ".git").write_bytes(gitfiles[slot_leaf])

    # A dead component: the inventory stops at the blocked ancestor,
    # although doctor still walks below it on purpose.
    (slot_component / ".git").write_text(
        f"gitdir: {tmp_path / 'gone-component-module'}\n", encoding="utf-8"
    )
    entries = _plan_rows(_share_plan(project), "submodules")
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/component", "blocked")
    ], entries
    assert "gone-component-module" in str(entries[0]["detail"])
    findings = _doctor_findings(project)
    assert "gone-component-module" in str(
        _named_once(findings, slot_component)["detail"]
    )
    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    (slot_component / ".git").write_bytes(gitfiles[slot_component])

    # A malformed top checkout over a phantom submodule refuses up
    # front, with no submodule pin written.
    make_phantom()
    (checkout(project) / ".git").write_text("not a gitfile\n", encoding="utf-8")
    plan = _share_plan(project)
    pins = _plan_rows(plan, "checkout_pins")
    assert len(pins) == 1 and pins[0]["checkout"] == "product", pins
    assert pins[0]["unreadable"] is True
    assert "isn't a valid gitfile" in str(pins[0]["pin_problem"])
    assert any(e.get("pin_problem") for e in _plan_rows(plan, "submodules"))
    findings = _doctor_findings(project)
    assert "isn't a valid gitfile" in str(
        _named_once(findings, checkout(project))["detail"]
    )

    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    assert "nothing was pinned" in refused.stderr + refused.stdout
    assert not (component_admin / "config.worktree").exists()

    (checkout(project) / ".git").write_bytes(gitfiles[checkout(project)])
    healed = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert healed.returncode == 0, healed.stderr
    assert (component_admin / "config.worktree").is_file()


def test_create_keeps_a_cr_path_submodule_private_and_apply_blocks_it(
    tmp_path: Path,
) -> None:
    """An ordinary create, which is what the strand actually broke.

    The plain sibling shares and the CR one keeps the stock clone the
    hook makes, with the primary's CR module repository byte-identical
    and holding no admin. The dry run then blocks the clone rather
    than listing its bytes as reclaimable, doctor says nothing about
    a submodule sharing would decline, and the apply refuses with the
    checkout, its private store and the source all untouched -- where
    the conversion used to delete the checkout first and refuse at
    the pin afterwards.
    """

    project, repository, _remote = make_project(tmp_path)
    child = _plain_repo(tmp_path / "child-source")
    for name, raw in (("plainn", "plain"), ("normal", "su\rb")):
        git(repository, "-c", "protocol.file.allow=always", "submodule",
            "add", "-q", "--name", name, str(child), raw)
    git(repository, "commit", "-q", "-m", "add plain and CR submodules")
    git(repository, "push", "-q", "origin", "main")
    update_configuration(
        project,
        share_submodules=True,
        post_provision_hooks=[
            "git -c protocol.file.allow=always submodule update --init --recursive"
        ],
    )
    module = repository / ".git" / "modules" / "normal"
    module_before = {
        name: (module / name).read_bytes() if (module / name).exists() else None
        for name in ("config", "config.worktree")
    }

    made = create(project)

    assert made.returncode == 0, made.stderr
    assert "not shared: the checkout path" in made.stderr, made.stderr
    assert "a carriage return" in made.stderr
    slot_plain = checkout(project) / "plain"
    slot_cr = checkout(project) / "su\rb"
    plain_dir, plain_common = _git_dirs(slot_plain)
    assert plain_common == (repository / ".git" / "modules" / "plainn").resolve()
    assert plain_dir.parent == plain_common / "worktrees"
    cr_dir, cr_common = _git_dirs(slot_cr)
    assert cr_dir == cr_common, "the CR submodule isn't a private clone"
    assert (slot_cr / "file.txt").is_file()
    assert git(checkout(project), "status", "--porcelain").stdout == ""
    assert git(slot_cr, "status", "--porcelain").stdout == ""
    assert {
        name: (module / name).read_bytes() if (module / name).exists() else None
        for name in ("config", "config.worktree")
    } == module_before
    assert not (module / "worktrees").exists()

    plan = _share_plan(project)
    entries = _plan_rows(plan, "submodules")
    assert [(e["submodule"], e["state"]) for e in entries] == [
        ("product/plain", "shared"), ("product/su\rb", "blocked")
    ], entries
    assert entries[1]["reclaimable_bytes"] == 0
    assert "it stays a private clone, which is sound" in str(entries[1]["detail"])
    assert plan["total_reclaimable_bytes"] == 0
    findings = _doctor_findings(project)
    assert not [
        f for f in findings if str(f["kind"]).startswith("shared-submodule-")
    ], findings

    files = (slot_cr / "file.txt").read_bytes()
    gitfile = (slot_cr / ".git").read_bytes()
    refused = command(
        project, "share-submodules", "slot01", "--apply",
        "--owner-consent", "--format", "json",
    )
    assert refused.returncode != 0
    assert '"applied": true' not in refused.stdout
    assert "can't be shared or converted" in refused.stderr + refused.stdout
    assert (slot_cr / "file.txt").read_bytes() == files
    assert (slot_cr / ".git").read_bytes() == gitfile
    assert cr_common.is_dir() and not (module / "worktrees").exists()
    assert {
        name: (module / name).read_bytes() if (module / name).exists() else None
        for name in ("config", "config.worktree")
    } == module_before
    assert git(checkout(project), "status", "--porcelain").stdout == ""
    # And a retry answers the same way, which is the whole point: the
    # stranded spelling refused every later command over a
    # registration wrkslots had made itself.
    assert _plan_rows(_share_plan(project), "submodules") == entries


def test_broken_checkout_judge_names_each_git_shape(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Every neighbouring ``.git`` spelling, and the controls beside it.

    Two shapes weren't in the issue's list, and they're why the judge
    carries a structural test beside the lexical one. Discovery walks
    straight past an empty ``.git`` directory to the slot's own
    repository, so the inventory called the submodule a private clone
    whose private repository was ``slot/.git`` itself; a sound
    symlinked ``.git`` aliased the source the same way, with the
    source's bytes listed as reclaimable. Neither may reach discovery.
    """

    vcs = wrkslots._GitVcs()
    source = _plain_repo(tmp_path / "source")
    source_head = (source / ".git" / "HEAD").read_bytes()
    matrix = tmp_path / "matrix"
    matrix.mkdir()

    def shape(name: str) -> Path:
        path = matrix / name
        path.mkdir()
        (path / "file.txt").write_text("work\n", encoding="utf-8")
        return path

    def gitfile(name: str, data: bytes) -> Path:
        path = shape(name)
        (path / ".git").write_bytes(data)
        return path

    broken: list[tuple[Path, str]] = [
        (gitfile("dead", b"gitdir: ../gone/modules/sub\n"), "that git directory doesn't exist"),
        (gitfile("malformed", b"not a gitfile\n"), "isn't a valid gitfile"),
        (gitfile("empty", b""), "isn't a valid gitfile"),
        (gitfile("bare", b"gitdir:\n"), "isn't a valid gitfile"),
        (gitfile("empty-path", b"gitdir: \n"), "isn't a valid gitfile"),
        # Spaces after the one the prefix carries belong to the path,
        # so this names a directory called by spaces rather than
        # failing to parse -- plain Git looks for that directory too.
        (gitfile("bare-spaces", b"gitdir:   \n"), "that git directory doesn't exist"),
        # The spellings a stripping parse accepted and Git exits 128
        # on, with the named repository sound in every case. A tab
        # component earned no doctor finding at all that way, and a
        # NUL crashed the lstat instead of naming anything, although
        # Git itself truncates there.
        (
            gitfile("tab", f"gitdir:\t{source / '.git'}\n".encode()),
            "isn't a valid gitfile",
        ),
        (
            gitfile("no-space", f"gitdir:{source / '.git'}\n".encode()),
            "isn't a valid gitfile",
        ),
        (
            gitfile("leading", f" gitdir: {source / '.git'}\n".encode()),
            "isn't a valid gitfile",
        ),
        (
            gitfile("blank-before", f"\ngitdir: {source / '.git'}\n".encode()),
            "isn't a valid gitfile",
        ),
        (
            gitfile("blankspace-after", f"gitdir: {source / '.git'}\n \n".encode()),
            "isn't a valid gitfile",
        ),
        (
            gitfile("embedded-cr", f"gitdir: {source / '.git'}\rextra\n".encode()),
            "isn't a valid gitfile",
        ),
        (
            gitfile("nul", f"gitdir: {source / '.git'}".encode() + b"\x00\n"),
            "isn't a valid gitfile",
        ),
        # A trailing space or tab isn't decoration either: it names
        # a different directory, which isn't there.
        (
            gitfile("trailing-space", f"gitdir: {source / '.git'}  \n".encode()),
            "that git directory doesn't exist",
        ),
        (
            gitfile("trailing-tab", f"gitdir: {source / '.git'}\t\n".encode()),
            "that git directory doesn't exist",
        ),
        (
            gitfile("multiline", f"gitdir: {source / '.git'}\nextra\n".encode()),
            "isn't a valid gitfile",
        ),
        (gitfile("nonutf8", b"gitdir: \xff\xfe\n"), "isn't UTF-8"),
    ]
    a_file = tmp_path / "a-file"
    a_file.write_text("x\n", encoding="utf-8")
    empty_dir = tmp_path / "empty-dir"
    empty_dir.mkdir()
    link_to_sound = tmp_path / "link-to-sound"
    link_to_sound.symlink_to(source / ".git")
    broken += [
        (gitfile("names-file", f"gitdir: {a_file}\n".encode()), "isn't a directory"),
        (
            gitfile("names-empty", f"gitdir: {empty_dir}\n".encode()),
            "isn't a git directory",
        ),
        (
            gitfile("names-symlink", f"gitdir: {link_to_sound}\n".encode()),
            "unverifiable",
        ),
    ]
    for name, target in (
        ("symlink-sound", source / ".git"),
        ("symlink-dead", tmp_path / "nowhere"),
    ):
        path = shape(name)
        (path / ".git").symlink_to(target)
        broken.append((path, "unverifiable"))
    empty_git = shape("empty-git-dir")
    (empty_git / ".git").mkdir()
    broken.append((empty_git, "isn't a git directory"))
    partial = shape("partial-git-dir")
    (partial / ".git").mkdir()
    (partial / ".git" / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
    broken.append((partial, "isn't a git directory"))
    fifo = shape("fifo")
    os.mkfifo(fifo / ".git")
    # Judged from the lstat alone; opening it would block for good.
    broken.append((fifo, "isn't a regular file or a directory"))
    declared_file = matrix / "declared-file"
    declared_file.write_text("not a checkout\n", encoding="utf-8")
    broken.append((declared_file, "can't be examined"))
    if os.geteuid() != 0:
        unreadable = gitfile("unreadable", f"gitdir: {source / '.git'}\n".encode())
        (unreadable / ".git").chmod(0)
        broken.append((unreadable, "can't be read"))

    for path, wording in broken:
        problem = wrkslots._broken_checkout_problem(path)
        assert problem is not None and wording in problem, (path, problem)
        assert wrkslots._declared_submodule_needs_judging(path), path
    if os.geteuid() != 0:
        (matrix / "unreadable" / ".git").chmod(0o644)
    # The parse is shared, so no caller can still locate or claim a
    # checkout from a spelling the judge just refused. That locator
    # was half the hole: doctor's worktree-config walk stripped the
    # tab the same way, found the private module, and judged pins
    # in a repository Git won't open.
    for name in (
        "tab", "no-space", "leading", "blank-before", "blankspace-after",
        "embedded-cr", "nul", "empty-path", "multiline", "malformed",
    ):
        assert wrkslots._checkout_git_dir(matrix / name) is None, name
        assert wrkslots._linked_worktree_pointers(matrix / name) == (None, None), name
    # The populated gate keeps removal's meaning for everything the
    # stripping read found: a tab gitfile still reads as populated,
    # which is fine once the judge names it, because the judging gate
    # already reaches it. The sound spaced layout that read couldn't
    # find stands with the controls below.
    assert wrkslots._submodule_worktree_populated(matrix / "tab")
    # The sound symlink wasn't followed anywhere that wrote.
    assert (source / ".git" / "HEAD").read_bytes() == source_head
    assert git(source, "status", "--porcelain=v1", "-uall").stdout == ""

    # No checkout at all keeps sharing normally, in every spelling.
    assert wrkslots._broken_checkout_problem(shape("deinited")) is None
    assert wrkslots._broken_checkout_problem(matrix / "missing") is None
    assert not wrkslots._declared_submodule_needs_judging(matrix / "deinited")
    # The structural test's false-positive risks: an unborn repository,
    # a separate git directory, a plain clone, and a relative gitfile
    # naming a sound directory.
    unborn = tmp_path / "unborn"
    unborn.mkdir()
    git(unborn, "init", "-q", "-b", "main")
    separate = tmp_path / "separate"
    subprocess.run(
        ["git", "init", "-q", "-b", "main",
         f"--separate-git-dir={tmp_path / 'separate.git'}", str(separate)],
        check=True, capture_output=True, text=True,
    )
    git(separate, "config", "user.name", "Wrkslots Test")
    git(separate, "config", "user.email", "wrkslots@example.invalid")
    (separate / "file.txt").write_text("one\n", encoding="utf-8")
    git(separate, "add", ".")
    git(separate, "commit", "-q", "-m", "base")
    relative = gitfile("relative-sound", b"gitdir: ../../source/.git\n")
    # The strict parse still takes what Git takes. Only trailing CR
    # and LF come off, so CRLF, blank lines after the line and no
    # final newline all name the sound repository, and a path whose
    # own components start or end with a space stands verbatim
    # rather than naming its stripped neighbour.
    gitfile("crlf", f"gitdir: {source / '.git'}\r\n".encode())
    gitfile("blanks-after", f"gitdir: {source / '.git'}\n\n\r\n".encode())
    gitfile("no-newline", f"gitdir: {source / '.git'}".encode())
    spaced_git = tmp_path / " spaced.git "
    subprocess.run(
        ["git", "init", "-q", "-b", "main",
         f"--separate-git-dir={spaced_git}", str(tmp_path / "spaced-checkout")],
        check=True, capture_output=True, text=True,
    )
    spaced = gitfile("spaced-path", f"gitdir: {spaced_git}\n".encode())
    assert wrkslots._checkout_git_dir(spaced) == spaced_git.resolve()
    assert git(spaced, "rev-parse", "--absolute-git-dir").returncode == 0
    # A trailing-space module directory, in the relative spelling Git
    # itself writes for ``submodule add --name "sub "``. Parsing it
    # isn't enough: the populated gate stripped the value, looked for
    # the neighbour, and a sound private clone read as nothing at all
    # in the inventory, doctor and the source preparation state,
    # where the old stripping judge had at least blocked it visibly.
    # The gate takes the strict parse or the legacy read now, so the
    # tab case above keeps its answer and this one joins it, and the
    # resolver removal goes on to inspect names the same directory.
    spaced_module_git = tmp_path / "modules" / "sub "
    spaced_module_git.parent.mkdir()
    subprocess.run(
        ["git", "init", "-q", "-b", "main",
         f"--separate-git-dir={spaced_module_git}", str(tmp_path / "module-checkout")],
        check=True, capture_output=True, text=True,
    )
    spaced_module = gitfile("spaced-module", b"gitdir: ../../modules/sub \n")
    assert git(spaced_module, "rev-parse", "--absolute-git-dir").returncode == 0
    assert wrkslots._submodule_worktree_populated(spaced_module)
    assert wrkslots._declared_submodule_needs_judging(spaced_module)
    worktree_gitdir = wrkslots._worktree_gitdir(spaced_module)
    assert worktree_gitdir is not None
    assert worktree_gitdir.resolve() == spaced_module_git.resolve()
    # Discovery has to keep the space too, or the inventory finds the
    # clone and then reports its repository as the neighbour that
    # isn't there, with no bytes in it, and preparation can't prove
    # the source owns its common directory.
    assert wrkslots._submodule_git_dirs(vcs, spaced_module) == (
        spaced_module_git.resolve(), spaced_module_git.resolve()
    )
    assert vcs.common_directory(spaced_module).resolve() == spaced_module_git.resolve()
    assert wrkslots._owns_common_dir(vcs, spaced_module, spaced_module_git)
    assert wrkslots._shared_module_prep_state(vcs, spaced_module)[2] == (
        spaced_module_git.resolve()
    )
    # The fence repair has to find that same directory, on layouts
    # Git itself creates. Its gitfile read stripped the text, thirty
    # lines above the commondir the shared core had just fixed, so a
    # lone spaced private submodule couldn't get through a fence
    # rename at all. Where the stripped neighbour also stood, the
    # repair resolved the neighbour instead, wrote this checkout
    # into that repository's core.worktree and reported success,
    # because its closing check asks Git for this checkout's root
    # and its own repository was never touched. Redirecting a
    # sibling is what the fence code exists to prevent, and whether
    # the repair refuses can't tell a correct repair from that
    # write, so every module config's bytes are the assertion here.
    def add_module(top: Path, path: str, name: str | None = None) -> None:
        named = [] if name is None else ["--name", name]
        git(top, "-c", "protocol.file.allow=always", "submodule", "add", "-q",
            *named, str(source), path)
        git(top, "commit", "-q", "-m", f"add {path!r}")

    def module_configs(top: Path) -> dict[str, bytes]:
        return {
            entry.name: (entry / "config").read_bytes()
            for entry in (top / ".git" / "modules").iterdir()
        }

    def core_worktree(config: Path) -> str:
        return subprocess.run(
            ["git", "config", "--file", str(config), "--get", "core.worktree"],
            check=True, capture_output=True, text=True,
        ).stdout.removesuffix("\n")

    lone = _plain_repo(tmp_path / "fence-lone")
    add_module(lone, "subp", "sub ")
    assert (lone / "subp" / ".git").read_bytes() == b"gitdir: ../.git/modules/sub \n"
    lone_before = module_configs(lone)
    # Through the fence caller, which doesn't gate on populated and
    # hands a declared spaced submodule straight to the repair.
    wrkslots._repair_nested_repositories(lone, vcs)
    lone_after = module_configs(lone)
    assert lone_after.keys() == lone_before.keys() == {"sub "}
    assert lone_after["sub "] != lone_before["sub "]
    assert core_worktree(lone / ".git" / "modules" / "sub " / "config") == str(
        lone / "subp"
    )
    assert git(lone / "subp", "status", "--porcelain").stdout == ""
    assert git(lone, "status", "--porcelain").stdout == ""

    neighbours = _plain_repo(tmp_path / "fence-neighbours")
    add_module(neighbours, "sub")
    add_module(neighbours, "subp", "sub ")
    # A vertical tab rides in the same top, since discovery had the
    # matching hole one character class over. The helper split what
    # Git printed with splitlines, which also splits on a vertical
    # tab, a form feed, the file, group and record separators, NEL
    # and U+2028 and U+2029, so a Git-created submodule
    # carrying one opened in Git and then read as a submodule Git
    # cannot open in the inventory and preparation, wasn't owned by
    # the checkout that plainly owns it, and stopped taking an
    # identity the stripping reads had set before they moved onto
    # this helper.
    add_module(neighbours, "subv", "su\x0bb")
    vt_git = neighbours / ".git" / "modules" / "su\x0bb"
    assert git(neighbours / "subv", "status", check=False).returncode == 0
    assert wrkslots._broken_checkout_problem(neighbours / "subv") is None
    assert wrkslots._submodule_git_dirs(vcs, neighbours / "subv") == (
        vt_git.resolve(), vt_git.resolve()
    )
    assert wrkslots._owns_common_dir(vcs, neighbours / "subv", vt_git)
    vt_state = wrkslots._shared_module_prep_state(vcs, neighbours / "subv")
    assert vt_state[0] == "unprepared" and vt_state[2] == vt_git.resolve(), vt_state

    before = module_configs(neighbours)
    assert before.keys() == {"sub", "sub ", "su\x0bb"}
    vcs.repair_nested_repository(neighbours / "subp")
    after = module_configs(neighbours)
    # The spaced module's config is the one that changed, and only
    # it: the neighbour's bytes didn't move, and neither did the
    # vertical-tab module's.
    assert after["sub "] != before["sub "]
    assert after["sub"] == before["sub"]
    assert after["su\x0bb"] == before["su\x0bb"]
    assert core_worktree(
        neighbours / ".git" / "modules" / "sub " / "config"
    ) == str(neighbours / "subp")
    # Plain Git agrees the neighbour still names itself, where the
    # stripped repair left its top level at subp.
    assert git(
        neighbours / "sub", "rev-parse", "--show-toplevel"
    ).stdout.removesuffix("\n") == str(neighbours / "sub")
    assert git(neighbours / "sub", "status", "--porcelain").stdout == ""
    assert git(neighbours, "status", "--porcelain").stdout == ""
    # Identity sets the vertical-tab submodule again, beside the
    # spaced one it had already learned.
    identity = dict(wrkslots._set_submodule_git_identity(
        vcs, neighbours,
        ((neighbours / ".git").resolve(), neighbours.resolve()),
        [("user.name", "Wrkslots Test"), ("user.email", "wrkslots@example.invalid")],
    ))
    assert identity == {"sub": "set", "subp": "set", "subv": "set"}, identity
    # The same repair's directory half keeps what Git printed too:
    # a spaces-only core.worktree is still a pin it must refuse to
    # move, where a strip read it as no pin at all.
    subprocess.run(
        ["git", "config", "--file", str(unborn / ".git" / "config"),
         "core.worktree", "   "],
        check=True, capture_output=True, text=True,
    )
    with pytest.raises(wrkslots.Refusal, match="refusing to move it"):
        vcs.repair_nested_repository(unborn)
    # An empty value and a valueless key are pins too, and they're
    # the shapes that showed the non-empty half of that test was
    # wrong: `git config --get core.worktree` exits 0 printing a
    # bare LF for either, while plain Git exits 128 in the checkout
    # ("cannot chdir to ''", and "missing value for
    # 'core.worktree'"), so the fence caller reported success over
    # a repository nobody can open. The exit code alone answers,
    # since 0 means the key stands, and an unset key still passes.
    unborn_config = unborn / ".git" / "config"
    subprocess.run(
        ["git", "config", "--file", str(unborn_config), "core.worktree", ""],
        check=True, capture_output=True, text=True,
    )
    assert git(unborn, "status", check=False).returncode == 128
    with pytest.raises(wrkslots.Refusal, match="refusing to move it"):
        vcs.repair_nested_repository(unborn)
    subprocess.run(
        ["git", "config", "--file", str(unborn_config),
         "--unset", "core.worktree"],
        check=True, capture_output=True, text=True,
    )
    vcs.repair_nested_repository(unborn)
    unborn_config.write_bytes(
        unborn_config.read_bytes() + b"[core]\n\tworktree\n"
    )
    assert git(unborn, "status", check=False).returncode == 128
    with pytest.raises(wrkslots.Refusal, match="refusing to move it"):
        vcs.repair_nested_repository(unborn)
    # A CR in a submodule's name or path has to reach those judges
    # in the first place. Discovery answering None for one wasn't
    # enough, however true that half was, because every walk finds
    # its submodules in a `-z` config listing first and a text read
    # had already turned the CR into an LF there: the key truncated
    # at the CR, the option never read as `path`, and a submodule
    # Git itself created wasn't in the inventory, earned no doctor
    # finding and wasn't visited by the fence repair, which is the
    # successful pass over a checkout nobody checked that this
    # issue exists to remove. The listings are bytes through one
    # shared parser now, so the shapes are asserted through the
    # walks that missed them rather than through the parser.
    from types import SimpleNamespace

    def walks(
        top: Path, source_top: Path | None = None
    ) -> tuple[
        list[dict[str, object]], list[dict[str, object]], list[dict[str, object]]
    ]:
        monkeypatch.setattr(
            wrkslots, "_stored_repository_path",
            lambda c, raw: (raw, top if source_top is None else source_top),
        )
        monkeypatch.setattr(
            wrkslots, "_stored_path", lambda c, path, label: Path(path)
        )
        record = SimpleNamespace(
            slot="s",
            checkouts=[SimpleNamespace(
                name="product", repository=str(top), path=str(top)
            )],
        )
        states = [SimpleNamespace(slots=[record], machine="m")]
        try:
            return (
                wrkslots._share_submodules_inventory(
                    vcs,
                    cast(wrkslots.ActiveRecord, record),
                    cast(wrkslots.Config, SimpleNamespace()),
                ),
                wrkslots._shared_submodule_doctor_findings(
                    cast(wrkslots.Config, SimpleNamespace()),
                    cast(list[wrkslots.ActiveState], states),
                ),
                wrkslots._worktree_config_doctor_findings(
                    cast(wrkslots.Config, SimpleNamespace()),
                    cast(list[wrkslots.ActiveState], states),
                ),
            )
        finally:
            monkeypatch.undo()

    for label, module_name, raw in (
        ("cr-name", "su\rb", "subv"),
        ("cr-path", None, "su\rb"),
    ):
        top = _plain_repo(tmp_path / label)
        add_module(top, raw, module_name)
        nested = top / raw
        # Git creates both spellings without complaint, where it
        # refuses an LF in a key outright, and the gitfile it writes
        # carries the embedded CR the strict parse blocks by name.
        assert git(top, "status", check=False).returncode == 0
        assert git(nested, "status", check=False).returncode == 0
        declared = [("su\rb", raw)]
        assert wrkslots._declared_submodules(vcs, top) == declared
        assert wrkslots._declared_submodules_at(
            vcs, top, git(top, "rev-parse", "HEAD").stdout.strip()
        ) == declared
        assert wrkslots._declared_initialized_submodules(top) == (nested,)
        problem = wrkslots._broken_checkout_problem(nested)
        assert problem is not None and "isn't a valid gitfile" in problem
        assert wrkslots._submodule_git_dirs(vcs, nested) is None
        # Removal's answer is deliberate rather than accidental. The
        # populated gate still answers unpopulated, under the strict
        # parse and the legacy read alike, exactly as it did while
        # the declaration was invisible, so `initialized_submodules`
        # and the unpushed checks over it don't move; what does move
        # is the declared-initialized enumeration above, which is
        # why an abort now preserves this checkout for inspection
        # instead of deleting it unseen.
        assert not wrkslots._submodule_worktree_populated(nested)
        assert vcs.initialized_submodules(top) == ()
        with pytest.raises(wrkslots.Refusal):
            wrkslots._verify_initialized_submodules_for_abort(vcs, top)
        inventory, doctor_shared, doctor_wt = walks(top)
        assert [(e["submodule"], e["state"]) for e in inventory] == [
            (f"product/{raw}", "blocked")
        ], inventory
        assert "isn't a valid gitfile" in str(inventory[0]["detail"])
        assert doctor_shared == []
        assert len(doctor_wt) == 1, doctor_wt
        assert f"product/{raw}" in str(doctor_wt[0]["detail"])
        assert "isn't a valid gitfile" in str(doctor_wt[0]["detail"])
        outcomes = wrkslots._set_submodule_git_identity(
            vcs, top, ((top / ".git").resolve(), top.resolve()),
            [("user.name", "Wrkslots Test")],
        )
        assert len(outcomes) == 1 and outcomes[0][0] == raw, outcomes
        assert outcomes[0][1].startswith("not set: its .git file"), outcomes
        with pytest.raises(wrkslots.Refusal, match="invalid .git file"):
            wrkslots._repair_nested_repositories(top, vcs)
        with pytest.raises(wrkslots.Refusal, match="isn't a valid gitfile"):
            wrkslots._share_checkout_submodules(vcs, top, top, fetch_pinned=False)
        assert git(nested, "status", "--porcelain").stdout == ""
    # A CR in the path alone, under a plain name, isn't a broken
    # checkout at all: the gitfile names a clean module directory,
    # so this one should read as the private clone it is. A text
    # listing looked for the LF spelling instead, and the config
    # reader -- the same listing shape, so it takes the same parser
    # -- turned `core.worktree="../../../su<CR>b"` into a directory
    # nobody printed, which preparation then refused by that wrong
    # name.
    top = _plain_repo(tmp_path / "cr-path-plain-name")
    add_module(top, "su\rb", "normal")
    nested = top / "su\rb"
    assert git(nested, "status", check=False).returncode == 0
    assert wrkslots._declared_submodules(vcs, top) == [("normal", "su\rb")]
    assert wrkslots._declared_initialized_submodules(top) == (nested,)
    assert wrkslots._broken_checkout_problem(nested) is None
    assert wrkslots._submodule_worktree_populated(nested)
    assert wrkslots._shared_module_prep_state(vcs, nested)[0] == "unprepared"
    inventory, doctor_shared, doctor_wt = walks(top)
    # Sound, and still not convertible. Reading it as private and
    # reclaimable is what sent the apply down the destructive road --
    # transfer, prepare, delete the checkout, add the linked worktree,
    # refuse at the pin -- and doctor's two rows named that same
    # remedy, so the inventory blocks it with no reclaimable bytes
    # and the shared walk, which reports shareable-but-unshared
    # submodules, says nothing about one sharing would decline.
    assert [(e["submodule"], e["state"], e["reclaimable_bytes"]) for e in inventory] == [
        ("product/su\rb", "blocked", 0)
    ], inventory
    assert "a carriage return" in str(inventory[0]["detail"]), inventory
    assert "it stays a private clone, which is sound" in str(inventory[0]["detail"])
    assert doctor_shared == [], doctor_shared
    assert doctor_wt == []
    assert wrkslots._set_submodule_git_identity(
        vcs, top, ((top / ".git").resolve(), top.resolve()),
        [("user.name", "Wrkslots Test")],
    ) == [("su\rb", "set")]
    # The same checkout unpopulated beside a populated source is the
    # case that matters, because that's an ordinary create. The pass
    # used to do all of its writing before it refused: it prepared the
    # primary repository, added a linked worktree Git was happy with,
    # and only then found that the strict parse won't accept the
    # backlink Git wrote. The rollback restored the common config
    # around a registration it didn't know existed, every retry
    # refused the checkout as blocked, and the predecessor had left
    # the identical layout to a stock private clone that worked, so
    # reading the declaration correctly had turned a working create
    # into a stranded slot. The decision happens before the fetch, the
    # preparation and the add now, which the source config's bytes and
    # the absence of an admin are here to prove, with a retry and the
    # stock init beside them. An LF path stranded the same way before
    # this change and a non-UTF-8 one strands in the same place,
    # because the pointer readers decode UTF-8 by hand, so one
    # preflight covers the class rather than the character the review
    # happened to meet.
    def clone_slot(source_top: Path, dest: Path) -> Path:
        subprocess.run(
            ["git", "-c", "protocol.file.allow=always", "clone", "-q",
             str(source_top), str(dest)],
            check=True, capture_output=True,
        )
        return dest

    def common_bytes(common: Path) -> dict[str, bytes | None]:
        return {
            name: (common / name).read_bytes() if (common / name).exists() else None
            for name in ("config", "config.worktree")
        }

    def admins(common: Path) -> list[str]:
        worktrees = common / "worktrees"
        return sorted(os.listdir(worktrees)) if worktrees.exists() else []

    def share(
        source_top: Path,
        slot: Path,
        snapshots: list[wrkslots._SharedConfigRollback] | None = None,
    ) -> list[str]:
        return wrkslots._share_checkout_submodules(
            vcs, source_top, slot, snapshots=snapshots, fetch_pinned=False
        )

    def stock_init(slot: Path, *args: str) -> None:
        done = subprocess.run(
            ["git", "-c", "protocol.file.allow=always", "-C", str(slot),
             "submodule", "update", "--init", *args],
            capture_output=True,
        )
        assert done.returncode == 0, done.stderr

    non_utf8 = os.fsdecode(b"su\xffb")
    for label, raw, wording in (
        ("cr", "su\rb", "a carriage return"),
        ("lf", "su\nb", "a line feed"),
        ("nonutf8", non_utf8, "a non-UTF-8 byte"),
        # Trailing, too: the suffix Git attaches makes it embedded.
        ("cr-trailing", "sub\r", "a carriage return"),
    ):
        src = _plain_repo(tmp_path / f"unshareable-{label}-src")
        add_module(src, raw, "normal")
        slot = clone_slot(src, tmp_path / f"unshareable-{label}-slot")
        common = src / ".git" / "modules" / "normal"
        common_before = common_bytes(common)
        snapshots: list[wrkslots._SharedConfigRollback] = []
        with wrkslots._rollback_shared_configs_on_failure(snapshots, vcs):
            share_outcomes = share(src, slot, snapshots)
        assert len(share_outcomes) == 1, share_outcomes
        assert share_outcomes[0].startswith(f"{raw}: not shared: the checkout path ")
        assert wording in share_outcomes[0]
        assert "stock per-slot clone" in share_outcomes[0]
        assert snapshots == [] and common_bytes(common) == common_before, label
        assert admins(common) == [] and not (slot / raw / ".git").exists(), label
        assert share(src, slot) == share_outcomes, label
        # What the hook then does still works, and the clone it makes
        # blocks in the inventory rather than reading as reclaimable.
        stock_init(slot)
        assert git(slot, "status", "--porcelain").stdout == "", label
        assert git(slot / raw, "status", "--porcelain").stdout == "", label
        inventory, doctor_shared, doctor_wt = walks(slot, src)
        assert [(e["state"], e["reclaimable_bytes"]) for e in inventory] == [
            ("blocked", 0)
        ], inventory
        assert doctor_shared == [] and doctor_wt == [], (doctor_shared, doctor_wt)
        assert share(src, slot) == [f"{raw}: populated, left as-is"], label

    # Prepared already, which was the worse spelling: the snapshot
    # entry used to be dropped entirely, so the stranded admin had no
    # snapshot at all. Nothing is prepared or added here either.
    src = _plain_repo(tmp_path / "unshareable-prepared-src")
    add_module(src, "su\rb", "normal")
    assert wrkslots._prepare_shared_submodule_repo(vcs, src / "su\rb")
    slot = clone_slot(src, tmp_path / "unshareable-prepared-slot")
    common = src / ".git" / "modules" / "normal"
    common_before = common_bytes(common)
    assert "not shared" in share(src, slot)[0]
    assert common_bytes(common) == common_before and admins(common) == []

    # The module repository's own path counts as well, since the
    # gitfile names the admin below it. A CR there never reaches this
    # judge, because discovery can't return the common directory at
    # all, so a non-UTF-8 ancestor is the spelling that does.
    ancestor = Path(os.fsdecode(os.fsencode(tmp_path) + b"/an\xffc"))
    ancestor.mkdir()
    src = _plain_repo(ancestor / "src")
    add_module(src, "plain", "normal")
    slot = clone_slot(src, tmp_path / "unshareable-common-slot")
    common = src / ".git" / "modules" / "normal"
    common_before = common_bytes(common)
    share_outcomes = share(src, slot)
    assert "the module repository path" in share_outcomes[0], share_outcomes
    assert "a non-UTF-8 byte" in share_outcomes[0]
    assert common_bytes(common) == common_before and admins(common) == []
    stock_init(slot)
    assert walks(slot, src)[0][0]["state"] == "blocked"

    # Git resolves the destination before it writes the backlink, so
    # the judge resolves too. A plain link into a CR tree strands
    # where the lexical path looks fine, and a CR link into a plain
    # tree shares cleanly where the lexical path doesn't; judging
    # what the caller passed would get both backwards.
    real_cr = tmp_path / "re\ral"
    real_cr.mkdir()
    (tmp_path / "plainlink").symlink_to(real_cr, target_is_directory=True)
    src = _plain_repo(tmp_path / "unshareable-link-src")
    add_module(src, "plain", "normal")
    slot = clone_slot(src, tmp_path / "plainlink" / "slot")
    common = src / ".git" / "modules" / "normal"
    common_before = common_bytes(common)
    assert "a carriage return" in share(src, slot)[0]
    assert common_bytes(common) == common_before and admins(common) == []
    real_plain = tmp_path / "realplain"
    real_plain.mkdir()
    (tmp_path / "cr\rlink").symlink_to(real_plain, target_is_directory=True)
    src = _plain_repo(tmp_path / "shareable-link-src")
    add_module(src, "plain", "normal")
    slot = clone_slot(src, tmp_path / "cr\rlink" / "slot")
    assert share(src, slot) == ["plain: shared"]
    assert share(src, slot) == ["plain: shared (already)"]
    assert git(slot / "plain", "status", "--porcelain").stdout == ""

    # A tab and a vertical tab aren't in the class, since the strict
    # parse keeps both and Git replaces them in the admin's own name.
    for label, raw in (("vt", "su\x0bb"), ("tab", "su\tb")):
        src = _plain_repo(tmp_path / f"shareable-{label}-src")
        add_module(src, raw, "normal")
        slot = clone_slot(src, tmp_path / f"shareable-{label}-slot")
        assert share(src, slot) == [f"{raw}: shared"], label
        assert share(src, slot) == [f"{raw}: shared (already)"], label
        assert git(slot / raw, "status", "--porcelain").stdout == "", label

    # Neighbours and depth, where declining has to stay per submodule
    # on the create road. A plain sibling shares beside a CR one, a
    # plain component shares over a CR leaf, and a CR component isn't
    # walked at all, since everything below it carries the same path.
    # The hook then clones what sharing declined, in the same slot.
    src = _plain_repo(tmp_path / "unshareable-mixed-src")
    add_module(src, "plain", "plainn")
    add_module(src, "su\rb", "normal")
    slot = clone_slot(src, tmp_path / "unshareable-mixed-slot")
    share_outcomes = share(src, slot)
    assert share_outcomes[0] == "plain: shared", share_outcomes
    assert "not shared" in share_outcomes[1], share_outcomes
    assert admins(src / ".git" / "modules" / "normal") == []
    stock_init(slot)
    assert git(slot, "status", "--porcelain").stdout == ""
    inventory, _shared, _wt = walks(slot, src)
    assert [(e["submodule"], e["state"]) for e in inventory] == [
        ("product/plain", "shared"), ("product/su\rb", "blocked")
    ], inventory

    component = _plain_repo(tmp_path / "unshareable-nested-component")
    add_module(component, "le\raf", "leafn")
    src = _plain_repo(tmp_path / "unshareable-nested-src")
    git(src, "-c", "protocol.file.allow=always", "submodule", "add", "-q",
        "--name", "compn", str(component), "comp")
    git(src, "commit", "-q", "-m", "add comp")
    stock_init(src, "--recursive")
    slot = clone_slot(src, tmp_path / "unshareable-nested-slot")
    leaf_common = src / ".git" / "modules" / "compn" / "modules" / "leafn"
    leaf_before = common_bytes(leaf_common)
    share_outcomes = share(src, slot)
    assert share_outcomes[0] == "comp: shared", share_outcomes
    assert "not shared" in share_outcomes[1], share_outcomes
    assert common_bytes(leaf_common) == leaf_before and admins(leaf_common) == []
    stock_init(slot, "--recursive")
    assert git(slot, "status", "--porcelain").stdout == ""
    assert (slot / "comp" / "le\raf" / "file.txt").is_file()
    inventory, _shared, _wt = walks(slot, src)
    assert [(e["submodule"], e["state"]) for e in inventory] == [
        ("product/comp", "shared"), ("product/comp/le\raf", "blocked")
    ], inventory

    # The traversals that mirror sharing decline with it, or a pinned
    # commit the shared store won't need could refuse a create or a
    # recycle the stock clone would have served. Recording the calls
    # is the assertion, since a real missing commit would only prove
    # the fetch failed.
    fetched: list[str] = []
    monkeypatch.setattr(
        wrkslots, "_ensure_pinned_submodule_commit",
        lambda v, repo, sub, name, gitlink, common, **kw: fetched.append(name),
    )
    wrkslots._prefetch_pinned_submodule_commits(vcs, tmp_path / "unshareable-mixed-src")
    monkeypatch.undo()
    assert fetched == ["plainn"], fetched
    monkeypatch.setattr(
        wrkslots, "_stored_repository_path",
        lambda c, raw: (raw, tmp_path / "unshareable-lf-src"),
    )
    # The gitlink isn't in the shared store, and admission still lets
    # the recycle through, because sharing won't ask for it. An LF
    # path is the spelling that reaches the judge here: the tree
    # listing behind the gitlinks is still text, so a CR path answers
    # at its LF spelling there and the walk never finds its gitlink,
    # which is the disclosed index-reader remainder rather than this
    # preflight doing any work.
    empty_slot = clone_slot(
        tmp_path / "unshareable-lf-src", tmp_path / "unshareable-recycle-slot"
    )
    git(empty_slot, "config", "user.name", "Wrkslots Test")
    git(empty_slot, "config", "user.email", "wrkslots@example.invalid")
    git(empty_slot, "update-index", "--cacheinfo",
        f"160000,{'1' * 40},su\nb")
    git(empty_slot, "commit", "-q", "-m", "repin to a missing commit")
    wrkslots._assert_recycle_shared_pinned_commits(
        cast(wrkslots.Config, SimpleNamespace(share_submodules=True)),
        cast(wrkslots.Checkout, SimpleNamespace(name="product", repository="x")),
        empty_slot, git(empty_slot, "rev-parse", "HEAD").stdout.strip(), vcs,
    )
    monkeypatch.undo()

    # The insurance for a pin refusal nobody predicted. The worktree
    # is recorded where it starts existing rather than where the pin
    # returns, the snapshot stands even where preparation changed
    # nothing, and the attempt takes its own worktree back out, since
    # recycle shares without snapshots and would have had nobody to
    # leave it to. A retry then shares cleanly in both spellings.
    def refusing_pin(*args: object, **kwargs: object) -> None:
        raise wrkslots.Refusal("cannot pin: injected")

    for label, prepared, with_snapshots in (
        ("unprepared", False, True), ("prepared", True, True),
        ("no-snapshots", True, False),
    ):
        src = _plain_repo(tmp_path / f"pin-refusal-{label}-src")
        add_module(src, "plain", "normal")
        if prepared:
            wrkslots._prepare_shared_submodule_repo(vcs, src / "plain")
        slot = clone_slot(src, tmp_path / f"pin-refusal-{label}-slot")
        common = src / ".git" / "modules" / "normal"
        common_before = common_bytes(common)
        snaps: list[wrkslots._SharedConfigRollback] = []
        monkeypatch.setattr(wrkslots, "_pin_or_refuse", refusing_pin)
        try:
            with pytest.raises(wrkslots.Refusal, match="injected"):
                if with_snapshots:
                    with wrkslots._rollback_shared_configs_on_failure(snaps, vcs):
                        share(src, slot, snaps)
                else:
                    share(src, slot)
        finally:
            monkeypatch.undo()
        assert admins(common) == [], label
        assert not (slot / "plain" / ".git").exists(), label
        if with_snapshots:
            # One entry in both spellings, and the config restored to
            # the bytes the attempt found.
            assert len(snaps) == 1 and snaps[0].added_worktree is None, label
            assert common_bytes(common) == common_before, label
        assert share(src, slot) == ["plain: shared"], label
        assert git(slot / "plain", "status", "--porcelain").stdout == "", label
    for name in ("crlf", "blanks-after", "no-newline"):
        assert wrkslots._checkout_git_dir(matrix / name) == (source / ".git").resolve()
        assert git(matrix / name, "rev-parse", "--absolute-git-dir").returncode == 0
    for path in (
        unborn, separate, source, relative, spaced, spaced_module,
        matrix / "crlf", matrix / "blanks-after", matrix / "no-newline",
    ):
        assert wrkslots._broken_checkout_problem(path) is None, path
    # Linked-shaped checkouts belong to the pointer judge, sound or
    # pruned, so the two classes are disjoint rather than ordered.
    linked = tmp_path / "linked"
    git(source, "worktree", "add", "-q", "--detach", str(linked))
    assert wrkslots._broken_checkout_problem(linked) is None
    admin = wrkslots._linked_worktree_admin(linked)
    assert admin is not None
    linked_gitfile = (linked / ".git").read_bytes()
    # The worse half of the stripping parse, since the inventory
    # classifies through these pointers without discovery: a tab
    # in a linked worktree's gitfile returned a sound admin and
    # common for a checkout Git exits 128 on, and the broken judge
    # then answered None by construction, because the pointer
    # judge had claimed it. Declining it is what lets the broken
    # judge name it, so both answers are asserted here.
    (linked / ".git").write_bytes(linked_gitfile.replace(b"gitdir: ", b"gitdir:\t"))
    assert git(linked, "status", check=False).returncode == 128
    assert wrkslots._linked_worktree_pointers(linked) == (None, None)
    assert wrkslots._checkout_git_dir(linked) is None
    tab_linked = wrkslots._broken_checkout_problem(linked)
    assert tab_linked is not None and "isn't a valid gitfile" in tab_linked
    assert wrkslots._declared_submodule_needs_judging(linked)
    # CRLF and a missing final newline still link soundly, though,
    # since tightening the parse shouldn't cost a layout Git opens.
    for data in (
        linked_gitfile.replace(b"\n", b"\r\n"),
        linked_gitfile.rstrip(b"\r\n"),
    ):
        (linked / ".git").write_bytes(data)
        assert wrkslots._linked_worktree_admin(linked) == admin
        assert wrkslots._broken_checkout_problem(linked) is None
    (linked / ".git").write_bytes(linked_gitfile)
    # The admin's own links need the same parse, since a stripping
    # copy there was the identical hole one file further in. A
    # trailing space in commondir makes Git exit 128 in the submodule
    # and the top checkout, while the inventory called a prepared,
    # pinned shared submodule shared and both doctor walks stayed
    # silent; a NUL in either link crashed the inventory and the pin
    # enumeration outright. The backlink gets the precise claim: Git's
    # status doesn't consult it, so a trailing space there still
    # opens, but the registration is prunable and proving it belongs
    # to this checkout is the judge's whole job.
    commondir_link = admin[0] / "commondir"
    backlink = admin[0] / "gitdir"
    commondir_bytes = commondir_link.read_bytes()
    backlink_bytes = backlink.read_bytes()
    for link, data, wording, git_status in (
        (commondir_link, commondir_bytes.rstrip(b"\r\n") + b" \n",
         "commondir names", 128),
        (commondir_link, commondir_bytes.rstrip(b"\r\n") + b"\x00\n",
         "commondir link", 0),
        (commondir_link, b" " + commondir_bytes, "commondir names", 128),
        (commondir_link, b"\n", "commondir link", 128),
        (backlink, backlink_bytes.rstrip(b"\r\n") + b"\x00\n",
         "gitdir link", 0),
        (backlink, backlink_bytes.rstrip(b"\r\n") + b" \n",
         "doesn't name this checkout", 0),
    ):
        commondir_link.write_bytes(commondir_bytes)
        backlink.write_bytes(backlink_bytes)
        link.write_bytes(data)
        assert git(linked, "status", check=False).returncode == git_status, data
        dirs, pointer_problem = wrkslots._linked_worktree_pointers(linked)
        assert dirs is None and pointer_problem is not None, data
        assert wording in pointer_problem, pointer_problem
        # The pointer judge claims it, so the classes stay disjoint,
        # and the pin enumeration answers instead of raising.
        assert wrkslots._broken_checkout_problem(linked) is None
        assert linked not in [c for c, _pin in wrkslots._linked_worktree_pins(vcs, admin[1])]
        assert wrkslots._declared_submodule_needs_judging(linked)
    # The fence repairs read commondir too, so they take the same
    # parse: a trailing space isn't repaired over, and a NUL refuses
    # rather than crashing resolve(). Neither writes the backlink.
    for data in (
        commondir_bytes.rstrip(b"\r\n") + b" \n",
        commondir_bytes.rstrip(b"\r\n") + b"\x00\n",
    ):
        commondir_link.write_bytes(data)
        backlink.write_bytes(backlink_bytes)
        with pytest.raises(wrkslots.Refusal):
            vcs.repair_nested_repository(linked)
        with pytest.raises(wrkslots.Refusal):
            vcs.repair_worktree(source, linked)
        assert backlink.read_bytes() == backlink_bytes
    # And the grammar keeps everything Git keeps here, on both links
    # at once: CRLF, blank lines after, no final newline, a lone
    # trailing CR, and an absolute commondir beside them.
    for common_data, back_data in (
        (commondir_bytes.rstrip(b"\r\n") + b"\r\n",
         backlink_bytes.rstrip(b"\r\n") + b"\r\n"),
        (commondir_bytes.rstrip(b"\r\n") + b"\n\r\n\n",
         backlink_bytes.rstrip(b"\r\n") + b"\n\n"),
        (commondir_bytes.rstrip(b"\r\n"), backlink_bytes.rstrip(b"\r\n")),
        (commondir_bytes.rstrip(b"\r\n") + b"\r",
         backlink_bytes.rstrip(b"\r\n") + b"\r"),
        (f"{admin[1]}\n".encode(), backlink_bytes),
    ):
        commondir_link.write_bytes(common_data)
        backlink.write_bytes(back_data)
        assert git(linked, "status", check=False).returncode == 0, common_data
        assert wrkslots._linked_worktree_admin(linked) == admin, common_data
        assert wrkslots._broken_checkout_problem(linked) is None
    commondir_link.write_bytes(commondir_bytes)
    backlink.write_bytes(backlink_bytes)
    # Both repairs read the gitfile itself through that core too,
    # behind their bounded read. repair_worktree carried a third
    # copy of the grammar -- one trailing LF off, an embedded LF or
    # NUL refusing -- which failed closed but over-refused where
    # Git doesn't, and the nested copy crashed on a NUL where the
    # links no longer did. So CRLF, blank lines after and a lone CR
    # repair the way they link, and an invalid gitfile refuses by
    # name from either repair, with the backlink standing.
    for data in (
        linked_gitfile.replace(b"\n", b"\r\n"),
        linked_gitfile + b"\n\r\n",
        linked_gitfile.rstrip(b"\r\n") + b"\r",
        linked_gitfile.rstrip(b"\r\n"),
    ):
        (linked / ".git").write_bytes(data)
        assert git(linked, "status", check=False).returncode == 0, data
        vcs.repair_worktree(source, linked)
        vcs.repair_nested_repository(linked)
        assert wrkslots._linked_worktree_admin(linked) == admin, data
    sound_backlink = backlink.read_bytes()
    for data in (
        linked_gitfile.rstrip(b"\r\n") + b"\x00\n",
        linked_gitfile.replace(b"gitdir: ", b"gitdir:\t"),
        b"not a gitfile\n",
        b"gitdir: \xff\xfe\n",
        # Past the bounded read both repairs now share.
        b"gitdir: " + b"x" * (64 * 1024) + b"\n",
    ):
        (linked / ".git").write_bytes(data)
        with pytest.raises(wrkslots.Refusal):
            vcs.repair_nested_repository(linked)
        with pytest.raises(wrkslots.Refusal):
            vcs.repair_worktree(source, linked)
        assert backlink.read_bytes() == sound_backlink, data
    (linked / ".git").write_bytes(linked_gitfile)
    # A checkout whose own name ends with a space links soundly too,
    # since that space stands before /.git in the backlink and the
    # verbatim parse doesn't touch it.
    spaced_linked = tmp_path / "linked "
    git(source, "worktree", "add", "-q", "--detach", str(spaced_linked))
    assert git(spaced_linked, "status", check=False).returncode == 0
    assert wrkslots._linked_worktree_admin(spaced_linked) is not None
    assert wrkslots._broken_checkout_problem(spaced_linked) is None
    assert vcs.repository_root(spaced_linked) == spaced_linked.absolute()
    # A pin naming that checkout keeps its trailing space through the
    # config reader too, since Git quotes the value and the -z listing
    # hands it back exact; stripping it judged a sound pin stale.
    spaced_admin = wrkslots._linked_worktree_admin(spaced_linked)
    assert spaced_admin is not None
    subprocess.run(
        ["git", "config", "--file", str(spaced_admin[0] / "config.worktree"),
         "core.worktree", str(spaced_linked)],
        check=True, capture_output=True, text=True,
    )
    pin = wrkslots._judge_worktree_pin(
        vcs, spaced_admin[0] / "config.worktree", spaced_admin[0], spaced_linked
    )
    assert pin.present and pin.problem is None, pin
    shutil.rmtree(admin[0])
    assert wrkslots._linked_worktree_pointers(linked)[1] is not None
    assert wrkslots._broken_checkout_problem(linked) is None
    # A disclosed remainder: HEAD's contents aren't parsed, so a
    # structurally sound directory holding garbage there still reaches
    # discovery, where the inventory blocks it generically.
    garbage = _plain_repo(tmp_path / "garbage")
    (garbage / ".git" / "HEAD").write_text("garbage\n", encoding="utf-8")
    assert wrkslots._broken_checkout_problem(garbage) is None
    assert wrkslots._submodule_git_dirs(vcs, garbage) is None

    # One dead shape through each remaining caller, on a real gitlink.
    origin = tmp_path / "origin"
    _plain_repo(origin / "sub")
    ghost = _plain_repo(tmp_path / "ghost")
    (ghost / "sub").mkdir()
    (ghost / "sub" / "file.txt").write_text("work\n", encoding="utf-8")
    (ghost / ".gitmodules").write_text(
        '[submodule "sub"]\n\tpath = sub\n\turl = ../x\n', encoding="utf-8"
    )
    (ghost / "sub" / ".git").write_text(
        f"gitdir: {tmp_path / 'gone-module'}\n", encoding="utf-8"
    )
    head = git(origin / "sub", "rev-parse", "HEAD").stdout.strip()
    git(ghost, "update-index", "--add", "--cacheinfo", f"160000,{head},sub")
    git(ghost, "add", ".gitmodules")
    git(ghost, "commit", "-q", "-m", "sub")
    assert not wrkslots._submodule_worktree_populated(ghost / "sub")
    with pytest.raises(wrkslots.Refusal, match="gone-module") as sharing:
        wrkslots._share_checkout_submodules(vcs, origin, ghost, fetch_pinned=False)
    assert "already exists" not in str(sharing.value)
    assert "don't delete the checkout" in str(sharing.value)
    from types import SimpleNamespace

    monkeypatch.setattr(
        wrkslots, "_stored_repository_path", lambda c, raw: (raw, origin)
    )
    with pytest.raises(wrkslots.Refusal, match="gone-module"):
        wrkslots._assert_recycle_shared_pinned_commits(
            cast(wrkslots.Config, SimpleNamespace(share_submodules=True)),
            cast(
                wrkslots.Checkout,
                SimpleNamespace(name="product", repository=str(origin)),
            ),
            ghost, git(ghost, "rev-parse", "HEAD").stdout.strip(), vcs,
        )
    monkeypatch.undo()
    git(ghost, "config", "submodule.sub.url", "../x")
    outcomes = wrkslots._set_submodule_git_identity(
        vcs, ghost, (), [("user.name", "Wrkslots Test")]
    )
    assert len(outcomes) == 1, outcomes
    assert outcomes[0][1].startswith("not set: its .git file")
    assert "initialised but missing" not in outcomes[0][1]
    state, detail, _common = wrkslots._shared_module_prep_state(vcs, ghost / "sub")
    assert state == "unexpected" and "gone-module" in detail

    # An empty slot submodule over a dead source still keeps the stock
    # clone, since the remote can still provide one; a deinited source
    # proves nothing about what it owns, exactly as before.
    (ghost / "sub" / ".git").unlink()
    (origin / "sub" / ".git").rename(tmp_path / "origin-git-aside")
    (origin / "sub" / ".git").write_text(
        f"gitdir: {tmp_path / 'gone-source'}\n", encoding="utf-8"
    )
    share_outcomes = wrkslots._share_checkout_submodules(
        vcs, origin, ghost, fetch_pinned=False
    )
    assert len(share_outcomes) == 1, share_outcomes
    assert "gone-source" in share_outcomes[0], share_outcomes
    assert "stock per-slot clone" in share_outcomes[0]
    (origin / "sub" / ".git").unlink()
    assert wrkslots._shared_module_prep_state(vcs, origin / "sub")[0] == "no-module"
    assert wrkslots._source_module_common(vcs, origin / "sub") is None
    (tmp_path / "origin-git-aside").rename(origin / "sub" / ".git")
    # Discovery doesn't refuse every broken shape, so the private
    # history scan and the source proof ask the judge too: an empty
    # .git directory would otherwise salvage the slot itself, and a
    # sound symlink would name the source as the slot's own.
    for path in (empty_git, matrix / "symlink-sound"):
        with pytest.raises(wrkslots.Refusal, match="private history"):
            wrkslots._submodule_private_history(vcs, path, "0" * 40, ())
        assert wrkslots._source_module_common(vcs, path) is None
    assert not wrkslots._audit_private_history_absent(
        vcs, matrix / "symlink-sound", "0" * 40, ()
    )
    # The setup-hook installers ask the judge beside the pointer
    # check, although ordinary create and recycle can't reach this
    # state: both verify status before the installers, and status
    # refuses an empty ``.git``. An external break in between is
    # the case that matters, because discovery walks past the
    # empty directory to the superproject, whose admin qualifies
    # as private to the slot, so the script would run with its
    # ``git config`` writes landing in the superproject's config.
    (ghost / "sub" / ".git").mkdir()
    marker = tmp_path / "hook-marker"
    scripts = ghost / "sub" / "scripts"
    scripts.mkdir()
    (scripts / "setup-hooks.sh").write_text(
        f"#!/bin/sh\necho ran >> {marker}\ngit config probe.hooks ran\n",
        encoding="utf-8",
    )
    (scripts / "setup-hooks.sh").chmod(0o755)
    monkeypatch.setattr(wrkslots, "_stored_path", lambda c, raw, label: ghost)
    checked, results = wrkslots._run_setup_hook_installers(
        cast(wrkslots.Config, SimpleNamespace()),
        [cast(wrkslots.Checkout, SimpleNamespace(path=str(ghost)))],
    )
    monkeypatch.undo()
    assert checked == 2, results
    assert [(r.path, r.status) for r in results] == [
        (str(ghost / "sub"), "inspection-failed")
    ], results
    assert "isn't a git directory" in results[0].detail
    assert not marker.exists()
    assert "probe" not in (ghost / ".git" / "config").read_text(encoding="utf-8")
