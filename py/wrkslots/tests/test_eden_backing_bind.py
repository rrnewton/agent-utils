"""In-image Eden backing binds writable; host stays masked, bad stores refuse.

The matrix and seeding cases here are the shapes the #1567 reviews
drove by hand: a link recorded by its resolved name, a missing store
behind a linked root, leftovers that appear under the lock, a nested
suffix with a link inside it. Each one runs the real helper or the
real seeding handler, with only the lock, the registry, the subvolume
and Sapling itself stubbed.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import io
import json
import os
import shutil
from pathlib import Path
from types import SimpleNamespace
from typing import Callable, Iterator, Sequence, cast

import pytest

from wrkslots import cli, eden, imagecmd, sandbox, slotimage, worktreesimage

SeedHook = Callable[[Path, Path, Path, Path, Path], object]


def _binds(spec: dict[str, object]) -> list[list[str]]:
    return cast(list[list[str]], spec["binds"])


def _masks(spec: dict[str, object]) -> list[str]:
    return cast(list[str], spec["masks"])


def _view(root: Path, writable: bool) -> sandbox.SlotView:
    for name in ("home", "slot", "state", "control", "checkout",
                 "image/.eden-backing/repo", "image/.hgcache"):
        (root / name).mkdir(parents=True, exist_ok=True)
    return sandbox.SlotView(
        slot="s", slot_type="agent", slot_path=root / "slot",
        state_directory=root / "state", git_directories=(),
        control_directory=root / "control", representation="image",
        eden_checkout=root / "checkout",
        eden_backing=root / "image/.eden-backing/repo",
        eden_backing_writable=writable,
        eden_cache=root / "image/.hgcache" if writable else None,
    )


def _config(base: Path, suffix: str = "repo", state: str = "mounted") -> cli.Config:
    return cli.Config(
        config_path=base / ".wrkslots.yml", root=base, worktrees=base / "slots",
        control=base / "ctrl", machine="node-a", default_remote="origin",
        default_landed_ref="refs/remotes/origin/main", heartbeat_ttl_seconds=60,
        liveness_command=base / "live.py",
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="worktrees.img", size_bytes=1024**3,
            eden_backing_repos=(worktreesimage.EdenBacking("repo", suffix),),
        ),
        worktrees_image_state=state,
    )


def _entries_config(
    base: Path, entries: tuple[worktreesimage.EdenBacking, ...]
) -> cli.Config:
    config = _config(base)
    assert config.worktrees_image is not None
    return dataclasses.replace(
        config,
        worktrees_image=dataclasses.replace(
            config.worktrees_image, eden_backing_repos=entries
        ),
    )


def _store(base: Path, suffix: str = "repo") -> tuple[Path, Path, Path, Path]:
    mount = base / "ctrl/.slots-image"
    root = mount / ".eden-backing"
    return mount, root, root / suffix, mount / ".hgcache"


def test_in_image_backing_and_cache_bind(tmp_path: Path) -> None:
    view = _view(tmp_path, True)
    # A print hasn't created the cache, and its spec still names the
    # bind the real entry will make.
    (tmp_path / "image/.hgcache").rmdir()
    spec = sandbox.build_spec(
        view, sandbox.SandboxSettings(isolation="userns"),
        tmp_path / "home", tmp_path / "checkout",
    )
    binds = [tuple(item) for item in _binds(spec)]
    for path in (view.eden_backing, view.eden_cache):
        assert (str(path), str(path)) in binds
        assert str(path) not in _masks(spec)
    # A closed set masks even a healthy store and binds neither path.
    closed = sandbox.build_spec(
        view, sandbox.SandboxSettings(isolation="userns"),
        tmp_path / "home", tmp_path / "checkout", slot_writable=False,
    )
    assert str(view.eden_backing) in _masks(closed)
    assert all(str(view.eden_backing) not in item for item in _binds(closed))


def test_host_backing_stays_masked(tmp_path: Path) -> None:
    view = _view(tmp_path, False)
    spec = sandbox.build_spec(
        view, sandbox.SandboxSettings(isolation="userns"),
        tmp_path / "home", tmp_path / "checkout",
    )
    assert str(view.eden_backing) in _masks(spec)
    assert all(str(view.eden_backing) not in item for item in _binds(spec))


@pytest.mark.parametrize(
    ("rel", "message"),
    [
        ("image/.eden-backing/repo/alias", "must not overlap the Eden backing"),
        ("image/.hgcache/alias", "must not overlap the Eden cache"),
        ("image", "must not overlap the Eden backing"),
    ],
)
def test_alias_cannot_overlap_backing_or_cache(
    tmp_path: Path, rel: str, message: str
) -> None:
    view = _view(tmp_path, True)
    target = tmp_path / rel
    target.mkdir(parents=True, exist_ok=True)
    with pytest.raises(sandbox.SandboxError, match=message):
        sandbox.checkout_alias_bind(
            view.slot_path, view.eden_checkout, target,
            "userns", [], view.eden_backing, view.eden_cache,
        )


@pytest.mark.parametrize(
    ("case", "fragment"),
    [
        ("healthy", ""), ("missing-cache", ""), ("host", ""), ("sibling", ""),
        ("linked-cache", "Eden cache"),
        ("broken-cache", "[Errno 17] File exists"),
        ("file-cache", "[Errno 17] File exists"),
        ("missing-backing", "Eden backing"), ("linked-backing", "Eden backing"),
        ("file-backing", "Eden backing"), ("linked-root", "Eden backing root"),
        ("linked-root-missing", "Eden backing root"),
        ("linked-mount", "image mount"), ("internal", "Eden backing"),
        ("nested-internal", "Eden backing"),
        ("readonly-backing", "is not writable"),
        ("readonly-cache", "Eden cache"),
        ("readonly-mount", "[Errno 13] Permission denied"),
    ],
)
def test_writable_eden_matrix(tmp_path: Path, case: str, fragment: str) -> None:
    if case.startswith("readonly") and os.getuid() == 0:
        pytest.skip("root writes through 0o555")
    suffix = "team/repo" if case == "nested-internal" else "repo"
    config = _config(tmp_path, suffix)
    mount, root, lexical, cache = _store(tmp_path, suffix)
    recorded = lexical
    if case in ("linked-root", "linked-root-missing"):
        (tmp_path / "hostroot").mkdir(parents=True)
        if case == "linked-root":
            (tmp_path / "hostroot/repo").mkdir()
        cache.mkdir(parents=True)
        root.symlink_to(tmp_path / "hostroot", target_is_directory=True)
        recorded = tmp_path / "hostroot/repo"
    elif case == "linked-mount":
        (tmp_path / "hostimg/.eden-backing/repo").mkdir(parents=True)
        (tmp_path / "hostimg/.hgcache").mkdir()
        mount.parent.mkdir(parents=True)
        mount.symlink_to(tmp_path / "hostimg", target_is_directory=True)
    else:
        (root / "repo").mkdir(parents=True)
        cache.mkdir()
        if case == "linked-cache":
            cache.rmdir(); (tmp_path / "host").mkdir()
            cache.symlink_to(tmp_path / "host", target_is_directory=True)
        elif case == "broken-cache":
            cache.rmdir(); cache.symlink_to(tmp_path / "gone")
        elif case == "file-cache":
            cache.rmdir(); cache.write_text("x")
        elif case == "missing-cache":
            cache.rmdir()
        elif case == "missing-backing":
            (root / "repo").rmdir()
        elif case == "linked-backing":
            (root / "repo").rmdir(); (tmp_path / "host").mkdir()
            (root / "repo").symlink_to(tmp_path / "host", target_is_directory=True)
        elif case == "file-backing":
            (root / "repo").rmdir(); (root / "repo").write_text("x")
        elif case == "internal":
            (root / "repo").rmdir(); (root / "other").mkdir()
            (root / "repo").symlink_to(root / "other", target_is_directory=True)
            recorded = root / "other"
        elif case == "nested-internal":
            (root / "repo").rmdir(); (root / "other/repo").mkdir(parents=True)
            (root / "team").symlink_to(root / "other", target_is_directory=True)
            recorded = root / "other/repo"
        elif case == "host":
            (tmp_path / "hostrepo").mkdir(); cache.rmdir()
            cache.symlink_to(tmp_path / "hostrepo", target_is_directory=True)
            recorded = tmp_path / "hostrepo"
        elif case == "sibling":
            (root / "sibling").mkdir(); cache.rmdir(); recorded = root / "sibling"
        elif case == "readonly-backing":
            (root / "repo").chmod(0o555)
        elif case == "readonly-cache":
            cache.chmod(0o555)
        elif case == "readonly-mount":
            cache.rmdir(); mount.chmod(0o555)
    cache_before = os.path.lexists(cache)
    try:
        writable, held_cache, problem = imagecmd._writable_eden(
            config, recorded, repair=False
        )
    finally:
        for path in (root / "repo", cache, mount):
            if path.is_dir() and not path.is_symlink():
                path.chmod(0o755)
    assert held_cache == cache
    assert os.path.lexists(cache) == cache_before, "validation repaired the cache"
    if fragment:
        assert not writable and problem is not None and fragment in problem, problem
        if case in ("internal", "nested-internal"):
            assert str(lexical) in problem
    else:
        assert problem is None
        assert writable == (case in ("healthy", "missing-cache"))


def test_writable_eden_states_repair_and_direct(tmp_path: Path) -> None:
    config = _config(tmp_path)
    _mount, root, lexical, cache = _store(tmp_path)
    lexical.mkdir(parents=True)
    for state in ("not-mounted", "not-empty-unmounted", "wrong-mount",
                  "missing", "disabled"):
        object.__setattr__(config, "worktrees_image_state", state)
        writable, held, problem = imagecmd._writable_eden(config, lexical)
        assert not writable and held == cache
        assert problem == (
            f"worktrees image is {state}; mount or repair it before "
            "launching an Eden lane"
        )
        assert not os.path.lexists(cache)
        # An unrelated repository in the configuration doesn't make a
        # host backing refuse while the image is down.
        assert imagecmd._writable_eden(config, tmp_path / "host")[2] is None
    object.__setattr__(config, "worktrees_image_state", "mounted")
    # A fresh host backing creates nothing; the real entry repairs.
    assert imagecmd._writable_eden(config, tmp_path / "host") == (False, cache, None)
    assert not os.path.lexists(cache)
    assert imagecmd._writable_eden(config, lexical) == (True, cache, None)
    assert cache.is_dir()
    assert root.is_dir()
    # The direct layout names the slots directory as the mount.
    direct = tmp_path / "direct"
    settings = worktreesimage.WorktreesImageSettings(
        relative_path="image.img", size_bytes=1, mount_at="worktrees_dir",
        eden_backing_repos=(worktreesimage.EdenBacking("repo", "repo"),),
    )
    held_config = dataclasses.replace(
        _config(tmp_path / "elsewhere"), worktrees=direct, worktrees_image=settings
    )
    (direct / ".eden-backing/repo").mkdir(parents=True)
    assert imagecmd._writable_eden(
        held_config, direct / ".eden-backing/repo", repair=False
    ) == (True, direct / ".hgcache", None)


def test_shell_launch_judges_the_store_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = _config(tmp_path)
    _mount, _root, lexical, cache = _store(tmp_path)
    lexical.mkdir(parents=True)
    slot, checkout, alias = tmp_path / "slot", tmp_path / "checkout", tmp_path / "alias"
    for path in (slot, checkout, alias, tmp_path / "home"):
        path.mkdir()
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.setattr(cli, "_record_slot_directory", lambda _c, _r: slot)
    monkeypatch.setattr(cli, "_stored_path", lambda _c, path, _label: Path(path))
    calls: list[bool] = []
    real = imagecmd._writable_eden

    def counted(
        held: cli.Config, backing: Path | None, *, repair: bool = True
    ) -> tuple[bool, Path | None, str | None]:
        calls.append(repair)
        return real(held, backing, repair=repair)

    monkeypatch.setattr(imagecmd, "_writable_eden", counted)

    def record(repository: str) -> SimpleNamespace:
        return SimpleNamespace(
            slot="s", slot_type="agent",
            checkouts=[SimpleNamespace(
                vcs="eden", path=str(checkout), repository=repository
            )],
        )

    held = record(str(lexical))
    for isolation in ("userns", "root", "cgroup"):
        assert imagecmd._shell_launch(config, held, isolation, None)[2] == checkout
        assert calls == [False] * len(calls) and len(calls) == (
            ("userns", "root", "cgroup").index(isolation) + 1
        )
    assert imagecmd._shell_launch(config, held, "userns", str(alias))[2] == alias
    assert len(calls) == 4, "an aliased launch validated twice"
    assert not os.path.lexists(cache), "printing created the cache"
    # A missing cache isn't a cgroup alias's problem, and a relative
    # repository refuses in cgroup too.
    with pytest.raises(cli.Refusal, match="needs a file-system view"):
        imagecmd._shell_launch(config, held, "cgroup", str(alias))
    with pytest.raises(cli.Refusal, match="canonical absolute path"):
        imagecmd._shell_launch(config, record("relative/repo"), "cgroup", None)
    (tmp_path / "host").mkdir()
    cache.symlink_to(tmp_path / "host", target_is_directory=True)
    for isolation in ("userns", "root"):
        for given in (None, str(alias)):
            with pytest.raises(cli.Refusal, match="Eden cache"):
                imagecmd._shell_launch(config, held, isolation, given)
    assert imagecmd._shell_launch(config, held, "cgroup", None)[2] == checkout
    with pytest.raises(cli.Refusal, match="needs a file-system view"):
        imagecmd._shell_launch(config, held, "cgroup", str(alias))


def test_problem_refuses_writable_exempts_closed(tmp_path: Path) -> None:
    view = dataclasses.replace(_view(tmp_path, False), eden_problem="Eden cache is linked")
    settings = sandbox.SandboxSettings(isolation="userns")
    with pytest.raises(sandbox.SandboxError, match="linked"):
        sandbox.build_spec(view, settings, tmp_path / "home", tmp_path / "checkout")
    spec = sandbox.build_spec(
        view, settings, tmp_path / "home", tmp_path / "checkout", slot_writable=False
    )
    assert str(view.eden_backing) in _masks(spec)
    # Cgroup builds no view, so its spec doesn't report the store.
    sandbox.build_spec(
        view, sandbox.SandboxSettings(isolation="cgroup"),
        tmp_path / "home", tmp_path / "checkout",
    )


def test_enter_refuses_store_closed_alias_and_home_before_sudo(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    events: list[str] = []
    scope_error: list[str] = []

    def verify(*_args: object, **_kwargs: object) -> None:
        events.append("scope")
        if scope_error:
            raise sandbox.SandboxError(scope_error[0])

    monkeypatch.setattr(sandbox, "verify_in_scope", verify)
    monkeypatch.setattr(
        sandbox, "check_sudo", lambda **_kwargs: events.append("sudo")
    )
    monkeypatch.setattr(
        sandbox, "prepare_state", lambda *_args: events.append("prepare")
    )
    monkeypatch.delenv("WRKSLOTS_BOX", raising=False)
    alias = tmp_path / "alias"
    alias.mkdir()
    base = dataclasses.replace(
        _view(tmp_path, False), eden_cache=tmp_path / "image/.hgcache",
        eden_problem="Eden cache is linked", checkout_alias=alias,
    )
    settings = sandbox.SandboxSettings(isolation="root")
    expected = sandbox.SlicePlacement(None, "all.slice", "slot.slice")

    def enter(view: sandbox.SlotView, writable: bool) -> None:
        sandbox.enter_in_place(
            view, settings, ["true"], unit="run-1.scope", expected=expected,
            slot_writable=writable,
        )

    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    for view, writable, message in (
        (base, True, "Eden cache is linked"),
        (base, False, "refuses a closed set"),
        (dataclasses.replace(base, eden_problem=None), False, "refuses a closed set"),
        (dataclasses.replace(base, checkout_alias=None), True, "Eden cache is linked"),
    ):
        events.clear()
        with pytest.raises(sandbox.SandboxError, match=message):
            enter(view, writable)
        assert events == ["scope"], (message, events)
    # The printed plan gives the same reasons, and a wrong scope
    # still wins over the store in both.
    with pytest.raises(sandbox.SandboxError, match="refuses a closed set"):
        sandbox.in_scope_plan(
            base, settings, ["true"], unit="run-1.scope", expected=expected,
            slot_writable=False,
        )
    scope_error.append("wrong scope")
    for call in (
        lambda: enter(base, True),
        lambda: sandbox.in_scope_plan(
            base, settings, ["true"], unit="run-1.scope", expected=expected
        ),
    ):
        with pytest.raises(sandbox.SandboxError, match="wrong scope"):
            call()
    scope_error.clear()
    monkeypatch.setenv("HOME", "/")
    events.clear()
    with pytest.raises(sandbox.SandboxError, match="HOME=/"):
        enter(base, False)
    assert events == ["scope"]


def test_current_state_classifies_the_nested_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Nested layout: control is the slots directory itself, so the
    # binds mount is <worktrees>/.slots-image and its parent is a
    # different path altogether.
    worktrees = tmp_path / "worktrees"
    mount = worktrees / ".slots-image"
    (mount / "s1").mkdir(parents=True)
    settings = worktreesimage.WorktreesImageSettings(
        relative_path="worktrees.img", size_bytes=1024**3
    )
    monkeypatch.setattr(
        worktreesimage, "host_mount_table",
        lambda **_kwargs: [slotimage.MountEntry(
            mount_point=mount, fstype="btrfs", source="/dev/loop99"
        )],
    )
    assert worktreesimage.current_state(
        tmp_path, worktrees, worktrees, settings
    ) == worktreesimage.MOUNTED
    monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *_a: "simple")
    report = worktreesimage.status_report(tmp_path, worktrees, worktrees, settings)
    assert report["mount_point"] == str(mount)
    assert report["state"] == worktreesimage.MOUNTED


@dataclasses.dataclass
class _Seed:
    result: str
    output: str
    base: Path
    mount: Path
    root: Path
    final: Path
    cache: Path
    events: list[str]
    fsynced: list[Path]
    cloned: list[Path]
    argvs: list[list[str]]

    def report(self) -> dict[str, object]:
        return cast(dict[str, object], json.loads(self.output))


def _fake_backing(root: Path, default: str | None = "fb:source-repo") -> None:
    (root / ".hg/store").mkdir(parents=True)
    (root / ".hg/requires").write_text("remotefilelog\nstore\n")
    (root / ".hg/store/requires").write_text("lazychangelog\n")
    (root / ".hg/store/data.bin").write_bytes(b"x" * 100)
    (root / ".hg/hgrc").write_text(
        "" if default is None else f"[paths]\ndefault = {default}\n"
    )


def _leftover(root: Path, token: str = "aaaa1111", name: str = "repo") -> Path:
    path = root / f".seeding-{name}-{token}"
    path.mkdir(parents=True)
    (path / "keep").write_text("evidence")
    return path


def _seed_case(
    base: Path, *, suffix: str = "repo", yes: bool = True, clean: bool = False,
    fmt: str = "json", prep: SeedHook | None = None,
    during_lock: SeedHook | None = None, during_clone: SeedHook | None = None,
    during_ensure_root: SeedHook | None = None,
    cache_race: str | None = None, mounted: str = "mounted",
    in_use: bool = False, default: str | None = "fb:source-repo",
) -> _Seed:
    """Drive the real seeding handler; stub the lock, registry and Sapling."""
    base.mkdir(parents=True, exist_ok=True)
    config = _config(base, suffix)
    mount, root, final, cache = _store(base, suffix)
    mount.mkdir(parents=True)
    source = base / "source"
    _fake_backing(source, default)
    if prep is not None:
        prep(base, mount, root, final, cache)
    events: list[str] = []
    fsynced: list[Path] = []
    cloned: list[Path] = []
    argvs: list[list[str]] = []

    @contextlib.contextmanager
    def locks(_config: object, _wait: object) -> Iterator[None]:
        events.append("lock")
        if during_lock is not None:
            during_lock(base, mount, root, final, cache)
        yield

    def ensure_root(_mount: Path) -> Path:
        events.append("ensure_root")
        if during_ensure_root is not None:
            during_ensure_root(base, mount, root, final, cache)
        root.mkdir(exist_ok=True)
        return root

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        # Sapling alone is stubbed: the real clone builds the argv,
        # rewrites the default and proves the staging standalone.
        argvs.append(list(argv))
        if list(argv[:2]) == ["sl", "clone"]:
            staging = Path(argv[-1])
            cloned.append(staging)
            events.append(
                f"clone(cache_dir={cache.is_dir() and not cache.is_symlink()})"
            )
            if during_clone is not None:
                during_clone(base, mount, root, final, cache)
            _fake_backing(staging, str(source))
            return 0, "", ""
        return 0, "a" * 40 + "\n", ""

    real_ensure = imagecmd._ensure_seed_directory

    def ensure_directory(path: Path, what: str) -> None:
        if path == cache and cache_race == "link-before":
            (base / "host").mkdir(exist_ok=True)
            cache.symlink_to(base / "host", target_is_directory=True)
        real_ensure(path, what)
        if path == cache and cache_race in ("file-after", "gone-after"):
            cache.rmdir()
            if cache_race == "file-after":
                cache.write_text("x")

    checkout = SimpleNamespace(vcs="eden", repository=str(final))
    patches: list[tuple[object, str, object]] = [
        (imagecmd, "_wt_settings", lambda _a: (config, config.worktrees_image)),
        (cli, "_mutation_locks", locks),
        (cli, "_load_active", lambda _c: SimpleNamespace(slots=(
            [SimpleNamespace(slot="s1", checkouts=[checkout])] if in_use else []
        ))),
        (worktreesimage, "ensure_eden_backing_root", ensure_root),
        (worktreesimage, "current_state", lambda *_a: mounted),
        (worktreesimage, "qgroup_referenced_bytes", lambda *_a: 0),
        (cli, "_eden_runner", runner),
        (imagecmd, "_ensure_seed_directory", ensure_directory),
        (imagecmd, "_fsync_directory", fsynced.append),
    ]
    saved = [(target, name, getattr(target, name)) for target, name, _ in patches]
    for target, name, value in patches:
        setattr(target, name, value)
    args = argparse.Namespace(
        name=None, source=str(source), yes=yes, format=fmt,
        clean_staging=clean, wait_lock=False,
    )
    output = io.StringIO()
    try:
        with contextlib.redirect_stdout(output):
            result = f"rc={imagecmd._cmd_wt_seed_eden_backing(args)}"
    except Exception as exc:  # the refusal text is the assertion
        result = f"{type(exc).__name__}: {exc}"
    finally:
        for target, name, value in reversed(saved):
            setattr(target, name, value)
        for path in (mount, root, cache):
            if path.is_dir() and not path.is_symlink():
                path.chmod(0o755)
    return _Seed(result, output.getvalue(), base, mount, root, final, cache,
                 events, fsynced, cloned, argvs)


def test_seed_nested_and_clean_seen_leftovers(tmp_path: Path) -> None:
    deep = _seed_case(tmp_path / "deep", suffix="team/sub/repo")
    assert deep.result == "rc=0", deep.result
    assert (deep.final / ".hg/requires").is_file()
    assert deep.fsynced == [deep.final.parent, deep.root / "team", deep.root, deep.mount]

    def prep(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        _leftover(root)
        _leftover(root, "abcd1234", "repo-2")

    cleaned = _seed_case(tmp_path / "clean", clean=True, prep=prep)
    assert cleaned.result == "rc=0", cleaned.result
    assert not (cleaned.root / ".seeding-repo-aaaa1111").exists()
    assert (cleaned.root / ".seeding-repo-2-abcd1234/keep").is_file()
    assert cleaned.report()["staging_leftovers"] == [".seeding-repo-aaaa1111"]
    assert cleaned.report()["problem"] is None
    # Another backing's staging doesn't even block a plain seed.
    plain = _seed_case(
        tmp_path / "plain",
        prep=lambda _b, _m, root, _f, _c: _leftover(root, "abcd1234", "repo-2"),
    )
    assert plain.result == "rc=0", plain.result


@pytest.mark.parametrize("clean", [False, True])
def test_seed_leftover_appearing_under_the_lock_refuses(
    tmp_path: Path, clean: bool
) -> None:
    held = _seed_case(
        tmp_path, clean=clean,
        during_lock=lambda _b, _m, root, _f, _c: _leftover(root, "bbbb2222"),
    )
    assert "appeared" in held.result, held.result
    assert (held.root / ".seeding-repo-bbbb2222/keep").is_file()
    assert "clone" not in " ".join(held.events)


def test_seed_reclassifies_the_mount_and_the_suffix_under_the_lock(
    tmp_path: Path,
) -> None:
    def stale_dirs(_b: Path, _m: Path, root: Path, _f: Path, cache: Path) -> None:
        root.mkdir()
        cache.mkdir()

    stale = _seed_case(
        tmp_path / "stale", mounted="not-empty-unmounted", prep=stale_dirs
    )
    assert "not-empty-unmounted" in stale.result
    assert "clone" not in " ".join(stale.events)

    def swap(base: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        (base / "host").mkdir()
        root.mkdir(exist_ok=True)
        (root / "team").symlink_to(base / "host", target_is_directory=True)

    appeared = _seed_case(
        tmp_path / "appeared", suffix="team/repo", during_lock=swap
    )
    assert "Eden backing parent" in appeared.result, appeared.result
    assert not (tmp_path / "appeared/host/repo").exists()

    def present(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        (root / "team").mkdir(parents=True)

    def replace(base: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        (base / "host").mkdir()
        (root / "team").rmdir()
        (root / "team").symlink_to(base / "host", target_is_directory=True)

    swapped = _seed_case(
        tmp_path / "swapped", suffix="team/repo", prep=present, during_lock=replace
    )
    assert "Eden backing parent" in swapped.result
    assert not (tmp_path / "swapped/host/repo").exists()


def test_seed_validates_before_it_deletes_anything(tmp_path: Path) -> None:
    if os.getuid() == 0:
        pytest.skip("root writes through 0o555")

    def readonly(_b: Path, mount: Path, root: Path, _f: Path, _c: Path) -> None:
        _leftover(root)
        mount.chmod(0o555)

    held = _seed_case(tmp_path / "readonly", clean=True, prep=readonly)
    assert "not writable" in held.result, held.result
    assert (held.root / ".seeding-repo-aaaa1111/keep").is_file()

    racing = _seed_case(
        tmp_path / "racing", suffix="team/repo", clean=True, cache_race="link-before",
        prep=lambda _b, _m, root, _f, _c: _leftover(root),
    )
    assert "Eden cache" in racing.result, racing.result
    assert (racing.root / ".seeding-repo-aaaa1111/keep").is_file()
    assert not (racing.root / "team").exists()

    def parent_file(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        root.mkdir()
        (root / "team").write_text("x")
        _leftover(root)

    blocked = _seed_case(
        tmp_path / "parent", suffix="team/repo", clean=True, prep=parent_file
    )
    assert "Eden backing parent" in blocked.result
    assert (blocked.root / ".seeding-repo-aaaa1111/keep").is_file()

    for race in ("file-after", "gone-after"):
        gone = _seed_case(tmp_path / race, cache_race=race)
        assert "Eden cache" in gone.result, (race, gone.result)
        assert "clone" not in " ".join(gone.events)

    def mixed(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        _leftover(root)
        (root / ".seeding-repo-ffff9999").write_text("file")

    partial = _seed_case(tmp_path / "mixed", clean=True, prep=mixed)
    assert "remove it by hand" in partial.result, partial.result
    assert (partial.root / ".seeding-repo-aaaa1111/keep").is_file()
    assert (partial.root / ".seeding-repo-ffff9999").is_file()


def test_seed_dry_run_names_the_problem_and_the_lexical_destination(
    tmp_path: Path,
) -> None:
    def linked_cache(base: Path, _m: Path, _r: Path, _f: Path, cache: Path) -> None:
        (base / "host").mkdir()
        cache.symlink_to(base / "host", target_is_directory=True)

    held = _seed_case(tmp_path / "cache", yes=False, prep=linked_cache)
    assert held.result == "rc=0"
    assert "Eden cache" in str(held.report()["problem"])
    assert held.report()["destination"] == str(held.final)

    def linked_root(base: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        (base / "hostroot").mkdir()
        root.symlink_to(base / "hostroot", target_is_directory=True)

    rooted = _seed_case(tmp_path / "root", yes=False, fmt="human", prep=linked_root)
    assert "would refuse" in rooted.output
    assert str(rooted.final) in rooted.output
    assert "hostroot/repo" not in rooted.output

    def linked_mount(base: Path, mount: Path, _r: Path, _f: Path, _c: Path) -> None:
        (base / "hostimg").mkdir()
        mount.rmdir()
        mount.symlink_to(base / "hostimg", target_is_directory=True)

    mounted = _seed_case(tmp_path / "mount", yes=False, prep=linked_mount)
    assert "image mount" in str(mounted.report()["problem"])
    assert mounted.report()["destination"] == str(mounted.final)

    def internal(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        (root / "other").mkdir(parents=True)
        (root / "team").symlink_to(root / "other", target_is_directory=True)

    nested = _seed_case(
        tmp_path / "nested", suffix="team/repo", clean=True, prep=internal
    )
    assert "Eden backing parent" in nested.result, nested.result
    assert not (nested.root / "other/repo").exists()


def test_seed_ordering_around_the_clone(tmp_path: Path) -> None:
    def linked_cache(base: Path, _m: Path, _r: Path, _f: Path, cache: Path) -> None:
        (base / "host").mkdir()
        cache.symlink_to(base / "host", target_is_directory=True)

    # The in-use refusal still wins over a linked cache.
    held = _seed_case(tmp_path / "in-use", in_use=True, prep=linked_cache)
    assert "active Eden slots" in held.result

    def appears(_b: Path, _m: Path, _r: Path, final: Path, _c: Path) -> None:
        final.mkdir(parents=True)

    raced = _seed_case(tmp_path / "raced", during_clone=appears)
    assert "already seeded" in raced.result, raced.result
    assert list(raced.root.glob(".seeding-repo-*")), "the clone stays as staging"

    plain_root = _seed_case(
        tmp_path / "file-root",
        prep=lambda _b, _m, root, _f, _c: root.write_text("x"),
    )
    assert "Eden backing root" in plain_root.result
    assert not os.path.lexists(plain_root.cache)


def _store_view(base: Path) -> tuple[cli.Config, sandbox.SlotView, Path]:
    """A healthy configured store whose cache doesn't exist yet."""
    config = _config(base)
    _mount, _root, lexical, cache = _store(base)
    lexical.mkdir(parents=True)
    for name in ("home", "slot", "state", "checkout"):
        (base / name).mkdir(parents=True, exist_ok=True)
    writable, held, problem = imagecmd._writable_eden(config, lexical, repair=False)
    assert (writable, held, problem) == (True, cache, None)
    view = sandbox.SlotView(
        slot="s", slot_type="agent", slot_path=base / "slot",
        state_directory=base / "state", git_directories=(),
        control_directory=config.control, representation="image",
        eden_checkout=base / "checkout", eden_backing=lexical,
        eden_backing_writable=writable, eden_cache=cache,
    )
    return config, view, cache


def _stub_entry(monkeypatch: pytest.MonkeyPatch, events: list[str]) -> None:
    monkeypatch.setattr(sandbox, "verify_in_scope", lambda *_a, **_k: events.append("scope"))
    monkeypatch.setattr(sandbox, "check_sudo", lambda **_k: events.append("sudo"))
    monkeypatch.setattr(sandbox, "prepare_state", lambda *_a: events.append("prepare"))
    monkeypatch.setattr(sandbox, "child_environment", lambda *_a: {})
    monkeypatch.setattr(sandbox, "write_root_spec", lambda *_a, **_k: "spec-file")
    monkeypatch.setattr(sandbox, "root_helper", lambda: ["helper"])
    monkeypatch.delenv("WRKSLOTS_BOX", raising=False)

    def entered(*_a: object) -> None:
        raise RuntimeError("entered")

    monkeypatch.setattr(sandbox, "_exec_root_helper", entered)


def test_plan_expectations_survive_the_missing_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The workflow #1567's plan exists for: print beside a missing
    # cache, then enter with exactly what the plan handed back.
    config, view, cache = _store_view(tmp_path)
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    events: list[str] = []
    _stub_entry(monkeypatch, events)
    settings = sandbox.SandboxSettings(isolation="root")
    expected = sandbox.SlicePlacement(None, "all.slice", "slot.slice")
    plan = sandbox.in_scope_plan(
        view, settings, ["true"], unit="run-1.scope", expected=expected
    )
    assert not os.path.lexists(cache), "printing created the cache"
    writable = cast(dict[str, object], plan["writable"])
    assert {"source": str(cache), "target": str(cache)} in cast(
        list[object], writable["binds"]
    )
    # A closed set keeps neither Eden path, cache included.
    closed = sandbox.in_scope_plan(
        view, settings, ["true"], unit="run-1.scope", expected=expected,
        slot_writable=False,
    )
    assert str(cache) not in json.dumps(closed["writable"])
    with pytest.raises(RuntimeError, match="entered"):
        sandbox.enter_in_place(
            view, settings, ["true"], unit="run-1.scope", expected=expected,
            expected_writable=writable,
            expected_masks=cast(dict[str, object], plan["masks"]),
            prepare_view=lambda held: imagecmd._repair_eden_cache(config, held),
        )
    assert cache.is_dir()
    assert events[-2:] == ["sudo", "prepare"]


def test_cmd_run_repairs_only_a_real_entry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    slices = json.dumps(
        {"enclosing": None, "all_slots": "all.slice", "slot": "slot.slice"}
    )
    # (case, handler options, what happens, cache created)
    cases: list[tuple[str, dict[str, object], str, bool]] = [
        ("print", {"print_only": True}, "rc=0", False),
        ("place", {"place_only": True}, "rc=0", False),
        ("cgroup", {"isolation": "cgroup"}, "entered", False),
        ("real", {}, "entered", True),
        ("bad-format", {"format": "json"}, "--format applies only", False),
        ("bad-env", {"env": ["NOEQUALS"]}, "--env needs", False),
        ("expect-alone", {"expect_writable": "{}"}, "--expect-writable applies", False),
        ("no-slices", {"in_scope": "run-1.scope"}, "given together", False),
        ("reservation", {}, "reservation down", False),
        ("scope-print", {"isolation": "root", "print_only": True,
                         "in_scope": "run-1.scope", "expect_slices": slices}, "rc=0", False),
        ("scope-real", {"isolation": "root", "in_scope": "run-1.scope",
                        "expect_slices": slices}, "entered", True),
        ("scope-closed", {"isolation": "root", "closed_set": True,
                          "in_scope": "run-1.scope", "expect_slices": slices},
         "entered", False),
        ("wrong-scope", {"isolation": "root", "in_scope": "run-1.scope",
                         "expect_slices": slices}, "wrong scope", False),
        ("bad-expect", {"isolation": "root", "in_scope": "run-1.scope",
                        "expect_slices": slices, "expect_writable": "not json"},
         "--expect-writable must be", False),
    ]
    for name, options, want, created in cases:
        base = tmp_path / name
        config, view, cache = _store_view(base)
        monkeypatch.setenv("HOME", str(base / "home"))
        events: list[str] = []
        _stub_entry(monkeypatch, events)
        if name == "wrong-scope":
            def refuse(*_a: object, **_k: object) -> None:
                raise sandbox.SandboxError("wrong scope")
            monkeypatch.setattr(sandbox, "verify_in_scope", refuse)
        monkeypatch.setattr(imagecmd, "_config", lambda _a, c=config: c)
        monkeypatch.setattr(
            imagecmd, "slot_view", lambda *_a, _v=view, **_k: _v
        )
        monkeypatch.setattr(imagecmd, "_place_only", lambda *_a: 0)
        if name == "reservation":
            def down(*_a: object) -> None:
                raise imagecmd._refuse("reservation down")
            monkeypatch.setattr(imagecmd, "_assert_reservation_launch", down)
        else:
            monkeypatch.setattr(
                imagecmd, "_assert_reservation_launch", lambda *_a: None
            )
        monkeypatch.setattr(shutil, "which", lambda _n: "/usr/bin/systemd-run")
        monkeypatch.setattr(sandbox, "apply_slice_limits", lambda *_a: [])
        monkeypatch.setattr(sandbox, "place_in_scope", lambda *_a: True)
        monkeypatch.setattr(sandbox, "userns_helper", lambda *_a: ["helper"])
        monkeypatch.setattr(os, "chdir", lambda _p: None)

        def execed(*_a: object) -> None:
            raise RuntimeError("entered")

        monkeypatch.setattr(os, "execvpe", execed)
        given: dict[str, object] = dict(
            slot="s", slot_type=None, git_config_policy=None, isolation=None,
            print_only=False, place_only=False, closed_set=False,
            checkout_alias=None, deadline_monotonic_ns=None, format=None,
            in_scope=None, expect_slices=None, expect_writable=None,
            expect_masks=None, command=["true"], cwd=None, home=None,
            home_shared=None, home_private=None, home_private_file=None,
            home_hidden=None, home_expose=None, output=None, read_write=None,
            env=None, tmp_size=None, no_protect_system=False, memory_max=None,
            memory_high=None, cpu_quota=None, writable=None, tasks_max=None,
        )
        given.update(options)
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                result = f"rc={imagecmd._cmd_run(argparse.Namespace(**given))}"
        except Exception as exc:  # the refusal text is the assertion
            result = f"{type(exc).__name__}: {exc}"
        assert want in result, (name, result)
        assert os.path.lexists(cache) == created, (name, result)


def test_create_refuses_a_linked_store_and_warns_about_the_cache(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def internal(base: Path, _m: Path, root: Path, _f: Path, cache: Path) -> None:
        _fake_backing(root / "other")
        (root / "repo").symlink_to(root / "other", target_is_directory=True)
        cache.mkdir()

    def linked_root(base: Path, _m: Path, root: Path, _f: Path, cache: Path) -> None:
        _fake_backing(base / "hostroot/repo")
        cache.mkdir(parents=True)
        root.symlink_to(base / "hostroot", target_is_directory=True)

    def linked_cache(base: Path, _m: Path, _r: Path, final: Path, cache: Path) -> None:
        _fake_backing(final)
        (base / "host").mkdir()
        cache.symlink_to(base / "host", target_is_directory=True)

    for name, prep, want in (
        ("internal", internal, "Eden backing"),
        ("linked-root", linked_root, "Eden backing root"),
    ):
        base = tmp_path / name
        config = _config(base)
        mount, root, final, cache = _store(base)
        mount.mkdir(parents=True)
        prep(base, mount, root, final, cache)
        with pytest.raises(cli.Refusal, match=want):
            cli._resolve_eden_backing(config, "repo")
        # Status and doctor read the lexical store the same way.
        monkeypatch.setattr(
            worktreesimage, "current_state", lambda *_a: worktreesimage.MOUNTED
        )
        monkeypatch.setattr(worktreesimage, "quota_mode_at", lambda *_a: "simple")
        assert config.worktrees_image is not None
        report = worktreesimage.status_report(
            base, config.control, config.worktrees, config.worktrees_image
        )
        entry = cast(dict[str, object], report["eden_backing"])
        assert entry == {
            "configured_name": "repo", "path": str(final),
            "present": False, "repo_ok": False,
        }
        details = [str(item["detail"]) for item in cli._eden_backing_doctor_findings(config, [])]
        assert any(want in detail and "linked" in detail for detail in details), details

    # A cache only a file-system launch can't use keeps the cgroup
    # fallback, with the launch's own words on stderr.
    base = tmp_path / "cache"
    config = _config(base)
    mount, root, final, cache = _store(base)
    mount.mkdir(parents=True)
    linked_cache(base, mount, root, final, cache)
    assert cli._resolve_eden_backing(config, "repo") == str(final)
    assert "Eden cache" in capsys.readouterr().err
    details = [str(item["detail"]) for item in cli._eden_backing_doctor_findings(config, [])]
    assert any("Eden cache" in detail for detail in details), details
    # Repair the cache whatever the uid: the namespace shards run
    # mapped to root, where only the read-only check below can't
    # run, and the healthy store after it needs a real cache.
    cache.unlink(); cache.mkdir()
    if os.getuid() != 0:
        final.chmod(0o555)
        try:
            assert cli._resolve_eden_backing(config, "repo") == str(final)
            assert "is not writable" in capsys.readouterr().err
        finally:
            final.chmod(0o755)
    # Healthy and missing stores keep their old answers, silently.
    assert cli._resolve_eden_backing(config, "repo") == str(final)
    assert capsys.readouterr().err == ""
    empty = _config(tmp_path / "empty")
    _store(tmp_path / "empty")[0].mkdir(parents=True)
    with pytest.raises(cli.Refusal, match="seed-eden-backing"):
        cli._resolve_eden_backing(empty, "repo")


def test_seed_dry_run_reports_every_blocker(tmp_path: Path) -> None:
    held = _seed_case(
        tmp_path / "leftover", yes=False, fmt="human",
        prep=lambda _b, _m, root, _f, _c: _leftover(root),
    )
    assert "would refuse" in held.output
    assert ".seeding-repo-aaaa1111" in held.output
    assert "would seed" not in held.output
    cleaned = _seed_case(
        tmp_path / "clean", yes=False, clean=True, fmt="human",
        prep=lambda _b, _m, root, _f, _c: _leftover(root),
    )
    assert "would seed" in cleaned.output and "would remove" in cleaned.output
    def file_leftover(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        root.mkdir()
        (root / ".seeding-repo-aaaa1111").write_text("x")

    malformed = _seed_case(
        tmp_path / "file", yes=False, clean=True, prep=file_leftover
    )
    assert "remove it by hand" in str(malformed.report()["problem"])
    active = _seed_case(tmp_path / "active", yes=False, in_use=True)
    assert "active Eden slots" in str(active.report()["problem"])
    def present(_b: Path, _m: Path, _r: Path, final: Path, cache: Path) -> None:
        final.mkdir(parents=True)
        cache.mkdir()

    seeded = _seed_case(tmp_path / "seeded", yes=False, prep=present)
    assert "already seeded" in str(seeded.report()["problem"])
    assert seeded.report()["already_seeded"] is True

    def linked_cache_with_leftover(
        base: Path, _m: Path, root: Path, _f: Path, cache: Path
    ) -> None:
        (base / "host").mkdir()
        cache.symlink_to(base / "host", target_is_directory=True)
        _leftover(root)

    # The store refuses before the staging does, so the operator
    # hears about the cache first and nothing is deleted either way.
    order = _seed_case(tmp_path / "order", prep=linked_cache_with_leftover)
    assert "Eden cache" in order.result, order.result
    assert (order.root / ".seeding-repo-aaaa1111/keep").is_file()


def test_seed_read_only_parent_over_a_writable_child(tmp_path: Path) -> None:
    if os.getuid() == 0:
        pytest.skip("root writes through 0o555")

    def prep(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        (root / "team/sub").mkdir(parents=True)
        (root / "team").chmod(0o555)

    held = _seed_case(tmp_path, suffix="team/sub/repo", prep=prep)
    (held.root / "team").chmod(0o755)
    assert held.result == "rc=0", held.result
    assert (held.final / ".hg/requires").is_file()


def test_seed_dry_run_judges_the_source_upstream_last(tmp_path: Path) -> None:
    # Delta 15's probe: the dry run said "would seed" beside
    # upstream=None and the JSON named `sl clone -U None`.
    human = _seed_case(tmp_path / "human", yes=False, fmt="human", default=None)
    assert human.result == "rc=0"
    assert "would refuse" in human.output and "would seed" not in human.output
    assert "records no [paths] default" in human.output
    assert "command: none (the source records no remote upstream)" in human.output
    assert "sl clone" not in human.output
    assert "staging kept" not in human.output
    for name, default, fragment in (
        ("none", None, "records no [paths] default"),
        ("local", "/host/backing", "is a local path, not a remote"),
        # A bare relative name is a local path in Sapling, however
        # the caller's current directory happens to look (#1567
        # delta 16): the dry run used to say "would seed" beside one
        # that wasn't there.
        ("bare", "remote-1567-xyz", "is a local path, not a remote"),
        ("file", "file:///host/backing", "is a local path, not a remote"),
    ):
        held = _seed_case(tmp_path / name, yes=False, default=default)
        report = held.report()
        assert report["seed_command"] is None, report
        assert report["upstream_default_path"] == default
        assert fragment in str(report["problem"]), report
        assert "staging kept" not in str(report["problem"])
        assert held.events == [] and not os.path.lexists(held.cache)

    def linked_cache(base: Path, _m: Path, _r: Path, _f: Path, cache: Path) -> None:
        (base / "host").mkdir()
        cache.symlink_to(base / "host", target_is_directory=True)

    def present(_b: Path, _m: Path, _r: Path, final: Path, cache: Path) -> None:
        final.mkdir(parents=True)
        cache.mkdir()

    def file_leftover(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        root.mkdir()
        (root / ".seeding-repo-aaaa1111").write_text("x")

    def leftover(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        _leftover(root)

    # Every destination refusal keeps its precedence over a bad
    # source, in the order the blocker has always given them.
    # (case, clean, in_use, prep, the refusal that wins)
    cases: tuple[tuple[str, bool, bool, SeedHook | None, str], ...] = (
        ("leftover", False, False, leftover, "leftover seed staging"),
        ("active", False, True, None, "active Eden slots"),
        ("cache", False, False, linked_cache, "Eden cache"),
        ("seeded", False, False, present, "already seeded"),
        ("malformed", True, False, file_leftover, "remove it by hand"),
    )
    for name, clean, in_use, prep, want in cases:
        held = _seed_case(
            tmp_path / name, yes=False, default=None, prep=prep,
            clean=clean, in_use=in_use,
        )
        assert want in str(held.report()["problem"]), (name, held.report())
        assert held.report()["seed_command"] is None
    # None means exactly the upstream, so a destination refusal
    # beside a remote still names the command.
    active = _seed_case(tmp_path / "active-remote", yes=False, in_use=True)
    command = cast(list[str], active.report()["seed_command"])
    assert command[:4] == ["sl", "clone", "-U", "fb:source-repo"]
    assert Path(command[4]).parent == active.root

    def shared_and_linked(
        base: Path, mount: Path, root: Path, final: Path, cache: Path
    ) -> None:
        (base / "source/.hg/sharedpath").write_text("/elsewhere\n")
        linked_cache(base, mount, root, final, cache)

    # The one source refusal that doesn't come last: a source that
    # isn't a backing at all refuses before there's a report to put
    # it in, dry run included, so nothing says "would seed" either
    # way. The same shape found under the lock does come last.
    for yes in (False, True):
        held = _seed_case(
            tmp_path / f"shared-{yes}", yes=yes, prep=shared_and_linked
        )
        assert "shared clone" in held.result, held.result
        assert held.output == "" and held.events == []


def test_seed_bad_upstream_deletes_and_creates_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def leftover(_b: Path, _m: Path, root: Path, _f: Path, _c: Path) -> None:
        _leftover(root)

    # The probe case exactly: nested, --yes --clean-staging, no
    # default. It deleted keep, created team and the cache, and only
    # then refused.
    for name, default in (("none", None), ("local", "/host/backing")):
        held = _seed_case(
            tmp_path / name, suffix="team/repo", clean=True, default=default,
            prep=leftover,
        )
        assert "upstream" in held.result or "local path" in held.result, held.result
        assert "staging kept" not in held.result
        assert (held.root / ".seeding-repo-aaaa1111/keep").is_file()
        assert held.events == [], held.events
        assert not os.path.lexists(held.root / "team")
        assert not os.path.lexists(held.cache)

    def rewrite(value: str) -> SeedHook:
        def during(base: Path, _m: Path, _r: Path, _f: Path, _c: Path) -> None:
            (base / "source/.hg/hgrc").write_text(
                f"[paths]\ndefault = {value}\n"
            )

        return during

    # A default that turns local while the seed waits for the lock is
    # re-read there, before the root, the cache or any cleaning.
    held = _seed_case(
        tmp_path / "turned", suffix="team/repo", clean=True, prep=leftover,
        during_lock=rewrite("/host/backing"),
    )
    assert "is a local path, not a remote" in held.result, held.result
    assert held.events == ["lock"], held.events
    assert (held.root / ".seeding-repo-aaaa1111/keep").is_file()
    assert not os.path.lexists(held.root / "team")
    assert not os.path.lexists(held.cache)

    def unseen_and_local(
        base: Path, mount: Path, root: Path, final: Path, cache: Path
    ) -> None:
        rewrite("/host/backing")(base, mount, root, final, cache)
        _leftover(root, "bbbb2222")

    # An unseen leftover still precedes the source under the lock.
    unseen = _seed_case(
        tmp_path / "unseen", clean=True, during_lock=unseen_and_local
    )
    assert "appeared" in unseen.result, unseen.result
    assert (unseen.root / ".seeding-repo-bbbb2222/keep").is_file()
    assert unseen.events == ["lock"]

    def moves_and_stops_being_lazy(
        base: Path, mount: Path, root: Path, final: Path, cache: Path
    ) -> None:
        rewrite("fb:other-repo")(base, mount, root, final, cache)
        (base / "source/.hg/requires").write_text("store\n")
        (base / "source/.hg/store/requires").write_text("\n")
        (base / "source/.hg/store/data.bin").write_bytes(b"x" * 7)

    # And a remote that changes under the lock is the one the report
    # names, command included, exactly as the real clone ran it. The
    # rest of the source's facts travel with it: a store that stops
    # being lazy in the same window isn't reported lazy beside the
    # new upstream (#1567 delta 16).
    moved = _seed_case(
        tmp_path / "moved", during_lock=moves_and_stops_being_lazy
    )
    assert moved.result == "rc=0", moved.result
    assert moved.report()["upstream_default_path"] == "fb:other-repo"
    assert moved.report()["seed_command"] == [
        "sl", "clone", "-U", "fb:other-repo", str(moved.cloned[0])
    ]
    assert moved.argvs == [
        ["sl", "clone", "-U", "fb:other-repo", str(moved.cloned[0])],
        ["sl", "-R", str(moved.cloned[0]), "log", "-r",
         "last(public())", "-T", "{node}"],
    ]
    assert eden.backing_facts(moved.final)["default_path"] == "fb:other-repo"
    assert moved.report()["lazy_store"] is False
    assert moved.report()["requires"] == ["store"]
    assert moved.report()["note"] == (
        "store is not lazy by its requires markers"
    )
    measured = eden.measure_tree(tmp_path / "moved/source")
    assert (moved.report()["source_bytes"],
            moved.report()["source_files"]) == measured
    plain = _seed_case(tmp_path / "plain")
    assert plain.report()["seed_command"] == [
        "sl", "clone", "-U", "fb:source-repo", str(plain.cloned[0])
    ]

    def shared(base: Path, _m: Path, _r: Path, _f: Path, _c: Path) -> None:
        (base / "source/.hg/sharedpath").write_text("/elsewhere\n")

    # The re-read asks whether the source is still a backing at all,
    # not only what its default says.
    broken = _seed_case(tmp_path / "shared", during_lock=shared)
    assert "shared clone" in broken.result, broken.result
    assert broken.events == ["lock"] and not os.path.lexists(broken.cache)

    def turns_local_and_shared(
        base: Path, mount: Path, root: Path, final: Path, cache: Path
    ) -> None:
        rewrite("/host/backing")(base, mount, root, final, cache)
        shared(base, mount, root, final, cache)

    # After the judgement, though, the source can't change the
    # outcome: one that turns local and shared while the root, the
    # cache, the parents and the cleaning run still clones the remote
    # that was judged, instead of costing the inspected staging and
    # then refusing on a re-read.
    raced = _seed_case(
        tmp_path / "raced-source", suffix="team/repo", clean=True,
        prep=leftover, during_ensure_root=turns_local_and_shared,
    )
    assert raced.result == "rc=0", raced.result
    assert raced.argvs[0] == [
        "sl", "clone", "-U", "fb:source-repo", str(raced.cloned[0])
    ]
    assert raced.report()["upstream_default_path"] == "fb:source-repo"
    assert raced.report()["seed_command"] == raced.argvs[0]
    assert eden.backing_facts(raced.final)["default_path"] == "fb:source-repo"
    assert not os.path.lexists(raced.root / ".seeding-repo-aaaa1111")

    # The current directory can't change the outcome either (#1567
    # delta 16). The remote predicate used to ask whether the
    # default existed as a path, and the clone re-asked it as a
    # backstop, so a directory of that name appearing beside the
    # operator while the root was ensured deleted the inspected
    # staging, created team and the cache, and only then refused as
    # local. A judged remote now clones whatever stands there...
    cwd = tmp_path / "raced-cwd"
    cwd.mkdir()
    monkeypatch.chdir(cwd)

    def namesake_appears(base: Path, _m: Path, _r: Path, _f: Path,
                         _c: Path) -> None:
        (base / "fb:source-repo").mkdir()

    raced_cwd = _seed_case(
        cwd, suffix="team/repo", clean=True, prep=leftover,
        during_ensure_root=namesake_appears,
    )
    assert raced_cwd.result == "rc=0", raced_cwd.result
    assert raced_cwd.events[:2] == ["lock", "ensure_root"]
    assert (cwd / "fb:source-repo").is_dir()
    assert raced_cwd.argvs[0] == [
        "sl", "clone", "-U", "fb:source-repo", str(raced_cwd.cloned[0])
    ]
    assert raced_cwd.report()["seed_command"] == raced_cwd.argvs[0]
    assert not os.path.lexists(raced_cwd.root / ".seeding-repo-aaaa1111")

    # ...and the probe's own bare name refuses before the lock, with
    # nothing deleted or created, whether or not it stands in the
    # current directory.
    for name, present in (("bare-absent", False), ("bare-present", True)):
        base = tmp_path / name
        base.mkdir()
        if present:
            (base / "remote-1567-xyz").mkdir()
        monkeypatch.chdir(base)
        bare = _seed_case(
            base, suffix="team/repo", clean=True, prep=leftover,
            default="remote-1567-xyz",
            during_ensure_root=lambda b, _m, _r, _f, _c: (
                (b / "remote-1567-xyz").mkdir(exist_ok=True)
            ),
        )
        assert "is a local path, not a remote" in bare.result, bare.result
        assert bare.events == [] and bare.argvs == []
        assert (bare.root / ".seeding-repo-aaaa1111/keep").is_file()
        assert not os.path.lexists(bare.root / "team")
        assert not os.path.lexists(bare.cache)


def test_create_identifies_one_entry_before_judging_it(tmp_path: Path) -> None:
    # A first entry escaping through a nested host link, and a
    # second, healthy one. Resolving every entry up front refused
    # the healthy one and an unmatched name alike.
    config = _entries_config(tmp_path, (
        worktreesimage.EdenBacking("bad", "team/bad"),
        worktreesimage.EdenBacking("good", "crew/good"),
    ))
    mount, root, _final, cache = _store(tmp_path)
    mount.mkdir(parents=True)
    _fake_backing(tmp_path / "host/bad")
    root.mkdir()
    (root / "team").symlink_to(tmp_path / "host", target_is_directory=True)
    _fake_backing(root / "crew/good")
    cache.mkdir()
    for given in ("good", "crew/good", str(root / "crew/good")):
        assert cli._resolve_eden_backing(config, given) == str(root / "crew/good")
    (tmp_path / "elsewhere").mkdir()
    for given in ("nope", str(tmp_path / "elsewhere")):
        with pytest.raises(cli.Refusal) as caught:
            cli._resolve_eden_backing(config, given)
        detail = str(caught.value)
        assert f"bad ({root}/team/bad), good ({root}/crew/good)" in detail, detail
        assert "resolves outside" not in detail
        assert str(tmp_path / "host") not in detail
    # The matched entry still gets its escape check, by name and by
    # the host store its link points at.
    for given in ("bad", "team/bad", str(root / "team/bad"),
                  str(tmp_path / "host/bad")):
        with pytest.raises(cli.Refusal, match="resolves outside"):
            cli._resolve_eden_backing(config, given)

    # An internal link named by its resolved target refuses by the
    # configured lexical path, while a configured target named
    # exactly beats the link that points at it.
    for name, entries, want in (
        ("internal", (worktreesimage.EdenBacking("repo", "repo"),), None),
        ("exact", (worktreesimage.EdenBacking("repo", "repo"),
                   worktreesimage.EdenBacking("other", "other")), "other"),
    ):
        base = tmp_path / name
        held = _entries_config(base, entries)
        held_mount, held_root, lexical, held_cache = _store(base)
        held_mount.mkdir(parents=True)
        _fake_backing(held_root / "other")
        lexical.symlink_to(held_root / "other", target_is_directory=True)
        held_cache.mkdir()
        if want is None:
            with pytest.raises(cli.Refusal) as caught:
                cli._resolve_eden_backing(held, str(held_root / "other"))
            assert str(caught.value) == (
                f"Eden backing {lexical} is missing or linked; seed or "
                "repair the in-image backing first"
            )
        else:
            assert cli._resolve_eden_backing(
                held, str(held_root / "other")
            ) == str(held_root / "other")
            with pytest.raises(cli.Refusal, match="missing or linked"):
                cli._resolve_eden_backing(held, "repo")


def test_create_names_and_spellings_beat_a_damaged_neighbour(
    tmp_path: Path,
) -> None:
    damaged = worktreesimage.EdenBacking("a", "repo")
    healthy = worktreesimage.EdenBacking("repo", "other")
    for label, entries in (
        ("damaged-first", (damaged, healthy)),
        ("healthy-first", (healthy, damaged)),
    ):
        base = tmp_path / label
        config = _entries_config(base, entries)
        mount, root, _final, cache = _store(base)
        mount.mkdir(parents=True)
        _fake_backing(base / "host")
        root.mkdir()
        (root / "repo").symlink_to(base / "host", target_is_directory=True)
        _fake_backing(root / "other")
        cache.mkdir()
        # "repo" is the healthy entry's name and the damaged one's
        # suffix; names win across the whole configuration.
        assert cli._resolve_eden_backing(config, "repo") == str(root / "other")
        with pytest.raises(cli.Refusal, match="resolves outside|linked"):
            cli._resolve_eden_backing(config, "a")

    base = Path(os.path.realpath(tmp_path)) / "spelling"
    config = _entries_config(base, (
        worktreesimage.EdenBacking("repo", "repo"),
        worktreesimage.EdenBacking("other", "other"),
    ))
    mount, root, _final, cache = _store(base)
    mount.mkdir(parents=True)
    _fake_backing(root / "other")
    (root / "repo").symlink_to(root / "other", target_is_directory=True)
    cache.mkdir()
    (base / "alias").symlink_to(root, target_is_directory=True)
    for given in (
        str(root / "other") + "/",
        f"{root}/./other",
        f"{root}/crew/../other",
        # Reached through a linked parent, so only the resolved pass
        # can identify it; the entry standing there still wins over
        # the earlier link pointing at it.
        str(base / "alias/other"),
    ):
        assert cli._resolve_eden_backing(config, given) == str(root / "other"), given
    # The link itself, and an unconfigured store it points at in the
    # case above, still refuse; relative spellings and an absolute
    # path nobody configured stay unmatched.
    with pytest.raises(cli.Refusal, match="missing or linked"):
        cli._resolve_eden_backing(config, "repo")
    for given in ("other/", "./other", str(base / "nope/x")):
        with pytest.raises(cli.Refusal, match="does not match any"):
            cli._resolve_eden_backing(config, given)


def test_existing_destination_names_the_removal_before_the_seed(
    tmp_path: Path,
) -> None:
    # Empty: the seed verb alone sent the operator to a refusal,
    # because seeding refuses a destination that already stands.
    base = tmp_path / "empty"
    config = _config(base)
    mount, _root, final, _cache = _store(base)
    mount.mkdir(parents=True)
    final.mkdir(parents=True)
    problem = (
        f"not a Sapling backing repo: {final} "
        "(no .hg/requires or .hg/store)"
    )
    with pytest.raises(cli.Refusal) as caught:
        cli._resolve_eden_backing(config, "repo")
    assert str(caught.value) == (
        f"{problem}; inspect it and remove it by hand first, because "
        "seeding refuses an existing destination, then seed it with "
        "'wrkslots worktrees-image seed-eden-backing --from <host "
        "backing repo>' (dry run by default), then retry"
    )
    assert [str(item["detail"]) for item in
            cli._eden_backing_doctor_findings(config, [])] == [
        f"{problem}; remedy: inspect it and remove it by hand first, "
        "because seeding refuses an existing destination, then "
        "wrkslots worktrees-image seed-eden-backing --from <host "
        "backing repo>"
    ]
    # Missing keeps the old words byte for byte.
    base = tmp_path / "missing"
    config = _config(base)
    mount, _root, final, _cache = _store(base)
    mount.mkdir(parents=True)
    with pytest.raises(cli.Refusal) as caught:
        cli._resolve_eden_backing(config, "repo")
    assert str(caught.value) == (
        f"eden backing repo not seeded: {final}; seed it with "
        "'wrkslots worktrees-image seed-eden-backing --from <host "
        "backing repo>' (dry run by default), then retry"
    )
    assert [str(item["detail"]) for item in
            cli._eden_backing_doctor_findings(config, [])] == [
        f"eden backing repo not seeded: {final}; remedy: wrkslots "
        "worktrees-image seed-eden-backing --from <host backing repo>"
    ]


def test_doctor_claims_only_seeding_staging(tmp_path: Path) -> None:
    # A linked root: only the root finding, never the staging that
    # exists on the host alone, and create refuses the root by name
    # and by the host store too.
    base = tmp_path / "linked"
    config = _config(base)
    mount, root, _final, cache = _store(base)
    mount.mkdir(parents=True)
    _fake_backing(base / "hostroot/repo")
    _leftover(base / "hostroot")
    cache.mkdir()
    root.symlink_to(base / "hostroot", target_is_directory=True)
    assert [str(item["detail"]) for item in
            cli._eden_backing_doctor_findings(config, [])] == [
        f"Eden backing root {root} is missing or linked; seed or "
        "repair the in-image backing first"
    ]
    for given in ("repo", str(base / "hostroot/repo")):
        with pytest.raises(cli.Refusal, match="Eden backing root"):
            cli._resolve_eden_backing(config, given)

    # The exact token beside every decoy the prefix match claimed,
    # with a remedy seeding would actually accept for each shape.
    base = tmp_path / "staging"
    config = _config(base)
    mount, root, final, cache = _store(base)
    mount.mkdir(parents=True)
    _fake_backing(final)
    cache.mkdir()
    _leftover(root)
    _leftover(root, "aaaa1111", "repo-2")
    for decoy in (".seeding-repo-zzzz", ".seeding-repo-zzzz1111",
                  ".seeding-repo-AAAA1111"):
        (root / decoy).mkdir()
    (base / "hoststaging").mkdir()
    (root / ".seeding-repo-bbbb2222").symlink_to(
        base / "hoststaging", target_is_directory=True
    )
    (root / ".seeding-repo-cccc3333").write_text("x")
    details = [str(item["detail"]) for item in
               cli._eden_backing_doctor_findings(config, [])]
    assert details == [
        f"interrupted seed staging left at {root}/.seeding-repo-aaaa1111; "
        "inspect it, then rerun seed-eden-backing --yes --clean-staging",
        f"interrupted seed staging left at {root}/.seeding-repo-bbbb2222 "
        "is linked or not a directory; remove it by hand before seeding",
        f"interrupted seed staging left at {root}/.seeding-repo-cccc3333 "
        "is linked or not a directory; remove it by hand before seeding",
    ], details
    # Several entries give one sorted union, and an entry's own
    # staging isn't its neighbour's decoy any more.
    base = tmp_path / "union"
    config = _entries_config(base, (
        worktreesimage.EdenBacking("repo", "repo"),
        worktreesimage.EdenBacking("repo-2", "repo-2"),
    ))
    mount, root, final, cache = _store(base)
    mount.mkdir(parents=True)
    _fake_backing(final)
    _fake_backing(root / "repo-2")
    cache.mkdir()
    _leftover(root, "dddd4444", "repo-2")
    _leftover(root)
    details = [str(item["detail"]) for item in
               cli._eden_backing_doctor_findings(config, [])]
    assert [detail.split(" at ")[1].split(";")[0] for detail in details] == [
        f"{root}/.seeding-repo-2-dddd4444", f"{root}/.seeding-repo-aaaa1111",
    ], details


def test_create_warns_once_and_provisioning_asks_for_silence(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    config = _config(tmp_path)
    mount, _root, final, cache = _store(tmp_path)
    mount.mkdir(parents=True)
    _fake_backing(final)
    (tmp_path / "host").mkdir()
    cache.symlink_to(tmp_path / "host", target_is_directory=True)
    args = argparse.Namespace(eden=["main=repo"], eden_rev=[])
    assert cli._eden_create_plan(config, args)[1] == str(final)
    assert capsys.readouterr().err.count("warning:") == 1
    # The recheck still runs and still answers; only the printing goes.
    assert cli._eden_create_plan(config, args, warn=False)[1] == str(final)
    assert capsys.readouterr().err == ""
    asked: list[bool] = []

    def spy(
        _config: cli.Config, _args: argparse.Namespace, *, warn: bool = True
    ) -> tuple[str, str, str | None]:
        asked.append(warn)
        raise cli.Refusal("planned")

    monkeypatch.setattr(cli, "_eden_create_plan", spy)
    with pytest.raises(cli.Refusal, match="planned"):
        cli._provision_eden_slot(config, args, tmp_path / "slot")
    assert asked == [False]


def _counted_repair(
    config: cli.Config, events: list[str]
) -> Callable[[sandbox.SlotView], sandbox.SlotView]:
    def repair(held: sandbox.SlotView) -> sandbox.SlotView:
        events.append("repair")
        return imagecmd._repair_eden_cache(config, held)

    return repair


def _refuse_sudo(monkeypatch: pytest.MonkeyPatch, events: list[str]) -> None:
    def refuse(**_kwargs: object) -> None:
        events.append("sudo")
        raise sandbox.SandboxError("no passwordless sudo")

    monkeypatch.setattr(sandbox, "check_sudo", refuse)


def test_run_builds_the_spec_and_checks_sudo_before_the_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    if os.getuid() == 0:
        pytest.skip("root reads through 0o111")
    monkeypatch.setattr(shutil, "which", lambda _n: "/usr/bin/systemd-run")
    monkeypatch.setattr(sandbox, "apply_slice_limits", lambda *_a: [])
    monkeypatch.setattr(sandbox, "place_in_scope", lambda *_a: True)

    # HOME=/ and an unreadable home (execute only, so the spec
    # reaches its own listing refusal) land ahead of sudo now, with
    # no cache either way.
    for name, home, message in (
        ("slash", "/", "HOME=/"),
        ("unreadable", None, "cannot list .HOME"),
    ):
        base = tmp_path / name
        config, view, cache = _store_view(base)
        events: list[str] = []
        _stub_entry(monkeypatch, events)
        monkeypatch.setenv("HOME", home or str(base / "home"))
        if home is None:
            (base / "home").chmod(0o111)
        try:
            with pytest.raises(sandbox.SandboxError, match=message):
                sandbox.run(
                    view, sandbox.SandboxSettings(isolation="root"), ["true"],
                    prepare_view=_counted_repair(config, events),
                )
        finally:
            (base / "home").chmod(0o755)
        assert events == [], (name, events)
        assert not os.path.lexists(cache), name

    base = tmp_path / "sudo"
    config, view, cache = _store_view(base)
    events = []
    _stub_entry(monkeypatch, events)
    _refuse_sudo(monkeypatch, events)
    monkeypatch.setenv("HOME", str(base / "home"))
    with pytest.raises(sandbox.SandboxError, match="no passwordless sudo"):
        sandbox.run(
            view, sandbox.SandboxSettings(isolation="root"), ["true"],
            prepare_view=_counted_repair(config, events),
        )
    assert events == ["sudo"] and not os.path.lexists(cache)

    # The healthy root entry still repairs, after sudo and before the
    # private state, and cgroup builds no spec at all.
    base = tmp_path / "real"
    config, view, cache = _store_view(base)
    events = []
    _stub_entry(monkeypatch, events)
    monkeypatch.setenv("HOME", str(base / "home"))
    with pytest.raises(RuntimeError, match="entered"):
        sandbox.run(
            view, sandbox.SandboxSettings(isolation="root"), ["true"],
            prepare_view=_counted_repair(config, events),
        )
    assert events == ["sudo", "repair", "prepare"], events
    assert cache.is_dir()

    # A required in-place placement is one of the things that can
    # still fail beside a created cache (#3328 beside #1567): it
    # skips the early missing-systemd-run refusal, since it never
    # execs that program, and refuses at the placement itself, after
    # the repair and the private state.
    base = tmp_path / "placement"
    config, view, cache = _store_view(base)
    events = []
    _stub_entry(monkeypatch, events)
    monkeypatch.setattr(shutil, "which", lambda _n: None)
    monkeypatch.setattr(sandbox, "place_in_scope", lambda *_a: False)
    monkeypatch.setenv("HOME", str(base / "home"))
    with pytest.raises(sandbox.SandboxError, match="--require-in-place"):
        sandbox.run(
            view, sandbox.SandboxSettings(isolation="root"), ["true"],
            require_in_place=True,
            prepare_view=_counted_repair(config, events),
        )
    assert events == ["sudo", "repair", "prepare"], events
    assert cache.is_dir()
    monkeypatch.setattr(shutil, "which", lambda _n: "/usr/bin/systemd-run")
    monkeypatch.setattr(sandbox, "place_in_scope", lambda *_a: True)
    base = tmp_path / "cgroup"
    config, view, cache = _store_view(base)
    events = []
    _stub_entry(monkeypatch, events)
    monkeypatch.setattr(os, "chdir", lambda _p: None)

    def execed(*_a: object) -> None:
        raise RuntimeError("entered")

    monkeypatch.setattr(os, "execvpe", execed)
    monkeypatch.setenv("HOME", "/")
    with pytest.raises(RuntimeError, match="entered"):
        sandbox.run(
            view, sandbox.SandboxSettings(isolation="cgroup"), ["true"],
            prepare_view=_counted_repair(config, events),
        )
    assert events == [] and not os.path.lexists(cache)


def test_enter_without_expectations_still_builds_the_spec(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    if os.getuid() == 0:
        pytest.skip("root reads through 0o111")
    settings = sandbox.SandboxSettings(isolation="root")
    expected = sandbox.SlicePlacement(None, "all.slice", "slot.slice")

    def enter(
        config: cli.Config, view: sandbox.SlotView, events: list[str],
        writable: dict[str, object] | None = None,
        masks: dict[str, object] | None = None,
    ) -> None:
        sandbox.enter_in_place(
            view, settings, ["true"], unit="run-1.scope", expected=expected,
            expected_writable=writable, expected_masks=masks,
            prepare_view=_counted_repair(config, events),
        )

    # No expectations: the spec's refusals and sudo both land before
    # the cache, which is the entry the review found creating it on
    # its way to an unreadable home.
    base = tmp_path / "unreadable"
    config, view, cache = _store_view(base)
    events: list[str] = []
    _stub_entry(monkeypatch, events)
    monkeypatch.setenv("HOME", str(base / "home"))
    (base / "home").chmod(0o111)
    try:
        with pytest.raises(sandbox.SandboxError, match="cannot list .HOME"):
            enter(config, view, events)
    finally:
        (base / "home").chmod(0o755)
    assert events == ["scope"], events
    assert not os.path.lexists(cache)

    base = tmp_path / "sudo"
    config, view, cache = _store_view(base)
    events = []
    _stub_entry(monkeypatch, events)
    _refuse_sudo(monkeypatch, events)
    monkeypatch.setenv("HOME", str(base / "home"))
    with pytest.raises(sandbox.SandboxError, match="no passwordless sudo"):
        enter(config, view, events)
    assert events == ["scope", "sudo"] and not os.path.lexists(cache)

    # With a printed plan's expectations the order is the same, and a
    # wrong expectation still refuses ahead of sudo.
    base = tmp_path / "plan"
    config, view, cache = _store_view(base)
    events = []
    _stub_entry(monkeypatch, events)
    monkeypatch.setenv("HOME", str(base / "home"))
    plan = sandbox.in_scope_plan(
        view, settings, ["true"], unit="run-1.scope", expected=expected
    )
    writable = cast(dict[str, object], plan["writable"])
    masks = cast(dict[str, object], plan["masks"])
    events.clear()
    _refuse_sudo(monkeypatch, events)
    with pytest.raises(sandbox.SandboxError, match="no passwordless sudo"):
        enter(config, view, events, writable, masks)
    assert events == ["scope", "sudo"] and not os.path.lexists(cache)
    events.clear()
    with pytest.raises(sandbox.SandboxError, match="differs from the expected"):
        enter(config, view, events, {}, masks)
    assert events == ["scope"] and not os.path.lexists(cache)


def test_real_slot_view_validates_without_creating_the_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The seam the review mutated without a test noticing: slot_view
    # itself, with only the registry stubbed, so repair=True there
    # creates the cache and fails this.
    config = _config(tmp_path)
    mount, _root, final, cache = _store(tmp_path)
    mount.mkdir(parents=True)
    _fake_backing(final)
    (tmp_path / "slots/s/checkout").mkdir(parents=True)
    record = SimpleNamespace(
        slot="s", slot_type="agent",
        checkouts=[SimpleNamespace(
            name="main", vcs="eden", path="slots/s/checkout",
            repository=str(final), head="",
        )],
    )
    monkeypatch.setattr(
        cli, "_load_active",
        lambda _c: SimpleNamespace(slots=[record], machine="node-a"),
    )
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    view = imagecmd.slot_view(config, "s", None)
    assert view.slot_path == tmp_path / "slots/s"
    assert view.eden_checkout == tmp_path / "slots/s/checkout"
    assert view.eden_backing == final
    assert view.eden_backing_writable is True
    assert view.eden_cache == cache
    assert view.eden_problem is None
    assert not os.path.lexists(cache), "building a view created the cache"
