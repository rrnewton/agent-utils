"""The separable validation artifact boundary (#3114 distributed-dag-partitioning)."""

from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
from pathlib import Path
import pytest
from dagrun.io import dag_from_path
from tests import adapter_cache, artifact_bundle


def _spec(name: str = "tool", binaries: tuple[str, ...] = ("tool",),
          stamp_package: str | None = None) -> adapter_cache.Spec:
    return adapter_cache.Spec(name, (name,), binaries, ("build",), {},
                              stamp_package=stamp_package)


def _bundle(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, key: str | None = "k") -> tuple[Path, Path]:
    monkeypatch.setattr(artifact_bundle, "_identity",
                        lambda spec, root, index=None: None if key is None else (key, {}))
    target = tmp_path / "rs/target/x"
    binary = target / "release/tool"
    binary.parent.mkdir(parents=True)
    binary.write_bytes(b"executable")
    bundle = artifact_bundle.export("a", [(_spec(), {"tool": binary})], target, root=tmp_path)
    assert bundle is not None
    return bundle, binary


def test_bundle_requires_cache_key_and_verifies_before_placing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bundle, binary = _bundle(tmp_path, monkeypatch)
    manifest = json.loads((bundle / "manifest.json").read_text())
    assert manifest["total_bytes"] == sum(p.stat().st_size for p in bundle.rglob("*") if p.is_file())
    binary.unlink()
    assert artifact_bundle.restore("a", _spec(), tmp_path / "rs/target/x", root=tmp_path)
    monkeypatch.setattr(artifact_bundle, "_identity", lambda *a, **k: ("other", {}))
    assert artifact_bundle.restore("a", _spec(), tmp_path / "rs/target/x", root=tmp_path) is None
    monkeypatch.setattr(artifact_bundle, "_identity", lambda *a, **k: ("k", {}))
    next((bundle / "files").iterdir()).write_bytes(b"tampered!!")
    binary.write_bytes(b"old")
    assert artifact_bundle.restore("a", _spec(), tmp_path / "rs/target/x", root=tmp_path) is None
    assert binary.read_bytes() == b"old"


def test_no_identity_and_no_listener_still_export(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "x.y")
    monkeypatch.delenv("DAGRUN_ARTIFACT_READY_DIR", raising=False)
    bundle, _ = _bundle(tmp_path, monkeypatch, key=None)
    assert json.loads((bundle / "manifest.json").read_text())["specs"]["tool"]["key"] is None
    assert artifact_bundle.restore("a", _spec(), tmp_path / "rs/target/x", root=tmp_path) is None


def test_signal(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DAGRUN_ARTIFACT_READY_DIR", str(tmp_path / "sig"))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "x.y")
    _bundle(tmp_path, monkeypatch)
    assert (tmp_path / "sig/x.y/a").is_file()


def test_validation_graph_declares_measured_bundles_and_edges() -> None:
    cfg = dag_from_path(artifact_bundle.REPO_ROOT / "validation/python-components.dag.yaml")
    declared = {a.name: a.measured_bytes for s in cfg.steps for a in s.publishes}
    assert set(declared) == {"agentctl-adapters", "wrkslotsd-adapter", "wrkvizd-adapter"}
    assert all(isinstance(v, int) and v > 1_000_000 for v in declared.values())
    edges = [d for s in cfg.steps for d in s.artifact_deps]
    assert len(edges) == 25 and {d.artifact for d in edges} == set(declared)


def test_bad_second_file_places_nothing(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(artifact_bundle, "_identity", lambda *a, **k: ("k", {}))
    target = tmp_path / "rs/target/x"
    paths = {}
    for name in ("one", "two"):
        path = target / f"release/{name}"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(name.encode() * 4)
        paths[name] = path
    spec = _spec("pair", ("one", "two"))
    bundle = artifact_bundle.export("p", [(spec, paths)], target, root=tmp_path)
    assert bundle is not None
    manifest = json.loads((bundle / "manifest.json").read_text())
    (bundle / "files" / manifest["specs"]["pair"]["files"]["two"]["sha256"]).write_bytes(b"x" * 12)
    paths["one"].write_bytes(b"old")
    assert artifact_bundle.restore("p", spec, target, root=tmp_path) is None
    assert paths["one"].read_bytes() == b"old"


def _real_identity(monkeypatch: pytest.MonkeyPatch, local: dict[str, list[str]]) -> None:
    """Drive the real `_identity`, mocking only the cache it reads.

    The key hashes the spec name beside the learned index it was handed,
    exactly the terms whose loss this pins; Cargo itself stays out.
    """
    monkeypatch.setattr(adapter_cache, "ROOT", Path("/cache"))
    monkeypatch.setattr(adapter_cache, "learned_index", lambda root, name: dict(local))

    def inputs(spec: adapter_cache.Spec, root: Path, cache: Path,
               index: dict[str, list[str]] | None = None) -> adapter_cache.Inputs:
        document = json.dumps([spec.name, index], sort_keys=True)
        return adapter_cache.Inputs(hashlib.sha256(document.encode()).hexdigest(), ())

    monkeypatch.setattr(adapter_cache, "inputs", inputs)


def test_reexport_keeps_manifest_identity_on_a_cold_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    strong = {"extras": ["py/wrkviz/x.py"], "env": ["WRKVIZ_SOURCE_COMMIT"],
              "worktree_bound": ["wrkvizd"]}
    _real_identity(monkeypatch, strong)
    target = tmp_path / "rs/target/x"
    binary = target / "release/tool"
    binary.parent.mkdir(parents=True)
    binary.write_bytes(b"executable")
    bundle = artifact_bundle.export("a", [(_spec(), {"tool": binary})], target, root=tmp_path)
    assert bundle is not None
    delivered = json.loads((bundle / "manifest.json").read_text())["specs"]["tool"]
    assert delivered["index"] == strong
    # A cold cache knows nothing, yet the restore and the re-export that
    # follows must keep every term the manifest carried.
    _real_identity(monkeypatch, {"extras": [], "env": [], "worktree_bound": []})
    assert artifact_bundle.restore("a", _spec(), target, root=tmp_path)
    artifact_bundle.export("a", [(_spec(), {"tool": binary})], target, root=tmp_path)
    again = json.loads((bundle / "manifest.json").read_text())["specs"]["tool"]
    assert again["index"] == strong and again["key"] == delivered["key"]
    # A stronger local index changes the key, so the bundle fails closed.
    _real_identity(monkeypatch, {"extras": ["more"], "env": [], "worktree_bound": []})
    assert artifact_bundle.restore("a", _spec(), target, root=tmp_path) is None
    # Cache off means no identity at all, however strong the manifest is.
    monkeypatch.setattr(adapter_cache, "ROOT", None)
    assert artifact_bundle.restore("a", _spec(), target, root=tmp_path) is None


def test_merge_keeps_delivered_specs_and_survives_a_corrupt_manifest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(artifact_bundle, "_identity",
                        lambda spec, root, index=None: (f"k-{spec.name}", {}))
    target = tmp_path / "rs/target/x"
    paths = {}
    for name in ("one", "two"):
        path = target / f"release/{name}"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(name.encode() * 4)
        paths[name] = path
    one, two = _spec("one", ("one",)), _spec("two", ("two",))
    bundle = artifact_bundle.export(
        "p", [(one, {"one": paths["one"]}), (two, {"two": paths["two"]})], target, root=tmp_path)
    assert bundle is not None
    # The producer's quiet first export mustn't drop the spec whose
    # build hasn't run yet, and it mustn't signal a partial bundle.
    monkeypatch.setenv("DAGRUN_ARTIFACT_READY_DIR", str(tmp_path / "sig"))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "x.y")
    artifact_bundle.export("p", [(one, {"one": paths["one"]})], target,
                           root=tmp_path, merge=True, signal=False)
    assert not (tmp_path / "sig/x.y/p").exists()
    assert artifact_bundle.restore("p", two, target, root=tmp_path)
    manifest = json.loads((bundle / "manifest.json").read_text())
    assert set(manifest["specs"]) == {"one", "two"}
    assert manifest["total_bytes"] == sum(
        q.stat().st_size for q in bundle.rglob("*") if q.is_file())
    for corrupt in ("{nope", json.dumps({"name": "p", "version": 2, "specs": ["junk"]}),
                    json.dumps({"name": "other", "version": 2, "specs": {}})):
        (bundle / "manifest.json").write_text(corrupt)
        artifact_bundle.export("p", [(one, {"one": paths["one"]})], target,
                               root=tmp_path, merge=True)
        assert set(json.loads((bundle / "manifest.json").read_text())["specs"]) == {"one"}


def test_executable_outside_the_target_exports_and_signals_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    bundle, binary = _bundle(tmp_path, monkeypatch)
    delivered = {p.relative_to(bundle): p.read_bytes()
                 for p in bundle.rglob("*") if p.is_file()}
    monkeypatch.setenv("DAGRUN_ARTIFACT_READY_DIR", str(tmp_path / "sig"))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "x.y")
    # The producers' fake-Cargo tests report executables from a tmp tree.
    # One inside beside one outside must still decline the whole export:
    # crashing would fail a good build, and copying either one would
    # clobber the bundle the producer step already delivered.
    outside = tmp_path / "elsewhere/release/zzother"
    outside.parent.mkdir(parents=True)
    outside.write_bytes(b"fake")
    pair = _spec("pair", ("tool", "zzother"))
    assert artifact_bundle.export(
        "a", [(pair, {"tool": binary, "zzother": outside})],
        tmp_path / "rs/target/x", root=tmp_path) is None
    assert "a not exported, zzother was not built under" in capsys.readouterr().err
    assert not (tmp_path / "sig/x.y/a").exists()
    assert {p.relative_to(bundle): p.read_bytes()
            for p in bundle.rglob("*") if p.is_file()} == delivered
    assert list(bundle.parent.iterdir()) == [bundle]


def _git(root: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(root), *args], check=True,
                          capture_output=True, text=True).stdout.strip()


def _checkout(root: Path) -> str:
    """A real checkout around a delivered bundle, with the stamp table's tool row.

    The cache key stays faked, as it is above, because what needs proving
    here is the arrival: a bundle this checkout's key describes gets this
    checkout's commit, and one that doesn't verify gets nothing.
    """
    files = {
        "rs/Cargo.toml": "[workspace]\n",
        "rs/Cargo.lock": "# lock\n",
        "rs/build-stamp/inputs.tsv": "tool\ttool\trs/tool rs/build-stamp rs/Cargo.toml rs/Cargo.lock\n",
        "rs/tool/src/lib.rs": "pub fn tool() {}\n",
        ".gitignore": "rs/target/\n",
    }
    for name, text in files.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_text(text)
    _git(root, "init", "-q")
    _git(root, "config", "user.email", "test@example.invalid")
    _git(root, "config", "user.name", "test")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "initial")
    return _git(root, "rev-parse", "HEAD")


def _fields(binary: Path) -> dict[str, str]:
    stamp = binary.with_name(binary.name + ".provenance")
    return dict(line.split("=", 1) for line in stamp.read_text().splitlines())


def test_a_restore_into_a_fresh_target_stamps_the_current_commit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bundle, binary = _bundle(tmp_path, monkeypatch)
    head = _checkout(tmp_path)
    # The bundle itself carries no stamp, in its files or its manifest:
    # one stored there would name the producer's commit, and the key
    # leaves HEAD out precisely so unrelated commits share these bytes.
    assert not list(bundle.rglob("*.provenance"))
    assert "stamp" not in (bundle / "manifest.json").read_text()
    target = tmp_path / "rs/target/x"
    shutil.rmtree(target)  # a consumer that has never built anything
    restored = artifact_bundle.restore("a", _spec(stamp_package="tool"), target, root=tmp_path)
    assert restored == {"tool": binary}
    assert _fields(binary)["git_head"] == head
    assert _fields(binary)["dirty"] == "0"
    assert _fields(binary)["binary_sha256"] == hashlib.sha256(binary.read_bytes()).hexdigest()
    (tmp_path / "NOTES.txt").write_text("no input of tool\n")
    _git(tmp_path, "add", "-A")
    _git(tmp_path, "commit", "-q", "-m", "unrelated")
    shutil.rmtree(target)
    assert artifact_bundle.restore("a", _spec(stamp_package="tool"), target, root=tmp_path)
    assert _fields(binary)["git_head"] == _git(tmp_path, "rev-parse", "HEAD") != head


def test_a_bundle_that_doesnt_hash_as_recorded_stamps_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bundle, binary = _bundle(tmp_path, monkeypatch)
    _checkout(tmp_path)
    next((bundle / "files").iterdir()).write_bytes(b"tampered!!")
    target = tmp_path / "rs/target/x"
    shutil.rmtree(target)
    assert artifact_bundle.restore(
        "a", _spec(stamp_package="tool"), target, root=tmp_path) is None
    assert not binary.exists()
    assert not binary.with_name("tool.provenance").exists()
