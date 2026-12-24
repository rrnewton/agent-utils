"""The agentctl differential shards partition its groups exactly once."""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "cross"))

from agentctl_differential import shard_groups  # noqa: E402


def test_three_shards_cover_every_group_exactly_once() -> None:
    full = [name for name, _ in shard_groups(0, 1)]
    sharded = [name for shard in range(3) for name, _ in shard_groups(shard, 3)]
    assert sorted(sharded) == sorted(full)
    assert len(sharded) == len(full) == 39


def test_an_out_of_range_shard_is_refused() -> None:
    try:
        shard_groups(3, 3)
    except ValueError:
        return
    raise AssertionError("shard 3/3 was accepted")


def test_revive_leads_its_shard() -> None:
    # A coordination change breaks the revive group soonest, so it
    # leads the list and shard 0. The shards are independent jobs,
    # so the others start their groups beside it and may finish
    # first; revive doesn't run first in any sense a gate notices.
    assert [name for name, _ in shard_groups(0, 1)][0] == "revive"
    assert [name for name, _ in shard_groups(0, 3)][0] == "revive"
