"""Salvage publishes only to listed, exactly normalized destinations (#2728).

Fixtures only: local repositories and a fake HOME holding the operator
Git configuration, so insteadOf and push URL resolution are exercised
without any network and without touching the real home. Every test in
this file runs with HOME and GIT_CONFIG_GLOBAL pinned to that fake
home: the real global configuration rewrites GitHub URLs and must
never leak into a resolution here.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import subprocess
from pathlib import Path

import pytest

from wrkslots import cli


@pytest.fixture(autouse=True)
def _fake_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    (home / ".gitconfig").write_text("", encoding="utf-8")
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(home / ".gitconfig"))
    monkeypatch.setenv("GIT_CONFIG_SYSTEM", "/dev/null")
    return home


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


def _config(tmp_path: Path, salvage_push_remotes: tuple[str, ...]) -> cli.Config:
    return cli.Config(
        root=tmp_path,
        config_path=tmp_path / ".wrkslots.yml",
        worktrees=tmp_path / "worktrees",
        control=tmp_path / "control",
        machine="testhost",
        default_remote="origin",
        default_landed_ref="refs/heads/main",
        heartbeat_ttl_seconds=3600,
        liveness_command=tmp_path / "liveness",
        salvage_push_remotes=salvage_push_remotes,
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
    "git+ssh://git@github.com/owner/repo",
    "ssh+git://git@github.com/owner/repo",
    "ssh://git@ssh.github.com:443/owner/repo",
    "https://www.github.com/owner/repo",
    "https://a@b@github.com/owner/repo",
    "HTTPS://GitHub.COM/Owner/Repo",
])
def test_public_remote_url_spellings(url: str) -> None:
    assert cli._is_public_remote_url(url)
    # A listing stays loadable; the publish paths decide instead.
    assert cli._validate_salvage_push_remote(url) == url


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


SHARED_SPELLINGS = [
    # (url, normalized, is_public) — one table, mirrored in the Rust tests.
    ("https://github.com/Owner/Repo", "repo://github.com/Owner/Repo", True),
    ("https://github.com/Owner/Repo.git/", "repo://github.com/Owner/Repo", True),
    ("git@github.com:Owner/Repo.git", "repo://github.com/Owner/Repo", True),
    ("ssh://git@ssh.github.com:443/Owner/Repo", "repo://github.com/Owner/Repo", True),
    ("git+ssh://git@github.com/Owner/Repo", "repo://github.com/Owner/Repo", True),
    ("https://a@b@github.com/Owner/Repo", "repo://github.com/Owner/Repo", True),
    ("https://github.com./owner/repo", "repo://github.com/owner/repo", True),
    ("gh:owner/repo", "alias:gh:owner/repo", False),
    ("a@b@github.com:o/r", "repo://github.com/o/r", True),
    ("/private/mirror/repo.git", "local:/private/mirror/repo.git", False),
    ("/path/x://y", "local:/path/x://y", False),
    ("a/b@c:d", "local:a/b@c:d", False),
]


def test_shared_spelling_table() -> None:
    for url, normalized, is_public in SHARED_SPELLINGS:
        assert cli._normalize_repository_url(url) == normalized, url
        assert cli._is_public_remote_url(url) is is_public, url


def test_forge_warning_fires_once_per_process(capsys: pytest.CaptureFixture[str]) -> None:
    cli._WARNED_SALVAGE_LISTINGS.discard("https://gitlab.com/owner/repo")
    cli._warn_salvage_listings(("https://gitlab.com/owner/repo",))
    cli._warn_salvage_listings(("https://gitlab.com/owner/repo",))
    err = capsys.readouterr().err
    assert err.count("make sure this repository is private") == 1
    assert "gitlab.com" in err
    assert cli._public_forge_host("https://ci.codeberg.org/owner/repo") == "ci.codeberg.org"
    assert cli._public_forge_host("https://example.invalid/owner/repo") is None


def test_destination_allowed_only_by_exact_normalized_listing() -> None:
    listed = ["https://github.com/Owner/Repo"]
    # Every transport spelling of the one listed repository is allowed.
    for url in [
        "https://github.com/Owner/Repo.git/",
        "git@github.com:Owner/Repo.git",
        "ssh://git@ssh.github.com:443/Owner/Repo",
        "git+ssh://git@github.com/Owner/Repo",
        "https://a@b@github.com/Owner/Repo",
    ]:
        assert cli._salvage_destination_allowed(url, listed), url
    # A host-wide entry allows nothing else on that host.
    for url in [
        "https://github.com/Owner/Other",
        "https://github.com/Other/Repo",
        "https://example.invalid/Owner/Repo",
    ]:
        assert not cli._salvage_destination_allowed(url, listed), url
    # An SSH-config alias is allowed only when listed literally.
    assert cli._salvage_destination_allowed("gh:owner/repo", ["gh:owner/repo"])
    assert not cli._salvage_destination_allowed("gh:owner/repo", listed)
    assert not cli._salvage_destination_allowed("gh:owner/repo", [])


def test_salvage_push_allowed_uses_the_listing(tmp_path: Path) -> None:
    authority = _authority("git@github.com:Owner/Repo.git")
    assert cli._salvage_push_allowed(
        _config(tmp_path, ("https://github.com/Owner/Repo",)), authority
    )
    assert not cli._salvage_push_allowed(
        _config(tmp_path, ("https://github.com/Owner/Other",)), authority
    )
    assert not cli._salvage_push_allowed(_config(tmp_path, ()), authority)


def test_salvage_push_refuses_an_unresolvable_remote(tmp_path: Path) -> None:
    repo, remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    with pytest.raises(cli.Refusal, match="cannot resolve"):
        cli._GitVcs().push_salvage(
            repo, "missing", head, "refs/salvage/testhost/slot-a/work",
            _authority(str(remote)),
        )


def test_push_salvage_refuses_an_unlisted_alias_url(tmp_path: Path) -> None:
    repo, _remote = _repo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    _git(repo, "remote", "set-url", "origin", "gh:owner/repo")
    with pytest.raises(cli.Refusal, match="not listed"):
        cli._GitVcs().push_salvage(
            repo, "origin", head, "refs/salvage/testhost/slot-a/work",
            _authority("gh:owner/repo"),
        )


def _write_global(text: str) -> None:
    home = Path(os.environ["HOME"])
    (home / ".gitconfig").write_text(text, encoding="utf-8")


def _bare(tmp_path: Path, name: str) -> Path:
    bare = tmp_path / name
    subprocess.run(["git", "init", "-q", "--bare", str(bare)], check=True)
    return bare


def _rescue_refs(bare: Path) -> str:
    return subprocess.run(
        ["git", f"--git-dir={bare}", "for-each-ref", "--format=%(refname)", "refs/rescue"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()


def test_insteadof_destination_is_judged_by_authority_and_listing(
    tmp_path: Path,
) -> None:
    repo, listed = _repo(tmp_path)
    unlisted = _bare(tmp_path, "unlisted.git")
    _git(repo, "config", f"url.{unlisted}.insteadOf", str(listed))
    vcs = cli._GitVcs()
    authority = vcs.remote_authority(repo, "origin")
    # The push's own environment expands the repo-local rewrite.
    assert authority.url == str(unlisted)
    assert not cli._salvage_push_allowed(
        _config(tmp_path, (str(listed),)), authority
    )
    # Positive control: listing the rewritten destination allows it.
    assert cli._salvage_push_allowed(
        _config(tmp_path, (str(unlisted),)), authority
    )


def test_global_only_rewrite_is_judged_as_the_alias(tmp_path: Path) -> None:
    repo, listed = _repo(tmp_path)
    _git(repo, "remote", "set-url", "origin", "mirror:repo")
    _write_global(f'[url "{listed}"]\n\tinsteadOf = mirror:\n')
    vcs = cli._GitVcs()
    authority = vcs.remote_authority(repo, "origin")
    # The push runs scrubbed of the global config, so it would use the
    # alias itself; only a literal listing allows that destination.
    assert authority.url == "mirror:repo"
    assert not cli._salvage_push_allowed(
        _config(tmp_path, (str(listed),)), authority
    )
    assert cli._salvage_push_allowed(
        _config(tmp_path, ("mirror:repo",)), authority
    )


def test_ttl_bundles_when_insteadof_sends_the_push_to_an_unlisted_remote(
    tmp_path: Path,
) -> None:
    repo, listed = _repo(tmp_path)
    unlisted = _bare(tmp_path, "unlisted.git")
    _git(repo, "config", f"url.{unlisted}.insteadOf", str(listed))
    (repo / "work.txt").write_text("stranded\n", encoding="utf-8")

    receipt = cli._execute_ttl_rescue(
        repo, slot="slot-a", date_str="20261114", remote="origin",
        bundle_path=tmp_path / "bundles" / "slot-a.bundle",
        config=_config(tmp_path, (str(listed),)),
    )

    assert receipt["rescued"]
    assert all(entry["pushed"] is False for entry in receipt["rescued"])
    assert receipt["bundle"] is not None
    assert _rescue_refs(listed) == ""
    assert _rescue_refs(unlisted) == ""


def test_ttl_judges_a_linked_worktrees_own_push_url(tmp_path: Path) -> None:
    repo, listed = _repo(tmp_path)
    unlisted = _bare(tmp_path, "unlisted.git")
    _git(repo, "config", "extensions.worktreeConfig", "true")
    linked = tmp_path / "linked"
    _git(repo, "worktree", "add", "-q", "-b", "feat/linked", str(linked))
    _git(linked, "config", "--worktree", "remote.origin.pushurl", str(unlisted))

    with pytest.raises(cli.Refusal, match="push URL"):
        cli._execute_ttl_rescue(
            linked, slot="slot-a", date_str="20261114", remote="origin",
            bundle_path=tmp_path / "bundles" / "slot-a.bundle",
            config=_config(tmp_path, (str(listed),)),
        )
    assert _rescue_refs(listed) == ""
    assert _rescue_refs(unlisted) == ""
