"""Public remotes are never salvage destinations (#2728).

Fixtures only: local repositories and a fake HOME holding the operator
Git configuration, so insteadOf and push URL resolution are exercised
without any network and without touching the real home.
"""

from __future__ import annotations

import hashlib
import argparse
import subprocess
from pathlib import Path

import pytest

from wrkslots import cli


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


def _authority(url: str) -> cli._RemoteAuthority:
    return cli._RemoteAuthority(
        url=url, sha256=hashlib.sha256(url.encode("utf-8")).hexdigest()
    )


@pytest.mark.parametrize("url", [
    "https://github.com/owner/repo",
    "https://github.com/owner/repo.git",
    "https://github.com/owner/repo.git/",
    "http://github.com/owner/repo",
    "git@github.com:owner/repo.git",
    "github.com:owner/repo",
    "ssh://git@github.com/owner/repo",
    "ssh://git@github.com:22/owner/repo.git",
    "git://github.com/owner/repo",
    "HTTPS://GitHub.COM/Owner/Repo",
])
def test_public_remote_url_spellings(url: str) -> None:
    assert cli._is_public_remote_url(url)
    # A listing stays loadable; every publish path refuses it instead.
    assert cli._validate_salvage_push_remote(url) == url


def test_init_refuses_a_new_public_listing(tmp_path: Path) -> None:
    args = argparse.Namespace(
        salvage_push_remote=["https://github.com/owner/repo"]
    )
    with pytest.raises(cli.Refusal, match="public remote"):
        cli._init_salvage_push_remotes(args, tmp_path / "missing.yml")


@pytest.mark.parametrize("url", [
    "https://example.invalid/owner/repo",
    "https://github.com.example.invalid/owner/repo",
    "/private/mirror/repo.git",
    "file:///private/mirror/repo.git",
    "git@example.invalid:owner/repo",
    "ssh://git@example.invalid:2222/owner/repo",
])
def test_private_remote_urls_are_not_public(url: str) -> None:
    assert not cli._is_public_remote_url(url)
    assert cli._validate_salvage_push_remote(url) == url


def test_salvage_push_refuses_a_public_authority(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    _git(repo, "remote", "set-url", "origin", "https://github.com/owner/repo")
    with pytest.raises(cli.Refusal, match="public remote"):
        cli._GitVcs().push_salvage(
            repo, "origin", head, "refs/salvage/testhost/slot-a/work",
            _authority("https://github.com/owner/repo"),
        )


def test_salvage_push_refuses_a_public_push_url(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    _git(repo, "config", "remote.origin.pushurl", "https://github.com/owner/repo")
    with pytest.raises(cli.Refusal, match="public remote"):
        cli._GitVcs().push_salvage(
            repo, "origin", head, "refs/salvage/testhost/slot-a/work",
            _authority(str(remote)),
        )


def test_salvage_push_refuses_an_insteadof_rewrite_to_public(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo, _remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    _git(repo, "remote", "set-url", "origin", "mirror:repo")
    fake_home = tmp_path / "home"
    fake_home.mkdir()
    (fake_home / ".gitconfig").write_text(
        '[url "https://github.com/owner/repo"]\n\tinsteadOf = mirror:\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("HOME", str(fake_home))
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(fake_home / ".gitconfig"))
    monkeypatch.setenv("GIT_CONFIG_SYSTEM", "/dev/null")
    with pytest.raises(cli.Refusal, match="public remote"):
        cli._GitVcs().push_salvage(
            repo, "origin", head, "refs/salvage/testhost/slot-a/work",
            _authority("mirror:repo"),
        )


def test_salvage_push_refuses_an_unresolvable_remote(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    with pytest.raises(cli.Refusal, match="cannot resolve"):
        cli._GitVcs().push_salvage(
            repo, "missing", head, "refs/salvage/testhost/slot-a/work",
            _authority(str(remote)),
        )


def test_push_salvage_ref_refuses_a_public_url(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    with pytest.raises(cli.Refusal, match="public remote"):
        cli._GitVcs()._push_salvage_ref(
            repo, {}, "git@github.com:owner/repo", head,
            "refs/salvage/testhost/slot-a/work",
        )


def test_ownerless_clone_push_refuses_a_public_url(tmp_path: Path) -> None:
    stub = cli._CloneRepository(
        key="repo", git_dir=tmp_path, checkouts=(), configured_remotes=(), tips=()
    )
    with pytest.raises(cli.Refusal, match="public remote"):
        cli._ownerless_clone_push(
            cli._GitVcs(), stub, "https://github.com/owner/repo",
            [("a" * 40, "refs/rescue/slot-a-20261114")],
        )


def test_ttl_rescue_bundles_instead_of_pushing_to_a_rewritten_public_remote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo, remote = _repo(tmp_path)
    fake_home = tmp_path / "home"
    fake_home.mkdir()
    (fake_home / ".gitconfig").write_text(
        f'[url "https://github.com/owner/repo"]\n\tinsteadOf = {remote}\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("HOME", str(fake_home))
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(fake_home / ".gitconfig"))
    monkeypatch.setenv("GIT_CONFIG_SYSTEM", "/dev/null")
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
    )

    assert receipt["rescued"]
    assert all(entry["pushed"] is False for entry in receipt["rescued"])
    assert receipt["bundle"] is not None
    listed = subprocess.run(
        ["git", f"--git-dir={remote}", "for-each-ref", "--format=%(refname)", "refs/rescue"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    assert listed == ""
