"""remove --remote-proof (#2947 remove-remote-proof).

A caller-supplied remote proof replaces remove's own remote listings
when the removing process has no egress to the remote (the coord7
GitHub-remote case): containment and landed ancestry are proven
against the proof's listed tips with the checkout's own objects, and
no network operation runs. The proof URL is network-shaped but never
resolves; egress is stubbed to raise, so success proves the proof
path carried the removal.
"""

from __future__ import annotations

import hashlib
import json
import os
from dataclasses import replace
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    checkout,
    create,
    finish,
    git,
    make_project,
    mark_owner_dead,
    set_liveness,
)

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2947)"
)

_URL = "https://example.invalid/repo.git"


def _slot_with_network_remote(tmp_path: Path) -> tuple[Path, Path, str]:
    project, repository, _remote = make_project(tmp_path)
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    target = checkout(project)
    head = git(target, "rev-parse", "HEAD").stdout.strip()
    finished = finish(project, "slot01", agent="agent-1")
    assert finished.returncode == 0, finished.stdout + finished.stderr
    # The remote becomes network-shaped after finish recorded its
    # accounting against the local remote; remove must then prove
    # containment from the proof, never the network.
    git(repository, "remote", "set-url", "origin", _URL)
    config = wrkslots._load_config(str(project), "testhost")
    state = wrkslots._load_active(config)
    record = state.slots[0]
    digest = hashlib.sha256(_URL.encode("utf-8")).hexdigest()
    updated = replace(
        record,
        checkouts=tuple(
            replace(item, remote_url_sha256=digest) for item in record.checkouts
        ),
    )
    wrkslots._write_active_state(
        config,
        wrkslots._replace_record(state, updated),
        action="test-remote-url",
        slot=record.slot,
    )
    mark_owner_dead(project)
    set_liveness(project, "dead")
    return project, target, head


def _write_proof(
    path: Path, url: str, refs: dict[str, str], *, captured_at: str | None = None
) -> Path:
    listing = "".join(f"{sha} {ref}\n" for ref, sha in sorted(refs.items()))
    payload = {
        "schema": 2,
        "kind": "wrkslots-remote-proof",
        "captured_by": "wrkslots capture-remote-proof",
        "remote_url": url,
        "captured_at": captured_at or wrkslots._utc_now(),
        "ls_remote": listing,
        "ls_remote_sha256": hashlib.sha256(listing.encode("utf-8")).hexdigest(),
    }
    path.write_text(json.dumps(payload), encoding="utf-8")
    return path


def _no_egress(monkeypatch: pytest.MonkeyPatch) -> None:
    def refuse_egress(*_args: object, **_kwargs: object) -> dict[str, str]:
        raise wrkslots.Refusal("the removal contacted the remote")

    monkeypatch.setattr(wrkslots._GitVcs, "_ls_remote_inventory", refuse_egress)
    monkeypatch.setattr(wrkslots._GitVcs, "_ls_remote_any_refs", refuse_egress)


def _remove(project: Path, *extra: str) -> int:
    return wrkslots.main(
        [
            "--project-root",
            str(project),
            "remove",
            "slot01",
            "--coordinator-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
            *extra,
        ]
    )


def test_remove_with_remote_proof_needs_no_egress(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, target, head = _slot_with_network_remote(tmp_path)
    _no_egress(monkeypatch)
    # Without a proof the removal cannot prove containment.
    assert _remove(project) == 3
    assert target.exists()
    proof = _write_proof(tmp_path / "proof.json", _URL, {"refs/heads/main": head})
    assert _remove(project, "--remote-proof", str(proof)) == 0
    assert not target.exists()


def test_remove_remote_proof_stale_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, target, head = _slot_with_network_remote(tmp_path)
    _no_egress(monkeypatch)
    stale = _write_proof(
        tmp_path / "stale.json",
        _URL,
        {"refs/heads/main": head},
        captured_at="2020-01-01T00:00:00Z",
    )
    assert _remove(project, "--remote-proof", str(stale)) == 3
    assert target.exists()


def test_remove_remote_proof_wrong_url_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, target, head = _slot_with_network_remote(tmp_path)
    _no_egress(monkeypatch)
    wrong = _write_proof(
        tmp_path / "wrong.json",
        "https://example.invalid/other.git",
        {"refs/heads/main": head},
    )
    assert _remove(project, "--remote-proof", str(wrong)) == 3
    assert target.exists()
    # The covering proof beside it carries the removal.
    proof = _write_proof(tmp_path / "proof.json", _URL, {"refs/heads/main": head})
    assert (
        _remove(project, "--remote-proof", str(wrong), "--remote-proof", str(proof))
        == 0
    )
    assert not target.exists()


def test_remove_remote_proof_refuses_validation_removal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, target, head = _slot_with_network_remote(tmp_path)
    _no_egress(monkeypatch)
    proof = _write_proof(tmp_path / "proof.json", _URL, {"refs/heads/main": head})
    assert (
        _remove(project, "--validate-complete", "--remote-proof", str(proof)) == 3
    )
    assert target.exists()


def test_ownerless_salvage_reachable_dirty_refuses_only_under_proof(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """An empty proof scope is no proof: dirty salvage stays reachable.

    The scope holds a tuple of proofs (empty outside a proof apply);
    the dirty-worktree refusal belongs to proof applies only, so an
    ordinary ownerless recovery over a dirty tree must not refuse.
    """

    from types import SimpleNamespace

    facts = SimpleNamespace(
        dirty=True,
        head="a" * 40,
        remote_authority=SimpleNamespace(),
        network_authority=SimpleNamespace(),
    )
    monkeypatch.setattr(
        wrkslots, "_checkout_remote_unchanged", lambda *a, **k: True
    )
    monkeypatch.setattr(
        wrkslots, "_submodule_salvage_checkouts", lambda *a, **k: []
    )
    monkeypatch.setattr(wrkslots, "_salvage_candidate", lambda *a, **k: facts)

    class _Vcs:
        def remote_heads_containing(self, *a: object, **k: object) -> list[str]:
            return ["refs/heads/main"]

        def assert_remote_authority(self, *a: object, **k: object) -> None:
            return None

    authorization = SimpleNamespace(
        path="/project/worktrees/ownerless",
        recorded_at="2026-12-09T00:00:00Z",
        branch="suite/one",
    )
    checkout_stub = SimpleNamespace(name="worktree", remote="origin")
    path = Path("/project/worktrees/ownerless")

    wrkslots._assert_ownerless_salvage_reachable(
        SimpleNamespace(),  # type: ignore[arg-type]
        authorization,  # type: ignore[arg-type]
        checkout_stub,  # type: ignore[arg-type]
        _Vcs(),  # type: ignore[arg-type]
        path,
    )

    proof = wrkslots._RemoteProof(
        url=_URL,
        captured_at=wrkslots._utc_now(),
        refs={"refs/heads/main": "a" * 40},
        sha256="0" * 64,
    )
    with wrkslots._remote_proof_scope((proof,)):
        with pytest.raises(wrkslots.Refusal, match="is dirty"):
            wrkslots._assert_ownerless_salvage_reachable(
                SimpleNamespace(),  # type: ignore[arg-type]
                authorization,  # type: ignore[arg-type]
                checkout_stub,  # type: ignore[arg-type]
                _Vcs(),  # type: ignore[arg-type]
                path,
            )
