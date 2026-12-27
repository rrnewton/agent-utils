"""Cargo output routed to the central build cache (#3472 target-output-enforcement).

Real in-place Cargo runs in disposable fixture checkouts (a slot checkout and a nested
worktree of it, the shape of a lane's `.muse/worktrees/<name>` and of the gate's checkout),
with CARGO_INCREMENTAL=0 and no CARGO_TARGET_DIR, so the only thing keeping a target out
of the checkout is the route. The fixture's cache base shares a filesystem with the
checkout, so each call says so (`allow_same_filesystem`); the refusal itself is tested
with a stand-in for the mount table.
"""

from __future__ import annotations

import contextlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from types import ModuleType

import pytest

from wrkslots import cli, targetroute
from wrkslots.targetroute import Plan, RouteError, derive_plan, ensure, find_real_targets, remove_tree

CARGO = shutil.which("cargo")
needs_cargo = pytest.mark.skipif(CARGO is None, reason="real Cargo is required for the in-place build proofs")


def run(args: list[str], cwd: Path, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, check=False, timeout=600)


def git(cwd: Path, *args: str) -> str:
    done = run(["git", *args], cwd)
    assert done.returncode == 0, done.stdout + done.stderr
    return done.stdout


def cargo_env() -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith(("CARGO_TARGET", "CARGO_BUILD_TARGET"))}
    env["CARGO_INCREMENTAL"] = "0"
    env["CARGO_TERM_COLOR"] = "never"
    return env


def build(cwd: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    assert CARGO is not None
    return run([CARGO, "build", "--offline", *extra], cwd, cargo_env())


@dataclass(frozen=True)
class World:
    slots: Path
    base: Path
    slot: Path
    nested: Path

    def plan(self, checkout: Path | None = None) -> Plan:
        return derive_plan(checkout or self.slot, base=self.base, project_slug="proj-00000000", slots=self.slots)


def make_crate(root: Path, name: str) -> None:
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text(f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n', encoding="utf-8")
    (root / "src" / "main.rs").write_text('fn main() { println!("hi"); }\n', encoding="utf-8")


@pytest.fixture
def world(tmp_path: Path) -> World:
    slots = tmp_path / "worktrees" / "slots"
    slot = slots / "slot01"
    slot.mkdir(parents=True)
    git(slot, "init", "-q", "-b", "main")
    git(slot, "config", "user.email", "t@example.invalid")
    git(slot, "config", "user.name", "t")
    make_crate(slot / "rs", "rsprobe")
    make_crate(slot / "vibe-talk", "vtprobe")
    # The repository's own ignore rules are directory-only (`/rs/target/`), which a symlink escapes.
    (slot / ".gitignore").write_text("/rs/target/\n/*-talk/target/\n.muse/\nCargo.lock\n", encoding="utf-8")
    git(slot, "add", "-A")
    git(slot, "commit", "-q", "-m", "fixture")
    nested = slot / ".muse" / "worktrees" / "nested"
    git(slot, "worktree", "add", "-q", "-b", "nested", str(nested))
    return World(slots=slots, base=tmp_path / "cache", slot=slot, nested=nested)


def route(
    plan: Plan,
    *,
    relink: bool = False,
    migrate: bool = False,
    floor_bytes: int | None = None,
    holders: targetroute.HoldersFn = targetroute.default_holders,
    locks: targetroute.LocksFn = targetroute.default_held_locks,
) -> list[targetroute.RouteResult]:
    return ensure(
        plan, ("rs/target", "vibe-talk/target"), relink=relink, migrate=migrate, floor_bytes=floor_bytes,
        holders=holders, locks=locks, allow_same_filesystem=True,
    )


def states(results: list[targetroute.RouteResult]) -> list[str]:
    return [item.state for item in results]


def test_derivation_is_a_tree_key_under_the_slot_cache_root(world: World) -> None:
    slot_plan, nested_plan = world.plan(), world.plan(world.nested)
    assert slot_plan.cache_slot_root == world.base / "proj-00000000" / "slot01"
    assert slot_plan.tree_root.parent == nested_plan.tree_root.parent == slot_plan.cache_slot_root / "trees"
    assert slot_plan.key.startswith("root-") and nested_plan.key.startswith("nested-")
    assert slot_plan.key != nested_plan.key
    assert nested_plan.key == world.plan(world.nested).key
    assert slot_plan.store("ext/minibeads/target") == slot_plan.tree_root / "routes" / "ext" / "minibeads" / "target"
    assert world.plan().store("a/b/target") != world.plan().store("a__b/target")  # no two routes share a store


def test_a_checkout_outside_any_slot_has_no_plan(world: World, tmp_path: Path) -> None:
    with pytest.raises(RouteError) as caught:
        derive_plan(tmp_path, base=world.base, project_slug="p", slots=world.slots)
    assert caught.value.code == "no-slot"


def test_ensure_links_every_route_idempotently_and_git_stays_clean(world: World) -> None:
    for checkout in (world.slot, world.nested):
        plan = world.plan(checkout)
        assert states(route(plan)) == ["created", "created"]
        assert states(route(plan)) == ["ok", "ok"]
        for name in ("rs", "vibe-talk"):
            link = checkout / name / "target"
            assert link.is_symlink() and link.resolve().is_dir()
            assert link.resolve().is_relative_to(plan.tree_root.resolve())
        assert git(checkout, "status", "--porcelain") == ""
        assert find_real_targets(checkout) == []
    assert world.plan().tree_root != world.plan(world.nested).tree_root


@needs_cargo
def test_real_cargo_in_place_writes_only_the_tree_root(world: World) -> None:
    for checkout in (world.slot, world.nested):
        plan = world.plan(checkout)
        route(plan)
        done = build(checkout / "rs")
        assert done.returncode == 0, done.stderr
        assert build(checkout / "rs", "--target-dir", "target/validation-tests").returncode == 0
        assert build(checkout / "vibe-talk", "--release").returncode == 0
        assert (plan.store("rs/target") / "debug").is_dir()
        assert (plan.store("rs/target") / "validation-tests").is_dir()
        assert (plan.store("vibe-talk/target") / "release").is_dir()
        assert (checkout / "rs" / "target").is_symlink()
        assert find_real_targets(checkout) == []
        assert git(checkout, "status", "--porcelain") == ""


@needs_cargo
def test_clean_git_clean_and_rm_remove_only_the_link_and_the_guard_restores_it(world: World) -> None:
    plan = world.plan(world.nested)
    route(plan)
    assert CARGO is not None
    attacks = (
        lambda: run([CARGO, "clean", "--offline"], world.nested / "rs", cargo_env()),
        lambda: run(["git", "clean", "-fdxq"], world.nested),
        lambda: (world.nested / "rs" / "target").unlink(),  # what `rm -rf target` does to a link
    )
    for attack in attacks:
        route(plan)
        assert build(world.nested / "rs").returncode == 0
        attack()
        assert not (world.nested / "rs" / "target").exists()
        assert not (world.nested / "rs" / "target").is_symlink()
        code, message = targetroute.guard(
            ["build"], cwd=world.nested / "rs", real_cargo=CARGO, environ={},
            plan_for=lambda checkout: world.plan(checkout), allow_same_filesystem=True,
        )
        assert (code, message) == (0, "")
        assert (world.nested / "rs" / "target").is_symlink()
        assert build(world.nested / "rs").returncode == 0
        assert find_real_targets(world.nested) == []


@needs_cargo
def test_the_leak_the_guard_prevents_is_real(world: World) -> None:
    """Without the guard a cleaned symlinked target is recreated as a real directory."""

    assert CARGO is not None
    route(world.plan(world.nested))
    assert run([CARGO, "clean", "--offline"], world.nested / "rs", cargo_env()).returncode == 0
    assert build(world.nested / "rs").returncode == 0
    assert find_real_targets(world.nested) == [world.nested / "rs" / "target"]


@needs_cargo
def test_a_dangling_link_is_repaired_and_cargo_builds(world: World) -> None:
    plan = world.plan(world.nested)
    route(plan)
    shutil.rmtree(plan.store("rs/target"))
    assert build(world.nested / "rs").returncode != 0  # "Not a directory": the stale-link failure
    assert states(route(plan)) == ["repaired", "ok"]
    assert build(world.nested / "rs").returncode == 0


def test_a_link_to_another_root_is_refused_then_relinked_on_request(world: World, tmp_path: Path) -> None:
    plan = world.plan(world.nested)
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    (world.nested / "rs" / "target").symlink_to(elsewhere)
    first = route(plan)[0]
    assert (first.state, first.code) == ("refused", "foreign-link")
    assert (world.nested / "rs" / "target").resolve() == elsewhere.resolve()
    assert states(route(plan, relink=True)) == ["relinked", "ok"]
    assert (world.nested / "rs" / "target").resolve().is_relative_to(plan.tree_root.resolve())
    assert list(elsewhere.iterdir()) == []


def seed_real_target(checkout: Path) -> Path:
    target = checkout / "rs" / "target"
    (target / "debug").mkdir(parents=True)
    (target / "debug" / "artifact").write_bytes(b"x" * 4096)
    (target / "CACHEDIR.TAG").write_text("Signature: 8a477f597d28d172789f06886806bc55\n", encoding="utf-8")
    return target


def test_a_real_target_is_refused_by_name_with_its_size_and_left_alone(world: World) -> None:
    target = seed_real_target(world.nested)
    refused = route(world.plan(world.nested))[0]
    assert (refused.state, refused.code) == ("refused", "real-directory")
    assert "bytes" in refused.detail and "migrate" in refused.detail
    assert (target / "debug" / "artifact").read_bytes() == b"x" * 4096
    assert find_real_targets(world.nested) == [target]


def test_an_empty_real_directory_is_replaced(world: World) -> None:
    (world.nested / "rs" / "target").mkdir()
    assert states(route(world.plan(world.nested))) == ["replaced-empty", "created"]
    assert (world.nested / "rs" / "target").is_symlink()


def test_migration_moves_the_contents_and_leaves_the_link(world: World) -> None:
    seed_real_target(world.nested)
    plan = world.plan(world.nested)
    result = route(plan, migrate=True, floor_bytes=0)[0]
    assert result.state == "migrated"
    link = world.nested / "rs" / "target"
    assert link.is_symlink()
    assert (plan.store("rs/target") / "debug" / "artifact").read_bytes() == b"x" * 4096
    assert find_real_targets(world.nested) == []
    assert not [p for p in (world.nested / "rs").iterdir() if "migrated" in p.name]


def test_migration_refuses_without_a_floor_below_it_or_while_held(world: World) -> None:
    target = seed_real_target(world.nested)
    plan = world.plan(world.nested)
    assert route(plan, migrate=True)[0].code == "no-floor"
    # Above the filesystem's TOTAL size, so no amount of space another lane frees can satisfy it.
    huge = shutil.disk_usage(world.base.parent).total + 1
    assert route(plan, migrate=True, floor_bytes=huge)[0].code == "below-floor"
    held = route(plan, migrate=True, floor_bytes=0, holders=lambda root: [4242])[0]
    assert held.code == "held" and "4242" in held.detail
    locked = route(plan, migrate=True, floor_bytes=0, locks=lambda root: [root / "debug" / ".cargo-lock"])[0]
    assert locked.code == "held"
    assert (target / "debug" / "artifact").read_bytes() == b"x" * 4096 and not target.is_symlink()


def test_a_cache_base_on_the_checkouts_or_homes_mount_is_refused(world: World, tmp_path: Path) -> None:
    plan = world.plan(world.nested)
    home = tmp_path / "home"
    home.mkdir()
    same = lambda path: Path("/m/data")  # noqa: E731 - every path on one mount
    with pytest.raises(RouteError) as caught:
        ensure(plan, ("rs/target",), mount_of=same, dev_of=lambda path: 1, home=home)
    assert caught.value.code == "same-filesystem" and "not mounted" in caught.value.message
    assert not (world.nested / "rs" / "target").exists() and not plan.tree_root.exists()

    def mounts(path: Path) -> Path:
        return Path("/m/scratch") if str(path).startswith(str(world.base)) else Path("/m/data")

    def devices(path: Path) -> int:
        return 7 if str(path).startswith(str(world.base)) else 8

    assert states(ensure(plan, ("rs/target",), mount_of=mounts, dev_of=devices, home=home)) == ["created"]
    with pytest.raises(RouteError):  # a base the home directory shares is refused even when the checkout is elsewhere
        ensure(plan, ("rs/target",), mount_of=lambda p: Path("/m/data") if p != world.nested else Path("/m/other"),
               dev_of=devices, home=home)


def test_concurrent_ensures_leave_one_correct_link(world: World) -> None:
    plan = world.plan(world.nested)
    outcomes: list[list[str]] = []
    errors: list[BaseException] = []

    def work() -> None:
        try:
            outcomes.append(states(route(plan)))
        except BaseException as exc:  # noqa: BLE001 - surfaced below
            errors.append(exc)

    threads = [threading.Thread(target=work) for _ in range(12)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert not errors
    flat = [state for outcome in outcomes for state in outcome]
    assert flat.count("created") == 2 and set(flat) <= {"created", "ok"}
    assert states(route(plan)) == ["ok", "ok"]
    assert len(list((plan.cache_slot_root / "trees").glob("nested-*"))) == 1


@needs_cargo
def test_ensure_beside_running_builds_keeps_the_route(world: World) -> None:
    plan = world.plan(world.nested)
    route(plan)
    builds = [subprocess.Popen([CARGO or "cargo", "build", "--offline"], cwd=world.nested / "rs", env=cargo_env(),
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) for _ in range(3)]
    for _ in range(5):
        assert states(route(plan)) == ["ok", "ok"]
    assert [process.wait(timeout=600) for process in builds] == [0, 0, 0]
    assert find_real_targets(world.nested) == [] and (world.nested / "rs" / "target").is_symlink()


def test_remove_deletes_exactly_one_tree_root_and_nothing_else(world: World) -> None:
    keep, gone = world.plan(world.slot), world.plan(world.nested)
    route(keep)
    route(gone)
    (world.nested / "rs" / "src" / "main.rs").write_text("// authored\n", encoding="utf-8")
    evidence = world.nested / "evidence"
    evidence.mkdir()
    (evidence / "receipt.txt").write_text("keep\n", encoding="utf-8")
    (gone.store("rs/target") / "debug").mkdir()
    removed = remove_tree(gone, holders=lambda root: [], locks=lambda root: [])
    assert str(gone.tree_root) in removed
    assert not gone.tree_root.exists()
    assert not (world.nested / "rs" / "target").exists() and not (world.nested / "rs" / "target").is_symlink()
    assert keep.tree_root.is_dir() and (world.slot / "rs" / "target").is_symlink()
    assert (world.nested / "rs" / "src" / "main.rs").read_text(encoding="utf-8") == "// authored\n"
    assert (evidence / "receipt.txt").read_text(encoding="utf-8") == "keep\n"
    assert remove_tree(gone) == []


def test_remove_refuses_a_root_that_is_held_or_belongs_to_another_checkout(world: World) -> None:
    plan = world.plan(world.nested)
    route(plan)
    with pytest.raises(RouteError) as held:
        remove_tree(plan, holders=lambda root: [99], locks=lambda root: [])
    assert held.value.code == "held"
    with pytest.raises(RouteError) as locked:
        remove_tree(plan, holders=lambda root: [], locks=lambda root: [root / "x"])
    assert locked.value.code == "held"
    (plan.tree_root / targetroute.MARKER).write_text(
        '{"checkout": "/somewhere/else", "routes": ["rs/target"]}\n', encoding="utf-8")
    with pytest.raises(RouteError) as other:
        remove_tree(plan, holders=lambda root: [], locks=lambda root: [])
    assert other.value.code == "marker-mismatch"
    assert plan.tree_root.is_dir() and (world.nested / "rs" / "target").is_symlink()


def test_an_uninitialized_submodule_route_is_skipped_so_git_can_still_fill_it(world: World) -> None:
    (world.slot / "ext" / "minibeads").mkdir(parents=True)
    head = git(world.slot, "rev-parse", "HEAD").strip()
    git(world.slot, "update-index", "--add", "--cacheinfo", f"160000,{head},ext/minibeads")
    results = ensure(world.plan(), ("ext/minibeads/target",), allow_same_filesystem=True)
    assert (results[0].state, results[0].detail) == ("skipped", "submodule-uninitialized")
    assert list((world.slot / "ext" / "minibeads").iterdir()) == []


def test_a_route_must_be_a_checkout_relative_target(world: World) -> None:
    plan = world.plan(world.nested)
    for bad in ("../target", "/tmp/target", "rs/src", ".git/target", "rs/../../target", "./rs/target", "rs/target/",
                "rs//target", "rs/target/x/target", "", "target/target"):
        with pytest.raises(RouteError) as caught:
            ensure(plan, (bad,), allow_same_filesystem=True)
        assert caught.value.code == "bad-route", bad


def test_check_names_real_targets_and_ignores_links_and_node_modules(world: World) -> None:
    seed_real_target(world.nested)
    (world.nested / "vibe-talk" / "node_modules" / "x" / "target" / "debug").mkdir(parents=True)
    assert find_real_targets(world.nested) == [world.nested / "rs" / "target"]
    assert targetroute._main(["check", "--checkout", str(world.nested)]) == 1
    shutil.rmtree(world.nested / "rs" / "target")
    route(world.plan(world.nested))
    assert targetroute._main(["check", "--checkout", str(world.nested)]) == 0


def test_the_guard_leaves_what_it_cannot_place_and_refuses_a_misplaced_target(world: World, tmp_path: Path) -> None:
    cargo = CARGO or "cargo"
    here = {"cwd": world.nested / "rs", "real_cargo": cargo}

    def decide(args: list[str], environ: dict[str, str] | None = None) -> tuple[int, str]:
        return targetroute.guard(args, environ=environ or {}, plan_for=lambda c: world.plan(c),
                                 allow_same_filesystem=True, **here)  # type: ignore[arg-type]

    assert decide(["--version"]) == (0, "")
    assert decide(["fmt"]) == (0, "")
    assert decide(["build"], {targetroute.SWITCH: "off"}) == (0, "")
    if CARGO is None:
        return
    assert decide(["build", "--target-dir", str(tmp_path / "elsewhere")]) == (0, "")
    assert decide(["build"], {"CARGO_TARGET_DIR": str(tmp_path / "elsewhere")}) == (0, "")
    assert not (world.nested / "rs" / "target").exists()
    seed_real_target(world.nested)
    code, message = decide(["build"])
    assert code == 3 and "real-directory" in message and "refusing to build" in message
    shutil.rmtree(world.nested / "rs" / "target")
    assert decide(["build"]) == (0, "")
    assert (world.nested / "rs" / "target").is_symlink()
    assert targetroute._toplevel(world.nested / "rs") == Path(os.path.realpath(world.nested))


def test_cli_ensure_and_show_name_the_same_tree_root(world: World, capsys: pytest.CaptureFixture[str]) -> None:
    common = ["--checkout", str(world.nested), "--base", str(world.base), "--project-slug", "proj-00000000",
              "--slots", str(world.slots)]
    assert targetroute._main(["show", *common]) == 0
    assert str(world.plan(world.nested).tree_root) in capsys.readouterr().out
    assert targetroute._main(["ensure", *common, "--workspace", "rs", "--allow-same-filesystem", "--json"]) == 0
    assert '"state": "created"' in capsys.readouterr().out
    assert targetroute._main(["ensure", *common, "--route", "rs/src"]) == 1
    # A hook never fails the checkout, even for a refusal.
    assert targetroute._main(["ensure", *common, "--route", "rs/src", "--best-effort"]) == 0


def test_the_python_derivation_is_the_slot_cache_root_of_the_configuration(tmp_path: Path) -> None:
    from wrkslots.tests.test_lifecycle import create, make_project

    project, _repository, _remote = make_project(tmp_path)
    base = tmp_path / "targets"
    config_path = project / ".wrkslots.yml"
    config_path.write_text(config_path.read_text(encoding="utf-8") + f'build_cache_root: "{base}"\n', encoding="utf-8")
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    config = cli._load_config(str(project), "testhost")
    checkout = cli._slot_directory(config, "slot01")
    nested = checkout / ".muse" / "worktrees" / "inner"
    nested.mkdir(parents=True)
    plan = targetroute.plan_from_config(nested, project)
    expected = cli._slot_build_cache_root(config, "slot01")
    assert expected is not None
    assert plan.cache_slot_root == expected
    assert plan.tree_root.parent == expected / "trees" and plan.slot == "slot01"
    assert targetroute.plan_from_config(nested).cache_slot_root == expected  # found above the checkout


def load_gate() -> ModuleType:
    path = Path(__file__).resolve().parents[3] / "scripts" / "gate.py"
    spec = importlib.util.spec_from_file_location("gate_for_target_route", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


@needs_cargo
def test_a_gate_shaped_checkout_leaves_no_target_on_the_worktree_filesystem(world: World) -> None:
    """The gate stages a nested checkout, runs validation steps with `--target-dir rs/target/validation-tests`
    and builds the pinned issue reader in place, then prunes its targets; none of it may land in the checkout."""

    staged = world.slot / ".muse" / "worktrees" / "gate-fixture"
    git(world.slot, "worktree", "add", "-q", "-b", "gate-fixture", str(staged))
    make_crate(staged / "ext" / "minibeads", "mb")
    (staged / "ext" / "minibeads" / ".gitignore").write_text("target\n", encoding="utf-8")
    plan = world.plan(staged)
    assert states(ensure(plan, ("rs/target", "vibe-talk/target", "ext/minibeads/target"),
                         allow_same_filesystem=True)) == ["created"] * 3
    assert build(staged / "rs", "--target-dir", "target/validation-tests").returncode == 0
    assert build(staged / "ext" / "minibeads", "--release").returncode == 0
    assert (staged / "ext" / "minibeads" / "target" / "release" / "mb").is_file()  # the reader's fixed path
    assert find_real_targets(staged) == []
    gate = load_gate()
    found = gate.target_dirs(staged / "rs" / "target")
    assert found, "gate pruning reads Cargo targets through the routed link"
    assert all(Path(root).resolve().is_relative_to(plan.tree_root.resolve()) for root in found)
    assert find_real_targets(staged) == []
    assert (plan.store("rs/target") / "validation-tests").is_dir()


def test_every_raised_code_is_a_documented_code() -> None:
    import re

    source = Path(targetroute.__file__).read_text(encoding="utf-8")
    raised = set(re.findall(r'RouteError\(\s*"([a-z-]+)"', source))
    assert raised and raised <= set(targetroute.CODES)


def configured_checkout(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A real wrkslots project with slot01 (cache base under tmp_path) and a Cargo crate committed in
    the slot's checkout, so a worktree added from it carries `rs/Cargo.toml`. Returns
    (project, slot checkout, cache base)."""

    from wrkslots.tests.test_lifecycle import create, make_project

    project, _repository, _remote = make_project(tmp_path)
    base = tmp_path / "targets"
    config_path = project / ".wrkslots.yml"
    config_path.write_text(config_path.read_text(encoding="utf-8") + f'build_cache_root: "{base}"\n', encoding="utf-8")
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    config = cli._load_config(str(project), "testhost")
    slot_dir = cli._slot_directory(config, "slot01")
    (checkout,) = [path for path in slot_dir.iterdir() if (path / ".git").exists()]
    make_crate(checkout / "rs", "rsprobe")
    (checkout / ".gitignore").write_text("/rs/target/\nCargo.lock\n.muse/\n", encoding="utf-8")
    git(checkout, "add", "-A")
    git(checkout, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "crate")
    return project, checkout, base


SHIMS = Path(__file__).resolve().parents[1] / "shims"
HOOKS = Path(__file__).resolve().parents[1] / "hooks" / "target-route"


def shim_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = cargo_env()
    env["PATH"] = f"{SHIMS}{os.pathsep}{env['PATH']}"
    env[targetroute.FIXTURE_SWITCH] = "1"  # the fixture's cache base shares its filesystem
    env.update(extra or {})
    return env


@needs_cargo
def test_the_shim_routes_clean_and_rebuilds_with_no_real_target(tmp_path: Path) -> None:
    """Real Cargo through the PATH shim, in a nested worktree of a configured slot: the first build
    creates the link, `cargo clean` removes it, and the next build restores it before Cargo runs."""

    _project, checkout, _base = configured_checkout(tmp_path)
    nested = checkout / ".muse" / "worktrees" / "lane"
    git(checkout, "worktree", "add", "-q", "-b", "lane", str(nested))
    link = nested / "rs" / "target"
    assert SHIMS.joinpath("cargo").is_file() and os.access(SHIMS / "cargo", os.X_OK)
    for step in ("build", "clean", "build", "test", "clean", "build"):
        done = run(["cargo", step, "--offline"], nested / "rs", shim_env())
        assert done.returncode == 0, (step, done.stdout, done.stderr)
        if step != "clean":
            assert link.is_symlink() and (link.resolve() / "debug").is_dir(), step
        assert find_real_targets(nested) == [], step
    off = run(["cargo", "clean", "--offline"], nested / "rs", shim_env())
    assert off.returncode == 0 and not link.exists()
    leaked = run(["cargo", "build", "--offline"], nested / "rs", shim_env({targetroute.SWITCH: "off"}))
    assert leaked.returncode == 0
    assert find_real_targets(nested) == [link], "the rollback switch really is off: the leak returns"


@needs_cargo
def test_the_shim_refuses_a_real_target_by_name_and_runs_nothing(tmp_path: Path) -> None:
    _project, checkout, _base = configured_checkout(tmp_path)
    nested = checkout / ".muse" / "worktrees" / "lane"
    git(checkout, "worktree", "add", "-q", "-b", "lane", str(nested))
    seed_real_target(nested)
    done = run(["cargo", "build", "--offline"], nested / "rs", shim_env())
    assert done.returncode == 3, done.stdout + done.stderr
    assert "real-directory" in done.stderr and "refusing to build" in done.stderr
    assert not (nested / "rs" / "target" / "debug" / "rsprobe").exists(), "Cargo did not run"
    outside = run(["cargo", "--version"], tmp_path, shim_env())
    assert outside.returncode == 0 and "cargo" in outside.stdout
    elsewhere = tmp_path / "plain"
    make_crate(elsewhere, "plainprobe")
    free = run(["cargo", "build", "--offline"], elsewhere, shim_env())
    assert free.returncode == 0 and (elsewhere / "target" / "debug").is_dir(), "outside a slot Cargo is left alone"


def test_the_post_checkout_hook_links_a_new_nested_worktree(tmp_path: Path) -> None:
    _project, checkout, base = configured_checkout(tmp_path)
    nested = checkout / ".muse" / "worktrees" / "hooked"
    env = shim_env()
    added = run(["git", "-c", f"core.hooksPath={HOOKS}", "worktree", "add", "-q", "-b", "hooked", str(nested)],
                checkout, env)
    assert added.returncode == 0, added.stdout + added.stderr
    link = nested / "rs" / "target"
    assert link.is_symlink() and link.resolve().is_relative_to(base.resolve())
    assert "/trees/hooked-" in str(link.resolve())
    assert git(nested, "status", "--porcelain") == ""
    off = run(["git", "-c", f"core.hooksPath={HOOKS}", "worktree", "add", "-q", "-b", "quiet", str(checkout / ".muse" / "worktrees" / "quiet")],
              checkout, shim_env({targetroute.SWITCH: "off"}))
    assert off.returncode == 0 and not (checkout / ".muse" / "worktrees" / "quiet" / "rs" / "target").exists()


# ---- the cold review's probes (mu-condor, #3472) --------------------------------------------------


def guard_in(world: World, cwd: Path, args: list[str], environ: dict[str, str] | None = None) -> tuple[int, str]:
    assert CARGO is not None
    return targetroute.guard(
        args, cwd=cwd, real_cargo=CARGO, environ=environ or {}, plan_for=lambda c: world.plan(c),
        allow_same_filesystem=True,
    )


def test_cargo_argv_is_parsed_the_way_cargo_reads_it() -> None:
    parse = targetroute.parse_cargo_argv
    assert parse(["--color", "always", "build"]).command == "build"
    assert parse(["--config", "x=1", "build"]).command == "build"
    assert parse(["-Z", "unstable-options", "build"]).command == "build"
    assert parse(["+nightly", "build"]).toolchain == "+nightly" and parse(["+nightly", "build"]).command == "build"
    assert parse(["-C", "rs", "build"]).chdir == "rs"
    assert parse(["--color=always", "-q", "test"]).command == "test"
    assert parse(["build", "--", "--target-dir", "/outside"]).target_dir is None
    assert parse(["test", "--", "--manifest-path", "x"]).manifest is None
    assert parse(["build", "--target-dir=x", "--manifest-path", "m/Cargo.toml"]).target_dir == "x"
    assert parse(["--config", "build.target-dir=\"junk\"", "build"]).config_target_dir == "junk"
    assert parse(["build", "--config", "build.target-dir=junk"]).config_target_dir == "junk"
    assert parse(["--version"]).command == "" and parse([]).command == ""


@needs_cargo
@pytest.mark.parametrize(
    "args",
    [["--color", "always", "build"], ["--config", "build.jobs=2", "build"], ["build", "--", "--target-dir", "/outside"],
     ["test", "--no-run", "--", "--manifest-path", "/nowhere"], ["package", "--no-verify"], ["cargo-foo"]],
    ids=["color-global", "config-global", "after-double-dash", "test-args-after-double-dash", "package", "external"],
)
def test_the_guard_sees_the_building_commands_the_first_version_missed(world: World, args: list[str]) -> None:
    assert guard_in(world, world.nested / "rs", args) == (0, "")
    assert (world.nested / "rs" / "target").is_symlink(), args


@needs_cargo
def test_clean_and_non_building_commands_pass_through_even_over_a_real_target(world: World) -> None:
    seed_real_target(world.nested)
    for args in (["clean"], ["fmt", "--check"], ["metadata"], ["--version"], ["uninstall", "x"]):
        assert guard_in(world, world.nested / "rs", args) == (0, ""), args
    assert (world.nested / "rs" / "target").is_dir() and not (world.nested / "rs" / "target").is_symlink()


@needs_cargo
def test_a_target_dir_inside_the_checkout_must_sit_under_the_route(world: World) -> None:
    rs = world.nested / "rs"
    (rs / "sub").mkdir()
    (rs / ".cargo").mkdir()
    off_route = [
        (rs, ["build", "--target-dir", str(world.nested / "junk-target")]),
        (rs / "sub", ["build", "--target-dir", "target/x"]),  # Cargo resolves it against the cwd, here rs/sub
        (rs, ["--config", "build.target-dir=junk", "build"]),
        (rs, ["build", "--target-dir", "junk"]),
    ]
    for cwd, args in off_route:
        code, message = guard_in(world, cwd, args)
        assert code == 3 and "misplaced-target" in message, (cwd, args, message)
    (rs / ".cargo" / "config.toml").write_text('[build]\ntarget-dir = "junk"\n', encoding="utf-8")
    code, message = guard_in(world, rs, ["build"])
    assert code == 3 and "misplaced-target" in message
    (rs / ".cargo" / "config.toml").unlink()
    for cwd, args in ((rs, ["build", "--target-dir", "target/validation-tests"]),
                      (world.nested, ["build", "--manifest-path", "rs/Cargo.toml", "--target-dir", "rs/target/x"])):
        assert guard_in(world, cwd, args) == (0, ""), args
    assert (rs / "target").is_symlink() and not (rs / "junk-target").exists() and not (rs / "junk").exists()
    assert find_real_targets(world.nested) == []


@needs_cargo
def test_an_absolute_target_dir_through_a_dangling_route_is_repaired(world: World) -> None:
    """The launcher's shape: `--target-dir $ROOT/rs/target`, with the store gone behind the link."""

    plan = world.plan(world.nested)
    route(plan)
    shutil.rmtree(plan.store("rs/target"))
    assert guard_in(world, world.nested, ["build", "--manifest-path", "rs/Cargo.toml",
                                          "--target-dir", str(world.nested / "rs" / "target")]) == (0, "")
    assert plan.store("rs/target").is_dir()
    assert build(world.nested / "rs", "--target-dir", str(world.nested / "rs" / "target")).returncode == 0


def write_cargo_tag(path: Path) -> None:
    path.mkdir(parents=True, exist_ok=True)
    (path / "CACHEDIR.TAG").write_text(
        "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n",
        encoding="utf-8")


@needs_cargo
def test_a_tag_only_directory_left_by_the_validation_wrapper_is_replaced(world: World, monkeypatch: pytest.MonkeyPatch) -> None:
    """scripts/case_timings.py tags a missing target parent before it runs Cargo; after a clean that parent
    is exactly the tag-only directory `ensure` must treat as replaceable."""

    spec = importlib.util.spec_from_file_location(
        "case_timings_for_target_route", Path(__file__).resolve().parents[3] / "scripts" / "case_timings.py")
    assert spec is not None and spec.loader is not None
    case_timings = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = case_timings
    spec.loader.exec_module(case_timings)
    plan = world.plan(world.nested)
    route(plan)
    assert run([CARGO or "cargo", "clean", "--offline"], world.nested / "rs", cargo_env()).returncode == 0
    monkeypatch.chdir(world.nested)
    case_timings._tag_created_target_parent(["--manifest-path", "rs/Cargo.toml", "--target-dir", "rs/target/validation-tests"])
    assert (world.nested / "rs" / "target").is_dir() and not (world.nested / "rs" / "target").is_symlink()
    assert os.listdir(world.nested / "rs" / "target") == ["CACHEDIR.TAG"]
    code, message = guard_in(world, world.nested, ["test", "--manifest-path", "rs/Cargo.toml",
                                                   "--target-dir", "rs/target/validation-tests"])
    assert (code, message) == (0, ""), message
    assert (world.nested / "rs" / "target").is_symlink()
    assert build(world.nested / "rs", "--target-dir", "target/validation-tests").returncode == 0
    assert find_real_targets(world.nested) == []


def test_check_finds_validation_only_deep_nested_and_tagged_output_and_names_orphans(world: World) -> None:
    nested = world.nested
    write_cargo_tag(nested / "rs" / "target" / "validation-tests")
    (nested / "rs" / "target" / "validation-tests" / "debug").mkdir()
    (nested / "a" / "b" / "c" / "d" / "e" / "f" / "target" / "release").mkdir(parents=True)
    write_cargo_tag(nested / "junk")
    (nested / ".mypy_cache").mkdir()
    (nested / ".mypy_cache" / "CACHEDIR.TAG").write_text(
        "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag automatically created by mypy.\n",
        encoding="utf-8")
    (nested / "rs" / ".target.migrated-123" / "debug").mkdir(parents=True)
    found = {path.relative_to(nested).as_posix() for path in find_real_targets(nested)}
    assert found == {"rs/target/validation-tests", "a/b/c/d/e/f/target", "junk"}
    assert [p.name for p in targetroute.find_orphans(nested)] == [".target.migrated-123"]
    assert targetroute._main(["check", "--checkout", str(nested)]) == 1


def test_migration_resumes_from_a_copy_made_before_a_crash_and_sweeps_what_it_left(world: World) -> None:
    target = seed_real_target(world.nested)
    plan = world.plan(world.nested)
    shutil.copytree(target, plan.store("rs/target"), symlinks=True)  # the crash-after-copy state: twin store and source
    assert route(plan, migrate=True, floor_bytes=0)[0].state == "migrated"
    assert (world.nested / "rs" / "target").is_symlink() and find_real_targets(world.nested) == []
    leftover = world.nested / "rs" / ".target.migrated-999"  # the crash-after-rename state: link in place, old copy aside
    (leftover / "debug").mkdir(parents=True)
    assert targetroute._main(["check", "--checkout", str(world.nested)]) == 1
    assert states(route(plan)) == ["ok", "ok"] and not leftover.exists()
    different = seed_real_target(world.slot)
    (world.slot / "rs" / "target" / "debug" / "other").write_bytes(b"y")
    slot_plan = world.plan()
    (slot_plan.store("rs/target") / "debug").mkdir(parents=True)
    (slot_plan.store("rs/target") / "debug" / "stranger").write_bytes(b"z")
    assert route(slot_plan, migrate=True, floor_bytes=0)[0].code == "store-not-empty"
    assert different.is_dir() and not different.is_symlink()


def test_migration_handles_read_only_directories_and_never_reports_success_with_bytes_left(
    world: World, monkeypatch: pytest.MonkeyPatch,
) -> None:
    target = seed_real_target(world.nested)
    locked = target / "debug" / "locked"
    locked.mkdir()
    (locked / "f").write_bytes(b"x")
    locked.chmod(0o500)
    plan = world.plan(world.nested)
    assert route(plan, migrate=True, floor_bytes=0)[0].state == "migrated"
    assert not list((world.nested / "rs").glob(".target.migrated-*"))
    shutil.rmtree(world.nested / "rs" / "target", ignore_errors=True)
    for entry in plan.store("rs/target").rglob("locked"):
        entry.chmod(0o700)
    seed_real_target(world.slot)
    real_force = targetroute.force_rmtree

    def resist(path: Path) -> OSError | None:
        return OSError("resisted") if ".migrated-" in path.name else real_force(path)

    monkeypatch.setattr(targetroute, "force_rmtree", resist)
    result = route(world.plan(), migrate=True, floor_bytes=0)[0]
    assert (result.state, result.code) == ("refused", "migrate-incomplete") and ".target.migrated-" in result.detail
    assert (world.slot / "rs" / "target").is_symlink()
    assert targetroute._main(["check", "--checkout", str(world.slot)]) == 1  # the leftover is named, not hidden
    monkeypatch.setattr(targetroute, "force_rmtree", real_force)
    assert states(route(world.plan()))[0] == "ok" and not list((world.slot / "rs").glob(".target.migrated-*"))


def test_an_unexpected_io_error_is_a_named_refusal_not_a_crash(world: World, monkeypatch: pytest.MonkeyPatch) -> None:
    def boom(plan: Plan, route_name: str) -> None:
        raise PermissionError("no write access")

    monkeypatch.setattr(targetroute, "_write_marker", boom)
    results = route(world.plan(world.nested))
    assert {item.code for item in results} == {"io-error"} and "PermissionError" in results[0].detail


def test_remove_scans_for_holders_under_the_tree_lock_and_distrusts_a_crafted_marker(world: World) -> None:
    import fcntl

    plan = world.plan(world.nested)
    route(plan)
    lock_path = plan.cache_slot_root / "trees" / ".locks" / f"{plan.key}.lock"
    seen: list[bool] = []

    def scan(root: Path) -> list[int]:
        descriptor = os.open(lock_path, os.O_RDWR)
        try:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                seen.append(False)
                fcntl.flock(descriptor, fcntl.LOCK_UN)
            except BlockingIOError:
                seen.append(True)
        finally:
            os.close(descriptor)
        return [77] if len(seen) == 1 else []

    with pytest.raises(RouteError) as late:
        remove_tree(plan, holders=scan, locks=lambda root: [])
    assert late.value.code == "held" and seen == [True], "the holder scan runs while the tree lock is held"
    assert plan.tree_root.is_dir() and (world.nested / "rs" / "target").is_symlink()
    outside = world.slots.parent / "outside"
    outside.mkdir()
    victim = outside / "target"
    victim.symlink_to(plan.store("rs/target"))
    marker = json.loads((plan.tree_root / targetroute.MARKER).read_text(encoding="utf-8"))
    marker["routes"] = ["../../../outside/target"]
    (plan.tree_root / targetroute.MARKER).write_text(json.dumps(marker), encoding="utf-8")
    with pytest.raises(RouteError) as crafted:
        remove_tree(plan, holders=lambda root: [], locks=lambda root: [])
    assert crafted.value.code == "bad-route" and victim.is_symlink() and plan.tree_root.is_dir()


def test_the_ignore_file_keeps_its_lines_and_escapes_the_prefix(world: World) -> None:
    exclude = Path(git(world.slot, "rev-parse", "--path-format=absolute", "--git-path", "info/exclude").strip())
    exclude.parent.mkdir(parents=True, exist_ok=True)
    exclude.write_text("/keepme", encoding="utf-8")  # no trailing newline
    make_crate(world.slot / "odd[1]", "oddprobe")
    ensure(world.plan(), ("rs/target", "odd[1]/target"), allow_same_filesystem=True)
    lines = exclude.read_text(encoding="utf-8").splitlines()
    assert "/keepme" in lines and "/rs/target" in lines and "/odd\\[1\\]/target" in lines
    assert git(world.slot, "status", "--porcelain", "--", "rs", "odd[1]/target").strip() == "?? odd[1]/Cargo.toml" or \
        "target" not in git(world.slot, "status", "--porcelain")


def test_only_a_gitlink_at_the_parent_skips_a_route(world: World) -> None:
    (world.slot / "ext" / "minibeads").mkdir(parents=True)
    head = git(world.slot, "rev-parse", "HEAD").strip()
    git(world.slot, "update-index", "--add", "--cacheinfo", f"160000,{head},ext/minibeads")
    results = ensure(world.plan(), ("ext/target", "ext/minibeads/target"), allow_same_filesystem=True)
    assert [item.state for item in results] == ["created", "skipped"]


def test_a_cache_base_on_the_same_device_is_refused_even_through_another_mount_point(world: World, tmp_path: Path) -> None:
    plan = world.plan(world.nested)
    with pytest.raises(RouteError) as caught:
        ensure(plan, ("rs/target",), mount_of=lambda p: Path("/m/a") if p == plan.base else Path("/m/b"),
               dev_of=lambda p: 7, home=tmp_path)
    assert caught.value.code == "same-filesystem"
    assert states(ensure(plan, ("rs/target",), mount_of=lambda p: Path("/m/a") if p == plan.base else Path("/m/b"),
                         dev_of=lambda p: 1 if p == plan.base else 2, home=tmp_path)) == ["created"]


def test_the_fixture_switch_says_so_every_time(world: World, capsys: pytest.CaptureFixture[str]) -> None:
    common = ["--checkout", str(world.nested), "--base", str(world.base), "--project-slug", "proj-00000000",
              "--slots", str(world.slots)]
    assert targetroute._main(["ensure", *common, "--workspace", "rs", "--allow-same-filesystem"]) == 0
    assert "is in effect" in capsys.readouterr().err


@needs_cargo
def test_two_shims_on_one_path_do_not_exec_each_other_and_clean_passes_over_a_real_target(
    world: World, tmp_path: Path,
) -> None:
    second = tmp_path / "second-shims"
    second.mkdir()
    shutil.copy(SHIMS / "cargo", second / "cargo")
    (second / "cargo").chmod(0o755)
    env = shim_env({targetroute.SWITCH: "off", "PATH": f"{second}{os.pathsep}{SHIMS}{os.pathsep}{os.environ['PATH']}"})
    done = subprocess.run(["cargo", "--version"], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=30, check=False)
    assert done.returncode == 0 and done.stdout.startswith("cargo "), done.stdout + done.stderr
    seed_real_target(world.nested)
    cleaned = run(["cargo", "clean", "--offline"], world.nested / "rs", shim_env())
    assert cleaned.returncode == 0 and not (world.nested / "rs" / "target").exists(), cleaned.stderr


def test_the_shim_is_silent_when_the_real_cargo_is_a_binary_with_nul_bytes(tmp_path: Path) -> None:
    """The real Cargo is usually a binary: scanning PATH for another shim must not make the shell warn
    about a NUL byte on every call."""

    fake = tmp_path / "bin"
    fake.mkdir()
    (fake / "cargo").write_bytes(b'#!/bin/sh\necho fake-cargo "$@" #\0\0\0\0\n')
    (fake / "cargo").chmod(0o755)
    env = shim_env({targetroute.SWITCH: "off", "PATH": f"{SHIMS}{os.pathsep}{fake}{os.pathsep}{os.environ['PATH']}"})
    done = subprocess.run(["cargo", "--version"], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=30, check=False)
    assert done.returncode == 0 and done.stdout == "fake-cargo --version\n", done.stdout + done.stderr
    assert done.stderr == "", done.stderr


def test_the_package_data_ships_the_shim_and_the_hook() -> None:
    text = (Path(targetroute.__file__).resolve().parent / "pyproject.toml").read_text(encoding="utf-8")
    assert '"shims/*"' in text and '"hooks/target-route/*"' in text
    assert os.access(SHIMS / "cargo", os.X_OK) and os.access(HOOKS / "post-checkout", os.X_OK)


# ---- the r2 review's tool-level blockers --------------------------------------------------------------


def aged(path: Path, seconds: float = 100.0) -> None:
    """Make a directory and what it holds look untouched for a while."""

    old = time.time() - seconds
    for entry in (*path.rglob("*"), path):
        os.utime(entry, (old, old), follow_symlinks=False)


CARGO_TAG_TEXT = "Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n"


def test_install_path_is_a_building_command_and_a_registry_install_is_not() -> None:
    parse = targetroute.parse_cargo_argv
    assert "install" not in targetroute.NON_BUILDING and "uninstall" in targetroute.NON_BUILDING
    assert parse(["install", "--path", "rs"]).path == "rs" and parse(["install", "--path=rs"]).path == "rs"
    assert parse(["install", "ripgrep"]).path is None


@needs_cargo
def test_the_guard_builds_install_path_in_place_and_leaves_a_registry_install_alone(world: World) -> None:
    seed_real_target(world.nested)
    refused = guard_in(world, world.nested / "rs", ["install", "--path", "."])
    assert refused[0] == 3 and "real-directory" in refused[1]
    from_root = guard_in(world, world.nested, ["install", "--path", "rs", "--locked"])
    assert from_root[0] == 3 and "real-directory" in from_root[1]
    assert guard_in(world, world.nested / "rs", ["install", "ripgrep"]) == (0, "")
    shutil.rmtree(world.nested / "rs" / "target")
    assert guard_in(world, world.nested / "rs", ["install", "--path", "."]) == (0, "")
    assert (world.nested / "rs" / "target").is_symlink()


@needs_cargo
def test_cargo_install_path_through_the_shim_leaves_no_real_target(tmp_path: Path) -> None:
    _project, checkout, _base = configured_checkout(tmp_path)
    nested = checkout / ".muse" / "worktrees" / "lane"
    git(checkout, "worktree", "add", "-q", "-b", "lane", str(nested))
    done = run(["cargo", "install", "--path", ".", "--root", str(tmp_path / "root"), "--offline"],
               nested / "rs", shim_env())
    assert done.returncode == 0, done.stdout + done.stderr
    assert (tmp_path / "root" / "bin" / "rsprobe").is_file()
    assert (nested / "rs" / "target").is_symlink() and find_real_targets(nested) == []


def test_config_and_target_dir_spellings_after_the_subcommand_are_all_read() -> None:
    parse = targetroute.parse_cargo_argv
    assert parse(["build", "--config=build.target-dir=junk"]).config_target_dir == "junk"
    assert parse(["build", "--config", 'build.target-dir = "junk"']).config_target_dir == "junk"
    assert parse(["--config=build.target-dir=junk", "build"]).config_target_dir == "junk"
    assert parse(["build", "--config=build.jobs=2"]).config_target_dir is None
    assert parse(["build", "--target-dir=x"]).target_dir == "x" and parse(["build", "--target-dir", "x"]).target_dir == "x"


@needs_cargo
@pytest.mark.parametrize(
    "args",
    [["build", "--config=build.target-dir=junk2"], ["build", "--config", "build.target-dir=junk3"],
     ["build", "--target-dir=junk4"], ["install", "--path", ".", "--target-dir", "junk5"]],
    ids=["config-equals", "config-separate", "target-dir-equals", "install-target-dir"],
)
def test_a_target_set_inside_the_checkout_off_the_route_is_refused_in_every_spelling(
    world: World, args: list[str],
) -> None:
    code, message = guard_in(world, world.nested / "rs", args)
    assert code == 3 and "misplaced-target" in message, message
    assert not any((world.nested / "rs").glob("junk*"))


def test_the_documented_limits_name_aliases_and_the_shims_header_says_so_too() -> None:
    assert "alias" in (targetroute.__doc__ or "") and "NOT cover" in (targetroute.__doc__ or "")
    header = (SHIMS / "cargo").read_text(encoding="utf-8").split("set -euo pipefail")[0]
    assert "NOT covered" in header and "alias" in header and "`CARGO`" in header


@needs_cargo
def test_a_nested_cargo_call_is_guarded_like_the_first_and_two_shims_do_not_loop(tmp_path: Path) -> None:
    """A build script or test binary that runs `cargo` through PATH meets the shim again: the shim exports
    no mark that would switch the guard off for it, and its second-line recognition keeps it out of a loop."""

    _project, checkout, _base = configured_checkout(tmp_path)
    nested = checkout / ".muse" / "worktrees" / "lane"
    git(checkout, "worktree", "add", "-q", "-b", "lane", str(nested))
    fake = tmp_path / "fakebin"
    fake.mkdir()
    (fake / "cargo").write_text(
        "#!/bin/sh\n"
        'if [ "$1" = metadata ]; then exec "$REAL_CARGO" "$@"; fi\n'
        'if [ "$1" = outer ]; then cargo build --offline --target-dir "$JUNK" 2>&1; echo "inner-rc=$?"; exit 0; fi\n'
        'echo "fake ran: $*"\n', encoding="utf-8")
    (fake / "cargo").chmod(0o755)
    second = tmp_path / "second-shim"
    second.mkdir()
    shutil.copy(SHIMS / "cargo", second / "cargo")
    (second / "cargo").chmod(0o755)
    env = shim_env({"REAL_CARGO": str(CARGO), "JUNK": str(nested / "junk-target"),
                    "PATH": f"{SHIMS}{os.pathsep}{second}{os.pathsep}{fake}{os.pathsep}{os.environ['PATH']}"})
    done = subprocess.run(["cargo", "outer"], cwd=nested / "rs", env=env, capture_output=True, text=True,
                          timeout=120, check=False)
    assert done.returncode == 0, done.stdout + done.stderr
    assert "inner-rc=3" in done.stdout and "misplaced-target" in done.stdout, done.stdout + done.stderr
    assert "fake ran" not in done.stdout and not (nested / "junk-target").exists()


@needs_cargo
def test_an_absolute_target_that_names_the_route_through_a_symlinked_checkout_alias_is_accepted(
    world: World, tmp_path: Path,
) -> None:
    route(world.plan(world.nested))
    alias = tmp_path / "alias"
    alias.symlink_to(world.nested)
    rs = alias / "rs"
    assert guard_in(world, rs, ["build", "--target-dir", str(rs / "target")]) == (0, "")
    assert guard_in(world, rs, ["build", "--target-dir", str(rs / "target" / "validation-tests")]) == (0, "")
    assert guard_in(world, rs, ["build"], {"CARGO_TARGET_DIR": str(rs / "target")}) == (0, "")
    code, message = guard_in(world, rs, ["build", "--target-dir", str(alias / "junk")])
    assert code == 3 and "misplaced-target" in message
    assert targetroute._spelled_in(Path(os.path.realpath(world.nested)), str(rs / "target")) == str(
        Path(os.path.realpath(world.nested)) / "rs" / "target")


def test_a_directory_holding_only_the_wrappers_temporary_tag_is_replaceable(world: World) -> None:
    target = world.nested / "rs" / "target"
    target.mkdir()
    (target / f"{targetroute.TAG_TEMP_PREFIX}abc123").write_text(CARGO_TAG_TEXT, encoding="utf-8")
    aged(target)
    assert targetroute._tag_only(target)
    assert states(route(world.plan(world.nested)))[0] == "replaced-empty" and target.is_symlink()
    other = world.slot / "rs" / "target"
    other.mkdir()
    (other / f"{targetroute.TAG_TEMP_PREFIX}abc123").write_text("x" * 5000, encoding="utf-8")  # not a tag
    (other / "extra").write_text("y", encoding="utf-8")
    aged(other)
    assert not targetroute._tag_only(other)
    assert route(world.plan())[0].code == "real-directory"


@needs_cargo
def test_the_guard_replaces_a_quiet_temp_tag_directory_instead_of_calling_it_a_real_target(world: World) -> None:
    target = world.nested / "rs" / "target"
    target.mkdir()
    (target / f"{targetroute.TAG_TEMP_PREFIX}zzz999").write_text(CARGO_TAG_TEXT, encoding="utf-8")
    aged(target)
    assert guard_in(world, world.nested / "rs", ["build"]) == (0, "")
    assert target.is_symlink()


def test_signature_hashes_contents_and_sees_links_to_directories_and_the_executable_bit(tmp_path: Path) -> None:
    def make(root: Path) -> None:
        (root / "debug").mkdir(parents=True)
        (root / "debug" / "f").write_bytes(b"x" * 100)
        (root / "debug" / "tool").write_bytes(b"#!/bin/sh\n")
        (root / "debug" / "tool").chmod(0o755)
        (root / "dirlink").symlink_to("debug")
        (root / "filelink").symlink_to("debug/f")

    first, second = tmp_path / "first", tmp_path / "second"
    make(first)
    make(second)
    assert targetroute.signature(first) == targetroute.signature(second)
    (second / "debug" / "f").write_bytes(b"y" * 100)  # the same size, different bytes
    assert targetroute.signature(first) != targetroute.signature(second)
    (second / "debug" / "f").write_bytes(b"x" * 100)
    assert targetroute.signature(first) == targetroute.signature(second)
    (second / "debug" / "tool").chmod(0o644)
    assert targetroute.signature(first) != targetroute.signature(second)
    (second / "debug" / "tool").chmod(0o755)
    (second / "dirlink").unlink()  # a link to a directory missing from the copy
    assert targetroute.signature(first) != targetroute.signature(second)
    (second / "dirlink").symlink_to("elsewhere")
    assert targetroute.signature(first) != targetroute.signature(second)
    assert targetroute.fingerprint(first) == targetroute.fingerprint(first)


def test_a_twin_that_differs_only_in_bytes_or_in_a_directory_link_is_not_a_verified_copy(world: World) -> None:
    target = seed_real_target(world.nested)
    (target / "dirlink").symlink_to("debug")
    plan = world.plan(world.nested)
    twin = plan.store("rs/target")
    shutil.copytree(target, twin, symlinks=True)
    (twin / "debug" / "artifact").write_bytes(b"y" * 4096)  # same size
    assert route(plan, migrate=True, floor_bytes=0)[0].code == "store-not-empty"
    assert (target / "debug" / "artifact").read_bytes() == b"x" * 4096 and not target.is_symlink()
    (twin / "debug" / "artifact").write_bytes(b"x" * 4096)
    (twin / "dirlink").unlink()  # the copy lost a link to a directory
    assert route(plan, migrate=True, floor_bytes=0)[0].code == "store-not-empty"
    (twin / "dirlink").symlink_to("debug")
    result = route(plan, migrate=True, floor_bytes=0)[0]
    assert result.state == "migrated" and os.readlink(twin / "dirlink") == "debug"
    assert (world.nested / "rs" / "target").is_symlink()


def test_a_source_written_while_it_is_copied_is_not_set_aside(world: World) -> None:
    target = seed_real_target(world.nested)
    plan = world.plan(world.nested)
    calls: list[int] = []

    def locks(root: Path) -> list[Path]:
        calls.append(1)
        if len(calls) == 2:  # the check made after the copy: a build wrote into the source meanwhile
            (target / "debug" / "late").write_bytes(b"z")
        return []

    result = route(plan, migrate=True, floor_bytes=0, locks=locks)[0]
    assert (result.state, result.code) == ("refused", "migrate-failed")
    assert (target / "debug" / "late").is_file() and not target.is_symlink()
    assert not plan.store("rs/target").exists(), "the stale copy this call made is not left behind"


def test_migration_leftovers_are_swept_only_after_the_store_is_proved_and_never_when_they_are_the_only_copy(
    world: World,
) -> None:
    def rs_only(plan: Plan) -> targetroute.RouteResult:
        return ensure(plan, ("rs/target",), allow_same_filesystem=True)[0]

    plan = world.plan(world.nested)
    assert rs_only(plan).state == "created"
    link = world.nested / "rs" / "target"
    orphan = world.nested / "rs" / ".target.migrated-999"
    (orphan / "debug").mkdir(parents=True)
    (orphan / "debug" / "only").write_bytes(b"precious")
    shutil.rmtree(plan.tree_root)  # crash plus reclaim: the store and the marker are gone, the link dangles
    first = rs_only(plan)
    assert (first.state, first.code) == ("refused", "orphan") and orphan.name in first.detail
    assert (orphan / "debug" / "only").read_bytes() == b"precious"
    assert not plan.tree_root.exists(), "nothing is created, or the next call would 'prove' an empty store"
    assert rs_only(plan).code == "orphan"
    link.unlink()  # the same state with the link gone too
    assert rs_only(plan).code == "orphan" and not os.path.lexists(link) and not plan.tree_root.exists()
    shutil.rmtree(orphan)  # the owner decided: delete it by hand, and ensure works again
    assert rs_only(plan).state == "created"
    slot_plan = world.plan()
    assert rs_only(slot_plan).state == "created"
    note = world.slot / "rs" / ".target.migrated-7"
    (note / "debug").mkdir(parents=True)
    (slot_plan.tree_root / targetroute.MARKER).unlink()  # a store without its marker proves nothing
    assert rs_only(slot_plan).code == "orphan" and note.is_dir()
    shutil.rmtree(note)
    assert rs_only(slot_plan).state == "ok"
    healthy = world.slot / "rs" / ".target.migrated-8"  # beside a proved store a leftover is swept, as before
    (healthy / "debug").mkdir(parents=True)
    assert rs_only(slot_plan).state == "ok" and not healthy.exists()


@pytest.mark.parametrize(
    "content",
    ["{not json", "[]", "{}", '{"checkout": 3, "routes": []}', "CHECKOUT_ROUTES_STRING", "CHECKOUT_ROUTES_MIXED"],
    ids=["not-json", "not-an-object", "empty-object", "checkout-not-a-string", "routes-a-string", "routes-mixed"],
)
def test_a_broken_marker_is_refused_never_claimed_or_half_obeyed(world: World, content: str) -> None:
    plan = world.plan(world.nested)
    route(plan)
    marker = plan.tree_root / targetroute.MARKER
    if content == "CHECKOUT_ROUTES_STRING":
        content = json.dumps({"checkout": str(plan.checkout), "routes": "rs/target"})
    elif content == "CHECKOUT_ROUTES_MIXED":
        content = json.dumps({"checkout": str(plan.checkout), "routes": ["rs/target", 5]})
    marker.write_text(content, encoding="utf-8")
    assert {item.code for item in route(plan)} == {"bad-marker"}
    assert marker.read_text(encoding="utf-8") == content, "a broken marker is not rewritten or claimed"
    with pytest.raises(RouteError) as removal:
        remove_tree(plan, holders=lambda root: [], locks=lambda root: [])
    assert removal.value.code in ("bad-marker", "marker-mismatch")
    assert plan.tree_root.is_dir() and (world.nested / "rs" / "target").is_symlink()
    skipped: list[str] = []
    assert targetroute.retire_links(world.nested, cache_slot_root=plan.cache_slot_root, refused=skipped) == []
    assert skipped and all("bad-marker" in item for item in skipped) and (world.nested / "rs" / "target").is_symlink()


def test_retire_is_not_disabled_by_the_rollback_switch(world: World, monkeypatch: pytest.MonkeyPatch) -> None:
    plan = world.plan(world.nested)
    route(plan)
    common = ["--checkout", str(world.nested), "--base", str(world.base), "--project-slug", "proj-00000000",
              "--slots", str(world.slots)]
    monkeypatch.setenv(targetroute.SWITCH, "off")
    assert targetroute._main(["ensure", *common, "--allow-same-filesystem"]) == 0  # off: routing does nothing
    assert targetroute._main(["retire", *common]) == 0
    assert not (world.nested / "rs" / "target").exists() and not (world.nested / "vibe-talk" / "target").exists()
    assert plan.store("rs/target").is_dir(), "retire unlinks; the stores stay for the slot's own removal"
    assert targetroute._main(["ensure", *common, "--allow-same-filesystem"]) == 0
    assert not (world.nested / "rs" / "target").exists(), "and with the switch off, ensure still routes nothing"


def test_a_target_at_the_last_walked_level_is_judged_by_its_profile_directories(world: World) -> None:
    deepest = world.nested.joinpath(*[f"d{index}" for index in range(11)]) / "target"
    (deepest / "release").mkdir(parents=True)
    beyond = world.nested.joinpath(*[f"e{index}" for index in range(12)]) / "target"
    (beyond / "release").mkdir(parents=True)
    found = find_real_targets(world.nested)
    assert deepest in found and beyond not in found
    assert targetroute._main(["check", "--checkout", str(world.nested)]) == 1


# ---- the r3 review's tool-level blockers --------------------------------------------------------------


def exchange_supported(directory: Path) -> bool:
    """Whether this kernel and filesystem do an atomic ``renameat2`` exchange (the swap's first choice)."""

    first, second = directory / "x-first", directory / "x-second"
    first.mkdir()
    os.symlink(first, second)
    try:
        return targetroute._exchange(second, first)
    finally:
        first.unlink() if first.is_symlink() else first.rmdir()
        second.unlink() if second.is_symlink() else second.rmdir()


@pytest.mark.parametrize("atomic", [True, False], ids=["exchange", "move-then-link"])
def test_a_wrapper_that_renames_through_the_path_after_the_swap_finds_its_temp_file(
    world: World, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, atomic: bool,
) -> None:
    """The wrapper makes the directory, writes `.CACHEDIR.TAG.<temp>`, closes it, renames it. However far it
    got when the swap ran, its rename through the path must succeed and leave a whole tag in the store."""

    if atomic and not exchange_supported(tmp_path):
        pytest.skip("this filesystem has no atomic exchange")
    if not atomic:
        monkeypatch.setattr(targetroute, "_exchange", lambda first, second: False)
    plan = world.plan(world.nested)
    target = plan.checkout / "rs" / "target"
    target.mkdir()
    written = target / f"{targetroute.TAG_TEMP_PREFIX}abc123"
    written.write_text(CARGO_TAG_TEXT, encoding="utf-8")
    begun = target / f"{targetroute.TAG_TEMP_PREFIX}begun1"
    begun.write_text("", encoding="utf-8")  # created, not yet written: its descriptor will not reach the copy
    assert targetroute._tag_only(target)
    result = ensure(plan, ("rs/target",), allow_same_filesystem=True)[0]
    assert result.state == "replaced-empty" and target.is_symlink() and find_real_targets(plan.checkout) == []
    store = plan.store("rs/target")
    os.replace(target / written.name, target / "CACHEDIR.TAG")
    assert (store / "CACHEDIR.TAG").read_text(encoding="utf-8").startswith(targetroute.CARGO_TAG_SIGNATURE)
    os.replace(target / begun.name, target / "CACHEDIR.TAG")  # no FileNotFoundError: the temp file is in the store
    assert (store / "CACHEDIR.TAG").read_text(encoding="utf-8").startswith(targetroute.CARGO_TAG_SIGNATURE)
    assert not list((plan.checkout / "rs").glob(".target.swap-*")), "the swap leaves nothing beside the link"


def test_the_fallback_swap_starts_over_when_the_wrapper_puts_things_back(
    world: World, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Without an atomic exchange the entries are moved, the empty directory removed and the link made:
    a file put back before the removal, and a directory made again before the link, each restart it."""

    monkeypatch.setattr(targetroute, "_exchange", lambda first, second: False)
    plan = world.plan(world.nested)
    target = plan.checkout / "rs" / "target"
    target.mkdir()
    (target / f"{targetroute.TAG_TEMP_PREFIX}first1").write_text(CARGO_TAG_TEXT, encoding="utf-8")
    real_rmdir, real_symlink = os.rmdir, os.symlink
    events: list[str] = []

    def rmdir(path: str | os.PathLike[str], *args: int) -> None:
        if Path(path) == target and "put-back" not in events:
            events.append("put-back")
            (target / f"{targetroute.TAG_TEMP_PREFIX}second").write_text(CARGO_TAG_TEXT, encoding="utf-8")
        real_rmdir(path, *args)

    def symlink(source: str | os.PathLike[str], destination: str | os.PathLike[str], *args: bool) -> None:
        if Path(destination) == target and "recreated" not in events:
            events.append("recreated")
            target.mkdir()
        real_symlink(source, destination, *args)

    monkeypatch.setattr(os, "rmdir", rmdir)
    monkeypatch.setattr(os, "symlink", symlink)
    result = ensure(plan, ("rs/target",), allow_same_filesystem=True)[0]
    assert result.state == "replaced-empty" and events == ["put-back", "recreated"]
    assert target.is_symlink() and find_real_targets(plan.checkout) == []
    os.replace(target / f"{targetroute.TAG_TEMP_PREFIX}second", target / "CACHEDIR.TAG")  # carried, not lost
    assert (plan.store("rs/target") / "CACHEDIR.TAG").is_file()


def test_a_wrapper_that_never_lets_go_is_a_named_refusal_not_a_hang(
    world: World, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(targetroute, "_exchange", lambda first, second: False)
    plan = world.plan(world.nested)
    target = plan.checkout / "rs" / "target"
    target.mkdir()
    real_symlink = os.symlink

    def symlink(source: str | os.PathLike[str], destination: str | os.PathLike[str], *args: bool) -> None:
        if Path(destination) == target:
            target.mkdir()  # the wrapper recreates the directory before every attempt
        real_symlink(source, destination, *args)

    monkeypatch.setattr(os, "symlink", symlink)
    with pytest.raises(RouteError) as caught:
        targetroute._swap_in_link(target, plan.store("rs/target"))
    assert caught.value.code == "lock-timeout"


def test_a_tagging_wrapper_hammering_the_path_never_loses_a_rename_to_the_swap(world: World, tmp_path: Path) -> None:
    """The real wrapper, in a loop beside repeated `ensure` calls and a clean that removes the link: no
    step of the wrapper (mkdir, temp file, rename) may ever fail, and no real directory may be left."""

    if not exchange_supported(tmp_path):
        pytest.skip("this filesystem has no atomic exchange")
    plan = world.plan(world.nested)
    parent = plan.checkout / "rs" / "target"
    stop = threading.Event()
    errors: list[str] = []
    cycles = [0]

    def wrapper() -> None:
        while not stop.is_set():
            with contextlib.suppress(FileNotFoundError, IsADirectoryError, PermissionError, OSError):
                if os.path.islink(parent):
                    parent.unlink()  # `cargo clean` removing the link
            try:
                if not os.path.lexists(parent):
                    parent.mkdir(parents=True, exist_ok=True)
                    with tempfile.NamedTemporaryFile(
                        "w", dir=parent, prefix=targetroute.TAG_TEMP_PREFIX, delete=False, encoding="utf-8"
                    ) as handle:
                        handle.write(CARGO_TAG_TEXT)
                    os.replace(handle.name, parent / "CACHEDIR.TAG")
                    cycles[0] += 1
            except OSError as exc:
                errors.append(f"{type(exc).__name__}: {exc}")

    thread = threading.Thread(target=wrapper)
    thread.start()
    try:
        for _ in range(400):
            result = ensure(
                plan, ("rs/target",), allow_same_filesystem=True, holders=lambda root: [], locks=lambda root: [],
            )[0]
            assert result.state != "refused", result
    finally:
        stop.set()
        thread.join(60)
    assert errors == [], errors[:3]
    assert cycles[0] > 20, "the wrapper must actually have raced the swap"
    final = ensure(plan, ("rs/target",), allow_same_filesystem=True, holders=lambda root: [], locks=lambda root: [])[0]
    assert final.state != "refused" and parent.is_symlink() and find_real_targets(plan.checkout) == []
    assert not list((plan.checkout / "rs").glob(".target.swap-*"))


@pytest.mark.parametrize("state", ["tag-only", "empty", "relink", "migrate"])
def test_an_unproved_orphan_blocks_every_branch_that_would_manufacture_the_proof(world: World, state: str) -> None:
    plan = world.plan(world.nested)
    link = plan.checkout / "rs" / "target"
    orphan = plan.checkout / "rs" / ".target.migrated-999"
    (orphan / "debug").mkdir(parents=True)
    (orphan / "debug" / "only").write_bytes(b"precious")
    if state == "relink":
        link.symlink_to(world.base)
    else:
        link.mkdir()
        if state == "tag-only":
            (link / "CACHEDIR.TAG").write_text(CARGO_TAG_TEXT, encoding="utf-8")
        elif state == "migrate":
            (link / "debug").mkdir()
            (link / "debug" / "artifact").write_bytes(b"x" * 64)

    def attempt() -> targetroute.RouteResult:
        return ensure(
            plan, ("rs/target",), relink=state == "relink", migrate=state == "migrate",
            floor_bytes=0 if state == "migrate" else None, allow_same_filesystem=True,
        )[0]

    for _ in range(2):  # the second call is the one that used to find a proof the first had manufactured
        result = attempt()
        assert (result.state, result.code) == ("refused", "orphan"), result
        assert (orphan / "debug" / "only").read_bytes() == b"precious"
        assert not plan.tree_root.exists(), "nothing is created: no store, no marker"
        if state == "relink":
            assert link.is_symlink() and Path(os.readlink(link)) == world.base
        else:
            assert link.is_dir() and not link.is_symlink()
        if state == "migrate":
            assert (link / "debug" / "artifact").read_bytes() == b"x" * 64
    shutil.rmtree(orphan)  # the owner decided to delete it by hand: now the call proceeds
    done = attempt()
    assert done.state == {"tag-only": "replaced-empty", "empty": "replaced-empty", "relink": "relinked",
                          "migrate": "migrated"}[state]


@pytest.mark.parametrize(
    "content",
    [b'{"checkout": "\xff", "routes": []}', b'{"checkout": "x", "routes": [], "n": NaN}',
     b'{"checkout": "x", "routes": [], "n": Infinity}', b'{"checkout": "x", "routes": [], "n": -Infinity}'],
    ids=["non-utf8", "nan", "infinity", "minus-infinity"],
)
def test_a_marker_that_is_not_utf8_or_not_strict_json_is_bad_everywhere_and_never_a_traceback(
    world: World, content: bytes,
) -> None:
    plan = world.plan(world.nested)
    route(plan)
    link = plan.checkout / "rs" / "target"
    marker = plan.tree_root / targetroute.MARKER
    marker.write_bytes(content)
    assert targetroute.exact_routed_link(link, plan) is False
    assert targetroute._read_marker(plan.tree_root) == {}
    with pytest.raises(RouteError) as loaded:
        targetroute._load_marker(plan.tree_root)
    assert loaded.value.code == "bad-marker"
    assert {item.code for item in route(plan)} == {"bad-marker"}
    with pytest.raises(RouteError) as removal:
        remove_tree(plan, holders=lambda root: [], locks=lambda root: [])
    assert removal.value.code == "bad-marker"
    skipped: list[str] = []
    assert targetroute.retire_links(plan.checkout, cache_slot_root=plan.cache_slot_root, refused=skipped) == []
    assert skipped and all("bad-marker" in item for item in skipped)
    assert marker.read_bytes() == content and link.is_symlink() and plan.tree_root.is_dir()
    common = ["--checkout", str(plan.checkout), "--base", str(world.base), "--project-slug", "proj-00000000",
              "--slots", str(world.slots)]
    assert targetroute._main(["ensure", *common, "--allow-same-filesystem"]) == 1  # a refusal, not a crash


@needs_cargo
def test_the_guard_refuses_a_corrupt_marker_by_name_instead_of_building_anyway(world: World) -> None:
    plan = world.plan(world.nested)
    route(plan)
    (plan.tree_root / targetroute.MARKER).write_bytes(b'{"checkout": "\xff"}')
    code, message = guard_in(world, world.nested / "rs", ["build"])
    assert code == 3 and "bad-marker" in message, (code, message)


def test_a_checkout_whose_path_is_not_utf8_has_no_tree_key_and_no_exact_link(world: World) -> None:
    weird = world.slot / ".muse" / "worktrees" / os.fsdecode(b"nested\xff")
    (weird / "rs").mkdir(parents=True)
    plan = world.plan(weird)
    with pytest.raises(RouteError) as caught:
        ensure(plan, ("rs/target",), allow_same_filesystem=True)
    assert caught.value.code == "bad-route" and "UTF-8" in caught.value.message
    link = plan.checkout / "rs" / "target"
    link.symlink_to(world.base / "anywhere")
    assert targetroute.exact_routed_link(link, plan) is False


def test_a_slot_that_is_fenced_is_judged_by_its_physical_checkout_for_a_parent_that_escapes(
    world: World, tmp_path: Path,
) -> None:
    plan = world.plan(world.nested)
    route(plan)
    link = plan.checkout / "rs" / "target"
    assert targetroute.exact_routed_link(link, plan)
    outside = tmp_path / "outside"
    outside.mkdir()
    shutil.move(str(plan.checkout / "rs"), str(outside / "rs"))
    (plan.checkout / "rs").symlink_to(outside / "rs")
    assert not targetroute.exact_routed_link(plan.checkout / "rs" / "target", plan), "a parent that leaves the checkout"
    fenced_slot = world.slots / f".slot01.fenced.1.{'a' * 32}"
    world.slot.rename(fenced_slot)
    physical = derive_plan(fenced_slot / ".muse" / "worktrees" / "nested", base=world.base,
                           project_slug="proj-00000000", slots=world.slots)
    assert physical.present is not None and physical.checkout == plan.checkout
    assert not targetroute.exact_routed_link(physical.where / "rs" / "target", physical)


def test_a_write_between_the_signature_and_the_fingerprint_is_caught_even_with_a_twin(
    world: World, monkeypatch: pytest.MonkeyPatch,
) -> None:
    target = seed_real_target(world.nested)
    plan = world.plan(world.nested)
    shutil.copytree(target, plan.store("rs/target"), symlinks=True)  # a twin: a crash after the copy
    real_signature = targetroute.signature
    fired: list[Path] = []

    def signature(path: Path) -> str:
        digest = real_signature(path)
        if os.path.realpath(path) == os.path.realpath(target) and not fired:
            fired.append(path)
            (target / "debug" / "late").write_bytes(b"late")  # lands after the bytes were read
        return digest

    monkeypatch.setattr(targetroute, "signature", signature)
    result = route(plan, migrate=True, floor_bytes=0)[0]
    assert (result.state, result.code) == ("refused", "migrate-failed") and "written" in result.detail
    assert (target / "debug" / "late").read_bytes() == b"late" and not target.is_symlink()


@pytest.mark.skipif(os.geteuid() == 0, reason="root reads a mode-0 directory")
def test_a_directory_nobody_can_list_stops_a_signature_and_so_a_migration(world: World) -> None:
    target = seed_real_target(world.nested)
    plan = world.plan(world.nested)
    secret = target / "secret"
    secret.mkdir()
    (secret / "only").write_bytes(b"x")
    secret.chmod(0)
    try:
        with pytest.raises(OSError):
            targetroute.signature(target)
        result = route(plan, migrate=True, floor_bytes=0)[0]
        assert (result.state, result.code) == ("refused", "io-error"), result
        assert not target.is_symlink() and (target / "debug" / "artifact").is_file()
        # the twin-resume path, the one that deletes the source on a signature's word: the twin has the
        # unreadable directory, the source does not
        secret.chmod(0o755)
        shutil.rmtree(secret)
        twin = plan.store("rs/target")
        shutil.copytree(target, twin, symlinks=True)
        (twin / "secret").mkdir()
        (twin / "secret").chmod(0)
        again = route(plan, migrate=True, floor_bytes=0)[0]
        assert (again.state, again.code) == ("refused", "io-error"), again
        assert not target.is_symlink() and (target / "debug" / "artifact").is_file()
    finally:
        for leftover in (secret, plan.store("rs/target") / "secret"):
            if leftover.exists():
                leftover.chmod(0o755)
