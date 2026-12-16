"""Mutation controls for repository-local Rust launchers and provenance."""

from __future__ import annotations

import concurrent.futures
import fcntl
import os
import shutil
import stat
import subprocess
import time
from collections.abc import Mapping
from pathlib import Path

import pytest


AU_ROOT = Path(__file__).resolve().parents[2]
RESOLVER = AU_ROOT / "common" / "bin" / "engine-resolver"
FINGERPRINT = AU_ROOT / "common" / "bin" / "rs-source-fingerprint"
CARGO_RUNNER = AU_ROOT / "rs" / "bin" / "cargo-runner"


def _chmod_x(path: Path) -> None:
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def _git(root: Path, *args: str) -> None:
    subprocess.run(
        ["git", *args],
        cwd=root,
        check=True,
        capture_output=True,
        env={
            **os.environ,
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
        },
    )


def _run_launcher(
    root: Path,
    *,
    ensure_only: bool = False,
    extra_env: dict[str, str] | None = None,
    cwd: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    """Invoke the real resolver and tracked Cargo launcher in a tiny workspace."""
    env = {
        **os.environ,
        "CARGO_NET_OFFLINE": "true",
        "DAGRUN_ENGINE": "rust",
    }
    if ensure_only:
        env["AGENT_UTILS_RS_ENSURE_ONLY"] = "1"
    if extra_env:
        env.update(extra_env)
    command = (
        root / "rs" / "bin" / "tick-hub"
        if ensure_only
        else root / "common" / "bin" / "tick-hub"
    )
    return subprocess.run(
        [str(command)],
        cwd=cwd or root,
        capture_output=True,
        text=True,
        env=env,
        check=False,
        timeout=120,
    )


def _build_sandbox(tmp_path: Path, *, stamped: bool = False) -> Path:
    """Create a dependency-free workspace that uses the repository's real launchers.

    `stamped` also copies tick-hub's real build script, the stamp reader and the input
    table, so the binary reports the commit and dirty flag beside it exactly as a
    shipped tool does.
    """
    root = tmp_path / "au"
    common_bin = root / "common" / "bin"
    rust_bin = root / "rs" / "bin"
    crate = root / "rs" / "tick-hub"
    source = crate / "src"
    python_bin = root / "py" / "bin"
    common_bin.mkdir(parents=True)
    rust_bin.mkdir(parents=True)
    source.mkdir(parents=True)
    python_bin.mkdir(parents=True)

    shutil.copy2(RESOLVER, common_bin / "engine-resolver")
    shutil.copy2(FINGERPRINT, common_bin / "rs-source-fingerprint")
    shutil.copy2(CARGO_RUNNER, rust_bin / "cargo-runner")
    for script in (
        common_bin / "engine-resolver",
        common_bin / "rs-source-fingerprint",
        rust_bin / "cargo-runner",
    ):
        _chmod_x(script)
    (common_bin / "tick-hub").symlink_to("engine-resolver")
    (rust_bin / "tick-hub").symlink_to("cargo-runner")
    (python_bin / "tick-hub").write_text("#!/bin/sh\necho PYTHON_FALLBACK_RAN\n")
    _chmod_x(python_bin / "tick-hub")

    members = '"tick-hub", "build-stamp"' if stamped else '"tick-hub"'
    (root / "rs" / "Cargo.toml").write_text(
        f"[workspace]\nmembers = [{members}]\nresolver = \"2\"\n"
        '[workspace.package]\nedition = "2021"\nrust-version = "1.85"\n'
        'license = "MIT"\nrepository = "https://example.invalid/au"\n'
        'authors = ["Test"]\n[workspace.lints.rust]\nmissing_docs = "deny"\n'
    )
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "tick-hub"\nversion = "0.1.0"\nedition = "2021"\n'
        '[lib]\nname = "tick_hub"\npath = "src/lib.rs"\n'
        '[[bin]]\nname = "tick-hub"\npath = "src/main.rs"\n'
        + ('[dependencies]\nbuild-stamp = { path = "../build-stamp" }\n' if stamped else "")
    )
    commit = (
        'build_stamp::revision(option_env!("TICK_HUB_BUILD_COMMIT"), '
        'option_env!("TICK_HUB_BUILD_DIRTY"))'
        '.map(|r| format!("{} {}", r.commit, u8::from(r.dirty)))'
        '.unwrap_or_else(|| "unknown unknown".to_owned())'
        if stamped else '"unknown unknown".to_owned()'
    )
    (source / "lib.rs").write_text('pub fn message() -> &\'static str { "v1" }\n')
    (source / "main.rs").write_text(
        "use std::process::Command;\n"
        "fn main() {\n"
        '    if std::env::var_os("AGENT_UTILS_TEST_REEXEC_CHILD").is_some() {\n'
        '        println!("child-{}", tick_hub::message());\n'
        '    } else if std::env::var_os("AGENT_UTILS_TEST_REEXEC").is_some() {\n'
        "        let status = Command::new(std::env::current_exe().unwrap())\n"
        '            .env("AGENT_UTILS_TEST_REEXEC_CHILD", "1").status().unwrap();\n'
        "        std::process::exit(status.code().unwrap_or(1));\n"
        '    } else if std::env::var_os("AGENT_UTILS_TEST_PRINT_CWD").is_some() {\n'
        '        println!("{}", std::env::current_dir().unwrap().display());\n'
        '    } else if std::env::var_os("AGENT_UTILS_TEST_PRINT_COMMIT").is_some() {\n'
        '        println!("{} {}", tick_hub::message(), ' + commit + ');\n'
        "    } else {\n"
        '        println!("{}", tick_hub::message());\n'
        "    }\n"
        "}\n"
    )
    if stamped:
        shutil.copy2(AU_ROOT / "rs" / "tick-hub" / "build.rs", crate / "build.rs")
        shutil.copytree(AU_ROOT / "rs" / "build-stamp", root / "rs" / "build-stamp")
    (root / ".gitignore").write_text(
        "/rs/target/\n/rs/.agent-utils-locks/\n/rs/.agent-utils-snapshots/\n"
    )

    subprocess.run(
        [
            "cargo",
            "generate-lockfile",
            "--offline",
            "--manifest-path",
            str(root / "rs" / "Cargo.toml"),
        ],
        cwd=root,
        check=True,
        capture_output=True,
    )
    _git(root, "init", "-q")
    _git(root, "add", "-A")
    return root


def test_launcher_builds_then_reuses_verified_workspace_cache(tmp_path: Path) -> None:
    """A first run builds and stamps; an unchanged run reuses the same artifact."""
    root = _build_sandbox(tmp_path)
    first = _run_launcher(root)
    assert first.returncode == 0, first.stderr
    assert first.stdout == "v1\n"
    assert "tracked Cargo launcher" in first.stderr
    assert "cache=refreshed" in first.stderr

    ensured = _run_launcher(root, ensure_only=True)
    assert ensured.returncode == 0, ensured.stderr
    target = Path(ensured.stdout.strip())
    assert target.parents[2] == root / "rs" / "target"
    provenance = target.with_name("tick-hub.provenance")
    assert target.is_file()
    stamp = provenance.read_text()
    assert stamp.count("source_fp=") == 1
    assert stamp.count("binary_sha256=") == 1
    # Fast warm path (#680 launcher-fast-path) token fields ride along; the git fields are
    # empty in this uncommitted sandbox. A build under a HEAD always stamps that HEAD, and
    # the rs tree rides along only when a clean rs/ identifies the source.
    for field in ("git_head=", "git_rs_tree=", "toolchain_fp="):
        assert stamp.count(field) == 1
    original_mtime = target.stat().st_mtime_ns
    original_bytes = target.read_bytes()

    second = _run_launcher(root)
    assert second.returncode == 0, second.stderr
    assert second.stdout == "v1\n"
    assert "cache=verified" in second.stderr
    assert target.stat().st_mtime_ns == original_mtime
    assert target.read_bytes() == original_bytes

    ensured_again = _run_launcher(root, ensure_only=True)
    assert ensured_again.returncode == 0, ensured_again.stderr
    assert ensured_again.stdout == f"{target}\n"


def _git_commit(root: Path, message: str) -> None:
    _git(root, "add", "-A")
    subprocess.run(
        [
            "git",
            "-c",
            "user.name=Launcher Test",
            "-c",
            "user.email=launcher@example.com",
            "commit",
            "-q",
            "-m",
            message,
        ],
        cwd=root,
        check=True,
        capture_output=True,
        env={
            **os.environ,
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
        },
    )


def _git_stdout(root: Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
        env={
            **os.environ,
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
        },
    ).stdout.strip()


def test_fast_warm_path_skips_cargo_and_notices_pin_moves(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A committed, clean checkout execs the verified snapshot without Cargo or the lock.

    Any rs/ dirt (tracked edit or untracked file), a replaced snapshot, or a HEAD move (a
    pinned submodule's pin moving) misses the fast path and re-verifies on the slow path.
    No build script reads Git, so a docs-only commit recompiles nothing: Cargo considers
    the build, finds it fresh, and the stamp beside the same bytes moves to the new HEAD.
    """
    monkeypatch.delenv("TICK_HUB_SOURCE_COMMIT", raising=False)
    monkeypatch.delenv("TICK_HUB_SOURCE_DIRTY", raising=False)
    root = _build_sandbox(tmp_path, stamped=True)
    assert _run_launcher(root).stdout == "v1\n"
    _git_commit(root, "pin v1")

    # The first committed call takes the slow path, where Cargo considers the build and
    # the stamp beside the binary learns the new commit.
    first_head = _git_stdout(root, "rev-parse", "HEAD")
    committed = _run_launcher(root, extra_env={"AGENT_UTILS_TEST_PRINT_COMMIT": "1"})
    assert committed.stdout == f"v1 {first_head} 0\n"
    target = Path(_run_launcher(root, ensure_only=True).stdout.strip())
    provenance = target.with_name("tick-hub.provenance")
    stamp = provenance.read_text()
    assert stamp.split("git_head=")[1].splitlines()[0] == _git_stdout(root, "rev-parse", "HEAD")

    real_cargo = shutil.which("cargo")
    assert real_cargo is not None
    wrapper_dir = tmp_path / "cargo log"
    wrapper_dir.mkdir()
    cargo_log = tmp_path / "cargo-calls.log"
    cargo_wrapper = wrapper_dir / "cargo"
    cargo_wrapper.write_text(
        "#!/bin/sh\n"
        'printf "%s\\n" "$*" >>"$AGENT_UTILS_TEST_CARGO_LOG"\n'
        'exec "$AGENT_UTILS_TEST_REAL_CARGO" "$@"\n'
    )
    _chmod_x(cargo_wrapper)
    logged_env = {
        "PATH": str(wrapper_dir) + os.pathsep + os.environ["PATH"],
        "AGENT_UTILS_TEST_REAL_CARGO": real_cargo,
        "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
    }

    # Warm call: Cargo is never executed.
    warm = _run_launcher(root, extra_env=logged_env)
    assert warm.returncode == 0, warm.stderr
    assert warm.stdout == "v1\n"
    assert "cache=verified" in warm.stderr
    assert not cargo_log.exists()

    # Parallel warm calls all run the same verified bytes.
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        results = list(pool.map(lambda _: _run_launcher(root, extra_env=logged_env), range(8)))
    assert [result.stdout for result in results] == ["v1\n"] * 8
    assert not cargo_log.exists()

    # A replaced snapshot is never executed; the slow path republishes verified bytes.
    # Older builds keep their own content-addressed snapshots, so plant in the stamped one.
    binary_sha = stamp.split("binary_sha256=")[1].splitlines()[0]
    snapshot = root / "rs" / ".agent-utils-snapshots" / "tick-hub" / binary_sha / "tick-hub"
    assert snapshot.is_file()
    snapshot.write_text("#!/bin/sh\necho PLANTED_SNAPSHOT\n")
    _chmod_x(snapshot)
    repaired = _run_launcher(root, extra_env=logged_env)
    assert repaired.returncode == 0, repaired.stderr
    assert repaired.stdout == "v1\n"
    assert "PLANTED_SNAPSHOT" not in repaired.stdout

    # An assume-unchanged edit is invisible to git status but not to the content
    # fingerprint: the fast path must refuse it and the slow path must rebuild.
    library = root / "rs" / "tick-hub" / "src" / "lib.rs"
    _git(root, "update-index", "--assume-unchanged", "rs/tick-hub/src/lib.rs")
    library.write_text('pub fn message() -> &\'static str { "v3-hidden" }\n')
    hidden = _run_launcher(root, extra_env=logged_env)
    assert hidden.returncode == 0, hidden.stderr
    assert hidden.stdout == "v3-hidden\n"
    _git(root, "update-index", "--no-assume-unchanged", "rs/tick-hub/src/lib.rs")
    library.write_text('pub fn message() -> &\'static str { "v1" }\n')
    restored = _run_launcher(root, extra_env=logged_env)
    assert restored.returncode == 0, restored.stderr
    assert restored.stdout == "v1\n"
    cargo_log.unlink(missing_ok=True)

    # An untracked file under rs/ is source: it invalidates the stamp and forces a real build.
    extra = root / "rs" / "tick-hub" / "src" / "extra.txt"
    extra.write_text("untracked\n")
    untracked = _run_launcher(root, extra_env=logged_env)
    assert untracked.returncode == 0, untracked.stderr
    assert untracked.stdout == "v1\n"
    assert cargo_log.exists()
    extra.unlink()
    cargo_log.unlink()

    # An uncommitted edit rebuilds; committing it (the pin move) changes only the stamp,
    # from dirty at the old HEAD to clean at the new one; then warm is fast.
    print_commit = {**logged_env, "AGENT_UTILS_TEST_PRINT_COMMIT": "1"}
    library = root / "rs" / "tick-hub" / "src" / "lib.rs"
    library.write_text('pub fn message() -> &\'static str { "v2" }\n')
    changed = _run_launcher(root, extra_env=logged_env)
    assert changed.returncode == 0, changed.stderr
    assert changed.stdout == "v2\n"
    assert "cache=refreshed" in changed.stderr
    _git_commit(root, "pin v2")
    pinned = _git_stdout(root, "rev-parse", "HEAD")
    assert _run_launcher(root, extra_env=print_commit).stdout == f"v2 {pinned} 0\n"
    cargo_log.unlink(missing_ok=True)
    warm_v2 = _run_launcher(root, extra_env=logged_env)
    assert warm_v2.returncode == 0, warm_v2.stderr
    assert warm_v2.stdout == "v2\n"
    assert not cargo_log.exists()

    # A docs-only commit leaves rs/ byte-identical. The launcher still runs Cargo, because
    # only Cargo can judge files embedded from outside rs/, but nothing recompiles: the
    # same binary bytes get a stamp naming the new commit, and the call after is fast again.
    binary_before_docs = target.read_bytes()
    (root / "NOTES.txt").write_text("unrelated\n")
    _git_commit(root, "docs only")
    docs_head = _git_stdout(root, "rev-parse", "HEAD")
    assert docs_head != pinned
    moved = _run_launcher(root, extra_env=print_commit)
    assert moved.returncode == 0, moved.stderr
    assert moved.stdout == f"v2 {docs_head} 0\n"
    assert any(
        line.startswith("build ") for line in cargo_log.read_text().splitlines()
    ), cargo_log.read_text()
    assert not any(
        line.startswith("clean ") for line in cargo_log.read_text().splitlines()
    ), cargo_log.read_text()
    assert target.read_bytes() == binary_before_docs
    stamp = provenance.read_text()
    assert stamp.split("git_head=")[1].splitlines()[0] == docs_head
    cargo_log.unlink()
    warm_docs = _run_launcher(root, extra_env=print_commit)
    assert warm_docs.returncode == 0, warm_docs.stderr
    assert warm_docs.stdout == f"v2 {docs_head} 0\n"
    assert "cache=verified" in warm_docs.stderr
    assert not cargo_log.exists()

    # Provenance from the environment is a real build input: setting the source commit
    # and dirty flag rebuilds with those values, and removing them rebuilds back.
    env_commit = "1" * 40
    from_env = _run_launcher(
        root,
        extra_env={
            **print_commit,
            "TICK_HUB_SOURCE_COMMIT": env_commit,
            "TICK_HUB_SOURCE_DIRTY": "1",
        },
    )
    assert from_env.returncode == 0, from_env.stderr
    assert from_env.stdout == f"v2 {env_commit} 1\n"
    assert cargo_log.exists()
    cargo_log.unlink()
    back_to_git = _run_launcher(root, extra_env=print_commit)
    assert back_to_git.returncode == 0, back_to_git.stderr
    assert back_to_git.stdout == f"v2 {docs_head} 0\n"
    assert cargo_log.exists()
    cargo_log.unlink()

    # A build-affecting environment change (here RUSTFLAGS) changes the toolchain token:
    # Cargo runs again instead of the warm path blessing the previous build's bytes.
    flagged = _run_launcher(
        root, extra_env={**logged_env, "RUSTFLAGS": "--cfg launcher_fast_path_test"}
    )
    assert flagged.returncode == 0, flagged.stderr
    assert flagged.stdout == "v2\n"
    assert cargo_log.exists()


def test_library_change_rebuilds_unchanged_entrypoint(tmp_path: Path) -> None:
    """Content changes rebuild even when the delegated source mtime is preserved."""
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"
    library = root / "rs" / "tick-hub" / "src" / "lib.rs"
    original_stat = library.stat()
    library.write_text('pub fn message() -> &\'static str { "v2" }\n')
    os.utime(
        library,
        ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns),
    )

    changed = _run_launcher(root)
    assert changed.returncode == 0, changed.stderr
    assert changed.stdout == "v2\n"
    assert "cache=refreshed" in changed.stderr


def test_nonignored_untracked_source_change_rebuilds(tmp_path: Path) -> None:
    """A new module is live source before its first commit and must invalidate the cache."""
    root = _build_sandbox(tmp_path)
    library = root / "rs" / "tick-hub" / "src" / "lib.rs"
    payload = library.with_name("payload.txt")
    library.write_text(
        'pub fn message() -> &\'static str { include_str!("payload.txt") }\n'
    )
    payload.write_text("v1")
    _git(root, "add", "rs/tick-hub/src/lib.rs", "rs/tick-hub/src/payload.txt")
    assert _run_launcher(root).stdout == "v1\n"

    # Keep the same path/content in the working tree but make it ordinary untracked source.
    _git(root, "rm", "--cached", "rs/tick-hub/src/payload.txt")
    original_stat = payload.stat()
    payload.write_text("v2")
    os.utime(payload, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))

    changed = _run_launcher(root)
    assert changed.returncode == 0, changed.stderr
    assert changed.stdout == "v2\n"
    assert "cache=refreshed" in changed.stderr


def test_source_enumeration_failure_cannot_execute_a_cached_binary(tmp_path: Path) -> None:
    """A Git failure after partial output must not bless or execute that partial snapshot."""
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"

    real_git = shutil.which("git")
    assert real_git is not None
    wrapper_dir = tmp_path / "failing git"
    wrapper_dir.mkdir()
    git_wrapper = wrapper_dir / "git"
    git_wrapper.write_text(
        "#!/bin/sh\n"
        '"$AGENT_UTILS_TEST_REAL_GIT" "$@"\n'
        "exit 42\n"
    )
    _chmod_x(git_wrapper)

    failed = _run_launcher(
        root,
        extra_env={
            "PATH": str(wrapper_dir) + os.pathsep + os.environ["PATH"],
            "AGENT_UTILS_TEST_REAL_GIT": real_git,
        },
    )

    assert failed.returncode != 0
    assert failed.stdout == ""
    assert "could not enumerate rs/ source" in failed.stderr


def test_replaced_or_unstamped_artifact_is_rebuilt_not_executed(tmp_path: Path) -> None:
    """A planted binary and a missing stamp both fail closed into a Cargo rebuild."""
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"
    target = Path(_run_launcher(root, ensure_only=True).stdout.strip())
    provenance = target.with_name("tick-hub.provenance")

    target.write_text("#!/bin/sh\necho PLANTED_RUNNER\n")
    _chmod_x(target)
    repaired = _run_launcher(root)
    assert repaired.returncode == 0, repaired.stderr
    assert repaired.stdout == "v1\n"
    assert "PLANTED_RUNNER" not in repaired.stdout
    assert "discarding unverified" in repaired.stderr

    provenance.unlink()
    unstamped = _run_launcher(root)
    assert unstamped.returncode == 0, unstamped.stderr
    assert unstamped.stdout == "v1\n"
    assert "discarding unverified" in unstamped.stderr

    target.chmod(target.stat().st_mode & ~(stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH))
    mode_repaired = _run_launcher(root)
    assert mode_repaired.returncode == 0, mode_repaired.stderr
    assert mode_repaired.stdout == "v1\n"
    assert "discarding unverified" in mode_repaired.stderr


def test_named_snapshot_supports_current_exe_reexecution(tmp_path: Path) -> None:
    """The development launcher preserves the stable path required by containment re-exec."""
    root = _build_sandbox(tmp_path)
    reexecuted = _run_launcher(root, extra_env={"AGENT_UTILS_TEST_REEXEC": "1"})
    assert reexecuted.returncode == 0, reexecuted.stderr
    assert reexecuted.stdout == "child-v1\n"


def test_launcher_ignores_unrelated_cwd_config_and_restores_tool_cwd(tmp_path: Path) -> None:
    """Cargo resolves from the checkout, while the final utility sees its caller's directory."""
    root = _build_sandbox(tmp_path / "checkout with spaces")
    outside = tmp_path / "unrelated project"
    cargo_config = outside / ".cargo" / "config.toml"
    cargo_config.parent.mkdir(parents=True)
    cargo_config.write_text('[build]\nrustc = "/definitely/not/a/rustc"\n')
    real_rustc = shutil.which("rustc")
    assert real_rustc is not None
    spaced_rustc = outside / "tool chain" / "rustc with space"
    spaced_rustc.parent.mkdir()
    spaced_rustc.write_text(
        '#!/bin/sh\nexec "$AGENT_UTILS_TEST_REAL_RUSTC" "$@"\n'
    )
    _chmod_x(spaced_rustc)

    launched = _run_launcher(
        root,
        cwd=outside,
        extra_env={
            "AGENT_UTILS_TEST_PRINT_CWD": "1",
            "AGENT_UTILS_TEST_REAL_RUSTC": real_rustc,
            "RUSTC": str(spaced_rustc),
        },
    )
    assert launched.returncode == 0, launched.stderr
    assert launched.stdout.strip() == str(outside)


def test_launcher_ignores_checkout_ancestor_cargo_config_for_cached_and_refreshed_builds(
    tmp_path: Path,
) -> None:
    """An enclosing consumer repository's Cargo policy cannot poison agent-utils builds."""
    ambient = tmp_path / "ambient parent"
    root = _build_sandbox(ambient / "checkout")
    first = _run_launcher(root)
    assert first.returncode == 0, first.stderr
    assert first.stdout == "v1\n"

    cargo_config = ambient / ".cargo" / "config.toml"
    cargo_config.parent.mkdir()
    cargo_config.write_text(
        '[build]\nrustc = "/definitely/not/a/rustc"\n'
        '[profile.release]\ntrim-paths = "all"\n'
    )
    (ambient / "rust-toolchain.toml").write_text(
        '[toolchain]\nchannel = "agent-utils-must-not-load-this-toolchain"\n'
    )

    cached = _run_launcher(root)
    assert cached.returncode == 0, cached.stderr
    assert cached.stdout == "v1\n"
    assert "cache=verified" in cached.stderr

    (root / "rs" / "tick-hub" / "src" / "lib.rs").write_text(
        'pub fn message() -> &\'static str { "v2" }\n'
    )
    refreshed = _run_launcher(root)
    assert refreshed.returncode == 0, refreshed.stderr
    assert refreshed.stdout == "v2\n"
    assert "cache=refreshed" in refreshed.stderr


def test_launcher_absolutizes_an_explicit_checkout_relative_rustc(tmp_path: Path) -> None:
    """Neutral Cargo cwd preserves a caller's explicit checkout-relative compiler wrapper."""
    root = _build_sandbox(tmp_path)
    real_rustc = shutil.which("rustc")
    assert real_rustc is not None
    wrapper = root / "tool chain" / "rustc wrapper"
    wrapper.parent.mkdir()
    wrapper.write_text('#!/bin/sh\nexec "$AGENT_UTILS_TEST_REAL_RUSTC" "$@"\n')
    _chmod_x(wrapper)

    launched = _run_launcher(
        root,
        extra_env={
            "RUSTC": str(wrapper.relative_to(root)),
            "AGENT_UTILS_TEST_REAL_RUSTC": real_rustc,
        },
    )

    assert launched.returncode == 0, launched.stderr
    assert launched.stdout == "v1\n"


def test_source_change_during_snapshot_retries_before_execution(tmp_path: Path) -> None:
    """A source edit while the executable copy is paused cannot launch the earlier build."""
    root = _build_sandbox(tmp_path)
    ensured = _run_launcher(root, ensure_only=True)
    assert ensured.returncode == 0, ensured.stderr
    # The ensure prebuild publishes the snapshot too; remove it so the launched
    # run below is the publisher whose copy races the source edit.
    for snapshot in (root / "rs" / ".agent-utils-snapshots" / "tick-hub").glob(
        "*/tick-hub"
    ):
        snapshot.unlink()

    real_cp = shutil.which("cp")
    assert real_cp is not None
    wrapper_dir = tmp_path / "wrapped tools"
    wrapper_dir.mkdir()
    cp_wrapper = wrapper_dir / "cp"
    cp_wrapper.write_text(
        "#!/bin/sh\n"
        ': > "$AGENT_UTILS_TEST_CP_STARTED"\n'
        'while [ ! -e "$AGENT_UTILS_TEST_CP_RELEASE" ]; do sleep 0.02; done\n'
        'exec "$AGENT_UTILS_TEST_REAL_CP" "$@"\n'
    )
    _chmod_x(cp_wrapper)
    started = tmp_path / "cp-started"
    release = tmp_path / "cp-release"
    env = {
        **os.environ,
        "CARGO_NET_OFFLINE": "true",
        "DAGRUN_ENGINE": "rust",
        "PATH": str(wrapper_dir) + os.pathsep + os.environ["PATH"],
        "AGENT_UTILS_TEST_CP_STARTED": str(started),
        "AGENT_UTILS_TEST_CP_RELEASE": str(release),
        "AGENT_UTILS_TEST_REAL_CP": real_cp,
    }
    launched = subprocess.Popen(
        [str(root / "common" / "bin" / "tick-hub")],
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    deadline = time.monotonic() + 10
    while not started.exists():
        if launched.poll() is not None:
            stdout, stderr = launched.communicate()
            raise AssertionError(f"launcher exited before snapshot pause: {stdout}\n{stderr}")
        if time.monotonic() >= deadline:
            launched.kill()
            raise AssertionError("launcher never reached snapshot publication")
        time.sleep(0.02)

    (root / "rs" / "tick-hub" / "src" / "lib.rs").write_text(
        'pub fn message() -> &\'static str { "v2" }\n'
    )
    release.touch()
    stdout, stderr = launched.communicate(timeout=30)
    assert launched.returncode == 0, stderr
    assert stdout == "v2\n"
    assert "source changed while snapshotting" in stderr


def test_coordinated_clean_waits_for_build_and_does_not_break_launch(tmp_path: Path) -> None:
    """The outside-target cache lock serializes clean through named snapshot publication."""
    root = _build_sandbox(tmp_path)
    build_script = root / "rs" / "tick-hub" / "build.rs"
    build_script.write_text(
        "fn main() { std::thread::sleep(std::time::Duration::from_millis(1200)); }\n"
    )
    _git(root, "add", "rs/tick-hub/build.rs")
    env = {
        **os.environ,
        "CARGO_NET_OFFLINE": "true",
        "DAGRUN_ENGINE": "rust",
    }
    launched = subprocess.Popen(
        [str(root / "common" / "bin" / "tick-hub")],
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    lock_path = root / "rs" / ".agent-utils-locks" / "cache.lock"
    deadline = time.monotonic() + 10
    while True:
        if lock_path.exists():
            with lock_path.open("a+b") as probe:
                try:
                    fcntl.flock(probe.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    break
                else:
                    fcntl.flock(probe.fileno(), fcntl.LOCK_UN)
        if time.monotonic() >= deadline:
            launched.kill()
            raise AssertionError("launcher never acquired the cache lock")
        time.sleep(0.02)

    cleaned = subprocess.Popen(
        ["flock", str(lock_path), "rm", "-rf", "--", str(root / "rs" / "target")],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    time.sleep(0.2)
    assert cleaned.poll() is None, "clean bypassed the launcher's held lock"

    stdout, stderr = launched.communicate(timeout=30)
    clean_stdout, clean_stderr = cleaned.communicate(timeout=30)
    assert launched.returncode == 0, stderr
    assert stdout == "v1\n"
    assert cleaned.returncode == 0, clean_stdout + clean_stderr
    assert not (root / "rs" / "target").exists()


def test_ambient_cargo_target_cannot_redirect_build_away_from_executed_binary(
    tmp_path: Path,
) -> None:
    """Environment and config target defaults cannot make the launcher run an older path."""
    host = next(
        line.removeprefix("host: ")
        for line in subprocess.run(
            [os.environ.get("RUSTC", "rustc"), "-vV"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.splitlines()
        if line.startswith("host: ")
    )

    env_root = _build_sandbox(tmp_path / "env")
    assert _run_launcher(env_root).stdout == "v1\n"
    (env_root / "rs" / "tick-hub" / "src" / "lib.rs").write_text(
        'pub fn message() -> &\'static str { "v2-env" }\n'
    )
    env_changed = _run_launcher(
        env_root, extra_env={"CARGO_BUILD_TARGET": host}
    )
    assert env_changed.returncode == 0, env_changed.stderr
    assert env_changed.stdout == "v2-env\n"

    config_root = _build_sandbox(tmp_path / "config")
    assert _run_launcher(config_root).stdout == "v1\n"
    (config_root / "rs" / "tick-hub" / "src" / "lib.rs").write_text(
        'pub fn message() -> &\'static str { "v2-config" }\n'
    )
    cargo_config = config_root / ".cargo" / "config.toml"
    cargo_config.parent.mkdir()
    cargo_config.write_text(f'[build]\ntarget = "{host}"\n')
    config_changed = _run_launcher(config_root)
    assert config_changed.returncode == 0, config_changed.stderr
    assert config_changed.stdout == "v2-config\n"


def test_build_failure_never_runs_previous_binary_or_python(tmp_path: Path) -> None:
    """Broken newer source cannot fall back to either cached Rust or Python code."""
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"
    (root / "rs" / "tick-hub" / "src" / "lib.rs").write_text("this is not Rust\n")

    failed = _run_launcher(root)
    assert failed.returncode != 0
    assert "Cargo build failed; no cached Rust artifact was executed" in failed.stderr
    assert "v1" not in failed.stdout
    assert "PYTHON_FALLBACK_RAN" not in failed.stdout


CACHEDIR_TAG_SIGNATURE = "Signature: 8a477f597d28d172789f06886806bc55"


@pytest.mark.parametrize("state", ["absent", "empty-untagged", "tagged", "symlinked-tag"])
def test_missing_cache_clean_accepts_absent_untagged_or_tagged_target_root(
    tmp_path: Path, state: str
) -> None:
    """Cargo refuses to clean an existing untagged target root; the launcher's own one is tagged."""
    root = _build_sandbox(tmp_path)
    target_root = root / "rs" / "target"
    tag = target_root / "CACHEDIR.TAG"
    existing_tag = CACHEDIR_TAG_SIGNATURE + "\n# written before the launcher ran\n"
    if state != "absent":
        target_root.mkdir()
    if state == "tagged":
        tag.write_text(existing_tag)
    if state == "symlinked-tag":
        # Cargo refuses a symlinked tag even when its target is valid.
        elsewhere = tmp_path / "valid-tag"
        elsewhere.write_text(existing_tag)
        tag.symlink_to(elsewhere)

    first = _run_launcher(root)
    assert first.returncode == 0, first.stderr
    assert first.stdout == "v1\n"
    assert "discarding missing" in first.stderr
    assert "without cargo clean" not in first.stderr
    assert tag.read_text().startswith(CACHEDIR_TAG_SIGNATURE)
    assert not tag.is_symlink()
    if state == "tagged":
        assert tag.read_text() == existing_tag


def test_untaggable_target_root_removes_package_artifacts_instead_of_refusing(
    tmp_path: Path,
) -> None:
    """A linked, untagged target root is never tagged, yet a stale package still rebuilds.

    #3001 cargo-build-dir-layout: whichever layout this cargo wrote, stale
    units of the other layout are planted too, so the removal is judged on
    both; another package's new-layout unit stays.
    """
    root = _build_sandbox(tmp_path)
    shared = tmp_path / "shared-target"
    shared.mkdir()
    (root / "rs" / "target").symlink_to(shared)

    first = _run_launcher(root)
    assert first.returncode == 0, first.stderr
    assert first.stdout == "v1\n"
    assert "without cargo clean" in first.stderr
    assert not (shared / "CACHEDIR.TAG").exists()
    (release,) = shared.glob("*/release")
    stale = [
        release / "build/tick-hub/0123456789abcdef/fingerprint/stale",
        release / ".fingerprint/tick-hub-0123456789abcdef/stale",
    ]
    kept = release / "build/agentctl/0123456789abcdef/fingerprint/kept"
    for path in [*stale, kept]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("unit\n")

    library = root / "rs" / "tick-hub" / "src" / "lib.rs"
    original_stat = library.stat()
    library.write_text('pub fn message() -> &\'static str { "v2" }\n')
    os.utime(library, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))
    changed = _run_launcher(root)
    assert changed.returncode == 0, changed.stderr
    assert changed.stdout == "v2\n"
    assert "without cargo clean" in changed.stderr
    assert not (shared / "CACHEDIR.TAG").exists()
    assert not any(path.exists() for path in stale)
    assert kept.is_file()


def test_cargo_clean_failure_prints_cargo_reason(tmp_path: Path) -> None:
    """A clean refusal is shown, not silenced by --quiet, and nothing cached runs."""
    root = _build_sandbox(tmp_path)
    real_cargo = shutil.which("cargo")
    assert real_cargo is not None
    wrapper_dir = tmp_path / "refusing cargo"
    wrapper_dir.mkdir()
    clean_args = tmp_path / "clean-args"
    wrapper = wrapper_dir / "cargo"
    wrapper.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = clean ]; then\n'
        '  printf "%s\\n" "$*" >"$AGENT_UTILS_TEST_CLEAN_ARGS"\n'
        '  echo "error: synthetic clean refusal" >&2\n'
        "  exit 101\n"
        "fi\n"
        'exec "$AGENT_UTILS_TEST_REAL_CARGO" "$@"\n'
    )
    _chmod_x(wrapper)

    failed = _run_launcher(
        root,
        extra_env={
            "PATH": str(wrapper_dir) + os.pathsep + os.environ["PATH"],
            "AGENT_UTILS_TEST_REAL_CARGO": real_cargo,
            "AGENT_UTILS_TEST_CLEAN_ARGS": str(clean_args),
        },
    )
    assert failed.returncode != 0
    assert failed.stdout == ""
    assert "error: synthetic clean refusal" in failed.stderr
    assert "Cargo clean failed; no cached Rust artifact was executed" in failed.stderr
    assert "--quiet" not in clean_args.read_text()


def _run_direct(
    root: Path, extra_env: Mapping[str, str | None]
) -> subprocess.CompletedProcess[str]:
    """Invoke the tracked Cargo launcher directly (no resolver).

    A None value removes the variable, for cases whose subject is the
    variable's absence (an unset PATH, not an empty one).
    """
    env = {**os.environ, "CARGO_NET_OFFLINE": "true"}
    for name, value in extra_env.items():
        if value is None:
            env.pop(name, None)
        else:
            env[name] = value
    return subprocess.run(
        [str(root / "rs" / "bin" / "tick-hub")],
        cwd=root,
        capture_output=True,
        text=True,
        env=env,
        check=False,
        timeout=120,
    )


def test_probe_and_no_build_cold_cache_never_build(tmp_path: Path) -> None:
    """Cold cache: probe reports cold (75) and no-build refuses (127) without building.

    This is the install contract for callers that hold their own locks: the first
    call must never pay a lazy build under the checkout cache lock.
    """
    root = _build_sandbox(tmp_path)

    # A logging cargo wrapper proves neither refused path ever ran Cargo.
    real_cargo = shutil.which("cargo")
    assert real_cargo is not None
    wrapper_dir = tmp_path / "cargo-log"
    wrapper_dir.mkdir()
    cargo_log = tmp_path / "cargo-calls.log"
    cargo_wrapper = wrapper_dir / "cargo"
    cargo_wrapper.write_text(
        "#!/bin/sh\n"
        'printf "%s\\n" "$*" >>"$AGENT_UTILS_TEST_CARGO_LOG"\n'
        'exec "$AGENT_UTILS_TEST_REAL_CARGO" "$@"\n'
    )
    _chmod_x(cargo_wrapper)
    logged_env = {
        "PATH": str(wrapper_dir) + os.pathsep + os.environ["PATH"],
        "AGENT_UTILS_TEST_REAL_CARGO": real_cargo,
        "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
    }

    probe = _run_direct(
        root, {"AGENT_UTILS_RS_PROBE_ONLY": "1", **logged_env}
    )
    assert probe.returncode == 75, probe.stderr
    assert probe.stdout == ""
    assert "cache=cold" in probe.stderr

    refused = _run_launcher(
        root, extra_env={"AGENT_UTILS_RS_NO_BUILD": "1", **logged_env}
    )
    assert refused.returncode == 127, refused.stderr
    assert refused.stdout == ""
    assert "AGENT_UTILS_RS_NO_BUILD=1" in refused.stderr
    assert "AGENT_UTILS_RS_ENSURE_ONLY=1 rs/bin/tick-hub" in refused.stderr

    # Nothing was built or published by either refused path, and Cargo never ran.
    assert not cargo_log.exists()
    assert not list((root / "rs" / "target").glob("*/release/tick-hub"))
    assert not (root / "rs" / ".agent-utils-snapshots").exists()


def test_ensure_prebuild_publishes_snapshot_for_no_build(tmp_path: Path) -> None:
    """The ensure prebuild alone leaves a no-build caller able to exec the fast path."""
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"
    _git_commit(root, "pin v1")
    # The first committed call takes the slow path and stamps HEAD.
    assert _run_launcher(root).stdout == "v1\n"

    # Remove every published snapshot; only the ensure prebuild may republish.
    snapshots = root / "rs" / ".agent-utils-snapshots"
    shutil.rmtree(snapshots)
    ensured = _run_launcher(root, ensure_only=True)
    assert ensured.returncode == 0, ensured.stderr
    target = Path(ensured.stdout.strip())
    # The ensure stdout contract is unchanged: the Cargo target path.
    assert target.name == "tick-hub" and "release" in target.parts
    published = list((snapshots / "tick-hub").glob("*/tick-hub"))
    assert len(published) == 1

    probe = _run_direct(root, {"AGENT_UTILS_RS_PROBE_ONLY": "1"})
    assert probe.returncode == 0, probe.stderr
    # The probe reports the snapshot; it does not execute the tool.
    assert Path(probe.stdout.strip()) == published[0]

    warm = _run_launcher(root, extra_env={"AGENT_UTILS_RS_NO_BUILD": "1"})
    assert warm.returncode == 0, warm.stderr
    assert warm.stdout == "v1\n"
    assert "cache=verified" in warm.stderr


def test_no_build_does_not_block_the_ensure_prebuild(tmp_path: Path) -> None:
    """An environment carrying NO_BUILD permanently can still run its pin-bump prebuild."""
    root = _build_sandbox(tmp_path)
    ensured = _run_launcher(
        root, ensure_only=True, extra_env={"AGENT_UTILS_RS_NO_BUILD": "1"}
    )
    assert ensured.returncode == 0, ensured.stderr
    assert Path(ensured.stdout.strip()).is_file()
    # The combined mode publishes the snapshot too, like a plain ensure run.
    published = list(
        (root / "rs" / ".agent-utils-snapshots" / "tick-hub").glob("*/tick-hub")
    )
    assert len(published) == 1


def test_ambient_probe_only_through_resolver_still_runs_the_tool(
    tmp_path: Path,
) -> None:
    """A leaked AGENT_UTILS_RS_PROBE_ONLY must not turn a dispatch into a probe."""
    root = _build_sandbox(tmp_path)
    result = _run_launcher(root, extra_env={"AGENT_UTILS_RS_PROBE_ONLY": "1"})
    assert result.returncode == 0, result.stderr
    assert result.stdout == "v1\n"


def _path_without_rust_toolchain(tmp_path: Path) -> Path:
    """Ordinary launcher tools only, no rustc or cargo (#2929).

    Returns the shim directory, so a case can add back exactly one toolchain
    piece (a logging cargo, a broken rustc) and no other (#2952).
    """
    shim = tmp_path / "no-rust-path"
    shim.mkdir(exist_ok=True)
    for name in (
        "bash", "basename", "cat", "cp", "cut", "dirname", "env", "flock",
        "git", "mkdir", "mktemp", "mv", "pwd", "readlink", "rm", "sed",
        "sha256sum", "sort", "stat",
    ):
        found = shutil.which(name)
        if found is not None and not (shim / name).exists():
            (shim / name).symlink_to(found)
    return shim


def _add_logging_cargo(shim: Path) -> None:
    """A cargo that records its arguments and toolchain env, then fails.

    The log's path arrives by environment, so the same shim proves both
    "cargo never ran" (no log) and "this is what cargo would have seen".
    """
    cargo = shim / "cargo"
    lines = [
        "#!/bin/sh",
        'printf "%s\\n" "$*" >>"$AGENT_UTILS_TEST_CARGO_LOG"',
    ]
    for name in (
        "RUSTC", "RUSTUP_TOOLCHAIN", "RUSTUP_HOME", "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_HOME", "CARGO_BUILD_TARGET", "CARGO_PROFILE_DEV_DEBUG",
        "AGENTCTL_SOURCE_FP",
    ):
        lines.append(
            f'printf "{name}=%s\\n" "${{{name}-<unset>}}" '
            '>>"$AGENT_UTILS_TEST_CARGO_LOG"'
        )
    lines.append("exit 99")
    cargo.write_text("\n".join(lines) + "\n")
    _chmod_x(cargo)


def _add_rustc_shim(shim: Path, body: str) -> None:
    rustc = shim / "rustc"
    rustc.write_text("#!/bin/sh\n" + body)
    _chmod_x(rustc)


_NO_BUILD_ENV = {
    "RUSTC": "",
    "RUSTUP_TOOLCHAIN": "",
    "RUSTC_WRAPPER": "",
    "RUSTC_WORKSPACE_WRAPPER": "",
    "RUSTFLAGS": "",
    "CARGO_ENCODED_RUSTFLAGS": "",
    "AGENTCTL_SOURCE_FP": "",
    **{
        name: ""
        for name in os.environ
        if name.endswith(("_SOURCE_COMMIT", "_SOURCE_DIRTY"))
    },
}


def _without_build_overrides() -> dict[str, str]:
    """Empty build-affecting values, profile ones included: no overrides."""
    return {
        **_NO_BUILD_ENV,
        **{name: "" for name in os.environ if name.startswith("CARGO_PROFILE_")},
    }


def test_verified_snapshot_runs_without_rustc(tmp_path: Path) -> None:
    """#2929: a stamped snapshot needs no compiler to exec; only a build does."""
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"
    _git_commit(root, "pin v1")
    assert _run_launcher(root).stdout == "v1\n"
    path = _path_without_rust_toolchain(tmp_path)
    env = {"PATH": str(path), **_NO_BUILD_ENV}
    warm = _run_direct(root, env)
    assert warm.returncode == 0, warm.stderr
    assert warm.stdout == "v1\n"
    assert "cache=verified" in warm.stderr
    probe = _run_direct(root, {"AGENT_UTILS_RS_PROBE_ONLY": "1", **env})
    assert probe.returncode == 0, probe.stderr
    assert Path(probe.stdout.strip()).name == "tick-hub"
    # An explicit build-affecting override is doubt: no rustc-less fast path.
    doubt = _run_direct(root, {**env, "RUSTFLAGS": "-C opt-level=0"})
    assert doubt.returncode == 127
    assert "v1" not in doubt.stdout


def test_cold_cache_without_rustc_reports_cold_then_named_refusal(
    tmp_path: Path,
) -> None:
    """#2929: probe/no-build answer on their own terms; the build names rustc."""
    root = _build_sandbox(tmp_path)
    env = {"PATH": str(_path_without_rust_toolchain(tmp_path)), **_NO_BUILD_ENV}
    probe = _run_direct(root, {"AGENT_UTILS_RS_PROBE_ONLY": "1", **env})
    assert probe.returncode == 75, probe.stderr
    refused = _run_direct(root, {"AGENT_UTILS_RS_NO_BUILD": "1", **env})
    assert refused.returncode == 127, refused.stderr
    assert "AGENT_UTILS_RS_NO_BUILD=1" in refused.stderr
    build = _run_direct(root, env)
    assert build.returncode == 127, build.stderr
    assert "requires Rust compiler" in build.stderr


def test_cargo_present_without_rustc_refuses_127_before_cargo(
    tmp_path: Path,
) -> None:
    """#2952: cargo never substitutes for rustc, whatever PATH tricks apply.

    A logging cargo is present and rustc is absent. An executable rustc in
    the checkout, an empty PATH entry, and a relative PATH entry are not a
    compiler, and an unset PATH is not the shell's default PATH. Probe and
    no-build keep their own answers; the build and the ensure prebuild
    refuse 127 naming rustc, and cargo never runs.
    """
    root = _build_sandbox(tmp_path)
    shim = _path_without_rust_toolchain(tmp_path)
    _add_logging_cargo(shim)
    decoy = root / "rustc"
    decoy.write_text("#!/bin/sh\necho 'host: decoy'\nexit 0\n")
    _chmod_x(decoy)
    cargo_log = tmp_path / "cargo-calls.log"
    env: dict[str, str | None] = {
        "PATH": os.pathsep.join(["", ".", str(shim)]),
        "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
        **_without_build_overrides(),
    }
    probe = _run_direct(root, {"AGENT_UTILS_RS_PROBE_ONLY": "1", **env})
    assert probe.returncode == 75, probe.stderr
    refused = _run_direct(root, {"AGENT_UTILS_RS_NO_BUILD": "1", **env})
    assert refused.returncode == 127, refused.stderr
    assert "AGENT_UTILS_RS_NO_BUILD=1" in refused.stderr
    for mode in ({}, {"AGENT_UTILS_RS_ENSURE_ONLY": "1"}):
        build = _run_direct(root, {**mode, **env})
        assert build.returncode == 127, build.stderr
        assert build.stdout == ""
        assert "requires Rust compiler" in build.stderr
        assert "rustc" in build.stderr
    unset = _run_direct(root, {**env, "PATH": None})
    assert unset.returncode == 127, unset.stderr
    assert "requires Rust compiler" in unset.stderr
    assert not cargo_log.exists()


def test_bash_env_cannot_restore_a_stripped_toolchain(tmp_path: Path) -> None:
    """#3106: profile startup code isn't the caller's PATH.

    Bash reads BASH_ENV before a script's first line, so a profile that
    prepends its toolchain there used to undo PATH stripping entirely.
    The launcher then ran cargo clean and build, and a missing linker
    answered 3 instead of the named 127. Here the hook offers a usable
    rustc and a logging cargo, while the caller's PATH has neither.
    """
    root = _build_sandbox(tmp_path)
    shim = _path_without_rust_toolchain(tmp_path)
    toolchain = tmp_path / "profile-toolchain"
    toolchain.mkdir()
    _add_logging_cargo(toolchain)
    _add_rustc_shim(
        toolchain, "printf 'rustc 1.0.0\\nhost: x86_64-unknown-linux-gnu\\n'\n"
    )
    hook = tmp_path / "profile.sh"
    hook.write_text(f'PATH="{toolchain}:$PATH"\nexport PATH\n')
    cargo_log = tmp_path / "cargo-calls.log"
    env = {
        "PATH": str(shim),
        "BASH_ENV": str(hook),
        "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
        **_without_build_overrides(),
    }
    probe = _run_direct(root, {"AGENT_UTILS_RS_PROBE_ONLY": "1", **env})
    assert probe.returncode == 75, probe.stderr
    build = _run_direct(root, env)
    assert build.returncode == 127, build.stderr
    assert "requires Rust compiler" in build.stderr
    # Through the resolver too, whose own startup could otherwise hand the
    # restored PATH onward before the Cargo launcher ever sees the caller.
    resolved = _run_launcher(root, extra_env=env)
    assert resolved.returncode == 127, resolved.stderr
    assert "requires Rust compiler" in resolved.stderr
    assert not cargo_log.exists()


def test_broken_rustc_refuses_127_before_cargo(tmp_path: Path) -> None:
    """#2952: an unusable rustc is a named 127, not cargo's rc 3.

    `-vV` failing, reporting no host, and reporting an unusable host are
    the same refusal, and none of them may invoke cargo first.
    """
    root = _build_sandbox(tmp_path)
    shim = _path_without_rust_toolchain(tmp_path)
    _add_logging_cargo(shim)
    cargo_log = tmp_path / "cargo-calls.log"
    env = {
        "PATH": str(shim),
        "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
        **_without_build_overrides(),
    }
    for body in (
        "echo 'error: no toolchain' >&2\nexit 1\n",
        "echo 'rustc 0.0.0'\nexit 0\n",
        "printf 'rustc 0.0.0\\nhost: ..\\n'\nexit 0\n",
    ):
        _add_rustc_shim(shim, body)
        build = _run_direct(root, env)
        assert build.returncode == 127, build.stderr
        assert build.stdout == ""
        assert "requires Rust compiler" in build.stderr
        assert "rustc" in build.stderr
        assert "Cargo build failed" not in build.stderr
        assert not cargo_log.exists()


def test_empty_toolchain_env_does_not_reach_cargo(tmp_path: Path) -> None:
    """#2952: `RUSTC=` and friends are unset, not passed through empty.

    The logging cargo fails at once, so its record is the whole subject:
    the resolved absolute RUSTC, and no other build-affecting variable the
    caller set empty.
    """
    root = _build_sandbox(tmp_path)
    real_rustc = shutil.which("rustc")
    assert real_rustc is not None
    shim = _path_without_rust_toolchain(tmp_path)
    _add_logging_cargo(shim)
    cargo_log = tmp_path / "cargo-calls.log"
    empty = {
        **_without_build_overrides(),
        "RUSTUP_HOME": "",
        "CARGO_HOME": "",
        "CARGO_BUILD_TARGET": "",
        "CARGO_PROFILE_DEV_DEBUG": "",
    }
    failed = _run_direct(
        root,
        {
            "PATH": str(shim) + os.pathsep + str(Path(real_rustc).parent),
            "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
            **empty,
        },
    )
    assert failed.returncode == 3, failed.stderr
    recorded = cargo_log.read_text()
    assert f"RUSTC={real_rustc}\n" in recorded
    for name in (
        "RUSTUP_TOOLCHAIN", "RUSTUP_HOME", "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_HOME", "CARGO_BUILD_TARGET", "CARGO_PROFILE_DEV_DEBUG",
        "AGENTCTL_SOURCE_FP",
    ):
        assert empty[name] == ""
        assert f"{name}=<unset>\n" in recorded, recorded


def test_verified_snapshot_runs_with_broken_rustc(tmp_path: Path) -> None:
    """#2952: an unusable rustc does not block a verified snapshot.

    With no build-affecting override the snapshot execs and probes as it
    does with no compiler at all. An override is doubt the stamp cannot be
    shown to include, so that call reaches the slow path and refuses 127
    naming rustc, still before cargo.
    """
    root = _build_sandbox(tmp_path)
    assert _run_launcher(root).stdout == "v1\n"
    _git_commit(root, "pin v1")
    assert _run_launcher(root).stdout == "v1\n"
    shim = _path_without_rust_toolchain(tmp_path)
    _add_logging_cargo(shim)
    _add_rustc_shim(shim, "echo 'error: no toolchain' >&2\nexit 1\n")
    cargo_log = tmp_path / "cargo-calls.log"
    env = {
        "PATH": str(shim),
        "AGENT_UTILS_TEST_CARGO_LOG": str(cargo_log),
        **_without_build_overrides(),
    }
    warm = _run_direct(root, env)
    assert warm.returncode == 0, warm.stderr
    assert warm.stdout == "v1\n"
    assert "cache=verified" in warm.stderr
    probe = _run_direct(root, {"AGENT_UTILS_RS_PROBE_ONLY": "1", **env})
    assert probe.returncode == 0, probe.stderr
    assert Path(probe.stdout.strip()).name == "tick-hub"
    doubt = _run_direct(root, {**env, "RUSTFLAGS": "-C opt-level=0"})
    assert doubt.returncode == 127, doubt.stderr
    assert "requires Rust compiler" in doubt.stderr
    assert "v1" not in doubt.stdout
    assert not cargo_log.exists()
