"""The stamped checkout build and the input table behind its dirty flag (#3199).

Cargo is faked here, because what needs proving is the script's own contract: it builds
before it stamps, it stamps the exact HEAD and dirtiness of each package, and it refuses
a build that raced an edit. The real Cargo path is covered by the launcher tests and by
building the tools themselves.
"""

from __future__ import annotations

import hashlib
import importlib.util
import os
import re
import subprocess
import sys
from pathlib import Path
from types import ModuleType

import pytest

AU_ROOT = Path(__file__).resolve().parents[2]


def _script() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "build_stamped", AU_ROOT / "scripts" / "build_stamped.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


build_stamped = _script()


def _git(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(root), *args], check=True, capture_output=True, text=True,
        env={**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null"},
    )
    return result.stdout.strip()


@pytest.fixture
def repo(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    root = tmp_path / "au"
    files = {
        "rs/Cargo.toml": "[workspace]\n",
        "rs/Cargo.lock": "# lock\n",
        "rs/build-stamp/inputs.tsv": (
            "tool\ttool\trs/tool rs/dep rs/build-stamp docs/USER_GUIDE.md rs/Cargo.toml rs/Cargo.lock\n"
            "other\tother\trs/other rs/build-stamp rs/Cargo.toml rs/Cargo.lock\n"
        ),
        "rs/tool/src/lib.rs": "pub fn tool() {}\n",
        "rs/dep/src/lib.rs": "pub fn dep() {}\n",
        "rs/other/src/lib.rs": "pub fn other() {}\n",
        "docs/USER_GUIDE.md": "the embedded guide\n",
        ".gitignore": "rs/target/\n",
    }
    for name, text in files.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_text(text)
    (root / "rs/tool/src/embedded_userguide.md").symlink_to("../../../docs/USER_GUIDE.md")
    cargo = tmp_path / "cargo"
    cargo.write_text(
        "#!/bin/sh\n"
        "# Fake Cargo: write each requested package's binary, and optionally race an edit.\n"
        'target=""\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --target-dir) target="$2"; shift 2;;\n'
        '  --package) packages="$packages $2"; shift 2;;\n'
        "  *) shift;; esac; done\n"
        'mkdir -p "$target/release"\n'
        'for package in $packages; do printf "built %s\\n" "$package" > "$target/release/$package"; done\n'
        '[ -n "$RACE_EDIT" ] && printf "raced\\n" >> "$RACE_EDIT"\n'
        "exit 0\n"
    )
    cargo.chmod(0o755)
    monkeypatch.setenv("CARGO", str(cargo))
    _git(root, "init", "-q")
    _git(root, "config", "user.email", "test@example.invalid")
    _git(root, "config", "user.name", "test")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "initial")
    return root


def _fields(binary: Path) -> dict[str, str]:
    stamp = binary.with_name(binary.name + ".provenance")
    return dict(line.split("=", 1) for line in stamp.read_text().splitlines())


def test_a_clean_build_stamps_the_exact_head(repo: Path) -> None:
    head = _git(repo, "rev-parse", "HEAD")
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    binary = repo / "rs/target/release/tool"
    assert _fields(binary)["git_head"] == head
    assert _fields(binary)["dirty"] == "0"
    import hashlib

    assert _fields(binary)["binary_sha256"] == hashlib.sha256(binary.read_bytes()).hexdigest()


def test_dirtiness_is_per_package_and_counts_path_dependencies(repo: Path) -> None:
    (repo / "rs/dep/src/lib.rs").write_text("pub fn dep() { /* edited */ }\n")
    build_stamped.build(repo, ["tool", "other"], False, repo / "rs/target")
    # The old build scripts missed most path dependencies; the table doesn't, and a
    # dirty sibling still leaves the other binary clean.
    assert _fields(repo / "rs/target/release/tool")["dirty"] == "1"
    assert _fields(repo / "rs/target/release/other")["dirty"] == "0"


def test_an_edited_embedded_guide_makes_the_build_dirty(repo: Path) -> None:
    # Cargo rebuilds on the guide edit; the stamp has to say dirty, even though
    # `git status -- rs/tool` can't see past the symlink on its own.
    (repo / "docs/USER_GUIDE.md").write_text("the embedded guide, edited\n")
    build_stamped.build(repo, ["tool", "other"], False, repo / "rs/target")
    assert _fields(repo / "rs/target/release/tool")["dirty"] == "1"
    assert _fields(repo / "rs/target/release/other")["dirty"] == "0"


def test_an_unrelated_commit_restamps_the_same_bytes(repo: Path) -> None:
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    binary = repo / "rs/target/release/tool"
    before = binary.read_bytes()
    (repo / "NOTES.txt").write_text("a planning note\n")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "docs only")
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert binary.read_bytes() == before
    assert _fields(binary)["git_head"] == _git(repo, "rev-parse", "HEAD")


def test_a_build_that_raced_an_edit_stamps_nothing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    monkeypatch.setenv("RACE_EDIT", str(repo / "rs/tool/src/lib.rs"))
    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    # The old stamp went before Cargo ran, so nothing stale is left to believe.
    assert not (repo / "rs/target/release/tool.provenance").exists()


def test_the_helper_stamps_binaries_a_caller_has_just_earned(repo: Path) -> None:
    # A test runner and an adapter cache both arrive here with binaries
    # they proved themselves; the helper supplies the window around them.
    (repo / "rs/dep/src/lib.rs").write_text("pub fn dep() { /* edited */ }\n")
    before = build_stamped.package_snapshot(repo, "tool")
    assert before is not None
    binaries = []
    for name in ("tool", "tool-unit-test"):
        binary = repo / "rs/target/release" / name
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text(f"built {name}\n")
        binaries.append(binary)
    stamps = build_stamped.stamp_after_build(repo, "tool", binaries, before)
    assert stamps == [binary.with_name(binary.name + ".provenance") for binary in binaries]
    for binary in binaries:
        assert _fields(binary)["git_head"] == _git(repo, "rev-parse", "HEAD")
        assert _fields(binary)["dirty"] == "1"  # the table's paths, not the crate alone
        assert _fields(binary)["binary_sha256"] == hashlib.sha256(
            binary.read_bytes()
        ).hexdigest()


def test_a_moved_snapshot_stamps_nothing_and_removes_the_old_stamps(repo: Path) -> None:
    before = build_stamped.package_snapshot(repo, "tool")
    assert before is not None
    binaries = []
    for name in ("tool", "tool-unit-test"):
        binary = repo / "rs/target/release" / name
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text(f"built {name}\n")
        binary.with_name(binary.name + ".provenance").write_text("an older stamp\n")
        binaries.append(binary)
    # An unrelated commit doesn't touch an input, and it still moves the
    # snapshot: the commit is half of what the stamp would claim.
    (repo / "NOTES.txt").write_text("a planning note\n")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "docs only")
    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        build_stamped.stamp_after_build(repo, "tool", binaries, before)
    assert not any(
        binary.with_name(binary.name + ".provenance").exists() for binary in binaries
    )


def test_an_unknown_package_is_refused_by_name(repo: Path) -> None:
    with pytest.raises(build_stamped.Refusal, match="no input table entry for nope"):
        build_stamped.build(repo, ["nope"], False, repo / "rs/target")


def _path_dependencies(manifest: Path) -> set[str]:
    text = manifest.read_text()
    dependencies = text.split("[dependencies]", 1)[-1] if "[dependencies]" in text else ""
    dependencies = re.split(r"(?m)^\[", dependencies)[0]
    return set(re.findall(r'path = "\.\./([A-Za-z0-9_-]+)"', dependencies))


def test_the_input_table_matches_the_manifests() -> None:
    """Every stamped package lists its real binaries and transitive path dependencies."""
    table = build_stamped.read_inputs(AU_ROOT)
    for package, (binaries, paths) in sorted(table.items()):
        manifest = AU_ROOT / "rs" / package / "Cargo.toml"
        text = manifest.read_text()
        declared = [
            name
            for block in re.findall(
                r'(?ms)(\[\[bin\]\].*?)(?=^\[|\Z)', text
            )
            for name in re.findall(r'(?m)^name = "([^"]+)"', block)
            if "required-features" not in block
        ]
        assert sorted(binaries) == sorted(declared), package
        seen: set[str] = set()
        todo = [package]
        while todo:
            current = todo.pop()
            if current in seen:
                continue
            seen.add(current)
            todo.extend(_path_dependencies(AU_ROOT / "rs" / current / "Cargo.toml"))
        for dependency in seen:
            assert f"rs/{dependency}" in paths, (package, dependency)
        assert "rs/Cargo.toml" in paths and "rs/Cargo.lock" in paths
        # The launcher word-splits these in bash, so a space would silently change them.
        assert all(re.fullmatch(r"[A-Za-z0-9_./-]+", path) for path in paths)
        for path in paths:
            assert (AU_ROOT / path).exists(), (package, path)
        # Every symlink under the listed paths names a file the binary may embed, and
        # neither builder can see an edit to it through the crate alone: git status
        # stops at the link, and the snapshot hashes the link text. The target itself
        # has to be an input, or an edited guide stamps clean.
        for path in paths:
            root = AU_ROOT / path
            candidates = (
                [root] if root.is_symlink() or root.is_file() else list(root.rglob("*"))
            )
            for candidate in candidates:
                if not candidate.is_symlink():
                    continue
                target = str(candidate.resolve().relative_to(AU_ROOT))
                assert any(
                    target == listed or target.startswith(listed.rstrip("/") + "/")
                    for listed in paths
                ), (package, str(candidate.relative_to(AU_ROOT)), target)


def test_no_build_script_reads_git() -> None:
    """The floor stays gone: a script that watches a ref would rebuild its dependents."""
    scripts = sorted(AU_ROOT.glob("rs/*/build.rs"))
    assert scripts
    for script in scripts:
        text = script.read_text()
        code = "\n".join(
            line for line in text.splitlines() if not line.lstrip().startswith("//")
        )
        assert "rev-parse" not in code, script
        assert "Command" not in code, script
        assert "HEAD" not in code, script
