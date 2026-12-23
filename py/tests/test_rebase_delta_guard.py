"""Brackets for ``scripts/rebase-delta-guard``.

The guard exists because a conflict-free ``git rebase`` can silently rewrite a
file: an untracked ``$GIT_DIR/info/attributes`` binding sends the file through a
re-serializing merge driver, the rebase reports success, ``git status`` stays
clean, and the delta is no longer the one you wrote.

Every case here is **planted**. A check that has only been seen not to misbehave
is not evidence, and a guard that fails on everything looks vigilant while being
worthless -- so the positive cases are asserted just as hard as the negative
ones. Both were live risks: the first bracket run of this guard's predecessor
reported the *positive* case failing, because the test recovered a pre-rebase
SHA by searching the log instead of recording it.

Every SHA below is captured at the moment the commit is created, never
recovered afterwards by searching. That is the habit the tool encodes.
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import signal
import subprocess
import time
from pathlib import Path
from typing import NamedTuple

import pytest

GUARD = Path(__file__).resolve().parents[2] / "scripts" / "rebase-delta-guard"

# A merge driver representative of the class: it performs a real, correct 3-way
# merge and then rewrites the whole file. Faithful to the observed incident,
# where the intended change survived intact and rode along with a whole-file
# re-serialization. Deliberately dependency-free so the bracket cannot be
# skipped by a missing library.
RESERIALIZING_DRIVER = '''\
import json, subprocess, sys
base, ours, theirs = sys.argv[1], sys.argv[2], sys.argv[3]
rc = subprocess.call(["git", "merge-file", ours, base, theirs])
text = open(ours).read()
try:
    obj = json.loads(text)
except Exception:
    # Not JSON: double every line's leading indentation. Semantically inert for
    # the test's purposes, and it rewrites nearly every line.
    out = []
    for line in text.splitlines(True):
        stripped = line.lstrip(" ")
        out.append(" " * (2 * (len(line) - len(stripped))) + stripped)
    text = "".join(out)
else:
    text = json.dumps(obj, indent=4, sort_keys=True) + "\\n"
open(ours, "w").write(text)
sys.exit(rc)
'''


def git(repo: Path, *args: str, check: bool = True) -> str:
    result = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if check and result.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed: {result.stderr}")
    return result.stdout.strip()


def guard(
    repo: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    # Captured rather than piped. Piping this into `head` under `pipefail`
    # yields rc=141 from SIGPIPE, which reads as a crash in the tool.
    run_env = dict(os.environ)
    if env is not None:
        run_env.update(env)
    return subprocess.run(
        [str(GUARD), "--repo", str(repo), *args],
        capture_output=True,
        text=True,
        check=False,
        env=run_env,
    )


def state_files(repo: Path) -> tuple[Path, Path]:
    state = Path(git(repo, "rev-parse", "--absolute-git-dir")) / "rebase-delta-guard.state"
    return state, Path(f"{state}.subjects")


def tool_path(tmp_path: Path, name: str, body: str) -> tuple[Path, dict[str, str]]:
    """Plant one PATH-preferred executable and return its environment."""
    bin_dir = tmp_path / f"fake-{name}-bin"
    bin_dir.mkdir()
    executable = bin_dir / name
    executable.write_text("#!/usr/bin/env bash\nset -eu\n" + body)
    executable.chmod(0o755)
    return executable, {"PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}"}


class Fixture(NamedTuple):
    """The three commits a rebase bracket needs, captured when each is created.

    Typed rather than a dict so a caller cannot quietly pass the wrong field, and
    so the SHAs travel as the strings they are.
    """

    repo: Path
    old_base: str
    old_head: str
    new_base: str


@pytest.fixture()
def fixture_repo(tmp_path: Path) -> Fixture:
    """A repository whose feature branch and main both touch one JSON file.

    Both sides touching the same file is what forces git to run a per-file
    3-way merge during the rebase, which is what gives a merge driver its
    opening. Without that, the driver never fires and the bracket would be
    inert.
    """
    repo = tmp_path / "repo"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.email", "guard@test")
    git(repo, "config", "user.name", "guard test")

    payload = {f"key_{i:03d}": {"nested": [i, i * 2], "name": f"item {i}"} for i in range(60)}
    target = repo / "registry.json"
    target.write_text(json.dumps(payload, indent=2) + "\n")
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", "base")
    old_base = git(repo, "rev-parse", "HEAD")  # recorded, not searched

    git(repo, "checkout", "-q", "-b", "feature")
    text = target.read_text().replace('"name": "item 7"', '"name": "item 7 PLANTED"', 1)
    target.write_text(text)
    git(repo, "commit", "-q", "-am", "feature: one field")
    old_head = git(repo, "rev-parse", "HEAD")  # recorded, not searched

    git(repo, "checkout", "-q", "main")
    text = target.read_text().replace('"name": "item 41"', '"name": "item 41 UNRELATED"', 1)
    target.write_text(text)
    git(repo, "commit", "-q", "-am", "main: an unrelated field")
    new_base = git(repo, "rev-parse", "HEAD")  # recorded, not searched
    git(repo, "branch", "--set-upstream-to=main", "feature")

    return Fixture(repo=repo, old_base=old_base, old_head=old_head, new_base=new_base)


def install_driver(repo: Path, tmp_path: Path, pattern: str = "registry.json") -> None:
    driver = tmp_path / "reserialize.py"
    driver.write_text(RESERIALIZING_DRIVER)
    git_dir = Path(git(repo, "rev-parse", "--absolute-git-dir"))
    (git_dir / "info").mkdir(exist_ok=True)
    (git_dir / "info" / "attributes").write_text(f"{pattern} merge=reserialize\n")
    git(repo, "config", "merge.reserialize.driver", f"python3 {driver} %O %A %B")


def rebase(repo: Path, onto: str, *flags: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(repo), "rebase", *flags, onto],
        capture_output=True,
        text=True,
        check=False,
    )


def init_repo(repo: Path) -> None:
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.email", "guard@test")
    git(repo, "config", "user.name", "guard test")


def set_gitlink(repo: Path, path: str, commit: str) -> None:
    git(repo, "update-index", "--add", "--cacheinfo", f"160000,{commit},{path}")


def stopped_rebase_with_file_conflict(tmp_path: Path) -> Path:
    repo = tmp_path / "ordinary-conflict"
    init_repo(repo)
    target = repo / "shared.txt"
    target.write_text("base\n")
    git(repo, "add", "shared.txt")
    git(repo, "commit", "-q", "-m", "base")

    git(repo, "checkout", "-q", "-b", "feature")
    target.write_text("feature\n")
    git(repo, "commit", "-q", "-am", "feature")
    git(repo, "checkout", "-q", "main")
    target.write_text("main\n")
    git(repo, "commit", "-q", "-am", "main")
    git(repo, "checkout", "-q", "feature")
    assert rebase(repo, "main").returncode != 0
    return repo


def stopped_rebase_with_file_and_gitlink_conflicts(tmp_path: Path) -> Path:
    child = tmp_path / "gitlink-source"
    init_repo(child)
    payload = child / "payload"
    payload.write_text("base\n")
    git(child, "add", "payload")
    git(child, "commit", "-q", "-m", "child base")
    child_base = git(child, "rev-parse", "HEAD")
    git(child, "checkout", "-q", "-b", "child-feature")
    payload.write_text("feature\n")
    git(child, "commit", "-q", "-am", "child feature")
    child_feature = git(child, "rev-parse", "HEAD")
    git(child, "checkout", "-q", "main")
    payload.write_text("main\n")
    git(child, "commit", "-q", "-am", "child main")
    child_main = git(child, "rev-parse", "HEAD")

    repo = tmp_path / "mixed-conflict"
    init_repo(repo)
    target = repo / "shared.txt"
    target.write_text("base\n")
    git(repo, "add", "shared.txt")
    set_gitlink(repo, "agent-utils", child_base)
    git(repo, "commit", "-q", "-m", "base")

    git(repo, "checkout", "-q", "-b", "feature")
    target.write_text("feature\n")
    git(repo, "add", "shared.txt")
    set_gitlink(repo, "agent-utils", child_feature)
    git(repo, "commit", "-q", "-m", "feature")
    git(repo, "checkout", "-q", "main")
    target.write_text("main\n")
    git(repo, "add", "shared.txt")
    set_gitlink(repo, "agent-utils", child_main)
    git(repo, "commit", "-q", "-m", "main")

    git(repo, "checkout", "-q", "feature")
    assert rebase(repo, "main").returncode != 0
    # Reproduce the dangerous shape: a gitlink is a directory on disk, so a
    # file-oriented tool handed this path may recurse into unrelated contents.
    (repo / "agent-utils").mkdir(exist_ok=True)
    (repo / "agent-utils" / "nested.txt").write_text("must not be inspected\n")
    return repo


def test_conflict_files_emits_an_ordinary_conflict(tmp_path: Path) -> None:
    repo = stopped_rebase_with_file_conflict(tmp_path)

    result = guard(repo, "conflict-files")

    assert result.returncode == 0, result.stderr
    assert result.stdout == "shared.txt\n"
    assert result.stderr == ""


def test_help_surfaces_safe_conflict_iteration(tmp_path: Path) -> None:
    repo = stopped_rebase_with_file_conflict(tmp_path)

    result = guard(repo, "--help")

    assert result.returncode == 0, result.stderr
    assert "rebase-delta-guard conflict-files [-z|--null]" in result.stdout
    assert "unsafe input to grep, sed" in result.stdout


def test_conflict_files_skips_gitlink_without_mutating_stopped_rebase(
    tmp_path: Path,
) -> None:
    repo = stopped_rebase_with_file_and_gitlink_conflicts(tmp_path)
    assert set(git(repo, "diff", "--name-only", "--diff-filter=U").splitlines()) == {
        "agent-utils",
        "shared.txt",
    }
    assert (repo / "agent-utils").is_dir()
    before_status = git(repo, "status", "--porcelain=v2")
    before_head = git(repo, "rev-parse", "HEAD")

    result = guard(repo, "conflict-files")

    assert result.returncode == 0, result.stderr
    assert result.stdout == "shared.txt\n"
    assert "skipped conflicted gitlink agent-utils" in result.stderr
    assert "mode 160000" in result.stderr
    assert all(not (repo / path).is_dir() for path in result.stdout.splitlines())
    assert git(repo, "status", "--porcelain=v2") == before_status
    assert git(repo, "rev-parse", "HEAD") == before_head

    nul = guard(repo, "conflict-files", "--null")
    assert nul.returncode == 0, nul.stderr
    assert nul.stdout == "shared.txt\0"


def test_positive_clean_rebase_passes(fixture_repo: Fixture, tmp_path: Path) -> None:
    """The guard must PASS an honest rebase. A guard that never passes is worthless."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")

    recorded = guard(repo, "record", "--base", fixture_repo.old_base)
    assert recorded.returncode == 0, recorded.stderr

    assert rebase(repo, fixture_repo.new_base).returncode == 0

    verified = guard(repo, "verify")
    assert verified.returncode == 0, f"{verified.stdout}\n{verified.stderr}"
    assert "OK" in verified.stdout


def test_negative_reserializing_driver_is_caught(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    """The planted driver rewrites the file; the guard must refuse, loudly."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    install_driver(repo, tmp_path)

    recorded = guard(repo, "record", "--base", fixture_repo.old_base)
    assert recorded.returncode == 0, recorded.stderr

    result = rebase(repo, fixture_repo.new_base)
    # The whole point: the rebase itself reports success and leaves a clean tree.
    assert result.returncode == 0, result.stderr
    assert git(repo, "status", "--porcelain") == ""

    verified = guard(repo, "verify")
    assert verified.returncode == 1, f"guard did not catch the rewrite: {verified.stdout}"
    assert "FAIL" in verified.stdout


def test_remedy_apply_backend_preserves_bytes(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    """With the driver STILL bound, ``rebase --apply`` must preserve the delta.

    This is the documented workaround, so it is bracketed rather than asserted
    in prose.
    """
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    install_driver(repo, tmp_path)

    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    assert rebase(repo, fixture_repo.new_base, "--apply").returncode == 0
    assert git(repo, "check-attr", "merge", "--", "registry.json").endswith("reserialize")

    verified = guard(repo, "verify")
    assert verified.returncode == 0, f"{verified.stdout}\n{verified.stderr}"


def test_missing_recording_is_indeterminate_not_pass(fixture_repo: Fixture) -> None:
    """No recording must not read as success. Fail-closed on absence of evidence."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    verified = guard(repo, "verify")
    assert verified.returncode == 3
    assert "INDETERMINATE" in verified.stderr


def test_record_without_upstream_requires_an_explicit_onto(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    git(repo, "branch", "--unset-upstream")

    recorded = guard(repo, "record", "--base", fixture_repo.old_base)

    assert recorded.returncode == 2
    assert "--onto" in recorded.stderr


def test_missing_subject_identity_is_indeterminate(fixture_repo: Fixture) -> None:
    """The integrity sidecar is part of the record, never an optional enhancement."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, subjects = state_files(repo)
    subjects.unlink()

    verified = guard(repo, "verify")

    assert verified.returncode == 3
    assert "subjects are missing" in verified.stderr
    assert state.exists(), "an indeterminate verification must retain its record for retry"


def test_malformed_state_is_indeterminate(fixture_repo: Fixture) -> None:
    """Extra, duplicate, reordered, or malformed fields cannot be silently accepted."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, _subjects = state_files(repo)
    state.write_text(
        f"old_base={fixture_repo.old_base}\n"
        f"old_head={fixture_repo.old_head}\n"
        "series=1\n"
        f"onto={fixture_repo.new_base}\n"
        "unexpected=accepted-by-source\n"
    )

    verified = guard(repo, "verify")

    assert verified.returncode == 3
    assert "exactly old_base, old_head, series, and onto" in verified.stderr


def test_state_command_injection_is_data_not_code(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    """A planted command in an otherwise valid record must never execute."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, _subjects = state_files(repo)
    marker = tmp_path / "STATE-WAS-EXECUTED"
    state.write_text(
        f"old_base={fixture_repo.old_base}\n"
        f"old_head={fixture_repo.old_head}\n"
        "series=1\n"
        f"touch {marker}\n"
    )

    verified = guard(repo, "verify")

    assert verified.returncode == 3
    assert not marker.exists(), "verify sourced and executed attacker-controlled state"


def test_state_and_subjects_must_be_real_regular_files(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, subjects = state_files(repo)
    saved_state = tmp_path / "saved-state"
    state.replace(saved_state)
    state.symlink_to(saved_state)

    verified = guard(repo, "verify")
    assert verified.returncode == 3
    assert "not a regular file" in verified.stderr

    state.unlink()
    saved_state.replace(state)
    saved_subjects = tmp_path / "saved-subjects"
    subjects.replace(saved_subjects)
    subjects.symlink_to(saved_subjects)
    verified = guard(repo, "verify")
    assert verified.returncode == 3
    assert "not a regular file" in verified.stderr


def test_malformed_subject_record_is_indeterminate(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    _state, subjects = state_files(repo)
    # Preserve the expected line count: strictness covers the record/sidecar pairing, not shape.
    subjects.write_text("forged but correctly counted subject\n")

    verified = guard(repo, "verify", "--new-base", fixture_repo.old_base)

    assert verified.returncode == 3
    assert "subjects sidecar does not match" in verified.stderr


def test_explicit_new_base_cannot_override_the_recorded_onto(
    fixture_repo: Fixture,
) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0

    verified = guard(repo, "verify", "--new-base", fixture_repo.old_base)

    assert verified.returncode == 3
    assert "contradicts recorded onto" in verified.stderr


def test_dropped_commit_is_compared_against_the_exact_recorded_onto(
    fixture_repo: Fixture,
) -> None:
    """A count is not an identity; the exact recorded onto commit is.

    Record a two-commit series, drop one, then rebase onto a base that is itself
    one commit further along. Count/subject derivation can name the wrong base;
    using the recorded onto SHA compares the real post-rebase delta and reports
    that one feature commit was dropped.
    """
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    (repo / "extra.txt").write_text("extra\n")
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", "feature: second commit")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0

    git(repo, "reset", "-q", "--hard", "HEAD~1")
    assert rebase(repo, fixture_repo.new_base).returncode == 0

    verified = guard(repo, "verify")
    assert verified.returncode == 1
    assert "FAIL" in verified.stdout


def test_cherry_picked_upstream_subject_cannot_manufacture_a_false_pass(
    tmp_path: Path,
) -> None:
    """An upstream cherry-pick can preserve both patch and subject but not identity."""
    repo = tmp_path / "cherry-pick-repo"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.email", "guard@test")
    git(repo, "config", "user.name", "guard test")
    (repo / "base.txt").write_text("base\n")
    git(repo, "add", "--", "base.txt")
    git(repo, "commit", "-q", "-m", "base")
    old_base = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "-b", "feature")
    (repo / "feature.txt").write_text("feature payload\n")
    git(repo, "add", "--", "feature.txt")
    git(repo, "commit", "-q", "-m", "same subject")
    old_head = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "main")
    (repo / "upstream.txt").write_text("unrelated upstream\n")
    git(repo, "add", "--", "upstream.txt")
    git(repo, "commit", "-q", "-m", "upstream change")
    git(repo, "cherry-pick", old_head)
    onto = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "feature")
    recorded = guard(
        repo, "record", "--base", old_base, "--onto", onto
    )
    assert recorded.returncode == 0, recorded.stderr
    rebased = rebase(repo, onto)
    assert rebased.returncode == 0, rebased.stderr
    assert git(repo, "rev-parse", "HEAD") == onto, "Git should skip the already-upstream patch"

    verified = guard(repo, "verify")

    assert verified.returncode == 1, verified.stdout + verified.stderr
    assert "FAIL" in verified.stdout


def test_shortened_history_is_indeterminate(fixture_repo: Fixture) -> None:
    """The plainer case: HEAD has fewer ancestors than the recorded series."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    git(repo, "checkout", "-q", "--detach", fixture_repo.old_base)

    verified = guard(repo, "verify")
    assert verified.returncode == 3
    assert "INDETERMINATE" in verified.stderr


def test_record_rejects_a_base_that_is_not_an_ancestor(
    fixture_repo: Fixture,
) -> None:
    """A nonempty ``BASE..HEAD`` is not evidence that BASE underlies HEAD."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")

    recorded = guard(repo, "record", "--base", fixture_repo.new_base)

    assert recorded.returncode == 2
    assert "is not an ancestor" in recorded.stderr
    explicit = guard(
        repo,
        "check",
        fixture_repo.new_base,
        fixture_repo.old_head,
        fixture_repo.old_base,
        fixture_repo.old_head,
    )
    assert explicit.returncode == 2
    assert "old base" in explicit.stderr


def test_record_rejects_a_merge_containing_series(
    fixture_repo: Fixture,
) -> None:
    """The stateful workflow deliberately accepts only a linear recorded series."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    git(repo, "checkout", "-q", "-b", "side")
    (repo / "side.txt").write_text("side\n")
    git(repo, "add", "--", "side.txt")
    git(repo, "commit", "-q", "-m", "feature: side")
    git(repo, "checkout", "-q", "feature")
    (repo / "mainline.txt").write_text("mainline\n")
    git(repo, "add", "--", "mainline.txt")
    git(repo, "commit", "-q", "-m", "feature: mainline")
    git(repo, "merge", "-q", "--no-ff", "side", "-m", "feature: merge side")

    recorded = guard(repo, "record", "--base", fixture_repo.old_base)

    assert recorded.returncode == 2
    assert "contains merge commits" in recorded.stderr
    merge_head = git(repo, "rev-parse", "HEAD")
    explicit = guard(
        repo,
        "check",
        fixture_repo.old_base,
        merge_head,
        fixture_repo.old_base,
        merge_head,
    )
    assert explicit.returncode == 0, explicit.stdout + explicit.stderr


def test_verify_rejects_a_merge_containing_current_series(
    fixture_repo: Fixture,
) -> None:
    """A merge introduced after recording is outside the stateful workflow's scope."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0

    git(repo, "checkout", "-q", "-b", "rebased", fixture_repo.new_base)
    git(repo, "cherry-pick", fixture_repo.old_head)
    git(repo, "checkout", "-q", "-b", "rebased-side")
    (repo / "side.txt").write_text("side\n")
    git(repo, "add", "--", "side.txt")
    git(repo, "commit", "-q", "-m", "feature: merge-side payload")
    git(repo, "checkout", "-q", "rebased")
    git(
        repo,
        "merge",
        "-q",
        "--no-ff",
        "rebased-side",
        "-m",
        "feature: merge current series",
    )

    verified = guard(repo, "verify")

    assert verified.returncode == 2
    assert "current series contains merge commits" in verified.stderr


def test_state_is_per_worktree_not_shared(fixture_repo: Fixture, tmp_path: Path) -> None:
    """Two worktrees of one repository must not overwrite each other's recording.

    Linked worktrees share ``$GIT_COMMON_DIR``; putting the state there would
    reintroduce the shared-mutable-state class this tool responds to.
    """
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    linked = tmp_path / "linked"
    git(repo, "worktree", "add", "-q", "-b", "other", str(linked), fixture_repo.new_base)

    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    # The linked worktree has its own state, so it sees no recording at all.
    assert guard(linked, "status").returncode == 3
    # ... and the original recording is untouched.
    assert guard(repo, "status").returncode == 0


def test_check_subcommand_is_usable_without_recording(fixture_repo: Fixture) -> None:
    """The stateless form still works, for a rebase somebody else already did."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert rebase(repo, fixture_repo.new_base).returncode == 0
    new_head = git(repo, "rev-parse", "HEAD")

    result = guard(
        repo,
        "check",
        fixture_repo.old_base,
        fixture_repo.old_head,
        fixture_repo.new_base,
        new_head,
    )
    assert result.returncode == 0, f"{result.stdout}\n{result.stderr}"


def test_failed_git_diff_is_indeterminate_and_retains_record(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    """Two empty files produced by two failed diffs must never compare as OK."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    assert rebase(repo, fixture_repo.new_base).returncode == 0
    state, subjects = state_files(repo)

    real_git = shutil.which("git")
    assert real_git is not None
    _fake, env = tool_path(
        tmp_path,
        "git",
        """\
for argument in "$@"; do
    if [[ $argument == diff ]]; then
        exit 86
    fi
done
exec %s "$@"
"""
        % shlex.quote(real_git),
    )
    verified = guard(repo, "verify", env=env)

    assert verified.returncode == 3
    assert "could not generate" in verified.stderr
    assert "OK" not in verified.stdout
    assert state.exists() and subjects.exists()
    retry = guard(repo, "verify")
    assert retry.returncode == 0, retry.stdout + retry.stderr


def test_failed_diff_measurement_command_is_indeterminate(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    """A failed command later in a pipe is visible through pipefail and cannot pass."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert rebase(repo, fixture_repo.new_base).returncode == 0
    new_head = git(repo, "rev-parse", "HEAD")
    _fake, env = tool_path(tmp_path, "wc", "exit 87\n")

    checked = guard(
        repo,
        "check",
        fixture_repo.old_base,
        fixture_repo.old_head,
        fixture_repo.new_base,
        new_head,
        env=env,
    )

    assert checked.returncode == 3
    assert "could not measure" in checked.stderr
    assert "OK" not in checked.stdout


def test_failed_subject_generation_leaves_no_partial_record(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    real_git = shutil.which("git")
    assert real_git is not None
    _fake, env = tool_path(
        tmp_path,
        "git",
        """\
for argument in "$@"; do
    if [[ $argument == log ]]; then
        exit 88
    fi
done
exec %s "$@"
"""
        % shlex.quote(real_git),
    )

    recorded = guard(repo, "record", "--base", fixture_repo.old_base, env=env)
    state, subjects = state_files(repo)

    assert recorded.returncode == 2
    assert "cannot record the commit subjects" in recorded.stderr
    assert not state.exists() and not subjects.exists()


def test_binary_rewrite_cannot_hide_behind_the_generic_diff_marker(
    tmp_path: Path,
) -> None:
    """Two binary rewrites collide without ``git diff --binary``; reject them."""
    repo = tmp_path / "binary-repo"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.email", "guard@test")
    git(repo, "config", "user.name", "guard test")
    target = repo / "payload.bin"
    target.write_bytes(b"\x00base payload\xff" * 32)
    git(repo, "add", "--", "payload.bin")
    git(repo, "commit", "-q", "-m", "binary base")
    base = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "-b", "expected")
    target.write_bytes(b"\x00expected delta\xfe" * 32)
    git(repo, "commit", "-q", "-am", "expected binary delta")
    expected = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "-b", "rewritten", base)
    target.write_bytes(b"\x00adversarial rewrite\xfd" * 32)
    git(repo, "commit", "-q", "-am", "rewritten binary delta")
    rewritten = git(repo, "rev-parse", "HEAD")

    # Plant the exact historical hole: absent --binary, removing blob hashes
    # leaves identical text for two different binary deltas.
    def normalized_marker(head: str) -> list[str]:
        plain = git(
            repo,
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            base,
            head,
        )
        return [line for line in plain.splitlines() if not line.startswith("index ")]

    assert normalized_marker(expected) == normalized_marker(rewritten)

    unchanged = guard(repo, "check", base, expected, base, expected)
    assert unchanged.returncode == 0, unchanged.stdout + unchanged.stderr

    checked = guard(repo, "check", base, expected, base, rewritten)
    assert checked.returncode == 1, checked.stdout + checked.stderr
    assert "FAIL" in checked.stdout


def test_local_textconv_cannot_collapse_distinct_deltas(tmp_path: Path) -> None:
    """A local textconv that renders every blob identically must not influence proof."""
    repo = tmp_path / "textconv-repo"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "main")
    git(repo, "config", "user.email", "guard@test")
    git(repo, "config", "user.name", "guard test")
    target = repo / "payload.txt"
    target.write_text("base payload\n")
    git(repo, "add", "--", "payload.txt")
    git(repo, "commit", "-q", "-m", "textconv base")
    base = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "-b", "expected")
    target.write_text("expected delta\n")
    git(repo, "commit", "-q", "-am", "expected text delta")
    expected = git(repo, "rev-parse", "HEAD")

    git(repo, "checkout", "-q", "-b", "rewritten", base)
    target.write_text("adversarial rewrite\n")
    git(repo, "commit", "-q", "-am", "rewritten text delta")
    rewritten = git(repo, "rev-parse", "HEAD")

    converter = tmp_path / "collapse-textconv"
    converter.write_text("#!/usr/bin/env bash\nprintf 'COLLAPSED\\n'\n")
    converter.chmod(0o755)
    git_dir = Path(git(repo, "rev-parse", "--absolute-git-dir"))
    (git_dir / "info" / "attributes").write_text("payload.txt diff=collapse\n")
    git(repo, "config", "diff.collapse.textconv", str(converter))

    # Demonstrate the exact historical hole: the old diff flags implicitly enable textconv for
    # this porcelain command, erasing both real deltas before normalization even begins.
    old_flags = ("--binary", "--no-color", "--no-ext-diff", "--no-renames")
    assert git(repo, "diff", *old_flags, base, expected) == ""
    assert git(repo, "diff", *old_flags, base, rewritten) == ""

    checked = guard(repo, "check", base, expected, base, rewritten)

    assert checked.returncode == 1, checked.stdout + checked.stderr
    assert "FAIL" in checked.stdout


def test_temporary_directory_name_is_never_compiled_as_trap_code(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    hostile_tmp = tmp_path / "bad'; touch \"$DELTA_GUARD_MARKER\"; #'"
    hostile_tmp.mkdir()
    marker = tmp_path / "trap-executed"

    checked = guard(
        repo,
        "check",
        fixture_repo.old_base,
        fixture_repo.old_head,
        fixture_repo.old_base,
        fixture_repo.old_head,
        env={"TMPDIR": str(hostile_tmp), "DELTA_GUARD_MARKER": str(marker)},
    )

    assert checked.returncode == 0, checked.stdout + checked.stderr
    assert not marker.exists()


def test_guard_is_executable_and_reports_usage() -> None:
    assert os.access(GUARD, os.X_OK), "the tool must be committed executable"
    result = subprocess.run([str(GUARD)], capture_output=True, text=True, check=False)
    assert result.returncode == 2


# ------------------------------------------------------------------- --json ---
#
# The shared CLI contract: --json makes stdout one versioned document and
# nothing else, refusals included, while the same words still go to stderr
# and every exit code keeps its meaning. Parsing tightened beside it, because
# probing showed `clear bogus` deleting a record and `--base --help` printing
# help at exit 0.


def guard_bytes(
    repo: Path | None, *args: bytes, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[bytes]:
    run_env = dict(os.environ)
    if env is not None:
        run_env.update(env)
    argv = [os.fsencode(GUARD)]
    if repo is not None:
        argv += [b"--repo", os.fsencode(repo)]
    return subprocess.run(
        [*argv, *args], capture_output=True, check=False, env=run_env
    )


def document(
    result: subprocess.CompletedProcess[str] | subprocess.CompletedProcess[bytes],
) -> dict[str, object]:
    """Read stdout the way a strict caller would: one document, valid UTF-8."""
    raw = result.stdout
    if isinstance(raw, bytes):
        raw = raw.decode("utf-8")  # a strict caller refuses anything else
    assert raw.endswith("\n") and raw.count("\n") == 1, repr(raw)
    parsed = json.loads(raw)
    assert isinstance(parsed, dict)
    # json.loads accepts a lone surrogate escape; a strict caller doesn't.
    def strings(value: object) -> list[str]:
        if isinstance(value, str):
            return [value]
        if isinstance(value, dict):
            return [s for v in value.values() for s in strings(v)]
        if isinstance(value, list):
            return [s for v in value for s in strings(v)]
        return []

    assert not any(
        0xD800 <= ord(c) <= 0xDFFF for s in strings(parsed) for c in s
    ), repr(raw)
    return parsed


def plant_unmerged(repo: Path, entries: list[tuple[bytes, bytes]]) -> None:
    """Plant unmerged index stages directly, so hostile path bytes are real."""
    blob = subprocess.run(
        ["git", "-C", str(repo), "hash-object", "-w", "--stdin"],
        input=b"planted\n",
        capture_output=True,
        check=True,
    ).stdout.strip()
    info = b"".join(
        b"%s %s %d\t%s\0" % (mode, blob, stage, path)
        for mode, path in entries
        for stage in (1, 2)
    )
    subprocess.run(
        ["git", "-C", str(repo), "update-index", "-z", "--index-info"],
        input=info,
        capture_output=True,
        check=True,
    )


def test_json_check_unchanged_is_one_document(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert rebase(repo, fixture_repo.new_base).returncode == 0
    new_head = git(repo, "rev-parse", "HEAD")

    result = guard(
        repo, "check", fixture_repo.old_base, fixture_repo.old_head,
        fixture_repo.new_base, new_head, "--json",
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stderr == ""
    doc = document(result)
    assert doc.keys() == {
        "schema", "command", "outcome", "old_base", "old_head", "new_base",
        "new_head", "before", "after", "lines_only_in_new", "lines_only_in_old",
    }
    assert doc["schema"] == "rebase-delta-guard-comparison/v1"
    assert doc["command"] == "check"
    assert doc["outcome"] == "unchanged"
    assert doc["old_base"] == fixture_repo.old_base
    assert doc["new_head"] == new_head
    assert doc["lines_only_in_new"] == 0 and doc["lines_only_in_old"] == 0
    before, after = doc["before"], doc["after"]
    assert isinstance(before, dict) and isinstance(after, dict)
    assert before.keys() == after.keys() == {"bytes", "files"}
    assert before["files"] == after["files"] == 1
    assert isinstance(before["bytes"], int) and before["bytes"] > 0


def test_json_check_changed_carries_counts_not_delta_lines(
    fixture_repo: Fixture,
) -> None:
    repo = fixture_repo.repo
    result = guard(
        repo, "--json", "check", fixture_repo.old_base, fixture_repo.old_head,
        fixture_repo.old_base, fixture_repo.old_base,
    )

    assert result.returncode == 1, result.stdout + result.stderr
    doc = document(result)
    assert doc["outcome"] == "changed"
    assert doc["lines_only_in_new"] == 0
    lines_old = doc["lines_only_in_old"]
    assert isinstance(lines_old, int) and lines_old > 0
    # The delta itself is hostile, unbounded text; the record names the
    # commits and the counts, and text mode keeps the sample.
    assert "PLANTED" not in result.stdout
    text = guard(
        repo, "check", fixture_repo.old_base, fixture_repo.old_head,
        fixture_repo.old_base, fixture_repo.old_base,
    )
    assert text.returncode == 1 and "FAIL" in text.stdout
    assert f"lines only in the old delta: {lines_old}" in text.stdout
    assert "lines only in the new delta: 0" in text.stdout


def test_json_record_status_verify_and_clear(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")

    missing = guard(repo, "status", "--json")
    assert missing.returncode == 3
    doc = document(missing)
    assert doc.keys() == {"schema", "recorded", "state"}
    assert doc["schema"] == "rebase-delta-guard-status/v1"
    assert doc["recorded"] is False

    recorded = guard(repo, "record", f"--base={fixture_repo.old_base}", "--json")
    assert recorded.returncode == 0, recorded.stdout + recorded.stderr
    doc = document(recorded)
    assert doc.keys() == {"schema", "old_base", "old_head", "series", "onto", "state"}
    assert doc["schema"] == "rebase-delta-guard-record/v1"
    assert doc["old_base"] == fixture_repo.old_base
    assert doc["old_head"] == fixture_repo.old_head
    assert doc["series"] == 1
    assert doc["onto"] == fixture_repo.new_base

    status = guard(repo, "status", "--json")
    assert status.returncode == 0
    doc = document(status)
    assert doc["schema"] == "rebase-delta-guard-status/v1"
    assert doc["recorded"] is True and doc["series"] == 1

    assert rebase(repo, fixture_repo.new_base).returncode == 0
    kept = guard(repo, "verify", "--keep", "--json")
    assert kept.returncode == 0, kept.stdout + kept.stderr
    doc = document(kept)
    assert doc["command"] == "verify" and doc["record_kept"] is True
    state, subjects = state_files(repo)
    assert state.exists() and subjects.exists()

    verified = guard(repo, "verify", "--json")
    assert verified.returncode == 0
    assert document(verified)["record_kept"] is False
    assert not state.exists() and not subjects.exists()

    cleared = guard(repo, "clear", "--json")
    assert cleared.returncode == 0
    doc = document(cleared)
    assert doc.keys() == {"schema", "state", "existed"}
    assert doc["schema"] == "rebase-delta-guard-clear/v1"
    assert doc["existed"] is False


def test_json_refusals_keep_stderr_and_exit_codes(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")

    missing = guard(repo, "verify", "--json")
    assert missing.returncode == 3
    assert "INDETERMINATE" in missing.stderr and "BEFORE the rebase" in missing.stderr
    doc = document(missing)
    assert doc.keys() == {"schema", "command", "outcome", "exit_code", "error"}
    assert doc["schema"] == "rebase-delta-guard-error/v1"
    assert doc["command"] == "verify"
    assert doc["outcome"] == "indeterminate" and doc["exit_code"] == 3
    assert isinstance(doc["error"], str) and "nothing was recorded" in doc["error"]

    bad = guard(repo, "check", "nope", "nope", "nope", "nope", "--json")
    assert bad.returncode == 2 and "not a commit: nope" in bad.stderr
    doc = document(bad)
    assert doc["outcome"] == "error" and doc["exit_code"] == 2

    # A malformed record is indeterminate in status too, not a status answer.
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, _ = state_files(repo)
    state.write_text("forged\n")
    malformed = guard(repo, "status", "--json")
    assert malformed.returncode == 3
    assert document(malformed)["outcome"] == "indeterminate"
    assert state.exists()

    # No repository is needed to refuse a line that names no command.
    for args, word in ((("--json",), "subcommand is needed"),
                       (("frobnicate", "--json"), "unknown subcommand")):
        result = subprocess.run(
            [str(GUARD), *args], capture_output=True, text=True, check=False,
            cwd=repo,
        )
        assert result.returncode == 2, args
        doc = document(result)
        assert doc["command"] is None and word in str(doc["error"])


def test_status_and_clear_refuse_extra_arguments(fixture_repo: Fixture) -> None:
    """`clear bogus` used to delete the record; a typo isn't a command."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, subjects = state_files(repo)

    for args in (("status", "bogus"), ("clear", "bogus"),
                 ("clear", "--json", "bogus"), ("status", "--keep")):
        result = guard(repo, *args)
        assert result.returncode == 2, args
        assert "unexpected argument" in result.stderr
        assert state.exists() and subjects.exists(), args
        if "--json" in args:
            assert document(result)["command"] == "clear"
        else:
            assert result.stdout == ""


def test_flag_values_are_values_not_flags(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")

    # --help as a value used to print help at exit 0, discarding the line.
    helped = guard(repo, "record", "--base", "--help")
    assert helped.returncode == 2
    assert "cannot resolve --base --help" in helped.stderr
    assert "USAGE" not in helped.stdout

    # --json as a value doesn't earn a document, in either spelling.
    for args in (("record", "--base", "--json"),
                 ("record", "--base=--json"),
                 ("check", "--", "--json", "a", "b", "c"),
                 ("record", "--json=1")):
        result = guard(repo, *args)
        assert result.returncode == 2, args
        assert result.stdout == "", args

    # The exact flag behind a bad word still counts.
    bad = guard(repo, "record", "--bad", "--json")
    assert bad.returncode == 2
    assert "--bad" in str(document(bad)["error"])

    # Help stays text, even beside --json.
    for help_args in (("--help",), ("--json", "--help"), ("verify", "--help")):
        result = guard(repo, *help_args)
        assert result.returncode == 0 and "USAGE" in result.stdout, help_args
        assert "--json" in result.stdout and "INDETERMINATE" in result.stdout


def test_empty_values_refuse_by_name(fixture_repo: Fixture) -> None:
    """An empty --base used to fall through to the upstream, the guess this
    tool exists to prevent. The fixture has an upstream on purpose."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    state, _ = state_files(repo)

    cases = (
        (("record", "--base", ""), "--base must not be empty"),
        (("record", "--base="), "--base must not be empty"),
        (("record", "--onto", ""), "--onto must not be empty"),
        (("verify", "--new-base", ""), "--new-base must not be empty"),
        (("check", "", "a", "b", "c"), "revisions must not be empty"),
    )
    for args, word in cases:
        result = guard(repo, *args, "--json")
        assert result.returncode == 2, args
        assert word in result.stderr and word in str(document(result)["error"])
        assert not state.exists(), args

    empty_repo = subprocess.run(
        [str(GUARD), "--repo=", "status", "--json"],
        capture_output=True, text=True, check=False,
    )
    assert empty_repo.returncode == 2
    assert "--repo must not be empty" in str(document(empty_repo)["error"])


def test_json_conflict_files_and_hostile_paths(fixture_repo: Fixture) -> None:
    repo = fixture_repo.repo
    hostile = [
        b"a.txt",
        b"b\nc.txt",
        b'quote".txt',
        b"back\\slash.txt",
        b"tab\tname.txt",
        "caf\u00e9-\U0001f600.txt".encode(),
        b"bad-\xff.txt",
        b"overlong-\xc0\xaf.txt",
        b"surrogate-\xed\xa0\x80.txt",
        b"control-\x01\x1f.txt",
        b"del-\x7f.txt",
    ]
    plant_unmerged(
        repo,
        [(b"100644", p) for p in hostile] + [(b"160000", b"sub-\xff")],
    )

    # Text refuses the newline before printing anything at all.
    text = guard_bytes(repo, b"conflict-files")
    assert text.returncode == 2
    assert text.stdout == b""
    assert b"contains a newline" in text.stderr

    # --null keeps the exact bytes, gitlink excluded.
    nul = guard_bytes(repo, b"conflict-files", b"--null")
    assert nul.returncode == 0, nul.stderr
    assert sorted(nul.stdout.rstrip(b"\0").split(b"\0")) == sorted(hostile)
    assert b"skipped conflicted gitlink" in nul.stderr

    result = guard_bytes(repo, b"conflict-files", b"--json")
    assert result.returncode == 0, result.stderr
    assert b"skipped conflicted gitlink" in result.stderr
    doc = document(result)
    assert doc.keys() == {"schema", "files", "gitlinks"}
    assert doc["schema"] == "rebase-delta-guard-conflict-files/v1"
    files = doc["files"]
    assert isinstance(files, list)
    shown = sorted(str(f) for f in files)
    # Valid text round-trips; bytes that aren't UTF-8 are shown
    # byte-escaped, the suite's spelling, so --null stays the exact form.
    assert shown == sorted([
        "a.txt", "b\nc.txt", 'quote".txt', "back\\slash.txt",
        "tab\tname.txt", "caf\u00e9-\U0001f600.txt", "bad-\\udcff.txt",
        "overlong-\\udcc0\\udcaf.txt",
        "surrogate-\\udced\\udca0\\udc80.txt",
        "control-\x01\x1f.txt", "del-\x7f.txt",
    ])
    assert doc["gitlinks"] == ["sub-\\udcff"]

    both = guard(repo, "conflict-files", "--json", "--null")
    assert both.returncode == 2
    assert "--null" in str(document(both)["error"])


def test_json_error_escapes_a_hostile_word(fixture_repo: Fixture) -> None:
    result = guard_bytes(
        fixture_repo.repo, b"check", b"bad-\xff\x01\"", b"a", b"b", b"c", b"--json"
    )
    assert result.returncode == 2
    doc = document(result)
    assert "bad-\\udcff\x01\"" in str(doc["error"])


def test_json_failed_diff_is_indeterminate_and_retains_record(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    assert rebase(repo, fixture_repo.new_base).returncode == 0
    state, subjects = state_files(repo)
    real_git = shutil.which("git")
    assert real_git is not None
    _fake, env = tool_path(
        tmp_path, "git",
        'for a in "$@"; do [[ $a == diff ]] && exit 86; done\nexec %s "$@"\n'
        % shlex.quote(real_git),
    )

    result = guard(repo, "verify", "--json", env=env)

    assert result.returncode == 3
    doc = document(result)
    assert doc["outcome"] == "indeterminate"
    assert state.exists() and subjects.exists()
    assert guard(repo, "verify", "--json").returncode == 0


def guard_full(
    repo: Path, *args: str, env: dict[str, str] | None = None
) -> tuple[int, str]:
    """Run the guard with stdout on /dev/full, where every write fails."""
    if not Path("/dev/full").exists():
        pytest.skip("this platform has no /dev/full")
    run_env = dict(os.environ)
    if env is not None:
        run_env.update(env)
    with open("/dev/full", "wb") as full:
        result = subprocess.run(
            [str(GUARD), "--repo", str(repo), *args],
            stdout=full, stderr=subprocess.PIPE, text=True, check=False,
            env=run_env,
        )
    return result.returncode, result.stderr


def test_a_document_that_cannot_be_written_is_not_a_success(
    fixture_repo: Fixture,
) -> None:
    """Exit 2 when the product can't be written, whatever the verdict was.

    The load-bearing case is verify, which clears the record before it
    prints so the document can say whether the record is still there. A
    full disk at that moment loses the only copy of the answer, so exit 0
    would launder a lost verdict into a pass. The changed and
    indeterminate exits move to 2 as well, because 1 and 3 claim a
    document the caller never received.
    """
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    state, _ = state_files(repo)
    unchanged = (fixture_repo.old_base, fixture_repo.old_head,
                 fixture_repo.old_base, fixture_repo.old_head)
    changed = (fixture_repo.old_base, fixture_repo.old_head,
               fixture_repo.old_base, fixture_repo.old_base)
    cases = (
        ("status, no recording", ("status", "--json")),
        ("indeterminate", ("verify", "--json")),
        ("conflict-files", ("conflict-files", "--json")),
        ("check unchanged", ("check", "--json", *unchanged)),
        ("check changed", ("check", "--json", *changed)),
        ("error", ("check", "nope", "nope", "nope", "nope", "--json")),
        ("help", ("--help",)),
    )
    for label, args in cases:
        rc, stderr = guard_full(repo, *args)
        assert rc == 2, label
        assert "cannot write" in stderr, label

    rc, stderr = guard_full(repo, "record", "--base", fixture_repo.old_base,
                             "--json")
    assert rc == 2 and "cannot write" in stderr
    assert state.exists(), "the record was published before its document"
    assert guard_full(repo, "status", "--json")[0] == 2

    assert rebase(repo, fixture_repo.new_base).returncode == 0
    assert guard_full(repo, "verify", "--keep", "--json")[0] == 2
    assert state.exists()
    rc, stderr = guard_full(repo, "verify", "--json")
    assert rc == 2 and "cannot write" in stderr
    assert not state.exists(), "the verdict is gone, and 2 says exactly that"

    assert guard(repo, "record", "--base", fixture_repo.new_base,
                 "--onto", fixture_repo.new_base).returncode == 0
    assert guard_full(repo, "clear", "--json")[0] == 2
    assert not state.exists()
    assert guard_full(repo, "clear", "--json")[0] == 2


def test_text_that_cannot_be_written_is_not_a_success(
    fixture_repo: Fixture,
) -> None:
    """The same rule in text mode, with the answers that print nothing kept."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    state, _ = state_files(repo)
    # Nothing on stdout is still an honest answer at its own exit.
    assert guard_full(repo, "verify")[0] == 3
    assert guard_full(repo, "conflict-files")[0] == 0
    assert guard_full(repo, "conflict-files", "--null")[0] == 0

    cases = (
        ("status, no recording", ("status",)),
        ("check unchanged", ("check", fixture_repo.old_base,
                             fixture_repo.old_head, fixture_repo.old_base,
                             fixture_repo.old_head)),
        ("check changed", ("check", fixture_repo.old_base,
                           fixture_repo.old_head, fixture_repo.old_base,
                           fixture_repo.old_base)),
    )
    for label, args in cases:
        rc, stderr = guard_full(repo, *args)
        assert rc == 2, label
        assert "cannot write" in stderr, label

    assert guard_full(repo, "record", "--base", fixture_repo.old_base)[0] == 2
    assert state.exists()
    assert guard_full(repo, "status")[0] == 2
    plant_unmerged(repo, [(b"100644", b"a.txt")])
    assert guard_full(repo, "conflict-files")[0] == 2
    assert guard_full(repo, "conflict-files", "--null")[0] == 2
    assert guard_full(repo, "clear")[0] == 2
    assert not state.exists()


def test_a_broken_pipe_gets_the_same_refusal_as_a_full_disk(
    fixture_repo: Fixture,
) -> None:
    """SIGPIPE used to kill the shell inside a builtin, past every check."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    plant_unmerged(repo, [(b"100644", b"a.txt")])

    def broken(*args: str) -> tuple[int, str]:
        read_end, write_end = os.pipe()
        os.close(read_end)
        try:
            result = subprocess.run(
                [str(GUARD), "--repo", str(repo), *args],
                stdout=write_end, stderr=subprocess.PIPE, text=True,
                check=False,
            )
        finally:
            os.close(write_end)
        return result.returncode, result.stderr

    cases = (
        ("check document", ("check", "--json", fixture_repo.old_base,
                            fixture_repo.old_head, fixture_repo.old_base,
                            fixture_repo.old_head)),
        ("check text", ("check", fixture_repo.old_base,
                        fixture_repo.old_head, fixture_repo.old_base,
                        fixture_repo.old_base)),
        ("conflict list", ("conflict-files", "--null")),
        ("help", ("--help",)),
    )
    for label, args in cases:
        rc, stderr = broken(*args)
        assert rc == 2, label
        assert "cannot write" in stderr, label


def test_the_encoder_dies_when_its_byte_source_fails(
    fixture_repo: Fixture, tmp_path: Path
) -> None:
    """Valid JSON carrying empty identities is worse than no document.

    Without `od` the old encoder answered an unchanged comparison whose
    four commits were all empty strings at exit 0, for a guard whose whole
    point is identity. A failing, malformed or short byte source, and an
    absent one, all refuse with one plain error document that needs no
    encoding of its own. Text mode doesn't need the encoder and still works.
    """
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    state, _ = state_files(repo)
    _fake, base_env = tool_path(
        tmp_path,
        "od",
        "case ${OD_MODE:-fail} in\n"
        "  fail) printf '65 '; exit 86 ;;\n"
        "  malformed) printf '999 nope\\n' ;;\n"
        "  short) printf '65\\n' ;;\n"
        "esac\n",
    )

    def env(mode: str) -> dict[str, str]:
        return {**base_env, "OD_MODE": mode}

    cases = (
        ("fail", ("check", "--json", fixture_repo.old_base,
                  fixture_repo.old_head, fixture_repo.old_base,
                  fixture_repo.old_head), "check"),
        ("malformed", ("status", "--json"), "status"),
        ("short", ("status", "bogus", "--json"), "status"),
    )
    for mode, args, command in cases:
        result = guard(repo, *args, env=env(mode))
        assert result.returncode == 2, mode
        assert "od" in result.stderr, mode
        doc = document(result)
        assert doc.keys() == {"schema", "command", "outcome", "exit_code",
                              "error"}, mode
        assert doc["schema"] == "rebase-delta-guard-error/v1", mode
        assert doc["command"] == command, mode
        assert doc["outcome"] == "error" and doc["exit_code"] == 2, mode
        assert "od" in str(doc["error"]), mode

    # The record's document is encoded before anything is published, so a
    # dead encoder doesn't leave a recording behind an error.
    recorded = guard(repo, "record", "--base", fixture_repo.old_base,
                     "--json", env=env("fail"))
    assert recorded.returncode == 2
    assert document(recorded)["command"] == "record"
    assert not state.exists()

    # An absent od, not only a failing one: everything else the guard
    # needs is linked in, so the encoder is the only thing missing.
    bin_dir = tmp_path / "no-od-bin"
    bin_dir.mkdir()
    for name in ("bash", "cat", "chmod", "cmp", "comm", "git", "head",
                 "mktemp", "mv", "rm", "sed", "sort", "tr", "wc"):
        found = shutil.which(name)
        assert found is not None, name
        (bin_dir / name).symlink_to(found)
    absent = guard(repo, "check", "--json", fixture_repo.old_base,
                   fixture_repo.old_head, fixture_repo.old_base,
                   fixture_repo.old_head, env={"PATH": str(bin_dir)})
    assert absent.returncode == 2, absent.stdout + absent.stderr
    assert document(absent)["command"] == "check"
    assert "od" in str(document(absent)["error"])

    assert guard(repo, "status", env=env("fail")).returncode == 3
    text = guard(repo, "check", fixture_repo.old_base, fixture_repo.old_head,
                 fixture_repo.old_base, fixture_repo.old_head,
                 env=env("fail"))
    assert text.returncode == 0 and "OK" in text.stdout


def test_an_empty_token_is_a_command_word_and_the_scan_stops_looking(
    fixture_repo: Fixture,
) -> None:
    """`'' record --base --json` hasn't named record, so nothing is a value.

    The scan used to test whether the command string was empty, which an
    empty first word leaves true, so the first later word that wasn't a
    global became the command it used for value placement and `--json` was
    eaten as a revision behind a bad word. The same scan now names a known
    command it has already read: null is for a command that's genuinely
    missing or unknown, not for one standing behind a bad global.
    """
    repo = fixture_repo.repo

    def direct(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(GUARD), *args], capture_output=True, text=True,
            check=False, cwd=repo,
        )

    cases: tuple[tuple[tuple[str, ...], str | None, str], ...] = (
        (("", "--json"), None, "unknown subcommand"),
        (("", "--repo", "--json"), None, "unknown subcommand"),
        (("", "record", "--base", "--json"), None, "unknown subcommand"),
        (("", "status", "--json"), None, "unknown subcommand"),
        (("bogus", "--repo", "--json"), None, "unknown subcommand"),
        (("--json", "--repo=", "status"), "status", "--repo must not be empty"),
        (("status", "--repo=", "--json"), "status", "--repo must not be empty"),
        (("--json", "--repo=", "conflict-files"), "conflict-files",
         "--repo must not be empty"),
        (("--json", "--repo=", "bogus"), None, "--repo must not be empty"),
        (("--repo", "status", "--json"), None, "subcommand is needed"),
    )
    for args, command, word in cases:
        result = direct(*args)
        assert result.returncode == 2, args
        doc = document(result)
        assert doc["command"] == command, args
        assert word in str(doc["error"]), args

    # Help behind the empty word is help, the way it already was behind a
    # bad one, while a flag in a real value's place still isn't a flag.
    for args in (("", "record", "--base", "--help"),
                 ("bogus", "record", "--base", "--help")):
        result = direct(*args)
        assert result.returncode == 0 and "USAGE" in result.stdout, args
    eaten = direct("--repo", "--json", "status")
    assert eaten.returncode == 2 and eaten.stdout == ""


def test_a_checkout_ending_in_a_newline_owns_its_own_record(
    tmp_path: Path,
) -> None:
    """The guard mustn't quietly write a sibling checkout's record.

    Command substitution strips trailing newlines, so a checkout whose
    name ends in one lost it at the root and pointed at its sibling: with
    the sibling present, record wrote there and reported success, while
    the same checkout judged from a subdirectory worked. The state path
    comes from the absolute git dir now, with a sentinel against the
    stripping, so the root and a subdirectory agree.
    """
    real = Path(f"{tmp_path}/repo\n")
    sibling = tmp_path / "repo"
    init_repo(real)
    init_repo(sibling)
    (real / "f").write_text("a\n")
    git(real, "add", "f")
    git(real, "commit", "-q", "-m", "base")
    base = git(real, "rev-parse", "HEAD")
    (real / "f").write_text("b\n")
    git(real, "commit", "-q", "-am", "head")

    def direct(cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(GUARD), *args], capture_output=True, text=True,
            check=False, cwd=cwd,
        )

    recorded = direct(real, "record", "--base", base, "--onto", base,
                      "--json")
    assert recorded.returncode == 0, recorded.stdout + recorded.stderr
    expected = str(real / ".git" / "rebase-delta-guard.state")
    assert document(recorded)["state"] == expected
    assert (real / ".git" / "rebase-delta-guard.state").exists()
    assert not (sibling / ".git" / "rebase-delta-guard.state").exists()

    status = direct(real, "status", "--json")
    assert status.returncode == 0
    assert document(status)["state"] == expected
    (real / "sub").mkdir()
    below = direct(real / "sub", "status", "--json")
    assert below.returncode == 0
    assert document(below)["state"] == expected
    # The sibling is a different checkout and sees no recording at all.
    assert direct(sibling, "status", "--json").returncode == 3


@pytest.mark.parametrize("sig", [signal.SIGINT, signal.SIGTERM])
def test_an_interrupted_comparison_leaves_no_delta_behind(
    fixture_repo: Fixture, tmp_path: Path, sig: signal.Signals
) -> None:
    """A signal isn't a return, so cleanup can't live on the returns alone.

    The check waits on the shim's own ready file rather than on a clock, so
    a hot machine can't make it flaky: the comparison is known to be inside
    its diff, with its temporary directory present, before the whole
    process group gets the signal.
    """
    repo = fixture_repo.repo
    ready = tmp_path / "diff-started"
    real_git = shutil.which("git")
    assert real_git is not None
    _fake, env = tool_path(
        tmp_path,
        "git",
        'for a in "$@"; do\n'
        '    if [[ $a == diff ]]; then : > "$DELTA_GUARD_READY"; '
        "exec sleep 60; fi\n"
        'done\nexec %s "$@"\n' % shlex.quote(real_git),
    )
    tmpdir = tmp_path / "tmp"
    tmpdir.mkdir()
    run_env = {**os.environ, **env, "TMPDIR": str(tmpdir),
               "DELTA_GUARD_READY": str(ready)}
    proc = subprocess.Popen(
        [str(GUARD), "--repo", str(repo), "check", "--json",
         fixture_repo.old_base, fixture_repo.old_head,
         fixture_repo.old_base, fixture_repo.old_head],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        env=run_env, start_new_session=True,
    )
    try:
        deadline = time.monotonic() + 60
        while (not ready.exists() and proc.poll() is None
               and time.monotonic() < deadline):
            time.sleep(0.01)
        assert ready.exists(), "the comparison never reached its diff"
        # The guard's own directory, not whatever a git wrapper drops in
        # TMPDIR beside it.
        assert [p for p in tmpdir.iterdir() if p.name.startswith("tmp.")], \
            "no temporary directory to leak"
        os.killpg(proc.pid, sig)
        _out, _err = proc.communicate(timeout=30)
    finally:
        if proc.poll() is None:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.communicate(timeout=30)
    assert proc.returncode == -sig
    assert [p for p in tmpdir.iterdir() if p.name.startswith("tmp.")] == []


def test_clear_judges_a_directory_before_it_deletes_anything(
    fixture_repo: Fixture,
) -> None:
    """A directory wearing either name refuses with its partner intact."""
    repo = fixture_repo.repo
    git(repo, "checkout", "-q", "feature")
    assert guard(repo, "record", "--base", fixture_repo.old_base).returncode == 0
    state, subjects = state_files(repo)

    state.unlink()
    state.mkdir()
    result = guard(repo, "clear", "--json")
    assert result.returncode == 2
    assert document(result)["command"] == "clear"
    assert state.is_dir() and subjects.exists()

    state.rmdir()
    state.write_text("forged\n")
    subjects.unlink()
    subjects.mkdir()
    assert guard(repo, "clear", "--json").returncode == 2
    assert state.exists() and subjects.is_dir()


def test_two_paths_can_show_the_same_spelling_and_null_stays_exact(
    fixture_repo: Fixture,
) -> None:
    """Byte-escaping isn't reversible, and the document doesn't claim it is.

    A file named with the byte 0xFF and one literally named with the escape
    show the same spelling once parsed, because a backslash is an ordinary
    path byte. `--null` keeps both byte-exact, which is why the help calls
    it the exact form for a caller that will open the files.
    """
    repo = fixture_repo.repo
    paths = [b"bad-\xff.txt", b"bad-\\udcff.txt"]
    plant_unmerged(repo, [(b"100644", p) for p in paths])

    doc = document(guard_bytes(repo, b"conflict-files", b"--json"))
    files = doc["files"]
    assert isinstance(files, list)
    assert sorted(str(f) for f in files) == ["bad-\\udcff.txt"] * 2
    nul = guard_bytes(repo, b"conflict-files", b"--null")
    assert nul.returncode == 0, nul.stderr
    assert sorted(nul.stdout.rstrip(b"\0").split(b"\0")) == sorted(paths)
