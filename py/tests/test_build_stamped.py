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
from collections.abc import Iterator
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


def _cargo_prelude() -> str:
    """Shell an artifact message needs, the way a real Cargo answers.

    The script stamps what Cargo reports building rather than looking
    in a directory it guessed, so the fake has to report too: one
    ``compiler-artifact`` line for each binary, naming the package's
    manifest and the executable's real place.
    """
    emit = (
        "import json,sys; from pathlib import Path; "
        "m=Path(sys.argv[3]); e=Path(sys.argv[2]); "
        "print(json.dumps({\"reason\":\"compiler-artifact\","
        "\"manifest_path\":str(m.parent/sys.argv[1]/\"Cargo.toml\"),"
        "\"target\":{\"kind\":[\"bin\"],\"name\":e.name},"
        "\"profile\":{\"test\":False},\"executable\":str(e)}), flush=True)"
    )
    return (
        '_manifest=""; _prev=""; _profile=debug\n'
        'for _a in "$@"; do [ "$_prev" = "--manifest-path" ] && _manifest="$_a"; '
        '[ "$_a" = "--release" ] && _profile=release; _prev="$_a"; done\n'
        f"artifact() {{ {sys.executable} -c '{emit}' \"$1\" \"$2\" \"$_manifest\"; }}\n"
    )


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
        "#!/bin/sh\n" + _cargo_prelude() +
        "# Fake Cargo: write each requested package's binary, and optionally race an edit.\n"
        'target=""\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --target-dir) target="$2"; shift 2;;\n'
        '  --package) packages="$packages $2"; shift 2;;\n'
        "  *) shift;; esac; done\n"
        'mkdir -p "$target/release"\n'
        'for package in $packages; do printf "built %s\\n" "$package" > "$target/release/$package"; chmod +x "$target/release/$package"; artifact "$package" "$target/release/$package"; done\n'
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
        binary.chmod(0o755)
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
        binary.chmod(0o755)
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


# --- #3415: the command line, and the window a stamp claims --------------
#
# Cargo stays faked, for the reason at the top of the file, but the fake
# now also answers the questions a real Cargo would decide by itself:
# where an inherited build target sends the binaries, what directory it
# discovers configuration from, and how it ends when a signal takes it.


def _fake_cargo(repo: Path, monkeypatch: pytest.MonkeyPatch, body: str) -> Path:
    cargo = repo.parent / "cargo-under-test"
    cargo.write_text("#!/bin/sh\n" + _cargo_prelude() + body)
    cargo.chmod(0o755)
    monkeypatch.setenv("CARGO", str(cargo))
    return cargo


def _building_cargo(repo: Path, monkeypatch: pytest.MonkeyPatch, extra: str = "") -> Path:
    """A Cargo that writes each package's binary, then runs ``extra``."""
    return _fake_cargo(
        repo,
        monkeypatch,
        'target=""\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --target-dir) target="$2"; shift 2;;\n'
        '  --package) packages="$packages $2"; shift 2;;\n'
        "  *) shift;; esac; done\n"
        'mkdir -p "$target/release" "$target/debug"\n'
        'for package in $packages; do\n'
        '  printf "built %s\\n" "$package" > "$target/release/$package"\n'
        '  printf "built %s\\n" "$package" > "$target/debug/$package"\n'
        '  chmod +x "$target/release/$package" "$target/debug/$package"\n'
        '  artifact "$package" "$target/$_profile/$package"\n'
        "done\n" + extra,
    )


def _run_cli(repo: Path, *words: str, timeout: float = 120) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"),
         "--root", str(repo), *words],
        capture_output=True, text=True, env=dict(os.environ), timeout=timeout,
    )


def test_an_inherited_build_target_cant_stamp_a_stale_binary(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The lead finding. A real Cargo honouring CARGO_BUILD_TARGET writes
    # under target/<triple>/release, while the script looked in
    # target/release and stamped whatever an older build left there.
    stale = repo / "rs/target/release/tool"
    stale.parent.mkdir(parents=True)
    stale.write_text("a binary from some older checkout\n")
    monkeypatch.setenv("CARGO_BUILD_TARGET", "some-triple")
    monkeypatch.setenv("CARGO_TARGET_DIR", str(repo / "elsewhere"))
    record = repo.parent / "cargo-saw.txt"
    _fake_cargo(
        repo, monkeypatch,
        f'printf "%s|%s|%s\\n" "${{CARGO_BUILD_TARGET-unset}}" '
        f'"${{CARGO_TARGET_DIR-unset}}" "$PWD" > {record}\n'
        'target=""\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --target-dir) target="$2"; shift 2;;\n'
        '  --package) packages="$packages $2"; shift 2;;\n'
        "  *) shift;; esac; done\n"
        '[ -n "$CARGO_BUILD_TARGET" ] && target="$target/$CARGO_BUILD_TARGET"\n'
        'mkdir -p "$target/release"\n'
        'for p in $packages; do printf "fresh\\n" > "$target/release/$p"; chmod +x "$target/release/$p"; artifact "$p" "$target/release/$p"; done\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert stale.read_text() == "fresh\n"
    # Neither setting reached Cargo, and it ran from the filesystem root,
    # where a consumer checkout's .cargo config can't be discovered.
    assert record.read_text().strip() == "unset|unset|/"


def test_a_missing_binary_in_the_last_package_stamps_nothing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_cargo(
        repo, monkeypatch,
        'while [ $# -gt 0 ]; do case "$1" in --target-dir) target="$2"; shift 2;;'
        " *) shift;; esac; done\n"
        'mkdir -p "$target/release"; printf "built\\n" > "$target/release/tool"; chmod +x "$target/release/tool"; artifact tool "$target/release/tool"\n',
    )
    with pytest.raises(build_stamped.Refusal):
        build_stamped.build(repo, ["tool", "other"], False, repo / "rs/target")
    assert not list((repo / "rs/target/release").glob("*.provenance"))


def test_an_edit_while_the_stamps_land_stamps_nothing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The old script compared one whole snapshot, then took a fresh
    # per-package one it never compared, so this edit reached a stamp.
    _building_cargo(repo, monkeypatch)
    real_replace = Path.replace
    done: list[bool] = []

    def replace_and_edit(self: Path, target: Path) -> Path:
        result = real_replace(self, target)
        if not done:
            done.append(True)
            (repo / "rs/dep/src/lib.rs").write_text("edited mid-stamp\n")
        return result

    monkeypatch.setattr(Path, "replace", replace_and_edit)
    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/release/tool.provenance").exists()


def test_a_binary_changed_while_its_stamp_lands_stamps_nothing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(repo, monkeypatch)
    real_replace = Path.replace
    done: list[bool] = []

    def replace_and_swap(self: Path, target: Path) -> Path:
        result = real_replace(self, target)
        if not done:
            done.append(True)
            (repo / "rs/target/release/tool").write_text("swapped bytes\n")
        return result

    monkeypatch.setattr(Path, "replace", replace_and_swap)
    with pytest.raises(build_stamped.Refusal, match="changed while"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/release/tool.provenance").exists()


def test_a_planted_staging_symlink_isnt_followed(repo: Path) -> None:
    # The staging name used to be .<stamp>.<pid>.tmp, which anyone can
    # predict and plant a link on; the write followed it outside.
    binary = repo / "rs/target/release/tool"
    binary.parent.mkdir(parents=True)
    binary.write_text("built\n")
    binary.chmod(0o755)
    outside = repo.parent / "outside.txt"
    outside.write_text("not a stamp\n")
    planted = binary.with_name(f".tool.provenance.{os.getpid()}.tmp")
    planted.symlink_to(outside)
    build_stamped.stamp(binary, "a" * 40, False)
    assert outside.read_text() == "not a stamp\n"
    assert _fields(binary)["git_head"] == "a" * 40


def test_a_symlinked_binary_refuses(repo: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _fake_cargo(
        repo, monkeypatch,
        'while [ $# -gt 0 ]; do case "$1" in --target-dir) target="$2"; shift 2;;'
        " *) shift;; esac; done\n"
        f'mkdir -p "$target/release"; printf "real\\n" > {repo.parent}/real-bin\n'
        f'ln -s {repo.parent}/real-bin "$target/release/tool"; artifact tool "$target/release/tool"\n',
    )
    with pytest.raises(build_stamped.Refusal, match="regular file"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/release/tool.provenance").exists()


@pytest.mark.parametrize(
    "table",
    [
        "tool\ttool\trs/tool",  # no final newline: the launcher drops this row
        "tool\ttool\n",  # two fields
        "tool\ttool\trs/tool\textra\n",
        "tool\ttool\t../outside\n",
        "tool\ttool\t/abs/path\n",
        "tool\ttool\t:(exclude)rs/tool\n",
        "tool\ttool\trs/*\n",
        "tool\ttool,tool\trs/tool\n",
        "tool\ttool.provenance\trs/tool\n",
        "tool\t../tool\trs/tool\n",
        "tool\ttool\trs/tool\nother\ttool\trs/other\n",  # one binary, two packages
        "tool\ttool\trs/tool  rs/dep\n",  # an empty path between spaces
        "tool\ttool\trs/tool\r\n",
        "tool\ttool\trs/tool rs/tool\n",
        "\n# only a comment\n",
    ],
)
def test_the_input_table_is_judged_whole(repo: Path, table: str) -> None:
    (repo / "rs/build-stamp/inputs.tsv").write_text(table)
    with pytest.raises(build_stamped.Refusal):
        build_stamped.read_inputs(repo)


def test_a_table_that_isnt_utf8_or_a_regular_file_refuses(repo: Path) -> None:
    table = repo / "rs/build-stamp/inputs.tsv"
    table.write_bytes(b"tool\ttool\trs/tool\xff\n")
    with pytest.raises(build_stamped.Refusal, match="UTF-8"):
        build_stamped.read_inputs(repo)
    table.unlink()
    os.mkfifo(table)
    with pytest.raises(build_stamped.Refusal, match="regular file"):
        build_stamped.read_inputs(repo)


def test_the_snapshot_sees_the_index_the_mode_and_the_table(repo: Path) -> None:
    paths = build_stamped.read_inputs(repo)["tool"][1]
    clean = build_stamped.snapshot(repo, paths)
    source = repo / "rs/tool/src/lib.rs"
    source.chmod(0o755)
    assert build_stamped.snapshot(repo, paths) != clean  # mode alone
    source.chmod(0o644)
    (repo / "rs/build-stamp/inputs.tsv").write_text(
        (repo / "rs/build-stamp/inputs.tsv").read_text() + "# a comment\n"
    )
    moved = build_stamped.snapshot(repo, paths)
    assert moved[2] != clean[2]  # the table is part of the window
    # Staging that comment changes the index while the bytes stand still.
    _git(repo, "add", "rs/build-stamp/inputs.tsv")
    assert build_stamped.snapshot(repo, paths)[2] != moved[2]


def test_a_deleted_input_isnt_an_empty_one_and_raw_bytes_hash(repo: Path) -> None:
    paths = build_stamped.read_inputs(repo)["tool"][1]
    source = repo / "rs/tool/src/lib.rs"
    source.unlink()
    deleted = build_stamped.snapshot(repo, paths)
    source.write_bytes(b"")
    assert build_stamped.snapshot(repo, paths)[2] != deleted[2]
    # An untracked name that isn't UTF-8 is an input, not a crash.
    fd = os.open(os.fsencode(repo / "rs/tool") + b"/raw-\xff.rs", os.O_CREAT | os.O_WRONLY)
    os.write(fd, b"raw\n")
    os.close(fd)
    assert build_stamped.snapshot(repo, paths)[1] is True


def test_a_target_inside_the_inputs_does_no_work(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    marker = repo.parent / "cargo-ran"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    with pytest.raises(build_stamped.Refusal, match="overlaps"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/tool/target")
    assert not marker.exists()


def test_a_missing_cargo_keeps_the_old_stamp(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    stamp = repo / "rs/target/release/tool.provenance"
    before = stamp.read_text()
    for named in ("", str(repo.parent / "no-such-cargo"), "no-such-cargo-anywhere"):
        monkeypatch.setenv("CARGO", named)
        with pytest.raises(build_stamped.Refusal):
            build_stamped.build(repo, ["tool"], False, repo / "rs/target")
        assert stamp.read_text() == before


def test_cargo_ended_by_a_signal_is_named_as_one(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_cargo(repo, monkeypatch, "kill -9 $$\n")
    with pytest.raises(build_stamped.Refusal, match="signal 9"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")


def test_json_carries_the_build_and_cargo_speaks_on_stderr(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json

    _building_cargo(repo, monkeypatch, 'echo "cargo chatter"\n')
    (repo / "rs/dep/src/lib.rs").write_text("edited\n")
    done = _run_cli(repo, "--json", "tool", "other")
    assert done.returncode == 0, done.stderr
    assert "cargo chatter" in done.stderr and "cargo chatter" not in done.stdout
    document = json.loads(done.stdout)
    assert document["schema"] == "build-stamped/v1"
    assert document["commit"] == _git(repo, "rev-parse", "HEAD")
    assert document["profile"] == "release"
    packages = {p["package"]: p for p in document["packages"]}
    assert packages["tool"]["dirty"] is True and packages["other"]["dirty"] is False
    binary = packages["tool"]["binaries"][0]
    assert binary["binary_sha256"] == hashlib.sha256(
        Path(binary["binary"]).read_bytes()
    ).hexdigest()
    assert Path(binary["stamp"]).is_file()


def test_the_text_shape_stays_what_scripts_read(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(repo, monkeypatch)
    done = _run_cli(repo, "tool")
    head = _git(repo, "rev-parse", "HEAD")
    assert done.returncode == 0
    assert done.stdout == f"{repo}/rs/target/release/tool commit {head}\n"


@pytest.mark.parametrize(
    "words",
    [
        ["tool", "tool"],
        ["--target-dir", "a", "--target-dir", "b", "tool"],
        ["--debug", "--debug", "tool"],
        ["--target-dir=", "tool"],
        [""],
        ["--json=1", "tool"],
    ],
)
def test_a_bad_line_is_exit_2_and_does_no_work(
    repo: Path, monkeypatch: pytest.MonkeyPatch, words: list[str]
) -> None:
    marker = repo.parent / "cargo-ran"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    done = _run_cli(repo, *words)
    assert done.returncode == 2
    assert not marker.exists()


def test_a_refusal_answers_one_error_document(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json

    _building_cargo(repo, monkeypatch)
    done = _run_cli(repo, "--json", "nope")
    assert done.returncode == 1
    document = json.loads(done.stdout)
    assert document["schema"] == "build-stamped-error/v1"
    assert document["exit_code"] == 1
    assert "no input table entry for nope" in document["message"]
    assert document["message"] in done.stderr
    usage = _run_cli(repo, "--json", "tool", "tool")
    assert usage.returncode == 2
    assert json.loads(usage.stdout)["exit_code"] == 2


def test_help_names_the_document_and_the_exits(repo: Path) -> None:
    done = subprocess.run(
        [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"), "--help"],
        capture_output=True, text=True,
    )
    assert done.returncode == 0
    for words in ("build-stamped/v1", "Exit 0", "exit 1", "exit 2", "130",
                  "Cargo reports building", "Examples:"):
        assert words in done.stdout, words
    # Blanking covers the list the script owns, and even there a
    # forced entry wins. The help mustn't promise either away.
    flat = " ".join(done.stdout.split())
    for words in ("provenance names this script owns arrive blank",
                  "a forced [env] entry in the caller's Cargo home still wins",
                  "a name this script hasn't listed carries no such promise"):
        assert words in flat, words


def test_a_closed_stdout_builds_nothing(repo: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    marker = repo.parent / "cargo-ran"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    done = subprocess.run(
        [sys.executable, "-c",
         "import os, sys; os.close(1); "
         f"sys.argv = ['build-stamped', '--root', {str(repo)!r}, 'tool']; "
         "import runpy; "
         f"runpy.run_path({str(AU_ROOT / 'scripts/build_stamped.py')!r}, run_name='__main__')"],
        capture_output=True, text=True, env=dict(os.environ),
    )
    assert done.returncode == 2
    assert not marker.exists()


def test_an_interrupt_during_cargo_is_130_with_no_stamp(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json
    import signal as signal_module

    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    marker = repo.parent / "cargo-sleeping"
    _fake_cargo(repo, monkeypatch, f"touch {marker}\nexec sleep 30\n")
    child = subprocess.Popen(
        [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"),
         "--root", str(repo), "--json", "tool"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        env=dict(os.environ),
    )
    for _ in range(600):
        if marker.exists() or child.poll() is not None:
            break
        import time; time.sleep(0.05)
    assert marker.exists()
    child.send_signal(signal_module.SIGINT)
    stdout, stderr = child.communicate(timeout=60)
    assert child.returncode == 130, stderr
    assert json.loads(stdout)["exit_code"] == 130
    assert not (repo / "rs/target/release/tool.provenance").exists()
    assert "Traceback" not in stderr


def test_a_full_stdout_is_exit_2_after_the_stamps_land(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(repo, monkeypatch)
    with open("/dev/full", "wb") as full:
        done = subprocess.run(
            [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"),
             "--root", str(repo), "--json", "tool"],
            stdout=full, stderr=subprocess.PIPE, text=True, env=dict(os.environ),
        )
    assert done.returncode == 2
    assert (repo / "rs/target/release/tool.provenance").is_file()


def test_the_helper_refuses_a_binary_named_twice_or_none(repo: Path) -> None:
    before = build_stamped.package_snapshot(repo, "tool")
    assert before is not None
    binary = repo / "rs/target/release/tool"
    binary.parent.mkdir(parents=True)
    binary.write_text("built\n")
    binary.chmod(0o755)
    with pytest.raises(build_stamped.Refusal, match="twice"):
        build_stamped.stamp_after_build(repo, "tool", [binary, binary], before)
    with pytest.raises(build_stamped.Refusal, match="no binaries"):
        build_stamped.stamp_after_build(repo, "tool", [], before)


def test_the_debug_profile_stamps_the_debug_binary(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(repo, monkeypatch)
    stamps = build_stamped.build(repo, ["other"], True, repo / "rs/target")
    assert stamps == [repo / "rs/target/debug/other.provenance"]


def test_a_directory_where_a_stamp_belongs_is_named_not_ignored(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    marker = repo.parent / "cargo-ran"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    (repo / "rs/target/release/tool.provenance").mkdir(parents=True)
    with pytest.raises(build_stamped.Refusal, match="wouldn't remove"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not marker.exists()


def test_a_read_only_stdout_builds_nothing(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    marker = repo.parent / "cargo-ran"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    readable = os.open(repo / "rs/Cargo.toml", os.O_RDONLY)
    try:
        done = subprocess.run(
            [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"),
             "--root", str(repo), "tool"],
            stdout=readable, stderr=subprocess.PIPE, text=True,
            env=dict(os.environ),
        )
    finally:
        os.close(readable)
    assert done.returncode == 2
    assert not marker.exists()


# --- #3415 delta: what Cargo reports, and what the environment can't say --
#
# The cold review drove a real Cargo whose Cargo-home config set
# build.target, and the script stamped a stale binary, because it had
# guessed where to look. These cases keep the answers: the reported
# artifact is the binary, another tree's Git pointers don't reach
# the work and the provenance names the script owns arrive blank,
# the index bits count as dirt, and an interrupt is reported from
# the directory.


def _target_parsing_cargo() -> str:
    return (
        'target=""\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --target-dir) target="$2"; shift 2;;\n'
        '  --package) packages="$packages $2"; shift 2;;\n'
        "  *) shift;; esac; done\n"
    )


def test_a_cargo_home_config_stamps_the_fresh_binary_it_diverted(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A config in the caller's Cargo home decides build.target on its
    # own, whatever environment the script clears. The fake answers
    # that question the way the real Cargo in the review did.
    stale = repo / "rs/target/release/tool"
    stale.parent.mkdir(parents=True)
    stale.write_text("a stale binary from an older checkout\n")
    stale.chmod(0o755)
    stale.with_name("tool.provenance").write_text("an old stamp\n")
    triple = repo / "rs/target/some-triple/release"
    triple.mkdir(parents=True)
    (triple / "tool.provenance").write_text("an old stamp under the triple\n")
    home = repo.parent / "cargo-home"
    home.mkdir()
    (home / "config.toml").write_text('[build]\ntarget = "some-triple"\n')
    monkeypatch.setenv("CARGO_HOME", str(home))
    _fake_cargo(
        repo, monkeypatch,
        _target_parsing_cargo()
        + '[ -f "$CARGO_HOME/config.toml" ] && target="$target/some-triple"\n'
        'mkdir -p "$target/release"\n'
        'for p in $packages; do printf "fresh\\n" > "$target/release/$p"; '
        'chmod +x "$target/release/$p"; artifact "$p" "$target/release/$p"; done\n',
    )
    stamps = build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert stamps == [triple / "tool.provenance"]
    assert (triple / "tool").read_text() == "fresh\n"
    assert _fields(triple / "tool")["git_head"] == _git(repo, "rev-parse", "HEAD")
    # The stale binary kept its bytes and lost its stamp, in both shapes.
    assert stale.read_text() == "a stale binary from an older checkout\n"
    assert not stale.with_name("tool.provenance").exists()


@pytest.mark.parametrize("kind", ["none", "twice", "outside", "manifest"])
def test_a_binary_cargo_didnt_report_exactly_refuses(
    repo: Path, monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    # Looking nowhere is only honest if the answer is judged whole: no
    # report, two reports, a binary outside the target directory this
    # build named, and another package's manifest all stamp nothing.
    old = repo / "rs/target/release/tool.provenance"
    old.parent.mkdir(parents=True)
    old.write_text("an old stamp\n")
    write = (
        'mkdir -p "$target/release"; printf "built\\n" > "$target/release/tool"; '
        'chmod +x "$target/release/tool"\n'
    )
    bodies = {
        "none": write,
        "twice": write + 'artifact tool "$target/release/tool"\n'
        'artifact tool "$target/release/tool"\n',
        "outside": write + f'mkdir -p {repo.parent}/elsewhere/release; '
        f'printf "built\\n" > {repo.parent}/elsewhere/release/tool; '
        f'chmod +x {repo.parent}/elsewhere/release/tool; '
        f'artifact tool {repo.parent}/elsewhere/release/tool\n',
        "manifest": write + 'artifact other "$target/release/tool"\n',
    }
    _fake_cargo(repo, monkeypatch, _target_parsing_cargo() + bodies[kind])
    with pytest.raises(build_stamped.Refusal):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not old.exists()


def test_cargo_diagnostics_reach_stderr_and_the_document_stays_alone(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json

    _building_cargo(
        repo, monkeypatch,
        "printf '%s\\n' "
        '\'{"reason":"compiler-message","message":{"rendered":"warning: shaped\\\\n"}}\'\n',
    )
    done = _run_cli(repo, "--json", "tool")
    assert done.returncode == 0, done.stderr
    assert "warning: shaped" in done.stderr
    assert "compiler-message" not in done.stderr
    assert json.loads(done.stdout)["schema"] == "build-stamped/v1"


def test_another_trees_git_pointers_cant_name_the_commit(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    other = repo.parent / "another-checkout"
    subprocess.run(["git", "clone", "-q", str(repo), str(other)], check=True)
    _git(other, "config", "user.email", "test@example.invalid")
    _git(other, "config", "user.name", "test")
    _git(other, "commit", "-q", "--allow-empty", "-m", "another tree")
    head = _git(repo, "rev-parse", "HEAD")
    assert _git(other, "rev-parse", "HEAD") != head
    for name, value in (
        ("GIT_DIR", str(other / ".git")),
        ("GIT_WORK_TREE", str(other)),
        ("GIT_INDEX_FILE", str(other / ".git/index")),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.excludesFile"),
        ("GIT_CONFIG_VALUE_0", str(other / "excludes")),
    ):
        monkeypatch.setenv(name, value)
    assert build_stamped.head_commit(repo) == head
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert _fields(repo / "rs/target/release/tool")["git_head"] == head


def test_owned_and_inherited_source_names_arrive_blank(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The reader prefers an embedded commit over the stamp, so the
    # provenance names the script owns arrive blank -- set and empty,
    # since an unforced [env] entry in a Cargo home config only fills
    # in a name that isn't there. An inherited name carrying a known
    # suffix is blanked too; that's WHATEVER_SOURCE_DIRTY here, and it
    # isn't a promise about a name nobody has listed.
    record = repo.parent / "source-env.txt"
    monkeypatch.setenv("MERGE_QUEUE_SOURCE_COMMIT", "0" * 40)
    monkeypatch.setenv("WHATEVER_SOURCE_DIRTY", "1")
    monkeypatch.setenv("AGENTCTL_SOURCE_FP", "f" * 64)
    _building_cargo(
        repo, monkeypatch,
        'printf "%s|%s|%s|%s" "${MERGE_QUEUE_SOURCE_COMMIT-unset}" '
        '"${WHATEVER_SOURCE_DIRTY-unset}" "${AGENTCTL_SOURCE_FP-unset}" '
        f'"${{DAGRUN_SOURCE_COMMIT-unset}}" > {record}\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert record.read_text() == "|||"


@pytest.mark.parametrize("flag", ["--assume-unchanged", "--skip-worktree"])
def test_an_index_bit_doesnt_hide_an_edited_input(repo: Path, flag: str) -> None:
    _git(repo, "update-index", flag, "rs/tool/src/lib.rs")
    (repo / "rs/tool/src/lib.rs").write_text("edited but the index looks away\n")
    assert _git(repo, "status", "--porcelain") == ""
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert _fields(repo / "rs/target/release/tool")["dirty"] == "1"


def _with_submodule(repo: Path) -> Path:
    sub = repo.parent / "subsrc"
    sub.mkdir()
    (sub / "lib.rs").write_text("v1\n")
    _git(sub, "init", "-q")
    _git(sub, "config", "user.email", "test@example.invalid")
    _git(sub, "config", "user.name", "test")
    _git(sub, "add", "-A")
    _git(sub, "commit", "-q", "-m", "sub")
    table = repo / "rs/build-stamp/inputs.tsv"
    table.write_text(table.read_text().replace("rs/dep ", "rs/dep rs/sub "))
    _git(repo, "-c", "protocol.file.allow=always", "submodule", "add", "-q",
         str(sub), "rs/sub")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "submodule")
    return repo


def test_a_submodules_bytes_are_part_of_the_window(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _with_submodule(repo)
    paths = build_stamped.read_inputs(repo)["tool"][1]
    (repo / "rs/sub/lib.rs").write_text("dirty v2\n")
    before = build_stamped.snapshot(repo, paths)
    (repo / "rs/sub/lib.rs").write_text("dirty v3, different bytes\n")
    # The status line stands still across that edit; the snapshot can't.
    assert build_stamped.snapshot(repo, paths) != before
    _building_cargo(
        repo, monkeypatch, f'printf "dirty v4 raced\\n" > {repo}/rs/sub/lib.rs\n'
    )
    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/release/tool.provenance").exists()


def test_an_index_bit_in_a_submodule_and_an_uninitialised_one(repo: Path) -> None:
    _with_submodule(repo)
    _git(repo / "rs/sub", "update-index", "--assume-unchanged", "lib.rs")
    (repo / "rs/sub/lib.rs").write_text("edited behind the bit\n")
    paths = build_stamped.read_inputs(repo)["tool"][1]
    assert build_stamped.snapshot(repo, paths)[1] is True
    clone = repo.parent / "clone"
    subprocess.run(["git", "clone", "-q", str(repo), str(clone)], check=True)
    # Asking Git in an uninitialised gitlink would walk up and report
    # the parent; the state says what it is instead.
    assert build_stamped._gitlink_state(clone / "rs/sub") == (False, b"uninitialised")
    assert build_stamped.snapshot(clone, paths)[1] is False


@pytest.mark.parametrize("listed", ["rs/gone", ".git/config"])
def test_an_input_that_names_nothing_refuses(repo: Path, listed: str) -> None:
    table = repo / "rs/build-stamp/inputs.tsv"
    table.write_text(table.read_text().replace("rs/dep ", f"rs/dep {listed} "))
    paths = build_stamped.read_inputs(repo)["tool"][1]
    with pytest.raises(build_stamped.Refusal, match="names nothing"):
        build_stamped.snapshot(repo, paths)


def test_an_unreadable_input_refuses(repo: Path) -> None:
    if os.geteuid() == 0:
        pytest.skip("root reads it anyway")
    source = repo / "rs/tool/src/lib.rs"
    source.chmod(0o200)
    try:
        paths = build_stamped.read_inputs(repo)["tool"][1]
        with pytest.raises(build_stamped.Refusal, match="cannot read the build input"):
            build_stamped.snapshot(repo, paths)
    finally:
        source.chmod(0o644)


def test_an_edit_during_the_final_rehash_still_refuses(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The binaries re-hash first and the snapshot comes last, because
    # the reader's hash covers a binary that moves afterwards and
    # nothing covers an input that does.
    _building_cargo(repo, monkeypatch)
    real = build_stamped._judge_binary
    calls: list[int] = []

    def judge(binary: Path) -> str:
        calls.append(1)
        answer = str(real(binary))
        if len(calls) == 2:
            (repo / "rs/tool/src/lib.rs").write_text("edited in the rehash\n")
        return answer

    monkeypatch.setattr(build_stamped, "_judge_binary", judge)
    with pytest.raises(build_stamped.Refusal, match="moved during the build"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/release/tool.provenance").exists()


def _main(
    repo: Path, capfd: pytest.CaptureFixture[str], *words: str
) -> tuple[int, str, str]:
    code = int(build_stamped.main(["--root", str(repo), *words]))
    out, err = capfd.readouterr()
    return code, out, err


def test_an_interrupt_at_the_end_of_the_clear_reads_the_directory(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    _building_cargo(repo, monkeypatch)
    for name in ("tool", "other"):
        stamp = repo / f"rs/target/release/{name}.provenance"
        stamp.parent.mkdir(parents=True, exist_ok=True)
        stamp.write_text("an old stamp\n")
    real = build_stamped._clear_stamps
    firings: list[int] = []

    def clear_then_signal(stamps: object) -> object:
        left = real(stamps)
        firings.append(1)
        if len(firings) == 1:
            raise KeyboardInterrupt
        return left

    monkeypatch.setattr(build_stamped, "_clear_stamps", clear_then_signal)
    code, _out, err = _main(repo, capfd, "--json", "tool", "other")
    assert code == 130
    assert "no stamp this run owns remains" in err
    assert "no stamp changed" not in err
    assert not list((repo / "rs/target/release").glob("*.provenance"))


def test_an_interrupt_midway_through_the_clear_finishes_it(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    _building_cargo(repo, monkeypatch)
    for name in ("tool", "other"):
        stamp = repo / f"rs/target/release/{name}.provenance"
        stamp.parent.mkdir(parents=True, exist_ok=True)
        stamp.write_text("an old stamp\n")
    real_unlink = Path.unlink
    firings: list[int] = []

    def unlink_then_signal(self: Path, *args: object, **kwargs: object) -> None:
        real_unlink(self, *args, **kwargs)  # type: ignore[arg-type]
        firings.append(1)
        if len(firings) == 1:
            raise KeyboardInterrupt

    monkeypatch.setattr(Path, "unlink", unlink_then_signal)
    code, _out, err = _main(repo, capfd, "tool", "other")
    assert code == 130
    assert "no stamp this run owns remains" in err
    assert not list((repo / "rs/target/release").glob("*.provenance"))


def test_an_interrupt_before_any_stamp_could_change_says_so(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    stamp = repo / "rs/target/release/tool.provenance"
    before = stamp.read_text()

    def signal(root: Path, paths: list[str]) -> tuple[str, bool, str]:
        raise KeyboardInterrupt

    monkeypatch.setattr(build_stamped, "snapshot", signal)
    code, _out, err = _main(repo, capfd, "tool")
    assert code == 130
    assert "no stamp changed" in err
    assert stamp.read_text() == before


def test_an_interrupt_while_printing_a_proved_build_keeps_its_stamps(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    _building_cargo(repo, monkeypatch)

    def signal(*args: object, **kwargs: object) -> bool:
        raise KeyboardInterrupt

    monkeypatch.setattr(build_stamped, "_emit", signal)
    code, _out, err = _main(repo, capfd, "--json", "tool")
    assert code == 130
    assert "proved" in err and "weren't proven" not in err
    assert _fields(repo / "rs/target/release/tool")["git_head"] == _git(
        repo, "rev-parse", "HEAD"
    )


def test_an_interrupt_inside_mkstemp_leaves_no_staging(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    import tempfile

    _building_cargo(repo, monkeypatch)
    real = tempfile.mkstemp

    def make_then_signal(
        suffix: str | None = None, prefix: str | None = None,
        dir: str | Path | None = None, text: bool = False,
    ) -> tuple[int, str]:
        fd, _name = real(suffix=suffix, prefix=prefix, dir=dir, text=text)
        os.close(fd)
        raise KeyboardInterrupt

    monkeypatch.setattr(build_stamped.tempfile, "mkstemp", make_then_signal)
    code, _out, err = _main(repo, capfd, "tool")
    assert code == 130
    assert "no stamp this run owns remains" in err
    assert not list((repo / "rs/target/release").glob(".*.tmp"))
    assert not (repo / "rs/target/release/tool.provenance").exists()


def test_an_interrupt_to_a_full_stdout_is_still_130(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import signal as signal_module
    import time

    marker = repo.parent / "cargo-sleeping-full"
    _fake_cargo(repo, monkeypatch, f"touch {marker}\nexec sleep 30\n")
    with open("/dev/full", "wb") as full:
        child = subprocess.Popen(
            [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"),
             "--root", str(repo), "--json", "tool"],
            stdout=full, stderr=subprocess.PIPE, text=True, env=dict(os.environ),
        )
        for _ in range(600):
            if marker.exists() or child.poll() is not None:
                break
            time.sleep(0.05)
        assert marker.exists()
        child.send_signal(signal_module.SIGINT)
        _out, err = child.communicate(timeout=60)
    assert child.returncode == 130, err
    assert "interrupted" in err


def test_a_relative_toolchain_survives_the_move_to_the_root(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for name in ("rustc-wrapper", "wrapper"):
        program = repo / name
        program.write_text("#!/bin/sh\nexit 0\n")
        program.chmod(0o755)
    monkeypatch.chdir(repo)
    monkeypatch.setenv("RUSTC", "./rustc-wrapper")
    monkeypatch.setenv("RUSTC_WRAPPER", "./wrapper")
    monkeypatch.setenv("CARGO_HOME", "relative-cargo-home")
    monkeypatch.setenv("RUSTUP_HOME", "relative-rustup-home")
    record = repo.parent / "toolchain.txt"
    _building_cargo(
        repo, monkeypatch,
        'printf "%s\\n%s\\n%s\\n%s\\n" "$RUSTC" "$RUSTC_WRAPPER" '
        f'"$CARGO_HOME" "$RUSTUP_HOME" > {record}\n'
        '[ -x "$RUSTC" ] && [ -x "$RUSTC_WRAPPER" ] || exit 101\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    lines = record.read_text().splitlines()
    assert lines == [
        str(repo / "rustc-wrapper"), str(repo / "wrapper"),
        str(repo / "relative-cargo-home"), str(repo / "relative-rustup-home"),
    ]


def test_a_cargo_on_a_relative_path_entry_still_spawns(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import shutil

    real = _building_cargo(repo, monkeypatch)
    work = repo.parent / "work"
    work.mkdir()
    shutil.copy(real, work / "cargo")
    (work / "cargo").chmod(0o755)
    monkeypatch.chdir(work)
    monkeypatch.setenv("CARGO", "cargo")
    monkeypatch.setenv("PATH", ".:" + os.defpath)
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert (repo / "rs/target/release/tool.provenance").is_file()


def test_a_relative_cargo_symlink_keeps_the_name_it_was_given(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Following the last link turns a rustup proxy named cargo into
    # rustup, which is a different program answering a different name.
    record = repo.parent / "argv0.txt"
    real = _building_cargo(repo, monkeypatch, f'printf "%s" "$0" > {record}\n')
    link = repo.parent / "link"
    link.mkdir()
    (link / "cargo").symlink_to(real)
    monkeypatch.chdir(repo.parent)
    monkeypatch.setenv("CARGO", "link/cargo")
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert Path(record.read_text()).name == "cargo"


def test_a_missing_compiler_keeps_the_old_stamp(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    stamp = repo / "rs/target/release/tool.provenance"
    before = stamp.read_text()
    monkeypatch.setenv("RUSTC", "./no-such-rustc")
    with pytest.raises(build_stamped.Refusal, match="RUSTC"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert stamp.read_text() == before


def test_the_helper_names_its_refusals(repo: Path) -> None:
    before = build_stamped.package_snapshot(repo, "tool")
    assert before is not None
    binary = repo / "rs/target/release/tool"
    other = repo / "rs/target/release/other"
    binary.parent.mkdir(parents=True)
    for path in (binary, other):
        path.write_text("built\n")
        path.chmod(0o755)
    alias = repo / "rs/target/../target/release/tool"
    with pytest.raises(build_stamped.Refusal, match="twice"):
        build_stamped.stamp_after_build(repo, "tool", [binary, alias], before)
    binary.chmod(0o644)
    with pytest.raises(build_stamped.Refusal, match="isn't executable"):
        build_stamped.stamp_after_build(repo, "tool", [binary], before)
    binary.chmod(0o755)
    (repo / "rs/target/release/other.provenance").mkdir()
    with pytest.raises(build_stamped.Refusal, match="cannot land the stamps"):
        build_stamped.stamp_after_build(repo, "tool", [binary, other], before)
    assert not (repo / "rs/target/release/tool.provenance").exists()
    assert not list((repo / "rs/target/release").glob(".*.tmp"))


@pytest.mark.parametrize(
    "words",
    [
        ["--json", "--json", "tool"],
        ["--target-dir", ".git/evil", "tool"],
        ["--target-dir", "afile", "tool"],
    ],
)
def test_a_target_or_line_that_cant_be_a_build_refuses(
    repo: Path, monkeypatch: pytest.MonkeyPatch, words: list[str]
) -> None:
    marker = repo.parent / "cargo-ran-target"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    (repo / "afile").write_text("x\n")
    words = [
        str(repo / word) if word in (".git/evil", "afile") else word for word in words
    ]
    done = _run_cli(repo, *words)
    assert done.returncode in (1, 2)
    assert not marker.exists()
    assert not (repo / ".git/evil").exists()
    if "--json" in words:
        assert done.returncode == 2
    if any(word.endswith("afile") for word in words):
        assert "isn't a directory" in done.stderr


# --- #3415 second delta: both spellings, and a directory read again -----
#
# The delta review reached the same two findings through the other door.
# A binary reads a `_BUILD_` name for itself, so blanking only the
# documented `_SOURCE_` half of the owned names left a foreign
# commit in the bytes beside a correct stamp, and the cleanup scan
# was older than the build it reported on,
# so a triple Cargo created mid-build kept whatever stamp stood there.


def test_the_blanked_names_cover_three_literal_shapes_under_rs() -> None:
    # A blunder guard for a package copying the established pattern,
    # and only that. The scan reads Rust files in the package
    # directories under rs/, rs/target aside (a nested target and a
    # literal in a comment both count, so it errs toward failing), and
    # it knows three literal shapes: option_env!("NAME"),
    # cargo:rustc-env=NAME, and a build script's SOURCE constants. No
    # suffix filter on the first, since a census that only looked for
    # known suffixes would miss the next spelling of that pattern.
    # What slips past it is a list of examples, not the rest in
    # full: a name built with concat!, env!, cargo::rustc-env=, a
    # formatted cargo:rustc-env={}, a build script's literal
    # env::var, a renamed constant, a brace-delimited literal such
    # as option_env! {"NEWTOOL_SOURCE_COMMIT"}, a raw string, a
    # lowercase name, `pub const SOURCE_COMMIT` and
    # `const SOURCE_COMMIT: &'static str` are the ones the reviews
    # have named so far. Rust outside rs/ is outside it too --
    # vibe-talk's VIBE_TALK_BUILD_SHA, which this script can't build.
    # Review owns anything outside the three shapes, the examples
    # included; this test mustn't talk anyone out of checking.
    found: set[str] = set()
    for package in sorted((AU_ROOT / "rs").iterdir()):
        if package.name == "target" or not package.is_dir():
            continue
        for source in package.rglob("*.rs"):
            text = source.read_text(encoding="utf-8", errors="replace")
            found.update(re.findall(r'option_env!\("([A-Z0-9_]+)"\)', text))
            found.update(re.findall(r"cargo:rustc-env=([A-Z0-9_]+)", text))
            if source.name == "build.rs":
                found.update(
                    re.findall(r'(?m)^const SOURCE[A-Z_]*: &str = "([A-Z0-9_]+)";', text)
                )
    assert "MERGE_QUEUE_BUILD_COMMIT" in found  # the scan really read rs/
    assert "FARMD_SOURCE_COMMIT" in found  # the direct pair the old list missed
    assert found <= set(build_stamped._PROVENANCE_ENV), sorted(
        found - set(build_stamped._PROVENANCE_ENV)
    )


def test_owned_and_inherited_build_names_arrive_blank(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Cargo passes the inherited environment to rustc, and an
    # unforced [env] entry fills in a name the environment doesn't
    # carry at all. The owned names are set anyway, so the entry
    # can't fill one of them; a forced entry still would. The fake
    # answers both the way the real Cargo in the review did:
    # `${name=value}` assigns only when it's unset.
    record = repo.parent / "build-env.txt"
    monkeypatch.setenv("MERGE_QUEUE_BUILD_COMMIT", "a" * 40)
    monkeypatch.setenv("MERGE_QUEUE_BUILD_DIRTY", "1")
    monkeypatch.setenv("WHATEVER_BUILD_COMMIT", "c" * 40)
    monkeypatch.setenv("AGENTCTL_BUILD_SOURCE_FP", "f" * 64)
    monkeypatch.delenv("DAGRUN_BUILD_COMMIT", raising=False)
    monkeypatch.delenv("AGENTCTL_BUILD_SOURCE_COMMIT", raising=False)
    monkeypatch.delenv("AGENTCTL_BUILD_SOURCE_DIRTY", raising=False)
    _building_cargo(
        repo, monkeypatch,
        ': "${DAGRUN_BUILD_COMMIT=' + "b" * 40 + '}"\n'
        ': "${AGENTCTL_BUILD_SOURCE_COMMIT=' + "b" * 40 + '}"\n'
        ': "${AGENTCTL_BUILD_SOURCE_DIRTY=1}"\n'
        'printf "%s|%s|%s|%s|%s|%s|%s" "${MERGE_QUEUE_BUILD_COMMIT-unset}" '
        '"${MERGE_QUEUE_BUILD_DIRTY-unset}" "${WHATEVER_BUILD_COMMIT-unset}" '
        '"${AGENTCTL_BUILD_SOURCE_FP-unset}" "${DAGRUN_BUILD_COMMIT-unset}" '
        '"${AGENTCTL_BUILD_SOURCE_COMMIT-unset}" '
        f'"${{AGENTCTL_BUILD_SOURCE_DIRTY-unset}}" > {record}\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert record.read_text() == "||||||"


def test_an_interrupt_in_a_triple_cargo_just_created_reads_the_directory(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import signal as signal_module
    import time

    marker = repo.parent / "cargo-in-new-triple"
    _fake_cargo(
        repo, monkeypatch,
        _target_parsing_cargo()
        + 'mkdir -p "$target/new-triple/release"\n'
        'printf "fresh\\n" > "$target/new-triple/release/tool"\n'
        'chmod +x "$target/new-triple/release/tool"\n'
        'printf "a foreign stamp\\n" > "$target/new-triple/release/tool.provenance"\n'
        'artifact tool "$target/new-triple/release/tool"\n'
        f"touch {marker}\nexec sleep 30\n",
    )
    child = subprocess.Popen(
        [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"),
         "--root", str(repo), "--json", "tool"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        env=dict(os.environ),
    )
    for _ in range(600):
        if marker.exists() or child.poll() is not None:
            break
        time.sleep(0.05)
    assert marker.exists()
    child.send_signal(signal_module.SIGINT)
    _stdout, stderr = child.communicate(timeout=60)
    assert child.returncode == 130, stderr
    # The words and the directory agree, which they didn't when the
    # interrupt discarded the only list that named this triple.
    assert "no stamp this run owns remains" in stderr
    assert not (repo / "rs/target/new-triple/release/tool.provenance").exists()


def test_a_failure_before_any_artifact_clears_a_planted_stamp(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_cargo(
        repo, monkeypatch,
        _target_parsing_cargo()
        + 'mkdir -p "$target/new-triple/release"\n'
        'printf "a foreign stamp\\n" > "$target/new-triple/release/tool.provenance"\n'
        "exit 101\n",
    )
    with pytest.raises(build_stamped.Refusal, match="nothing stamped"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/new-triple/release/tool.provenance").exists()


def test_a_sibling_planted_during_a_success_doesnt_survive_it(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(
        repo, monkeypatch,
        'mkdir -p "$target/sibling/release" "$target/release/deps"\n'
        'printf "foreign\\n" > "$target/sibling/release/tool.provenance"\n'
        'printf "debug\\n" > "$target/debug/tool.provenance"\n'
        'printf "other\\n" > "$target/release/other.provenance"\n'
        'printf "deps\\n" > "$target/release/deps/tool.provenance"\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert (repo / "rs/target/release/tool.provenance").is_file()
    assert not (repo / "rs/target/sibling/release/tool.provenance").exists()
    # The claim is this profile and these names, so the rest stands.
    assert (repo / "rs/target/debug/tool.provenance").is_file()
    assert (repo / "rs/target/release/other.provenance").is_file()
    assert (repo / "rs/target/release/deps/tool.provenance").is_file()


def test_a_sibling_planted_while_the_binaries_rehash_doesnt_survive(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(repo, monkeypatch)
    real = build_stamped._judge_binary
    calls: list[int] = []

    def judge(binary: Path) -> str:
        calls.append(1)
        answer = str(real(binary))
        if len(calls) == 2:
            sibling = repo / "rs/target/late/release"
            sibling.mkdir(parents=True)
            (sibling / "tool.provenance").write_text("foreign\n")
        return answer

    monkeypatch.setattr(build_stamped, "_judge_binary", judge)
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/late/release/tool.provenance").exists()
    assert (repo / "rs/target/release/tool.provenance").is_file()


def test_a_sibling_that_wont_go_stops_the_publish(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _building_cargo(
        repo, monkeypatch, 'mkdir -p "$target/sibling/release/tool.provenance"\n'
    )
    with pytest.raises(build_stamped.Refusal, match="wouldn't remove"):
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert not (repo / "rs/target/release/tool.provenance").exists()


def test_a_symlinked_triple_is_one_stamp_not_two(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Cleanup of everything unproved must not take the proved stamp
    # with it through the alias that names the same file.
    triple = repo / "rs/target/real-triple"
    triple.mkdir(parents=True)
    (repo / "rs/target/alias").symlink_to(triple, target_is_directory=True)
    _fake_cargo(
        repo, monkeypatch,
        _target_parsing_cargo()
        + 'mkdir -p "$target/real-triple/release"\n'
        'printf "fresh\\n" > "$target/real-triple/release/tool"\n'
        'chmod +x "$target/real-triple/release/tool"\n'
        'artifact tool "$target/real-triple/release/tool"\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert _fields(triple / "release/tool")["git_head"] == _git(repo, "rev-parse", "HEAD")


@pytest.mark.parametrize("place", ["a/b/release", ""])
def test_a_reported_binary_outside_the_owned_shapes_refuses(
    repo: Path, monkeypatch: pytest.MonkeyPatch, place: str
) -> None:
    # A depth Cargo doesn't use, and a target directory that happens to
    # be named release with the binary directly in it. Cleanup wouldn't
    # look in either place, so the run won't publish there.
    target_dir = repo / "rs/target" if place else repo / "rs/release"
    _fake_cargo(
        repo, monkeypatch,
        _target_parsing_cargo()
        + (f'mkdir -p "$target/{place}"\n' if place else 'mkdir -p "$target"\n')
        + f'printf "built\\n" > "$target/{place + "/" if place else ""}tool"\n'
        + f'chmod +x "$target/{place + "/" if place else ""}tool"\n'
        + f'printf "old\\n" > "$target/{place + "/" if place else ""}tool.provenance"\n'
        + f'artifact tool "$target/{place + "/" if place else ""}tool"\n',
    )
    with pytest.raises(build_stamped.Refusal, match="isn't a release binary"):
        build_stamped.build(repo, ["tool"], False, target_dir)
    assert not (target_dir / place / "tool.provenance").exists()


def test_a_populated_uninitialised_gitlink_is_dirty_and_moves(repo: Path) -> None:
    _with_submodule(repo)
    clone = repo.parent / "clone"
    subprocess.run(["git", "clone", "-q", str(repo), str(clone)], check=True)
    paths = build_stamped.read_inputs(clone)["tool"][1]
    assert build_stamped.snapshot(clone, paths)[1] is False
    stray = clone / "rs/sub/lib.rs"
    stray.write_text("a stray file where the submodule would be\n")
    (clone / "rs/sub/more").mkdir()
    (clone / "rs/sub/more/x.rs").write_text("nested\n")
    populated = build_stamped.snapshot(clone, paths)
    assert populated[1] is True
    stray.write_text("a complete change Git status says nothing about\n")
    assert build_stamped.snapshot(clone, paths) != populated


def test_an_edit_reverted_between_snapshots_is_the_stated_limit(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # No builder without filesystem isolation closes this, so the help
    # and the issue name it plainly instead of implying the final
    # snapshot is the whole residual.
    source = repo / "rs/tool/src/lib.rs"
    original = source.read_text()
    _building_cargo(
        repo, monkeypatch,
        f'printf "edited\\n" > {source}\n'
        f"cat > {source} <<'EOF'\n{original}EOF\n",
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    assert _fields(repo / "rs/target/release/tool")["dirty"] == "0"
    done = subprocess.run(
        [sys.executable, str(AU_ROOT / "scripts/build_stamped.py"), "--help"],
        capture_output=True, text=True,
    )
    assert "reverted between two snapshots" in done.stdout
    assert "deps/" in done.stdout  # the cleanup claim keeps its scope


def test_an_abbreviated_flag_and_an_empty_home_do_no_harm(
    repo: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import shlex
    import shutil

    done = _run_cli(repo, "--jso", "tool")
    assert done.returncode == 2
    # Git gets the same rule Cargo does, and the case has to say so on
    # any host rather than only where some program happens to write a
    # cache into the empty path. A git shim first on PATH records all
    # three names as every Git call actually saw them before it execs
    # the Git that was there beforehand, which is the portable half:
    # an empty value records as an empty field wherever this runs.
    # The build also stands in a fresh empty directory, so a stray of
    # any shape reddens the case whoever writes it.
    found = shutil.which("git")
    assert found is not None
    real_git = Path(found).absolute()  # named before the chdir below
    git_record = tmp_path / "git-homes.txt"
    shim_dir = tmp_path / "git-shim"
    shim_dir.mkdir()
    shim = shim_dir / "git"
    shim.write_text(
        "#!/bin/sh\n"
        f'printf "%s|%s|%s\\n" "${{HOME-unset}}" "${{TMPDIR-unset}}" '
        f'"${{XDG_CONFIG_HOME-unset}}" >> {shlex.quote(str(git_record))}\n'
        f'exec {shlex.quote(str(real_git))} "$@"\n'
    )
    shim.chmod(0o755)
    standing = tmp_path / "standing"
    standing.mkdir()
    record = repo.parent / "homes.txt"
    monkeypatch.setenv(
        "PATH", str(shim_dir) + os.pathsep + os.environ.get("PATH", os.defpath)
    )
    monkeypatch.setenv("HOME", "")
    monkeypatch.setenv("TMPDIR", "")
    monkeypatch.setenv("XDG_CONFIG_HOME", "")
    monkeypatch.chdir(standing)
    _building_cargo(
        repo, monkeypatch,
        f'printf "%s|%s|%s" "${{HOME-unset}}" "${{TMPDIR-unset}}" '
        f'"${{XDG_CONFIG_HOME-unset}}" > {record}\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    git_homes = git_record.read_text().splitlines()
    assert git_homes and set(git_homes) == {"unset|unset|unset"}
    assert list(standing.iterdir()) == []
    assert record.read_text() == "unset|unset|unset"
    # A relative value freezes to the caller rather than passing
    # through, because git -C moves before Git reads configuration:
    # left alone, relhome would name a directory inside the checkout
    # for the outer tree and a different one again for a submodule in
    # the same snapshot, while Cargo, which runs from the filesystem
    # root, already froze its homes to where the caller stands. This
    # phase stands outside the checkout in its own directory, since a
    # host Git may legitimately write its cache under the reltmp the
    # caller named, and the shim's spelling is what reds it wherever
    # it runs: every Git call has to record the caller's absolute
    # paths, and Cargo has to record the same ones.
    caller = tmp_path / "caller"
    for name in ("relhome", "reltmp", "relxdg"):
        (caller / name).mkdir(parents=True)
    git_record.unlink()
    monkeypatch.setenv("HOME", "relhome")
    monkeypatch.setenv("TMPDIR", "reltmp")
    monkeypatch.setenv("XDG_CONFIG_HOME", "relxdg")
    monkeypatch.chdir(caller)
    want = "|".join(
        str(Path.cwd() / name) for name in ("relhome", "reltmp", "relxdg")
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    git_homes = git_record.read_text().splitlines()
    assert git_homes and set(git_homes) == {want}
    assert record.read_text() == want


# --- #3415 third delta: the first clear rescans too -------------------
#
# The candidate scan runs before the snapshots, so it was older than
# however long hashing the inputs took. Every later clear already
# rescanned -- the spawn ending, which wasn't a clear at all, is
# the fourth delta below -- which left a sibling planted during
# the pre-build snapshot believable for the build, or surviving a
# clear refusal unnamed.


def _plant_during_first_snapshot(
    monkeypatch: pytest.MonkeyPatch, stamp: Path, directory: bool = False
) -> None:
    real = build_stamped.snapshot
    calls: list[int] = []

    def snapshot(root: Path, paths: list[str]) -> tuple[str, bool, str]:
        answer = real(root, paths)
        calls.append(1)
        if len(calls) == 1:
            # A triple that didn't exist at scan time.
            if directory:
                stamp.mkdir(parents=True)
            else:
                stamp.parent.mkdir(parents=True)
                stamp.write_text("a sibling planted during the snapshot\n")
        return tuple(answer)

    monkeypatch.setattr(build_stamped, "snapshot", snapshot)


def test_a_sibling_planted_during_the_pre_build_snapshot_goes_before_cargo(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sibling = repo / "rs/target/early/release/tool.provenance"
    _plant_during_first_snapshot(monkeypatch, sibling)
    record = repo.parent / "cargo-saw-early.txt"
    _building_cargo(
        repo, monkeypatch,
        'if [ -e "$target/early/release/tool.provenance" ]; then '
        f'printf yes > {record}; else printf no > {record}; fi\n',
    )
    build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    # Later rescans would have removed it anyway; what matters is
    # that no stale sibling stood believable while Cargo ran.
    assert record.read_text() == "no"
    assert not sibling.exists()
    assert (repo / "rs/target/release/tool.provenance").is_file()


def test_a_clear_refusal_names_a_sibling_planted_during_the_snapshot(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    known = repo / "rs/target/release/tool.provenance"
    known.mkdir(parents=True)  # a directory won't unlink
    sibling = repo / "rs/target/early/release/tool.provenance"
    _plant_during_first_snapshot(monkeypatch, sibling, directory=True)
    marker = repo.parent / "cargo-ran-early"
    _building_cargo(repo, monkeypatch, f"touch {marker}\n")
    with pytest.raises(build_stamped.Refusal) as refusal:
        build_stamped.build(repo, ["tool"], False, repo / "rs/target")
    # The report used to list the known stamp while an owned sibling
    # the run never tried to remove stood beside it, unmentioned.
    assert str(known) in str(refusal.value)
    assert str(sibling) in str(refusal.value)
    assert not marker.exists()


def test_an_interrupt_claims_only_the_stamps_this_run_owns(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    _building_cargo(repo, monkeypatch)
    deep = repo / "rs/target/a/b/release/tool.provenance"

    def interrupt(command: list[str], environment: dict[str, str]) -> object:
        # Cargo had reported a binary at a depth real Cargo doesn't
        # use when the signal landed, and the interrupt discards the
        # artifact list that would have named its stamp.
        deep.parent.mkdir(parents=True)
        deep.write_text("a stamp at a refused depth\n")
        owned = repo / "rs/target/new-triple/release/tool.provenance"
        owned.parent.mkdir(parents=True)
        owned.write_text("an owned stamp\n")
        raise KeyboardInterrupt

    monkeypatch.setattr(build_stamped, "_run_cargo", interrupt)
    code, _out, err = _main(repo, capfd, "tool")
    assert code == 130
    assert "no stamp this run owns remains" in err
    assert not (repo / "rs/target/new-triple/release/tool.provenance").exists()
    assert deep.is_file()  # outside the two shapes, so the words don't claim it


# --- #3415 fourth delta: the spawn ending clears too ------------------
#
# Every clear rescanned, but a Cargo that couldn't start wasn't a
# clear. The Popen refusal did no rescan and named nothing, an
# OSError reading Cargo's stdout travelled the same road after a
# much longer window, and the exit-1 paragraph promised that the
# stamps a run owns are removed once the snapshots pass, with any
# that wouldn't go named.


@pytest.mark.parametrize("ending", ["spawn", "stdout", "wait"])
@pytest.mark.parametrize("stuck", [False, True])
def test_a_cargo_that_cant_start_or_be_read_clears_what_the_run_owns(
    repo: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    ending: str,
    stuck: bool,
) -> None:
    _building_cargo(repo, monkeypatch)
    old = repo / "rs/target/release/tool.provenance"
    old.parent.mkdir(parents=True)
    old.write_text("an old stamp\n")
    sibling = repo / "rs/target/planted/release/tool.provenance"
    ended: list[str] = []

    def plant() -> None:
        # After the snapshots and the pre-build clear -- the old stamp
        # is already gone by now -- in a triple that didn't exist
        # when either scan ran.
        assert not old.exists()
        if stuck:
            sibling.mkdir(parents=True)  # a directory won't unlink
        else:
            sibling.parent.mkdir(parents=True)
            sibling.write_text("a sibling planted as Cargo was starting\n")

    class BrokenCargo:
        def __init__(self) -> None:
            self.stdout = self._lines()

        def _lines(self) -> Iterator[bytes]:
            yield b'{"reason":"build-script-executed"}\n'
            if ending == "stdout":
                plant()
                raise OSError(5, "Input/output error")

        def kill(self) -> None:
            ended.append("kill")

        def wait(self) -> int:
            ended.append("wait")
            if ending == "wait":
                plant()
                raise OSError(10, "No child processes")
            return -9

    real = build_stamped.subprocess.Popen

    def popen(command: object, **kwargs: object) -> object:
        if not isinstance(command, list) or command[:1] == ["git"]:
            return real(command, **kwargs)
        if ending == "spawn":
            plant()
            raise OSError(13, "Permission denied")
        return BrokenCargo()

    monkeypatch.setattr(build_stamped.subprocess, "Popen", popen)
    code, _out, err = _main(repo, capfd, "tool")
    assert code == 1
    assert not old.exists()
    if stuck:
        assert sibling.is_dir()
        assert "these stamp files wouldn't remove and stay" in err
        assert str(sibling) in err
    else:
        assert not sibling.exists()
        assert str(sibling) not in err
    assert {
        "spawn": "cannot run Cargo",
        "stdout": "cannot read Cargo's output: [Errno 5] Input/output error",
        "wait": "cannot finish running Cargo: [Errno 10] No child processes",
    }[ending] in err
    if ending == "spawn":
        assert "[Errno 13] Permission denied" in err
        assert ended == []
    elif ending == "stdout":
        assert ended == ["kill", "wait"]  # not left building behind a refusal


# --- #3415 fifth delta: a Git that can't start clears too -------------
#
# A snapshot's filesystem reads already refused by name or hashed as
# missing, but spawning Git wasn't a refusal at all. EMFILE in the
# after-build snapshot skipped the clear its try guards, so a sibling
# planted during the build stood unmentioned behind a bare errno, in
# a window as long as the build rather than microseconds.


@pytest.mark.parametrize("stuck", [False, True])
def test_a_git_that_cant_start_after_the_build_clears_what_the_run_owns(
    repo: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    stuck: bool,
) -> None:
    import json

    _building_cargo(repo, monkeypatch)
    old = repo / "rs/target/release/tool.provenance"
    old.parent.mkdir(parents=True)
    old.write_text("an old stamp\n")
    sibling = repo / "rs/target/planted/release/tool.provenance"
    armed: list[bool] = []

    class BuiltCargo:
        def __init__(self) -> None:
            binary = repo / "rs/target/release/tool"
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_text("built\n")
            binary.chmod(0o755)
            assert not old.exists()  # the pre-build clear already ran
            if stuck:
                sibling.mkdir(parents=True)  # a directory won't unlink
            else:
                sibling.parent.mkdir(parents=True)
                sibling.write_text("a sibling planted during the build\n")
            armed.append(True)  # the next Git spawn is the middle snapshot
            message = {
                "reason": "compiler-artifact",
                "manifest_path": str(repo / "rs/tool/Cargo.toml"),
                "target": {"kind": ["bin"], "name": "tool"},
                "profile": {"test": False},
                "executable": str(binary),
            }
            self.stdout = iter([json.dumps(message).encode() + b"\n"])

        def kill(self) -> None:
            pass

        def wait(self) -> int:
            return 0

    real = build_stamped.subprocess.Popen

    def popen(command: object, **kwargs: object) -> object:
        if isinstance(command, list) and command[:1] == ["git"]:
            if armed:
                raise OSError(24, "Too many open files")
            return real(command, **kwargs)
        return BuiltCargo()

    monkeypatch.setattr(build_stamped.subprocess, "Popen", popen)
    code, out, err = _main(repo, capfd, "tool")
    assert code == 1
    assert out == ""
    assert not old.exists()
    assert "cannot run Git: [Errno 24] Too many open files" in err
    if stuck:
        assert sibling.is_dir()
        assert "these stamp files wouldn't remove and stay" in err
        assert str(sibling) in err
    else:
        assert not sibling.exists()
        assert str(sibling) not in err


def test_a_git_that_cant_start_earlier_still_keeps_the_old_stamps(
    repo: Path, monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str]
) -> None:
    # Naming the spawn failure where Git runs reaches the checks
    # before the clear too, and those keep provenance: a checkout
    # nobody could read hasn't earned losing its stamps. An extracted
    # archive isn't a failure either, so head_commit still answers
    # None rather than handing its callers the refusal.
    _building_cargo(repo, monkeypatch)
    old = repo / "rs/target/release/tool.provenance"
    old.parent.mkdir(parents=True)
    old.write_text("an old stamp\n")
    real = build_stamped.subprocess.Popen

    def popen(command: object, **kwargs: object) -> object:
        if isinstance(command, list) and command[:1] == ["git"]:
            raise OSError(2, "No such file or directory")
        return real(command, **kwargs)

    monkeypatch.setattr(build_stamped.subprocess, "Popen", popen)
    assert build_stamped.head_commit(repo) is None
    assert build_stamped.package_snapshot(repo, "tool") is None
    code, out, err = _main(repo, capfd, "tool")
    assert code == 1
    assert out == ""
    assert "cannot run Git: [Errno 2] No such file or directory" in err
    assert old.read_text() == "an old stamp\n"


# --- #3415 sixth delta: the helper's pre-publish section --------------
#
# Naming a Git spawn failure in _run_git didn't put it inside a contract
# every snapshot caller already handled, because stamp_after_build didn't
# guard its after-build snapshot at all. An EMFILE inside head_commit
# answered None and read as moved, so the old stamp went; the same EMFILE
# one spawn later refused, and a hash-matching stamp for the earlier
# commit stood unmentioned beside a binary the helper couldn't prove.
# The base had unlinked the stamp before it snapshotted, so this slice
# removed that protection rather than inheriting the hole, and any
# snapshot refusal reached it, not EMFILE alone.


def _helper_old_stamp(
    repo: Path, stuck: bool = False
) -> tuple[tuple[str, bool, str], Path, Path]:
    """A moved checkout, a fresh binary and a hash-matching older stamp.

    The docs-only commit doesn't change the binary's bytes, which is what
    makes the surviving stamp matter on disk: the reader believes a stamp
    whose hash matches, without asking Git what HEAD is now.
    """
    before = build_stamped.package_snapshot(repo, "tool")
    assert before is not None
    binary = repo / "rs/target/release/tool"
    binary.parent.mkdir(parents=True)
    binary.write_text("built\n")
    binary.chmod(0o755)
    stamp = repo / "rs/target/release/tool.provenance"
    if stuck:
        stamp.mkdir()  # a directory won't unlink
    else:
        stamp.write_text(
            f"binary_sha256={hashlib.sha256(binary.read_bytes()).hexdigest()}\n"
            f"git_head={before[0]}\ndirty=0\n"
        )
    (repo / "NOTES.txt").write_text("a planning note\n")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "docs only")
    assert _git(repo, "rev-parse", "HEAD") != before[0]
    return before, binary, stamp


def _fail_second_git(monkeypatch: pytest.MonkeyPatch, failure: BaseException) -> None:
    """Let head_commit's spawn through, then fail the snapshot's first.

    Only subprocess.Popen is armed. Nothing wraps snapshot() or
    package_snapshot() itself, so the refusal travels the road a real
    EMFILE travels.
    """
    real = build_stamped.subprocess.Popen
    calls: list[int] = []

    def popen(command: object, **kwargs: object) -> object:
        if isinstance(command, list) and command[:1] == ["git"]:
            calls.append(1)
            if len(calls) >= 2:
                raise failure
        return real(command, **kwargs)

    monkeypatch.setattr(build_stamped.subprocess, "Popen", popen)


@pytest.mark.parametrize("stuck", [False, True])
def test_the_helper_clears_when_its_snapshot_cant_run_git(
    repo: Path, monkeypatch: pytest.MonkeyPatch, stuck: bool
) -> None:
    before, binary, stamp = _helper_old_stamp(repo, stuck)
    _fail_second_git(monkeypatch, OSError(24, "Too many open files"))
    with pytest.raises(build_stamped.Refusal) as caught:
        build_stamped.stamp_after_build(repo, "tool", [binary], before)
    assert "cannot run Git: [Errno 24] Too many open files" in str(caught.value)
    if stuck:
        assert stamp.is_dir()
        assert "these stamp files wouldn't remove and stay" in str(caught.value)
        assert str(stamp) in str(caught.value)
    else:
        assert not stamp.exists()
        assert str(stamp) not in str(caught.value)


def test_the_helper_clears_when_an_input_cant_be_read(repo: Path) -> None:
    # The guard covers refusals generally rather than one spawn. An
    # unreadable input refuses from the snapshot's filesystem reads,
    # and it used to leave the same older stamp standing.
    if os.geteuid() == 0:
        pytest.skip("root reads it anyway")
    before, binary, stamp = _helper_old_stamp(repo)
    source = repo / "rs/tool/src/lib.rs"
    source.chmod(0o200)
    try:
        with pytest.raises(build_stamped.Refusal, match="cannot read the build input"):
            build_stamped.stamp_after_build(repo, "tool", [binary], before)
    finally:
        source.chmod(0o644)
    assert not stamp.exists()


def test_the_helper_clears_on_an_interrupt_and_keeps_its_shape(
    repo: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # _publish's shape: the stamps go, and the interrupt isn't renamed a
    # refusal on its way out.
    before, binary, stamp = _helper_old_stamp(repo)
    _fail_second_git(monkeypatch, KeyboardInterrupt())
    with pytest.raises(KeyboardInterrupt):
        build_stamped.stamp_after_build(repo, "tool", [binary], before)
    assert not stamp.exists()


def test_the_helper_clears_before_it_refuses_a_binary_named_twice(repo: Path) -> None:
    # The duplicate check belongs inside the same guard, because the base
    # cleared before it could refuse there too.
    before, binary, stamp = _helper_old_stamp(repo)
    with pytest.raises(build_stamped.Refusal, match="one binary was named twice"):
        build_stamped.stamp_after_build(repo, "tool", [binary, binary], before)
    assert not stamp.exists()
