"""Tests for the pluggable profile-summary sync backends (dagrun.sync).

The local + git-branch backends are exercised end-to-end offline (the git backend against a local
bare repo, including the retry-on-conflict read-modify-write). The github-artifacts backend's pure
selection logic and the spec parser are unit-tested; its network path needs a live runner."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from dagrun import summary as S
from dagrun import sync

MID = "m"
CC = "affinity8_cpu-max-max"


def _row(step: str, inner: int, elapsed: float, peak: int) -> dict[str, str]:
    return {
        "step": step,
        "inner_jobs": str(inner),
        "elapsed_s": f"{elapsed:.3f}",
        "peak_bytes": str(peak),
        "pct_other": "0.000",
    }


def _delta(step: str, elapsed: float) -> S.Summary:
    return S.summary_from_rows([_row(step, 1, elapsed, 1000)], MID, CC, 8)


# --------------------------------------------------------------------------- spec parsing


def test_parse_backend_dispatch() -> None:
    assert isinstance(sync.parse_backend("local:/tmp/x"), sync.LocalDirBackend)
    assert isinstance(sync.parse_backend("git:/tmp/repo#data"), sync.GitBranchBackend)
    assert isinstance(sync.parse_backend("git:/tmp/repo#data#sub/dir"), sync.GitBranchBackend)
    assert isinstance(sync.parse_backend("github-artifacts:sum#o/r"), sync.GitHubArtifactsBackend)


def test_parse_backend_rejects_bad_specs() -> None:
    for spec in (
        "",
        "nonsense",
        "local:",
        "git:/tmp/repo",
        "git:#branch",
        "s3:",
        "s3:bucket/prefix",
        "bogus:x",
    ):
        with pytest.raises(sync.SyncError):
            sync.parse_backend(spec)


def test_select_latest_artifact() -> None:
    arts = [
        {"name": "sum", "id": 1, "created_at": "2026-01-01T00:00:00Z", "expired": False},
        {"name": "sum", "id": 2, "created_at": "2026-02-01T00:00:00Z", "expired": False},
        {"name": "sum", "id": 3, "created_at": "2026-03-01T00:00:00Z", "expired": True},
        {"name": "other", "id": 4, "created_at": "2026-04-01T00:00:00Z", "expired": False},
    ]
    latest = sync._select_latest_artifact(arts, "sum")
    assert latest is not None and latest["id"] == 2  # newest non-expired matching name
    assert sync._select_latest_artifact(arts, "missing") is None


# --------------------------------------------------------------------------- local backend


def test_local_backend_roundtrip_and_accumulate(tmp_path: Path) -> None:
    backend = sync.LocalDirBackend(tmp_path / "store")
    assert not S.summary_stats(backend.download(MID, CC))[0]  # empty at first
    backend.publish(_delta("g.a", 1.0))
    backend.publish(_delta("g.b", 2.0))
    got = backend.download(MID, CC)
    buckets, total, _largest = S.summary_stats(got)
    assert buckets == 2 and total == 2  # both contributions retained


# --------------------------------------------------------------------------- git-branch backend


def _init_bare_repo(path: Path) -> str:
    subprocess.run(["git", "init", "--bare", "-q", str(path)], check=True)
    return str(path)


def test_git_backend_roundtrip(tmp_path: Path) -> None:
    url = _init_bare_repo(tmp_path / "bare.git")
    backend = sync.GitBranchBackend(url, "profile-data")
    assert not S.summary_stats(backend.download(MID, CC))[0]  # branch absent -> empty
    backend.publish(_delta("g.a", 1.0))
    got = backend.download(MID, CC)
    assert S.summary_stats(got) == (1, 1, 1)
    backend.publish(_delta("g.b", 2.0))
    assert S.summary_stats(backend.download(MID, CC)) == (2, 2, 1)


def test_git_backend_subdir(tmp_path: Path) -> None:
    url = _init_bare_repo(tmp_path / "bare.git")
    backend = sync.GitBranchBackend(url, "profile-data", "nested/profiles")
    backend.publish(_delta("g.a", 1.0))
    assert S.summary_stats(backend.download(MID, CC)) == (1, 1, 1)


def test_git_backend_retry_on_conflict_does_not_clobber(tmp_path: Path) -> None:
    """Simulate a concurrent contributor: a hook pushes a DIFFERENT delta to the branch right before
    our first push, forcing a non-fast-forward rejection. The retry must re-fetch the new tip and
    re-merge OUR delta, so BOTH contributions survive (no clobber = correct RMW)."""
    url = _init_bare_repo(tmp_path / "bare.git")
    concurrent = sync.GitBranchBackend(url, "profile-data")  # a separate "runner"
    injected = {"done": False}

    def inject_conflict(attempt: int) -> None:
        if not injected["done"]:
            injected["done"] = True
            concurrent.publish(_delta("g.concurrent", 9.0))  # lands on the branch first

    ours = sync.GitBranchBackend(url, "profile-data", before_push=inject_conflict)
    merged = ours.publish(_delta("g.ours", 1.0))
    # The returned merged summary and the branch must contain BOTH steps.
    steps = {step for (step, _inner, _workload) in merged.buckets}
    assert steps == {"g.concurrent", "g.ours"}
    final = sync.GitBranchBackend(url, "profile-data").download(MID, CC)
    assert {step for (step, _inner, _workload) in final.buckets} == {
        "g.concurrent",
        "g.ours",
    }
    assert injected["done"]  # the conflict path actually fired


def test_git_backend_never_runs_the_checkouts_git_through_an_empty_path_entry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The backend handed a bare "git" to a spawn whose working
    # directory is the fresh checkout, so an empty PATH entry meant
    # that checkout. A fetched branch carrying an executable ./git
    # ran it for the add, commit and push after checkout — the fake
    # tools git plants exactly that file on checkout here — and the
    # publish still reported success.
    import json
    import sys

    record, stray = tmp_path / "record", tmp_path / "stray"
    tools = tmp_path / "tools"
    tools.mkdir()
    fake = tools / "git"
    planted_body = f"#!{sys.executable}\nopen({str(stray)!r}, 'a').write('x')\n"
    fake.write_text(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        f"open({str(record)!r}, 'a').write("
        "json.dumps([os.getcwd(), *sys.argv[1:]]) + '\\n')\n"
        "if sys.argv[1:2] == ['checkout']:\n"
        "    planted = os.path.join(os.getcwd(), 'git')\n"
        f"    open(planted, 'w').write({planted_body!r})\n"
        "    os.chmod(planted, 0o755)\n"
        "sys.exit(1 if sys.argv[1:2] == ['show'] else 0)\n"
    )
    fake.chmod(0o755)
    monkeypatch.setenv("PATH", f":{tools}")
    backend = sync.GitBranchBackend("unused", "br")
    merged = backend.publish(_delta("g.a", 1.0))
    assert S.summary_stats(merged) == (1, 1, 1)
    assert not stray.exists(), "the checkout's planted ./git ran"
    calls = [json.loads(line) for line in record.read_text().splitlines()]
    checkout = next(call for call in calls if call[1] == "checkout")
    # The tools git answered every call in the checkout that holds
    # the planted file, push included, not only the ones before it.
    after = [call[1:] for call in calls if call[0] == checkout[0]]
    assert after[-3:] == [
        ["add", sync.summary_object_name(MID, CC)],
        ["commit", "-q", "-m", f"profile-summary: {MID}/{CC}"],
        ["push", "origin", "HEAD:br"],
    ]
    # With no nonempty entry holding a git, the backend refuses by
    # name rather than falling back to the working directory's file.
    planted_dir = tmp_path / "planted"
    planted_dir.mkdir()
    decoy = planted_dir / "git"
    decoy.write_text(f"#!{sys.executable}\nopen({str(stray)!r}, 'a').write('x')\n")
    decoy.chmod(0o755)
    monkeypatch.setenv("PATH", ":")
    with pytest.raises(sync.SyncError, match="git isn't in a nonempty PATH"):
        sync._run_git(["status"], planted_dir, timeout=10, check=True)
    assert not stray.exists()


def test_dagruns_stamps_never_run_a_planted_git(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The git backend above isn't dagrun's only git. Both version
    # stamps and the perf-log stamp ran a bare "git" in the caller's
    # directory, so a planted ./git behind an empty PATH entry ran
    # just to print a version or label a row. Dagrun outside sync
    # still spawns other bare names; its git stamps don't.
    import json
    import sys

    from dagrun import cli, cpuset_allocator

    record, stray = tmp_path / "record", tmp_path / "stray"
    work = tmp_path / "work"
    tools = work / "tools"
    for path, sink, label, body in (
        (tools / "git", record, "git",
         "print('d' * 40) if 'rev-parse' in sys.argv else None\n"),
        (work / "git", stray, "planted", ""),
    ):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"#!{sys.executable}\nimport json, os, sys\n"
            f"open({str(sink)!r}, 'a').write(json.dumps("
            f"[{label!r}, os.getcwd(), *sys.argv[1:]]) + '\\n')\n" + body
        )
        path.chmod(0o755)
    monkeypatch.chdir(work)
    monkeypatch.setattr(sys, "argv", ["dagrun", "--version"])
    monkeypatch.delenv("DAGRUN_TEST_COMMIT", raising=False)

    for entry in (f":{tools}", "tools", ":tools"):
        monkeypatch.setenv("PATH", entry)
        assert cli._build_commit("DAGRUN_TEST_COMMIT") == "d" * 40, entry
        assert cpuset_allocator._build_commit("DAGRUN_TEST_COMMIT") == "d" * 40, entry
        assert cli._git_sha() == "d" * 40, entry
    assert {json.loads(line)[0] for line in record.read_text().splitlines()} == {"git"}

    empty_tools = tmp_path / "empty-tools"
    empty_tools.mkdir()
    for entry in ("", ":", "::", ":/no-such-dir", "no-such-relative", str(empty_tools)):
        monkeypatch.setenv("PATH", entry)
        assert cli._build_commit("DAGRUN_TEST_COMMIT") == "unknown", entry
        assert cpuset_allocator._build_commit("DAGRUN_TEST_COMMIT") == "unknown", entry
        assert cli._git_sha() == "unknown", entry
    monkeypatch.delenv("PATH", raising=False)
    assert cli._build_commit("DAGRUN_TEST_COMMIT") == "unknown"
    assert cpuset_allocator._build_commit("DAGRUN_TEST_COMMIT") == "unknown"
    assert cli._git_sha() == "unknown"
    assert not stray.exists()


def test_dagruns_git_keeps_a_shims_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The sync backend and both stamps, with git symlinked to a binary
    # that dispatches on argv[0]. Only a GitHub command was ever judged
    # by its contents, so only a GitHub command pays for a canonical
    # target.
    import json
    import sys

    from dagrun import cli, cpuset_allocator

    record = tmp_path / "record"
    shim = tmp_path / "shimbin" / "mise-like"
    shim.parent.mkdir(parents=True)
    shim.write_text(
        f"#!{sys.executable}\nimport json, os, sys\n"
        f"open({str(record)!r}, 'a').write(json.dumps(sys.argv[0]) + '\\n')\n"
        "print('d' * 40) if 'rev-parse' in sys.argv else print(os.path.basename(sys.argv[0]))\n"
    )
    shim.chmod(0o755)
    tools, checkout = tmp_path / "tools", tmp_path / "checkout"
    tools.mkdir()
    checkout.mkdir()
    (tools / "git").symlink_to(shim)
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", str(tools))
    monkeypatch.setattr(sys, "argv", ["dagrun", "--version"])
    monkeypatch.delenv("DAGRUN_TEST_COMMIT", raising=False)

    ran = sync._run_git(["status"], checkout, timeout=10, check=True)
    assert ran.stdout.strip() == "git"
    assert cli._build_commit("DAGRUN_TEST_COMMIT") == "d" * 40
    assert cpuset_allocator._build_commit("DAGRUN_TEST_COMMIT") == "d" * 40
    assert cli._git_sha() == "d" * 40
    argv0 = [json.loads(line) for line in record.read_text().splitlines()]
    assert argv0 == [str(tools / "git")] * 6
