"""In-image Eden backing binds writable; host and escapes stay masked."""
from pathlib import Path
import pytest
from typing import cast
from wrkslots import sandbox

def _binds(spec: dict[str, object]) -> list[list[str]]:
    return cast(list[list[str]], spec['binds'])
def _masks(spec: dict[str, object]) -> list[str]:
    return cast(list[str], spec['masks'])

def _view(root: Path, writable: bool) -> sandbox.SlotView:
    for d in ("home","slot","state","control","checkout","image/.eden-backing/repo","image/.hgcache"):
        (root/d).mkdir(parents=True, exist_ok=True)
    return sandbox.SlotView(slot="s", slot_type="agent", slot_path=root/"slot",
        state_directory=root/"state", git_directories=(), control_directory=root/"control",
        representation="image", eden_checkout=root/"checkout",
        eden_backing=root/"image/.eden-backing/repo", eden_backing_writable=writable,
        eden_cache=root/"image/.hgcache" if writable else None)

def test_in_image_backing_and_cache_bind(tmp_path: Path) -> None:
    view = _view(tmp_path, True)
    spec = sandbox.build_spec(view, sandbox.SandboxSettings(isolation="userns"), tmp_path/"home", tmp_path/"checkout")
    binds = [tuple(b) for b in _binds(spec)]
    for p in (view.eden_backing, view.eden_cache):
        assert (str(p), str(p)) in binds
        assert str(p) not in _masks(spec)

def test_host_backing_stays_masked(tmp_path: Path) -> None:
    view = _view(tmp_path, False)
    spec = sandbox.build_spec(view, sandbox.SandboxSettings(isolation="userns"), tmp_path/"home", tmp_path/"checkout")
    assert str(view.eden_backing) in _masks(spec)
    assert all(str(view.eden_backing) not in b for b in _binds(spec))

@pytest.mark.parametrize("rel", ["image/.eden-backing/repo/alias","image/.hgcache/alias","image"])
def test_alias_cannot_overlap_backing_or_cache(tmp_path: Path, rel: str) -> None:
    view = _view(tmp_path, True)
    target = tmp_path/rel
    target.mkdir(parents=True, exist_ok=True)
    with pytest.raises(sandbox.SandboxError, match="must not overlap"):
        sandbox.checkout_alias_bind(view.slot_path, view.eden_checkout, target,
            "userns", [], view.eden_backing, view.eden_cache)

def test_writable_eden_direct(tmp_path: Path) -> None:
    from types import SimpleNamespace
    from typing import cast
    from wrkslots import cli
    from wrkslots import imagecmd, worktreesimage
    mount = tmp_path/"image"
    (mount/".eden-backing/repo").mkdir(parents=True)
    settings = worktreesimage.WorktreesImageSettings(
        relative_path="image.img", size_bytes=1, mount_at="worktrees_dir",
        eden_backing_repos=(worktreesimage.EdenBacking("repo", "repo"),))
    config = cast(cli.Config, SimpleNamespace(worktrees_image=settings,
        control=tmp_path/"control", worktrees=mount, worktrees_image_state="mounted"))
    backing = mount/".eden-backing/repo"
    # Missing cache is created, normal store writable.
    assert imagecmd._writable_eden(config, backing) == (True, mount/".hgcache", None)
    assert (mount/".hgcache").is_dir()
    # Host backing keeps the cache for the alias guard.
    assert imagecmd._writable_eden(config, tmp_path/"host") == (False, mount/".hgcache", None)
    # Linked cache refuses by name.
    (mount/".hgcache").rmdir(); (tmp_path/"elsewhere").mkdir()
    (mount/".hgcache").symlink_to(tmp_path/"elsewhere")
    ok, _cache, problem = imagecmd._writable_eden(config, backing)
    assert not ok and problem is not None and "Eden cache" in problem

def test_problem_refuses_writable_exempts_closed(tmp_path: Path) -> None:
    import dataclasses
    view = dataclasses.replace(_view(tmp_path, False), eden_problem="Eden cache is linked")
    settings = sandbox.SandboxSettings(isolation="userns")
    with pytest.raises(sandbox.SandboxError, match="linked"):
        sandbox.build_spec(view, settings, tmp_path/"home", tmp_path/"checkout")
    spec = sandbox.build_spec(view, settings, tmp_path/"home", tmp_path/"checkout",
                              slot_writable=False)
    assert str(view.eden_backing) in _masks(spec)
