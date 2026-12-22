"""Slot recycle: a dead agent's slot becomes the next agent's, caches kept.

The recycle and recover calls run through the census-authority stub,
which replaces the host-wide slot-use census with a cwd scan. The real
census costs what the host's process count costs, and none of these
tests is about it; the gate test still uses a real sleeper and a real
admission ticket, because that refusal is the point there. The pane-shell
tests don't use the stub at all, since the stub's cwd scan knows nothing
about an exempt generation, and neither do the image tests, whose whole
point is the mount-aware census; scripted lsof records cover the orderings
a real host won't arrange on request. A real kernel image needs root, so
that one test is the owner's opt-in and the gate covers its logic on a
fake mount table instead.
"""

from __future__ import annotations

import dataclasses
import hashlib
import json
import os
import shutil
import subprocess
import tarfile
import time
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    active_slots,
    add_recursive_submodules,
    checkout,
    command,
    commit_local,
    commit_task,
    control_directory,
    create,
    fake_gate_admission,
    finish,
    git,
    interrupt_validate_batch,
    make_project,
    mark_owner_dead,
    prepare_dead_validate_slots,
    raw_command,
    raw_command_with_census_authority_stub,
    set_liveness,
    stub_validate_batch_censuses,
    update_configuration,
)


@pytest.fixture(autouse=True)
def no_host_gates(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Recycle's gate check is strict, so the host's own tickets stay out.

    A malformed or unreadable ticket from a real gate on this machine is
    indeterminate by design; these tests write the tickets they mean to
    judge, under a directory of their own.
    """

    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "gate-admission"))


def recycle(
    project: Path,
    *extra: str,
    slot: str = "slot01",
    agent: str = "codex-1",
    to_agent: str = "muse-2",
    generation: int = 1,
    env: dict[str, str] | None = None,
    real_census: bool = False,
) -> subprocess.CompletedProcess[str]:
    run = raw_command if real_census else raw_command_with_census_authority_stub
    return run(
        project,
        "recycle",
        slot,
        "--agent",
        agent,
        "--to-agent",
        to_agent,
        "--task",
        "task-next",
        "--purpose",
        "the next lane's work",
        "--expected-generation",
        str(generation),
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        *extra,
        env=env,
    )


def recycle_in_process(
    project: Path, capsys: pytest.CaptureFixture[str]
) -> tuple[int, str]:
    """The same recycle in this process, where a mount table can be faked."""

    code = wrkslots.main(
        [
            "--project-root",
            str(project),
            "recycle",
            "slot01",
            "--agent",
            "codex-1",
            "--to-agent",
            "muse-2",
            "--task",
            "task-next",
            "--purpose",
            "the next lane's work",
            "--expected-generation",
            "1",
            "--coordinator-authorized",
            "--coordinator-pid",
            str(os.getpid()),
        ]
    )
    captured = capsys.readouterr()
    return code, captured.out + captured.err


def recover(
    project: Path,
    *extra: str,
    slot: str = "slot01",
    env: dict[str, str] | None = None,
    real_census: bool = False,
) -> subprocess.CompletedProcess[str]:
    run = raw_command if real_census else raw_command_with_census_authority_stub
    return run(
        project,
        "recover",
        "--coordinator-pid",
        str(os.getpid()),
        "--coordinator-authorized",
        "--slot",
        slot,
        *extra,
        env=env,
    )


def row(project: Path, slot: str = "slot01") -> dict[str, object]:
    found = [
        item
        for item in active_slots(project)
        if isinstance(item, dict) and item["slot"] == slot
    ]
    assert len(found) == 1
    result = found[0]
    assert isinstance(result, dict)
    return result


def ignore(repository: Path, *names: str) -> str:
    (repository / ".gitignore").write_text("".join(f"{name}\n" for name in names))
    git(repository, "add", ".gitignore")
    git(repository, "commit", "-q", "-m", "ignore cruft and caches")
    git(repository, "push", "-q", "origin", "main")
    return git(repository, "rev-parse", "HEAD").stdout.strip()


def journal_path(project: Path) -> Path:
    return control_directory(project) / "ACTIVE.testhost.journal"


def dead_slot_with_cruft(tmp_path: Path) -> tuple[Path, Path, Path, str]:
    """One published slot holding ignored cruft, a cache and a hook symlink."""

    project, repository, _remote = make_project(
        tmp_path,
        cache_globs=("rs/target",),
        post_provision_hooks=("ln -sfn seed.txt provisioned-link",),
    )
    ignore(repository, "*.log", "rs/target/", "provisioned-link", "scratch/")
    assert create(project).returncode == 0
    tree = checkout(project)
    landed = commit_task(repository, tree, "codex/task")
    (tree / "run.log").write_text("old lane log\n")
    (tree / "scratch").mkdir()
    (tree / "scratch" / "notes.txt").write_text("scratch notes\n")
    cache = tree / "rs" / "target" / "debug"
    cache.mkdir(parents=True)
    (cache / "artifact").write_bytes(b"warm cache" * 64)
    mark_owner_dead(project)
    return project, repository, tree, landed


def test_recycle_keeps_caches_archives_cruft_and_unbinds(tmp_path: Path) -> None:
    project, repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    main = git(repository, "rev-parse", "main").stdout.strip()
    cache_bytes = (tree / "rs" / "target" / "debug" / "artifact").read_bytes()

    done = recycle(project, "--json")

    assert done.returncode == 0, done.stderr
    payload = json.loads(done.stdout)
    assert payload["status"] == "recycled"
    assert payload["agent"] == "muse-2"
    assert payload["generation"] == 2
    assert payload["owner_process"] == "unbound"
    assert payload["accounting"]["unaccounted"] == 0
    assert payload["checkouts"][0]["branch"] == "muse-2/slot01-g2"
    assert payload["checkouts"][0]["base_sha"] == main
    # The cache and the provisioned symlink survived the clean exactly.
    assert (tree / "rs" / "target" / "debug" / "artifact").read_bytes() == cache_bytes
    assert os.readlink(tree / "provisioned-link") == "seed.txt"
    # The cruft left the tree and landed in a verified tar.
    assert not (tree / "run.log").exists()
    assert not (tree / "scratch").exists()
    archives = payload["ignored"]["archives"]
    assert len(archives) == 1
    tar_path = Path(archives[0]["archive_root"]) / archives[0]["path"]
    with tarfile.open(tar_path) as archive:
        names = archive.getnames()
        assert names == ["product/run.log", "product/scratch/notes.txt"]
        member = archive.extractfile("product/run.log")
        assert member is not None and member.read() == b"old lane log\n"
    # A fresh branch at the landed ref, the old one untouched.
    assert git(tree, "symbolic-ref", "--short", "HEAD").stdout.strip() == "muse-2/slot01-g2"
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
    assert git(tree, "rev-parse", "codex/task").returncode == 0

    current = row(project)
    assert current["agent"] == "muse-2"
    assert current["generation"] == 2
    assert current["task"] == "task-next"
    assert current["owner"] is None
    assert current["handoff"] is None
    assert "task_scope" not in current
    checkouts = current["checkouts"]
    assert isinstance(checkouts, list)
    assert checkouts[0]["branch"] == "muse-2/slot01-g2"
    assert checkouts[0]["head"] == main
    assert checkouts[0]["start_point"] == main
    assert checkouts[0]["containing_remote_refs"] == []
    provisioned = [item["path"] for item in checkouts[0].get("provisioned", [])]
    assert "provisioned-link" in provisioned
    assert not any("target" in path for path in provisioned), provisioned
    assert not journal_path(project).exists()

    # The next lane adopts and finishes, which is what catches a kept
    # cache recorded as provisioned output.
    adopted = command(
        project,
        "adopt",
        "slot01",
        "--agent",
        "muse-2",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "2",
    )
    assert adopted.returncode == 0, adopted.stderr
    finished = command(
        project,
        "finish",
        "slot01",
        "--agent",
        "muse-2",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "2",
        "--validation",
        "pytest",
        "--archive-ignored",
    )
    assert finished.returncode == 0, finished.stderr


def test_recycle_dry_run_prints_the_manifest_and_writes_nothing(tmp_path: Path) -> None:
    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    before = row(project)
    head = git(tree, "rev-parse", "HEAD").stdout.strip()

    done = recycle(project, "--dry-run", "--json")

    assert done.returncode == 0, done.stderr
    payload = json.loads(done.stdout)
    assert payload["status"] == "dry-run"
    assert payload["ignored"]["count"] == 2
    assert {item["path"] for item in payload["ignored"]["files"]} == {
        "run.log",
        "scratch/notes.txt",
    }
    assert payload["ignored"]["archives"] == []
    repositories = payload["checkouts"][0]["repositories"]
    assert repositories[0]["kept_caches"] == ["rs/target"]
    assert repositories[0]["kept_symlinks"] == [
        {"path": "provisioned-link", "target": "seed.txt"}
    ]
    assert row(project) == before
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == head
    assert git(tree, "branch", "--list", "muse-2/slot01-g2").stdout.strip() == ""
    assert (tree / "run.log").exists()
    assert not journal_path(project).exists()
    assert not (control_directory(project) / "wrkslots-salvage").exists()


def simple_dead_slot(tmp_path: Path) -> tuple[Path, Path, Path]:
    project, repository, _remote = make_project(tmp_path)
    ignore(repository, "*.log", "scratch/")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    mark_owner_dead(project)
    return project, repository, tree


def dead_slot_with_dirty_hook(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A dead slot whose armed hook rewrites a tracked file, lockfile-style.

    The hook is quiet at create and armed afterwards, so only the
    recycle's provisioning leaves the tracked change the final
    verification refuses.
    """

    project, repository, _remote = make_project(
        tmp_path,
        post_provision_hooks=(
            'test ! -f "$WRKSLOTS_PROJECT_ROOT/hook-armed" '
            "|| printf 'rewritten by the hook\\n' > seed.txt",
        ),
    )
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    mark_owner_dead(project)
    (project / "hook-armed").write_text("rewrite the tracked file\n")
    return project, repository, tree


def dead_slot_with_moved_submodule(
    tmp_path: Path,
) -> tuple[Path, Path, Path, str, str]:
    """A dead slot whose hook parks the component off its gitlink.

    Main moves the component gitlink after the slot's work landed and
    the slot already fetched that commit, so recycle's first update
    reaches it.  The hook then checks the component back out at the
    old commit and leaves untracked output inside it, which leaves
    the final submodule update real work: moving the component (and
    only the component) back to the gitlink.
    """

    project, repository, _remote = make_project(tmp_path)
    old, _leaf = add_recursive_submodules(tmp_path, project, repository)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    component = repository / "component"
    git(component, "checkout", "-q", "main")
    (component / "fresh.txt").write_text("fresh component\n")
    git(component, "add", "fresh.txt")
    git(component, "commit", "-q", "-m", "fresh component")
    git(component, "push", "-q", "origin", "main")
    fresh = git(component, "rev-parse", "HEAD").stdout.strip()
    git(repository, "add", "component")
    git(repository, "commit", "-q", "-m", "move component")
    git(repository, "push", "-q", "origin", "main")
    git(tree / "component", "fetch", "-q", "--all")
    update_configuration(
        project,
        post_provision_hooks=[
            "git -c protocol.file.allow=always submodule update --init --recursive",
            f"git -C component checkout -q {old} && "
            "printf 'hook output\\n' > component/hook-output.txt",
        ],
    )
    mark_owner_dead(project)
    return project, repository, tree, old, fresh


def dead_slot_with_nested_vendor(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A dead slot whose hook builds vendor/a/b beside vendor/c.

    Depth is the point: a breadth-first directory walk hashes this
    tree's manifest in another order than a depth-first one, so the
    paired journals only match when both editions walk it the same
    way.
    """

    project, repository, _remote = make_project(
        tmp_path,
        post_provision_hooks=(
            "mkdir -p vendor/a/b vendor/c && "
            "printf 'y\\n' > vendor/a/b/y.txt && "
            "printf 'z\\n' > vendor/c/z.txt",
        ),
    )
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    mark_owner_dead(project)
    return project, repository, tree


#: When the stale-base fixture's local tracking ref last moved.
STALE_REF_MOVED_AT = 1_700_000_000
STALE_REF_UPDATED_AT = "2023-11-14T22:13:20+00:00"


def stale_unreachable_remote(home: Path, tree: Path, remote: Path) -> tuple[str, str]:
    """Move the remote past the slot, age its tracking ref, then lose it.

    The caller fetched before this runs, so the local tracking ref
    holds the landed task at a known commit. Another clone then
    lands one more commit the slot never fetches, the tracking
    reflog is rewritten to a fixed instant, and the remote directory
    moves away entirely. A recycle that still fetched would fail on
    the missing remote, and one that somehow reached it would take
    the newer base; the local base is therefore the whole proof.
    Returns (local base, remote-only base).
    """

    local = git(tree, "rev-parse", "refs/remotes/origin/main").stdout.strip()
    other = home / "other-clone"
    subprocess.run(
        ["git", "clone", "-q", str(remote), str(other)],
        check=True,
        capture_output=True,
        text=True,
    )
    git(other, "config", "user.name", "Wrkslots Test")
    git(other, "config", "user.email", "wrkslots@example.invalid")
    remote_only = commit_local(
        other, "remote-only.txt", "landed after the caller fetched\n", "remote only"
    )
    git(other, "push", "-q", "origin", "main")
    assert remote_only != local
    assert git(tree, "rev-parse", "refs/remotes/origin/main").stdout.strip() == local
    common = Path(
        git(tree, "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()
    )
    log = common / "logs" / "refs" / "remotes" / "origin" / "main"
    lines = []
    for line in log.read_text(encoding="utf-8").splitlines():
        head, _tab, message = line.partition("\t")
        fields = head.split(" ")
        fields[-2] = str(STALE_REF_MOVED_AT)
        lines.append(" ".join(fields) + "\t" + message)
    log.write_text("\n".join(lines) + "\n", encoding="utf-8")
    remote.rename(home / "remote-gone.git")
    return local, remote_only


def assert_stale_base(entry: dict[str, object], local: str, before: float, after: float) -> None:
    """One manifest checkout names the local base and its ref's age."""

    assert entry["base_ref"] == "refs/remotes/origin/main"
    assert entry["base_sha"] == local
    assert entry["base_ref_updated_at"] == STALE_REF_UPDATED_AT
    age = entry["base_ref_age_seconds"]
    assert isinstance(age, int)
    assert int(before) - STALE_REF_MOVED_AT - 1 <= age <= int(after) - STALE_REF_MOVED_AT + 1




def test_recycle_does_no_network_and_shows_the_local_base_age(tmp_path: Path) -> None:
    """#3137: the caller fetches first, so recycle judges local refs.

    The remote moves past the slot and then disappears. Preflight, a
    dry run and the real recycle all succeed on the stale local base
    and name its exact commit with when the ref last moved, while
    finish on the same slot still tries to fetch and fails, because
    a handoff is a claim about the remote now.
    """

    project, repository, remote = make_project(tmp_path, cache_globs=("rs/target",))
    ignore(repository, "*.log", "rs/target/", "scratch/")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    (tree / "run.log").write_text("old lane log\n")
    local, remote_only = stale_unreachable_remote(tmp_path, tree, remote)

    before = time.time()
    preflight = recycle(project, "--preflight", "--json")
    after = time.time()
    assert preflight.returncode == 0, preflight.stderr
    payload = json.loads(preflight.stdout)
    assert payload["status"] == "preflight"
    # The landed task classifies from the local tracking refs alone.
    assert payload["accounting"]["unaccounted"] == 0
    assert payload["accounting"]["landed"] >= 1
    assert_stale_base(payload["checkouts"][0], local, before, after)
    assert payload["checkouts"][0]["base_sha"] != remote_only

    human = recycle(project, "--preflight")
    assert human.returncode == 0, human.stderr
    assert (
        f"muse-2/slot01-g2@{local} (refs/remotes/origin/main, "
        f"ref updated {STALE_REF_UPDATED_AT}, age " in human.stdout
    ), human.stdout

    mark_owner_dead(project)
    before = time.time()
    dry = recycle(project, "--dry-run", "--json")
    after = time.time()
    assert dry.returncode == 0, dry.stderr
    assert_stale_base(json.loads(dry.stdout)["checkouts"][0], local, before, after)
    # A bare commit has no ref to age, and the manifest says so
    # instead of inventing a date from the commit itself.
    bare = recycle(project, "--dry-run", "--json", "--base", f"product={local}")
    assert bare.returncode == 0, bare.stderr
    bare_entry = json.loads(bare.stdout)["checkouts"][0]
    assert bare_entry["base_sha"] == local
    assert bare_entry["base_ref_updated_at"] is None
    assert bare_entry["base_ref_age_seconds"] is None

    done = recycle(project, "--json")
    assert done.returncode == 0, done.stderr
    assert json.loads(done.stdout)["checkouts"][0]["base_sha"] == local
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == local
    assert not (tree / "remote-only.txt").exists()
    assert git(tree, "rev-parse", "codex/task").returncode == 0

    # Finish keeps its fetch: the same unreachable remote refuses it.
    adopted = command(
        project,
        "adopt",
        "slot01",
        "--agent",
        "muse-2",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "2",
    )
    assert adopted.returncode == 0, adopted.stderr
    finished = command(
        project,
        "finish",
        "slot01",
        "--agent",
        "muse-2",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "2",
        "--validation",
        "pytest",
        "--archive-ignored",
    )
    assert finished.returncode != 0, finished.stdout + finished.stderr
    assert "ls-remote" in finished.stdout + finished.stderr


def test_recycle_git_runner_refuses_the_network_outright(tmp_path: Path) -> None:
    """The boundary itself, so a missed call site can't fetch quietly."""

    with wrkslots._no_git_network():
        for args in (["fetch", "origin"], ["ls-remote", "origin"], ["push", "origin"]):
            with pytest.raises(wrkslots.Refusal, match="does no network of its own"):
                wrkslots._GitVcs._run(tmp_path, args)
        _command, env, _what = wrkslots._GitVcs._invocation(
            tmp_path, ["status"], None
        )
        assert env["GIT_NO_LAZY_FETCH"] == "1"
    _command, env, _what = wrkslots._GitVcs._invocation(tmp_path, ["status"], None)
    assert "GIT_NO_LAZY_FETCH" not in env
    # A slot-scoped status read stands inside the same boundary, and
    # a refusal blames it rather than a recycle nobody ran. The
    # direct config reads beside the central runner take the
    # lazy-fetch ban too.
    with wrkslots._no_git_network("status --slot"):
        with pytest.raises(wrkslots.Refusal, match=r"status --slot does no network"):
            wrkslots._GitVcs._run(tmp_path, ["fetch", "origin"])
        _command, env, _what = wrkslots._GitVcs._invocation(
            tmp_path, ["status"], None
        )
        assert env["GIT_NO_LAZY_FETCH"] == "1"
        assert wrkslots._local_git_env({})["GIT_NO_LAZY_FETCH"] == "1"
    assert wrkslots._local_git_env({}) == {}


def test_status_reports_the_recycle_target_and_invents_none(tmp_path: Path) -> None:
    """#3137 review: a slot and a kind don't say whose recycle stands.

    Somebody else can recycle the same slot for another task while a
    caller is down, and the row still sits at the starting
    generation either way. The journal report therefore carries the
    journaled plan whole, so the caller can hold it to its own plan
    before it recovers anything; a journal wrkslots wouldn't act on
    earns no target at all.
    """

    project, repository, tree = simple_dead_slot(tmp_path)
    old_head = git(tree, "rev-parse", "HEAD").stdout.strip()
    main = git(repository, "rev-parse", "main").stdout.strip()
    interrupted = recycle(
        project,
        # Pinned the way a caller that journaled its plan pins them,
        # so the journal's base ref is the commit itself.
        "--base",
        f"product={main}",
        "--branch",
        "product=muse-2/next",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    assert row(project)["generation"] == 1

    def report() -> dict[str, object]:
        status = command(
            project, "status", "--slot", "slot01", "--format", "json"
        )
        assert status.returncode == 0, status.stderr
        (found,) = json.loads(status.stdout)["interrupted_journals"]
        assert isinstance(found, dict)
        return found

    standing = report()
    assert (standing["slot"], standing["kind"], standing["state"]) == (
        "slot01",
        "recycle",
        "interrupted",
    )
    assert standing["recycle_target"] == {
        "machine": "testhost",
        "previous": {"agent": "codex-1", "generation": 1, "task": "task-slot01"},
        "new_agent": "muse-2",
        "task": "task-next",
        "purpose": "the next lane's work",
        "checkouts": [
            {
                "name": "product",
                "old_branch": "codex/task",
                "old_head": old_head,
                "new_branch": "muse-2/next",
                "base_ref": main,
                "base_sha": main,
            }
        ],
    }

    # A recycle that fails the shape check recovery trusts earns no
    # target, though the best-effort fields still name it: a caller
    # comparing its plan refuses instead of believing half a journal.
    journal = journal_path(project)
    raw = json.loads(journal.read_text(encoding="utf-8"))
    raw["checkouts"][0]["new_branch"] = raw["checkouts"][0]["old_branch"]
    journal.write_text(json.dumps(raw), encoding="utf-8")
    malformed = report()
    assert (malformed["slot"], malformed["kind"]) == ("slot01", "recycle")
    assert malformed["recycle_target"] is None

    # An unreadable journal stays unnamed. Its filename names no
    # slot, so a caller must see the nulls and refuse rather than
    # filter the report away.
    journal.write_text("not json\n", encoding="utf-8")
    unreadable = report()
    assert unreadable["slot"] is None
    assert unreadable["kind"] is None
    assert unreadable["recycle_target"] is None
    assert unreadable["state"] == "interrupted"


def test_recycle_refuses_live_and_unbound_owners_as_json(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    live = recycle(project, "--json")
    assert live.returncode == 3
    payload = json.loads(live.stdout)
    assert payload["status"] == "refused"
    assert payload["refusal_class"] == "owner"
    assert "provably dead" in payload["message"]

    assert (
        create(
            project, slot="slot02", agent="codex-2", branch="codex/two", bind_owner=False
        ).returncode
        == 0
    )
    unbound = recycle(project, slot="slot02", agent="codex-2")
    assert unbound.returncode == 3
    assert "no bound owner" in unbound.stderr
    assert not journal_path(project).exists()


def test_recycle_refusals_leave_the_slot_unchanged(tmp_path: Path) -> None:
    project, repository, tree = simple_dead_slot(tmp_path)
    before = row(project)
    head = git(tree, "rev-parse", "HEAD").stdout.strip()

    def refused(result: subprocess.CompletedProcess[str], needle: str) -> None:
        assert result.returncode == 3, result.stdout + result.stderr
        assert needle.lower() in result.stderr.lower(), result.stderr
        assert row(project) == before
        assert git(tree, "rev-parse", "HEAD").stdout.strip() == head
        assert not journal_path(project).exists()

    refused(recycle(project, generation=7), "stale generation")
    refused(recycle(project, "--base", "nope=main"), "unknown checkout")
    refused(recycle(project, "--branch", "product=main"), "already has a local branch")
    (tree / "seed.txt").write_text("dirty\n")
    refused(recycle(project), "dirty")
    # An allowlisted tracked file reads as clean to finish; the clean
    # would still lose it, so recycle's own status check has to catch it.
    update_configuration(project, provisioned_allowlist=["seed.txt"])
    refused(recycle(project), "dirty")
    update_configuration(project, provisioned_allowlist=[])
    git(tree, "checkout", "--", "seed.txt")
    (tree / "untracked.txt").write_text("new work\n")
    refused(recycle(project), "untracked")
    (tree / "untracked.txt").unlink()
    (tree / "HANDOFF.log").write_text("ignored handoff\n")
    refused(recycle(project), "handoff")
    (tree / "HANDOFF.log").unlink()
    (tree.parent / "HANDOFF.md").write_text("slot-root handoff\n")
    refused(recycle(project), "handoff")
    (tree.parent / "HANDOFF.md").unlink()
    assert command(project, "hold", "slot01", "--reason", "inspect").returncode == 0
    refused(recycle(project), "held")
    assert command(project, "unhold", "slot01").returncode == 0
    home = control_directory(project) / "slot-state" / "agent" / "slot01"
    home.mkdir(parents=True)
    (home / "private").write_text("old agent state\n")
    refused(recycle(project), "state home")
    (home / "private").unlink()
    embedded = tree / "scratch" / "emb"
    embedded.mkdir(parents=True)
    subprocess.run(["git", "init", "-q", str(embedded)], check=True, capture_output=True)
    refused(recycle(project), "embedded")
    (tree / "scratch").rename(tmp_path / "scratch-aside")
    commit_local(tree, "unpushed.txt", "not pushed\n", "unpushed work")
    unpushed_head = git(tree, "rev-parse", "HEAD").stdout.strip()
    result = recycle(project)
    assert result.returncode == 3
    assert "unaccounted" in result.stderr.lower()
    assert row(project) == before
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == unpushed_head
    assert not journal_path(project).exists()


def test_recycle_refuses_a_running_or_queued_gate(tmp_path: Path) -> None:
    project, _repository, tree = simple_dead_slot(tmp_path)
    for queued in (False, True):
        env, sleeper = fake_gate_admission(
            tmp_path / ("queued" if queued else "running"), tree, queued=queued
        )
        try:
            result = recycle(project, env=env)
            assert result.returncode == 3, result.stderr
            assert "gate" in result.stderr
            assert ("queued" if queued else "running") in result.stderr
        finally:
            sleeper.kill()
            sleeper.wait()


def test_recycle_refuses_nested_worktree_validate_and_taken_agent(tmp_path: Path) -> None:
    project, repository, tree = simple_dead_slot(tmp_path)
    nested = tree / "scratch" / "nested"
    git(repository, "worktree", "add", "-b", "nested", str(nested))
    result = recycle(project)
    assert result.returncode == 3, result.stdout + result.stderr
    assert nested.is_dir()
    git(repository, "worktree", "remove", "--force", str(nested))

    assert create(project, slot="slot02", agent="muse-2", branch="muse/two").returncode == 0
    taken = recycle(project)
    assert taken.returncode == 3
    assert "already owns slot slot02" in taken.stderr

    assert create(project, slot="val01", slot_type="validate", branch=None).returncode == 0
    validate_row = row(project, "val01")
    refused = recycle(
        project,
        slot="val01",
        agent=str(validate_row["agent"]),
        to_agent="muse-3",
    )
    assert refused.returncode == 3
    assert "agent slots only" in refused.stderr


def test_recycle_refuses_an_eden_checkout(tmp_path: Path) -> None:
    from dataclasses import replace

    from wrkslots import cli as wrkslots

    project, _repository, _tree = simple_dead_slot(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    state = wrkslots._load_active(config)
    record = state.slots[0]
    eden = replace(
        record,
        checkouts=tuple(
            replace(
                item,
                vcs="eden",
                branch="eden",
                remote="eden",
                landed_ref="refs/remotes/eden/main",
                containing_remote_refs=(),
            )
            for item in record.checkouts
        ),
    )
    wrkslots._write_active_state(
        config,
        wrkslots._replace_record(state, eden),
        action="test-eden-checkout",
        slot=record.slot,
    )
    result = recycle(project)
    assert result.returncode == 3
    assert "Eden" in result.stderr


def test_recycle_refuses_a_base_that_tracks_a_kept_cache(tmp_path: Path) -> None:
    project, repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    tracked = repository / "rs" / "target"
    tracked.mkdir(parents=True)
    (tracked / "committed.txt").write_text("now tracked on main\n")
    git(repository, "add", "-f", "rs/target/committed.txt")
    git(repository, "commit", "-q", "-m", "track the cache path")
    git(repository, "push", "-q", "origin", "main")
    result = recycle(project)
    assert result.returncode == 3, result.stdout + result.stderr
    assert "collides with kept path" in result.stderr
    assert (tree / "rs" / "target" / "debug" / "artifact").exists()


def test_recycle_moves_submodules_and_archives_their_cruft(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    # Main moves the component gitlink after the slot's work landed.
    component = repository / "component"
    git(component, "checkout", "-q", "main")
    (component / "fresh.txt").write_text("fresh component\n")
    git(component, "add", "fresh.txt")
    git(component, "commit", "-q", "-m", "fresh component")
    git(component, "push", "-q", "origin", "main")
    git(repository, "add", "component")
    git(repository, "commit", "-q", "-m", "move component")
    git(repository, "push", "-q", "origin", "main")
    main = git(repository, "rev-parse", "main").stdout.strip()
    # Ignored cruft and a default cache inside the slot's submodule.
    slot_component = tree / "component"
    git_dir = Path(git(slot_component, "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip())
    (git_dir / "info" / "exclude").write_text("*.log\ntarget/\n")
    (slot_component / "run.log").write_text("component log\n")
    (slot_component / "target").mkdir()
    (slot_component / "target" / "artifact").write_bytes(b"component cache")
    # Fetching only the superproject is the ordinary case now that
    # recycle does no network.  A preflight has to predict the missing
    # submodule commit while the lane still runs, because the hooks
    # could only fetch it after the clean.
    missing = recycle(project, "--preflight", "--json")
    assert missing.returncode == 3, missing.stdout + missing.stderr
    assert "isn't in that submodule's local object store" in missing.stdout
    assert "fetch the submodules first" in missing.stdout
    assert (slot_component / "run.log").exists()
    assert not journal_path(project).exists()
    git(slot_component, "fetch", "-q", "--all")
    mark_owner_dead(project)

    done = recycle(project, "--json")

    assert done.returncode == 0, done.stderr
    payload = json.loads(done.stdout)
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
    assert (slot_component / "fresh.txt").read_text() == "fresh component\n"
    assert (slot_component / "leaf" / "leaf.txt").exists()
    assert not (slot_component / "run.log").exists()
    assert (slot_component / "target" / "artifact").read_bytes() == b"component cache"
    archives = {item["checkout"]: item for item in payload["ignored"]["archives"]}
    assert "product/component" in archives
    tar_path = Path(archives["product/component"]["archive_root"]) / archives[
        "product/component"
    ]["path"]
    with tarfile.open(tar_path) as archive:
        assert archive.getnames() == ["product/component/run.log"]


def test_recycle_refuses_a_changed_submodule_set(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    git(repository, "rm", "-q", "component")
    git(repository, "commit", "-q", "-m", "drop component")
    git(repository, "push", "-q", "origin", "main")
    mark_owner_dead(project)
    result = recycle(project)
    assert result.returncode == 3, result.stdout + result.stderr
    assert "submodule set" in result.stderr
    assert (tree / "component" / "component.txt").exists()


@pytest.mark.parametrize(
    "point",
    [
        "after-recycle-journal",
        "after-recycle-clean",
        "after-recycle-switch-one",
        "after-recycle-switch",
        "after-recycle-hooks",
        "during-recycle-submodule-update",
        "after-recycle-provisioning-snapshots",
        "after-recycle-final-record",
        "after-recycle-active-write",
    ],
)
def test_interrupted_recycle_recovers_to_the_same_result(
    tmp_path: Path, point: str
) -> None:
    project, repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    main = git(repository, "rev-parse", "main").stdout.strip()
    cache_bytes = (tree / "rs" / "target" / "debug" / "artifact").read_bytes()

    interrupted = recycle(project, env={"WRKSLOTS_TEST_INTERRUPT": point})

    assert interrupted.returncode == 86, interrupted.stderr
    assert journal_path(project).exists()
    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert not journal_path(project).exists()
    current = row(project)
    assert current["agent"] == "muse-2"
    assert current["generation"] == 2
    assert current["owner"] is None
    assert current["handoff"] is None
    assert git(tree, "symbolic-ref", "--short", "HEAD").stdout.strip() == "muse-2/slot01-g2"
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
    assert (tree / "rs" / "target" / "debug" / "artifact").read_bytes() == cache_bytes
    assert os.readlink(tree / "provisioned-link") == "seed.txt"
    assert not (tree / "run.log").exists()


def test_recycle_hook_left_running_needs_retry_authorization(tmp_path: Path) -> None:
    project, _repository, _tree, _landed = dead_slot_with_cruft(tmp_path)
    interrupted = recycle(
        project, env={"WRKSLOTS_TEST_INTERRUPT": "during-post-provision-hook"}
    )
    assert interrupted.returncode == 86, interrupted.stderr
    refused = recover(project)
    assert refused.returncode == 3
    assert "--retry-running-hook" in refused.stderr
    assert journal_path(project).exists()
    recovered = recover(project, "--retry-running-hook")
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2


def test_recycle_multiple_checkouts_with_named_bases(tmp_path: Path) -> None:
    project, repository, remote = make_project(
        tmp_path,
        post_provision_hooks=(
            'test ! -f "$WRKSLOTS_PROJECT_ROOT/hook-armed" '
            '-o "$WRKSLOTS_CHECKOUT_NAME" != first',
        ),
    )
    second_repository = project / "repo-two"
    subprocess.run(
        ["git", "clone", str(remote), str(second_repository)],
        check=True,
        capture_output=True,
        text=True,
    )
    remote_url = git(repository, "remote", "get-url", "origin").stdout.strip()
    made = command(
        project,
        "create",
        "slot01",
        "--agent",
        "codex-1",
        "--task",
        "task-slot01",
        "--purpose",
        "two checkouts",
        "--owner-pid",
        str(os.getpid()),
        "--coordinator-pid",
        str(os.getpid()),
        "--repo",
        "first=repo",
        "--remote-url",
        f"first={remote_url}",
        "--branch",
        "first=codex/first",
        "--repo",
        "second=repo-two",
        "--remote-url",
        f"second={remote_url}",
        "--branch",
        "second=codex/second",
    )
    assert made.returncode == 0, made.stderr
    first = checkout(project, name="first")
    second = checkout(project, name="second")
    for name, tree, branch in (
        ("first", first, "codex/first"),
        ("second", second, "codex/second"),
    ):
        (tree / f"{name}.txt").write_text(f"{name}\n")
        git(tree, "add", f"{name}.txt")
        git(tree, "commit", "-q", "-m", f"publish {name}")
        git(tree, "push", "-q", "-u", "origin", branch)
    git(repository, "fetch", "-q", "origin")
    git(repository, "merge", "-q", "--no-ff", "origin/codex/first", "-m", "land first")
    git(repository, "merge", "-q", "--no-ff", "origin/codex/second", "-m", "land second")
    git(repository, "push", "-q", "origin", "main")
    main = git(repository, "rev-parse", "main").stdout.strip()
    # The caller fetches first, each repository included.
    git(second, "fetch", "-q", "origin")
    mark_owner_dead(project)
    (project / "hook-armed").write_text("fail the first checkout's hook\n")

    failed = recycle(
        project,
        "--json",
        "--base",
        f"first={main}",
        "--branch",
        "first=muse-2/first-next",
        "--branch",
        "second=muse-2/second-next",
    )
    assert failed.returncode == 3, failed.stdout + failed.stderr
    assert "post-provision hook" in failed.stderr
    # Hook progress is per checkout: the failed first answers to the
    # snapshot its step journaled, while the second hasn't had a hook
    # yet and still answers to the switch.  Work left in either one
    # refuses instead of becoming provisioning output.
    (first / "late.txt").write_text("left beside the failed hook\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "checkout first changed after its provisioning was journaled" in refused.stderr
    assert "late.txt appeared" in refused.stderr, refused.stderr
    (first / "late.txt").unlink()
    (second / "late.txt").write_text("left after the switch\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "checkout second holds late.txt after the recycle switch" in refused.stderr
    assert journal_path(project).exists()
    (second / "late.txt").unlink()
    (project / "hook-armed").unlink()

    # The first hook now finishes and the run dies inside the second.
    # --retry-running-hook covers the tree the operator inspected, and
    # that tree alone: the completed first still answers to its
    # snapshot.
    interrupted = recover(
        project,
        env={
            "WRKSLOTS_TEST_INTERRUPT": "during-post-provision-hook",
            "WRKSLOTS_TEST_INTERRUPT_HIT": "2",
        },
    )
    assert interrupted.returncode == 86, interrupted.stderr
    journal = json.loads(journal_path(project).read_text())
    assert journal["hook_progress"] == 1
    assert journal["hook_failure"]["status"] == "running"
    (first / "late.txt").write_text("left in the completed checkout\n")
    refused = recover(project, "--retry-running-hook")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "checkout first changed after its provisioning was journaled" in refused.stderr
    assert "late.txt appeared" in refused.stderr, refused.stderr
    (first / "late.txt").unlink()
    done = recover(project, "--retry-running-hook")
    assert done.returncode == 0, done.stderr
    checkouts = row(project)["checkouts"]
    assert isinstance(checkouts, list)
    assert [item["branch"] for item in checkouts] == [
        "muse-2/first-next",
        "muse-2/second-next",
    ]
    for tree in (first, second):
        assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
        assert (tree / "first.txt").exists() and (tree / "second.txt").exists()
    assert row(project)["generation"] == 2


def test_recycle_clears_a_handoff_and_allows_open_commits(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_local(tree, "open.txt", "pushed, not landed\n", "open work")
    git(tree, "push", "-q", "-u", "origin", "codex/task")
    finished = command(
        project,
        "finish",
        "slot01",
        "--agent",
        "codex-1",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--validation",
        "pytest",
    )
    assert finished.returncode == 0, finished.stderr
    assert row(project)["handoff"] is not None
    mark_owner_dead(project)

    done = recycle(project, "--json")

    assert done.returncode == 0, done.stderr
    payload = json.loads(done.stdout)
    assert payload["accounting"]["open"] >= 1
    assert row(project)["handoff"] is None
    assert not (tree / "open.txt").exists()
    assert git(tree, "rev-parse", "codex/task").returncode == 0


def test_failed_recycle_hook_recovers_after_the_fix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A bare host has no derived build cache root, so clean-caches needs
    # the project's own cache glob; ~/agent_scratch must not supply it.
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    project, repository, _remote = make_project(
        tmp_path,
        cache_globs=("rs/target",),
        post_provision_hooks=(
            'test ! -f "$WRKSLOTS_PROJECT_ROOT/hook-armed"',
        ),
    )
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    mark_owner_dead(project)
    (project / "hook-armed").write_text("fail the recycle hook\n")

    refused = recycle(project)

    assert refused.returncode == 3
    assert "post-provision hook" in refused.stderr
    assert journal_path(project).exists()
    assert row(project)["generation"] == 1
    # Readers and the cache report understand the journal that's standing.
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stderr
    caches = command(project, "clean-caches", "--format", "json")
    assert caches.returncode == 0, caches.stderr
    assert [item["slot"] for item in json.loads(caches.stdout)["slots"]] == ["slot01"]
    (project / "hook-armed").unlink()
    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["agent"] == "muse-2"
    assert not journal_path(project).exists()


def test_recycle_a_flat_slot(tmp_path: Path) -> None:
    project, repository, _remote = make_project(tmp_path, layout="flat")
    ignore(repository, "*.log")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    (tree / "run.log").write_text("flat log\n")
    mark_owner_dead(project)
    done = recycle(project, "--json")
    assert done.returncode == 0, done.stderr
    assert row(project)["generation"] == 2
    assert not (tree / "run.log").exists()


def shell_identity(pid: int) -> wrkslots._AllowedShell:
    generation = wrkslots._read_process_stat(Path("/proc") / str(pid))
    assert generation is not None
    executable = os.stat(Path("/proc") / str(pid) / "exe")
    return wrkslots._AllowedShell(
        pid=pid,
        start_ticks=generation.start_ticks,
        boot_id=wrkslots._boot_id(Path("/proc")),
        executable_device=executable.st_dev,
        executable_inode=executable.st_ino,
    )


def allow_shell_flags(identity: wrkslots._AllowedShell) -> list[str]:
    return [
        "--allow-shell-pid",
        str(identity.pid),
        "--allow-shell-start-ticks",
        str(identity.start_ticks),
        "--allow-shell-boot-id",
        identity.boot_id,
        "--allow-shell-executable-device",
        str(identity.executable_device),
        "--allow-shell-executable-inode",
        str(identity.executable_inode),
    ]


def test_recycle_preflight_judges_a_live_lane_without_judging_its_death(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path, cache_globs=("rs/target",))
    ignore(repository, "*.log", "rs/target/", "scratch/")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    (tree / "run.log").write_text("old lane log\n")
    (tree / "scratch").mkdir()
    (tree / "scratch" / "notes.txt").write_text("scratch notes\n")
    cache = tree / "rs" / "target" / "debug"
    cache.mkdir(parents=True)
    (cache / "artifact").write_bytes(b"warm cache")
    before = row(project)
    # Pytest is the live owner, and a sleeper sits in the tree as well, so
    # this proves both skipped checks rather than only owner death.
    sleeper = subprocess.Popen(["sleep", "3600"], cwd=tree)
    try:
        done = recycle(project, "--preflight", "--json")

        assert done.returncode == 0, done.stderr
        payload = json.loads(done.stdout)
        assert payload["status"] == "preflight"
        assert payload["dry_run"] is True
        assert payload["preflight"] is True
        assert payload["owner_state"] == "live"
        assert payload["skipped_checks"] == ["owner-death", "slot-use"]
        repo = payload["checkouts"][0]["repositories"][0]
        assert repo["clean_list"] == [
            {"path": "run.log", "directory": False},
            {"path": "scratch", "directory": True},
        ]
        assert repo["clean_files"] == [
            {
                "path": "run.log",
                "kind": "file",
                "bytes": len(b"old lane log\n"),
                "sha256": hashlib.sha256(b"old lane log\n").hexdigest(),
            },
            {"path": "scratch", "kind": "directory", "bytes": 0, "sha256": None},
            {
                "path": "scratch/notes.txt",
                "kind": "file",
                "bytes": len(b"scratch notes\n"),
                "sha256": hashlib.sha256(b"scratch notes\n").hexdigest(),
            },
        ]
        assert row(project) == before
        assert not journal_path(project).exists()
        assert not (control_directory(project) / "wrkslots-salvage").exists()
        assert git(tree, "branch", "--list", "muse-2/slot01-g2").stdout.strip() == ""
        assert (tree / "run.log").exists()

        human = recycle(project, "--preflight")
        assert human.returncode == 0, human.stderr
        lines = human.stdout.splitlines()
        assert lines[0].startswith("preflight: would recycle slot=slot01 ")
        assert "    clean product/run.log" in lines
        assert "    clean product/scratch/" in lines
        assert lines[-1] == (
            "preflight: owner death and slot use were not judged; no archive, "
            "journal, branch or row was written"
        )

        # A dry run still wants a dead owner, which is why preflight exists.
        dry = recycle(project, "--dry-run", "--json")
        assert dry.returncode == 3
        assert json.loads(dry.stdout)["refusal_class"] == "owner"

        # Everything else is judged now, while the lane can still be saved.
        (tree / "seed.txt").write_text("dirty\n")
        dirty = recycle(project, "--preflight")
        assert dirty.returncode == 3
        assert "dirty" in dirty.stderr
        git(tree, "checkout", "--", "seed.txt")

        env, gate = fake_gate_admission(tmp_path / "gated", tree)
        try:
            gated = recycle(project, "--preflight", env=env)
            assert gated.returncode == 3, gated.stderr
            assert "has a gate running" in gated.stderr
        finally:
            gate.kill()
            gate.wait()

        assert command(project, "hold", "slot01", "--reason", "inspect").returncode == 0
        held = recycle(project, "--preflight")
        assert held.returncode == 3
        assert "held" in held.stderr
        assert command(project, "unhold", "slot01").returncode == 0
        assert not journal_path(project).exists()
    finally:
        sleeper.kill()
        sleeper.wait()


def test_recycle_shell_and_preflight_flags_refuse_exactly(tmp_path: Path) -> None:
    combined = recycle(tmp_path, "--preflight", "--dry-run")
    assert combined.returncode == 3
    assert (
        "--preflight and --dry-run cannot be combined; --preflight already "
        "changes nothing" in combined.stderr
    )
    partial = recycle(tmp_path, "--allow-shell-pid", "123")
    assert partial.returncode == 3
    assert (
        "the --allow-shell-* flags name one pane shell and must be given "
        "together: --allow-shell-pid, --allow-shell-start-ticks, "
        "--allow-shell-boot-id, --allow-shell-executable-device and "
        "--allow-shell-executable-inode" in partial.stderr
    )
    identity = shell_identity(os.getpid())
    for changed in (
        dataclasses.replace(identity, pid=0),
        dataclasses.replace(identity, pid=2147483648),
        dataclasses.replace(identity, start_ticks=0),
        dataclasses.replace(identity, executable_device=0),
        dataclasses.replace(identity, executable_inode=-1),
        dataclasses.replace(identity, boot_id=identity.boot_id.upper()),
        dataclasses.replace(identity, boot_id="not-a-uuid"),
    ):
        invalid = recycle(tmp_path, *allow_shell_flags(changed))
        assert invalid.returncode == 3, changed
        assert (
            "--allow-shell-* does not name one process generation: pid, start "
            "ticks, executable device and inode must be positive and the boot "
            "id a canonical UUID" in invalid.stderr
        ), invalid.stderr


@pytest.mark.parametrize(
    "case,needle",
    [
        ("new-untracked", "untracked.txt appeared"),
        ("new-inside-scratch", "scratch/new.txt appeared"),
        ("appended-log", "run.log changed"),
        ("dirty-tracked", "seed.txt"),
        ("new-empty-dir", "empty appeared"),
        ("disappeared", "run.log disappeared"),
    ],
)
def test_recycle_recovery_refuses_a_tree_that_changed_after_admission(
    tmp_path: Path, case: str, needle: str
) -> None:
    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    interrupted = recycle(project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"})
    assert interrupted.returncode == 86, interrupted.stderr
    journal = json.loads(journal_path(project).read_text())
    assert journal["phase"] == "prepared"
    assert journal["allowed_shell"] is None
    receipt = journal["clean_manifest"]
    assert set(receipt) == {"archive_root", "path", "bytes", "sha256", "count"}
    manifest_path = Path(receipt["archive_root"]) / receipt["path"]
    assert manifest_path.name == "recycle-clean-manifest.json"
    assert manifest_path.parent.parts[-4:] == ("wrkslots-salvage", "testhost", "slot01", "1")
    manifest = json.loads(manifest_path.read_text())
    assert manifest["schema"] == 1
    assert manifest["kind"] == "wrkslots-recycle-clean-manifest"
    assert manifest["machine"] == "testhost"
    assert manifest["slot"] == "slot01"
    assert manifest["generation"] == 1
    assert [item["name"] for item in manifest["repositories"]] == ["product"]
    assert receipt["count"] == len(manifest["repositories"][0]["files"])
    assert receipt["bytes"] == manifest_path.stat().st_size
    assert receipt["sha256"] == hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    cache_bytes = (tree / "rs" / "target" / "debug" / "artifact").read_bytes()

    def undo() -> None:
        raise AssertionError(case)

    if case == "new-untracked":
        (tree / "untracked.txt").write_text("new work\n")
        undo = lambda: (tree / "untracked.txt").unlink()
    elif case == "new-inside-scratch":
        # The collapsed list still says scratch/; only the expanded
        # records can see this one.
        (tree / "scratch" / "new.txt").write_text("hidden by the collapse\n")
        undo = lambda: (tree / "scratch" / "new.txt").unlink()
    elif case == "appended-log":
        with (tree / "run.log").open("a") as handle:
            handle.write("a tail no tar holds\n")
        def undo() -> None:
            (tree / "run.log").write_text("old lane log\n")
    elif case == "dirty-tracked":
        (tree / "seed.txt").write_text("dirty after admission\n")
        def undo() -> None:
            git(tree, "checkout", "--", "seed.txt")
    elif case == "new-empty-dir":
        (tree / "empty").mkdir()
        undo = lambda: (tree / "empty").rmdir()
    else:
        (tree / "run.log").unlink()

        def undo() -> None:
            (tree / "run.log").write_text("old lane log\n")

    refused = recover(project)

    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "checkout product changed after recycle admission:" in refused.stderr
    assert needle in refused.stderr, refused.stderr
    assert "the recycle journal is preserved and nothing was cleaned by this run" in refused.stderr
    assert "run 'wrkslots recover'" in refused.stderr
    assert journal_path(project).exists()
    assert (tree / "scratch" / "notes.txt").read_text() == "scratch notes\n"
    assert (tree / "rs" / "target" / "debug" / "artifact").read_bytes() == cache_bytes
    assert row(project)["generation"] == 1

    undo()
    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2
    assert not (tree / "run.log").exists()


def exclude(tree: Path, *names: str) -> None:
    git_dir = Path(
        git(tree, "rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()
    )
    (git_dir / "info" / "exclude").write_text("".join(f"{name}\n" for name in names))


def test_recycle_partial_clean_recovers_as_a_subset_and_still_refuses_new_work(
    tmp_path: Path,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    component = tree / "component"
    leaf = component / "leaf"
    for repo in (tree, component, leaf):
        exclude(repo, "*.log")
        (repo / "run.log").write_text(f"{repo.name} log\n")
    mark_owner_dead(project)

    interrupted = recycle(
        project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-clean-one"}
    )

    # The deepest repository was cleaned and the others weren't, which is
    # the state equality would strand forever.
    assert interrupted.returncode == 86, interrupted.stderr
    assert json.loads(journal_path(project).read_text())["phase"] == "cleaning"
    assert not (leaf / "run.log").exists()
    assert (component / "run.log").exists()
    assert (tree / "run.log").exists()
    # Readers understand the cleaning journal that's standing.
    assert command(project, "status", "--format", "json").returncode == 0
    diagnosed = command(project, "doctor", "--format", "json")
    assert json.loads(diagnosed.stdout) is not None
    assert "unknown recycle phase" not in diagnosed.stdout + diagnosed.stderr
    classified = command(
        project, "classify-create-journals", "--all-kinds", "--format", "json"
    )
    assert "unknown recycle phase" not in classified.stdout + classified.stderr

    (component / "late.log").write_text("appeared during the clean\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "late.log appeared" in refused.stderr
    assert (component / "run.log").exists()
    assert journal_path(project).exists()

    (component / "late.log").unlink()
    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2
    assert not (component / "run.log").exists()
    assert not (tree / "run.log").exists()
    assert (leaf / "leaf.txt").exists()


def test_recycle_recovery_rechecks_live_processes_and_gates(tmp_path: Path) -> None:
    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    interrupted = recycle(project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"})
    assert interrupted.returncode == 86, interrupted.stderr

    sleeper = subprocess.Popen(["sleep", "3600"], cwd=tree)
    try:
        refused = recover(project)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert f"live process {sleeper.pid}" in refused.stderr
        assert (tree / "run.log").exists()
        assert journal_path(project).exists()
    finally:
        sleeper.kill()
        sleeper.wait()

    env, gate = fake_gate_admission(tmp_path / "gated", tree, queued=True)
    try:
        refused = recover(project, env=env)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert (
            f"slot slot01 has a gate queued (pid {gate.pid}); the recycle journal "
            "is preserved and nothing was cleaned by this run. remedy: wait for "
            "the gate to finish, then run 'wrkslots recover'" in refused.stderr
        )
        assert (tree / "run.log").exists()
    finally:
        gate.kill()
        gate.wait()

    # The dead ticket no longer counts, and recovery finishes.
    recovered = recover(project, env=env)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2


def test_strict_gate_tickets_deferred_recorded_cwd_and_malformed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import cli as wrkslots

    slot = tmp_path / "slot"
    slot.mkdir()
    admission = tmp_path / "tickets"
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(admission))
    # A missing directory is no gate at all.
    wrkslots._assert_no_gate_in_slot("slot01", slot)

    elsewhere = subprocess.Popen(["sleep", "3600"], cwd=tmp_path)
    try:
        deferred = admission / "deferred"
        deferred.mkdir(parents=True)
        ticket = deferred / "1.json"
        # The waiter isn't in the slot now; its recorded directory is, and
        # a deferred gate will build there soon.
        ticket.write_text(
            json.dumps({"pid": elsewhere.pid, "cwd": str(slot / "product")})
        )
        with pytest.raises(wrkslots.Refusal, match="has a gate deferred"):
            wrkslots._assert_no_gate_in_slot("slot01", slot)
        # An execute-time refusal doesn't claim nothing changed.
        with pytest.raises(wrkslots.Refusal, match="journal is preserved"):
            wrkslots._assert_no_gate_in_slot("slot01", slot, context="execute")

        for broken in (
            "not json",
            json.dumps(["a list"]),
            json.dumps({"pid": "12"}),
            json.dumps({"pid": 0}),
            json.dumps({"pid": elsewhere.pid, "cwd": 12}),
        ):
            ticket.write_text(broken)
            with pytest.raises(
                wrkslots.Refusal, match="a gate admission ticket cannot be read"
            ) as caught:
                wrkslots._assert_no_gate_in_slot("slot01", slot)
            assert caught.value.refusal_class == "busy"

        # A live pid with no recorded directory and an unreadable live one
        # is indeterminate rather than absent.
        proc = tmp_path / "proc"
        (proc / str(elsewhere.pid)).mkdir(parents=True)
        ticket.write_text(json.dumps({"pid": elsewhere.pid}))
        with pytest.raises(wrkslots.Refusal, match="cannot be read"):
            wrkslots._assert_no_gate_in_slot("slot01", slot, proc_root=proc)
        # A recorded directory is trusted when the live one can't be read.
        ticket.write_text(json.dumps({"pid": elsewhere.pid, "cwd": str(tmp_path)}))
        wrkslots._assert_no_gate_in_slot("slot01", slot, proc_root=proc)
    finally:
        elsewhere.kill()
        elsewhere.wait()
    # A dead ticket is ignored.
    wrkslots._assert_no_gate_in_slot("slot01", slot)


def test_lsof_exemptions_keep_every_other_user(tmp_path: Path) -> None:
    """The trap: suppressing the lowest PID used to hide everyone behind it."""

    from wrkslots import cli as wrkslots

    bash = subprocess.Popen(["/bin/bash"], cwd=tmp_path, stdin=subprocess.PIPE)
    try:
        shell = shell_identity(bash.pid)
        stranger = bash.pid + 100_000

        def evidence(text: str) -> wrkslots._LsofUseDiagnostic:
            parsed, malformed = wrkslots._parse_lsof_use_diagnostic(text)
            assert parsed is not None and not malformed
            return parsed

        def select(
            text: str,
            *,
            ancestry: set[int] | None = None,
            allowed_shell: wrkslots._AllowedShell | None = None,
        ) -> wrkslots._LsofUseDiagnostic | None:
            return wrkslots._lsof_evidence_after_exemptions(
                evidence(text),
                malformed=False,
                ancestry=ancestry or set(),
                allowed_shell=allowed_shell,
                before_lsof={(bash.pid, shell.start_ticks)},
                proc_root=Path("/proc"),
            )

        # An exempt ancestor with the lowest PID, a stranger behind it.
        chosen = select(
            "p10\ncbash\nfcwd\nn/slot\n"
            f"p{stranger}\ncsleep\nfcwd\nn/slot/product\n",
            ancestry={10},
        )
        assert chosen is not None and chosen.pid == stranger

        # The recorded shell's working directory alone isn't a use, and a
        # stranger behind that exemption still is.
        shell_only = f"p{bash.pid}\ncbash\nfcwd\nn/slot\n"
        assert select(shell_only, allowed_shell=shell) is None
        chosen = select(
            shell_only + f"p{stranger}\ncsleep\nfcwd\nn/slot/product\n",
            allowed_shell=shell,
        )
        assert chosen is not None and chosen.pid == stranger

        # Any other descriptor of the shell itself is a use, and the
        # refusal names that record rather than its working directory.
        for descriptor in ("rtd", "txt", "mem", "3r"):
            chosen = select(
                shell_only + f"f{descriptor}\nn/slot/product/run.log\n",
                allowed_shell=shell,
            )
            assert chosen is not None and chosen.pid == bash.pid
            assert chosen.descriptor_excerpt == json.dumps(descriptor)

        # A generation that no longer proves exact gets no exemption.
        stale = dataclasses.replace(shell, start_ticks=shell.start_ticks + 1)
        chosen = select(shell_only, allowed_shell=stale)
        assert chosen is not None and chosen.pid == bash.pid

        # A malformed stream exempts nothing.
        parsed, malformed = wrkslots._parse_lsof_use_diagnostic(
            shell_only + "forged\n"
        )
        assert parsed is not None and malformed
        assert (
            wrkslots._lsof_evidence_after_exemptions(
                parsed,
                malformed=True,
                ancestry={bash.pid},
                allowed_shell=shell,
                before_lsof={(bash.pid, shell.start_ticks)},
                proc_root=Path("/proc"),
            )
            is parsed
        )

        # The parser's selected diagnostic is still the lowest PID's first
        # record, so ordinary callers see what they always saw.
        lowest = evidence(
            f"p{stranger}\ncsleep\nfcwd\nn/slot\np10\ncbash\nfcwd\nn/slot\n"
        )
        assert lowest.pid == 10
        assert len(lowest.all_records) == 2
    finally:
        bash.kill()
        bash.wait()


def test_census_mount_exemption_is_one_shell_generation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import cli as wrkslots

    slot = tmp_path / "slot"
    slot.mkdir()
    proc = tmp_path / "proc"
    boot = proc / "sys" / "kernel" / "random"
    boot.mkdir(parents=True)
    boot_id = "251ab866-8ed1-4b5a-a670-c29f051d7b9a"
    (boot / "boot_id").write_text(boot_id + "\n")
    bash = os.stat("/bin/bash")

    def fake_process(pid: int, start: int, *, shell: bool = False) -> None:
        pid_dir = proc / str(pid)
        (pid_dir / "ns").mkdir(parents=True)
        uid = os.getuid()
        (pid_dir / "status").write_text(f"Uid:\t{uid}\t{uid}\t{uid}\t{uid}\n")
        fields = ["S", "1", *(["0"] * 17), str(start)]
        (pid_dir / "stat").write_text(f"{pid} (bash) {' '.join(fields)}\n")
        # A boxed shell's mount namespace names its slot.
        (pid_dir / "mountinfo").write_text(
            f"36 1 0:36 / {slot} rw - tmpfs tmpfs rw\n"
        )
        (pid_dir / "ns" / "mnt").symlink_to(f"mnt:[{pid}]")
        if shell:
            (pid_dir / "exe").symlink_to("/bin/bash")

    shell_pid = 10_000_000
    fake_process(shell_pid, 4242, shell=True)
    allowed = wrkslots._AllowedShell(
        shell_pid, 4242, boot_id, bash.st_dev, bash.st_ino
    )
    if not (Path("/usr/bin/lsof").is_file() or Path("/usr/sbin/lsof").is_file()):
        pytest.skip("needs lsof")
    # A two-argument stub, as the census suites already install: the new
    # keywords never reach it.
    monkeypatch.setattr(
        wrkslots, "_lsof_slot_use", lambda _lsof, _slot: (None, False, 1)
    )

    wrkslots._assert_slot_unused(
        slot, host_wide=True, allowed_shell=allowed, proc_root=proc
    )

    # The same mount table in another process still refuses, and so does
    # the shell's once its generation no longer proves exact.
    fake_process(shell_pid + 1, 4243)
    with pytest.raises(wrkslots.Refusal, match=f"process {shell_pid + 1} uses slot"):
        wrkslots._assert_slot_unused(
            slot, host_wide=True, allowed_shell=allowed, proc_root=proc
        )
    shutil.rmtree(proc / str(shell_pid + 1))
    stale = wrkslots._AllowedShell(shell_pid, 4243, boot_id, bash.st_dev, bash.st_ino)
    with pytest.raises(wrkslots.Refusal, match=f"process {shell_pid} uses slot"):
        wrkslots._assert_slot_unused(
            slot, host_wide=True, allowed_shell=stale, proc_root=proc
        )

    # A supplied census can't be combined with the host-wide requirement.
    with pytest.raises(wrkslots.StateError, match="host-wide"):
        wrkslots._assert_slot_unused(
            slot,
            host_wide=True,
            census=wrkslots._ProcessPathCensus((), ()),
            proc_root=proc,
        )


def test_recycle_with_the_real_census_and_a_pane_shell(tmp_path: Path) -> None:
    """The ordinary replace: the harness died and its pane shell didn't.

    No census stub anywhere here. A real bash sits with its working
    directory in the slot, a stranger behind it still refuses, and the
    recorded generation alone lets admission and execute both pass.
    """

    project, _repository, tree = simple_dead_slot(tmp_path)
    (tree / "run.log").write_text("old lane log\n")
    bash = subprocess.Popen(["/bin/bash"], cwd=tree, stdin=subprocess.PIPE)
    try:
        identity = shell_identity(bash.pid)

        stale = dataclasses.replace(identity, start_ticks=identity.start_ticks + 1)
        refused = recycle(project, *allow_shell_flags(stale), real_census=True)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert (
            f"the allowed pane shell (pid {bash.pid}) is not the live shell "
            "generation the caller recorded; state: REFUSED -- nothing "
            "changed. remedy: capture the pane shell identity again, then "
            "rerun recycle" in refused.stderr
        )
        assert not journal_path(project).exists()

        stranger = subprocess.Popen(["sleep", "3600"], cwd=tree)
        try:
            refused = recycle(
                project, *allow_shell_flags(identity), real_census=True
            )
            assert refused.returncode == 3, refused.stdout + refused.stderr
            assert f"live process {stranger.pid}" in refused.stderr, refused.stderr
            assert (tree / "run.log").exists()
            assert not journal_path(project).exists()
        finally:
            stranger.kill()
            stranger.wait()

        interrupted = recycle(
            project,
            *allow_shell_flags(identity),
            real_census=True,
            env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"},
        )
        assert interrupted.returncode == 86, interrupted.stderr
        journal = json.loads(journal_path(project).read_text())
        assert journal["allowed_shell"] == identity.to_obj()

        # Recovery needs no flag: execute reads the shell from the journal
        # and censuses the host again with the same exemption.
        recovered = recover(project, real_census=True)
        assert recovered.returncode == 0, recovered.stderr
        assert row(project)["generation"] == 2
        assert not (tree / "run.log").exists()
        assert bash.poll() is None
    finally:
        bash.kill()
        bash.wait()


def test_recycle_never_overwrites_a_standing_finish_journal(tmp_path: Path) -> None:
    project, repository, tree = simple_dead_slot(tmp_path)
    assert create(project, slot="victim", agent="worker-b", branch="worker/other").returncode == 0
    assert finish(project, "victim", agent="worker-b").returncode == 0
    mark_owner_dead(project, slot="victim")
    set_liveness(project, "dead")
    interrupted = command(
        project,
        "remove",
        "victim",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-finish-journal"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    # The singleton, whose actor is dead and whose slot isn't the target:
    # exactly the journal a slot-local mutation may step past, and recycle
    # writes that same path itself, so stepping past it would overwrite
    # and then clear it.
    journal = journal_path(project)
    before = journal.read_bytes()
    assert json.loads(before)["kind"] == "finish"
    (tree / "run.log").write_text("old lane log\n")

    refused = recycle(project)

    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert journal.read_bytes() == before
    assert row(project)["generation"] == 1
    assert (tree / "run.log").exists()
    assert repository.is_dir()


def test_recycle_refuses_beside_a_validation_seal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _repository, tree = simple_dead_slot(tmp_path)
    prepare_dead_validate_slots(project, ("val01",))
    stub_validate_batch_censuses(monkeypatch)
    interrupt_validate_batch(project, monkeypatch, "after-finish-journal", ("val01",))
    (tree / "run.log").write_text("old lane log\n")

    refused = recycle(project)

    # Busy rather than interrupted, because this test process is the live
    # batch actor; either way no recycle starts beside a seal.
    assert refused.returncode in (3, 75), refused.stdout + refused.stderr
    assert "validation-batch seal" in refused.stderr, refused.stderr
    assert row(project)["generation"] == 1
    assert (tree / "run.log").exists()


def test_clean_list_decodes_quoted_paths_and_refuses_what_it_cant_record(
    tmp_path: Path,
) -> None:
    from wrkslots import cli as wrkslots

    tree = tmp_path / "repo"
    tree.mkdir()
    git(tree, "init", "-q")
    git(tree, "config", "user.email", "wrkslots@example.invalid")
    git(tree, "config", "user.name", "Wrkslots Test")
    (tree / ".gitignore").write_text("*.log\nscratch/\nkept/\n")
    (tree / "seed.txt").write_text("seed\n")
    git(tree, "add", ".")
    git(tree, "commit", "-q", "-m", "seed")
    (tree / "ünïcode.log").write_text("unicode\n")
    (tree / "scratch" / "sub").mkdir(parents=True)
    (tree / "scratch" / "sub" / "deep.txt").write_text("deep\n")
    (tree / "empty").mkdir()
    (tree / "kept").mkdir()
    (tree / "kept" / "artifact").write_bytes(b"cache")
    (tree / "link.log").symlink_to("seed.txt")

    entries, files = wrkslots._recycle_clean_list(
        wrkslots._GitVcs(), "product", tree, ["kept"], []
    )

    assert [(item.path, item.directory) for item in entries] == [
        ("empty", True),
        ("link.log", False),
        ("scratch", True),
        ("ünïcode.log", False),
    ]
    by_path = {item.path: item for item in files}
    assert by_path["link.log"].kind == "symlink"
    assert by_path["link.log"].size == len(b"seed.txt")
    assert by_path["link.log"].sha256 == hashlib.sha256(b"seed.txt").hexdigest()
    assert by_path["scratch/sub/deep.txt"].kind == "file"
    assert by_path["empty"].kind == "directory"
    assert "kept/artifact" not in by_path

    # Inside a listed directory, where the walk rather than Git meets it.
    os.mkfifo(tree / "scratch" / "pipe")
    with pytest.raises(wrkslots.Refusal, match="not a directory, regular file or"):
        wrkslots._recycle_clean_list(wrkslots._GitVcs(), "product", tree, ["kept"], [])
    (tree / "scratch" / "pipe").unlink()
    bad = os.fsdecode(os.fsencode(tree) + b"/bad\xff.log")
    Path(bad).write_text("bad name\n")
    with pytest.raises(wrkslots.Refusal, match="not valid UTF-8"):
        wrkslots._recycle_clean_list(wrkslots._GitVcs(), "product", tree, ["kept"], [])


def test_recycle_admission_reconciles_the_clean_list_with_the_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A file arriving between the ignored inventory and the clean list refuses.

    The clean-list seam is where the window ends, so each case writes
    its change there: a late ignored file, an appended archived log
    and a vanished archived file.  Without reconciliation the first
    would join the journaled delete set unarchived, and execute's
    recheck would approve it because the manifest records it.
    """

    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)
    original = wrkslots._recycle_clean_list
    pending: list[object] = []

    def racing(*args: object, **kwargs: object) -> object:
        if pending:
            change = pending.pop()
            assert callable(change)
            change()
        return original(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_recycle_clean_list", racing)

    def run() -> tuple[int, str]:
        code = wrkslots.main(
            [
                "--project-root",
                str(project),
                "recycle",
                "slot01",
                "--agent",
                "codex-1",
                "--to-agent",
                "muse-2",
                "--task",
                "task-next",
                "--purpose",
                "the next lane's work",
                "--expected-generation",
                "1",
                "--coordinator-authorized",
                "--coordinator-pid",
                str(os.getpid()),
            ]
        )
        captured = capsys.readouterr()
        return code, captured.out + captured.err

    cases = [
        (lambda: (tree / "late.log").write_text("late\n"), "late.log appeared"),
        (
            lambda: (tree / "run.log").write_text("old lane log\nmore\n"),
            "run.log changed",
        ),
        (lambda: (tree / "run.log").unlink(), "run.log disappeared"),
    ]
    for change, needle in cases:
        pending.append(change)
        code, output = run()
        assert code == 3, output
        assert needle in output, output
        assert "the clean list and the ignored-files archive don't agree" in output
        assert not journal_path(project).exists()
        assert row(project)["generation"] == 1
        # Restore admission's tree for the next case.
        (tree / "late.log").unlink(missing_ok=True)
        (tree / "run.log").write_text("old lane log\n")

    code, output = run()
    assert code == 0, output
    assert row(project)["generation"] == 2
    assert not (tree / "run.log").exists()


def test_clean_reconciliation_accepts_provisioned_and_empty_trees(
    tmp_path: Path,
) -> None:
    """Provisioned output and empty directories explain their records.

    Coverage by a provisioned directory isn't enough on its own, so a
    file dropped inside one after provisioning recorded it refuses as
    a changed provisioned path.
    """

    tree = tmp_path / "tree"
    (tree / "vendor").mkdir(parents=True)
    (tree / "vendor" / "lib.txt").write_text("provisioned\n")
    (tree / "empty" / "nested").mkdir(parents=True)
    entry = wrkslots._describe_provisioned(tree, "vendor")
    checkout = wrkslots.Checkout(
        name="product",
        path="product",
        repository="repo",
        branch="codex/task",
        start_point="0" * 40,
        remote="origin",
        remote_url_sha256="0" * 64,
        landed_ref="refs/remotes/origin/main",
        head="0" * 40,
        provisioned=(entry,),
    )
    digest = hashlib.sha256(b"provisioned\n").hexdigest()
    files = (
        wrkslots._RecycleCleanFile("empty", "directory", 0, None),
        wrkslots._RecycleCleanFile("empty/nested", "directory", 0, None),
        wrkslots._RecycleCleanFile("vendor", "directory", 0, None),
        wrkslots._RecycleCleanFile("vendor/lib.txt", "file", 12, digest),
    )
    wrkslots._reconcile_recycle_clean_list(checkout, tree, "product", "", (), files)

    (tree / "vendor" / "late.txt").write_text("late\n")
    late = hashlib.sha256(b"late\n").hexdigest()
    with pytest.raises(wrkslots.Refusal, match="provisioned path changed"):
        wrkslots._reconcile_recycle_clean_list(
            checkout,
            tree,
            "product",
            "",
            (),
            (*files, wrkslots._RecycleCleanFile("vendor/late.txt", "file", 5, late)),
        )


def test_recycle_recovery_judges_the_switched_tree(tmp_path: Path) -> None:
    """Work left after the switch isn't snapshotted as provisioning.

    The crash lands after the switch and before any hook, which is
    exactly when the expected tree is exact.  An untracked file, an
    ignored file, an empty directory and a tracked change each refuse
    with the journal kept, and the clean tree then recovers.
    """

    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    cache_bytes = (tree / "rs" / "target" / "debug" / "artifact").read_bytes()
    interrupted = recycle(project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-switch"})
    assert interrupted.returncode == 86, interrupted.stderr
    assert json.loads(journal_path(project).read_text())["phase"] == "switched"

    cases = [
        ("untracked.txt", "holds untracked.txt after the recycle switch"),
        ("late.log", "holds late.log after the recycle switch"),
    ]
    for name, needle in cases:
        (tree / name).write_text("left after the crash\n")
        refused = recover(project)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert needle in refused.stderr, refused.stderr
        assert "recovery won't snapshot work it didn't provision" in refused.stderr
        assert journal_path(project).exists()
        assert row(project)["generation"] == 1
        (tree / name).unlink()

    (tree / "empty").mkdir()
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "holds empty after the recycle switch" in refused.stderr
    (tree / "empty").rmdir()

    (tree / "seed.txt").write_text("dirty after the switch\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "has a tracked change after the recycle switch" in refused.stderr
    git(tree, "checkout", "--", "seed.txt")

    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2
    assert (tree / "rs" / "target" / "debug" / "artifact").read_bytes() == cache_bytes
    assert os.readlink(tree / "provisioned-link") == "seed.txt"


def test_recycle_recovery_judges_the_tree_the_hooks_left(tmp_path: Path) -> None:
    """A hook moves the judgement to its snapshot; it doesn't erase it.

    The crash lands after every hook completed, when no inspection
    flag is needed and the old pass checked gitlinks alone.  Work that
    arrives now refuses by path whatever status calls it, and so does
    an edit to what the hook itself made.
    """

    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    interrupted = recycle(project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-hooks"})
    assert interrupted.returncode == 86, interrupted.stderr
    journal = json.loads(journal_path(project).read_text())
    assert journal["hook_progress"] == 1 and journal["hook_failure"] is None
    assert [item["checkout"] for item in journal["provisioning_snapshots"]] == ["product"]

    for name, needle in (
        ("late.txt", "late.txt appeared"),
        ("late.log", "late.log appeared"),
        ("scratch/late.txt", "scratch appeared"),
    ):
        (tree / name).parent.mkdir(exist_ok=True)
        (tree / name).write_text("left after the hooks\n")
        refused = recover(project)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert "changed after its provisioning was journaled" in refused.stderr
        assert needle in refused.stderr, refused.stderr
        assert journal_path(project).exists() and row(project)["generation"] == 1
        (tree / name).unlink()
    shutil.rmtree(tree / "scratch", ignore_errors=True)

    (tree / "empty").mkdir()
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "empty appeared" in refused.stderr, refused.stderr
    (tree / "empty").rmdir()

    (tree / "seed.txt").write_text("dirty after the hooks\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "seed.txt has a tracked change" in refused.stderr, refused.stderr
    git(tree, "checkout", "--", "seed.txt")

    # The hook's own symlink, repointed: a kept path, so it refuses
    # there rather than waiting for the snapshot to name it.
    (tree / "provisioned-link").unlink()
    (tree / "provisioned-link").symlink_to("task.txt")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "provisioned symlink provisioned-link" in refused.stderr, refused.stderr
    (tree / "provisioned-link").unlink()
    (tree / "provisioned-link").symlink_to("seed.txt")

    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2


def test_a_failed_hook_retries_only_the_tree_it_left(tmp_path: Path) -> None:
    """The failed step journals its tree, so its automatic retry is safe.

    Nobody inspects a failed hook before recovery reruns it.  A file
    that arrived in between, and an edit to the hook's own output,
    therefore each refuse instead of becoming provisioning output.
    """

    project, repository, _remote = make_project(
        tmp_path,
        post_provision_hooks=(
            "printf 'hook output\\n' > hook-output.txt; "
            'test ! -f "$WRKSLOTS_PROJECT_ROOT/hook-armed"',
        ),
    )
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    mark_owner_dead(project)
    (project / "hook-armed").write_text("fail the recycle hook\n")
    refused = recycle(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    journal = json.loads(journal_path(project).read_text())
    assert journal["hook_failure"]["status"] == "failed"
    assert [item["checkout"] for item in journal["provisioning_snapshots"]] == ["product"]
    (project / "hook-armed").unlink()

    (tree / "late.txt").write_text("left beside the failed hook\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "late.txt appeared" in refused.stderr, refused.stderr
    assert journal_path(project).exists() and row(project)["generation"] == 1
    (tree / "late.txt").unlink()

    (tree / "hook-output.txt").write_text("edited by somebody else\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "hook-output.txt changed" in refused.stderr, refused.stderr
    (tree / "hook-output.txt").write_text("hook output\n")

    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2
    assert (tree / "hook-output.txt").read_text() == "hook output\n"


def test_a_hook_tracked_change_recovers_once_the_operator_restores_it(
    tmp_path: Path,
) -> None:
    """Final verification's remedy has to be a path recovery accepts.

    A hook rewriting a tracked file used to strand the slot: the
    refresh journaled the change, final verification refused it and
    said to fix the tree, and recovery then refused the fix as a
    lost tracked change, with no abort or override.  Recycle still
    never resets the change itself -- a plain recovery refuses it
    again -- but the operator's restore is exactly the clean state
    provisioning may publish, so recovery takes it while every
    other part of the snapshot still refuses.
    """

    project, _repository, tree = dead_slot_with_dirty_hook(tmp_path)
    refused = recycle(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "is not clean after recycling" in refused.stderr, refused.stderr
    remedy = refused.stderr
    assert journal_path(project).exists() and row(project)["generation"] == 1
    assert (tree / "seed.txt").read_text() == "rewritten by the hook\n"

    # Nothing was reset for the operator, in recovery either.
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "is not clean after recycling" in refused.stderr, refused.stderr
    assert (tree / "seed.txt").read_text() == "rewritten by the hook\n"

    git(tree, "checkout", "--", "seed.txt")
    # The restored file doesn't waive the rest of the snapshot.
    (tree / "late.txt").write_text("left beside the fix\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "late.txt appeared" in refused.stderr, refused.stderr
    assert journal_path(project).exists() and row(project)["generation"] == 1
    (tree / "late.txt").unlink()

    # The hook stays armed: its step finished, so recovery doesn't
    # rerun it over the operator's fix.
    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stdout + recovered.stderr
    assert row(project)["generation"] == 2
    assert not journal_path(project).exists()
    assert (tree / "seed.txt").read_text() == "seed\n"
    assert "restore the tracked change" in remedy, remedy


def test_a_crash_during_the_final_submodule_update_resumes(tmp_path: Path) -> None:
    """The final update is a journaled step, like a hook.

    The hook parks the component at its old commit, so the update
    after the hooks really moves it.  The crash lands with that
    move done and its snapshot not yet written, which used to leave
    recovery refusing wrkslots' own work and asking the operator to
    restore a submodule head by hand.  The journal now names the
    checkout whose update was running, recovery reruns the update
    and snapshots its result, and work that arrives in the window
    still refuses by path.
    """

    project, _repository, tree, old, fresh = dead_slot_with_moved_submodule(tmp_path)
    interrupted = recycle(
        project, env={"WRKSLOTS_TEST_INTERRUPT": "during-recycle-submodule-update"}
    )
    assert interrupted.returncode == 86, interrupted.stdout + interrupted.stderr
    journal = json.loads(journal_path(project).read_text())
    assert journal["submodule_update_running"] == "product"
    assert journal["hook_failure"] is None
    # The snapshot still holds the tree the update started from,
    # while Git already moved the component to its gitlink.
    (snapshot,) = journal["provisioning_snapshots"]
    heads = {item["relative"]: item["head"] for item in snapshot["repositories"]}
    assert heads["component"] == old
    assert git(tree / "component", "rev-parse", "HEAD").stdout.strip() == fresh

    (tree / "component" / "late.txt").write_text("left during the update\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "component/late.txt appeared" in refused.stderr, refused.stderr
    assert journal_path(project).exists() and row(project)["generation"] == 1
    (tree / "component" / "late.txt").unlink()

    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stdout + recovered.stderr
    assert row(project)["generation"] == 2
    assert not journal_path(project).exists()
    assert git(tree / "component", "rev-parse", "HEAD").stdout.strip() == fresh
    assert (tree / "component" / "fresh.txt").read_text() == "fresh component\n"
    assert (tree / "component" / "hook-output.txt").read_text() == "hook output\n"
    assert (tree / "component" / "leaf" / "leaf.txt").exists()


def test_a_no_hook_recycle_journals_its_update_snapshot(tmp_path: Path) -> None:
    """With no hooks, the update's own snapshot is the first one.

    The validator used to know snapshots only where a hook step or
    the finished provisioning left them, so this journal -- one
    running update, one snapshot -- is the shape it has to accept.
    """

    project, _repository, _tree = simple_dead_slot(tmp_path)
    interrupted = recycle(
        project, env={"WRKSLOTS_TEST_INTERRUPT": "during-recycle-submodule-update"}
    )
    assert interrupted.returncode == 86, interrupted.stdout + interrupted.stderr
    journal = json.loads(journal_path(project).read_text())
    assert journal["post_provision_hooks"] == []
    assert journal["submodule_update_running"] == "product"
    assert [item["checkout"] for item in journal["provisioning_snapshots"]] == ["product"]
    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stdout + recovered.stderr
    assert row(project)["generation"] == 2


@pytest.mark.parametrize(
    "point", ["after-recycle-final-record", "after-recycle-active-write"]
)
def test_the_final_row_publishes_only_its_journaled_tree(tmp_path: Path, point: str) -> None:
    """Final verification compares the snapshot, durable ACTIVE included.

    Untracked lines used to be dropped here, and a recovery that found
    ACTIVE already durable cleared the journal without any final
    check at all.
    """

    project, _repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    interrupted = recycle(project, env={"WRKSLOTS_TEST_INTERRUPT": point})
    assert interrupted.returncode == 86, interrupted.stderr
    generation = 2 if point.endswith("active-write") else 1
    assert row(project)["generation"] == generation

    (tree / "late.txt").write_text("left after provisioning finished\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "late.txt appeared" in refused.stderr, refused.stderr
    assert journal_path(project).exists()
    assert row(project)["generation"] == generation
    (tree / "late.txt").unlink()

    (tree / "seed.txt").write_text("dirty at the end\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "seed.txt has a tracked change" in refused.stderr, refused.stderr
    git(tree, "checkout", "--", "seed.txt")

    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert not journal_path(project).exists()
    assert row(project)["generation"] == 2


def test_an_unpopulated_gitlink_refuses_after_active_lands(tmp_path: Path) -> None:
    """Every stage means the durable one too, gitlinks included."""

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    git(tree / "component", "submodule", "deinit", "-q", "-f", "leaf")
    update_configuration(project, post_provision_hooks=[])
    mark_owner_dead(project)
    interrupted = recycle(
        project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-active-write"}
    )
    assert interrupted.returncode == 86, interrupted.stderr
    assert row(project)["generation"] == 2
    leaf = tree / "component" / "leaf"
    (leaf / "hidden.txt").write_text("invisible to status\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "submodule product/component/leaf is unpopulated" in refused.stderr
    assert journal_path(project).exists()
    (leaf / "hidden.txt").unlink()
    assert recover(project).returncode == 0
    assert not journal_path(project).exists()


def test_admission_proves_the_shared_pinned_commit_local(tmp_path: Path) -> None:
    """An unpopulated gitlink's base commit refuses before the clean.

    Sharing is what would populate it, out of the source checkout's
    module repository, so that's the store admission checks.  The
    preflight hears it while the tree is untouched, and fetching the
    commit there is the whole fix.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    ignore(repository, "*.log")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    git(tree, "submodule", "deinit", "-q", "-f", "component")
    # Sharing arrives with the recycle, so the slot holds no shared
    # worktree registration for the deinit to strand.
    update_configuration(project, share_submodules=True)
    assert not any((tree / "component").iterdir())
    (tree / "run.log").write_text("old lane log\n")

    # A new component commit the source module never fetched, pinned
    # by the base through the index alone.
    component_source = tmp_path / "component-source"
    pinned = commit_local(component_source, "newer.txt", "newer\n", "newer component")
    git(component_source, "push", "-q", "origin", "main")
    git(repository, "update-index", "--cacheinfo", f"160000,{pinned},component")
    git(repository, "commit", "-q", "-m", "pin the newer component")
    git(repository, "push", "-q", "origin", "main")
    git(tree, "fetch", "-q", "origin", "main")
    mark_owner_dead(project)

    for extra in (("--preflight",), ()):
        refused = recycle(project, *extra)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert f"sharing product/component needs submodule commit {pinned}" in refused.stderr
        assert "nothing changed" in refused.stderr
        assert not journal_path(project).exists()
        assert (tree / "run.log").exists()
        assert git(tree, "symbolic-ref", "--short", "HEAD").stdout.strip() == "codex/task"

    git(repository / "component", "fetch", "-q", "origin")
    done = recycle(project)
    assert done.returncode == 0, done.stdout + done.stderr
    assert row(project)["generation"] == 2
    assert git(tree / "component", "rev-parse", "HEAD").stdout.strip() == pinned
    assert (tree / "component" / "newer.txt").exists()


def test_recycle_refuses_contents_in_an_unpopulated_gitlink(tmp_path: Path) -> None:
    """Status and a clean can't see inside an unpopulated submodule.

    Admission refuses contents the old lane left there, and recovery
    refuses contents left after the switch, before the hooks populate
    the submodule again.
    """

    project, repository, _remote = make_project(tmp_path)
    add_recursive_submodules(tmp_path, project, repository)
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    component = tree / "component"
    git(component, "submodule", "deinit", "-q", "-f", "leaf")
    leaf = component / "leaf"
    assert not any(leaf.iterdir())
    (leaf / "hidden.txt").write_text("invisible to status\n")
    assert git(component, "status", "--porcelain").stdout.strip() == ""

    refused = recycle(project, "--preflight")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "submodule product/component/leaf is unpopulated" in refused.stderr
    assert "leaf/hidden.txt" in refused.stderr
    assert not journal_path(project).exists()
    (leaf / "hidden.txt").unlink()
    mark_owner_dead(project)

    interrupted = recycle(
        project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-switch"}
    )
    assert interrupted.returncode == 86, interrupted.stderr
    (leaf / "hidden.txt").write_text("left after the crash\n")
    refused = recover(project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "submodule product/component/leaf is unpopulated" in refused.stderr
    assert journal_path(project).exists()
    assert row(project)["generation"] == 1
    (leaf / "hidden.txt").unlink()

    recovered = recover(project)
    assert recovered.returncode == 0, recovered.stderr
    assert row(project)["generation"] == 2
    assert (leaf / "leaf.txt").exists()


def test_recycle_an_image_slot_on_a_fake_host_and_refuse_it_unmounted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The real image test's logic on a host with no safe backend.

    Only the mount table and the load-time remount are fake, following
    the fake-host image lifecycle: the table decides whether the image
    is mounted, and everything recycle judges after that is the real
    slot, cache and checkout.  An absent mount refuses first, then the
    same slot recycles once the table shows its image there.
    """

    from wrkslots import slotimage

    project, repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    main = git(repository, "rev-parse", "main").stdout.strip()
    directory = control_directory(project) / "slot-images" / "agent" / "slot01"
    directory.mkdir(parents=True)
    image = slotimage.SlotImage(
        directory=directory,
        slot="slot01",
        slot_type="agent",
        location=tree.parent,
        ceiling_bytes=1024,
        state_ceiling_bytes=512,
        backend="fuse",
        created_at="2026-01-01T00:00:00+00:00",
        phase="ready",
    )
    image.slot_image.write_bytes(b"s" * 1024)
    image.state_image.write_bytes(b"t" * 512)
    image.state_mount.mkdir()
    slotimage._write_record(image)
    table: list[slotimage.MountEntry] = []
    monkeypatch.setattr(slotimage, "verification_table", lambda: list(table))
    monkeypatch.setattr(slotimage, "mount_table", lambda: list(table))
    monkeypatch.setattr(
        slotimage,
        "ensure_all_mounted",
        lambda _control, **_kwargs: ([], ["agent/slot01: fake mount failure"]),
    )
    # The census isn't stubbed: this test runs in the gate's private
    # namespace, where the real host census sees only the shard, and
    # the sleeper below is what proves it ran.

    def run() -> tuple[int, str]:
        return recycle_in_process(project, capsys)

    code, output = run()
    assert code == 3, output
    assert "is not mounted at" in output, output
    assert "unmounted image's mount point" in output
    assert not journal_path(project).exists()
    assert (tree / "run.log").exists()

    table.append(
        slotimage.MountEntry(
            image.location, "fuse.ext4", str(image.slot_image), device="0:42"
        )
    )
    # The load registers the slot's own mount, so the real census reads
    # that line as storage while another device at the same path is
    # use.  A sleeper in the tree then proves the census itself ran,
    # rather than a stub answering for it.
    wrkslots._load_config(str(project), "testhost")
    assert (image.location, "0:42") in wrkslots._OWNED_REPRESENTATION_MOUNTS
    def line(device: str) -> str:
        return (
            f"1 2 {device} / {image.location} rw shared:1 "
            f"- fuse.ext4 {image.slot_image} rw"
        )

    assert wrkslots._mountinfo_uses_slot(line("0:42"), image.location, "test") == ()
    assert wrkslots._mountinfo_uses_slot(line("0:43"), image.location, "test") == (
        f"mount={image.location}",
    )
    sleeper = subprocess.Popen(["sleep", "3600"], cwd=tree)
    try:
        code, output = run()
        assert code == 3, output
        assert f"live process {sleeper.pid} uses slot" in output, output
        assert not journal_path(project).exists()
        assert (tree / "run.log").exists()
    finally:
        sleeper.kill()
        sleeper.wait()
    code, output = run()
    assert code == 0, output
    assert row(project)["generation"] == 2
    assert (tree / "rs" / "target" / "debug" / "artifact").exists()
    assert not (tree / "run.log").exists()
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
    assert slotimage.load(control_directory(project), "agent", "slot01") == image


@pytest.mark.ordinary_environment
def test_recycle_a_real_image_slot_and_refuse_it_unmounted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, request: pytest.FixtureRequest
) -> None:
    """Production slots are kernel images, so recycle runs on a real one.

    Root mounts are the owner's opt-in, and the gate can't grant it:
    the ordinary-environment shard is where a kernel mount could run
    at all, but ``WRKSLOTS_ALLOW_ROOT_TESTS=1`` is still the operator's
    to set, so this skips by name until somebody runs it on purpose.
    The fake-host test above is what the gate proves on every run --
    the same logic, the same mount-aware census, a fake table alone.

    Here the backend is the kernel one production uses, the census is
    the host's own, and the slot, its image and its cache stay exactly
    where they were, under the new generation.  While the image is
    unmounted and can't be remounted, recycle refuses rather than
    judging the bare mount point, where Git would resolve to the
    enclosing repository.
    """

    from wrkslots import slotimage

    from wrkslots.tests.test_lifecycle import TEST_ALLOW_IMAGE_FIXTURES, _require_root_mounts

    _require_root_mounts()
    try:
        slotimage.resolve_backend("kernel")
    except slotimage.ImageError as exc:
        pytest.skip(f"real image recycle coverage lost: no kernel image backend: {exc}")
    monkeypatch.setenv("WRKSLOTS_IMAGE_BACKEND", "kernel")
    monkeypatch.setenv("WRKSLOTS_INIT_REPRESENTATION", "image")
    monkeypatch.setenv(TEST_ALLOW_IMAGE_FIXTURES, "1")
    project, repository, _remote = make_project(
        tmp_path,
        cache_globs=("rs/target",),
        post_provision_hooks=("ln -sfn seed.txt provisioned-link",),
    )
    ignore(repository, "*.log", "rs/target/", "provisioned-link", "scratch/")

    def destroy_images() -> None:
        control = control_directory(project)
        if slotimage.images_root(control).exists():
            for leftover in slotimage.all_images(control):
                slotimage.destroy(leftover, allow_content=True)

    request.addfinalizer(destroy_images)
    made = create(project)
    assert made.returncode == 0, made.stderr
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    main = git(repository, "rev-parse", "main").stdout.strip()
    (tree / "run.log").write_text("old lane log\n")
    cache = tree / "rs" / "target" / "debug"
    cache.mkdir(parents=True)
    (cache / "artifact").write_bytes(b"warm cache" * 64)
    mark_owner_dead(project)
    image = slotimage.load(control_directory(project), "agent", "slot01")
    assert image is not None and image.backend == "kernel"
    assert slotimage.is_mounted(image.slot_image, image.location)
    image_identity = (image.slot_image.stat().st_dev, image.slot_image.stat().st_ino)

    # The host census, unstubbed, on the mounted image: a sleeper in
    # the tree refuses, which also proves the slot's own mount line
    # isn't what it counted.
    sleeper = subprocess.Popen(["sleep", "3600"], cwd=tree)
    try:
        refused = recycle(project, real_census=True)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert f"live process {sleeper.pid} uses slot" in refused.stderr, refused.stderr
        assert not journal_path(project).exists()
    finally:
        sleeper.kill()
        sleeper.wait()

    # Unmounted, with the image file moved aside so the load-time
    # remount can't put it back.
    slotimage.unmount(image.slot_image, image.location)
    assert not slotimage.is_mounted(image.slot_image, image.location)
    hidden = image.slot_image.with_suffix(".hidden")
    image.slot_image.rename(hidden)
    try:
        refused = recycle(project, real_census=True)
    finally:
        hidden.rename(image.slot_image)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "is not mounted at" in refused.stderr, refused.stderr
    assert "unmounted image's mount point" in refused.stderr
    assert not journal_path(project).exists()
    assert row(project)["generation"] == 1

    # The next load remounts it, and the recycle keeps the warm cache
    # in the same image under the new agent.
    done = recycle(project, "--json", real_census=True)
    assert done.returncode == 0, done.stderr
    assert json.loads(done.stdout)["generation"] == 2
    assert slotimage.is_mounted(image.slot_image, image.location)
    assert (image.slot_image.stat().st_dev, image.slot_image.stat().st_ino) == image_identity
    assert (cache / "artifact").read_bytes() == b"warm cache" * 64
    assert not (tree / "run.log").exists()
    assert os.readlink(tree / "provisioned-link") == "seed.txt"
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
    assert row(project)["agent"] == "muse-2"


def test_recycle_refuses_an_unmounted_worktrees_image(tmp_path: Path) -> None:
    """A project image that's down leaves bare mount points, not slots.

    Neither a preflight nor the real run judges anything there, and a
    clean never writes under the mount.
    """

    project, _repository, tree = simple_dead_slot(tmp_path)
    (tree / "run.log").write_text("old lane log\n")
    update_configuration(
        project,
        worktrees_image={
            "path": "worktrees.img",
            "size_bytes": 2147483648,
            "machines": ["testhost"],
        },
    )
    for extra in (("--preflight",), ()):
        refused = recycle(project, *extra)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert "cannot recycle a slot: worktrees image is" in refused.stderr
        assert "never written onto the host" in refused.stderr
    assert not journal_path(project).exists()
    assert row(project)["generation"] == 1
    assert (tree / "run.log").exists()


def test_recycle_a_mounted_worktrees_image_on_a_fake_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The mounted branch of a project image, which only refusal covered.

    A real btrfs image needs root, so it's the owner's opt-in like the
    kernel slot image; the gate proves the logic a mounted image
    reaches, with the mount state faked and nothing else.  The census
    is the shard's own, and the sleeper is what proves it ran.
    """

    from wrkslots import worktreesimage

    project, repository, tree, _landed = dead_slot_with_cruft(tmp_path)
    main = git(repository, "rev-parse", "main").stdout.strip()
    update_configuration(
        project,
        worktrees_image={
            "path": "worktrees.img",
            "size_bytes": 2147483648,
            "machines": ["testhost"],
        },
    )
    (project / "worktrees.img").write_bytes(b"i" * 1024)
    monkeypatch.setattr(worktreesimage, "ensure_image_mounted", lambda *_a: None)
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *_a: None)
    monkeypatch.setattr(
        worktreesimage, "current_state", lambda *_a: worktreesimage.MOUNTED
    )
    assert wrkslots._load_config(str(project), "testhost").worktrees_image_state == "mounted"
    capsys.readouterr()

    sleeper = subprocess.Popen(["sleep", "3600"], cwd=tree)
    try:
        code, output = recycle_in_process(project, capsys)
        assert code == 3, output
        assert f"live process {sleeper.pid} uses slot" in output, output
        assert not journal_path(project).exists()
    finally:
        sleeper.kill()
        sleeper.wait()

    code, output = recycle_in_process(project, capsys)
    assert code == 0, output
    assert row(project)["generation"] == 2
    assert row(project)["agent"] == "muse-2"
    assert not (tree / "run.log").exists()
    assert (tree / "rs" / "target" / "debug" / "artifact").exists()
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
