"""The separable validation artifact boundary (#3114 distributed-dag-partitioning)."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import pytest
from dagrun.io import dag_from_path
from tests import adapter_cache, artifact_bundle


def _spec(name: str = "tool", binaries: tuple[str, ...] = ("tool",)) -> adapter_cache.Spec:
    return adapter_cache.Spec(name, (name,), binaries, ("build",), {})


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


def test_data_partitioner_intervals(tmp_path: Path) -> None:
    from dagrun.data import learned_bytes, measure_outputs, transfer_seconds
    from dagrun.io import dag_from_json, dag_to_json
    from dagrun.model import DataItem, Step
    (tmp_path / "out").write_bytes(b"x" * 123)
    step = Step("g", "j", "", "true", outputs=[DataItem("bin", "out")])
    row = {"step": "g.j", "ok": "True", "data_outputs": measure_outputs(step, tmp_path)}
    assert learned_bytes([row], "g.j", "bin") == 123
    assert transfer_seconds(DataItem("x", "x"), None, 100) is None
    cfg = dag_from_json('{"steps":[{"group":"g","job":"j","cmd":"true","outputs":[{"name":"b","path":"b","expected_bytes":5}]}]}')
    assert dag_from_json(dag_to_json(cfg)).steps[0].outputs[0].expected_bytes == 5
