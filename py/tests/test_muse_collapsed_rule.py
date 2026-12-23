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


_NOTICE = (
    "tbh: cannot read /home/user/.config/muse/settings.json: Permission "
    "denied (os error 13); continuing with optional network features and "
    "plugins disabled; settings changes will not be saved"
)
_FOOTER = "  model · xhigh · /work/project · Launch overrides"


def test_settings_notice_over_the_bottom_rule_is_an_idle_editor() -> None:
    # Muse printed the notice at the cursor of an empty 152-column editor,
    # so it wrapped over the bottom rule and the unwrapped read joined the
    # two rows into one 304-character line. The frame held one rule, read
    # as no composer, and the pane stayed working while its queue waited.
    top = "── ctrl+o to expand " + "─" * 132
    joined = f"❯ {_NOTICE}" + "─" * 115
    assert len(top) == 152 and len(joined) == 304
    idle = f"◆ prior answer\n\n{top}\n{joined}\n{_FOOTER}\n"
    assert client.muse_verified_process_idle_composer(idle)
    assert client.muse_screen_has_composer(idle)
    # A visible read keeps the wrapped rows apart instead of joining them.
    visible = idle.replace(joined, f"{joined[:152]}\n{joined[152:]}")
    assert client.muse_verified_process_idle_composer(visible)
    # A pane wide enough for the notice keeps its bottom rule intact, and
    # the notice still is not a draft.
    wide = f"◆ prior answer\n{'─' * 220}\n❯ {_NOTICE}\n{'─' * 220}\n{_FOOTER}\n"
    assert client.muse_verified_process_idle_composer(wide)
    # A progress row above the same damaged frame is a running turn.
    working = idle.replace(
        "◆ prior answer", "◈ Double checking (1m 5s · esc to interrupt)"
    )
    assert client.muse_verified_process_turn_running(working)
    assert not client.muse_verified_process_idle_composer(working)


def test_settings_notice_near_misses_fail_closed() -> None:
    top = "── ctrl+o to expand " + "─" * 132
    joined = f"❯ {_NOTICE}" + "─" * 115
    idle = f"◆ prior answer\n\n{top}\n{joined}\n{_FOOTER}\n"
    for bad in (
        # A draft in front of the notice, other wording, another file,
        # text after the notice, and a frame with no footer authority.
        idle.replace("❯ tbh:", "❯ please review tbh:"),
        idle.replace("Permission denied (os error 13)", "No such file (os error 2)"),
        idle.replace("/muse/settings.json", "/muse/other.json"),
        idle.replace("will not be saved", "will not be saved today"),
        idle.replace(_FOOTER, "  not a footer"),
        idle.replace(_FOOTER, f"{_FOOTER}\n{_FOOTER}"),
        # The notice quoted in a transcript above a real draft: the real
        # editor below it is the frame, and its draft stays staged.
        idle + f"{'─' * 152}\n❯ owner draft\n{'─' * 152}\n{_FOOTER}\n",
    ):
        assert not client.muse_verified_process_idle_composer(bad), bad
