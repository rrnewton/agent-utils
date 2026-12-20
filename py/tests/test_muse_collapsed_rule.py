from pathlib import Path

from agentctl import client


def test_collapsed_rule() -> None:
    screen = (
        Path(__file__).parents[2]
        / "rs/agentctl/testdata/muse-busy/muse-idle-collapsed-rule.txt"
    ).read_text()
    assert client.muse_verified_process_idle_composer(screen)
    assert client._muse_is_divider("── ctrl+o to expand ─── ")
    working = screen.replace(
        "◆ Worked", "◈ Run sleep — running (8s · esc to interrupt)\n◆ Worked"
    )
    assert client.muse_verified_process_turn_running(working)
    staged = screen.replace(
        "❯ Type @ to search and insert workspace file paths", "❯ owner draft"
    )
    assert client.muse_verified_process_composer(staged)
    assert not client.muse_verified_process_idle_composer(staged)
    for bad in (
        "  ── ctrl+o to expand ───",
        "── ctrl+o to expand more ───",
        "└ ── ctrl+o to expand ───",
        "── other label ───",
    ):
        assert not client._muse_is_divider(bad)
