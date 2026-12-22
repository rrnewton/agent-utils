"""The output-removal gate (#3344 output-removal-gate), Python edition.

Every slot here is real and disposable: the lifecycle fixture creates it
against a fixture Git remote, and the honest store plugin from
``test_outputs`` keeps objects in a temporary directory while checking
the hashes it's handed. Finish and remove run for real, which is the
whole point, because a hand-written handoff can't prove that collection
replaced the ignored archive rather than joining it.

No test reaches a real store, a live registry, or a real slot.
"""

from __future__ import annotations

import copy
import fcntl
import hashlib
import json
import os
import stat
import subprocess
import sys
import tarfile
from dataclasses import dataclass, replace
from pathlib import Path

import pytest

from wrkslots import cli, outputs
from wrkslots.tests.test_census_cost import _config, _records
from wrkslots.tests.test_lifecycle import (
    active_slots,
    checkout,
    command,
    create,
    finish,
    git,
    make_project,
    mark_owner_dead,
    raw_command,
    raw_command_with_census_authority_stub,
    set_liveness,
    update_configuration,
)
from wrkslots.tests.test_outputs import _PLUGIN

#: The host-census backstop the provisioned tests use (#2299): a hang
#: limit for real removals, not a budget, because the census cost
#: follows the host's process count rather than the test.
_HOST_CENSUS_BACKSTOP = pytest.mark.timeout(1800)


def _unbudgeted_remove(
    project: Path, slot: str = "slot01"
) -> subprocess.CompletedProcess[str]:
    """Remove without the batch item's wall-clock budget (#2299)."""

    return command(
        project,
        "remove",
        slot,
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--no-lock-budget",
    )


@dataclass
class _Fixture:
    project: Path
    repository: Path
    tree: Path
    cache: Path
    store: Path
    plugin: Path

    def declare(
        self, *args: str, slot: str = "slot01"
    ) -> subprocess.CompletedProcess[str]:
        return command(self.project, "outputs", "declare", slot, *args)

    def collect(self, slot: str = "slot01") -> subprocess.CompletedProcess[str]:
        return command(
            self.project,
            "outputs",
            "collect",
            slot,
            "--store-plugin",
            str(self.plugin),
            "--store-plugin-arg",
            str(self.store),
            "--store-plugin-arg",
            "normal",
        )

    def check(self, slot: str = "slot01") -> tuple[int, dict[str, object]]:
        result = command(self.project, "outputs", "check", slot, "--json")
        assert result.stdout, result.stdout + result.stderr
        document = json.loads(result.stdout)
        assert isinstance(document, dict)
        return result.returncode, document

    def finish_with(
        self, *extra: str, slot: str = "slot01", agent: str = "codex-1"
    ) -> subprocess.CompletedProcess[str]:
        return command(
            self.project,
            "finish",
            slot,
            "--agent",
            agent,
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
            "--validation",
            "pytest",
            *extra,
        )

    def report(self, text: str = '{"ok": true}\n', tree: Path | None = None) -> Path:
        path = (tree or self.tree) / "out" / "report.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        return path

    def output_record(self, slot: str = "slot01") -> outputs.SlotOutputs:
        config = cli._load_config(str(self.project), "testhost")
        record = cli._find_record(cli._load_active(config), slot)
        return cli._slot_output_record(config, record)

    def handoff(self, slot: str = "slot01") -> dict[str, object] | None:
        for row in active_slots(self.project):
            assert isinstance(row, dict)
            if row["slot"] == slot:
                handoff = row["handoff"]
                assert handoff is None or isinstance(handoff, dict)
                return handoff
        raise AssertionError(f"slot {slot} isn't active")

    def collected(self, slot: str = "slot01") -> dict[str, object]:
        handoff = self.handoff(slot)
        assert handoff is not None
        collected = handoff["collected_outputs"]
        assert isinstance(collected, dict)
        return collected

    def declare_and_collect_report(self) -> Path:
        report = self.report()
        declared = self.declare("--output", "product=out/report.json")
        assert declared.returncode == 0, declared.stdout + declared.stderr
        collected = self.collect()
        assert collected.returncode == 0, collected.stdout + collected.stderr
        return report


def _fixture(tmp_path: Path, **configuration: object) -> _Fixture:
    project, repository, _remote = make_project(tmp_path)
    (repository / ".gitignore").write_text("out/\n", encoding="utf-8")
    git(repository, "add", ".gitignore")
    git(repository, "commit", "-q", "-m", "ignore outputs")
    git(repository, "push", "-q", "origin", "main")
    update_configuration(
        project,
        build_cache_root=str(tmp_path / "build-image"),
        **configuration,
    )
    made = create(project)
    assert made.returncode == 0, made.stdout + made.stderr
    config = cli._load_config(str(project), "testhost")
    cache = cli._slot_build_cache_root(config, "slot01")
    assert cache is not None
    cache.mkdir(parents=True, exist_ok=True)
    plugin = tmp_path / "store-plugin"
    plugin.write_text(f"#!{sys.executable}\n" + _PLUGIN, encoding="utf-8")
    plugin.chmod(plugin.stat().st_mode | stat.S_IXUSR)
    return _Fixture(
        project=project,
        repository=repository,
        tree=checkout(project),
        cache=cache,
        store=tmp_path / "store",
        plugin=plugin,
    )


def _entries(document: dict[str, object], key: str) -> list[dict[str, object]]:
    value = document[key]
    assert isinstance(value, list)
    assert all(isinstance(item, dict) for item in value)
    return value


def _dead(project: Path, slot: str = "slot01") -> None:
    mark_owner_dead(project, slot=slot)
    set_liveness(project, "dead")


@_HOST_CENSUS_BACKSTOP
def test_collected_outputs_finish_and_remove_for_real(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    report = fixture.report()
    (fixture.cache / "bench.json").write_text('{"ms": 12}\n', encoding="utf-8")
    declared = fixture.declare(
        "--output", "product=out/report.json",
        "--output", "build-cache=bench.json",
        "--optional-output", "product=out/extra.json",
    )
    assert declared.returncode == 0, declared.stdout + declared.stderr
    collected = fixture.collect()
    assert collected.returncode == 0, collected.stdout + collected.stderr

    # No ignored flag: collection is the decision for the report, and
    # finish only verifies the receipt the coordinator left.
    finished = finish(fixture.project)
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert "collected_output root=product path=out/report.json" in finished.stdout
    assert "collected_output_missing root=product path=out/extra.json" in finished.stdout
    handoff = fixture.handoff()
    assert handoff is not None
    assert "ignored_files" not in handoff
    assert "ignored_archives" not in handoff
    assert "ignored_summary" not in handoff
    assert not list(fixture.project.rglob("*.tar"))
    record = fixture.collected()
    assert _entries(record, "missing") == [
        {"path": "out/extra.json", "root": "product"}
    ]
    entries = _entries(record, "outputs")
    assert [(item["root"], item["path"]) for item in entries] == [
        ("build-cache", "bench.json"),
        ("product", "out/report.json"),
    ]
    receipt_path = fixture.output_record().receipt_path
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert record["declaration_sha256"] == receipt["declaration_sha256"]
    assert record["collected_at"] == receipt["collected_at"]
    for entry in entries:
        assert entry["key"] == outputs.content_key(str(entry["sha256"]))
        assert (fixture.store / str(entry["key"])).is_file()

    # A changed report refuses remove by the gate's name, slot intact.
    report.write_text('{"ok": true, "more": 1}\n', encoding="utf-8")
    _dead(fixture.project)
    refused = _unbudgeted_remove(fixture.project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        "slot slot01 declared outputs aren't collected and current: "
        "outputs-changed-since-collection: output product=out/report.json "
        "changed after collection" in refused.stderr
    )
    assert ". state: REFUSED -- nothing was removed. remedy: collect " in refused.stderr
    assert (
        "'wrkslots outputs collect slot01 --store-plugin PLUGIN', then rerun"
        in refused.stderr
    )
    assert fixture.tree.is_dir()
    assert fixture.handoff() is not None

    # Collecting again makes remove succeed. The store object and the
    # receipt survive outside the deleted slot, and the checkout's
    # salvage receipt carries only that root's entries.
    recollected = fixture.collect()
    assert recollected.returncode == 0, recollected.stdout + recollected.stderr
    new_digest = hashlib.sha256(report.read_bytes()).hexdigest()
    removed = _unbudgeted_remove(fixture.project)
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not fixture.tree.exists()
    assert not fixture.cache.exists()
    stored = fixture.store / outputs.content_key(new_digest)
    assert hashlib.sha256(stored.read_bytes()).hexdigest() == new_digest
    assert receipt_path.is_file()
    archived = json.loads(
        (fixture.project / "worktrees" / "ARCHIVED.testhost.json").read_text(
            encoding="utf-8"
        )
    )
    salvage = archived["records"][0]["salvage"]
    assert len(salvage) == 1
    assert [
        (item["root"], item["path"], item["sha256"])
        for item in salvage[0]["collected_outputs"]
    ] == [("product", "out/report.json", new_digest)]
    assert "ignored_files" not in salvage[0]


def test_undeclared_sibling_keeps_the_ignored_decision(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    fixture.declare_and_collect_report()
    # Git collapses out/ into one status line, so this sibling is the
    # case status text can't judge.
    (fixture.tree / "out" / "scratch.log").write_text("scratch\n", encoding="utf-8")
    refused = finish(fixture.project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "is dirty or has untracked/ignored files" in refused.stderr
    assert fixture.handoff() is None

    finished = fixture.finish_with("--archive-ignored")
    assert finished.returncode == 0, finished.stdout + finished.stderr
    handoff = fixture.handoff()
    assert handoff is not None
    assert [
        (item["checkout"], item["path"], item["disposition"])
        for item in _entries(handoff, "ignored_files")
    ] == [("product", "out/scratch.log", "archived")]
    assert [
        (item["root"], item["path"])
        for item in _entries(fixture.collected(), "outputs")
    ] == [("product", "out/report.json")]
    archives = _entries(handoff, "ignored_archives")
    assert len(archives) == 1
    tar_path = Path(str(archives[0]["archive_root"])) / str(archives[0]["path"])
    with tarfile.open(tar_path) as archive:
        # Only the sibling is in the tar. The report's bytes are in the
        # store, and the handoff keeps the two decisions apart.
        assert archive.getnames() == ["product/out/scratch.log"]


@_HOST_CENSUS_BACKSTOP
def test_missing_receipt_refuses_finish_and_remove(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    fixture.report()
    assert fixture.declare("--output", "product=out/report.json").returncode == 0
    # The ignored flag doesn't weaken the gate: archiving a report
    # locally isn't the collection the declaration promised.
    refused = fixture.finish_with("--archive-ignored")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        "slot slot01 declared outputs aren't collected and current: "
        "outputs-not-collected: slot slot01 declares 1 output(s) and no "
        "receipt says they reached a durable store" in refused.stderr
    )
    assert ". state: REFUSED -- no handoff was recorded. remedy: " in refused.stderr
    assert fixture.handoff() is None
    assert not list(fixture.project.rglob("*.tar"))

    assert fixture.collect().returncode == 0
    receipt_path = fixture.output_record().receipt_path
    finished = finish(fixture.project)
    assert finished.returncode == 0, finished.stdout + finished.stderr
    receipt_path.unlink()
    _dead(fixture.project)
    refused = _unbudgeted_remove(fixture.project)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "outputs-not-collected:" in refused.stderr
    assert "nothing was removed" in refused.stderr
    assert fixture.tree.is_dir()


def test_blockers_check_and_legacy_slots_agree(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    # A legacy slot and a --none slot beside the declared one, so the
    # three answers come from one registry.
    for slot, agent in (("slot02", "codex-2"), ("slot03", "codex-3")):
        made = create(
            fixture.project, slot=slot, agent=agent, branch=f"codex/{slot}"
        )
        assert made.returncode == 0, made.stdout + made.stderr
    assert finish(fixture.project, "slot02", "codex-2").returncode == 0
    legacy = fixture.handoff("slot02")
    assert legacy is not None and "collected_outputs" not in legacy
    code, document = fixture.check("slot02")
    assert code == 1
    assert document["removal_enforces_outputs"] is True
    assert [item["kind"] for item in _entries(document, "output_problems")] == [
        "outputs-not-declared"
    ]
    assert not [
        item
        for item in _entries(document, "remove_blockers")
        if str(item["kind"]).startswith("outputs-")
    ]

    assert fixture.declare("--none", slot="slot03").returncode == 0
    assert fixture.collect("slot03").returncode == 0
    assert finish(fixture.project, "slot03", "codex-3").returncode == 0
    none = fixture.collected("slot03")
    assert none["outputs"] == [] and none["missing"] == []

    report = fixture.declare_and_collect_report()
    assert finish(fixture.project).returncode == 0
    _dead(fixture.project)
    code, document = fixture.check()
    assert code == 0, document
    assert document["ready_for_teardown"] is True

    report.write_text('{"changed": true}\n', encoding="utf-8")
    code, document = fixture.check()
    assert code == 1
    problems = _entries(document, "output_problems")
    assert [item["kind"] for item in problems] == [
        "outputs-changed-since-collection"
    ]
    blockers = _entries(document, "remove_blockers")
    assert problems[0] in blockers
    listed = command(fixture.project, "slot-blockers", "slot01", "--json")
    assert listed.returncode == 0, listed.stdout + listed.stderr
    listed_blockers = json.loads(listed.stdout)["blockers"]
    assert problems[0] in listed_blockers
    assert [
        item for item in listed_blockers if str(item["kind"]).startswith("outputs-")
    ] == [
        item for item in blockers if str(item["kind"]).startswith("outputs-")
    ]
    text = command(fixture.project, "outputs", "check", "slot01")
    assert text.returncode == 1
    assert (
        "note: remove enforces a declared slot's outputs, while an "
        "undeclared slot keeps the existing rules" in text.stdout
    )


def test_ttl_teardown_refuses_uncollected_outputs(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    fixture.report()
    assert fixture.declare("--output", "product=out/report.json").returncode == 0
    _dead(fixture.project)
    refused = command(
        fixture.project,
        "ttl-teardown",
        "slot01",
        "--expected-generation",
        "1",
        "--warn-after-seconds",
        "0",
        "--alarm-after-seconds",
        "0",
        "--stop-after-seconds",
        "0",
        "--teardown-after-seconds",
        "0",
    )
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "outputs-not-collected:" in refused.stderr
    assert ". state: REFUSED -- nothing was removed. remedy: " in refused.stderr
    assert fixture.tree.is_dir()
    assert fixture.handoff() is None
    # The gate runs before the rescue, so no bundle was made either.
    assert not list((fixture.project / "worktrees").rglob("*.bundle"))


def test_writer_ceiling_three_refuses_a_declared_finish(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path, writer_ceiling=3)
    fixture.declare_and_collect_report()
    (fixture.tree / "out" / "scratch.log").write_text("scratch\n", encoding="utf-8")
    refused = fixture.finish_with("--archive-ignored")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        "handoff collected-outputs accounting needs record schema level 4, "
        "above this project's writer_ceiling 3" in refused.stderr
    )
    assert fixture.handoff() is None
    # Level 4 is judged before any archive side effect.
    assert not list(fixture.project.rglob("*.tar"))


def _valid_collected() -> dict[str, object]:
    digest = "a" * 64
    return {
        "declaration_sha256": "b" * 64,
        "collected_at": "2026-12-20T00:00:00Z",
        "missing": [{"root": "product", "path": "out/extra.json"}],
        "outputs": [
            {
                "root": "product",
                "path": "out/report.json",
                "required": True,
                "bytes": 3,
                "sha256": digest,
                "key": outputs.content_key(digest),
            }
        ],
    }


def test_collected_outputs_reader_is_strict() -> None:
    valid = _valid_collected()
    assert outputs.CollectedOutputs.from_obj(valid).to_obj() == valid

    def entry(path: str) -> dict[str, object]:
        digest = "a" * 64
        return {
            "root": "product",
            "path": path,
            "required": True,
            "bytes": 1,
            "sha256": digest,
            "key": outputs.content_key(digest),
        }

    mutations: list[dict[str, object]] = []
    for change in (
        {"extra": 1},
        {"declaration_sha256": "xyz"},
        {"collected_at": 3},
    ):
        mutated = copy.deepcopy(valid)
        mutated.update(change)
        mutations.append(mutated)
    entry_changes: tuple[dict[str, object], ...] = (
        {"key": outputs.content_key("c" * 64)},
        {"sha256": "A" * 64},
        {"path": "../escape"},
        {"path": "out\\report.json"},
        {"bytes": -1},
        {"bytes": True},
        {"required": 1},
        {"root": ""},
        {"existed": False},
    )
    for entry_change in entry_changes:
        mutated = copy.deepcopy(valid)
        _entries(mutated, "outputs")[0].update(entry_change)
        mutations.append(mutated)
    # A duplicate across the lists and the combined cap. Ancestor paths
    # and any order stay legal in both readers: two optional outputs
    # can both be missing, and subtraction works on exact triples.
    duplicate = copy.deepcopy(valid)
    duplicate["missing"] = [{"root": "product", "path": "out/report.json"}]
    mutations.append(duplicate)
    legal = copy.deepcopy(valid)
    legal["missing"] = [
        {"root": "product", "path": "a/x"},
        {"root": "product", "path": "a"},
    ]
    assert outputs.CollectedOutputs.from_obj(legal).missing[0].path == "a/x"
    capped = copy.deepcopy(valid)
    capped["outputs"] = [entry(f"out/{index:02d}") for index in range(64)]
    mutations.append(capped)

    for mutated in mutations:
        with pytest.raises(outputs.OutputError):
            outputs.CollectedOutputs.from_obj(mutated)
    with pytest.raises(cli.StateError):
        cli._handoff_from_obj(
            {
                "recorded_at": "2026-12-20T00:00:00Z",
                "validation": ["pytest"],
                "limitations": [],
                "continuation": "remove",
                "collected_outputs": mutations[0],
            },
            "handoff",
        )


def test_a_malformed_declaration_is_not_a_legacy_slot(tmp_path: Path) -> None:
    record = outputs.slot_outputs(tmp_path, "testhost", "slot01", 1, "codex-1")
    record.directory.mkdir(parents=True)
    record.declaration_path.write_text("{not json", encoding="utf-8")
    checked = outputs.check_collected(record, {})
    assert checked.declaration_present is True
    assert checked.collected is None
    assert [item["kind"] for item in checked.problems] == [
        "outputs-declaration-invalid"
    ]
    assert outputs.check(record, {}) == list(checked.problems)


def test_recycle_preflight_refuses_uncollected_outputs(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    fixture.report()
    assert fixture.declare("--output", "product=out/report.json").returncode == 0
    refused = command(
        fixture.project,
        "recycle",
        "slot01",
        "--agent",
        "codex-1",
        "--to-agent",
        "muse-2",
        "--task",
        "task-next",
        "--purpose",
        "the next lane's work",
        "--expected-generation",
        "1",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--preflight",
        env={"GATE_ADMISSION_DIR": str(tmp_path / "gate-admission")},
    )
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "outputs-not-collected:" in refused.stderr
    assert ". state: REFUSED -- nothing was removed. remedy: " in refused.stderr
    assert fixture.tree.is_dir()


def test_carry_history_tells_a_crash_from_a_recycle(tmp_path: Path) -> None:
    """The durable advance decides, including two crashes in a row."""

    current = outputs.slot_outputs(tmp_path, "testhost", "slot01", 3, "codex-3")
    current.directory.mkdir(parents=True)
    (current.directory / "declaration.1.json").write_text("{}", encoding="utf-8")

    def event(action: str, generation: int, agent: str) -> dict[str, object]:
        return {
            "kind": "active-state-recorded",
            "payload": {
                "action": action,
                "slot": "slot01",
                "record": {
                    "slot": "slot01",
                    "generation": generation,
                    "agent": agent,
                },
            },
        }

    created = event("slot-created", 1, "codex-1")
    # Two carries crashed before publishing, so the records the current
    # generation is owed are two generations back, under their own agent.
    source, unresolved = cli._outputs_carry_source_from_events(
        current,
        [
            created,
            event("owner-transferred", 2, "codex-2"),
            event("handoff-checkpoint-superseded", 3, "codex-3"),
        ],
    )
    assert unresolved is None
    assert source is not None
    assert (source.generation, source.agent) == (1, "codex-1")

    # A recycle anywhere in the chain ends it: the lane that followed
    # declared nothing, whatever its predecessor owed.
    assert cli._outputs_carry_source_from_events(
        current,
        [
            created,
            event("slot-recycled", 2, "codex-2"),
            event("owner-reopened", 3, "codex-3"),
        ],
    ) == (None, None)
    # An imported baseline and an empty log predate any carry this build
    # could have crashed in, so both stay legacy rather than refusing.
    imported = {
        "kind": "state-imported",
        "payload": {
            "active": {
                "slots": [{"slot": "slot01", "generation": 3, "agent": "codex-3"}]
            }
        },
    }
    assert cli._outputs_carry_source_from_events(current, [imported]) == (None, None)
    assert cli._outputs_carry_source_from_events(current, []) == (None, None)
    # An advance nobody recognises doesn't get guessed as undeclared.
    source, unresolved = cli._outputs_carry_source_from_events(
        current, [created, event("generation-moved", 3, "codex-3")]
    )
    assert source is None
    assert unresolved is not None and "generation-moved" in unresolved


def test_forged_earlier_declaration_and_receipt_holes(tmp_path: Path) -> None:
    """The reader's edges, without a slot: identity, duplicates, missing."""

    repo = tmp_path / "repo"
    (repo / "out").mkdir(parents=True)
    (repo / "out" / "report.json").write_text("x\n", encoding="utf-8")
    roots = {"repo": repo}
    old = outputs.slot_outputs(tmp_path, "testhost", "slot01", 1, "codex-1")
    new = outputs.slot_outputs(tmp_path, "testhost", "slot01", 2, "codex-2")
    old.directory.mkdir(parents=True)
    old.declaration_path.write_text(
        json.dumps(
            {
                "schema": outputs.DECLARATION_SCHEMA,
                "machine": "testhost",
                "slot": "slot01",
                "generation": 1,
                "agent": "mallory",
                "outputs": [
                    {"root": "repo", "path": "out/report.json", "required": True}
                ],
            }
        ),
        encoding="utf-8",
    )
    # A forged earlier declaration doesn't govern the new lane, and it
    # can't cross a carry under the new agent's name either.
    assert outputs.load_declaration(new) is None
    assert [item["kind"] for item in outputs.check(new, roots)] == [
        "outputs-not-declared"
    ]
    with pytest.raises(outputs.OutputError, match="mallory"):
        outputs.prepare_carry(old, new)
    assert outputs.declare(new, [], roots, none=True) == ()

    record = outputs.slot_outputs(tmp_path, "testhost", "slot02", 1, "codex-1")
    declared = [outputs.Declared("repo", "out/report.json", True)]
    outputs.declare(record, declared, roots)
    (repo / "out" / "report.json").unlink()

    def receipt(entries: list[object], missing: list[object]) -> None:
        record.receipt_path.write_text(
            json.dumps(
                {
                    "schema": outputs.RECEIPT_SCHEMA,
                    "machine": "testhost",
                    "slot": "slot02",
                    "generation": 1,
                    "agent": "codex-1",
                    "collected_at": "2026-12-20T00:00:00Z",
                    "declaration_sha256": outputs.declaration_digest(declared),
                    "outputs": entries,
                    "missing": missing,
                }
            ),
            encoding="utf-8",
        )

    missing = {"root": "repo", "path": "out/report.json"}
    receipt([], [missing, missing])
    assert outputs.check(record, roots)[0]["detail"] == (
        "the output receipt names one output twice"
    )
    receipt([], [missing])
    problem = outputs.check(record, roots)[0]
    assert problem["kind"] == "outputs-not-collected"
    assert "the receipt names it missing" in str(problem["detail"])
    digest = "a" * 64
    receipt(
        [
            {
                "root": "repo",
                "path": "out/report.json",
                "required": False,
                "sha256": digest,
                "bytes": 1,
                "key": outputs.content_key(digest),
                "existed": False,
            }
        ],
        [],
    )
    assert "contradicts the declaration" in str(
        outputs.check(record, roots)[0]["detail"]
    )


def test_an_undeclared_slot_never_loads_history_or_hashes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Cost and equivalence together, counted as work rather than time.

    With no outputs directory, and again with an empty one, the gate
    answers legacy without loading the event history, resolving roots
    or hashing anything. An earlier declaration beside a missing
    current one is the one shape that may need the history, so the
    same gate does load it then.
    """

    config = _config(tmp_path)
    record = replace(_records(1)[0], slot="slot01", generation=2)
    loads: list[str] = []

    def load_events(_cfg: object, machine: str | None = None) -> tuple[()]:
        loads.append(str(machine))
        return ()

    def forbidden(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("an undeclared slot needs no roots and no hashing")

    monkeypatch.setattr(cli, "_load_events", load_events)
    monkeypatch.setattr(cli, "_outputs_roots", forbidden)
    monkeypatch.setattr(outputs, "check_collected", forbidden)
    assert cli._output_gate(config, record) is None
    slot_outputs = cli._slot_output_record(config, record)
    slot_outputs.directory.mkdir(parents=True)
    assert cli._output_gate(config, record) is None
    assert loads == []
    (slot_outputs.directory / "declaration.1.json").write_text(
        "{}", encoding="utf-8"
    )
    assert cli._output_gate(config, record) is None
    assert loads == ["testhost"]


@pytest.mark.ordinary_environment(
    reason="chmod 0 must actually deny the reader: the namespace shards map the user to root, whose DAC override reads it (#2790)"
)
@pytest.mark.skipif(os.geteuid() == 0, reason="chmod 000 does not deny root")
def test_unreadable_output_root_is_a_refusal(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    repo.chmod(0)
    try:
        with pytest.raises(outputs.OutputError, match="can't be opened"):
            outputs._open_output(repo, outputs.Declared("repo", "x", True))
    finally:
        repo.chmod(0o755)


def _recycle(
    fixture: _Fixture, tmp_path: Path, slot: str, agent: str
) -> subprocess.CompletedProcess[str]:
    return raw_command_with_census_authority_stub(
        fixture.project,
        "recycle",
        slot,
        "--agent",
        agent,
        "--to-agent",
        "muse-next" if slot == "slot01" else "muse-other",
        "--task",
        "task-next",
        "--purpose",
        "the next lane's work",
        "--expected-generation",
        "1",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        env={"GATE_ADMISSION_DIR": str(tmp_path / "gate-admission")},
    )


@_HOST_CENSUS_BACKSTOP
def test_recycle_starts_the_new_lane_undeclared(tmp_path: Path) -> None:
    """Recycle through recycle: --none and new work both declare cleanly."""

    fixture = _fixture(tmp_path)
    made = create(fixture.project, slot="slot02", agent="codex-2", branch="codex/slot02")
    assert made.returncode == 0, made.stdout + made.stderr
    for slot, agent in (("slot01", "codex-1"), ("slot02", "codex-2")):
        fixture.report(tree=checkout(fixture.project, slot))
        declared = fixture.declare("--output", "product=out/report.json", slot=slot)
        assert declared.returncode == 0, declared.stdout + declared.stderr
        collected = fixture.collect(slot)
        assert collected.returncode == 0, collected.stdout + collected.stderr
        finished = finish(fixture.project, slot, agent)
        assert finished.returncode == 0, finished.stdout + finished.stderr
        mark_owner_dead(fixture.project, slot=slot)
    set_liveness(fixture.project, "dead")
    for slot, agent in (("slot01", "codex-1"), ("slot02", "codex-2")):
        recycled = _recycle(fixture, tmp_path, slot, agent)
        assert recycled.returncode == 0, recycled.stdout + recycled.stderr
        record = fixture.output_record(slot)
        assert record.generation == 2
        assert not record.declaration_path.exists()
        assert not record.receipt_path.exists()
        _code, document = fixture.check(slot)
        assert [item["kind"] for item in _entries(document, "output_problems")] == [
            "outputs-not-declared"
        ]

    # The predecessor's required report doesn't block --none, and it
    # doesn't merge into a new declaration either.
    assert fixture.declare("--none").returncode == 0
    assert fixture.collect().returncode == 0
    fixture.report(text='{"next": true}\n', tree=checkout(fixture.project, "slot02"))
    declared = fixture.declare("--output", "product=out/report.json", slot="slot02")
    assert declared.returncode == 0, declared.stdout + declared.stderr
    assert json.loads(declared.stdout)["outputs"] == [
        {"path": "out/report.json", "required": True, "root": "product"}
    ]
    assert fixture.collect("slot02").returncode == 0
    for slot in ("slot01", "slot02"):
        _code, document = fixture.check(slot)
        assert document["output_problems"] == []


def test_checkpoint_carry_refuses_malformed_then_travels(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    assert fixture.declare("--none").returncode == 0
    assert fixture.collect().returncode == 0
    source = tmp_path / "checkpoint.md"
    source.write_text("checkpoint\n", encoding="utf-8")
    written = raw_command(
        fixture.project,
        "write-handoff",
        "slot01",
        "--agent",
        "codex-1",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--from-file",
        str(source),
    )
    assert written.returncode == 0, written.stdout + written.stderr
    record = fixture.output_record()
    declaration = record.declaration_path.read_bytes()
    final = tmp_path / "final.md"
    final.write_text("final\n", encoding="utf-8")

    def supersede() -> subprocess.CompletedProcess[str]:
        return raw_command(
            fixture.project,
            "write-handoff",
            "slot01",
            "--agent",
            "codex-1",
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
            "--from-file",
            str(final),
            "--supersede-own-checkpoint",
            "--reason",
            "final",
        )

    record.declaration_path.write_text("{not json", encoding="utf-8")
    refused = supersede()
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "outputs can't carry to generation 2" in refused.stderr
    assert "Traceback" not in refused.stderr
    assert fixture.output_record().generation == 1
    assert not (record.directory / "declaration.2.json").exists()

    record.declaration_path.write_bytes(declaration)
    done = supersede()
    assert done.returncode == 0, done.stdout + done.stderr
    carried = fixture.output_record()
    assert carried.generation == 2
    assert carried.declaration_path.is_file()
    assert carried.receipt_path.is_file()
    _code, document = fixture.check()
    assert document["output_problems"] == []


def test_crash_during_the_carry_doesnt_fail_open(tmp_path: Path) -> None:
    """The registry advance survived the crash; the records didn't land.

    Deleting the new generation's declaration and receipt after a real
    checkpoint supersede leaves exactly the state a crash in that
    window leaves. Readers have to enforce the declaration the lane
    still owes, without writing anything, and the next mutating command
    has to finish the carry rather than replace it.
    """

    fixture = _fixture(tmp_path)
    report = fixture.declare_and_collect_report()

    def write_handoff(generation: int, text: str, *extra: str) -> None:
        source = tmp_path / f"handoff-{generation}-{len(text)}.md"
        source.write_text(text, encoding="utf-8")
        done = raw_command(
            fixture.project,
            "write-handoff",
            "slot01",
            "--agent",
            "codex-1",
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            str(generation),
            "--from-file",
            str(source),
            *extra,
        )
        assert done.returncode == 0, done.stdout + done.stderr

    def supersede(generation: int, text: str) -> None:
        write_handoff(
            generation, text, "--supersede-own-checkpoint", "--reason", "next"
        )

    write_handoff(1, "checkpoint\n")
    supersede(1, "final\n")
    record = fixture.output_record()
    assert record.generation == 2
    record.declaration_path.unlink()
    record.receipt_path.unlink()

    # The collected report still verifies, and a read changed nothing.
    _code, document = fixture.check()
    assert document["output_problems"] == []
    assert not record.declaration_path.exists()
    assert not record.receipt_path.exists()
    # Changed bytes refuse by their ordinary kind instead of the slot
    # reading as legacy, which is the failure this closes.
    report.write_text('{"ok": true, "more": 1}\n', encoding="utf-8")
    _code, document = fixture.check()
    assert [item["kind"] for item in _entries(document, "output_problems")] == [
        "outputs-changed-since-collection"
    ]
    fixture.report()
    # A fresh --none can't withdraw what the lane owes: declare finishes
    # the interrupted carry first, then judges against it.
    refused = fixture.declare("--none")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "already declares outputs" in refused.stderr
    assert record.declaration_path.is_file()
    assert record.receipt_path.is_file()

    # A second crash in the same window doesn't lose it either, because
    # the next advance recovers its own generation before carrying on.
    record.declaration_path.unlink()
    record.receipt_path.unlink()
    supersede(2, "later\n")
    carried = fixture.output_record()
    assert carried.generation == 3
    assert carried.declaration_path.is_file()
    assert carried.receipt_path.is_file()
    _code, document = fixture.check()
    assert document["output_problems"] == []


def _cargo(fixture: _Fixture, slot: str) -> Path:
    config = cli._load_config(str(fixture.project), "testhost")
    root = cli._slot_build_cache_root(config, slot)
    assert root is not None
    cargo = root / "cargo"
    cargo.mkdir(parents=True, exist_ok=True)
    (cargo / "artifact").write_bytes(b"x" * 4096)
    return cargo


def test_clean_caches_protects_only_uncollected_trees(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path, cache_globs=["target"])
    slots = ["slot01", "slot02", "slot03", "slot04", "slot05"]
    for index, slot in enumerate(slots[1:], start=2):
        made = create(
            fixture.project, slot=slot, agent=f"codex-{index}", branch=f"codex/{slot}"
        )
        assert made.returncode == 0, made.stdout + made.stderr
    cargos = {slot: _cargo(fixture, slot) for slot in slots}
    target = checkout(fixture.project) / "target"
    target.mkdir()
    (target / "artifact").write_bytes(b"y" * 4096)

    # slot01 owes cargo bytes nobody collected; slot02 collected
    # --none; slot03 owes only a repository report; slot04 has stray
    # and dead-generation files; slot05 collected its cargo output.
    (cargos["slot01"] / "bench.json").write_text("{}\n", encoding="utf-8")
    assert fixture.declare("--output", "build-cache=cargo/bench.json").returncode == 0
    assert fixture.declare("--none", slot="slot02").returncode == 0
    assert fixture.collect("slot02").returncode == 0
    fixture.report(tree=checkout(fixture.project, "slot03"))
    assert (
        fixture.declare("--output", "product=out/report.json", slot="slot03").returncode
        == 0
    )
    stray = fixture.output_record("slot04").directory
    stray.mkdir(parents=True)
    (stray / "declaration.foo.json").write_text("{}", encoding="utf-8")
    (stray / "declaration.0.json").write_text("{}", encoding="utf-8")
    (cargos["slot05"] / "bench.json").write_text("{}\n", encoding="utf-8")
    assert (
        fixture.declare("--output", "build-cache=cargo/bench.json", slot="slot05").returncode
        == 0
    )
    assert fixture.collect("slot05").returncode == 0

    cleaned = command(fixture.project, "clean-caches", "--yes", "--format", "json")
    assert cleaned.returncode == 0, cleaned.stdout + cleaned.stderr
    rows = {row["slot"]: row for row in json.loads(cleaned.stdout)["slots"]}
    assert (cargos["slot01"] / "bench.json").is_file()
    assert not target.exists()
    assert rows["slot01"]["action"] == "REMOVED"
    assert any(
        "uncollected declared output(s) build-cache=cargo/bench.json" in item["reason"]
        for item in rows["slot01"]["skipped"]
    )
    for slot in slots[1:]:
        assert not cargos[slot].exists(), slot
        assert rows[slot]["action"] == "REMOVED", rows[slot]


def test_clean_caches_keeps_excluded_held_and_blocked_rows(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fixture = _fixture(tmp_path, cache_globs=["target"])
    for index, slot in enumerate(["slot02", "slot03"], start=2):
        assert (
            create(
                fixture.project, slot=slot, agent=f"codex-{index}", branch=f"codex/{slot}"
            ).returncode
            == 0
        )
    for slot in ("slot01", "slot02", "slot03"):
        cargo = _cargo(fixture, slot)
        (cargo / "bench.json").write_text("{}\n", encoding="utf-8")
        assert (
            fixture.declare("--output", "build-cache=cargo/bench.json", slot=slot).returncode
            == 0
        )
    assert command(fixture.project, "hold", "slot02", "--reason", "retain").returncode == 0
    enumerate_directories = cli._cache_slot_directories

    def vanish(
        config: cli.Config,
        cache_slot: cli.CacheSlot,
        *,
        vcs: cli._GitVcs | None = None,
    ) -> tuple[cli.CacheDirectory, ...]:
        if cache_slot.slot == "slot03":
            raise FileNotFoundError(2, "No such file or directory", "slot03")
        return enumerate_directories(config, cache_slot, vcs=vcs)

    monkeypatch.setattr(cli, "_cache_slot_directories", vanish)
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    result = cli.main(
        [
            "--project-root",
            str(fixture.project),
            "clean-caches",
            "--exclude",
            "slot01",
            "--format",
            "json",
        ]
    )
    captured = capsys.readouterr()
    assert result == 0, captured.err
    rows = {row["slot"]: row for row in json.loads(captured.out)["slots"]}
    assert rows["slot01"]["action"] == "EXCLUDED"
    assert rows["slot02"]["action"] == "HELD"
    assert rows["slot03"]["action"] == "BLOCKED"
    assert rows["slot03"]["cache_error"]


@pytest.mark.parametrize("buck_only", [False, True], ids=["cargo", "buck-only"])
def test_clean_caches_holds_the_outputs_lock_while_deleting(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    buck_only: bool,
) -> None:
    fixture = _fixture(tmp_path, cache_globs=["target"])
    if buck_only:
        # Buck-out bytes alone put the build root in the deletion plan,
        # so the lock can't depend on a cargo tree already being there:
        # one built and declared during the walk would otherwise be
        # deleted by a run that never judged it.
        buck_out = fixture.cache / "buck-out"
        buck_out.mkdir(parents=True)
        (buck_out / "artifact").write_bytes(b"x" * 4096)
        assert not (fixture.cache / "cargo").exists()
    else:
        _cargo(fixture, "slot01")
    record = fixture.output_record()
    record.directory.mkdir(parents=True, exist_ok=True)
    (record.directory / ".lock").touch()
    attempts: list[bool] = []
    remove = cli._remove_build_cache_root

    def probe(root: Path) -> int:
        descriptor = os.open(record.directory / ".lock", os.O_RDWR)
        try:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                attempts.append(True)
            else:
                attempts.append(False)
                fcntl.flock(descriptor, fcntl.LOCK_UN)
        finally:
            os.close(descriptor)
        return remove(root)

    monkeypatch.setattr(cli, "_remove_build_cache_root", probe)
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    result = cli.main(
        [
            "--project-root",
            str(fixture.project),
            "clean-caches",
            "--only",
            "slot01",
            "--format",
            "json",
        ]
    )
    captured = capsys.readouterr()
    assert result == 0, captured.err
    # The same flock declare takes was held, so a first declaration
    # couldn't have landed between the judgement and the deletion.
    assert attempts == [True]
