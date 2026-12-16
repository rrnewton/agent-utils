"""Declared outputs measured into the profile row (#3114 distributed-dag-partitioning).

The Rust tests in ``rs/dagrun/src/data.rs`` pin the same cells, and the cross
differential runs one graph through both editions, because the point of the
contract is that the edition doesn't change the history.
"""

from __future__ import annotations

import os
import time
from pathlib import Path

import pytest

from dagrun import DataItem
from dagrun.data import B3SUM_TIMEOUT_S, MAX_OUTPUT_ENTRIES, _measure_outputs
from dagrun.io import DagJsonError, dag_from_json, dag_to_json
from dagrun.model import Step


def _step(*outputs: tuple[str, str]) -> Step:
    return Step(
        "g", "j", "", "true", outputs=[DataItem(name, path) for name, path in outputs]
    )


def _measure(
    step: Step,
    root: Path,
    *,
    b3sum: str | None = None,
    max_entries: int = MAX_OUTPUT_ENTRIES,
    hash_timeout_s: float = B3SUM_TIMEOUT_S,
) -> str:
    return _measure_outputs(
        step, root, b3sum=b3sum, max_entries=max_entries, hash_timeout_s=hash_timeout_s
    )


def test_directory_symlinks_never_escape_or_cycle(tmp_path: Path) -> None:
    root = tmp_path / "root"
    (root / "out" / "sub").mkdir(parents=True)
    (root / "out" / "own").write_bytes(b"x" * 10)
    (root / "inside").write_bytes(b"y" * 7)
    (tmp_path / "secret").write_bytes(b"z" * 999)
    (root / "out" / "file-in").symlink_to("../inside")
    (root / "out" / "file-out").symlink_to("../../secret")
    (root / "out" / "dir-out").symlink_to("../..")
    (root / "out" / "sub" / "cycle").symlink_to("..")
    (root / "out" / "sub" / "loop").symlink_to("cycle")
    (root / "out" / "broken").symlink_to("nowhere")

    # Own file plus the contained file link. The secret never lands, and the
    # cycle back to the output itself cannot branch.
    assert _measure(_step(("héllo", "out")), root) == (
        '[{"blake3":null,"bytes":17,"name":"héllo"}]'
    )


def test_missing_root_empty_and_escapes_drop_out_but_an_empty_directory_is_zero(
    tmp_path: Path,
) -> None:
    root = tmp_path / "root"
    (root / "empty").mkdir(parents=True)
    (tmp_path / "secret").write_bytes(b"z" * 5)
    (root / "link-out").symlink_to("../secret")
    step = _step(
        ("missing", "missing"),
        ("root", "."),
        ("root-again", "empty/.."),
        ("blank", ""),
        ("escape", "../secret"),
        ("link", "link-out"),
        ("empty", "empty"),
    )
    assert _measure(step, root) == '[{"blake3":null,"bytes":0,"name":"empty"}]'
    assert _measure(_step(("missing", "missing")), root) == ""


def test_an_unreadable_or_over_cap_tree_drops_whole_instead_of_undercounting(
    tmp_path: Path,
) -> None:
    root = tmp_path / "root"
    (root / "out" / "locked").mkdir(parents=True)
    (root / "out" / "own").write_bytes(b"x" * 3)
    (root / "out" / "locked" / "hidden").write_bytes(b"y" * 5)

    assert _measure(_step(("out", "out")), root, max_entries=2) == ""
    if os.geteuid() != 0:
        (root / "out" / "locked").chmod(0o000)
        try:
            assert _measure(_step(("out", "out")), root) == ""
        finally:
            (root / "out" / "locked").chmod(0o700)


def test_hashing_needs_a_timed_zero_exit_and_a_real_digest(tmp_path: Path) -> None:
    root = tmp_path / "root"
    root.mkdir()
    (root / "bin").write_bytes(b"x" * 123)
    digest = "a" * 64

    def program(name: str, body: str) -> str:
        path = tmp_path / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o700)
        return str(path)

    def hashed(b3sum: str, timeout: float = B3SUM_TIMEOUT_S) -> str:
        return _measure(_step(("bin", "bin")), root, b3sum=b3sum, hash_timeout_s=timeout)

    assert hashed(program("good", f"printf '%s\\n' {digest}")) == (
        f'[{{"blake3":"{digest}","bytes":123,"name":"bin"}}]'
    )
    unhashed = '[{"blake3":null,"bytes":123,"name":"bin"}]'
    assert hashed(program("failing", f"printf '%s\\n' {digest}; exit 3")) == unhashed
    assert hashed(program("garbage", "printf 'not-a-digest\\n'")) == unhashed
    started = time.monotonic()
    assert hashed(program("slow", "sleep 10"), timeout=0.05) == unhashed
    assert time.monotonic() - started < 5
    assert hashed(str(tmp_path / "no-such-b3sum")) == unhashed


def test_loader_refuses_empty_names_and_paths_and_round_trips_the_rest() -> None:
    for document, message in (
        ('{"name":"","path":"b"}', "outputs[0].name: must be non-empty"),
        ('{"name":"b","path":""}', "outputs[0].path: must be non-empty"),
        ('{"name":"b","path":"b","expected_bytes":0}', "expected_bytes: must be positive"),
    ):
        with pytest.raises(DagJsonError, match=message.replace("[", r"\[").replace("]", r"\]")):
            dag_from_json(
                '{"steps":[{"group":"g","job":"j","cmd":"true","outputs":['
                + document
                + "]}]}"
            )
    cfg = dag_from_json(
        '{"steps":[{"group":"g","job":"j","cmd":"true",'
        '"inputs":[{"name":"src","path":"src","producer":"g.a"}],'
        '"outputs":[{"name":"b","path":"b","expected_bytes":5}]}]}'
    )
    again = dag_from_json(dag_to_json(cfg))
    assert again.steps[0].outputs[0].expected_bytes == 5
    assert again.steps[0].inputs[0].producer == "g.a"
