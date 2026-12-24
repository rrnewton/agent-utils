"""The content-keyed host cache of validation adapter executables (#2340).

A temporary Git repository stands in for the workspace: crate ``b`` (the package built)
depends on crate ``a``, has a dev-only dependency on crate ``c``, and its build reads
``py/extra.txt`` from outside every crate, as wrkvizd embeds files from ``py/wrkviz/``. A fake
build writes the executable plus the dep-info and build-script output Cargo would.
"""

from __future__ import annotations

import errno
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from collections.abc import Iterator
from pathlib import Path

import pytest

from tests import adapter_cache
from tests.adapter_cache import Spec

# adapter_cache puts scripts/ on the path, where the stamping machinery lives.
import build_stamped  # noqa: E402


def _git(repo: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)


def _commit(repo: Path, message: str = "change") -> None:
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", message)


def _head(repo: Path) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), "rev-parse", "HEAD"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()


def _fields(binary: Path) -> dict[str, str]:
    stamp = binary.with_name(binary.name + ".provenance")
    return dict(line.split("=", 1) for line in stamp.read_text().splitlines())


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    files = {
        "rs/Cargo.toml": "[workspace]\n",
        "rs/Cargo.lock": "# lock\n",
        "rs/a/Cargo.toml": "[package]\nname = 'a'\n",
        "rs/a/src/lib.rs": "pub fn a() {}\n",
        "rs/b/Cargo.toml": "[package]\nname = 'b'\n",
        "rs/b/src/main.rs": "fn main() {}\n",
        "rs/c/Cargo.toml": "[package]\nname = 'c'\n",
        "rs/c/src/lib.rs": "pub fn c() {}\n",
        "rs/build-stamp/inputs.tsv": (
            "b\tb\trs/b rs/a rs/build-stamp py/extra.txt rs/Cargo.toml rs/Cargo.lock\n"
        ),
        "py/extra.txt": "embedded\n",
        ".gitignore": "rs/target/\n",
    }
    for name, text in files.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_text(text)
    _git(root, "init", "-q")
    _git(root, "config", "user.email", "test@example.invalid")
    _git(root, "config", "user.name", "test")
    _commit(root, "initial")
    return root


def _metadata(repo: Path) -> dict[str, object]:
    def package(name: str, source: str | None = None) -> dict[str, object]:
        return {"id": f"{name}-id", "name": name, "source": source,
                "manifest_path": str(repo / "rs" / name / "Cargo.toml")}

    return {
        "packages": [package("a"), package("b"), package("c"),
                     package("serde", "registry+https://example.invalid")],
        "resolve": {"nodes": [
            {"id": "b-id", "deps": [
                {"pkg": "a-id", "dep_kinds": [{"kind": None}]},
                {"pkg": "c-id", "dep_kinds": [{"kind": "dev"}]},
                {"pkg": "serde-id", "dep_kinds": [{"kind": None}]},
            ]},
            {"id": "a-id", "deps": []},
            {"id": "c-id", "deps": []},
            {"id": "serde-id", "deps": []},
        ]},
    }


@pytest.fixture(autouse=True)
def _isolated(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Iterator[None]:
    monkeypatch.setattr(adapter_cache, "cargo_metadata", _metadata)
    monkeypatch.setattr(adapter_cache, "toolchain", lambda repo: "rustc 1.0\ncargo 1.0\n")
    admission = tmp_path / "admission"
    for folder in ("queue", "runs", "deferred"):
        (admission / folder).mkdir(parents=True)
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(admission))
    monkeypatch.setattr(adapter_cache, "EVENTS", [])
    yield


class FakeBuild:
    """Writes ``b`` (bytes vary per build) with the dep-info and build output Cargo would."""

    def __init__(self, repo: Path) -> None:
        self.repo = repo
        self.target = repo / "rs" / "target" / "validation-adapters" / "b"
        self.count = 0

    def __call__(self) -> dict[str, Path]:
        self.count += 1
        release = self.target / "release"
        release.mkdir(parents=True, exist_ok=True)
        executable = release / "b"
        executable.write_text(f"#!/bin/sh\necho build {self.count}\n")
        executable.chmod(0o755)
        deps = [self.repo / "rs/b/src/main.rs", self.repo / "rs/a/src/lib.rs",
                self.repo / "py/extra.txt", Path("/outside/registry/serde/lib.rs"),
                self.target / "release/build/b-1/out/generated.rs"]
        (release / "b.d").write_text(f"{executable}: " + " ".join(map(str, deps)) + "\n")
        output = release / "build" / "b-1" / "output"
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text("cargo:rerun-if-changed=build.rs\ncargo:rerun-if-env-changed=MY_FLAG\n")
        return {"b": executable}


def _spec(**env: str) -> Spec:
    return Spec(name="b", packages=("b",), binaries=("b",),
                cargo_args=("build", "--release", "--locked", "-p", "b"), env=env)


def _stamped_spec(**env: str) -> Spec:
    return Spec(name="b", packages=("b",), binaries=("b",),
                cargo_args=("build", "--release", "--locked", "-p", "b"), env=env,
                stamp_package="b")


def _fetch(repo: Path, root: Path, build: FakeBuild, spec: Spec | None = None) -> dict[str, Path]:
    return adapter_cache.fetch_or_build(spec or _spec(), build, build.target, repo=repo, root=root)


def _entries(root: Path) -> list[Path]:
    return sorted(path for path in (root / "b").iterdir() if path.is_dir())


def test_a_clean_tree_hit_runs_no_build(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    built = _fetch(repo, root, build)
    assert build.count == 1 and built["b"].parent == build.target / "release"
    [entry] = _entries(root)
    hit = _fetch(repo, root, build)
    assert build.count == 1
    # The hit is the build's own path in this worktree, never the entry in the host cache.
    assert hit["b"] == built["b"] == build.target / "release" / "b"
    assert hit["b"].read_text() == (entry / "b").read_text()
    assert not os.access(entry / "b", os.W_OK)
    assert adapter_cache.EVENTS[-1].startswith("b hit ")
    assert "cache " in adapter_cache.summary() and "b hit" in adapter_cache.summary()


class WalkingBuild(FakeBuild):
    """An executable that finds ``py/extra.txt`` by walking up from its own path, as wrkslotsd
    finds ``py/wrkslots/__main__.py``; ``embed`` also writes the build worktree's path into it,
    as ``env!("CARGO_MANIFEST_DIR")`` does in wrkvizd."""

    def __init__(self, repo: Path, *, embed: bool = False) -> None:
        super().__init__(repo)
        self.embed = embed

    def __call__(self) -> dict[str, Path]:
        built = super().__call__()
        lines = [
            "#!/bin/sh",
            'd=$(dirname "$0")',
            'while [ "$d" != / ]; do',
            '  [ -f "$d/py/extra.txt" ] && { echo "$d"; exit 0; }',
            '  d=$(dirname "$d")',
            "done",
            "exit 1",
        ]
        if self.embed:
            lines.insert(1, f"# built in {self.repo.resolve()}")
        built["b"].write_text("\n".join(lines) + "\n")
        return built


def _clone(repo: Path, tmp_path: Path, name: str) -> Path:
    other = tmp_path / name
    subprocess.run(["git", "clone", "-q", str(repo), str(other)], check=True, capture_output=True)
    return other


def _found_from(executable: Path) -> Path:
    result = subprocess.run([str(executable)], check=True, capture_output=True, text=True)
    return Path(result.stdout.strip())


def test_a_hit_runs_where_a_build_would_so_self_located_files_resolve(
    repo: Path, tmp_path: Path,
) -> None:
    root, build = tmp_path / "cache", WalkingBuild(repo)
    _fetch(repo, root, build)
    shutil.rmtree(build.target)  # a fresh worktree at the same commit has no target yet
    hit = _fetch(repo, root, build)
    assert build.count == 1 and adapter_cache.EVENTS[-1].startswith("b hit ")
    assert hit["b"] == build.target / "release" / "b"
    assert build.target in hit["b"].parents and os.access(hit["b"], os.X_OK)
    assert _found_from(hit["b"]) == repo


def test_a_hit_in_another_worktree_runs_from_that_worktree(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", WalkingBuild(repo)
    _fetch(repo, root, build)
    other = _clone(repo, tmp_path, "other")
    other_build = WalkingBuild(other)
    hit = _fetch(other, root, other_build)
    assert build.count == 1 and other_build.count == 0  # the same inputs: one build serves both
    assert hit["b"] == other_build.target / "release" / "b"
    assert _found_from(hit["b"]) == other


def test_an_executable_holding_its_worktree_path_is_reused_only_there(
    repo: Path, tmp_path: Path,
) -> None:
    root, build = tmp_path / "cache", WalkingBuild(repo, embed=True)
    _fetch(repo, root, build)
    assert '"b"' in (root / "b" / "index.json").read_text()  # learned as worktree-bound
    other = _clone(repo, tmp_path, "other")
    other_build = WalkingBuild(other, embed=True)
    _fetch(other, root, other_build)
    assert other_build.count == 1  # Cargo would rebuild it there, so the cache does too
    assert len(_entries(root)) == 2
    _fetch(repo, root, build)
    _fetch(other, root, other_build)
    assert build.count == 1 and other_build.count == 1


class StampedBuild(FakeBuild):
    """A build script declaring B_SOURCE_COMMIT: provenance from the environment only."""

    def __call__(self) -> dict[str, Path]:
        built = super().__call__()
        output = self.target / "release/build/b-1/output"
        output.write_text("cargo:rerun-if-env-changed=B_SOURCE_COMMIT\n")
        return built


def test_an_unrelated_commit_reuses_the_executable_but_a_named_commit_does_not(
    repo: Path, tmp_path: Path,
) -> None:
    root, build = tmp_path / "cache", StampedBuild(repo)
    built = _fetch(repo, root, build, _stamped_spec())
    first_head = _head(repo)
    assert _fields(built["b"])["git_head"] == first_head
    assert _fields(built["b"])["dirty"] == "0"
    [entry] = _entries(root)
    # The entry carries no stamp at all. One stored there would name the
    # commit that happened to build the bytes, which is exactly the
    # commit the next checkout must not inherit.
    assert not (entry / "b.provenance").exists()
    assert "stamp" not in (entry / "manifest.json").read_text()
    (repo / "unrelated.txt").write_text("no input of b\n")
    _commit(repo, "unrelated")
    hit = _fetch(repo, root, build, _stamped_spec())
    # HEAD isn't a build input any more: the commit lives in the stamp beside the
    # executable, so identical inputs are the same executable (#3199).
    assert build.count == 1
    assert hit["b"].read_bytes() == (entry / "b").read_bytes()
    # Same bytes, new commit. The key came from this HEAD's own Git
    # objects, so restamping the arrival is honest rather than hopeful.
    assert _head(repo) != first_head
    assert _fields(hit["b"])["git_head"] == _head(repo)
    assert _fields(hit["b"])["dirty"] == "0"
    assert _fields(hit["b"])["binary_sha256"] == hashlib.sha256(
        hit["b"].read_bytes()
    ).hexdigest()
    _fetch(repo, root, build, _spec(B_SOURCE_COMMIT="1" * 40))
    assert build.count == 2  # a commit the build itself named really is compiled in


def test_a_dirty_or_uncached_build_is_stamped_before_it_returns(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    (repo / "rs/a/src/lib.rs").write_text("pub fn dirty() {}\n")
    built = _fetch(repo, root, build, _stamped_spec())
    # No key, so nothing is published, and the binary Cargo just built
    # here still names this checkout and admits the tree was dirty.
    assert build.count == 1 and not list(root.glob("b/*/manifest.json"))
    assert _fields(built["b"])["git_head"] == _head(repo)
    assert _fields(built["b"])["dirty"] == "1"
    (repo / "rs/a/src/lib.rs").write_text("pub fn a() {}\n")
    monkeypatch.setattr(adapter_cache, "ROOT", None)
    uncached = adapter_cache.fetch_or_build(_stamped_spec(), build, build.target, repo=repo)
    assert build.count == 2
    assert _fields(uncached["b"])["dirty"] == "0"
    assert _fields(uncached["b"])["binary_sha256"] == hashlib.sha256(
        uncached["b"].read_bytes()
    ).hexdigest()


def test_a_tree_that_moved_during_an_arrival_refuses_instead_of_rebuilding(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    built = _fetch(repo, root, build, _stamped_spec())
    real_place = adapter_cache._place

    def place_then_edit(
        spec: Spec, entry: Path, target_dir: Path,
    ) -> tuple[dict[str, Path], dict[str, str]] | None:
        placed = real_place(spec, entry, target_dir)
        (repo / "rs/b/src/main.rs").write_text("fn main() { /* raced */ }\n")
        return placed

    monkeypatch.setattr(adapter_cache, "_place", place_then_edit)
    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        _fetch(repo, root, build, _stamped_spec())
    # The cache didn't fail here, the proof did, so nothing quietly
    # rebuilt over the race and no older stamp survived it.
    assert build.count == 1
    assert not built["b"].with_name("b.provenance").exists()

    def racing() -> dict[str, Path]:
        made = build()
        (repo / "rs/a/src/lib.rs").write_text("pub fn raced() {}\n")
        return made

    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        adapter_cache.fetch_or_build(_stamped_spec(), racing, build.target, repo=repo, root=root)
    assert not built["b"].with_name("b.provenance").exists()


def test_bytes_that_no_longer_hash_as_recorded_are_not_stamped(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    built = _fetch(repo, root, build, _stamped_spec())
    real_place = adapter_cache._place

    def place_then_tamper(
        spec: Spec, entry: Path, target_dir: Path,
    ) -> tuple[dict[str, Path], dict[str, str]] | None:
        placed = real_place(spec, entry, target_dir)
        assert placed is not None
        placed[0]["b"].write_text("#!/bin/sh\necho tampered\n")
        return placed

    monkeypatch.setattr(adapter_cache, "_place", place_then_tamper)
    with pytest.raises(build_stamped.Refusal, match="doesn't hash as recorded"):
        _fetch(repo, root, build, _stamped_spec())
    assert build.count == 1
    assert not built["b"].with_name("b.provenance").exists()


def test_a_checkout_without_a_head_gets_no_stamp_and_loses_the_stale_one(
    tmp_path: Path,
) -> None:
    bare = tmp_path / "bare"
    (bare / "rs/build-stamp").mkdir(parents=True)
    (bare / "rs/build-stamp/inputs.tsv").write_text(
        "b\tb\trs/b rs/build-stamp rs/Cargo.toml rs/Cargo.lock\n"
    )
    (bare / "rs/b/src").mkdir(parents=True)
    (bare / "rs/b/src/main.rs").write_text("fn main() {}\n")
    _git(bare, "init", "-q")
    build = FakeBuild(bare)
    stale = build.target / "release/b.provenance"
    stale.parent.mkdir(parents=True)
    stale.write_text("a stamp from some other checkout\n")
    built = _fetch(bare, tmp_path / "cache", build, _stamped_spec())
    assert built["b"].is_file() and not stale.exists()


def test_the_worktree_path_scan_is_conservative(repo: Path, tmp_path: Path) -> None:
    holder, plain = tmp_path / "holder", tmp_path / "plain"
    holder.write_bytes(b"\0" * (1 << 20) + os.fsencode(str(repo.resolve())) + b"/rs/x\0")
    plain.write_bytes(b"\0" * (1 << 20) + b"/some/other/path\0")
    assert adapter_cache._embeds_worktree(holder, repo)
    assert not adapter_cache._embeds_worktree(plain, repo)
    # A path split across the scan's 1 MiB read blocks is still found.
    split = tmp_path / "split"
    needle = os.fsencode(str(repo.resolve()))
    split.write_bytes(b"\0" * ((1 << 20) - len(needle) // 2) + needle + b"\0")
    assert adapter_cache._embeds_worktree(split, repo)
    # What it cannot read counts as bound to its worktree, never as shareable.
    assert adapter_cache._embeds_worktree(tmp_path / "missing", repo)
    assert adapter_cache._embeds_worktree(tmp_path, repo)  # a directory: unreadable as a file


def test_a_hit_replaces_a_different_file_at_the_place(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    built = _fetch(repo, root, build)
    [entry] = _entries(root)
    built["b"].write_text("#!/bin/sh\necho stale\n")
    hit = _fetch(repo, root, build)
    assert build.count == 1 and hit["b"] == built["b"]
    assert hit["b"].read_text() == (entry / "b").read_text()
    assert not [path for path in hit["b"].parent.iterdir() if path.name.startswith(".b.")]


def test_an_entry_without_a_place_is_rebuilt(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    [entry] = _entries(root)
    manifest = json.loads((entry / "manifest.json").read_text())
    manifest["paths"] = {"b": "../../escape/b"}
    (entry / "manifest.json").write_text(json.dumps(manifest))
    built = _fetch(repo, root, build)
    assert build.count == 2 and built["b"] == build.target / "release" / "b"
    assert not (build.target.parent / "escape").exists()


def test_a_build_outside_its_target_is_not_published(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    adapter_cache.fetch_or_build(_spec(), build, repo / "rs" / "target" / "elsewhere",
                                 repo=repo, root=root)
    assert build.count == 1 and not list(root.glob("b/*/manifest.json"))
    assert "not published" in adapter_cache.EVENTS[-1]


def test_the_build_learns_extra_inputs_and_declared_env(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    index = (root / "b" / "index.json").read_text()
    assert '"py/extra.txt"' in index and '"MY_FLAG"' in index
    # Inside a crate, inside the target, or outside the repository: not an extra input.
    assert "main.rs" not in index and "generated.rs" not in index and "outside" not in index


@pytest.mark.parametrize("path", ["rs/a/src/lib.rs", "rs/b/src/main.rs", "rs/Cargo.lock"])
def test_a_crate_or_lock_change_misses(repo: Path, tmp_path: Path, path: str) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    (repo / path).write_text("changed\n")
    _commit(repo)
    _fetch(repo, root, build)
    assert build.count == 2
    assert len(_entries(root)) == 2


def test_an_extra_input_change_misses(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    (repo / "py/extra.txt").write_text("a different page\n")
    _commit(repo)
    _fetch(repo, root, build)
    assert build.count == 2


def test_a_declared_env_change_misses(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build, _spec(MY_FLAG="1"))
    _fetch(repo, root, build, _spec(MY_FLAG="1"))
    assert build.count == 1
    _fetch(repo, root, build, _spec(MY_FLAG="2"))
    assert build.count == 2


def test_a_dev_only_dependency_or_unrelated_change_still_hits(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    (repo / "rs/c/src/lib.rs").write_text("pub fn c2() {}\n")
    (repo / "README.md").write_text("docs\n")
    _commit(repo)
    _fetch(repo, root, build)
    assert build.count == 1


@pytest.mark.parametrize("edit", ["modified", "untracked", "extra"])
def test_a_dirty_tree_builds_and_publishes_nothing(
    repo: Path, tmp_path: Path, edit: str,
) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)  # learns py/extra.txt as an extra input
    [published] = _entries(root)
    if edit == "modified":
        (repo / "rs/a/src/lib.rs").write_text("pub fn dirty() {}\n")
    elif edit == "untracked":
        (repo / "rs/b/src/new.rs").write_text("// new\n")
    else:
        (repo / "py/extra.txt").write_text("uncommitted\n")
    _fetch(repo, root, build)
    _fetch(repo, root, build)
    assert build.count == 3
    assert _entries(root) == [published]
    assert "uncommitted inputs, no key" in adapter_cache.EVENTS[-1]


def test_an_incomplete_entry_is_never_used(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    [entry] = _entries(root)
    (entry / "manifest.json").unlink()
    _fetch(repo, root, build)
    assert build.count == 2
    assert (entry / "manifest.json").is_file()  # replaced by a complete entry


def test_an_altered_executable_is_never_run(repo: Path, tmp_path: Path) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    _fetch(repo, root, build)
    [entry] = _entries(root)
    (entry / "b").chmod(0o755)
    (entry / "b").write_text("#!/bin/sh\necho tampered\n")
    ticket = Path(os.environ["GATE_ADMISSION_DIR"]) / "runs" / "1-ticket.json"
    ticket.write_text("{}")
    built = _fetch(repo, root, build)
    assert build.count == 2
    assert built["b"].parent == build.target / "release"
    hit = _fetch(repo, root, build)
    assert build.count == 2 and "tampered" not in hit["b"].read_text()
    # Moved aside, not deleted, while a ticket exists; pruned once none does.
    [aside] = [path for path in (root / "b").iterdir() if path.name.startswith(".corrupt-")]
    ticket.unlink()
    assert aside in adapter_cache.prune(root)


def test_two_publishers_of_one_key_leave_one_complete_entry(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, first, second = tmp_path / "cache", FakeBuild(repo), FakeBuild(repo)
    second.target = repo / "rs" / "target" / "other"
    copy = shutil.copyfile
    raced: list[bool] = []

    def copy_after_a_rival(source: Path, destination: Path) -> Path:
        if not raced:  # the rival process publishes the same key while this one copies
            raced.append(True)
            _fetch(repo, root, second)
        return copy(source, destination)

    monkeypatch.setattr(shutil, "copyfile", copy_after_a_rival)
    _fetch(repo, root, first)
    assert raced and second.count == 1
    [entry] = _entries(root)
    assert not [path for path in (root / "b").iterdir() if path.name.startswith(".tmp-")]
    monkeypatch.setattr(shutil, "copyfile", copy)
    hit = _fetch(repo, root, first)
    assert first.count == 1 and hit["b"] == first.target / "release" / "b"
    assert "build 1" in (entry / "b").read_text()  # the rival's bytes, verified against its manifest
    assert hit["b"].read_text() == (entry / "b").read_text()


def _entry(root: Path, name: str, size: int, age_days: float, now: float) -> Path:
    entry = root / "b" / name
    entry.mkdir(parents=True)
    (entry / "b").write_bytes(b"x" * size)
    stamp = now - age_days * 86400
    os.utime(entry, (stamp, stamp))
    return entry


def test_prune_removes_nothing_while_a_ticket_exists(tmp_path: Path) -> None:
    root, now = tmp_path / "cache", time.time()
    old = _entry(root, "old", 10, 30, now)
    admission = Path(os.environ["GATE_ADMISSION_DIR"])
    for folder in ("queue", "runs", "deferred"):
        ticket = admission / folder / "1-ticket.json"
        ticket.write_text("{}")
        assert adapter_cache.prune(root, now=now) == []
        assert old.is_dir()
        ticket.unlink()
    assert adapter_cache.prune(root, now=now) == [old]


def test_prune_enforces_age_count_and_size(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, now = tmp_path / "cache", time.time()
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MAX_AGE_DAYS", "7")
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES", "3")
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "250")
    stale = _entry(root, "stale", 10, 8, now)
    surplus = _entry(root, "surplus", 10, 4, now)
    oldest_kept = _entry(root, "kept-1", 100, 3, now)
    newer = [_entry(root, f"kept-{n}", 100, 3 - n * 0.5, now) for n in (2, 3)]
    abandoned = _entry(root, ".tmp-abandoned", 10, 1, now)
    in_progress = _entry(root, ".tmp-in-progress", 10, 0, now)
    removed = adapter_cache.prune(root, now=now)
    assert stale in removed and surplus in removed and abandoned in removed
    assert in_progress.is_dir()  # another publisher may still be copying into it
    # Over 250 bytes, the oldest of the three that fit the count goes too.
    assert oldest_kept in removed
    assert all(entry.is_dir() for entry in newer)


def test_at_the_size_cap_with_a_ticket_nothing_is_published(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "64")
    (Path(os.environ["GATE_ADMISSION_DIR"]) / "runs" / "1-ticket.json").write_text("{}")
    _fetch(repo, root, build)
    _fetch(repo, root, build)
    assert build.count == 2
    assert _entries(root) == []
    assert "not published" in adapter_cache.EVENTS[-1]


def test_below_the_free_space_floor_nothing_is_published(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, build = tmp_path / "cache", FakeBuild(repo)
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES", str(2**62))
    _fetch(repo, root, build)
    assert _entries(root) == []


def test_crate_dirs_follow_workspace_normal_and_build_dependencies(repo: Path) -> None:
    assert adapter_cache.crate_dirs(_metadata(repo), repo, ["b"]) == ["rs/a", "rs/b"]
    with pytest.raises(ValueError, match="not workspace packages"):
        adapter_cache.crate_dirs(_metadata(repo), repo, ["serde"])


def test_dep_info_parsing_keeps_escaped_spaces(tmp_path: Path) -> None:
    info = tmp_path / "b.d"
    info.write_text("/t/b: /src/a\\ b.rs \\\n /src/c.rs\n\n/t/b.d: /src/ignored\n")
    assert adapter_cache._dep_info_paths(info) == [
        Path("/src/a b.rs"), Path("/src/c.rs"), Path("/src/ignored"),
    ]


def test_a_cache_failure_falls_back_to_building(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    def broken(repo: Path) -> dict[str, object]:
        raise subprocess.CalledProcessError(101, ["cargo", "metadata"])

    monkeypatch.setattr(adapter_cache, "cargo_metadata", broken)
    build = FakeBuild(repo)
    assert _fetch(repo, tmp_path / "cache", build)["b"].is_file()
    assert build.count == 1 and "no key" in adapter_cache.EVENTS[-1]


def test_build_script_env_is_learned_in_both_cargo_layouts(tmp_path: Path) -> None:
    """#3001 cargo-build-dir-layout: rerun-if-env-changed comes from the old
    build/<pkg>-<hash>/output and cargo 1.100's build/<pkg>/<16hex>/run/stdout;
    a malformed hash is no unit."""
    target = tmp_path / "target"
    for relative, name in [
        ("release/build/b-0123456789abcdef/output", "OLD_FLAG"),
        ("release/build/b/0123456789abcdef/run/stdout", "NEW_FLAG"),
        ("release/build/b/0123/run/stdout", "STRAY_FLAG"),
    ]:
        output = target / relative
        output.parent.mkdir(parents=True)
        output.write_text(f"cargo::rerun-if-env-changed={name}\n")
    assert adapter_cache.learn({}, target, tmp_path, []) == ([], ["NEW_FLAG", "OLD_FLAG"])


def _cli(tmp_path: Path, *words: str, root: Path | str = "off",
         **env: str) -> subprocess.CompletedProcess[str]:
    """The script itself, against a scratch root and the fixture's admission directory."""
    settings = {key: value for key, value in os.environ.items()
                if not key.startswith("AGENT_UTILS_ADAPTER_CACHE")}
    settings.update(AGENT_UTILS_ADAPTER_CACHE=str(root), PYTHONDONTWRITEBYTECODE="1", **env)
    return subprocess.run(
        [sys.executable, str(Path(adapter_cache.__file__).resolve()), *words],
        cwd=tmp_path, capture_output=True, text=True, env=settings, timeout=60)


@pytest.mark.parametrize(("name", "value"), [
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "nan"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "-1"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "0"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "inf"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "1.5GiB"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES", "nan"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES", "3.5"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_ENTRIES", "0"),
    ("AGENT_UTILS_ADAPTER_CACHE_MAX_AGE_DAYS", "-1"),
    ("AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES", "nan"),
    ("AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES", "-1"),
])
def test_a_limit_that_cant_be_used_deletes_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str, value: str,
) -> None:
    # Every comparison against NaN is false, so a NaN cap used to read
    # as a cache always over it, and the prune took the fresh entry.
    root, now = tmp_path / "cache", time.time()
    fresh = _entry(root, "fresh", 100, 0, now)
    monkeypatch.setenv(name, value)
    with pytest.raises(adapter_cache.CacheConfigError, match=name):
        adapter_cache.prune(root, now=now)
    assert fresh.is_dir()


def test_an_empty_limit_reads_as_unset_and_a_zero_floor_is_a_floor(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "")
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES", "0")
    limits = adapter_cache._limits()
    assert limits.max_bytes == 1.5 * 2**30 and limits.min_free_bytes == 0


def test_a_bad_limit_still_lets_the_build_run_and_prunes_nothing(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root, build, now = tmp_path / "cache", FakeBuild(repo), time.time()
    old = _entry(root, "old", 10, 30, now)
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES", "nan")
    monkeypatch.setattr(adapter_cache, "ROOT", root)
    assert _fetch(repo, root, build)["b"].is_file()
    assert build.count == 1 and "not published" in adapter_cache.EVENTS[-1]
    assert "AGENT_UTILS_ADAPTER_CACHE_MIN_FREE_BYTES" in adapter_cache.EVENTS[-1]
    assert old.is_dir()  # the floor is judged before the prune it bounds
    monkeypatch.setenv("AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES", "nan")
    assert "cap unusable" in adapter_cache.summary()


def test_an_entry_that_stays_isnt_reported_removed(tmp_path: Path) -> None:
    if os.getuid() == 0:
        pytest.skip("a read-only parent doesn't stop root")
    root, now = tmp_path / "cache", time.time()
    old = _entry(root, "old", 10, 30, now)
    (root / "b").chmod(0o555)
    try:
        assert adapter_cache.prune(root, now=now) == []
        assert old.is_dir()
        # The failed removal emptied the entry, which refreshed its
        # directory time; age it again so the script plans it too.
        os.utime(old, (now - 30 * 86400, now - 30 * 86400))
        done = _cli(tmp_path, "prune", "--json", root=root)
    finally:
        (root / "b").chmod(0o755)
    document = json.loads(done.stdout)
    assert done.returncode == 1
    assert document["planned"] == [str(old)] and document["removed"] == []
    assert document["failed"] == [str(old)]


def test_links_arent_entries_at_either_level(tmp_path: Path) -> None:
    root, now = tmp_path / "cache", time.time()
    outside = tmp_path / "outside"
    (outside / "old").mkdir(parents=True)
    (outside / "old" / "keep").write_bytes(b"x" * 10)
    os.utime(outside / "old", (0, 0))
    (root / "b").mkdir(parents=True)
    (root / "b" / "linked").symlink_to(outside / "old", target_is_directory=True)
    (root / "c").symlink_to(outside, target_is_directory=True)
    assert adapter_cache._entries(root) == []
    assert adapter_cache.prune(root, now=now) == []
    assert (outside / "old" / "keep").is_file()
    assert (root / "b" / "linked").is_symlink() and (root / "c").is_symlink()
    assert adapter_cache._verified(_spec(), "linked", root / "b" / "linked") is None


def test_help_works_and_a_bogus_line_fails_even_when_disabled(tmp_path: Path) -> None:
    help_done = _cli(tmp_path, "--help")
    assert help_done.returncode == 0 and "prune [--dry-run]" in help_done.stdout
    assert "can't be reached" in help_done.stdout and "ticket_present" in help_done.stdout
    assert "can't see into" in help_done.stdout
    assert help_done.stderr == ""
    for words in [(), ("bogus",), ("stats", "extra"), ("stats", "--dry-run"),
                  ("prune", "--json", "--json"), ("--help", "stats"),
                  ("stats", "--json=1"), ("prune", "--force")]:
        done = _cli(tmp_path, *words)
        assert done.returncode == 2, words
        assert "adapter-cache:" in done.stderr
        if "--json" not in words:
            assert done.stdout == ""
    done = _cli(tmp_path, "stats", "extra", "--json")
    document = json.loads(done.stdout)
    assert done.returncode == 2
    assert document == {"schema": "adapter-cache-error/v1", "command": "stats",
                        "message": "stats doesn't take 'extra'", "exit_code": 2}


def test_stats_answer_json_for_a_missing_disabled_and_mixed_cache(tmp_path: Path) -> None:
    missing = _cli(tmp_path, "stats", "--json", root=tmp_path / "missing")
    document = json.loads(missing.stdout)
    assert missing.returncode == 0 and document["exists"] is False
    assert document["entries"] == [] and document["total_bytes"] == 0
    disabled = json.loads(_cli(tmp_path, "stats", "--json").stdout)
    assert disabled["disabled"] is True and disabled["root"] is None

    root, now = tmp_path / "cache", time.time()
    _entry(root, "key1", 100, 0, now)
    _entry(root, ".tmp-staging", 50, 0, now)
    _entry(root, ".corrupt-key0", 25, 0, now)
    (root / "b" / "index.json").write_text("{}")
    done = _cli(tmp_path, "stats", "--json", root=root)
    document = json.loads(done.stdout)
    assert done.returncode == 0 and document["schema"] == "adapter-cache-stats/v1"
    assert {(entry["key"], entry["kind"], entry["bytes"]) for entry in document["entries"]} == {
        ("key1", "entry", 100), (".tmp-staging", "staging", 50),
        (".corrupt-key0", "corrupt", 25)}
    assert document["total_bytes"] == 177  # the index counts in the total, not as an entry
    text = _cli(tmp_path, "stats", root=root)
    assert text.returncode == 0 and "b/key1" in text.stdout
    assert text.stdout.endswith(f"total 0.0 MiB in {root}\n")


def test_a_root_that_isnt_a_directory_refuses(tmp_path: Path) -> None:
    (tmp_path / "afile").write_text("x")
    (tmp_path / "dangling").symlink_to(tmp_path / "gone")
    for name in ("afile", "dangling"):
        for command in ("stats", "prune"):
            done = _cli(tmp_path, command, "--json", root=tmp_path / name)
            assert done.returncode == 2, (name, command)
            assert "is not a directory" in json.loads(done.stdout)["message"]


def test_a_root_under_an_inaccessible_parent_refuses(tmp_path: Path) -> None:
    # The mode-000 parent specifically: an unreadable root itself was
    # already caught where the entries are read, but nothing can even
    # stat a root under a parent that can't be searched. The pathlib
    # predicates raise there on Python 3.12 and answer False on newer
    # ones, so neither a traceback nor a real cache read as missing is
    # an acceptable answer.
    parent, now = tmp_path / "closed", time.time()
    root = parent / "cache"
    old = _entry(root, "old", 100, 30, now)
    parent.chmod(0o000)
    try:
        try:
            root.stat()
        except OSError:
            pass
        else:
            pytest.skip("this runner can stat through a mode-000 parent")
        for words in [("stats",), ("stats", "--json"), ("prune",), ("prune", "--json"),
                      ("prune", "--dry-run"), ("prune", "--dry-run", "--json")]:
            done = _cli(tmp_path, *words, root=root)
            assert done.returncode == 2, words
            assert "Traceback" not in done.stderr and "can't be read" in done.stderr
            if "--json" in words:
                document = json.loads(done.stdout)  # the one versioned document
                assert document["schema"] == "adapter-cache-error/v1"
                assert document["command"] == words[0] and document["exit_code"] == 2
                assert "can't be read" in document["message"]
            else:
                assert done.stdout == ""
    finally:
        parent.chmod(0o755)
    assert old.is_dir()


@pytest.mark.parametrize("closed", ["root", "name", "mixed"])
def test_a_cache_the_walk_cant_see_into_refuses_without_touching_the_open_half(
    tmp_path: Path, closed: str,
) -> None:
    # Mode 444 specifically: the walk can stat and list such a
    # directory but can't search it, so it can't tell what any child
    # is. The pathlib predicates raise there on Python 3.12 and
    # answer False on 3.14, where the cache used to read as empty —
    # and in the mixed shape, where one name directory is closed and
    # another open, a prune deleted the open entry and exited 0,
    # reporting a clean prune of a cache it had only half seen.
    root, now = tmp_path / "cache", time.time()
    entries = [_entry(root, "old", 100, 30, now)]
    if closed == "mixed":
        hidden = root / "c" / "old"
        hidden.mkdir(parents=True)
        (hidden / "b").write_bytes(b"x" * 100)
        os.utime(hidden, (now - 30 * 86400, now - 30 * 86400))
        entries.append(hidden)
        blocked, probe = root / "c", hidden
    elif closed == "root":
        blocked, probe = root, root / "b"
    else:
        blocked, probe = root / "b", entries[0]
    blocked.chmod(0o444)
    try:
        try:
            probe.lstat()
        except OSError:
            pass
        else:
            pytest.skip("this runner can stat through a mode-444 directory")
        for words in [("stats",), ("stats", "--json"), ("prune",), ("prune", "--json"),
                      ("prune", "--dry-run"), ("prune", "--dry-run", "--json")]:
            done = _cli(tmp_path, *words, root=root)
            assert done.returncode == 2, words
            assert "Traceback" not in done.stderr and "can't be read" in done.stderr
            if "--json" in words:
                document = json.loads(done.stdout)  # the one versioned document
                assert document["schema"] == "adapter-cache-error/v1"
                assert document["command"] == words[0] and document["exit_code"] == 2
                assert "can't be read" in document["message"]
            else:
                assert done.stdout == ""
    finally:
        blocked.chmod(0o755)
    # Nothing went, the open half of the mixed cache included: the
    # plan is judged whole, so a walk that can't finish deletes none
    # of what it happened to see first.
    assert all(entry.is_dir() and (entry / "b").stat().st_size == 100 for entry in entries)


def test_a_child_that_vanished_during_the_walk_is_skipped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Publishers and rival prunes move entries all the time, so a
    # child that's gone between the listing and the look isn't a
    # cache the walk can't see into. A real race won't schedule
    # itself for a test, so the disappearance is staged at the look.
    root, now = tmp_path / "cache", time.time()
    kept = _entry(root, "kept", 10, 0, now)
    gone = _entry(root, "gone", 10, 30, now)
    (root / "c" / "old").mkdir(parents=True)
    real_lstat = Path.lstat

    def vanishing_lstat(path: Path) -> os.stat_result:
        if path in (gone, root / "c"):
            raise FileNotFoundError(errno.ENOENT, "gone", str(path))
        return real_lstat(path)

    monkeypatch.setattr(Path, "lstat", vanishing_lstat)
    assert [entry for _, entry in adapter_cache._entries(root)] == [kept]
    # And a name directory that goes between the look and its listing.
    monkeypatch.setattr(Path, "lstat", real_lstat)
    real_iterdir = Path.iterdir

    def vanishing_iterdir(path: Path) -> Iterator[Path]:
        if path == root / "c":
            raise FileNotFoundError(errno.ENOENT, "gone", str(path))
        return real_iterdir(path)

    monkeypatch.setattr(Path, "iterdir", vanishing_iterdir)
    assert {entry for _, entry in adapter_cache._entries(root)} == {kept, gone}


def test_a_removal_that_cant_be_checked_isnt_counted_gone(tmp_path: Path) -> None:
    # Only a genuine not-there counts as gone. An entry that became
    # unreachable between the plan and the removal — here its parent
    # stops being searchable — used to raise through exists() on
    # Python 3.12 and answer gone on 3.14, where the predicate says
    # False for anything it can't tell about.
    root, now = tmp_path / "cache", time.time()
    old = _entry(root, "old", 10, 30, now)
    assert adapter_cache._remove(root / "b" / "missing")
    (root / "b").chmod(0o444)
    try:
        try:
            old.lstat()
        except OSError:
            pass
        else:
            pytest.skip("this runner can stat through a mode-444 directory")
        assert not adapter_cache._remove(old)
    finally:
        (root / "b").chmod(0o755)
    assert old.is_dir()


def test_a_half_seen_cache_still_lets_the_build_run(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The prune a publish runs walks every name directory, so a
    # closed neighbour now raises where it used to pass unseen on a
    # newer Python. The build path catches it like any cache failure:
    # the build runs, nothing is published, and the log line says the
    # size is unknown rather than calling the cache empty.
    root, build, now = tmp_path / "cache", FakeBuild(repo), time.time()
    hidden = root / "c" / "old"
    hidden.mkdir(parents=True)
    (hidden / "b").write_bytes(b"x" * 10)
    os.utime(hidden, (now, now))
    (root / "c").chmod(0o444)
    try:
        try:
            hidden.lstat()
        except OSError:
            pass
        else:
            pytest.skip("this runner can stat through a mode-444 directory")
        assert _fetch(repo, root, build)["b"].is_file()
        assert build.count == 1 and "not published" in adapter_cache.EVENTS[-1]
        monkeypatch.setattr(adapter_cache, "ROOT", root)
        assert "size unknown" in adapter_cache.summary()
    finally:
        (root / "c").chmod(0o755)
    assert _entries(root) == [] and hidden.is_dir()


def test_a_missing_or_disabled_cache_still_reports_a_ticket(tmp_path: Path) -> None:
    # ticket_present says what was there when the prune looked, not
    # whether the root gave it anything to do. A ticket therefore
    # holds a real prune of a missing root too, exactly as it holds
    # one of an empty root; a disabled cache has nothing to hold, so
    # it stays at exit 0 while its document still names the ticket.
    ticket = Path(os.environ["GATE_ADMISSION_DIR"]) / "queue" / "1-ticket.json"
    ticket.write_text("{}")
    missing = tmp_path / "missing"
    dry = _cli(tmp_path, "prune", "--dry-run", "--json", root=missing)
    document = json.loads(dry.stdout)
    assert dry.returncode == 0 and document["exists"] is False
    assert document["ticket_present"] is True and document["planned"] == []
    held = _cli(tmp_path, "prune", "--json", root=missing)
    document = json.loads(held.stdout)
    assert held.returncode == 1 and document["ticket_present"] is True
    assert document["planned"] == document["removed"] == document["failed"] == []
    text = _cli(tmp_path, "prune", root=missing)
    assert text.returncode == 1 and "nothing pruned" in text.stdout
    disabled = _cli(tmp_path, "prune", "--json")
    document = json.loads(disabled.stdout)
    assert disabled.returncode == 0 and document["disabled"] is True
    assert document["ticket_present"] is True
    ticket.unlink()
    done = _cli(tmp_path, "prune", "--json", root=missing)
    assert done.returncode == 0 and json.loads(done.stdout)["ticket_present"] is False


def test_the_plan_spends_a_stuck_entrys_bytes_without_taking_another(
    tmp_path: Path,
) -> None:
    # A plan has to assume its removals work, or a dry run couldn't
    # name the entries the real prune takes. When the old entry stays,
    # the cache therefore stays over its cap and the fresh entry isn't
    # taken to compensate; the failure shows at exit 1, and the next
    # prune or publish measures the bytes that are really there.
    if os.getuid() == 0:
        pytest.skip("a read-only entry doesn't stop root")
    root, now = tmp_path / "cache", time.time()
    old = _entry(root, "old", 100, 30, now)
    fresh = _entry(root, "fresh", 100, 0, now)
    old.chmod(0o555)
    try:
        env = {"AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES": "150"}
        dry = _cli(tmp_path, "prune", "--dry-run", "--json", root=root, **env)
        done = _cli(tmp_path, "prune", "--json", root=root, **env)
    finally:
        old.chmod(0o755)
    assert json.loads(dry.stdout)["planned"] == [str(old)]
    document = json.loads(done.stdout)
    assert done.returncode == 1 and document["planned"] == [str(old)]
    assert document["removed"] == [] and document["failed"] == [str(old)]
    assert fresh.is_dir() and adapter_cache._size(root) == 200


def test_a_dry_run_names_the_real_plan_and_a_ticket_holds_the_real_thing(
    tmp_path: Path,
) -> None:
    root, now = tmp_path / "cache", time.time()
    old = _entry(root, "old", 100, 30, now)
    fresh = _entry(root, "fresh", 100, 0, now)
    ticket = Path(os.environ["GATE_ADMISSION_DIR"]) / "runs" / "1-ticket.json"
    ticket.write_text("{}")
    dry = _cli(tmp_path, "prune", "--dry-run", "--json", root=root)
    document = json.loads(dry.stdout)
    assert dry.returncode == 0 and document["ticket_present"] is True
    assert document["planned"] == [str(old)] and document["removed"] == []
    held = _cli(tmp_path, "prune", root=root)
    assert held.returncode == 1 and "nothing pruned" in held.stdout
    assert old.is_dir()
    ticket.unlink()
    dry_text = _cli(tmp_path, "prune", "--dry-run", root=root)
    assert dry_text.stdout == f"would remove {old}\n" and old.is_dir()
    done = _cli(tmp_path, "prune", "--json", root=root)
    document = json.loads(done.stdout)
    assert done.returncode == 0
    assert document["planned"] == document["removed"] == [str(old)]
    assert document["failed"] == [] and not old.exists() and fresh.is_dir()


def test_a_bad_limit_answers_one_json_error_and_keeps_the_entry(tmp_path: Path) -> None:
    root, now = tmp_path / "cache", time.time()
    fresh = _entry(root, "fresh", 100, 0, now)
    done = _cli(tmp_path, "prune", "--json", root=root,
                AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES="nan")
    document = json.loads(done.stdout)
    assert done.returncode == 2 and document["schema"] == "adapter-cache-error/v1"
    assert "MAX_BYTES" in document["message"] and fresh.is_dir()
    # Statistics don't read a limit they never use.
    assert _cli(tmp_path, "stats", root=root,
                AGENT_UTILS_ADAPTER_CACHE_MAX_BYTES="nan").returncode == 0


def test_a_relative_or_tilde_root_resolves_at_load_and_json_stays_strict(tmp_path: Path) -> None:
    done = _cli(tmp_path, "stats", "--json", root="relative-cache")
    assert json.loads(done.stdout)["root"] == str(tmp_path / "relative-cache")
    # A leading ~/ means the home directory, where the cache used to
    # treat it as a literal relative directory of that name.
    done = _cli(tmp_path, "stats", "--json", root="~/tilde-cache", HOME=str(tmp_path))
    assert json.loads(done.stdout)["root"] == str(tmp_path / "tilde-cache")
    root = tmp_path / "cache"
    (root / "b").mkdir(parents=True)
    odd = root / "b" / os.fsdecode(b"key-\xff")
    odd.mkdir()
    (odd / "b").write_bytes(b"x")
    done = _cli(tmp_path, "stats", "--json", root=root)
    [entry] = json.loads(done.stdout)["entries"]  # strict: no lone surrogate reaches it
    assert entry["key"] == "key-\\udcff"


def test_output_that_cant_be_written_doesnt_keep_its_exit(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def broken(fd: int, data: bytes) -> int:
        if fd == 1:
            raise BrokenPipeError("gone")
        return len(data)

    monkeypatch.setattr(os, "write", broken)
    assert adapter_cache.main(["--help"]) == 2
