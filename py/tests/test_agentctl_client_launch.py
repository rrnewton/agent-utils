"""Exact Herdr allocation commands used by first-class agentctl launches."""
from __future__ import annotations

import errno
import io
import json
import os
import select
import shutil
import shlex
import signal
import subprocess
import sys
import time
from collections.abc import Sequence
from dataclasses import replace
from pathlib import Path

import agentctl.client as client_module
from agentctl.client import (
    AgentEntry, AgentIdentity, AgentPaneInfo, CustomProcessIdentity, Pane,
    HerdrClient,
    ProcessInfo,
    muse_auto_review_idle_composer,
    muse_hooks_trust_count,
    muse_hooks_trust_dialog,
    muse_hooks_trust_prompt,
    muse_idle_composer,
    muse_prompt_in_composer,
    muse_prompt_in_transcript,
    muse_prompt_is_exact_composer,
    muse_prompt_transcript_count,
    muse_startup_metadata,
    muse_trust_prompt,
    muse_verified_process_composer,
    muse_verified_process_goal_paused,
    muse_verified_process_idle_composer,
    muse_verified_process_paste_in_composer,
    muse_verified_process_paste_is_exact_composer,
    muse_verified_process_prompt_in_composer,
    muse_verified_process_prompt_is_exact_composer,
    muse_verified_process_prompt_transcript_count,
    muse_verified_process_turn_running,
)
from agentctl.errors import HerdrUnavailable, launch_failure_class
from agentctl.procstat import ProcessStat, parse_process_stat
import pytest


def _start_waiting_copy(executable: Path) -> subprocess.Popen[bytes]:
    """Run a copy of the shell, under any file name, until it is killed.

    A copy of ``sleep`` does not do: on Ubuntu 26.04 one program holds every such tool and
    refuses a file name it does not know (#700).
    """
    return subprocess.Popen(
        [str(executable), "-c", "read _"], stdin=subprocess.PIPE, start_new_session=True)


class Runner:
    def __init__(self, response: dict[str, object]) -> None:
        self.response = response
        self.calls: list[list[str]] = []

    def __call__(self, command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        self.calls.append(list(command))
        return subprocess.CompletedProcess(
            command, 0, json.dumps({"result": self.response}), ""
        )


@pytest.mark.parametrize(
    ("descriptor", "limit", "label"),
    [
        (1, client_module._CONTROL_STDOUT_BYTES, "stdout"),
        (2, client_module._CONTROL_STDERR_BYTES, "stderr"),
    ],
)
def test_control_capture_refuses_output_above_each_byte_bound(
    descriptor: int, limit: int, label: str,
) -> None:
    command = [
        sys.executable,
        "-c",
        (
            "import os\n"
            f"remaining = {limit} + 1\n"
            "chunk = b'x' * 65536\n"
            "while remaining:\n"
            f"    written = os.write({descriptor}, chunk[:min(remaining, len(chunk))])\n"
            "    remaining -= written\n"
        ),
    ]
    with pytest.raises(OSError, match=f"control {label} exceeds {limit} bytes"):
        client_module._bounded_control_command(command, timeout=10)


_ENVIRONMENT = (
    "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
    "LITERAL=a b=$(unexpanded)=tail",
)


def test_workspace_creation_passes_literal_environment_before_launch() -> None:
    runner = Runner({
        "workspace": {"workspace_id": "w1"},
        "tab": {"tab_id": "t1"},
        "root_pane": {"pane_id": "p1"},
    })
    client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
    assert client.create_workspace(
        label="subagents", cwd="/work/project", environment=_ENVIRONMENT
    ) == ("w1", "t1", "p1")
    assert runner.calls == [[
        "fixture-herdr", "workspace", "create", "--label", "subagents",
        "--cwd", "/work/project", "--env", _ENVIRONMENT[0],
        "--env", _ENVIRONMENT[1], "--no-focus",
    ]]


class _GoneEntryRunner:
    """Dispatch agent get vs pane process-info answers (#2662)."""

    def __init__(
        self, agent: dict[str, object], process: subprocess.CompletedProcess[str],
    ) -> None:
        self.agent = agent
        self.process = process
        self.calls: list[list[str]] = []

    def __call__(self, command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        self.calls.append(list(command))
        if list(command[1:3]) == ["agent", "get"]:
            return subprocess.CompletedProcess(
                command, 0, json.dumps({"result": {"agent": self.agent}}), "",
            )
        return self.process


def test_agent_entry_gone_needs_zero_counters_and_a_missing_process() -> None:
    # #2662: the real Herdr answers behind the gone-entry proof.
    missing = subprocess.CompletedProcess(
        [], 1, "", '{"error": {"code": "pane_not_found", "message": "pane not found"}}')
    live = subprocess.CompletedProcess(
        [], 0, json.dumps({"result": {"process_info": {"pane_id": "w1:p1"}}}), "")
    other = subprocess.CompletedProcess(
        [], 1, "", '{"error": {"code": "server_unavailable", "message": "down"}}')
    base: dict[str, object] = {
        "name": "worker", "pane_id": "w1:p1", "revision": 0, "state_change_seq": 0,
    }

    def client(
        agent: dict[str, object], process: subprocess.CompletedProcess[str],
    ) -> HerdrClient:
        return HerdrClient(herdr_bin="fixture-herdr", run=_GoneEntryRunner(agent, process))

    assert client(base, missing).agent_entry("worker") == AgentEntry("w1:p1", 0, 0)
    assert client(base, missing).pane_process_missing("w1:p1") is True
    assert client(base, missing).agent_entry_gone("worker", "w1:p1") is True
    assert client(base, live).agent_entry_gone("worker", "w1:p1") is False
    assert client({**base, "revision": 1}, missing).agent_entry_gone("worker", "w1:p1") is False
    assert client({**base, "state_change_seq": 2}, missing).agent_entry_gone("worker", "w1:p1") is False
    assert client({**base, "pane_id": "w1:other"}, missing).agent_entry_gone("worker", "w1:p1") is False
    assert client(base, other).pane_process_missing("w1:p1") is False
    assert client(base, other).agent_entry_gone("worker", "w1:p1") is False
    with pytest.raises(HerdrUnavailable):
        client({"name": "worker", "pane_id": "w1:p1"}, missing).agent_entry("worker")
    with pytest.raises(HerdrUnavailable):
        client({**base, "name": "other"}, missing).agent_entry("worker")


def test_tab_creation_passes_literal_environment_before_launch() -> None:
    runner = Runner({
        "tab": {"tab_id": "t1"},
        "root_pane": {"pane_id": "p1", "tab_id": "t1", "workspace_id": "w1"},
    })
    client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
    assert client.create_tab_with_pane(
        workspace_id="w1", label="worker", cwd="/work/project",
        environment=_ENVIRONMENT,
    ) == ("t1", "p1")
    assert runner.calls == [[
        "fixture-herdr", "tab", "create", "--workspace", "w1",
        "--label", "worker", "--cwd", "/work/project",
        "--env", _ENVIRONMENT[0], "--env", _ENVIRONMENT[1], "--no-focus",
    ]]


def test_pane_move_captures_reassigned_identity_and_exact_destination() -> None:
    runner = Runner({
        "move_result": {
            "changed": True,
            "previous_pane_id": "w1:p1",
            "pane": {
                "pane_id": "w2:p2", "tab_id": "w2:t2", "workspace_id": "w2",
            },
        },
    })
    client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
    assert client.move_pane_to_new_tab(
        "w1:p1", workspace_id="w2", tab_label="worker",
    ) == Pane("w2:p2", "w2:t2", "w2")
    assert runner.calls == [[
        "fixture-herdr", "pane", "move", "w1:p1", "--new-tab",
        "--workspace", "w2", "--label", "worker", "--no-focus",
    ]]


def test_pane_move_refuses_response_for_different_destination() -> None:
    runner = Runner({
        "move_result": {
            "changed": True,
            "previous_pane_id": "w1:p1",
            "pane": {
                "pane_id": "w3:p2", "tab_id": "w3:t2", "workspace_id": "w3",
            },
        },
    })
    client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
    with pytest.raises(HerdrUnavailable, match="expected 'w2'"):
        client.move_pane_to_new_tab(
            "w1:p1", workspace_id="w2", tab_label="worker",
        )


@pytest.mark.parametrize(
    ("changed", "previous", "message"),
    ((False, "w1:p1", "no move occurred"),
     (True, "wrong", "previous pane identity")),
)
def test_pane_move_refuses_incomplete_transition_proof(
    changed: bool, previous: str, message: str,
) -> None:
    runner = Runner({
        "move_result": {
            "changed": changed,
            "previous_pane_id": previous,
            "pane": {
                "pane_id": "w2:p2", "tab_id": "w2:t2", "workspace_id": "w2",
            },
        },
    })
    client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
    with pytest.raises(HerdrUnavailable, match=message):
        client.move_pane_to_new_tab(
            "w1:p1", workspace_id="w2", tab_label="worker",
        )


def _custom_runner(
    screen: str, *, observed_executable: str | None = None,
) -> tuple[HerdrClient, list[list[str]]]:
    calls: list[list[str]] = []
    executable = os.path.realpath("/bin/true")
    observed = observed_executable or executable

    def run(command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        argv = list(command)
        calls.append(argv)
        if argv[1:3] == ["pane", "process-info"]:
            output = {"result": {"process_info": {
                "pane_id": "p1", "shell_pid": 10, "foreground_process_group_id": 11,
                "foreground_processes": [{
                    "pid": 2_147_483_647, "name": "true", "cmdline": f"{observed} literal",
                    "argv": [observed, "literal"], "executable": observed,
                }],
            }}}
            return subprocess.CompletedProcess(argv, 0, json.dumps(output), "")
        if argv[1:3] == ["pane", "read"]:
            return subprocess.CompletedProcess(argv, 0, screen, "")
        if argv[1:3] == ["pane", "get"]:
            output = {"result": {"pane": {
                "pane_id": "p1", "workspace_id": "w1", "cwd": "/work/project",
                "agent": "muse", "agent_status": "idle", "agent_session": None,
            }}}
            return subprocess.CompletedProcess(argv, 0, json.dumps(output), "")
        return subprocess.CompletedProcess(argv, 0, "", "")

    client = HerdrClient(herdr_bin="fixture-herdr", run=run)
    client._harness_executable = lambda _kind: executable  # type: ignore[assignment]
    return client, calls


def test_custom_muse_launch_uses_literal_shell_quoting_and_exact_pane_report() -> None:
    screen = (
        "Muse Code 1.3.0\n\n"
        "reasoning effort ultra is not available (gate ultra_reasoning_effort is closed); using xhigh\n"
        "────────────────\n❯\n────────────────\n"
        "watermelon-preview · xhigh · /work/project · Auto-review\n"
    )
    client, calls = _custom_runner(screen)
    arguments = ("--reasoning-effort", "ultra", 'literal $(unexpanded) "quotes"')
    client.start_pane_agent("worker", "muse", "p1", arguments, timeout=1)
    assert muse_startup_metadata(screen) == (
        "reasoning effort ultra is not available (gate ultra_reasoning_effort is closed); using xhigh",
        "xhigh",
    )
    pane_run = next(call for call in calls if call[1:3] == ["pane", "run"])
    assert shlex.split(pane_run[4]) == [os.path.realpath("/bin/true"), *arguments]
    report = next(call for call in calls if call[1:3] == ["pane", "report-agent"])
    assert report[3:] == [
        "p1", "--source", "agentctl", "--agent", "muse", "--state", "idle",
        "--message", "agentctl custom harness",
    ]


def test_current_muse_yolo_footer_is_an_idle_composer() -> None:
    screen = (
        "Muse Code at Meta (https://fb.workplace.com/groups/27315719428107177)\n"
        "Using AI Gateway (Meta Model API upstream)\n\n"
        "  Muse Code 1.4.0\n\n"
        "────────────────\n❯\n"
        "────────────────\n"
        "  kiki_gb300_mxfp8_6p2_840_nwr · xhigh · /work/project · YOLO\n"
    )
    assert client_module.muse_idle_composer(screen)
    assert not muse_auto_review_idle_composer(
        screen.replace("Using AI Gateway", "Auto-review was previously enabled")
    )
    ambiguous = screen.replace(
        "  kiki_gb300_mxfp8_6p2_840_nwr · xhigh · /work/project · YOLO\n",
        "  kiki · xhigh · /work/project · Auto-review\n"
        "  kiki_gb300_mxfp8_6p2_840_nwr · xhigh · /work/project · YOLO\n",
    )
    assert not client_module.muse_idle_composer(ambiguous)
    assert not muse_auto_review_idle_composer(ambiguous)
    choice = screen.replace("❯\n", "❯ Yes, continue\n  No, exit\n")
    assert not client_module.muse_idle_composer(choice)


def test_muse_placeholder_hint_tables_agree() -> None:
    # #1773: one versioned hint set; the Python table must equal the Rust
    # `MUSE_PROMPT_HINTS` const, so a Muse hint change updates both.
    import re

    rust = (
        Path(__file__).resolve().parents[2]
        / "rs/agentctl/src/client/muse_editor.rs"
    ).read_text(encoding="utf-8")
    block = rust.split("MUSE_PROMPT_HINTS", 1)[1].split("];", 1)[0]
    rust_hints = re.findall(r'"((?:[^"\\]|\\.)*)"', block)
    assert rust_hints == list(client_module._MUSE_PROMPT_HINTS)
    assert len(rust_hints) == 24


def test_a_muse_placeholder_hint_is_an_empty_editor() -> None:
    # #1773: a dim ghost hint in an empty composer is not a draft.
    divider = "─" * 40
    footer = "m · xhigh · /w · YOLO\n"

    def frame(editor: str, transcript: str = "◆ prior answer") -> str:
        return f"{transcript}\n{divider}\n{editor}\n{divider}\n{footer}"

    for hint in (
        "Ask to monitor a running build or log and get pinged on changes",
        "Tab queues or steers while a run is active",
    ):
        screen = frame(f"❯ {hint}")
        assert muse_verified_process_idle_composer(screen), hint
        assert client_module._muse_editor_is_hint(f"❯ {hint}"), hint
        busy = frame(
            f"❯ {hint}",
            transcript="◇ Thinking (3s · esc to interrupt)\n◆ Backgrounded · Run build · 12s",
        )
        assert not muse_verified_process_idle_composer(busy), hint
    # Narrow panes wrap or cut a long hint; both read empty, unknown text does not.
    long_hint = "Ask to monitor a running build or log and get pinged on changes"
    for width in (40, 60):
        rule = "─" * width

        def narrow(editor: str) -> str:
            return f"◆ prior answer\n{rule}\n{editor}\n{rule}\n{footer}"

        wrapped = narrow("\n".join(
            (f"❯ {long_hint}")[i:i + width]
            for i in range(0, len(f"❯ {long_hint}"), width)
        ))
        assert muse_verified_process_idle_composer(wrapped), (width, wrapped)
        cut = narrow((f"❯ {long_hint}")[:width])
        assert muse_verified_process_idle_composer(cut), (width, cut)
        assert not muse_verified_process_idle_composer(
            narrow("❯ an unknown draft that fills this row!!"[:width])
        )
    assert muse_verified_process_idle_composer(
        frame("❯ Ask to monitor a running build or log and get pinged…")
    )
    assert not muse_verified_process_idle_composer(frame("❯ /goal pins a ses"))
    assert not muse_verified_process_idle_composer(frame("❯ please review my change"))
    assert not muse_verified_process_idle_composer(
        frame("❯ Ask to monitor a running build or log and get pinged on changes please")
    )
    assert not muse_verified_process_idle_composer(
        frame("❯ [Pasted Content 1700 chars]")
    )


def test_word_wrapped_hints_on_narrow_panes_read_empty() -> None:
    # #1902: every hint word-clipped to its first row on a narrow pane reads
    # empty; the same opening words mid-row in a wide pane stay a draft.
    footer = "m · xhigh · /w · YOLO"
    for width in (30, 42, 80):
        rule = "─" * width

        def frame(editor: str) -> str:
            return f"◆ prior answer\n{rule}\n{editor}\n{rule}\n{footer}"

        presented = 0
        for hint in client_module._MUSE_PROMPT_HINTS:
            prefix = ""
            for word in hint.split(" "):
                nxt = word if not prefix else f"{prefix} {word}"
                if 2 + len(nxt) > width - 2:
                    break
                prefix = nxt
            if len(prefix) < 20:
                continue
            presented += 1
            assert muse_verified_process_idle_composer(frame(f"❯ {prefix}")), (width, hint)
        assert presented > 0, width
    rule = "─" * 42
    live = f"◆ prior answer\n{rule}\n❯ Paste an image with Ctrl+V — file\n{rule}\n{footer}"
    assert muse_verified_process_idle_composer(live)
    wide = "─" * 141
    draft = f"◆ prior answer\n{wide}\n❯ Paste an image with Ctrl+V — file\n{wide}\n{footer}"
    assert not muse_verified_process_idle_composer(draft)


def test_the_image_paste_hint_is_not_a_staged_draft() -> None:
    # #3412: Muse's clipboard-less image-paste ghost wasn't listed, and
    # the plain status read held a finished 152-column pane staged with prompts
    # queued behind text nobody typed. The frame itself is intact — a
    # decorated top rule, the bottom rule and one footer — so no repair
    # or redraw belongs here; the versioned table is what was stale.
    hint = "Paste an image file path or URL into the prompt"
    top = "── ctrl+o to expand " + "─" * 132
    footer = "  model · xhigh · /work/project · Launch overrides\n"
    assert len(top) == 152

    def frame(editor: str, transcript: str = "◆ prior answer") -> str:
        return f"{transcript}\n{top}\n{editor}\n{'─' * 152}\n{footer}"

    screen = frame(f"❯ {hint}")
    assert muse_verified_process_idle_composer(screen)
    assert not client_module.muse_frame_needs_repair(screen)
    assert client_module.is_muse_placeholder_hint(hint)
    assert client_module.is_muse_hint_text(hint)
    # The Ctrl+V wording stays known too: one Muse chooses between
    # the sentences by clipboard availability, so this isn't a swap.
    assert muse_verified_process_idle_composer(
        frame("❯ Paste an image with Ctrl+V — file paths and URLs work too")
    )
    # A progress row above the same ghost is a running turn, never idle.
    working = frame(
        f"❯ {hint}", transcript="◇ Thinking (3s · esc to interrupt)"
    )
    assert muse_verified_process_turn_running(working)
    assert not muse_verified_process_idle_composer(working)
    # Real text around the ghost's words stays a draft, as does a
    # person stopping after its opening words in a wide pane.
    for draft in (
        f"{hint} please",
        f"please {hint}",
        "Paste an image file path or URL into the prompts",
        "Paste an image file path",
        "owner draft",
        "[Pasted Content 1700 chars]",
    ):
        staged = frame(f"❯ {draft}")
        assert muse_verified_process_composer(staged), draft
        assert not muse_verified_process_idle_composer(staged), draft
        assert not client_module.is_muse_hint_text(draft), draft


def test_every_muse_hint_and_a_long_bare_prefix_read_empty() -> None:
    # #1888: every ghost in the versioned table reads empty, and a hint
    # captured mid-draw (a long bare prefix, no edge, no ellipsis) too.
    divider = "─" * 141
    footer = "m · xhigh · /w · YOLO"

    def frame(editor: str) -> str:
        return f"◆ prior answer\n{divider}\n{editor}\n{divider}\n{footer}"

    for hint in client_module._MUSE_PROMPT_HINTS:
        assert muse_verified_process_idle_composer(frame(f"❯ {hint}")), hint
    long_hint = "Ask to monitor a running build or log and get pinged on changes"
    assert muse_verified_process_idle_composer(frame(f"❯ {long_hint[:44]}"))
    # A shorter prefix of the same hint still fails closed as a draft.
    assert not muse_verified_process_idle_composer(frame(f"❯ {long_hint[:30]}"))


def test_a_paste_muse_wraps_inside_a_word_or_a_path_is_still_the_exact_editor() -> None:
    # Muse 1.4.14 wraps a long line at any character, inside a word or a path (#505
    # agentctl-muse-followup; rs/agentctl/testdata/muse-busy/muse-wrapped-draft.txt), so a
    # proof that joined rows only with a space never saw such a paste staged.
    def frame(editor: str) -> str:
        return ("────────────────\n" + editor + "\n────────────────\n"
                "  watermelon-full-preview · xhigh · /work/project · Launch overrides\n")
    token = "token-" + "abcdefghij" * 3 + " END"
    assert muse_verified_process_paste_is_exact_composer(
        frame("❯ token-abcdefghijabcde\n  fghijabcdefghij END"), token)
    assert muse_verified_process_paste_is_exact_composer(
        frame("❯ break/at/odd/\n  places"), "break/at/odd/places")
    assert muse_verified_process_paste_is_exact_composer(
        frame("❯ keep the self-\n  contained proof"), "keep the self-contained proof")
    assert not muse_verified_process_paste_is_exact_composer(
        frame("❯ break/at/odd/\n  places"), "break/at/odd/placez")


def test_the_issue_1323_wrapped_notice_is_the_exact_editor_and_a_submitted_copy_is_not() -> None:
    # #1323 muse-drawn-prompt-missed: the notice as Muse drew it — wrapped long lines,
    # `❯` on the first row, a two-space continuation indent, the status footer below.
    rule = "─" * 160
    footer = "  watermelon-full-preview · xhigh · /work/project · Launch overrides\n"
    prompt = (
        "[from coordinator via agentctl · reply: agentctl send coordinator]\n"
        "coordinator -> all lanes on this host: the data disk is low and another "
        "team's builds are frozen. Until further notice:\n"
        "(1) Run at most ONE local validate or build at a time per lane, and never "
        "in parallel nested worktrees.\n"
        "(2) As soon as a validate or gate finishes (never mid-validate), delete the "
        "regenerable build output it left in your slot or nested worktrees: cargo "
        "target/ dirs (rs/target, vibe-talk/target, etc.) and page build trees. If "
        "your next validate would rebuild them anyway, you may keep the ones in "
        "your MAIN slot checkout, but delete extra nested-worktree copies.\n"
        "No reply needed; just do it at your next safe point."
    )
    drawn = (
        "◆ prior answer\n" + rule + "\n"
        "❯ [from coordinator via agentctl · reply: agentctl send coordinator]\n"
        "  coordinator -> all lanes on this host: the data disk is low and another "
        "team's builds are frozen. Until further notice:\n"
        "  (1) Run at most ONE local validate or build at a time per lane, and never "
        "in parallel nested worktrees.\n"
        "  (2) As soon as a validate or gate finishes (never mid-validate), delete the "
        "regenerable build output it left in your slot or nested worktrees: cargo target/\n"
        "  dirs (rs/target, vibe-talk/target, etc.) and page build trees. If your next "
        "validate would rebuild them anyway, you may keep the ones in your MAIN slot\n"
        "  checkout, but delete extra nested-worktree copies.\n"
        "  No reply needed; just do it at your next safe point.\n"
        + rule + "\n" + footer
    )
    assert muse_verified_process_paste_is_exact_composer(drawn, prompt)
    assert client_module.muse_verified_process_paste_in_composer(drawn, prompt)
    # A really empty editor holds none of it: the late_paste refusal stands.
    empty = "◆ prior answer\n" + rule + "\n❯\n" + rule + "\n" + footer
    assert not client_module.muse_verified_process_paste_in_composer(empty, prompt)
    # The same prompt submitted — a user turn above an empty editor — is not a draft
    # in the editor, and the pane does not read staged.
    submitted = drawn.replace(
        "◆ prior answer\n" + rule + "\n❯ ", "❯ ", 1,
    ).replace(
        "\n" + rule + "\n" + footer,
        "\n\n◆ Noted. Standing by.\n\n" + rule + "\n❯\n" + rule + "\n" + footer,
        1,
    )
    assert not client_module.muse_verified_process_paste_in_composer(submitted, prompt)
    assert client_module.muse_verified_process_prompt_transcript_count(submitted, prompt) == 1


def test_a_bare_slash_command_under_its_open_menu_is_the_staged_paste() -> None:
    # Measured live on Muse 1.4.16 (#1136 raw-message-bridge): a pasted bare slash
    # command opens the command menu under the editor line, so the editor is the
    # command plus its menu rows, never the command alone; Enter runs the menu's
    # first row. Only that shape, with the typed command as the first row, is staged.
    def frame(editor: str) -> str:
        return ("─" * 40 + "\n" + editor + "\n" + "─" * 40 + "\n"
                "m · xhigh · /w · YOLO\n")
    assert muse_verified_process_paste_is_exact_composer(
        frame("❯ /help\n  /help  Show help"), "/help")
    # The command alone (menu already closed) is still the literal paste.
    assert muse_verified_process_paste_is_exact_composer(
        frame("❯ /help"), "/help")
    # A mere prefix names no command: Enter would run the highlighted row, not this.
    assert not muse_verified_process_paste_is_exact_composer(
        frame("❯ /h\n  /help  Show help"), "/h")
    # The typed command must be the menu's first row, the one Enter runs.
    assert not muse_verified_process_paste_is_exact_composer(
        frame("❯ /help\n  /history  Show history\n  /help  Show help"), "/help")
    # A command with arguments is not staged by its menu.
    assert not muse_verified_process_paste_is_exact_composer(
        frame("❯ /goal clear\n  /goal  Set the goal"), "/goal clear")
    # Ordinary text over slash-led rows is not a command.
    assert not muse_verified_process_paste_is_exact_composer(
        frame("❯ hello\n  /help  Show help"), "hello")
    # A menu row that does not open with a slash is not the command menu.
    assert not muse_verified_process_paste_is_exact_composer(
        frame("❯ /model\n  watermelon-full-preview"), "/model")


def test_resumed_headerless_frame_with_startup_warnings_is_idle() -> None:
    # #946: a resumed Muse scrolls its header off screen and prints the
    # abnormal-end and effort-fallback warnings; the pinned-process proof
    # must still read the idle composer, including when a benign startup
    # line lands in the footer region.
    screen = (
        "◆ prior answer\n"
        "warning: the previous run of this session ended abnormally around "
        "2026-11-06 10:09 UTC-08:00 (no clean shutdown was recorded). It was resumed\n"
        "cleanly.\n"
        "reasoning effort ultra is not available (gate ultra_reasoning_effort is "
        "closed); using xhigh\n"
        "────────────────\n❯\n"
        "────────────────\n"
        "  watermelon-full-preview · xhigh · /work/project · YOLO\n"
        "Skills: 82 loaded · 1 warning · 3 details hidden (ctrl+o to expand)\n"
    )
    assert not client_module.muse_idle_composer(screen)
    assert muse_verified_process_idle_composer(screen)
    busy = screen.replace(
        "◆ prior answer\n", "◆ prior answer\n◇ Thinking (3s · esc to interrupt)\n")
    assert not muse_verified_process_idle_composer(busy)
    assert not muse_verified_process_idle_composer(screen.replace("❯\n", "❯ draft\n"))
    doubled = screen.replace(
        "Skills: 82 loaded",
        "other · xhigh · /work/project · YOLO\nSkills: 82 loaded")
    assert not muse_verified_process_idle_composer(doubled)


def test_muse_launch_overrides_footer_is_an_idle_composer() -> None:
    # Captured 2026-10-19 from a live Muse launched with extra harness
    # arguments (--approval-mode never among them): the footer reports
    # Launch overrides, and this frame timed out start as launch_failed
    # (#382 muse-approval-never-ready).
    screen = (
        "Muse Code 1.4.0\n"
        "◆ prior answer\n\n"
        "────────────────\n❯\n"
        "────────────────\n"
        "  watermelon-full-preview · xhigh · /work/project · Launch overrides\n"
    )
    assert client_module.muse_idle_composer(screen)
    assert muse_verified_process_idle_composer(screen)
    assert not muse_auto_review_idle_composer(screen)
    ambiguous = screen.replace(
        "Launch overrides\n",
        "Launch overrides\n  kiki · xhigh · /work/project · YOLO\n",
    )
    assert not client_module.muse_idle_composer(ambiguous)
    choice = screen.replace("❯\n", "❯ Yes, continue\n  No, exit\n")
    assert not client_module.muse_idle_composer(choice)


def test_squeezed_narrow_footer_is_a_muse_composer() -> None:
    # Captured live from Muse 1.4.25 at the 42-column pane width the lanes
    # use (#1995 agentctl-muse-working-delivery): Muse squeezes its footer
    # to the truncated model and one tail field, dropping effort and dir.
    rule = "─" * 42
    footer = "  watermelon-full-prev… · Launch overrides"
    idle = (
        "  Muse Code 1.4.25\n\n  Skills: 83 loaded · 1 warning · 3\n"
        f"  details hidden (ctrl+o to expand)\n\n{rule}\n❯\n{rule}\n{footer}\n"
    )
    assert client_module._muse_status_mode(footer) == "Launch overrides"
    assert client_module.muse_idle_composer(idle)
    assert muse_verified_process_idle_composer(idle)
    # At 30 columns the surviving tail field is the effort instead.
    assert client_module._muse_status_mode("  watermelon-full-pre… · xhigh") == "xhigh"
    # Unlike frames still refuse: no truncation mark, or one field only.
    assert client_module._muse_status_mode("  model · xhigh") is None
    assert client_module._muse_status_mode("  watermelon-full-p…") is None
    assert not muse_verified_process_idle_composer(
        idle.replace("watermelon-full-prev…", "watermelon-full-preview")
    )


_MUSE_FRAMES = Path(__file__).resolve().parents[2] / "rs/agentctl/testdata/muse-frames.json"


def _captured_muse() -> tuple[dict[str, str], dict[str, str]]:
    """The captured frames of rs/agentctl/testdata/muse-frames.json and the exact texts pasted."""
    corpus = json.loads(_MUSE_FRAMES.read_text(encoding="utf-8"))
    return corpus["frames"], corpus["briefs"]


def test_captured_launch_overrides_frames_carry_the_delivery_proofs() -> None:
    # Muse 1.4.12 launched with --trust-workspace --approval-mode never (#395
    # muse-launch-overrides-input): an empty editor, then a 3214-character brief that Muse
    # collapses to a placeholder, then the submitted turn.
    frames, briefs = _captured_muse()
    brief = briefs["long"]
    idle = frames["launch-overrides-idle"]
    assert client_module.muse_idle_composer(idle)
    assert muse_verified_process_idle_composer(idle)
    assert not muse_auto_review_idle_composer(idle)
    # The same editor under the Auto-review footer.
    auto_review = idle.replace("· Launch overrides", "· Auto-review")
    assert muse_auto_review_idle_composer(auto_review)
    assert muse_verified_process_idle_composer(auto_review)

    staged = frames["launch-overrides-placeholder"]
    assert "[Pasted Content 3214 chars]" in staged
    assert client_module._muse_paste_length(brief) == 3214
    # Muse counts a tab as 4 and drops other C0 controls and DEL (#1085
    # muse-send-staged-unsubmitted), as the Rust edition does.
    body = "x" * 1700
    for text, shown in [
        ("\t" + body, 1704),
        ("a\tb\t" + body, 1710),
        (body + "\r\nq", 1702),
        (body + "\rq", 1702),
        (body + "\x0cq", 1701),
        (body + "\x07q", 1701),
        (body + "\x7fq", 1701),
    ]:
        assert client_module._muse_paste_length(text) == shown
    assert muse_verified_process_paste_is_exact_composer(staged, brief)
    assert muse_verified_process_paste_in_composer(staged, brief)
    # The literal-text proofs cannot see a collapsed paste.
    assert not muse_prompt_is_exact_composer(staged, brief)
    # The count must be exact.
    assert not muse_verified_process_paste_is_exact_composer(staged, brief[1:])
    assert not muse_verified_process_paste_is_exact_composer(staged, brief + "x")
    assert not muse_verified_process_idle_composer(staged)
    assert muse_verified_process_composer(staged)
    assert muse_verified_process_prompt_transcript_count(staged, brief) == 0

    # Right after Enter a hook notice shares the footer line, and the turn ends at Muse's
    # progress marker instead of an answer.
    submitted = frames["launch-overrides-submitted"]
    assert "Launch overrides   Hook · UserPromptSubmit" in submitted
    assert "◈ Thinking (3s · esc to interrupt)" in submitted
    assert muse_verified_process_prompt_transcript_count(submitted, brief) == 1
    assert not muse_verified_process_paste_in_composer(submitted, brief)
    # The empty editor below Muse's progress line is a running turn, never idle input.
    assert not client_module.muse_idle_composer(submitted)
    assert not muse_verified_process_idle_composer(submitted)
    assert client_module.muse_verified_process_turn_running(submitted)
    assert not muse_auto_review_idle_composer(
        submitted.replace("· Launch overrides", "· Auto-review"),
    )
    double_checking = submitted.replace(
        "◈ Thinking (3s · esc to interrupt)", "◈ Double checking (1s · esc to interrupt)",
    )
    assert not muse_verified_process_idle_composer(double_checking)
    # A finished answer below the turn leaves the editor idle again.
    assert client_module.muse_idle_composer(
        submitted.replace("◈ Thinking (3s · esc to interrupt)", "◆ RECEIVED 40"),
    )
    assert muse_verified_process_prompt_transcript_count(
        submitted.replace("◈ Thinking", "Still thinking"), brief,
    ) == 0

    answered = frames["launch-overrides-answered"]
    assert muse_prompt_transcript_count(answered, brief) == 1
    assert muse_verified_process_prompt_transcript_count(answered, brief) == 1
    assert not muse_verified_process_paste_in_composer(answered, brief)
    assert client_module.muse_idle_composer(answered)


def test_large_queued_block_below_the_progress_row_still_reads_running() -> None:
    # #2838 agentctl-model-failure-idle: the queued block alone is taller
    # than the progress window, so a plain last-rows search loses the
    # running row above it and reads the turn idle.
    rule = "─" * 80
    queued = "".join(f"└ queued prompt {index}\n" for index in range(20))
    running = (
        "◇ Calling tools (9m 39s · esc to interrupt)\n"
        "└ (ctrl+b to send to background)\n◆ Queued input · ↑ to edit\n"
        f"{queued}  wrapped tail of the last prompt\n{rule}\n❯\n{rule}\n"
        "  model-a-preview · max · /home/user/work · YOLO\n"
    )
    assert muse_verified_process_turn_running(running)
    assert not muse_verified_process_idle_composer(running)
    # The same stale block with no progress row stays idle, so a restart
    # can still name and discard its queued input.
    idle = running.replace(
        "◇ Calling tools (9m 39s · esc to interrupt)\n"
        "└ (ctrl+b to send to background)\n",
        "◆ prior answer\n",
    )
    assert not muse_verified_process_turn_running(idle)
    assert muse_verified_process_idle_composer(idle)


def test_captured_headerless_frames_count_pastes_in_code_points() -> None:
    # After a few turns Muse 1.4 has scrolled its versioned header out of the frame, so only
    # the verified-process proofs, which rely on the pinned process instead, can apply.
    frames, briefs = _captured_muse()
    staged = frames["headerless-placeholder"]
    brief = briefs["headerless"]
    assert "Muse Code 1." not in staged
    empty = staged.replace("❯ [Pasted Content 2939 chars]", "❯")
    assert not client_module.muse_idle_composer(empty)
    assert muse_verified_process_idle_composer(empty)
    assert muse_verified_process_paste_is_exact_composer(staged, brief)

    # Read while Muse's paste hint shared the footer line.
    hinted = frames["headerless-placeholder-paste-hint"]
    hint_brief = briefs["paste-hint"]
    assert "Launch overrides             Paste again to expand for editing" in hinted
    assert muse_verified_process_paste_is_exact_composer(hinted, hint_brief)
    assert muse_verified_process_composer(hinted)
    assert not muse_verified_process_idle_composer(hinted)
    # The footer is structural: whatever follows a gap of three spaces is a notice, and the text
    # before it needs three non-empty fields, whatever they say.
    footer = "watermelon-full-preview · xhigh · ~/work/project · Launch overrides"
    for line in (
        f"{footer}   Paste again to expand for editing",
        f"{footer}   Goal (paused)",
        f"{footer}   Paste again to expand",
        f"{footer}   Hook",
        f"{footer}X   anything at all",
    ):
        assert client_module._muse_status_mode(line) is not None, line
    assert client_module._muse_status_mode(
        "model · high · /work · YOLO\u3000\t Hook · UserPromptSubmit"
    ) == "YOLO"
    for line in (
        "   Paste again to expand for editing",
        "Goal (blocked · 3m) 95% █████████▌",
        "◇ Thinking (16s · esc to interrupt)",
        "model · · /work · YOLO",
        "model · xhigh",
        "Goal (paused)",
        "",
    ):
        assert client_module._muse_status_mode(line) is None, line

    # 3175 code points, 3824 bytes and 3234 UTF-16 units with one CRLF: Muse shows 3174.
    unicode = briefs["unicode-crlf"]
    assert len(unicode) == 3175 and unicode.count("\r\n") == 1
    staged = frames["headerless-unicode-placeholder"]
    assert "[Pasted Content 3174 chars]" in staged
    assert muse_verified_process_paste_is_exact_composer(staged, unicode)
    assert muse_verified_process_paste_is_exact_composer(staged, unicode.replace("\r\n", "\n"))
    assert not muse_verified_process_paste_is_exact_composer(
        staged, unicode.replace("\r\n", "\n\n"),
    )
    answered = frames["headerless-unicode-answered"]
    assert muse_prompt_transcript_count(answered, unicode) == 0
    assert muse_verified_process_prompt_transcript_count(answered, unicode) == 1
    assert not muse_verified_process_paste_in_composer(answered, unicode)


def test_a_running_muse_turn_is_never_an_idle_composer() -> None:
    # #678 muse-bridge-latency: Muse 1.4's progress row animates through ◆ ◇ ◈, and a
    # foreground command draws its hint below it, so neither the glyph nor the last row decides.
    footer = "  watermelon-full-preview · xhigh · /work/project · Launch overrides\n"
    rule = "────────────────\n"
    for glyph in ("◆", "◇", "◈"):
        for below in ("", "└ (ctrl+b to send to background)\n"):
            screen = (
                f"Muse Code 1.4.15\n❯ run the step\n"
                f"{glyph} Running command · Sleep — running (15s · esc to interrupt)\n"
                f"{below}{rule}❯\n{rule}{footer}"
            )
            assert not client_module.muse_idle_composer(screen), (glyph, below)
            assert not muse_verified_process_idle_composer(screen), (glyph, below)
    finished = f"Muse Code 1.4.15\n❯ run the step\n◆ Worked for 2m 00s\n{rule}❯\n{rule}{footer}"
    assert client_module.muse_idle_composer(finished)


def test_a_muse_terminals_panel_row_is_never_a_second_footer() -> None:
    # #678 muse-bridge-latency: a sub-agent's panel row has `·` fields like a footer.
    rule = "────────────────\n"
    screen = (
        "❯ count the docs\n◆ Worked for 40s\n"
        f"{rule}❯\n{rule}"
        "main · ↓ to select\n"
        "└ ◇ counter ·3  shared · Run the shell command `sleep 30`, then count  0s\n"
        "  watermelon-full-preview · medium · /work/project · Launch overrides\n"
    )
    assert muse_verified_process_idle_composer(screen)


def test_verified_headerless_muse_composer_distinguishes_buffered_input() -> None:
    divider = "─" * 40
    footer = "kiki · xhigh · /work/project · YOLO\n"
    idle = f"old transcript\n{divider}\n❯\n{divider}\n{footer}"
    assert not client_module.muse_idle_composer(idle)
    assert muse_verified_process_idle_composer(idle)
    assert muse_verified_process_composer(idle)

    prompt = "require the full deterministic-scheduling-review skill"
    staged = idle.replace("❯\n", f"❯ {prompt}\n")
    assert not muse_prompt_is_exact_composer(staged, prompt)
    assert muse_verified_process_prompt_is_exact_composer(staged, prompt)
    assert muse_verified_process_prompt_in_composer(staged, prompt)
    accepted = idle.replace(
        "old transcript\n", f"❯ {prompt}\n◆ Working\n",
    )
    assert muse_verified_process_prompt_transcript_count(accepted, prompt) == 1


def test_verified_muse_paused_goal_requires_footer_region() -> None:
    divider = "─" * 40
    footer = "kiki · xhigh · /work/project · YOLO"
    paused = (
        f"Muse Code 1.4.0\n{divider}\n❯\n{divider}\n"
        f"Goal (paused)\n{footer}\n"
    )
    transcript_echo = (
        f"Muse Code 1.4.0\nGoal (paused)\n{divider}\n❯\n{divider}\n{footer}\n"
    )
    assert muse_verified_process_goal_paused(paused)
    assert not muse_verified_process_goal_paused(transcript_echo)


# Footers read from live Muse panes with an active goal (2026-10-28): Muse right-aligns the
# goal's elapsed time, state and progress bar on the footer line itself.
_GOAL_FOOTERS = (
    "watermelon-full-preview · xhigh · ~/work/project · YOLO          Goal (4h 28m) 86% ████████▋░",
    "watermelon-full-preview · xhigh · ~/work/project · Auto-review"
    + " " * 77 + "Goal (blocked · 3m) 95% █████████▌",
    "watermelon-full-preview · xhigh · ~/work/project · YOLO   Goal (45m) 47% ████▊░░░░░",
    "watermelon-full-preview · xhigh · ~/work/project · YOLO   Goal (13m) 34% ███▍░░░░░░",
)


def test_an_active_goal_notice_on_the_footer_leaves_the_editor_readable() -> None:
    divider = "─" * 40
    for footer in _GOAL_FOOTERS:
        idle = f"◆ prior answer\n{divider}\n❯\n{divider}\n  {footer}\n"
        assert muse_verified_process_idle_composer(idle), footer
        assert muse_idle_composer(f"Muse Code 1.4.0\n{idle}"), footer
        assert not muse_verified_process_goal_paused(idle), footer
        running = idle.replace(
            "◆ prior answer\n", "◆ prior answer\n◇ Thinking (16s · esc to interrupt)\n",
        )
        assert not muse_verified_process_idle_composer(running), footer
        assert muse_verified_process_turn_running(running), footer
        doubled = idle.replace(f"  {footer}\n", f"  {footer}\n  kiki · high · /work · YOLO\n")
        assert not muse_verified_process_idle_composer(doubled), footer
    quoted = f"{_GOAL_FOOTERS[0]}\n{divider}\n❯\n{divider}\n"
    assert not muse_verified_process_idle_composer(quoted)
    alone = f"old\n{divider}\n❯\n{divider}\nGoal (45m) 47% ████▊░░░░░\n"
    assert not muse_verified_process_idle_composer(alone)


def test_a_footer_with_an_unknown_model_effort_or_mode_is_still_a_footer() -> None:
    divider = "─" * 40
    for footer in (
        "some-future-model-v9 · turbo-max · /work/project · Dangerously skip everything",
        "GPT-6.1 Sol ultra · ultra · ~/work/project · YOLO",
        "m · e · /d",
        "m · e · /d · Mode · and another field",
    ):
        idle = f"old transcript\n{divider}\n❯\n{divider}\n{footer}\n"
        assert muse_verified_process_idle_composer(idle), footer
    for not_footer in ("model · · /work · YOLO", "model · xhigh", "model with spaces · E · /w · "):
        idle = f"old transcript\n{divider}\n❯\n{divider}\n{not_footer}\n"
        assert not muse_verified_process_idle_composer(idle), not_footer


def test_a_paused_goal_on_the_footer_line_still_pauses() -> None:
    divider = "─" * 40
    footer = "kiki · xhigh · /work/project · YOLO"
    paused = f"old\n{divider}\n❯\n{divider}\n{footer}   Goal (paused)\n"
    assert muse_verified_process_goal_paused(paused)
    active = paused.replace("Goal (paused)", "Goal (45m) 47% ████▊░░░░░")
    assert not muse_verified_process_goal_paused(active)
    assert muse_verified_process_idle_composer(active)


def test_muse_prompt_must_move_from_composer_to_transcript() -> None:
    prompt = "literal $(unexpanded) delivery\nsecond line"
    header = "Muse Code 1.3.0\n"
    divider = "────────────────\n"
    footer = "watermelon-preview · xhigh · /work/project · Auto-review\n"
    staged = header + divider + f"❯ {prompt}\n" + divider + footer
    accepted = (
        header + f"❯ {prompt}\nWorking...\n" + divider + "❯\n" + divider + footer
    )
    accepted_current = (
        header + f"❯ {prompt}\n◆ Working...\n" + divider + "❯\n" + divider + footer
    )
    error_redraw = header + divider + f"❯ {prompt}\nError: retry\n" + divider + footer
    assert muse_prompt_in_composer(staged, prompt)
    assert not muse_prompt_in_transcript(staged, prompt)
    assert muse_prompt_in_transcript(accepted, prompt)
    assert muse_prompt_in_transcript(accepted_current, prompt)
    assert not muse_prompt_in_composer(accepted, prompt)
    assert muse_prompt_in_composer(error_redraw, prompt)
    assert not muse_prompt_in_transcript(error_redraw, prompt)
    repeated_staged = (
        header + f"❯ {prompt}\n◆ prior answer\n" + divider
        + f"❯ {prompt}\n" + divider + footer
    )
    cleared_without_submit = (
        header + f"❯ {prompt}\n◆ prior answer\n" + divider + "❯\n" + divider + footer
    )
    assert muse_prompt_transcript_count(repeated_staged, prompt) == 1
    assert muse_prompt_transcript_count(cleared_without_submit, prompt) == 1


def test_custom_muse_launch_never_accepts_a_trust_prompt() -> None:
    client, calls = _custom_runner("Do you trust this workspace?\n❯ Yes\n  No\n")
    with pytest.raises(HerdrUnavailable, match="trust prompt.*no input"):
        client.start_pane_agent("worker", "muse", "p1", (), timeout=1)
    assert not any(call[1:3] == ["pane", "report-agent"] for call in calls)


# Muse 1.4.24's plugin-hooks trust dialog, in the strings the installed Muse
# draws (#1893 agentctl-launch-failed-but-live).
HOOKS_TRUST_DIALOG = (
    "Review plugin hooks\n"
    "39 new or changed hooks need your trust\n"
    "\n"
    "Hooks run commands on your machine when their event matches.\n"
    "Approval follows the declaration, including after script updates.\n"
    "\n"
    "❯ Review hooks\n"
    "  Trust all and continue\n"
    "  Continue without trusting\n"
    "\n"
    "Up/Down to choose, Enter to confirm. Esc continues without trusting.\n"
)


# The dialog as Muse 1.4.25 actually draws it, captured from a live
# pane: `⟩` cursor, numbered rows, eleven blank lines, count with a
# period, and Muse's startup banner above the title (#1932 review).
HOOKS_TRUST_DIALOG_REAL = (
    "Muse Code at Meta (https://fb.workplace.com/groups/27315719428107177)\n"
    "Using AI Gateway (Meta Model API upstream)\n"
    "muse: gate plugins: on (MUSE_EXPERIMENTAL_PLUGINS)\n"
    "muse: gate reminder_subagent_hooks_off: on (MUSE_EXPERIMENTAL_REMINDER_SUBAGENT_HOOKS_OFF)\n"
    "Review plugin hooks\n"
    "23 new or changed hooks need your trust.\n"
    "Hooks run commands on your machine when their event matches.\n"
    "Approval follows the declaration, including after script updates.\n"
    + "\n" * 11
    + "⟩ 1. Review hooks\n"
    "  2. Trust all and continue\n"
    "  3. Continue without trusting\n"
    "Up/Down to choose, Enter to confirm. Esc continues without trusting.\n"
)


def test_muse_trust_dialog_needs_its_question_and_options() -> None:
    # The dialog as Muse draws it before any composer exists (#2969).
    assert muse_trust_prompt("Do you trust this workspace?\n❯ Yes\n  No\n")
    assert muse_trust_prompt(
        "Muse Code at Meta\n\nDo you trust the contents of this folder?\n  Yes\n❯ No\n"
    )
    # Transcript prose mentioning trust is not the dialog: a review
    # line, the probe's own quoted refusal, and a quoted question
    # above a working composer all stay deliverable.
    assert not muse_trust_prompt(
        "◆ Workspace trust/screen reads block as HerdrUnavailable instead of raising\n"
    )
    assert not muse_trust_prompt(
        "hooks_trust coordinator: Muse workspace trust prompt requires human attention; no input was submitted\n"
    )
    assert not muse_trust_prompt(
        "◆ The dialog asks: Do you trust this workspace?\n❯ Yes\n  No\n"
        + "─" * 40 + "\n❯\n" + "─" * 40 + "\n  kiki · high · /work · YOLO\n"
    )
    # A question with no selectable options is prose, not a dialog.
    assert not muse_trust_prompt("Do you trust this workspace?\n")
    assert not muse_trust_prompt("Do you trust me?\n❯ Yes\n  No\n")
    assert muse_trust_prompt("Do you trust the folder?\n❯ Yes\n  No\n")
    assert not muse_trust_prompt("Do you trust this workspace? yes / no\n")
    # Muse's form widget numbers its options and pads with blanks
    # and body lines between the question and the block.
    assert muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 1. Yes, I trust this workspace\n  2. No, exit\n"
    )
    assert muse_trust_prompt(
        "Do you trust this workspace?\n/work/p\nMuse will read files here.\n"
        + "\n" * 11
        + "⟩ 1. Yes\n  2. No\nUp/Down to choose, Enter to confirm.\n"
    )
    # A wrapped question still classifies.
    assert muse_trust_prompt(
        "Do you trust the contents of this\nfolder?\n❯ Yes\n  No\n"
    )
    # An unnumbered plain option row extends the block, so the row
    # plus a footer still anchors; a blank between the unnumbered
    # rows does not split the block either.
    assert muse_trust_prompt(
        "Do you trust this workspace?\n❯ Yes\n  No\nUp/Down to choose, Enter to confirm.\n"
    )
    assert muse_trust_prompt("Do you trust this workspace?\n❯ Yes\n\n  No\n")
    # A three-option numbered block classifies with the cursor at
    # either edge; non-continuing numbers are not an option block.
    assert muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 1. Trust and continue\n  2. Review contents\n  3. Exit\n"
    )
    assert muse_trust_prompt(
        "Do you trust this workspace?\n  1. Trust and continue\n  2. Review contents\n⟩ 3. Exit\n"
    )
    assert not muse_trust_prompt(
        "Do you trust this workspace?\n  1. Trust and continue\n⟩ 3. Review contents\n  5. Exit\n"
    )
    # A blank between the options and the footer still anchors.
    assert muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 1. Yes\n  2. No\n\nUp/Down to choose, Enter to confirm.\n"
    )
    # A question line opening with a turn marker is quoted
    # conversation, as is a quoted dialog with later output below.
    assert not muse_trust_prompt("◆ Do you trust this workspace?\n❯ yes, go ahead\n")
    assert not muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 1. Yes, I trust this workspace\n  2. No, exit\n◆ Later output\n"
    )
    assert not muse_trust_prompt(
        "Do you trust this workspace?\n◆ Thinking about it\n❯ Yes\n"
    )
    # Hooks-dialog words quoted above a live composer do not name
    # the pane waiting on hooks trust.
    assert not muse_hooks_trust_prompt(
        "◆ Review plugin hooks: Continue without trusting is one option\n"
        + "─" * 40 + "\n❯\n" + "─" * 40 + "\n  kiki · high · /work · YOLO\n"
    )
    # A quoted dialog high in a scrolled viewport, with more
    # content below its options, is not anchored at the bottom.
    assert not muse_trust_prompt(
        "Do you trust this workspace?\n❯ Yes\n  No\n◆ Later output\nmore\nmore\n"
    )
    # Numbered body lines before the options do not poison the
    # sequence, and tall blank padding is scanned to the bottom.
    assert muse_trust_prompt(
        "Do you trust this workspace?\n1. Files here are read.\n2. Commands may run.\n"
        "⟩ 3. Trust and continue\n  4. Exit\n"
    )
    assert muse_trust_prompt(
        "Do you trust this workspace?\n" + "\n" * 30 + "⟩ 1. Yes\n  2. No\n"
    )
    # String semantics match the Rust edition exactly, so the same
    # screen classifies the same way in both: lines split only on
    # \n, whitespace is the Unicode White_Space property (no
    # \x1c-\x1f), case folding is ASCII-only, and u32 parsing is
    # by value.
    assert not muse_trust_prompt("Do you trust this workspace?\r❯ Yes\r  No\r")
    assert not muse_trust_prompt("Trust this\x0bworkspace?\n❯ Yes\n  No\n")
    assert muse_trust_prompt("Do you trust this workspace?\n❯\x0bYes\n  No\n")
    assert not muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 1.\x1fTrust and continue\n  2.\x1fExit\n"
    )
    assert muse_trust_prompt(
        "\x1c❯ earlier turn\nDo you trust this workspace?\n❯ Yes\n  No\n"
    )
    assert not muse_trust_prompt("Trust this wor\u212apace?\n❯ Yes\n  No\n")
    assert not muse_hooks_trust_prompt(
        "Review plugin hoo\u212as\nContinue without trusting\n"
    )
    assert muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 00000000001. Trust and continue\n  2. Exit\n"
    )
    assert muse_trust_prompt(
        "Do you trust this workspace?\n⟩ 1.\xa0Yes\n  2.\xa0No\n"
    )


def test_custom_muse_launch_names_the_hooks_trust_dialog_and_never_answers_it() -> None:
    assert muse_hooks_trust_prompt(HOOKS_TRUST_DIALOG)
    assert not muse_hooks_trust_prompt("Do you trust this workspace?\n")
    client, calls = _custom_runner(HOOKS_TRUST_DIALOG)
    with pytest.raises(HerdrUnavailable, match="waiting: hooks trust"):
        client.start_pane_agent("worker", "muse", "p1", (), timeout=0.01)
    # Nothing was typed and no agent was reported: the dialog is only named.
    assert not any(call[1:3] == ["pane", "report-agent"] for call in calls)
    assert not any(call[1:2] == ["pane"] and "send" in call[2] for call in calls)


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_custom_muse_launch_rides_out_transient_identity_looks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3087 muse-identity-launch-failed: one torn process-info look, one
    # look whose foreground group disagrees, and one failed screen read
    # inside the startup bound are observations that did not settle, not
    # a failed launch. The bound still ends a launch whose identity
    # never settles, naming that last look rather than the composer.
    executable = tmp_path / "muse"
    shutil.copyfile("/bin/sh", executable)
    executable.chmod(0o700)
    process = _start_waiting_copy(executable)
    try:
        while os.readlink(f"/proc/{process.pid}/exe") != str(executable):
            time.sleep(0.01)
        good = ProcessInfo("p1", 10, process.pid, ((
            process.pid, "muse", f"{executable} 30", str(executable), str(executable)),))
        torn = replace(good, foreground_pgid=process.pid + 1)
        screen = ("Muse Code 1.4.24\n────────────────\n❯\n────────────────\n"
                  "short · xhigh · /work/project · YOLO\n")

        def client(looks: list[object], reads: list[object]) -> HerdrClient:
            made = HerdrClient(herdr_bin="fixture-herdr", run=Runner({}))
            monkeypatch.setattr(made, "_harness_executable", lambda _kind: str(executable))

            def process_info(_pane: str) -> ProcessInfo:
                look = looks.pop(0) if looks else good
                if isinstance(look, Exception):
                    raise look
                return look  # type: ignore[return-value]

            def read(_pane: str, *, source: str = "visible",
                     lines: int | None = None) -> str:
                del source, lines
                found = reads.pop(0) if reads else screen
                if isinstance(found, Exception):
                    raise found
                return found  # type: ignore[return-value]

            monkeypatch.setattr(made, "process_info", process_info)
            monkeypatch.setattr(made, "read", read)
            return made

        observed: list[CustomProcessIdentity] = []
        identity = client(
            [HerdrUnavailable("pane process-info p1: server_unavailable"), good, torn],
            [HerdrUnavailable("pane read p1: server_unavailable")],
        ).start_pane_agent("worker", "muse", "p1", (), timeout=5,
                           on_observed=observed.append)
        assert observed == [identity] and identity.pid == process.pid
        # Identity that never settles fails at the bound as itself.
        unsettled = client([good], [])
        # First look pins the real process; every later look is torn.
        looks: list[object] = [good]
        monkeypatch.setattr(
            unsettled, "process_info",
            lambda _pane: looks.pop(0) if looks else torn)
        with pytest.raises(HerdrUnavailable, match="not the foreground process"):
            unsettled.start_pane_agent("worker", "muse", "p1", (), timeout=0.3)
    finally:
        process.terminate()
        process.wait(timeout=5)


def test_launch_failure_class_keeps_the_reason_and_never_the_message() -> None:
    # #3087: an environment-bearing record keeps a fixed label only.
    secret = "literal-sensitive-value"
    cases = {
        f"pane p1 is waiting: hooks trust ({secret})": "waiting: hooks trust",
        f"muse workspace trust prompt requires human attention {secret}": "workspace trust prompt",
        f"custom harness 'muse' did not reach a verified idle composer {secret}": "readiness timeout",
        f"the slot relay program in pane p1 exited during startup {secret}": "process exited",
        f"started agent native session changed during identity commit {secret}": "native session identity",
        f"custom harness 'muse' is not the foreground process {secret}": "process identity",
        f"refusing pane p1: cwd is elsewhere {secret}": "pane or workspace identity",
        f"refusing unsafe muse executable {secret}": "executable",
        f"pane read p1: server_unavailable {secret}": "terminal host unavailable",
        f"something else entirely {secret}": "other launch failure",
    }
    for message, label in cases.items():
        assert launch_failure_class(message) == label
        assert secret not in launch_failure_class(message)


_HOOKS_OPTIONS = ("Review hooks", "Trust all and continue", "Continue without trusting")
_MUSE_COMPOSER = (
    "Muse Code 1.4.24\n\n"
    "────────────────\n❯\n────────────────\n"
    "kiki · xhigh · /work/project · YOLO\n"
)


def _hooks_dialog(selection: int) -> str:
    lines = [
        "Review plugin hooks",
        "39 new or changed hooks need your trust.",
        "Hooks run commands on your machine when their event matches.",
        "Approval follows the declaration, including after script updates.",
        "",
        "",
        "",
    ]
    lines += [
        ("⟩ " if index == selection else "  ") + f"{index + 1}. {option}"
        for index, option in enumerate(_HOOKS_OPTIONS)
    ]
    lines += ["Up/Down to choose, Enter to confirm. Esc continues without trusting.", ""]
    return "\n".join(lines)


class _DialogRunner:
    """A fake Muse: the hooks dialog until Enter confirms a selection."""

    def __init__(self, screen: str, *, selection: int = 0, vanish: bool = False) -> None:
        self.screen = screen
        self.selection = selection
        self.vanish = vanish
        self.vanished = False
        self.confirmed: int | None = None
        self.keys: list[str] = []
        self.calls: list[list[str]] = []
        self.executable = os.path.realpath("/bin/true")

    def run(self, command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        argv = list(command)
        self.calls.append(argv)
        if argv[1:3] == ["pane", "process-info"]:
            output = {"result": {"process_info": {
                "pane_id": "p1", "shell_pid": 10, "foreground_process_group_id": 11,
                "foreground_processes": [{
                    "pid": 2_147_483_647, "name": "true",
                    "cmdline": f"{self.executable} literal",
                    "argv": [self.executable, "literal"], "executable": self.executable,
                }],
            }}}
            return subprocess.CompletedProcess(argv, 0, json.dumps(output), "")
        if argv[1:3] == ["pane", "read"]:
            screen = self.screen
            if self.vanished or self.confirmed is not None:
                screen = _MUSE_COMPOSER
            elif screen == HOOKS_TRUST_DIALOG:
                screen = _hooks_dialog(self.selection)
            elif screen == HOOKS_TRUST_DIALOG_REAL:
                rows = ["1. Review hooks", "2. Trust all and continue",
                        "3. Continue without trusting"]
                for i, row in enumerate(rows):
                    screen = screen.replace(f"⟩ {row}", f"  {row}").replace(
                        f"  {row}", f"⟩ {row}" if i == self.selection else f"  {row}", 1)
            return subprocess.CompletedProcess(argv, 0, screen, "")
        if argv[1:3] == ["pane", "send-keys"]:
            key = argv[4]
            self.keys.append(key)
            if key == "Down":
                self.selection = min(2, self.selection + 1)
                if self.vanish:
                    # A person cleared the dialog mid-answer.
                    self.vanished = True
            elif key == "Enter" and self.screen in (HOOKS_TRUST_DIALOG, HOOKS_TRUST_DIALOG_REAL):
                self.confirmed = self.selection
            return subprocess.CompletedProcess(argv, 0, "", "")
        if argv[1:3] == ["pane", "get"]:
            output = {"result": {"pane": {
                "pane_id": "p1", "workspace_id": "w1", "cwd": "/work/project",
                "agent": "muse", "agent_status": "idle", "agent_session": None,
            }}}
            return subprocess.CompletedProcess(argv, 0, json.dumps(output), "")
        return subprocess.CompletedProcess(argv, 0, "", "")

    def client(self) -> HerdrClient:
        client = HerdrClient(herdr_bin="fixture-herdr", run=self.run)
        client._harness_executable = lambda _kind: self.executable  # type: ignore[assignment]
        return client


class _FakeMuseRunner:
    """A `muse plugins` CLI fake (#1972): mixed trust statuses per plugin."""

    def __init__(
        self, *, approve_hash: str = "sha256:new", approve_enabled: bool = True,
        inspect_document: dict[str, object] | None = None,
    ) -> None:
        self.calls: list[list[str]] = []
        self.approve_hash = approve_hash
        self.approve_enabled = approve_enabled
        self.inspect_document = inspect_document

    def __call__(self, command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        self.calls.append(list(command))
        args = list(command[1:])
        if args == ["plugins", "list", "--json"]:
            document: object = {"plugins": [
                {"plugin": {"id": "ours"}, "record": {"enabled": True}},
                {"plugin": {"id": "off"}, "record": {"enabled": False}},
            ]}
        elif args == ["plugins", "inspect", "ours", "--json"]:
            if self.inspect_document is not None:
                document = self.inspect_document
            else:
                document = {"runtime_capabilities": [
                    {"status": "review_needed", "candidate": {
                        "kind": "hook", "plugin_id": "ours",
                        "stable_id": "plugin:ours:hook:new",
                        "definition_hash": "sha256:new"}},
                    {"status": "modified", "candidate": {
                        "kind": "hook", "plugin_id": "ours",
                        "stable_id": "plugin:ours:hook:changed",
                        "definition_hash": "sha256:changed"}},
                    {"status": "trusted_enabled", "candidate": {
                        "kind": "hook", "plugin_id": "ours",
                        "stable_id": "plugin:ours:hook:fine",
                        "definition_hash": "sha256:fine"}},
                    {"status": "trusted_disabled", "candidate": {
                        "kind": "hook", "plugin_id": "ours",
                        "stable_id": "plugin:ours:hook:rejected",
                        "definition_hash": "sha256:rejected"}},
                    {"status": "review_needed", "candidate": {
                        "kind": "skill", "plugin_id": "ours",
                        "stable_id": "plugin:ours:skill:thing",
                        "definition_hash": "sha256:skill"}},
                ]}
        elif args[:2] == ["plugins", "approve"]:
            document = {"decision": "approve", "runtime_capabilities": [{
                "stable_id": args[2], "enabled": self.approve_enabled,
                "trusted_definition_hash": self.approve_hash,
            }]}
        else:  # pragma: no cover - the fake only serves the calls above
            raise AssertionError(f"unexpected muse call: {command}")
        return subprocess.CompletedProcess(command, 0, json.dumps(document), "")


def _pretrust_client(runner: _FakeMuseRunner, tmp_path: Path) -> HerdrClient:
    fake_muse = tmp_path / "fake-muse"
    fake_muse.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    fake_muse.chmod(0o755)
    return HerdrClient(
        herdr_bin="fixture-herdr", run=runner,
        environ={"AGENTCTL_MUSE_BIN": str(fake_muse)},
    )


def test_pretrust_approves_only_untrusted_hooks_by_stable_id(tmp_path: Path) -> None:
    runner = _FakeMuseRunner(approve_hash="sha256:new")
    client = _pretrust_client(runner, tmp_path)
    report = client.pretrust_muse_hooks(())
    # Both review_needed hooks are candidates; only the first verifies,
    # because the fake confirms a hash that matches just that one.
    assert [(entry.plugin_id, entry.stable_id) for entry in report.approved] == [
        ("ours", "plugin:ours:hook:new"),
    ]
    assert len(report.failures) == 1 and "plugin:ours:hook:changed" in report.failures[0]
    approvals = [call for call in runner.calls if call[1:3] == ["plugins", "approve"]]
    # Per-hook stable ids only: never a blanket plugin approval, never a
    # skill, never an already-trusted or rejected-at-current-hash hook,
    # and the disabled plugin is never inspected.
    assert [call[3] for call in approvals] == [
        "plugin:ours:hook:new", "plugin:ours:hook:changed",
    ]
    assert not any(call[1:3] == ["plugins", "inspect"] and call[3] == "off"
                   for call in runner.calls)


def test_pretrust_never_approves_an_unvalidated_candidate(tmp_path: Path) -> None:
    # Candidates that do not demonstrably belong to the inspected plugin
    # — another plugin's id, a bare plugin id (the blanket form), or a
    # flag-like id — must be impossible to approve.
    runner = _FakeMuseRunner(inspect_document={"runtime_capabilities": [
        {"status": "review_needed", "candidate": {
            "kind": "hook", "plugin_id": "other",
            "stable_id": "plugin:other:hook:x", "definition_hash": "sha256:x"}},
        {"status": "review_needed", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "ours", "definition_hash": "sha256:bare"}},
        {"status": "review_needed", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "-rf", "definition_hash": "sha256:flag"}},
        {"status": "review_needed", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "plugin:ours:skill:thing", "definition_hash": "sha256:sk"}},
    ]})
    client = _pretrust_client(runner, tmp_path)
    report = client.pretrust_muse_hooks(())
    assert report.approved == ()
    assert not any(call[1:3] == ["plugins", "approve"] for call in runner.calls)


def test_pretrust_requires_enabled_and_logs_both_hashes(tmp_path: Path) -> None:
    # enabled is not True: fail closed, and the failure names the hash
    # Muse now trusts as well as the one inspected.
    runner = _FakeMuseRunner(approve_hash="sha256:other", approve_enabled=False)
    client = _pretrust_client(runner, tmp_path)
    report = client.pretrust_muse_hooks(())
    assert report.approved == ()
    assert any(
        "sha256:other" in failure and "sha256:new" in failure
        for failure in report.failures
    )


def test_pretrust_stops_after_the_first_timeout(tmp_path: Path) -> None:
    calls: list[list[str]] = []

    def hanging(command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        calls.append(list(command))
        if list(command[1:]) == ["plugins", "list", "--json"]:
            return subprocess.CompletedProcess(command, 0, json.dumps({"plugins": [
                {"plugin": {"id": "ours"}, "record": {"enabled": True}},
            ]}), "")
        raise subprocess.TimeoutExpired(command, 20)

    client = _pretrust_client(hanging, tmp_path)  # type: ignore[arg-type]
    report = client.pretrust_muse_hooks(())
    assert report.approved == ()
    assert len(report.failures) == 1 and "timed out" in report.failures[0]
    # List plus the one timed-out inspect; no approve was attempted.
    assert len(calls) == 2


def test_pretrust_reports_failure_and_never_raises(tmp_path: Path) -> None:
    def broken(command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(command, 1, "", "muse exploded")

    client = _pretrust_client(broken, tmp_path)  # type: ignore[arg-type]
    report = client.pretrust_muse_hooks(())
    assert report.approved == ()
    assert len(report.failures) == 1 and "plugins list" in report.failures[0]


def test_hooks_trust_dialog_recognition_is_strict() -> None:
    assert muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG)
    assert muse_hooks_trust_count(HOOKS_TRUST_DIALOG) == 39
    # Each required element, removed or reworded, defeats the match.
    assert not muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG.replace("Review plugin hooks", "Review hooks"))
    assert not muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG.replace("Trust all and continue\n", ""))
    assert not muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG.replace("Continue without trusting", "Continue without trust"))
    assert not muse_hooks_trust_dialog("Do you want to proceed?\n❯ Yes\n  No\n")
    assert muse_hooks_trust_count("Review plugin hooks\nContinue without trusting\n") is None
    # The shared hook-count table (#1949): same screens and case
    # names in the Rust edition's hooks_trust_recognition_is_strict.
    # Exactly one count line must sit between the title and the
    # options; the body lines stay optional.
    count_line = "39 new or changed hooks need your trust\n"
    options = "❯ Review hooks\n  Trust all and continue\n  Continue without trusting\n"
    footer = "Up/Down to choose, Enter to confirm. Esc continues without trusting.\n"
    count_less = HOOKS_TRUST_DIALOG.replace(count_line, "")
    accepted = [
        ("real-capture-23-period", HOOKS_TRUST_DIALOG_REAL, (23, 0)),
        ("39-without-period", HOOKS_TRUST_DIALOG, (39, 0)),
        ("count-only-gap", f"Review plugin hooks\n{count_line}{options}{footer}", (39, 0)),
        ("zero", HOOKS_TRUST_DIALOG.replace(count_line, "0 new or changed hooks need your trust\n"), (0, 0)),
        ("leading-zeros", HOOKS_TRUST_DIALOG.replace(count_line, "007 new or changed hooks need your trust\n"), (7, 0)),
        ("u32-max", HOOKS_TRUST_DIALOG.replace(count_line, "4294967295 new or changed hooks need your trust\n"), (4294967295, 0)),
        ("uppercase-count", HOOKS_TRUST_DIALOG.replace(count_line, "39 NEW OR CHANGED HOOKS NEED YOUR TRUST\n"), (39, 0)),
        ("cursor-on-second", HOOKS_TRUST_DIALOG.replace("❯ Review hooks", "  Review hooks").replace("  Trust all", "❯ Trust all"), (39, 1)),
    ]
    rejected = [
        ("body-without-count", count_less),
        ("bare-title", f"Review plugin hooks\n{options}{footer}"),
        ("count-above-title", count_line + count_less),
        ("count-only-in-footer", count_less.replace(footer, f"39 new or changed hooks need your trust. {footer}")),
        ("two-count-lines-same", HOOKS_TRUST_DIALOG.replace(count_line, count_line + count_line)),
        ("two-count-lines-different", HOOKS_TRUST_DIALOG.replace(count_line, count_line + "40 new or changed hooks need your trust\n")),
        ("unicode-digits", HOOKS_TRUST_DIALOG.replace(count_line, "٣٩ new or changed hooks need your trust\n")),
        ("kelvin-sign-hooks", HOOKS_TRUST_DIALOG.replace(count_line, "39 new or changed hoo\u212as need your trust\n")),
        ("over-u32", HOOKS_TRUST_DIALOG.replace(count_line, "4294967296 new or changed hooks need your trust\n")),
        ("singular-hook", HOOKS_TRUST_DIALOG.replace(count_line, "1 new or changed hook needs your trust.\n")),
        ("double-period", HOOKS_TRUST_DIALOG.replace(count_line, "39 new or changed hooks need your trust..\n")),
        ("trailing-words", HOOKS_TRUST_DIALOG.replace(count_line, "39 new or changed hooks need your trust today\n")),
        ("internal-tab", HOOKS_TRUST_DIALOG.replace(count_line, "39 new or\tchanged hooks need your trust\n")),
    ]
    for name, screen, expected in accepted:
        assert client_module._hooks_trust_block(screen) == expected, name
    for name, screen in rejected:
        assert client_module._hooks_trust_block(screen) is None, name
    # The loose recognizer still names a count-less dialog, so status
    # and the launch refusal keep working (#1949).
    assert muse_hooks_trust_prompt(count_less)


def test_custom_muse_launch_declines_hook_trust_and_reaches_the_composer() -> None:
    fake = _DialogRunner(HOOKS_TRUST_DIALOG)
    seen: list[tuple[str, int]] = []
    fake.client().start_pane_agent(
        "worker", "muse", "p1", (), timeout=5,
        hooks_trust="decline",
        on_hooks_trust=lambda decision, count: seen.append((decision, count)),
    )
    # Option 3 selected explicitly (Down, Down) and confirmed; never Esc,
    # never option 2.
    assert fake.keys == ["Down", "Down", "Enter"]
    assert fake.confirmed == 2
    assert seen == [("decline", 39)]
    assert any(call[1:3] == ["pane", "report-agent"] for call in fake.calls)


def test_custom_muse_launch_trusts_only_when_policy_says_trust() -> None:
    fake = _DialogRunner(HOOKS_TRUST_DIALOG)
    seen: list[tuple[str, int]] = []
    fake.client().start_pane_agent(
        "worker", "muse", "p1", (), timeout=5,
        hooks_trust="trust",
        on_hooks_trust=lambda decision, count: seen.append((decision, count)),
    )
    assert fake.keys == ["Down", "Enter"]
    assert fake.confirmed == 1
    assert seen == [("trust", 39)]


@pytest.mark.parametrize("screen", [
    # Loose family match (title + option 3) but option 2 reworded away:
    # refused and reported, never answered.
    HOOKS_TRUST_DIALOG.replace("Trust all and continue", "Trust everything"),
    # Body lines but no hook-count line: real Muse always draws the
    # count, so the shortened form is named and refused (#1949).
    HOOKS_TRUST_DIALOG.replace("39 new or changed hooks need your trust\n", ""),
    # A different trust dialog and a permission prompt are not the dialog.
    "Do you trust this workspace?\n❯ Yes\n  No\n",
    "Do you want to proceed?\n❯ Yes\n  No\n",
    # Options without the title.
    "❯ Review hooks\n  Trust all and continue\n  Continue without trusting\n",
])
def test_custom_muse_launch_never_answers_a_near_miss(screen: str) -> None:
    fake = _DialogRunner(screen)
    refused: list[bool] = []
    with pytest.raises(HerdrUnavailable):
        fake.client().start_pane_agent(
            "worker", "muse", "p1", (), timeout=0.3,
            hooks_trust="decline",
            on_hooks_trust_refused=lambda: refused.append(True),
        )
    assert fake.keys == []
    assert fake.confirmed is None
    if muse_hooks_trust_prompt(screen):
        assert refused == [True]


def test_custom_muse_launch_never_answers_a_quoted_dialog() -> None:
    # The dialog quoted in a working lane's transcript, its own composer
    # below: not the dialog, and no key is ever sent (#1932 review).
    quoted = (
        "❯ Muse shows Review plugin hooks: Review hooks / Trust all and "
        "continue / Continue without trusting. Make agentctl decline.\n"
        "◆ Working on it\n"
    ) + HOOKS_TRUST_DIALOG + _MUSE_COMPOSER
    fake = _DialogRunner(quoted)
    try:
        fake.client().start_pane_agent(
            "worker", "muse", "p1", (), timeout=0.3, hooks_trust="decline",
        )
    except HerdrUnavailable:
        pass
    assert fake.keys == []
    assert fake.confirmed is None


def test_custom_muse_launch_never_confirms_without_a_cursor() -> None:
    glyphless = HOOKS_TRUST_DIALOG.replace("❯ Review hooks", "  Review hooks")
    fake = _DialogRunner(glyphless)
    with pytest.raises(HerdrUnavailable):
        fake.client().start_pane_agent(
            "worker", "muse", "p1", (), timeout=0.3, hooks_trust="decline",
        )
    assert fake.keys == []


def test_custom_muse_launch_declines_from_the_second_option() -> None:
    fake = _DialogRunner(HOOKS_TRUST_DIALOG, selection=1)
    seen: list[tuple[str, int]] = []
    fake.client().start_pane_agent(
        "worker", "muse", "p1", (), timeout=5,
        hooks_trust="decline",
        on_hooks_trust=lambda decision, count: seen.append((decision, count)),
    )
    assert fake.keys == ["Down", "Enter"]
    assert fake.confirmed == 2
    assert seen == [("decline", 39)]


def test_custom_muse_launch_stops_when_the_dialog_vanishes_mid_answer() -> None:
    fake = _DialogRunner(HOOKS_TRUST_DIALOG, vanish=True)
    seen: list[tuple[str, int]] = []
    fake.client().start_pane_agent(
        "worker", "muse", "p1", (), timeout=5,
        hooks_trust="decline",
        on_hooks_trust=lambda decision, count: seen.append((decision, count)),
    )
    # One Down went in before the dialog left; no Enter followed it into
    # the composer, and the launch still reaches the composer.
    assert fake.keys == ["Down"]
    assert seen == []
    assert any(call[1:3] == ["pane", "report-agent"] for call in fake.calls)


def test_the_real_muse_dialog_is_recognised_and_answered() -> None:
    assert muse_hooks_trust_dialog(HOOKS_TRUST_DIALOG_REAL)
    assert muse_hooks_trust_count(HOOKS_TRUST_DIALOG_REAL) == 23
    for decision, keys, confirmed in (
            ("decline", ["Down", "Down", "Enter"], 2),
            ("trust", ["Down", "Enter"], 1)):
        fake = _DialogRunner(HOOKS_TRUST_DIALOG_REAL)
        seen: list[tuple[str, int]] = []
        fake.client().start_pane_agent(
            "worker", "muse", "p1", (), timeout=5, hooks_trust=decision,
            on_hooks_trust=lambda d, count: seen.append((d, count)))
        assert fake.keys == keys and fake.confirmed == confirmed
        assert seen == [(decision, 23)]


def test_a_verbatim_quote_at_the_bottom_is_never_answered() -> None:
    # A2: the whole dialog quoted at the bottom of a working lane, no
    # composer visible; the quoting turn above it vetoes the match.
    dialog = HOOKS_TRUST_DIALOG_REAL.split("Review plugin hooks", 1)[1]
    quoted = "❯ cat the fixture please\n◆ here it is\nReview plugin hooks" + dialog
    fake = _DialogRunner(quoted)
    with pytest.raises(HerdrUnavailable):
        fake.client().start_pane_agent(
            "worker", "muse", "p1", (), timeout=0.3, hooks_trust="decline",
        )
    assert fake.keys == []


def test_custom_muse_launch_rejects_bare_prompt_without_idle_footer() -> None:
    client, calls = _custom_runner("A choice dialog\n❯\n")
    with pytest.raises(HerdrUnavailable, match="verified idle composer"):
        client.start_pane_agent("worker", "muse", "p1", (), timeout=0.01)
    assert not any(call[1:3] == ["pane", "report-agent"] for call in calls)


def test_custom_harness_missing_executable_is_a_refusal() -> None:
    client = HerdrClient(herdr_bin="fixture-herdr", run=Runner({}))
    with pytest.raises(HerdrUnavailable) as raised:
        client._harness_executable("definitely-not-installed-agentctl-harness")
    # The Rust edition's words exactly (#3402), override name included.
    assert str(raised.value) == (
        'custom harness executable "definitely-not-installed-agentctl-harness" '
        "was not found on PATH or in fixed install locations; install it on "
        "PATH or set AGENTCTL_DEFINITELY_NOT_INSTALLED_AGENTCTL_HARNESS_BIN"
    )


def test_harness_resolution_takes_path_then_the_fixed_locations(
    tmp_path: Path,
) -> None:
    # #3402, mirroring the Rust test of the same name: PATH names the
    # harness, the fixed locations remain the fallback a unit with a
    # bare PATH depends on, and neither a relative entry nor a
    # directory somebody else can write to gets to choose one.
    def install(directory: Path, mode: int = 0o755) -> Path:
        directory.mkdir(parents=True)
        directory.chmod(0o755)
        binary = directory / "claude"
        binary.write_text("#!/bin/sh\n", encoding="utf-8")
        binary.chmod(mode)
        return binary.resolve()

    on_path = install(tmp_path / "bin")
    system = install(tmp_path / "usr/bin")
    home = install(tmp_path / "home/.local/bin")
    account = install(tmp_path / "account/.local/bin")

    def resolve(path: str | None) -> str | None:
        return client_module._resolve_harness_executable_from(
            "claude", path, str(tmp_path / "home"), str(tmp_path / "account"),
            (str(tmp_path / "usr/bin"),),
        )

    # The harness the shell would run is the one agentctl launches.
    assert resolve(str(tmp_path / "bin")) == str(on_path)
    # A relative entry can't let the working directory choose.
    assert resolve("bin:.") == str(system)
    assert resolve(None) == str(system)  # no PATH keeps today's answer
    # A directory somebody else can plant a binary in is skipped, and
    # so is a harness somebody else can rewrite.
    (tmp_path / "bin").chmod(0o777)
    assert resolve(str(tmp_path / "bin")) == str(system)
    (tmp_path / "bin").chmod(0o755)
    (tmp_path / "bin/claude").chmod(0o777)
    assert resolve(str(tmp_path / "bin")) == str(system)
    # With nothing on PATH or in the system directories, the named
    # home answers before the account home does.
    (tmp_path / "usr/bin/claude").unlink()
    assert resolve(None) == str(home)
    (tmp_path / "home/.local/bin/claude").unlink()
    # A unit that sets no HOME still finds its install.
    assert resolve(None) == str(account)

    # Through the client itself: an override names any harness, not
    # only Muse, and PATH answers where no override stands. The
    # kind is one no fixed location can hold, so PATH is the proof.
    (tmp_path / "bin/claude").chmod(0o755)
    override = HerdrClient(
        herdr_bin="fixture-herdr", run=Runner({}),
        environ={"AGENTCTL_CLAUDE_BIN": str(tmp_path / "bin/claude"),
                 "PATH": str(tmp_path / "usr/bin")},
    )
    assert override._harness_executable("claude") == str(on_path)
    named = tmp_path / "bin/definitely-not-installed-agentctl-harness"
    named.write_text("#!/bin/sh\n", encoding="utf-8")
    named.chmod(0o755)
    from_path = HerdrClient(
        herdr_bin="fixture-herdr", run=Runner({}),
        environ={"PATH": str(tmp_path / "bin"), "HOME": str(tmp_path / "home")},
    )
    assert from_path._harness_executable(
        "definitely-not-installed-agentctl-harness") == str(named.resolve())
    missing = HerdrClient(
        herdr_bin="fixture-herdr", run=Runner({}),
        environ={"AGENTCTL_MUSE_BIN": str(tmp_path / "missing-muse")},
    )
    with pytest.raises(HerdrUnavailable) as raised:
        missing._harness_executable("muse")
    assert str(raised.value) == (
        f"cannot inspect muse executable {tmp_path / 'missing-muse'}: "
        "No such file or directory (os error 2)"
    )


def test_custom_muse_explicit_executable_is_absolute_and_validated(tmp_path: Path) -> None:
    executable = tmp_path / "muse"
    shutil.copyfile("/bin/true", executable)
    executable.chmod(0o700)
    client = HerdrClient(
        herdr_bin="fixture-herdr",
        run=Runner({}),
        environ={"AGENTCTL_MUSE_BIN": str(executable)},
    )
    assert client._harness_executable("muse") == str(executable.resolve())

    relative = HerdrClient(
        herdr_bin="fixture-herdr",
        run=Runner({}),
        environ={"AGENTCTL_MUSE_BIN": "muse"},
    )
    with pytest.raises(HerdrUnavailable, match="must be an absolute path"):
        relative._harness_executable("muse")

    script = tmp_path / "muse-script"
    script.write_text("#!/bin/sh\n", encoding="utf-8")
    script.chmod(0o700)
    scripted = HerdrClient(
        herdr_bin="fixture-herdr", run=Runner({}),
        environ={"AGENTCTL_MUSE_BIN": str(script)},
    )
    with pytest.raises(HerdrUnavailable, match="native ELF"):
        scripted.start_pane_agent("worker", "muse", "p1", (), timeout=1)


def test_custom_harness_rejects_same_name_at_a_different_executable_path() -> None:
    client, _calls = _custom_runner(
        "────────────────\n❯\n────────────────\nAuto-review\n",
        observed_executable="/tmp/lookalike/true",
    )
    with pytest.raises(HerdrUnavailable, match="not the foreground process"):
        client.verify_custom_harness("p1", "muse")


def test_custom_harness_rejects_matching_report_when_kernel_executable_differs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, _calls = _custom_runner(
        "────────────────\n❯\n────────────────\nAuto-review\n",
    )
    monkeypatch.setattr(
        client, "_process_executable", lambda _pid: os.path.realpath("/bin/false")
    )
    with pytest.raises(HerdrUnavailable, match="not the foreground process"):
        client.verify_custom_harness("p1", "muse")


def _suggestion13_process_response(foreground: dict[str, object]) -> dict[str, object]:
    return {"process_info": {
        "pane_id": "p1", "shell_pid": 10, "foreground_process_group_id": 11,
        "foreground_processes": [foreground],
    }}


@pytest.mark.parametrize("variant", ["absent", "null", "empty"])
def test_suggestion13_missing_foreground_argv_remains_unknown_metadata(variant: str) -> None:
    foreground: dict[str, object] = {
        "pid": 2_147_483_647, "name": "muse", "cmdline": os.path.realpath("/bin/true"),
        "executable": os.path.realpath("/bin/true"),
    }
    if variant != "absent":
        foreground["argv"] = None if variant == "null" else []
    client = HerdrClient(herdr_bin="fixture-herdr", run=Runner(_suggestion13_process_response(foreground)))
    info = client.process_info("p1")
    assert info.foreground == ((2_147_483_647, "muse", os.path.realpath("/bin/true"), "", os.path.realpath("/bin/true")),)
    metadata = os.stat(os.path.realpath("/bin/true"))
    assert client._pane_process_identity(info, os.path.realpath("/bin/true"),
        launch_image=(metadata.st_dev, metadata.st_ino)) is None
    assert client._idle_shell_proof(info) is None


@pytest.mark.parametrize("argv", ["/bin/true", 7, {}, [None], [""], ["/bin/true", 7], ["/bad\0path"]])
def test_suggestion13_supplied_malformed_foreground_argv_still_refuses(argv: object) -> None:
    client = HerdrClient(herdr_bin="fixture-herdr", run=Runner(_suggestion13_process_response({
        "pid": 11, "name": "muse", "cmdline": "/bin/true", "argv": argv,
    })))
    with pytest.raises(HerdrUnavailable, match="foreground process argv"):
        client.process_info("p1")


def _proc_child_exists(proc_root: Path, pid: int) -> bool:
    """Whether a live process names `pid` as parent; entries that vanish
    mid-scan (ESRCH included, #1090) are skipped, never raised."""
    for entry in proc_root.iterdir():
        if not entry.name.isdigit():
            continue
        try:
            parsed = parse_process_stat((entry / "stat").read_bytes())
        except OSError:
            continue
        if parsed is not None and parsed.ppid == pid:
            return True
    return False


def test_proc_scan_skips_an_entry_that_vanishes_mid_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    for name in ("111", "222"):
        (tmp_path / name).mkdir()
        (tmp_path / name / "stat").write_bytes(b"placeholder")
    real = Path.read_bytes

    def vanishing(path: Path) -> bytes:
        if path.parent.name == "111":
            raise ProcessLookupError(errno.ESRCH, "No such process")
        if path.parent.name == "222":
            return b"222 (sleep) S 99 99 99 " + b"0 " * 16 + b"12345"
        return real(path)

    monkeypatch.setattr(Path, "read_bytes", vanishing)
    assert _proc_child_exists(tmp_path, 99)
    assert not _proc_child_exists(tmp_path, 100)


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_suggestion13_unknown_argv_can_verify_only_kernel_generation_or_opened_launch_image(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    executable = tmp_path / "muse"
    shutil.copyfile("/bin/sh", executable)
    executable.chmod(0o700)
    process = _start_waiting_copy(executable)
    try:
        foreground: dict[str, object] = {
            "pid": process.pid, "name": "untrusted-name", "cmdline": "untrusted-command", "argv": None,
            "executable": "/untrusted/reported-image",
        }
        response = _suggestion13_process_response(foreground)
        process_info = response["process_info"]
        assert isinstance(process_info, dict)
        process_info["foreground_process_group_id"] = process.pid
        runner = Runner(response)
        client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
        info = client.process_info("p1")
        identity = client.harness_identity("p1", "muse")
        assert identity is not None and client.verify_harness_identity("p1", identity)
        assert client._pane_process_identity(info, str(executable)) is None
        image = executable.stat()
        assert client._pane_process_identity(info, str(executable),
            launch_image=(image.st_dev, image.st_ino)) == identity
        assert client._pane_process_identity(info, str(executable),
            launch_image=(image.st_dev, image.st_ino + 1)) is None
        altered = (
            replace(identity, pid=identity.pid + 1), replace(identity, starttime_ticks=identity.starttime_ticks + 1),
            replace(identity, boot_id="ffffffff-ffff-ffff-ffff-ffffffffffff"),
            replace(identity, executable_device=identity.executable_device + 1),
            replace(identity, executable_inode=identity.executable_inode + 1),
        )
        assert all(not client.verify_harness_identity("p1", expected) for expected in altered)
        process_info["foreground_process_group_id"] = process.pid + 1
        assert not client.verify_harness_identity("p1", identity)
        process_info["foreground_process_group_id"] = process.pid

        screen = "Muse Code 1.3.0\n────────────────\n❯\n────────────────\nmodel · high · /work · Auto-review\n"

        def run(command: Sequence[str]) -> subprocess.CompletedProcess[str]:
            if list(command)[1:3] == ["pane", "read"]:
                runner.calls.append(list(command))
                return subprocess.CompletedProcess(command, 0, screen, "")
            return runner(command)

        monkeypatch.setattr(client, "_harness_executable", lambda _kind: str(executable))
        monkeypatch.setattr(client, "_run", run)
        observed: list[CustomProcessIdentity] = []
        assert client.start_pane_agent("worker", "muse", "p1", (), timeout=1,
            on_observed=observed.append) == identity
        assert observed == [identity]
    finally:
        process.terminate()
        process.wait(timeout=5)


_SUGGESTION13_CODEX_INFO = AgentPaneInfo(
    "p1", "w1", "/work", "codex", "unknown", "codex", "native", "terminal", "t1",
)


def _suggestion13_codex_readiness(
    monkeypatch: pytest.MonkeyPatch,
) -> tuple[HerdrClient, AgentPaneInfo, CustomProcessIdentity, list[str]]:
    client = HerdrClient(herdr_bin="fixture-herdr", run=Runner({}))
    info = _SUGGESTION13_CODEX_INFO
    identity = CustomProcessIdentity(1, "00000000-0000-0000-0000-000000000000", 11, 11, 1, 2)
    checks: list[str] = []
    monkeypatch.setattr(client, "harness_identity", lambda _pane, _kind: identity)
    monkeypatch.setattr(client, "verify_harness_identity", lambda _pane, expected: expected == identity)
    monkeypatch.setattr(client, "pane_info", lambda _pane: info)

    def screen(_pane: str) -> str:
        checks.append("screen")
        return "› \x1b[2mAsk Codex to do anything\x1b[0m\n  GPT default · /work\n"

    monkeypatch.setattr(client, "read_screen", screen)
    return client, info, identity, checks


def test_suggestion13_codex_unknown_readiness_keeps_raw_status_and_requires_process_proof(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, _identity, checks = _suggestion13_codex_readiness(monkeypatch)
    assert client.codex_idle_ready(info) and info.status == "unknown"
    assert checks == ["screen"]
    monkeypatch.setattr(client, "harness_identity", lambda _pane, _kind: None)
    assert not client.codex_idle_ready(info) and checks == ["screen"]


@pytest.mark.parametrize("changed", [
    replace(_SUGGESTION13_CODEX_INFO, agent="claude"),
    replace(_SUGGESTION13_CODEX_INFO, status="idle"),
    replace(_SUGGESTION13_CODEX_INFO, status="working"),
    replace(_SUGGESTION13_CODEX_INFO, status="blocked"),
    replace(_SUGGESTION13_CODEX_INFO, terminal_id=None),
    replace(_SUGGESTION13_CODEX_INFO, terminal_id=""),
    replace(_SUGGESTION13_CODEX_INFO, terminal_id="bad\0terminal"),
    replace(_SUGGESTION13_CODEX_INFO, session_agent=None),
    replace(_SUGGESTION13_CODEX_INFO, session_agent="muse"),
    replace(_SUGGESTION13_CODEX_INFO, session_value=None),
    replace(_SUGGESTION13_CODEX_INFO, session_value=""),
    replace(_SUGGESTION13_CODEX_INFO, session_value="bad\0session"),
])
def test_suggestion13_codex_unknown_readiness_rejects_ineligible_live_metadata(
    changed: AgentPaneInfo, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, _info, _identity, checks = _suggestion13_codex_readiness(monkeypatch)
    assert not client.codex_idle_ready(changed) and checks == []


@pytest.mark.parametrize("changed", [
    replace(_SUGGESTION13_CODEX_INFO, pane_id="p2"),
    replace(_SUGGESTION13_CODEX_INFO, workspace_id="w2"),
    replace(_SUGGESTION13_CODEX_INFO, cwd="/other"),
    replace(_SUGGESTION13_CODEX_INFO, agent="claude"),
    replace(_SUGGESTION13_CODEX_INFO, status="working"),
    replace(_SUGGESTION13_CODEX_INFO, session_agent="muse"),
    replace(_SUGGESTION13_CODEX_INFO, session_value="replacement"),
    replace(_SUGGESTION13_CODEX_INFO, terminal_id="replacement"),
    replace(_SUGGESTION13_CODEX_INFO, tab_id="other-tab"),
])
def test_suggestion13_codex_unknown_readiness_rejects_pane_changes_during_screen_read(
    changed: AgentPaneInfo, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, _identity, _checks = _suggestion13_codex_readiness(monkeypatch)
    monkeypatch.setattr(client, "pane_info", lambda _pane: changed)
    assert not client.codex_idle_ready(info)


def test_suggestion13_codex_unknown_readiness_rejects_process_change_during_screen_read(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, _identity, _checks = _suggestion13_codex_readiness(monkeypatch)
    monkeypatch.setattr(client, "verify_harness_identity", lambda _pane, _expected: False)
    assert not client.codex_idle_ready(info)


_SUGGESTION13_START_TIMEOUT = (
    '{"id":"cli:agent:start","error":{"code":"timeout",'
    '"message":"timed out waiting for agent startup"}}'
)


def _suggestion13_timeout_client(
    monkeypatch: pytest.MonkeyPatch, *, returncode: int = 1,
    stdout: str = "", stderr: str = _SUGGESTION13_START_TIMEOUT,
) -> tuple[HerdrClient, AgentPaneInfo, list[list[str]], list[str]]:
    client, info, _identity, screens = _suggestion13_codex_readiness(monkeypatch)
    initial = replace(info, agent=None, session_agent=None, session_value=None)
    # Only `agent start` is recorded: these tests check it is never repeated. A timeout's
    # observation (`agent explain`, `pane read`) gets the same failed reply, so it reports
    # those parts unavailable. No grace period: each proof is observed once.
    calls: list[list[str]] = []
    monkeypatch.setattr(client_module, "CODEX_STARTUP_GRACE_SECONDS", 0.0)

    def run(command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        if list(command[1:3]) == ["agent", "start"]:
            calls.append(list(command))
        return subprocess.CompletedProcess(command, returncode, stdout, stderr)

    monkeypatch.setattr(client, "_run", run)
    monkeypatch.setattr(client, "pane_info", lambda _pane: info if calls else initial)
    monkeypatch.setattr(client, "agent_identity", lambda name: AgentIdentity(
        name, info.pane_id, info.tab_id, info.terminal_id,
    ))
    return client, info, calls, screens


def test_suggestion13_exact_codex_start_timeout_accepts_verified_unknown_idle_once(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, screens = _suggestion13_timeout_client(monkeypatch)
    client.start_agent("worker", "codex", info.pane_id, ("--resume", "native"), timeout=1)
    assert calls == [["fixture-herdr", "agent", "start", "worker", "--kind", "codex",
                      "--pane", "p1", "--timeout", "1000", "--", "--resume", "native"]]
    assert screens == ["screen"] and client.pane_info(info.pane_id).status == "unknown"


@pytest.mark.parametrize("session", [None, "goal-conversation"])
def test_exact_codex_start_timeout_accepts_a_resumed_harness_already_working_on_its_goal(
    session: str | None, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, screens = _suggestion13_timeout_client(monkeypatch)
    working = replace(info, status="working", session_agent=session and "codex", session_value=session)
    monkeypatch.setattr(client, "pane_info", lambda _pane: working if calls else replace(
        info, agent=None, session_agent=None, session_value=None))
    client.start_agent("worker", "codex", info.pane_id, ("resume", "goal-conversation", "--no-alt-screen"),
                       timeout=1)
    assert len(calls) == 1 and screens == []


@pytest.mark.parametrize("failure", ["fresh", "other-session", "blocked", "process", "unpinned"])
def test_exact_codex_start_timeout_refuses_working_without_resume_proof(
    failure: str, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, _screens = _suggestion13_timeout_client(monkeypatch)
    working = replace(info, status="blocked" if failure == "blocked" else "working",
                      session_agent="codex" if failure == "other-session" else None,
                      session_value="someone-else" if failure == "other-session" else None)
    monkeypatch.setattr(client, "pane_info", lambda _pane: working if calls else replace(
        info, agent=None, session_agent=None, session_value=None))
    # A working screen is never an idle composer, so only the resume proof could accept it.
    monkeypatch.setattr(client, "read_screen", lambda _pane: "›\n  esc to interrupt\n  GPT · /work\n")
    if failure == "process":
        monkeypatch.setattr(client, "verify_harness_identity", lambda _pane, _expected: False)
    if failure == "unpinned":
        monkeypatch.setattr(client, "harness_identity", lambda _pane, _kind: None)
    arguments = ("--no-alt-screen",) if failure == "fresh" else ("resume", "goal-conversation")
    with pytest.raises(HerdrUnavailable, match="timed out waiting for agent startup"):
        client.start_agent("worker", "codex", info.pane_id, arguments, timeout=1)
    assert len(calls) == 1


def _unnamed_after_timeout(
    client: HerdrClient, info: AgentPaneInfo, monkeypatch: pytest.MonkeyPatch,
) -> list[tuple[str, str]]:
    """Herdr 0.9.3 after a startup timeout: the agent runs in the pane but has no name until
    ``rename_agent`` applies one."""
    renames: list[tuple[str, str]] = []

    def identity(name: str) -> AgentIdentity:
        if not renames:
            raise HerdrUnavailable(
                f'agent get {name!r}: {{"error":{{"code":"agent_not_found",'
                f'"message":"agent target {name} not found"}},"id":"cli:agent:get"}}'
            )
        return AgentIdentity(name, info.pane_id, info.tab_id, info.terminal_id)

    monkeypatch.setattr(client, "agent_identity", identity)
    monkeypatch.setattr(client, "rename_agent", lambda pane, name: renames.append((pane, name)))
    return renames


def test_exact_codex_timeout_names_the_agent_herdr_left_unnamed_once_proved_ready(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, screens = _suggestion13_timeout_client(monkeypatch)
    renames = _unnamed_after_timeout(client, info, monkeypatch)
    client.start_agent("worker", "codex", info.pane_id, ("--no-alt-screen",), timeout=1)
    assert len(calls) == 1 and screens == ["screen"] and renames == [("p1", "worker")]


@pytest.mark.parametrize("screen", [
    "Installing plugins for preset\n", "› human draft\n  GPT · /work\n",
    "›\n  esc to interrupt\n  GPT · /work\n",
])
def test_exact_codex_timeout_names_nothing_before_the_pane_is_proved_ready(
    screen: str, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, _screens = _suggestion13_timeout_client(monkeypatch)
    renames = _unnamed_after_timeout(client, info, monkeypatch)
    monkeypatch.setattr(client, "read_screen", lambda _pane: screen)
    with pytest.raises(HerdrUnavailable, match="the name \"worker\" was not applied"):
        client.start_agent("worker", "codex", info.pane_id, timeout=1)
    assert len(calls) == 1 and renames == []


def test_exact_codex_timeout_waits_a_grace_period_for_the_composer(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, _screens = _suggestion13_timeout_client(monkeypatch)
    monkeypatch.setattr(client_module, "CODEX_STARTUP_GRACE_SECONDS", 15.0)
    renames = _unnamed_after_timeout(client, info, monkeypatch)
    reads: list[str] = []

    def screen(_pane: str) -> str:
        reads.append("screen")
        if len(reads) == 1:
            return "Installing plugins for preset\n"
        return "› \x1b[2mAsk Codex to do anything\x1b[0m\n  GPT default · /work\n"

    monkeypatch.setattr(client, "read_screen", screen)
    client.start_agent("worker", "codex", info.pane_id, timeout=5)
    assert len(calls) == 1 and len(reads) == 2 and renames == [("p1", "worker")]


def test_start_timeout_reports_the_observed_agent_status_name_and_screen(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, _calls, _screens = _suggestion13_timeout_client(monkeypatch)
    _unnamed_after_timeout(client, info, monkeypatch)
    monkeypatch.setattr(client, "read_screen", lambda _pane: "Installing plugins\n")
    screen = "Codex\n\nerror: the argument '--no-alt-screen' cannot be used multiple times\n\n"

    def run(command: Sequence[str]) -> subprocess.CompletedProcess[str]:
        if list(command[1:3]) == ["agent", "explain"]:
            return subprocess.CompletedProcess(command, 0, (
                "agent: codex\nstate: unknown\nmanifest: bundled 2026.09.23.1\nrule: none\n"
                "fallback_reason: codex_state_ambiguous\n"), "")
        if list(command[1:3]) == ["pane", "read"]:
            return subprocess.CompletedProcess(command, 0, screen, "")
        return subprocess.CompletedProcess(command, 1, "", _SUGGESTION13_START_TIMEOUT)

    monkeypatch.setattr(client, "_run", run)
    monkeypatch.setattr(client, "pane_info", lambda _pane: info)
    with pytest.raises(HerdrUnavailable) as raised:
        client.start_agent("worker", "codex", info.pane_id, timeout=1)
    message = str(raised.value)
    for part in (
        "timed out waiting for agent startup",
        "observed: Herdr reports agent codex with status unknown",
        "(rule none, fallback codex_state_ambiguous)",
        'the name "worker" was not applied',
        "screen: Codex | error: the argument '--no-alt-screen' cannot be used multiple times",
    ):
        assert part in message, (part, message)
    # A Claude launch parked on folder trust is named, with the
    # caller's remedy (#3088); the same screen under another kind
    # is not agentctl's to interpret.
    trust = (
        " Accessing workspace:\n\n /work/project\n\n"
        " Quick safety check: Is this a project you created or one you trust?\n\n"
        " ❯ 1. Yes, I trust this folder\n   2. No, exit\n\n"
        " Enter to confirm · Esc to cancel\n"
    )
    screen = trust
    with pytest.raises(HerdrUnavailable) as raised:
        client.start_agent("worker", "claude", info.pane_id, timeout=1)
    message = str(raised.value)
    for part in (
        "Claude Code's folder-trust dialog is showing for the launch directory",
        "agentctl does not trust a folder on its own",
        "`agentctl prompts worker`",
        "`agentctl answer worker --option N`",
        "no brief was delivered",
        "`agentctl promote worker`",
        "observed: Herdr reports agent codex",
    ):
        assert part in message, (part, message)
    with pytest.raises(HerdrUnavailable) as raised:
        client.start_agent("worker", "codex", info.pane_id, timeout=1)
    assert "folder-trust dialog is showing" not in str(raised.value)


def test_startup_screen_evidence_keeps_the_last_rows_and_cuts_long_ones() -> None:
    screen = "".join(f"row {row}\n\n" for row in range(1, 10))
    assert client_module._startup_screen_evidence(screen) == (
        "row 4 | row 5 | row 6 | row 7 | row 8 | row 9"
    )
    assert client_module._startup_screen_evidence("x" * 200 + "é") == "x" * 160 + "…"
    assert client_module._startup_screen_evidence("\n  \n") == ""


@pytest.mark.parametrize("returncode,stdout,stderr", [
    (2, "", _SUGGESTION13_START_TIMEOUT),
    (1, "unexpected output", _SUGGESTION13_START_TIMEOUT),
    (1, "", "timed out waiting for agent startup"),
    (1, "", _SUGGESTION13_START_TIMEOUT.replace('"timeout"', '"agent_not_ready"')),
    (1, "", _SUGGESTION13_START_TIMEOUT.replace('"cli:agent:start"', '"cli:agent:start:timeout"')),
    (1, "", _SUGGESTION13_START_TIMEOUT.replace('"timeout"', '"timeout","extra":true')),
    (1, "", _SUGGESTION13_START_TIMEOUT.replace('"timeout"', '"timeout","code":"timeout"')),
    (1, "", _SUGGESTION13_START_TIMEOUT.replace('"cli:agent:start"', '"cli:agent:start","extra":true')),
])
def test_suggestion13_other_start_errors_never_use_codex_readiness_fallback(
    returncode: int, stdout: str, stderr: str, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, screens = _suggestion13_timeout_client(
        monkeypatch, returncode=returncode, stdout=stdout, stderr=stderr,
    )
    with pytest.raises(HerdrUnavailable, match="agent start 'worker'"):
        client.start_agent("worker", "codex", info.pane_id, timeout=1)
    assert len(calls) == 1 and screens == []


@pytest.mark.parametrize("failure", [
    "draft", "busy", "trust", "process", "name", "terminal", "workspace", "native",
    "occupied-before-start", "final-name",
])
def test_suggestion13_exact_timeout_still_requires_coherent_idle_runtime(
    failure: str, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, _screens = _suggestion13_timeout_client(monkeypatch)
    if failure in ("draft", "busy", "trust"):
        screen = {
            "draft": "› human draft\n  GPT · /work\n",
            "busy": "›\n  esc to interrupt\n  GPT · /work\n",
            "trust": "Trust this folder?\n›\n  GPT · /work\n",
        }[failure]
        monkeypatch.setattr(client, "read_screen", lambda _pane: screen)
    elif failure == "process":
        monkeypatch.setattr(client, "verify_harness_identity", lambda _pane, _expected: False)
    elif failure in ("name", "final-name"):
        named_calls = 0

        def named(name: str) -> AgentIdentity:
            nonlocal named_calls
            named_calls += 1
            wrong = failure == "name" or named_calls > 1
            return AgentIdentity(name, "other" if wrong else "p1", "t1", "terminal")

        monkeypatch.setattr(client, "agent_identity", named)
    else:
        initial = replace(info, agent=None, session_agent=None, session_value=None)
        changed = info
        if failure == "terminal":
            changed = replace(info, terminal_id="replacement")
        elif failure == "workspace":
            changed = replace(info, workspace_id="other")
        elif failure == "native":
            changed = replace(info, session_agent="muse")
        else:
            initial = info
        monkeypatch.setattr(client, "pane_info", lambda _pane: changed if calls else initial)
    with pytest.raises(HerdrUnavailable, match="timed out waiting for agent startup"):
        client.start_agent("worker", "codex", info.pane_id, timeout=1)
    assert len(calls) == 1


@pytest.mark.parametrize("returncode", [0, 1])
def test_suggestion13_unavailable_optional_snapshot_preserves_native_result(
    returncode: int, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, screens = _suggestion13_timeout_client(monkeypatch, returncode=returncode)

    def unavailable(_pane: str) -> AgentPaneInfo:
        raise HerdrUnavailable("optional snapshot unavailable")

    monkeypatch.setattr(client, "pane_info", unavailable)
    if returncode == 0:
        client.start_agent("worker", "codex", info.pane_id, timeout=1)
    else:
        with pytest.raises(HerdrUnavailable, match="timed out waiting for agent startup"):
            client.start_agent("worker", "codex", info.pane_id, timeout=1)
    assert len(calls) == 1 and screens == []


def test_suggestion13_claude_start_timeout_keeps_existing_refusal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, info, calls, screens = _suggestion13_timeout_client(monkeypatch)
    with pytest.raises(HerdrUnavailable, match="timed out waiting for agent startup"):
        client.start_agent("worker", "claude", info.pane_id, timeout=1)
    assert len(calls) == 1 and screens == []


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_recorded_pane_shell_identity_rejects_every_generation_change() -> None:
    executable = os.path.realpath("/bin/bash")
    shell = subprocess.Popen(
        [executable, "--noprofile", "--norc"],
        stdin=subprocess.PIPE,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        foreground: dict[str, object] = {
            "pid": shell.pid,
            "name": "bash",
            "cmdline": executable,
            "argv": [executable],
            "executable": executable,
        }
        process_info: dict[str, object] = {
            "pane_id": "p1",
            "shell_pid": shell.pid,
            "foreground_process_group_id": shell.pid,
            "foreground_processes": [foreground],
        }
        runner = Runner({"process_info": process_info})
        client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
        identity = client.pane_shell_identity("p1")

        assert client.pane_is_same_idle_shell("p1", identity)
        mismatches = (
            replace(identity, boot_id="ffffffff-ffff-ffff-ffff-ffffffffffff"),
            replace(identity, pid=identity.pid + 1),
            replace(identity, starttime_ticks=identity.starttime_ticks + 1),
            replace(identity, executable_device=identity.executable_device + 1),
            replace(identity, executable_inode=identity.executable_inode + 1),
        )
        assert all(
            not client.pane_is_same_idle_shell("p1", item) for item in mismatches
        )

        foreground["argv"] = [os.path.realpath("/usr/bin/sleep")]
        assert not client.pane_is_same_idle_shell("p1", identity)
    finally:
        shell.terminate()
        shell.wait(timeout=5)


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_real_non_shell_process_cannot_be_adopted_as_a_pane_shell() -> None:
    executable = os.path.realpath("/usr/bin/sleep")
    process = subprocess.Popen([executable, "30"], start_new_session=True)
    try:
        process_info: dict[str, object] = {
            "pane_id": "p1",
            "shell_pid": process.pid,
            "foreground_process_group_id": process.pid,
            "foreground_processes": [{
                "pid": process.pid,
                "name": "sleep",
                "cmdline": f"{executable} 30",
                "argv": [executable, "30"],
                "executable": executable,
            }],
        }
        client = HerdrClient(
            herdr_bin="fixture-herdr", run=Runner({"process_info": process_info})
        )
        observed = client._process_identity(process.pid)
        assert observed is not None
        with pytest.raises(HerdrUnavailable, match="supported identity-bound shell"):
            client.pane_shell_identity("p1")
        assert not client.pane_is_idle_shell("p1")
        assert not client.pane_is_same_idle_shell("p1", observed[0])
    finally:
        process.terminate()
        process.wait(timeout=5)


def test_process_stat_parser_treats_comm_as_opaque_bytes() -> None:
    fields = [b"S", b"123", b"888", b"999", *([b"0"] * 15), b"987654321"]
    raw = b"456 (p\xff)\n(\x80) " + b" ".join(fields) + b"\n"
    parsed = parse_process_stat(raw)
    assert parsed is not None
    assert (
        parsed.pid,
        parsed.state,
        parsed.ppid,
        parsed.pgrp,
        parsed.session,
        parsed.starttime,
    ) == (456, "S", 123, 888, 999, 987654321)


@pytest.mark.parametrize(
    "raw",
    [
        b"456 (unterminated S 1 2 3",
        b"456 (x)S 1 2 3",
        b"456 (x) S 1 2 3",
    ],
)
def test_process_stat_parser_refuses_missing_or_truncated_boundaries(raw: bytes) -> None:
    assert parse_process_stat(raw) is None


def test_descendant_census_accepts_an_unrelated_opaque_comm(tmp_path: Path) -> None:
    ready = tmp_path / "opaque-comm-ready"
    script = r'''
import ctypes
import pathlib
import sys
import time
libc = ctypes.CDLL(None, use_errno=True)
if libc.prctl(15, ctypes.c_char_p(b"p\xff)\n(\x80"), 0, 0, 0) != 0:
    raise OSError(ctypes.get_errno(), "PR_SET_NAME")
pathlib.Path(sys.argv[1]).write_text("ready")
time.sleep(60)
'''
    leaf = subprocess.Popen((os.path.realpath("/usr/bin/sleep"), "60"))
    unrelated = subprocess.Popen((sys.executable, "-c", script, str(ready)))
    try:
        deadline = time.monotonic() + 2
        while not ready.exists() and time.monotonic() < deadline:
            time.sleep(0.005)
        assert ready.exists()
        assert HerdrClient._process_has_no_descendants(leaf.pid)
    finally:
        leaf.kill()
        unrelated.kill()
        leaf.wait(timeout=2)
        unrelated.wait(timeout=2)


def _fixture_stat(pid: int, ppid: int) -> bytes:
    return f"{pid} (bash) S {ppid} {pid} ".encode() + b"0 " * 16 + b"100 0"


def _fixture_shell(root: Path, pid: int, children: str | None) -> None:
    task = root / str(pid) / "task" / str(pid)
    task.mkdir(parents=True, exist_ok=True)
    if children is not None:
        (task / "children").write_text(children)


def test_no_descendants_fixture_children_listing(tmp_path: Path) -> None:
    _fixture_shell(tmp_path, 100, "101\n")
    assert not HerdrClient._process_has_no_descendants(100, str(tmp_path))
    _fixture_shell(tmp_path, 100, "garbage\n")
    assert not HerdrClient._process_has_no_descendants(100, str(tmp_path))
    _fixture_shell(tmp_path, 100, "")
    assert HerdrClient._process_has_no_descendants(100, str(tmp_path))
    assert not HerdrClient._process_has_no_descendants(999, str(tmp_path))


def test_no_descendants_fixture_fallback_vanishing_shapes(tmp_path: Path) -> None:
    _fixture_shell(tmp_path, 100, None)
    (tmp_path / "100" / "stat").write_bytes(_fixture_stat(100, 1))
    (tmp_path / "200").mkdir()
    (tmp_path / "200" / "stat").write_bytes(_fixture_stat(200, 300))
    assert HerdrClient._process_has_no_descendants(100, str(tmp_path))
    (tmp_path / "101").mkdir()
    (tmp_path / "101" / "stat").write_bytes(_fixture_stat(101, 100))
    assert not HerdrClient._process_has_no_descendants(100, str(tmp_path))
    (tmp_path / "101" / "stat").unlink()
    (tmp_path / "101").rmdir()
    # Empty and vanished records are processes that exited: they do not
    # block the proof. Truncated and stably malformed records that stay
    # readable are inconclusive (not idle), never "no descendants" (#1506).
    (tmp_path / "201").mkdir()
    (tmp_path / "201" / "stat").write_bytes(b"")
    assert HerdrClient._process_has_no_descendants(100, str(tmp_path))
    (tmp_path / "201" / "stat").write_bytes(_fixture_stat(201, 300))
    (tmp_path / "202").mkdir()
    assert HerdrClient._process_has_no_descendants(100, str(tmp_path))
    (tmp_path / "202").rmdir()
    (tmp_path / "201" / "stat").write_bytes(b"201 (sleep) S 1")
    assert not HerdrClient._process_has_no_descendants(100, str(tmp_path))
    (tmp_path / "201" / "stat").write_bytes(b"not a stat record")
    assert not HerdrClient._process_has_no_descendants(100, str(tmp_path))


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_process_identity_maps_pidfd_close_failure_to_unavailable(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    executable = os.path.realpath("/usr/bin/sleep")
    process = subprocess.Popen([executable, "30"], start_new_session=True)
    real_close = os.close
    injected = False

    def close_then_fail(descriptor: int) -> None:
        nonlocal injected
        real_close(descriptor)
        if not injected:
            injected = True
            raise OSError(errno.EIO, "injected pidfd close failure")

    try:
        monkeypatch.setattr("agentctl.client.os.close", close_then_fail)
        with pytest.raises(HerdrUnavailable, match="cannot close pidfd"):
            HerdrClient._process_identity(process.pid)
        assert injected is True
    finally:
        process.terminate()
        process.wait(timeout=5)


_LivenessFixture = tuple[HerdrClient, CustomProcessIdentity, ProcessStat]


def _liveness_identity() -> CustomProcessIdentity:
    return CustomProcessIdentity(1, "00000000-0000-0000-0000-000000000000", 4242, 99, 10, 11)


@pytest.fixture
def liveness_probe(monkeypatch: pytest.MonkeyPatch) -> _LivenessFixture:
    identity = _liveness_identity()
    observed = ProcessStat(pid=4242, starttime=99, ppid=1, pgrp=4242, session=4242, state="S")
    client = HerdrClient(herdr_bin="fixture-herdr", run=Runner({}))
    monkeypatch.setattr("agentctl.client.os.pidfd_open", lambda _pid: os.open(os.devnull, os.O_RDONLY), raising=False)
    monkeypatch.setattr(client, "_liveness_boot_identity", lambda: identity.boot_id)
    monkeypatch.setattr(client, "_liveness_process_stat", lambda _pid: observed)
    monkeypatch.setattr(client, "_liveness_executable_identity", lambda _pid: (10, 11))
    monkeypatch.setattr(client, "_pidfd_exited", lambda _descriptor: False)
    return client, identity, observed


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_process_liveness_tracks_a_real_child_before_and_after_kill() -> None:
    runner = Runner({})
    client = HerdrClient(herdr_bin="fixture-herdr", run=runner)
    process = subprocess.Popen([os.path.realpath("/usr/bin/sleep"), "30"])
    descriptor = os.pidfd_open(process.pid)
    try:
        observed = client._process_identity(process.pid)
        assert observed is not None
        identity = observed[0]
        assert client.process_liveness(identity) == "alive"
        process.kill()
        poller = select.poll()
        poller.register(descriptor, select.POLLIN)
        assert poller.poll(2000), "the owned child did not exit"
        # Do not reap yet: the pidfd proves death even while /proc still has a zombie.
        assert client.process_liveness(identity) == "dead"
        process.wait(timeout=5)
        assert client.process_liveness(identity) == "dead"
        assert runner.calls == []
    finally:
        os.close(descriptor)
        if process.poll() is None:
            process.kill()
        process.wait(timeout=5)


@pytest.mark.parametrize(
    ("identity", "outcome"),
    [
        (replace(_liveness_identity(), boot_id="ffffffff-ffff-ffff-ffff-ffffffffffff"), "dead"),
        (replace(_liveness_identity(), starttime_ticks=98), "dead"),
        (replace(_liveness_identity(), executable_device=9), "unknown"),
        (replace(_liveness_identity(), executable_inode=12), "unknown"),
        (replace(_liveness_identity(), version=0), "unknown"),
        (replace(_liveness_identity(), boot_id="invalid"), "unknown"),
        (replace(_liveness_identity(), pid=0), "unknown"),
        (replace(_liveness_identity(), pid=2_147_483_648), "unknown"),
        (replace(_liveness_identity(), starttime_ticks=0), "unknown"),
        (replace(_liveness_identity(), executable_inode=0), "unknown"),
    ],
)
def test_process_liveness_distinguishes_generations_from_live_image_changes(
    liveness_probe: _LivenessFixture, identity: CustomProcessIdentity, outcome: str,
) -> None:
    client, _recorded, _observed = liveness_probe
    assert client.process_liveness(identity) == outcome


@pytest.mark.parametrize("state", ["Z", "X", "x"])
def test_process_liveness_does_not_require_a_dead_process_executable(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch, state: str,
) -> None:
    client, identity, observed = liveness_probe
    monkeypatch.setattr(client, "_liveness_process_stat", lambda _pid: replace(observed, state=state))

    def no_executable(_pid: int) -> None:
        raise AssertionError("a dead process has no readable executable")

    monkeypatch.setattr(client, "_liveness_executable_identity", no_executable)
    assert client.process_liveness(identity) == "dead"


@pytest.mark.parametrize(
    ("error_number", "outcome"),
    [(errno.ESRCH, "dead"), *[(value, "unknown") for value in (
        errno.EPERM, errno.EACCES, errno.ENOSYS, errno.EINVAL, errno.EIO, errno.EINTR,
    )]],
)
def test_process_liveness_requires_a_positive_pidfd_absence_error(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch,
    error_number: int, outcome: str,
) -> None:
    client, identity, _observed = liveness_probe
    attempts = 0

    def unavailable(_pid: int) -> int:
        nonlocal attempts
        attempts += 1
        raise OSError(error_number, "injected pidfd error")

    monkeypatch.setattr("agentctl.client.os.pidfd_open", unavailable)
    assert client.process_liveness(identity) == outcome
    assert attempts == (4 if error_number == errno.EINTR else 1)


def test_process_liveness_without_pidfds_is_unknown(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, identity, _observed = liveness_probe
    monkeypatch.delattr("agentctl.client.os.pidfd_open")
    assert client.process_liveness(identity) == "unknown"


def test_process_liveness_keeps_pidfd_close_failure_unknown(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, identity, _observed = liveness_probe
    close = os.close

    def close_then_fail(descriptor: int) -> None:
        close(descriptor)
        raise OSError(errno.EIO, "injected close failure")

    monkeypatch.setattr("agentctl.client.os.close", close_then_fail)
    assert client.process_liveness(identity) == "unknown"


def test_process_liveness_retries_interrupted_pidfd_open(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, identity, _observed = liveness_probe
    calls = 0

    def interrupted(_pid: int) -> int:
        nonlocal calls
        calls += 1
        if calls == 1:
            raise InterruptedError(errno.EINTR, "injected interrupt")
        return os.open(os.devnull, os.O_RDONLY)

    monkeypatch.setattr("agentctl.client.os.pidfd_open", interrupted)
    assert client.process_liveness(identity) == "alive"
    assert calls == 2


@pytest.mark.parametrize("method", [
    "_liveness_boot_identity", "_liveness_process_stat", "_liveness_executable_identity", "_pidfd_exited",
])
@pytest.mark.parametrize("failure", [errno.EPERM, errno.EIO, errno.ENOENT, None])
def test_process_liveness_keeps_probe_errors_unknown(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch,
    method: str, failure: int | None,
) -> None:
    client, identity, _observed = liveness_probe

    def unavailable(*_args: int) -> None:
        if failure is None:
            raise ValueError("injected malformed probe")
        raise OSError(failure, "injected unreadable probe")

    monkeypatch.setattr(client, method, unavailable)
    assert client.process_liveness(identity) == "unknown"


@pytest.mark.parametrize("changed", ["boot", "stat", "image", "reused-stat", "zombie-stat"])
def test_process_liveness_refuses_changing_probe_snapshots(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch, changed: str,
) -> None:
    client, identity, observed = liveness_probe
    if changed == "boot":
        boot_ids = iter([identity.boot_id, "ffffffff-ffff-ffff-ffff-ffffffffffff"])
        monkeypatch.setattr(client, "_liveness_boot_identity", lambda: next(boot_ids))
    elif changed == "image":
        images = iter([(10, 11), (10, 12)])
        monkeypatch.setattr(client, "_liveness_executable_identity", lambda _pid: next(images))
    else:
        if changed == "reused-stat":
            first, second = replace(observed, starttime=98), observed
        elif changed == "zombie-stat":
            first, second = replace(observed, state="Z"), observed
        else:
            first, second = observed, replace(observed, starttime=100)
        snapshots = iter([first, second])
        monkeypatch.setattr(client, "_liveness_process_stat", lambda _pid: next(snapshots))
    assert client.process_liveness(identity) == "unknown"


@pytest.mark.parametrize("raw", ["", "invalid", "x" * 129, "00000000-0000-0000-0000-000000000000\0"])
def test_process_liveness_refuses_malformed_boot_reads(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch, raw: str,
) -> None:
    client, identity, _observed = liveness_probe

    def boot_file(path: str, *, encoding: str) -> io.StringIO:
        assert path == "/proc/sys/kernel/random/boot_id" and encoding == "ascii"
        return io.StringIO(raw)

    monkeypatch.setattr(client_module, "open", boot_file, raising=False)
    monkeypatch.setattr(client, "_liveness_boot_identity", HerdrClient._liveness_boot_identity)
    assert client.process_liveness(identity) == "unknown"


@pytest.mark.parametrize("raw", [
    b"", b"4242 (unterminated S 1 2 3", b"4242 (x) S 1 2 3", b"x" * 8193,
    b"4241 (x) S 1 1 1 " + b"0 " * 15 + b"99",
    b"4242 (x) S 1 1 1 " + b"0 " * 16,
])
def test_process_liveness_refuses_malformed_stat_reads(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch, raw: bytes,
) -> None:
    client, identity, _observed = liveness_probe

    def stat_file(path: str, mode: str) -> io.BytesIO:
        assert path == "/proc/4242/stat" and mode == "rb"
        return io.BytesIO(raw)

    monkeypatch.setattr(client_module, "open", stat_file, raising=False)
    monkeypatch.setattr(client, "_liveness_process_stat", HerdrClient._liveness_process_stat)
    assert client.process_liveness(identity) == "unknown"


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_process_liveness_reads_a_vanished_record_as_death_only_with_exit_proof(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch,
) -> None:
    client, identity, _observed = liveness_probe

    def gone(_pid: int) -> ProcessStat:
        raise client_module._ProcessGoneError(_pid)

    monkeypatch.setattr(client, "_liveness_process_stat", gone)
    monkeypatch.setattr(client, "_pidfd_exited", lambda _descriptor: True)
    assert client.process_liveness(identity) == "dead"
    monkeypatch.setattr(client, "_pidfd_exited", lambda _descriptor: False)
    assert client.process_liveness(identity) == "unknown"


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_liveness_process_stat_reads_a_reaped_child_as_gone() -> None:
    # Read under a condition (the child has been reaped), not a timer:
    # the dead pid's record classifies as gone, never a parse refusal (#1495).
    process = subprocess.Popen([os.path.realpath("/usr/bin/sleep"), "30"])
    try:
        own = HerdrClient._liveness_process_stat(os.getpid())
        assert own.pid == os.getpid()
        process.kill()
        process.wait(timeout=5)
        with pytest.raises(client_module._ProcessGoneError):
            HerdrClient._liveness_process_stat(process.pid)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


@pytest.mark.parametrize(
    ("flags", "outcome"),
    [(select.POLLIN, "dead"), (select.POLLIN | select.POLLHUP, "dead"),
     (select.POLLERR, "unknown"), (select.POLLNVAL, "unknown"),
     (select.POLLHUP, "unknown"), (select.POLLIN | select.POLLERR, "unknown")],
)
def test_process_liveness_requires_a_valid_pidfd_exit_event(
    liveness_probe: _LivenessFixture, monkeypatch: pytest.MonkeyPatch, flags: int, outcome: str,
) -> None:
    client, identity, _observed = liveness_probe

    class Poller:
        descriptor: int = -1

        def register(self, descriptor: int, events: int) -> None:
            assert events == select.POLLIN
            self.descriptor = descriptor

        def poll(self, timeout: int) -> list[tuple[int, int]]:
            assert timeout == 0
            return [(self.descriptor, flags)]

    monkeypatch.setattr("agentctl.client.select.poll", Poller)
    monkeypatch.setattr(client, "_pidfd_exited", HerdrClient._pidfd_exited)
    assert client.process_liveness(identity) == outcome


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_real_supported_shell_with_background_descendant_is_not_idle() -> None:
    executable = os.path.realpath("/bin/bash")
    shell = subprocess.Popen(
        [executable, "--noprofile", "--norc"], stdin=subprocess.PIPE,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        text=True, start_new_session=True,
    )
    try:
        assert shell.stdin is not None
        shell.stdin.write("/usr/bin/sleep 30 & wait\n")
        shell.stdin.flush()
        def child_exists() -> bool:
            return _proc_child_exists(Path("/proc"), shell.pid)

        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not child_exists():
            time.sleep(0.01)
        assert child_exists(), "background child did not start"
        process_info: dict[str, object] = {
            "pane_id": "p1",
            "shell_pid": shell.pid,
            "foreground_process_group_id": shell.pid,
            "foreground_processes": [{
                "pid": shell.pid, "name": "bash", "cmdline": executable,
                "argv": [executable], "executable": executable,
            }],
        }
        client = HerdrClient(
            herdr_bin="fixture-herdr", run=Runner({"process_info": process_info})
        )
        identity = client.pane_shell_identity("p1")
        assert not client.pane_is_idle_shell("p1")
        assert not client.pane_is_same_idle_shell("p1", identity)
    finally:
        try:
            os.killpg(shell.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        shell.wait(timeout=5)


def test_recorded_custom_process_identity_survives_atomic_executable_replacement(
    tmp_path: Path,
) -> None:
    executable = tmp_path / "muse"
    replacement = tmp_path / "muse.new"
    shutil.copyfile("/bin/sh", executable)
    executable.chmod(0o700)
    client = HerdrClient(herdr_bin="fixture-herdr", run=Runner({}))
    first = _start_waiting_copy(executable)
    second: subprocess.Popen[bytes] | None = None
    try:
        metadata = executable.stat()
        first_info = ProcessInfo(
            pane_id="p1", shell_pid=1, foreground_pgid=first.pid,
            foreground=((first.pid, "muse", str(executable), str(executable), None),),
        )
        identity = client._pane_process_identity(
            first_info, str(executable),
            launch_image=(metadata.st_dev, metadata.st_ino),
        )
        assert isinstance(identity, CustomProcessIdentity)
        assert client._pane_process_identity(first_info, str(executable)) == identity

        shutil.copyfile("/bin/sh", replacement)
        replacement.chmod(0o700)
        os.replace(replacement, executable)

        assert os.readlink(f"/proc/{first.pid}/exe").endswith(" (deleted)")
        assert client._pane_process_identity(first_info, None, identity) == identity
        assert client._pane_process_identity(first_info, str(executable)) is None

        altered_identities = (
            replace(identity, pid=identity.pid + 1),
            replace(identity, starttime_ticks=identity.starttime_ticks + 1),
            replace(identity, boot_id="ffffffff-ffff-ffff-ffff-ffffffffffff"),
            replace(identity, executable_device=identity.executable_device + 1),
            replace(identity, executable_inode=identity.executable_inode + 1),
        )
        assert all(
            client._pane_process_identity(first_info, None, altered) is None
            for altered in altered_identities
        )
        wrong_group = ProcessInfo(
            pane_id="p1", shell_pid=1, foreground_pgid=first.pid + 1,
            foreground=first_info.foreground,
        )
        assert client._pane_process_identity(wrong_group, None, identity) is None
        duplicated = ProcessInfo(
            pane_id="p1", shell_pid=1, foreground_pgid=first.pid,
            foreground=first_info.foreground * 2,
        )
        assert client._pane_process_identity(duplicated, None, identity) is None

        second = _start_waiting_copy(executable)
        second_info = ProcessInfo(
            pane_id="p1", shell_pid=1, foreground_pgid=second.pid,
            foreground=((second.pid, "muse", str(executable), str(executable), None),),
        )
        assert client._pane_process_identity(second_info, None, identity) is None
    finally:
        for process in (first, second):
            if process is not None and process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
