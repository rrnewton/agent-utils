"""Deterministic TTL rescue against fixture repositories (#1293 slice 3).

Fixtures only: a scratch checkout and a local bare remote. Assertions name
refs, commits and bundles (and count rescue operations), never time.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

import dataclasses

import pytest

from wrkslots import cli
from wrkslots.tests.test_census_cost import _config


def _git(path: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(path), *args],
        check=True, capture_output=True, text=True,
    ).stdout.strip()


def _repo(tmp_path: Path) -> tuple[Path, Path]:
    remote = tmp_path / "remote.git"
    subprocess.run(["git", "init", "-q", "--bare", str(remote)], check=True)
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q")
    _git(repo, "-c", "user.name=fixture", "-c", "user.email=f@x.invalid",
         "commit", "-q", "--allow-empty", "-m", "base")
    _git(repo, "remote", "add", "origin", str(remote))
    return repo, remote


def _allow(tmp_path: Path, remote: Path) -> cli.Config:
    return dataclasses.replace(
        _config(tmp_path), salvage_push_remotes=(str(remote),)
    )


def _remote_ref(remote: Path, ref: str) -> str:
    return subprocess.run(
        ["git", f"--git-dir={remote}", "rev-parse", ref],
        check=True, capture_output=True, text=True,
    ).stdout.strip()


def test_dirty_branch_is_wip_committed_and_pushed_to_dated_rescue_ref(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        config=_allow(tmp_path, remote),
    )

    entries = {entry["branch"]: entry for entry in receipt["rescued"]}
    entry = entries["feat/x"]
    assert entry["rescue_ref"] == "refs/rescue/slot-a/20261114/feat/x"
    assert entry["pushed"] is True
    assert entry["wip_commit"] == _git(repo, "rev-parse", "HEAD")
    assert _remote_ref(remote, entry["rescue_ref"]) == entry["wip_commit"]
    assert receipt["bundle"] is None
    # status + add + commit + worktree push + the unchecked-out base branch.
    assert receipt["operations"] == 5


def test_detached_head_and_failed_push_fall_back_to_verified_bundle(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    _git(repo, "checkout", "-q", head)

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-b", date_str="20261114", remote="missing-remote",
        bundle_path=tmp_path / "bundles" / "slot-b.bundle",
    )

    entries = {entry["branch"]: entry for entry in receipt["rescued"]}
    entry = next(item for item in receipt["rescued"] if item["branch"].startswith("detached-"))
    assert entry["branch"] == f"detached-{_git(repo, 'rev-parse', '--short', 'HEAD')}"
    assert entries  # every local branch was attempted too
    assert entry["pushed"] is False
    bundle = Path(str(receipt["bundle"]))
    assert bundle.is_file()
    listed = subprocess.run(
        ["git", "-C", str(repo), "bundle", "list-heads", str(bundle)],
        check=True, capture_output=True, text=True,
    ).stdout
    assert head in listed


def test_override_root_keeps_rescues_as_branches(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-j", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-j.bundle",
        rescue_ref_root="refs/heads/rescue",
        config=_allow(tmp_path, remote),
    )

    entries = {entry["branch"]: entry for entry in receipt["rescued"]}
    assert entries["feat/x"]["rescue_ref"] == "refs/heads/rescue/slot-j/20261114/feat/x"
    assert _remote_ref(remote, "refs/heads/rescue/slot-j/20261114/feat/x")


def test_existing_ref_with_the_same_target_is_reused(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    first = cli._execute_ttl_rescue(
        repo, slot="slot-k", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-k.bundle",
        config=_allow(tmp_path, remote),
    )
    second = cli._execute_ttl_rescue(
        repo, slot="slot-k", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-k.bundle",
        config=_allow(tmp_path, remote),
    )
    first_refs = {entry["branch"]: entry["rescue_ref"] for entry in first["rescued"]}
    second_refs = {entry["branch"]: entry["rescue_ref"] for entry in second["rescued"]}
    assert first_refs == second_refs
    assert not any(ref.endswith("-2") for ref in second_refs.values())
    assert _remote_ref(remote, second_refs["feat/x"])


def test_existing_ref_with_a_different_target_is_suffixed_not_overwritten(
    tmp_path: Path,
) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    head = _git(repo, "rev-parse", "HEAD")
    # Someone else already holds the dated rescue ref at another commit.
    subprocess.run(
        ["git", "-C", str(repo), "-c", "user.name=fixture",
         "-c", "user.email=f@x.invalid", "commit", "-q", "--allow-empty",
         "-m", "more work"],
        check=True,
    )
    other = _git(repo, "rev-parse", "HEAD")
    _git(repo, "push", "origin", "HEAD:refs/rescue/slot-l/20261114/feat/x")
    _git(repo, "reset", "-q", "--hard", head)

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-l", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-l.bundle",
        config=_allow(tmp_path, remote),
    )

    entries = {entry["branch"]: entry for entry in receipt["rescued"]}
    assert entries["feat/x"]["rescue_ref"] == "refs/rescue/slot-l/20261114/feat/x-2"
    assert _remote_ref(remote, "refs/rescue/slot-l/20261114/feat/x") == other
    assert _remote_ref(remote, "refs/rescue/slot-l/20261114/feat/x-2") == head


def test_hook_renames_refs_and_words_the_wip_commit(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")

    def hook(request: cli._TtlRescueHookRequest) -> cli._TtlRescueHookDecision:
        assert "feat/x" in request["branches"]
        return {"ref_names": {"feat/x": "kept-work"}, "wip_message": "hook WIP"}

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-h", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-h.bundle", hook=hook,
        config=_allow(tmp_path, remote),
    )

    entries = {entry["branch"]: entry for entry in receipt["rescued"]}
    assert entries["feat/x"]["rescue_ref"] == "refs/rescue/slot-h/20261114/kept-work"
    subject = subprocess.run(
        ["git", f"--git-dir={remote}", "log", "-1", "--format=%s",
         "refs/rescue/slot-h/20261114/kept-work"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    assert subject == "hook WIP"


def test_a_failing_hook_falls_back_to_deterministic_names(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")

    def hook(request: cli._TtlRescueHookRequest) -> cli._TtlRescueHookDecision:
        raise RuntimeError("hook unavailable")

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-i", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-i.bundle", hook=hook,
        config=_allow(tmp_path, remote),
    )

    entries = {entry["branch"]: entry for entry in receipt["rescued"]}
    assert entries["feat/x"]["pushed"] is True
    assert _remote_ref(remote, "refs/rescue/slot-i/20261114/feat/x")


def test_shared_layout_rescues_only_the_slots_own_worktree(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    slot_wt = tmp_path / "slot-a-wt"
    other_wt = tmp_path / "slot-b-wt"
    _git(repo, "worktree", "add", "-q", "-b", "slot-a", str(slot_wt))
    _git(repo, "worktree", "add", "-q", "-b", "slot-b", str(other_wt))
    (slot_wt / "a.txt").write_text("slot a work\n", encoding="utf-8")
    (other_wt / "b.txt").write_text("slot b work\n", encoding="utf-8")
    (repo / "main.txt").write_text("tracked\n", encoding="utf-8")
    _git(repo, "add", "main.txt")
    _git(repo, "-c", "user.name=fixture", "-c", "user.email=f@x.invalid",
         "commit", "-q", "-m", "track main.txt")
    (repo / "main.txt").write_text("coordinator work\n", encoding="utf-8")
    _git(repo, "stash", "push", "-q", "-m", "shared stash")
    stash_sha = _git(repo, "rev-parse", "refs/stash")
    head_other = _git(other_wt, "rev-parse", "HEAD")
    head_main = _git(repo, "rev-parse", "HEAD")
    status_other = _git(other_wt, "status", "--porcelain")
    status_main = _git(repo, "status", "--porcelain")

    receipt = cli._execute_ttl_rescue(
        slot_wt, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        config=_allow(tmp_path, remote),
    )

    entries = receipt["rescued"]
    assert [entry["branch"] for entry in entries] == ["slot-a"]
    entry = entries[0]
    assert entry["pushed"] is True
    assert entry["wip_commit"] == _git(slot_wt, "rev-parse", "HEAD")
    assert _remote_ref(remote, entry["rescue_ref"]) == entry["wip_commit"]
    assert _git(other_wt, "rev-parse", "HEAD") == head_other
    assert _git(other_wt, "status", "--porcelain") == status_other
    assert _git(repo, "rev-parse", "HEAD") == head_main
    assert _git(repo, "status", "--porcelain") == status_main
    assert _git(repo, "rev-parse", "refs/stash") == stash_sha
    refs = subprocess.run(
        ["git", f"--git-dir={remote}", "for-each-ref", "--format=%(refname)"],
        check=True, capture_output=True, text=True,
    ).stdout
    assert "refs/rescue/slot-a/20261114/slot-a" in refs
    assert "slot-b" not in refs
    assert "stash" not in refs


def test_shared_main_worktree_refuses(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    linked = tmp_path / "linked-b"
    _git(repo, "worktree", "add", "-q", "-b", "slot-b", str(linked))
    head = _git(repo, "rev-parse", "HEAD")
    status = _git(repo, "status", "--porcelain")

    with pytest.raises(cli.Refusal, match="main worktree of a shared repository"):
        cli._execute_ttl_rescue(
            repo, slot="slot-a", date_str="20261114", remote="origin",
            bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        )

    assert _git(repo, "rev-parse", "HEAD") == head
    assert _git(repo, "status", "--porcelain") == status


def test_missing_dotgit_inside_parent_repo_refuses(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    slotlike = repo / "slotlike"
    slotlike.mkdir()
    (slotlike / "loose.txt").write_text("loose\n", encoding="utf-8")
    head = _git(repo, "rev-parse", "HEAD")
    status = _git(repo, "status", "--porcelain")

    with pytest.raises(cli.Refusal, match="own checkout"):
        cli._execute_ttl_rescue(
            slotlike, slot="slot-c", date_str="20261114", remote="origin",
            bundle_path=tmp_path / "bundles" / "slot-c.bundle",
        )

    assert _git(repo, "rev-parse", "HEAD") == head
    assert _git(repo, "status", "--porcelain") == status


def test_shared_bundle_fallback_holds_only_own_refs(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    slot_wt = tmp_path / "slot-a-wt"
    other_wt = tmp_path / "slot-b-wt"
    _git(repo, "worktree", "add", "-q", "-b", "slot-a", str(slot_wt))
    _git(repo, "worktree", "add", "-q", "-b", "slot-b", str(other_wt))
    (slot_wt / "a.txt").write_text("slot a work\n", encoding="utf-8")
    (other_wt / "b.txt").write_text("slot b committed\n", encoding="utf-8")
    _git(other_wt, "add", "b.txt")
    _git(other_wt, "-c", "user.name=fixture", "-c", "user.email=f@x.invalid",
         "commit", "-q", "-m", "slot b own work")
    head_other = _git(other_wt, "rev-parse", "HEAD")

    receipt = cli._execute_ttl_rescue(
        slot_wt, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
    )

    assert receipt["bundle"] is not None
    own_head = _git(slot_wt, "rev-parse", "HEAD")
    listed = subprocess.run(
        ["git", "-C", str(slot_wt), "bundle", "list-heads", str(receipt["bundle"])],
        check=True, capture_output=True, text=True,
    ).stdout
    assert own_head in listed
    assert head_other not in listed


def test_every_rescue_git_call_sets_no_lazy_fetch(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    repo, _remote = _repo(tmp_path)
    seen: list[tuple[Path, list[str], object]] = []
    original = cli._GitVcs._run

    def recording(repository: Path, args: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        seen.append((repository, list(args), kwargs.get("env_overrides")))
        return original(repository, args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(cli._GitVcs, "_run", staticmethod(recording))
    cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
    )

    assert any(a[:1] == ["symbolic-ref"] for _r, a, _o in seen)
    # The rescue's own calls run in the checkout; the shared bundle-verify
    # probe (--path-format) and its scratch repositories are excluded.
    own = [
        (a, o) for r, a, o in seen
        if r == repo and "--path-format=absolute" not in a
    ]
    assert own
    for _args, overrides in own:
        assert overrides == {"GIT_NO_LAZY_FETCH": "1"}


def test_shared_push_gated_off_writes_bundle_only(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    slot_wt = tmp_path / "slot-a-wt"
    other_wt = tmp_path / "slot-b-wt"
    _git(repo, "worktree", "add", "-q", "-b", "slot-a", str(slot_wt))
    _git(repo, "worktree", "add", "-q", "-b", "slot-b", str(other_wt))
    (slot_wt / "a.txt").write_text("slot a work\n", encoding="utf-8")
    config = _config(tmp_path)
    assert config.salvage_push_remotes == ()

    receipt = cli._execute_ttl_rescue(
        slot_wt, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        config=config,
    )

    assert all(entry["pushed"] is False for entry in receipt["rescued"])
    bundle = Path(str(receipt["bundle"]))
    assert bundle.is_file()
    own_head = _git(slot_wt, "rev-parse", "HEAD")
    listed = subprocess.run(
        ["git", "-C", str(slot_wt), "bundle", "list-heads", str(bundle)],
        check=True, capture_output=True, text=True,
    ).stdout
    assert own_head in listed
    refs = subprocess.run(
        ["git", f"--git-dir={remote}", "for-each-ref", "--format=%(refname)"],
        check=True, capture_output=True, text=True,
    ).stdout
    assert "refs/rescue/" not in refs


def test_standalone_push_gated_off_writes_bundle_only(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    config = _config(tmp_path)

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        config=config,
    )

    assert all(entry["pushed"] is False for entry in receipt["rescued"])
    assert receipt["bundle"] is not None
    assert Path(str(receipt["bundle"])).is_file()
    refs = subprocess.run(
        ["git", f"--git-dir={remote}", "for-each-ref", "--format=%(refname)"],
        check=True, capture_output=True, text=True,
    ).stdout
    assert "refs/rescue/" not in refs


def test_shared_push_allowed_by_config(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    slot_wt = tmp_path / "slot-a-wt"
    _git(repo, "worktree", "add", "-q", "-b", "slot-a", str(slot_wt))
    (slot_wt / "a.txt").write_text("slot a work\n", encoding="utf-8")
    config = dataclasses.replace(_config(tmp_path), salvage_push_remotes=(str(remote),))

    receipt = cli._execute_ttl_rescue(
        slot_wt, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        config=config,
    )

    entry = receipt["rescued"][0]
    assert entry["pushed"] is True
    assert _remote_ref(remote, entry["rescue_ref"]) == entry["wip_commit"]
    assert receipt["bundle"] is None


def test_branch_checked_out_elsewhere_refuses(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    slot_wt = tmp_path / "slot-a-wt"
    twin_wt = tmp_path / "twin-wt"
    _git(repo, "worktree", "add", "-q", "-b", "slot-a", str(slot_wt))
    _git(repo, "worktree", "add", "-q", "--force", str(twin_wt), "slot-a")
    (slot_wt / "a.txt").write_text("slot a work\n", encoding="utf-8")
    head = _git(slot_wt, "rev-parse", "HEAD")

    with pytest.raises(cli.Refusal, match="also checked out in another worktree"):
        cli._execute_ttl_rescue(
            slot_wt, slot="slot-a", date_str="20261114", remote="origin",
            bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        )

    assert _git(slot_wt, "rev-parse", "HEAD") == head


def test_existing_identical_bundle_is_reused_never_overwritten(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    bundle_path = tmp_path / "bundles" / "slot-a.bundle"
    first = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=bundle_path,
    )
    assert first["bundle"] == str(bundle_path)
    before = bundle_path.read_bytes()

    second = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=bundle_path,
    )

    assert second["bundle"] == str(bundle_path)
    assert bundle_path.read_bytes() == before


def test_different_bundle_takes_a_suffix(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    bundle_path = tmp_path / "bundles" / "slot-a.bundle"
    cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=bundle_path,
    )
    before = bundle_path.read_bytes()
    (repo / "more.txt").write_text("more stranded\n", encoding="utf-8")

    second = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=bundle_path,
    )

    suffixed = tmp_path / "bundles" / "slot-a-2.bundle"
    assert second["bundle"] == str(suffixed)
    assert bundle_path.read_bytes() == before
    listed = subprocess.run(
        ["git", "-C", str(repo), "bundle", "list-heads", str(suffixed)],
        check=True, capture_output=True, text=True,
    ).stdout
    assert _git(repo, "rev-parse", "HEAD") in listed


def test_unverifiable_bundle_is_never_left_at_the_final_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo, _remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    bundle_path = tmp_path / "bundles" / "slot-a.bundle"

    def refuse(_vcs: cli._GitVcs, _path: Path, _bundle: Path) -> None:
        raise cli.Refusal("surviving-stores proof failed (fixture)")

    monkeypatch.setattr(cli, "_assert_bundle_verifies_against_surviving_stores", refuse)
    with pytest.raises(cli.Refusal, match="surviving-stores proof failed"):
        cli._execute_ttl_rescue(
            repo, slot="slot-a", date_str="20261114", remote="missing-remote",
            bundle_path=bundle_path,
        )

    assert not bundle_path.exists()


def test_preexisting_unverifiable_bundle_is_never_reused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo, _remote = _repo(tmp_path)
    _git(repo, "checkout", "-q", "-b", "feat/x")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")
    bundle_path = tmp_path / "bundles" / "slot-a.bundle"
    first = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=bundle_path,
    )
    assert first["bundle"] == str(bundle_path)
    before = bundle_path.read_bytes()
    original = cli._assert_bundle_verifies_against_surviving_stores

    def refuse_existing(vcs: cli._GitVcs, path: Path, bundle: Path) -> None:
        if bundle == bundle_path:
            raise cli.Refusal("existing bundle unverifiable (fixture)")
        return original(vcs, path, bundle)

    monkeypatch.setattr(
        cli, "_assert_bundle_verifies_against_surviving_stores", refuse_existing
    )
    second = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="missing-remote",
        bundle_path=bundle_path,
    )

    suffixed = tmp_path / "bundles" / "slot-a-2.bundle"
    assert second["bundle"] == str(suffixed)
    assert suffixed.is_file()
    assert bundle_path.read_bytes() == before
