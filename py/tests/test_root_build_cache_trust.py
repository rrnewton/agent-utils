"""Root-helper build-cache trust: one slot's subdirectory, nothing wider.

The mount table is injected, so a positive loop proof doesn't need a
real image. The helper runs standalone as root, and the last test
proves the installed shape (sandbox.py beside the real YAML parser)
under ``-I -S`` rather than through the package.
"""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from wrkslots import sandbox


def _slug(project: Path) -> str:
    digest = hashlib.sha256(str(project).encode()).hexdigest()[:8]
    return f"{project.name}-{digest}"


def _fixture(tmp_path: Path, *, slot: str = "s1") -> tuple[dict[str, str], Path, Path]:
    base_tmp = Path(os.path.realpath(tmp_path))
    project = base_tmp / "project"
    home = base_tmp / "home"
    project.mkdir()
    home.mkdir()
    base = base_tmp / "mnt" / "build-out"
    trusted = {
        "home": str(home),
        "user": "worker",
        "control": str(project / "worktrees"),
        "slot_path": str(project / "worktrees" / "slots" / "s1"),
        "project_root": str(project),
        "slot": slot,
        "project_slug": _slug(project) if slot else "",
    }
    return trusted, project, base


def _write(project: Path, text: str) -> None:
    (project / ".wrkslots.yml").write_text(text, encoding="utf-8")


def _mounts(*rows: tuple[str, str]) -> str:
    return "".join(f"{source} {point} btrfs rw,relatime 0 0\n" for source, point in rows)


def _cache(base: Path, project: Path, slot: str = "s1") -> Path:
    return base / _slug(project) / slot


def test_positive_loop_trusts_only_the_slot_subdirectory(tmp_path: Path) -> None:
    trusted, project, base = _fixture(tmp_path)
    _write(project, f"build_cache_root: {base}\n")
    mounts = _mounts(("/dev/md0", "/"), ("/dev/loop7", str(base)))
    assert sandbox._proven_build_cache(trusted, mounts) == str(_cache(base, project))


def test_sibling_cache_and_the_base_itself_are_refused(tmp_path: Path) -> None:
    trusted, project, _tmp_base = _fixture(tmp_path)
    # /tmp is itself an allowed root, so the image has to sit where a
    # real one does or the sibling would pass for the wrong reason.
    base = Path("/mnt/build-out")
    _write(project, f"build_cache_root: {base}\n")
    control = Path(trusted["control"])
    slot_path = Path(trusted["slot_path"])
    home = Path(trusted["home"])
    own = _cache(base, project)
    sibling = _cache(base, project, "s2")
    for directory in (control / "state", slot_path):
        directory.mkdir(parents=True, exist_ok=True)
    view: dict[str, object] = {
        "home": str(home),
        "home_layer": str(control / "state" / "home"),
        "cwd": str(slot_path),
        "binds": [[str(own), str(own)]],
        "masks": [],
        "read_only": [],
        "home_aliases": [],
        "home_binds": [],
    }
    mounts = _mounts(("/dev/loop7", str(base)))
    roots = sandbox._allowed_roots(trusted, view, os.getuid(), mounts)
    sandbox._check_root_paths(view, trusted, os.getuid(), roots_override=roots)
    for refused in (sibling, base, base / _slug(project)):
        view["binds"] = [[str(refused), str(refused)]]
        with pytest.raises(sandbox.SandboxError, match="outside the allowed roots"):
            sandbox._check_root_paths(view, trusted, os.getuid(), roots_override=roots)


def test_coordinator_box_gets_no_cache(tmp_path: Path) -> None:
    trusted, project, base = _fixture(tmp_path, slot="")
    _write(project, f"build_cache_root: {base}\n")
    assert sandbox._proven_build_cache(trusted, _mounts(("/dev/loop7", str(base)))) is None


@pytest.mark.parametrize(
    "rows",
    [
        # A tmpfs stacked over the image is what the path actually sits on.
        (("/dev/loop7", "{base}"), ("tmpfs", "{base}")),
        # A nearer mount wins over the image below it.
        (("/dev/loop7", "{base}"), ("tmpfs", "{base}/{slug}")),
        (("/dev/md0", "{base}"),),
        (("/dev/loop7p1", "{base}"),),
        (("/dev/loop", "{base}"),),
        (("/dev/loop7evil", "{base}"),),
        (("tmpfs", "/"),),
    ],
)
def test_mount_proof_picks_the_topmost_longest_exact_loop(
    tmp_path: Path, rows: tuple[tuple[str, str], ...]
) -> None:
    trusted, project, base = _fixture(tmp_path)
    _write(project, f"build_cache_root: {base}\n")
    mounts = _mounts(*[(s, p.format(base=base, slug=_slug(project))) for s, p in rows])
    assert sandbox._proven_build_cache(trusted, mounts) is None


def test_loop_stacked_over_a_tmpfs_is_the_topmost(tmp_path: Path) -> None:
    trusted, project, base = _fixture(tmp_path)
    _write(project, f"build_cache_root: {base}\n")
    mounts = _mounts(("tmpfs", str(base)), ("/dev/loop7", str(base)))
    assert sandbox._proven_build_cache(trusted, mounts) == str(_cache(base, project))


def test_mount_escapes_are_unescaped(tmp_path: Path) -> None:
    trusted, project, _base = _fixture(tmp_path)
    base = Path(os.path.realpath(tmp_path)) / "mnt" / "build out"
    _write(project, f'build_cache_root: "{base}"\n')
    mounts = _mounts(("/dev/loop7", str(base).replace(" ", "\\040")))
    assert sandbox._proven_build_cache(trusted, mounts) == str(_cache(base, project))


@pytest.mark.parametrize("prefix", ["/var", "/opt", "/srv", "/etc", "/run", "/usr", "/"])
def test_system_base_earns_no_trust(tmp_path: Path, prefix: str) -> None:
    trusted, project, _base = _fixture(tmp_path)
    base = Path(prefix) / "build-out" if prefix != "/" else Path("/")
    _write(project, f"build_cache_root: {base}\n")
    assert sandbox._proven_build_cache(trusted, _mounts(("/dev/loop7", str(base)))) is None


def test_symlinked_config_and_symlinked_cache_earn_nothing(tmp_path: Path) -> None:
    trusted, project, base = _fixture(tmp_path)
    mounts = _mounts(("/dev/loop7", str(base)))
    elsewhere = Path(os.path.realpath(tmp_path)) / "elsewhere.yml"
    elsewhere.write_text(f"build_cache_root: {base}\n", encoding="utf-8")
    (project / ".wrkslots.yml").symlink_to(elsewhere)
    assert sandbox._proven_build_cache(trusted, mounts) is None
    (project / ".wrkslots.yml").unlink()
    _write(project, f"build_cache_root: {base}\n")
    # The slot's own name pointing at a sibling must not become trust
    # in the sibling, and a symlinked slug is the same trick one level up.
    sibling = _cache(base, project, "s2")
    sibling.mkdir(parents=True)
    _cache(base, project).symlink_to(sibling)
    assert sandbox._proven_build_cache(trusted, mounts) is None
    _cache(base, project).unlink()
    shutil.rmtree(base / _slug(project))
    other = base / "other-project"
    (other / "s1").mkdir(parents=True)
    (base / _slug(project)).symlink_to(other)
    assert sandbox._proven_build_cache(trusted, mounts) is None


def test_relative_quoted_and_home_paths_use_the_real_yaml(tmp_path: Path) -> None:
    trusted, project, _base = _fixture(tmp_path)
    # Relative paths belong to the project root, never the helper's cwd.
    _write(project, "build_cache_root: caches/build-out\n")
    relative = project / "caches" / "build-out"
    assert sandbox._proven_build_cache(
        trusted, _mounts(("/dev/loop7", str(relative)))
    ) == str(_cache(relative, project))
    home_base = Path(trusted["home"]) / "build-out"
    for text in (
        'build_cache_root: "~/build-out"\n',
        "build_cache_root: '~/build-out' # the host image\n",
        "build_cache_root: $HOME/build-out\n",
        '{"build_cache_root": "~/build-out"}\n',
    ):
        _write(project, text)
        assert sandbox._proven_build_cache(
            trusted, _mounts(("/dev/loop7", str(home_base)))
        ) == str(_cache(home_base, project)), text
    _write(project, "build_cache_root: /mnt/$USER/build-out\n")
    user_base = Path("/mnt/worker/build-out")
    assert sandbox._proven_build_cache(
        trusted, _mounts(("/dev/loop7", str(user_base)))
    ) == str(_cache(user_base, project))


@pytest.mark.parametrize(
    "text",
    [
        "build_cache_root: {base}\nbuild_cache_root: {base}\n",
        '{{"build_cache_root": "{base}", "build_cache_root": "{base}"}}\n',
        "sandbox:\n  a: 1\n  a: 2\nbuild_cache_root: {base}\n",
        "sandbox:\n  build_cache_root: {base}\n",
        "# build_cache_root: {base}\n",
        "build_cache_root: none\n",
        "build_cache_root: null\n",
        "build_cache_root: ~\n",
        "build_cache_root: 7\n",
        "build_cache_root: [{base}]\n",
        "build_cache_root: &anchor {base}\n",
        "build_cache_root:\t{base}\n",
        "build_cache_root: {base}\n---\nbuild_cache_root: {base}\n",
        "not a mapping\n",
        "",
    ],
)
def test_ambiguous_or_off_config_earns_nothing(tmp_path: Path, text: str) -> None:
    trusted, project, base = _fixture(tmp_path)
    _write(project, text.format(base=base))
    assert sandbox._proven_build_cache(
        trusted, _mounts(("/dev/loop7", str(base)))
    ) is None


@pytest.mark.parametrize("slot", ["../s2", "s1/s2", "..", ".", "s 1"])
def test_traversal_slot_name_earns_nothing(tmp_path: Path, slot: str) -> None:
    trusted, project, base = _fixture(tmp_path)
    trusted["slot"] = slot
    _write(project, f"build_cache_root: {base}\n")
    assert sandbox._proven_build_cache(
        trusted, _mounts(("/dev/loop7", str(base)))
    ) is None


def test_missing_config_earns_nothing(tmp_path: Path) -> None:
    trusted, _project, base = _fixture(tmp_path)
    assert sandbox._proven_build_cache(
        trusted, _mounts(("/dev/loop7", str(base)))
    ) is None


def test_installed_shape_parses_yaml_standalone(tmp_path: Path) -> None:
    # The helper is copied out of the package and run with -I -S, so
    # the package isn't importable there. The checked sibling parser
    # is what makes the real YAML available in that shape; a missing
    # sibling earns no cache rather than a second parser.
    trusted, project, base = _fixture(tmp_path)
    _write(project, f'build_cache_root: "{base}"\n')
    installed = Path(os.path.realpath(tmp_path)) / "installed"
    installed.mkdir()
    source = Path(sandbox.__file__).resolve()
    shutil.copy(source, installed / "sandbox.py")
    driver = installed / "driver.py"
    driver.write_text(
        "import importlib.util, json, sys\n"
        "spec = importlib.util.spec_from_file_location('helper', sys.argv[1])\n"
        "module = importlib.util.module_from_spec(spec); sys.modules[spec.name] = module\n"
        "spec.loader.exec_module(module)\n"
        "print(module._proven_build_cache(json.loads(sys.argv[2]), sys.argv[3]))\n",
        encoding="utf-8",
    )
    import json

    mounts = _mounts(("/dev/loop7", str(base)))
    argv = [sys.executable, "-I", "-B", "-S", str(driver), str(installed / "sandbox.py"),
            json.dumps(trusted), mounts]
    missing = subprocess.run(argv, text=True, capture_output=True, check=False, timeout=60)
    assert missing.returncode == 0, missing.stderr
    assert missing.stdout.strip() == "None"
    shutil.copy(source.parent / "yamlconfig.py", installed / "yamlconfig.py")
    present = subprocess.run(argv, text=True, capture_output=True, check=False, timeout=60)
    assert present.returncode == 0, present.stderr
    assert present.stdout.strip() == str(_cache(base, project))
