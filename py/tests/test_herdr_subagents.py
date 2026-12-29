"""Lifecycle regressions for visible subagents, including failures and ownership changes."""
from __future__ import annotations

import copy
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Callable
from dataclasses import replace
from pathlib import Path
from typing import cast

import pytest

from agentctl import agent as delivery
from agentctl import orientation
from agentctl.client import (
    AgentIdentity, AgentPaneInfo, CustomProcessIdentity, HerdrClient,
    MuseHookPretrust, MusePretrustReport, Pane, PaneShellProof,
)
from agentctl.errors import (
    AgentDeliveryError, AgentPending, HerdrUnavailable, InputExpectationFailed,
)
from agentctl.profiles import LaunchEnv, _launch_env
from agentctl.submission import PromptNotStaged
from agentctl.subagents import (
    ManagedAgents, _GuardedTerminal, _WorkspaceClient, environment_entries, harness_arguments,
)
import agentctl.legacy_cli as cli
import agentctl.codex_goal as native_goal
import agentctl.subagents as subagents_module


#: Muse's plugin-hooks trust dialog, as the installed Muse draws it (#1932).
HOOKS_TRUST_DIALOG_TEXT = (
    "Review plugin hooks\n"
    "39 new or changed hooks need your trust.\n"
    "Hooks run commands on your machine when their event matches.\n"
    "Approval follows the declaration, including after script updates.\n"
    "\n\n\n"
    "⟩ 1. Review hooks\n"
    "  2. Trust all and continue\n"
    "  3. Continue without trusting\n"
    "Up/Down to choose, Enter to confirm. Esc continues without trusting.\n"
)


def oriented(name: str, brief: str, manager: str | None = None) -> str:
    """A fresh brief as typed: the one-time orientation (owner 358) above it.

    The renderer's bytes are pinned as literals in
    test_agentctl_orientation; lifecycle cases use it so they keep
    asserting the exact submission rather than settling for a suffix.
    """
    return orientation.with_brief(
        orientation.render(name, manager, orientation.DEFAULT_MARKERS), brief)


class FakeManagedClient:
    def __init__(self) -> None:
        #: The Herdr binary printed commands pin (#3000).
        self.herdr_bin = "herdr"
        self.workspace: str | None = None
        self.infos: dict[str, AgentPaneInfo] = {}
        self.presentations: list[Pane] = []
        self.launched: list[tuple[str, str, str, tuple[str, ...]]] = []
        self.moved_named_panes: dict[str, str] = {}
        self.moves: list[tuple[str, str, str]] = []
        self.environments: list[tuple[str, ...]] = []
        self.launch_shell_lines: list[tuple[str, str]] = []
        self.closed: list[str] = []
        self.ended: list[CustomProcessIdentity] = []
        self.submitted: list[str] = []
        self.panes_calls = 0
        self.pane_info_calls = 0
        self.serial = 0
        self.offline = False
        self.fail_start = False
        self.custom_dies_after_report = False
        self.custom_fails_after_observation = False
        self.custom_running = False
        self.custom_at_idle_shell = True
        #: Muse plugin-hooks trust dialog simulation (#1932): when set, a
        #: muse launch sits at the dialog until the launch answers it.
        self.hooks_dialog = False
        self.hooks_answers: list[tuple[str, int]] = []
        #: Hook pre-trust simulation (#1972): a successful pre-trust means
        #: the launch never sits at the dialog at all.
        self.pretrust_calls: list[tuple[str, ...]] = []
        self.pretrust_cwds: list[str | None] = []
        self.pretrust_fail = False
        self.pretrusted = False
        #: Panes whose visible screen is the dialog right now (candidate flow).
        self.dialog_panes: set[str] = set()
        #: Text staged in each pane's composer by a verified submission.
        self.staged: dict[str, str] = {}
        self.custom_identity = CustomProcessIdentity(
            version=1, boot_id="00000000-0000-0000-0000-000000000000",
            pid=200, starttime_ticks=200, executable_device=1, executable_inode=2,
        )
        self.foreign_shell_identity = CustomProcessIdentity(
            version=1, boot_id="11111111-2222-3333-4444-555555555555",
            pid=100, starttime_ticks=100, executable_device=3, executable_inode=4,
        )
        self.labels: dict[str, str] = {}
        #: Foreground harness pid per pane; a test replaces the harness by changing it.
        self.harness_pids: dict[str, int] = {}
        self.expect_supported = False
        #: Called with the pane id immediately before each input effect reaches the pane.
        self.before_effect: Callable[[str], None] | None = None
        self.expected_terminals: list[str | None] = []
        #: Text each pane has shown in its scrollback.
        self.transcripts: dict[str, list[str]] = {}
        #: One-shot: input addressed to the key pane is written to the value pane instead.
        self.redirect_once: dict[str, str] = {}
        self.keys_sent: list[tuple[str, str]] = []
        #: ``/proc/PID/cmdline`` of pinned harness processes, by pid; absent reads fail.
        self.command_lines: dict[int, tuple[str, ...]] = {}
        #: Panes Herdr restored as entries with no process behind them (#2662).
        self.gone_entries: set[str] = set()
        #: Orphaned harness pids per pane, as the client proof scripts them (#1603).
        self.orphaned_harness: dict[str, tuple[int, ...]] = {}

    def workspace_id_for_label(self, label: str) -> str | None:
        if label == "project-agents":
            return "w-project"
        assert label == "subagents"
        return self.workspace

    def workspace_label(self, workspace_id: str) -> str:
        if workspace_id == "w-project":
            return "project-agents"
        assert workspace_id == "w1"
        return "subagents"

    def create_workspace(
        self, *, label: str, cwd: str, environment: tuple[str, ...] = (),
    ) -> tuple[str, str, str]:
        self.workspace = "w1"
        tab = self.create_tab(
            workspace_id="w1", label=label, cwd=cwd, environment=environment
        )
        return "w1", tab, self.presentations[-1].pane_id

    def create_tab(
        self, *, workspace_id: str, label: str, cwd: str,
        environment: tuple[str, ...] = (),
    ) -> str:
        self.environments.append(tuple(environment))
        self.serial += 1
        tab, pane = f"w1:t{self.serial}", f"w1:p{self.serial}"
        self.presentations.append(Pane(pane, tab, workspace_id))
        self.labels[tab] = label
        self.infos[pane] = AgentPaneInfo(
            pane, workspace_id, cwd, None, "unknown", None, None,
            terminal_id=f"term-{self.serial}", tab_id=tab,
        )
        return tab

    def rename_tab(self, tab_id: str, label: str) -> None:
        self.labels[tab_id] = label

    def tab_label(self, tab_id: str) -> str:
        if self.offline:
            raise HerdrUnavailable("server unavailable")
        return self.labels[tab_id]

    def tab_labels(self, workspace_id: str) -> dict[str, str]:
        return {pane.tab_id: self.labels.get(pane.tab_id, "") for pane in self.presentations
                if pane.workspace_id == workspace_id}

    def agent_names(self) -> dict[str, str]:
        names = {entry[0]: entry[2] for entry in self.launched}
        names.update(self.moved_named_panes)
        live = {pane.pane_id for pane in self.presentations}
        return {name: pane for name, pane in names.items() if pane in live}

    def agent_identity(self, name: str) -> AgentIdentity:
        pane_id = self.agent_pane(name)
        tab = next((pane.tab_id for pane in self.presentations if pane.pane_id == pane_id), None)
        return AgentIdentity(name, pane_id, tab, self.infos[pane_id].terminal_id)

    def rename_agent(self, pane_id: str, name: str) -> None:
        self.launched = [(name if entry[2] == pane_id else entry[0], *entry[1:])
                         for entry in self.launched]
        for old, pane in list(self.moved_named_panes.items()):
            if pane == pane_id:
                del self.moved_named_panes[old]
                self.moved_named_panes[name] = pane

    def harness_identity(self, pane_id: str, kind: str = "") -> CustomProcessIdentity | None:
        if self.infos[pane_id].agent is None:
            return None
        pid = self.harness_pids.setdefault(pane_id, 300 + len(self.harness_pids))
        return CustomProcessIdentity(
            version=1, boot_id="00000000-0000-0000-0000-000000000000",
            pid=pid, starttime_ticks=pid, executable_device=5, executable_inode=6,
        )

    def process_command_line(self, expected: CustomProcessIdentity) -> tuple[str, ...] | None:
        return self.command_lines.get(expected.pid)

    def foreground_session(self, pane_id: str, harness: str) -> str | None:
        if self.infos[pane_id].agent != harness:
            return None
        pid = self.harness_pids.get(pane_id)
        argv = () if pid is None else self.command_lines.get(pid, ())
        from agentctl.client import _argv_session
        return _argv_session(harness, list(argv))

    def verify_harness_identity(self, pane_id: str, expected: CustomProcessIdentity) -> bool:
        return (pane_id in self.infos and self.infos[pane_id].agent is not None
                and self.harness_pids.get(pane_id) == expected.pid)

    def orphaned_harness_processes(
        self, pane_id: str, harness: str, pinned: CustomProcessIdentity,
    ) -> tuple[int, ...]:
        del harness, pinned
        return self.orphaned_harness.get(pane_id, ())

    def input_expect_supported(self) -> bool:
        return self.expect_supported

    def _effect(self, pane_id: str, expect_terminal: str | None) -> None:
        if self.before_effect is not None:
            self.before_effect(pane_id)
        self.expected_terminals.append(expect_terminal)
        if expect_terminal is not None and self.infos[pane_id].terminal_id != expect_terminal:
            raise InputExpectationFailed(
                f'agent prompt {pane_id}: {{"error":{{"code":"expectation_failed"}}}}'
            )

    def agent_prompt(self, pane_id: str, text: str, *, expect_terminal: str | None = None) -> None:
        self._effect(pane_id, expect_terminal)
        assert pane_id in self.infos
        written = self.redirect_once.pop(pane_id, pane_id)
        self.submitted.append(text)
        self.transcripts.setdefault(written, []).append(text)

    def create_tab_with_pane(
        self, *, workspace_id: str, label: str, cwd: str,
        environment: tuple[str, ...] = (),
    ) -> tuple[str, str]:
        tab = self.create_tab(
            workspace_id=workspace_id, label=label, cwd=cwd,
            environment=environment,
        )
        return tab, self.presentations[-1].pane_id

    def prepare_launch_shell(self, pane_id: str, command_line: str, *, timeout: float) -> None:
        assert timeout > 0
        assert not any(launch[2] == pane_id for launch in self.launched), "line must precede the harness"
        self.launch_shell_lines.append((pane_id, command_line))

    def start_agent(self, name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float) -> None:
        assert timeout > 0
        self.launched.append((name, kind, pane_id, arguments))
        if self.fail_start:
            raise HerdrUnavailable("trust prompt needs attention")
        conversation = (arguments[arguments.index("--session-id") + 1] if "--session-id" in arguments
                        else arguments[arguments.index("--resume") + 1] if "--resume" in arguments
                        else arguments[arguments.index("resume") + 1] if "resume" in arguments
                        else f"session-{self.serial}")
        self.infos[pane_id] = replace(self.infos[pane_id], agent=kind, status="idle", session_agent=kind, session_value=conversation)

    def pretrust_muse_hooks(
        self, environment: tuple[str, ...] = (), *, cwd: str | None = None,
    ) -> MusePretrustReport:
        self.pretrust_calls.append(tuple(environment))
        self.pretrust_cwds.append(cwd)
        if self.pretrust_fail:
            return MusePretrustReport((), ("muse plugins list: exploded",))
        self.pretrusted = True
        return MusePretrustReport(
            (MuseHookPretrust("ours", "plugin:ours:hook:new", "sha256:new"),), (),
        )

    def start_pane_agent(
        self, name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
        on_observed: Callable[[CustomProcessIdentity], None] | None = None,
        hooks_trust: str | None = None,
        on_hooks_trust: object = None,
        on_hooks_trust_refused: object = None,
    ) -> CustomProcessIdentity:
        assert timeout > 0
        self.launched.append((name, kind, pane_id, arguments))
        self.custom_running = True
        if self.hooks_dialog and not self.pretrusted and hooks_trust is not None:
            # The real client answers the dialog during launch (#1932).
            self.hooks_answers.append((hooks_trust, 39))
            if callable(on_hooks_trust):
                on_hooks_trust(hooks_trust, 39)
        if on_observed is not None:
            on_observed(self.custom_identity)
        if self.custom_fails_after_observation:
            raise HerdrUnavailable("trust prompt requires human attention")
        self.infos[pane_id] = replace(
            self.infos[pane_id], agent=kind, status="idle",
        )
        self.custom_running = not self.custom_dies_after_report
        return self.custom_identity

    def verify_custom_harness(
        self, pane_id: str, kind: str,
        expected_identity: CustomProcessIdentity | None = None,
    ) -> None:
        if (self.infos[pane_id].agent not in (None, kind) or not self.custom_running
                or (expected_identity is not None
                    and expected_identity != self.custom_identity)):
            raise HerdrUnavailable("custom harness is not the foreground process")

    def pane_is_idle_shell(self, pane_id: str) -> bool:
        assert pane_id in self.infos
        return self.custom_at_idle_shell

    def pane_shell_identity(self, pane_id: str) -> CustomProcessIdentity:
        assert pane_id in self.infos
        return self.foreign_shell_identity

    def pane_is_same_idle_shell(
        self, pane_id: str, expected: CustomProcessIdentity,
    ) -> bool:
        assert pane_id in self.infos
        return self.custom_at_idle_shell and expected == self.foreign_shell_identity

    def pane_idle_shell_identity(self, pane_id: str) -> PaneShellProof | None:
        assert pane_id in self.infos
        if not self.custom_at_idle_shell:
            return None
        return PaneShellProof(
            self.foreign_shell_identity, str(Path("/bin/bash").resolve())
        )

    def agent_pane(self, name: str) -> str:
        if name in self.moved_named_panes:
            return self.moved_named_panes[name]
        matches = [entry[2] for entry in self.launched if entry[0] == name]
        if self.offline or not matches:
            raise HerdrUnavailable("server unavailable or named agent missing")
        return matches[-1]

    def agent_entry_gone(self, name: str, pane_id: str) -> bool:
        # Keyed on the name, as real Herdr is: once a launch moves the
        # name to a new pane this proof is gone with it (#2662 review).
        try:
            return self.agent_pane(name) == pane_id and pane_id in self.gone_entries
        except Exception:
            return False

    def pane_process_missing(self, pane_id: str) -> bool:
        return pane_id in self.gone_entries

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        self.pane_info_calls += 1
        if self.offline:
            raise HerdrUnavailable("server unavailable")
        return self.infos[pane_id]

    def panes(self, workspace_id: str | None = None) -> tuple[Pane, ...]:
        self.panes_calls += 1
        if self.offline:
            raise HerdrUnavailable("server unavailable")
        return tuple(
            pane for pane in self.presentations
            if workspace_id is None or pane.workspace_id == workspace_id
        )

    def move_pane_to_new_tab(
        self, pane_id: str, *, workspace_id: str, tab_label: str,
    ) -> Pane:
        source = next(
            (pane for pane in self.presentations if pane.pane_id == pane_id), None
        )
        if source is None:
            raise HerdrUnavailable("missing source pane")
        self.presentations.remove(source)
        moved = Pane("w-project:p1", "w-project:t1", workspace_id)
        self.presentations.append(moved)
        self.labels[moved.tab_id] = tab_label
        old = self.infos.pop(pane_id)
        self.infos[moved.pane_id] = replace(
            old, pane_id=moved.pane_id, workspace_id=workspace_id, tab_id=moved.tab_id,
        )
        if pane_id in self.harness_pids:
            self.harness_pids[moved.pane_id] = self.harness_pids.pop(pane_id)
        self.moved_named_panes[tab_label] = moved.pane_id
        self.moves.append((pane_id, workspace_id, tab_label))
        return moved

    def prompt_agent(self, pane_id: str, text: str, *, terminal: object = None) -> None:
        if terminal is not None:
            cast(_GuardedTerminal, terminal).native_prompt(pane_id, text)
            return
        assert pane_id in self.infos
        self.submitted.append(text)

    def wait_agent_status(self, pane_id: str, status: str, timeout_ms: int) -> None:
        assert pane_id in self.infos and status == "working" and timeout_ms > 0

    def read(self, pane_id: str, *, source: str, lines: int) -> str:
        assert pane_id in self.infos and lines > 0
        if pane_id in self.dialog_panes and source == "visible":
            return HOOKS_TRUST_DIALOG_TEXT
        if source == "visible" and self.infos[pane_id].agent == "muse":
            # A launched Muse rests at its composer, which brief
            # delivery waits to see (#1932).
            return self.read_screen(pane_id)
        return "" if source == "recent-unwrapped" else "human and coordinator transcript\n"

    def answer_hooks_trust_dialog(
        self, pane_id: str, decision: str, *, deadline: float,
    ) -> int | None:
        assert pane_id in self.infos and decision in ("decline", "trust")
        if pane_id not in self.dialog_panes:
            return None
        self.dialog_panes.discard(pane_id)
        self.hooks_answers.append((decision, 39))
        return 39

    def read_scrollback(self, pane_id: str) -> str:
        assert pane_id in self.infos
        # A harness draws typed input as a user turn after its input marker,
        # above a real composer frame holding any staged text (#1596
        # readback-composer-raw-clients): read-back must tell the two apart.
        harness = self.infos[pane_id].agent
        if harness not in ("claude", "codex", "muse"):
            return "\n".join("❯ " + entry.replace("\n", "\n  ")
                             for entry in self.transcripts.get(pane_id, []))
        marker = "›" if harness == "codex" else "❯"
        turns = "\n".join(f"{marker} " + entry.replace("\n", "\n  ")
                          for entry in self.transcripts.get(pane_id, []))
        staged = self.staged.get(pane_id, "").replace("\n", "\n  ")
        if harness in ("claude", "muse"):
            composer = f"❯ {staged}" if staged else "❯"
            footer = "kiki · xhigh · /work/project · YOLO" if harness == "muse" else "footer"
            return ((turns + "\n" if turns else "")
                    + f"────────────────\n{composer}\n────────────────\n{footer}\n")
        composer = f"» {staged}" if staged else "»"
        return ((turns + "\n\n" if turns else "")
                + f"{composer}\n\n  GPT default · /work/project\n")

    def close_tab(self, tab_id: str) -> None:
        self.closed.append(tab_id)
        self.presentations = [pane for pane in self.presentations if pane.tab_id != tab_id]

    def close_pane(self, pane_id: str) -> None:
        tab = next(pane.tab_id for pane in self.presentations if pane.pane_id == pane_id)
        self.closed.append(tab)
        self.presentations = [pane for pane in self.presentations if pane.pane_id != pane_id]

    def end_harness(self, identity: CustomProcessIdentity, timeout: float) -> bool:
        self.ended.append(identity)
        return True

    def wait_harness_exit(
        self, identity: CustomProcessIdentity | None,
        sessions: tuple[str, ...] | list[str], timeout: float,
    ) -> bool:
        # The real wait over the real /proc scan (#3194): the pane is fake,
        # the session writers a test spawns are not.
        return HerdrClient().wait_harness_exit(identity, sessions, timeout)

    def focus_pane(self, pane_id: str) -> None:
        assert pane_id in self.infos

    def report_agent_session(self, name: str, pane_id: str, kind: str, session_id: str) -> None:
        assert self.agent_pane(name) == pane_id
        self.infos[pane_id] = replace(self.infos[pane_id], session_agent=kind, session_value=session_id)

    def read_screen(self, pane_id: str) -> str:
        assert pane_id in self.infos
        turns = "".join(f"❯ {entry}\n" for entry in self.transcripts.get(pane_id, []))
        staged = self.staged.get(pane_id, "")
        return (
            "Muse Code 1.4.24\n" + turns
            + "────────────────\n" + (f"❯ {staged}" if staged else "❯")
            + "\n────────────────\nkiki · xhigh · /work/project · YOLO\n"
        )

    def send_text(self, pane_id: str, text: str, *, expect_terminal: str | None = None) -> None:
        self._effect(pane_id, expect_terminal)
        assert pane_id in self.infos
        if text.startswith("\x1b[200~") and text.endswith("\x1b[201~"):
            text = text[len("\x1b[200~"):-len("\x1b[201~")]
        self.staged[pane_id] = text

    def send_keys(self, pane_id: str, keys: str, *, expect_terminal: str | None = None) -> None:
        if keys != "esc":
            self._effect(pane_id, expect_terminal)
        assert pane_id in self.infos and keys in ("Enter", "esc")
        self.keys_sent.append((pane_id, keys))
        if keys == "Enter" and self.staged.get(pane_id):
            # The harness takes the staged prompt as a user turn.
            self.transcripts.setdefault(pane_id, []).append(self.staged.pop(pane_id))
            self.submitted.append(self.transcripts[pane_id][-1])


def own_process_tree() -> list[int]:
    """This test process and its descendants. The live-holder scan reads the
    real /proc, and a fake's short session id ("session-1") can match any
    same-uid process on a shared host; a test's holders are its own children,
    so the scan sees only those."""
    parents: dict[int, int] = {}
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            stat = Path(f"/proc/{name}/stat").read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        parents[int(name)] = int(stat[stat.rindex(")") + 2:].split()[1])
    tree = {os.getpid()}
    grew = True
    while grew:
        grew = False
        for pid, parent in parents.items():
            if parent in tree and pid not in tree:
                tree.add(pid)
                grew = True
    return sorted(tree)


def setup(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[ManagedAgents, FakeManagedClient]:
    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    monkeypatch.setattr(subagents_module, "_proc_pids", own_process_tree)
    fake = FakeManagedClient()
    def goal(_session: str, _command: object = None, *, timeout: float = 30.0) -> dict[str, object] | None:
        objectives = [text[6:] for text in fake.submitted if text.startswith("/goal ")]
        return {"status": "active", "objective": objectives[-1]} if objectives else None
    monkeypatch.setattr(native_goal, "get_goal", goal)
    return ManagedAgents(cast(HerdrClient, fake), tmp_path / "registry"), fake


def _nested_v2_record(flat: dict[str, object]) -> dict[str, object]:
    """Encode one historical flat fixture in the canonical launch-only v2 shape."""
    arguments = cast(list[str], flat["arguments"])
    return {
        "schema": "agentctl-session/v2",
        "name": flat["name"],
        "token": flat["token"],
        "created_at": flat["created_at"],
        "lifecycle": flat["lifecycle"],
        "launch": {
            "schema": "agentctl-launch/v1",
            "harness": flat["harness"],
            "cwd": flat["cwd"],
            "adapter": flat["adapter"],
            "mode": flat["mode"],
            "backend": flat["backend"],
            "model": flat["model"],
            "resume": flat["resume"],
            "profile": None,
            "argv": [flat["harness"], *arguments],
            "environment_names": [],
            "runtime_home": flat["runtime_home"],
            "runtime_ownership": "owned",
            "executable": None,
        },
        "workspace_id": flat["workspace_id"],
        "tab_id": flat["tab_id"],
        "pane_id": flat["pane_id"],
        "session_agent": flat["session_agent"],
        "session_value": flat["session_value"],
        "startup_warning": flat["startup_warning"],
        "effective_reasoning_effort": flat["effective_reasoning_effort"],
        "error": flat["error"],
        "goal": flat["goal"],
        "goal_delivery": flat["goal_delivery"],
        "goal_session_id": flat["goal_session_id"],
        "goal_command": flat["goal_command"],
        "goal_messages": flat["goal_messages"],
        "goal_message_id": flat["goal_message_id"],
        "paused": flat["paused"],
        "pane_reported_by_agentctl": flat["pane_reported_by_agentctl"],
        "custom_process_identity": flat["custom_process_identity"],
        "foreign_shell_identity": flat["foreign_shell_identity"],
        "runner_identity": None,
        "extensions": {},
    }


def _team_launch_env() -> LaunchEnv:
    return LaunchEnv("/team/it's/env.sh", ("/team/bin", "/team/extra"))


def test_launch_env_line_precedes_the_harness_and_codex_skips_its_login_shell(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.launch_env_override = _team_launch_env()
    status = manager.start("one", cwd=str(tmp_path), harness="codex")
    assert status["lifecycle"] == "running"
    assert fake.launch_shell_lines == [(
        cast(str, status["pane_id"]),
        " export BASH_ENV='/team/it'\\''s/env.sh' PATH='/team/bin:/team/extra':\"$PATH\"",
    )]
    arguments = fake.launched[0][3]
    assert ("-c", "allow_login_shell=false") in zip(arguments, arguments[1:])


def test_launch_env_without_path_prepend_keeps_codex_login_shell_and_absent_types_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.launch_env_override = LaunchEnv("/team/env.sh", ())
    manager.start("one", cwd=str(tmp_path), harness="codex")
    assert [line for _pane, line in fake.launch_shell_lines] == [" export BASH_ENV='/team/env.sh'"]
    assert not any("allow_login_shell" in item for item in fake.launched[0][3])
    plain, plain_fake = setup(tmp_path / "plain", monkeypatch)
    plain.launch_env_override = False
    (tmp_path / "plain").mkdir()
    plain.start("one", cwd=str(tmp_path / "plain"), harness="codex")
    assert plain_fake.launch_shell_lines == []


def test_launch_env_parsing_matches_the_rust_edition() -> None:
    parsed = _launch_env({"env_file": "/team/env.sh", "path_prepend": ["/team/bin", "/team/more"]})
    assert parsed == LaunchEnv("/team/env.sh", ("/team/bin", "/team/more"))
    assert parsed.shell_line() == " export BASH_ENV='/team/env.sh' PATH='/team/bin:/team/more':\"$PATH\""
    assert _launch_env(None) is None
    for bad, needle in [
        ("x", "must be an object"),
        ({}, "must set env_file"),
        ({"path": ["/a"]}, "unknown key"),
        ({"env_file": "relative/env.sh"}, "absolute path"),
        ({"env_file": "/a\nb"}, "absolute path"),
        ({"path_prepend": "/a"}, "array"),
        ({"path_prepend": []}, "1-16"),
        ({"path_prepend": ["/a:/b"]}, "without ':'"),
        ({"path_prepend": ["bin"]}, "absolute"),
        ({"path_prepend": ["/a", "/a"]}, "twice"),
    ]:
        with pytest.raises(AgentDeliveryError, match=re.escape(needle)):
            _launch_env(bad)


def test_named_workers_share_workspace_but_never_reuse_tabs(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    first = manager.start("one", cwd=str(tmp_path), harness="codex", brief="start here")
    second = manager.start("two", cwd=str(tmp_path), harness="claude", model="selected-model")
    assert first["workspace_id"] == second["workspace_id"] == "w1"
    assert first["pane_id"] != second["pane_id"]
    assert fake.submitted == [oriented("one", "start here")]
    assert fake.launched[0][3] == ("--no-alt-screen",)
    assert fake.launched[1][3] == ("--session-id", cast(dict[str, str], second["native_session"])["value"], "--model", "selected-model")
    assert [item["name"] for item in manager.list()] == ["one", "two"]
    with pytest.raises(AgentDeliveryError, match="already registered"):
        manager.start("one", cwd=str(tmp_path))
    assert len(fake.launched) == 2


def test_project_workspace_selects_destination_and_rejects_override(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.project_workspace = "project-agents"
    status = manager.start("worker", cwd=str(tmp_path), harness="codex")
    assert status["workspace_id"] == "w-project"
    assert status["agent_status"] == "idle"
    assert fake.presentations[0].workspace_id == "w-project"

    rejected, rejected_fake = setup(tmp_path / "mismatch", monkeypatch)
    rejected.project_workspace = "project-agents"
    with pytest.raises(AgentDeliveryError, match="project configuration requires"):
        rejected.start(
            "worker", cwd=str(tmp_path), harness="codex", workspace_id="w1",
        )
    assert rejected_fake.launched == []
    assert rejected_fake.presentations == []


@pytest.mark.parametrize("project_workspace", [None, "project-agents"])
def test_managed_legacy_workspace_binding_is_accepted_without_rewrite(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    project_workspace: str | None,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.project_workspace = project_workspace
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    record = manager.get("worker")
    record.session_agent = record.session_value = None
    manager._save(record)
    assert record.pane_id is not None
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], session_agent=None, session_value=None,
    )
    manager.send("worker", "create binding")
    target = manager.registry / "agents" / "worker" / "queue" / "target.json"
    document = json.loads(target.read_text(encoding="utf-8"))
    document["expected_workspace"] = "legacy-project"
    target.write_text(json.dumps(document, sort_keys=True) + "\n", encoding="utf-8")
    before = target.read_bytes()

    assert manager.status("worker")["agent_status"] == "idle"
    manager.send("worker", "legacy compatible")
    assert fake.submitted[-1] == "legacy compatible"
    assert target.read_bytes() == before
    manager.drain("worker")
    assert target.read_bytes() == before
    manager.goal("worker", "legacy compatible goal")
    assert fake.submitted[-1] == "/goal legacy compatible goal"
    assert target.read_bytes() == before


def test_legacy_cli_workspace_pin_is_exact(tmp_path: Path) -> None:
    queue = tmp_path / "queue"
    pinned = delivery.Target(
        pane_id="w1:p1", expected_agent="codex",
        expected_workspace="legacy-project", expected_cwd=str(tmp_path),
    )
    delivery._bind_queue(str(queue), pinned)
    unpinned = replace(pinned, expected_workspace=None)
    with pytest.raises(AgentDeliveryError, match="refusing different target"):
        delivery._validate_existing_binding(str(queue), unpinned)


def test_move_preserves_process_and_commits_new_herdr_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    manager.send("worker", "establish queue binding")
    manager.project_workspace = "project-agents"

    launches = list(fake.launched)
    moved = manager.move_to_project_workspace("worker")
    assert moved["moved"] is True
    assert moved["recovered"] is False
    assert moved["previous_pane_id"] == "w1:p1"
    assert moved["pane_id"] == "w-project:p1"
    assert moved["tab_id"] == "w-project:t1"
    assert moved["workspace_id"] == "w-project"
    assert moved["agent_status"] == "idle"
    assert fake.moves == [("w1:p1", "w-project", "worker")]
    assert fake.launched == launches

    record = manager.get("worker")
    assert record.pane_id == "w-project:p1"
    assert record.tab_id == "w-project:t1"
    assert record.workspace_id == "w-project"
    assert manager.read("worker", lines=10) == "human and coordinator transcript\n"

    already_there = manager.move_to_project_workspace("worker")
    assert already_there["moved"] is False
    assert fake.moves == [("w1:p1", "w-project", "worker")]


def test_move_recovers_only_with_durable_intent_and_rebinds_delivery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    sessionless = manager.get("worker")
    sessionless.session_agent = sessionless.session_value = None
    manager._save(sessionless)
    assert sessionless.pane_id is not None
    fake.infos[sessionless.pane_id] = replace(
        fake.infos[sessionless.pane_id], session_agent=None, session_value=None,
    )
    manager.send("worker", "before move")
    manager.project_workspace = "project-agents"
    record = manager.get("worker")

    fake.move_pane_to_new_tab(
        record.pane_id or "", workspace_id="w-project", tab_label="worker",
    )
    with pytest.raises(AgentDeliveryError, match="no durable move intent"):
        manager.move_to_project_workspace("worker")

    manager._write_move_intent(record, "w-project")
    pending = manager.status("worker")
    assert pending["move_pending"] is True
    assert pending["probe_error"] == (
        "move of 'worker' is incomplete; rerun `agentctl move worker`"
    )
    with pytest.raises(AgentDeliveryError, match="move is incomplete"):
        manager.stop("worker")
    replacement = replace(record.target(), pane_id="w-project:p1")
    delivery._atomic_json(
        str(manager.registry / "agents" / "worker" / "queue" / "target.json"),
        delivery._binding(replacement),
    )
    recovered = manager.move_to_project_workspace("worker")
    assert recovered["recovered"] is True
    manager.send("worker", "after recovery")
    assert fake.submitted[-1] == "after recovery"
    assert not (manager.registry / "agents" / "worker" / "move.json").exists()


def test_stale_completed_move_intent_is_row_local_and_rerun_clears_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    before = manager.get("worker")
    manager.project_workspace = "project-agents"
    manager.move_to_project_workspace("worker")
    manager._write_move_intent(before, "w-project")

    status = manager.status("worker")
    assert status["move_pending"] is True
    assert status["probe_error"] == (
        "move of 'worker' is incomplete; rerun `agentctl move worker`"
    )
    rows = manager.list()
    assert len(rows) == 1
    assert rows[0]["name"] == "worker"
    assert "rerun `agentctl move worker`" in str(rows[0]["probe_error"])

    repeated = manager.move_to_project_workspace("worker")
    assert repeated["moved"] is False
    assert not (manager.registry / "agents" / "worker" / "move.json").exists()

    delivery._atomic_json(str(manager.registry / "agents" / "worker" / "move.json"), {})
    invalid = manager.status("worker")
    assert invalid["agent_status"] == "unknown"
    assert "rerun `agentctl move worker`" in str(invalid["probe_error"])
    assert len(manager.list()) == 1


def test_pending_move_can_finish_after_workspace_policy_is_removed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    manager.project_workspace = "project-agents"
    manager._write_move_intent(record, "w-project")
    manager.project_workspace = None

    moved = manager.move_to_project_workspace("worker")
    assert moved["workspace_id"] == "w-project"
    assert fake.moves == [("w1:p1", "w-project", "worker")]
    assert not (manager.registry / "agents" / "worker" / "move.json").exists()
    assert manager.stop("worker")["pane_closed"] is True


def test_queue_rebind_is_idempotent_and_refuses_unrelated_identity(
    tmp_path: Path,
) -> None:
    queue = tmp_path / "queue"
    previous = delivery.Target(
        pane_id="w1:p1", expected_agent="codex",
        expected_workspace="old-label", expected_cwd=str(tmp_path),
    )
    replacement = delivery.Target(
        pane_id="w2:p2", expected_agent="codex",
        expected_workspace="new-label", expected_cwd=str(tmp_path),
    )
    delivery._bind_queue(str(queue), previous)
    delivery.rebind_queue(str(queue), previous, replacement)
    delivery.rebind_queue(str(queue), previous, replacement)
    stored = json.loads((queue / "target.json").read_text(encoding="utf-8"))
    assert stored["pane_id"] == "w2:p2"
    stored["pane_id"] = "foreign"
    (queue / "target.json").write_text(json.dumps(stored), encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="refusing move"):
        delivery.rebind_queue(str(queue), previous, replacement)


def test_move_preflights_binding_and_preserves_queued_states(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    manager.send("worker", "bind queue")
    queue = manager.registry / "agents" / "worker" / "queue"
    target = queue / "target.json"
    document = json.loads(target.read_text(encoding="utf-8"))
    document.update({"kind": "pane", "pane_id": "foreign", "value": None})
    document.pop("agent", None)
    target.write_text(json.dumps(document), encoding="utf-8")
    manager.project_workspace = "project-agents"
    with pytest.raises(AgentDeliveryError, match="refusing move"):
        manager.move_to_project_workspace("worker")
    assert fake.moves == []

    # Restore the canonical binding through an ordinary send, then pin queue
    # artifacts that a move must neither replay nor discard.
    target.unlink()
    manager.project_workspace = None
    manager.send("worker", "restore binding")
    for state in ("inbox", "inflight", "processed", "failed"):
        directory = queue / state
        directory.mkdir(mode=0o700, exist_ok=True)
        (directory / f"{state}.json").write_text("{}", encoding="utf-8")
        (directory / f"{state}.json").chmod(0o600)
    manager.project_workspace = "project-agents"
    manager.move_to_project_workspace("worker")
    for state in ("inbox", "inflight", "processed", "failed"):
        assert (queue / state / f"{state}.json").exists()


def test_pane_binding_follows_move_and_sends_to_replacement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.session_agent = record.session_value = None
    manager._save(record)
    fake.infos[record.pane_id or ""] = replace(
        fake.infos[record.pane_id or ""], session_agent=None, session_value=None,
    )
    manager.send("worker", "bind pane")
    manager.project_workspace = "project-agents"
    manager.move_to_project_workspace("worker")
    manager.send("worker", "replacement pane")
    assert fake.submitted[-1] == "replacement pane"


def test_move_refuses_sibling_tab_before_touching_herdr(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.presentations.append(Pane("w1:sibling", "w1:t1", "w1"))
    fake.infos["w1:sibling"] = AgentPaneInfo(
        "w1:sibling", "w1", str(tmp_path), "codex", "idle", "codex", "other",
    )
    manager.project_workspace = "project-agents"
    with pytest.raises(AgentDeliveryError, match="tab contains another pane"):
        manager.move_to_project_workspace("worker")
    assert fake.moves == []


def test_move_refuses_name_and_final_presentation_mismatches(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path / "name", monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    manager.project_workspace = "project-agents"
    original = fake.move_pane_to_new_tab

    def lose_name(pane_id: str, *, workspace_id: str, tab_label: str) -> Pane:
        moved = original(pane_id, workspace_id=workspace_id, tab_label=tab_label)
        fake.moved_named_panes[tab_label] = "missing"
        return moved

    monkeypatch.setattr(fake, "move_pane_to_new_tab", lose_name)
    with pytest.raises(AgentDeliveryError, match="managed name did not follow"):
        manager.move_to_project_workspace("worker")
    assert (manager.registry / "agents" / "worker" / "move.json").exists()

    presentation, presentation_fake = setup(tmp_path / "presentation", monkeypatch)
    presentation.start("worker", cwd=str(tmp_path))
    presentation.project_workspace = "project-agents"
    presentation_original = presentation_fake.move_pane_to_new_tab

    def wrong_result(pane_id: str, *, workspace_id: str, tab_label: str) -> Pane:
        moved = presentation_original(
            pane_id, workspace_id=workspace_id, tab_label=tab_label,
        )
        return Pane(moved.pane_id, "reported-wrong-tab", moved.workspace_id)

    monkeypatch.setattr(presentation_fake, "move_pane_to_new_tab", wrong_result)
    with pytest.raises(AgentDeliveryError, match="final presentation verification failed"):
        presentation.move_to_project_workspace("worker")
    assert (presentation.registry / "agents" / "worker" / "move.json").exists()


def test_failed_pre_herdr_move_clears_intent_and_cannot_authorize_recovery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    manager.project_workspace = "project-agents"

    def refuse(*args: object, **kwargs: object) -> Pane:
        del args, kwargs
        raise HerdrUnavailable("move refused before mutation")

    monkeypatch.setattr(fake, "move_pane_to_new_tab", refuse)
    with pytest.raises(HerdrUnavailable, match="before mutation"):
        manager.move_to_project_workspace("worker")
    assert not (manager.registry / "agents" / "worker" / "move.json").exists()

    fake.presentations = [Pane("replacement", "other", "w-project")]
    fake.infos["replacement"] = replace(
        next(iter(fake.infos.values())), pane_id="replacement", workspace_id="w-project",
    )
    fake.moved_named_panes["worker"] = "replacement"
    with pytest.raises(AgentDeliveryError, match="no durable move intent"):
        manager.move_to_project_workspace("worker")


def test_move_refuses_false_recovery_and_unsupported_records(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path / "both", monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    manager.project_workspace = "project-agents"
    record = manager.get("worker")
    manager._write_move_intent(record, "w-project")
    fake.presentations.append(Pane("replacement", "other", "w-project"))
    fake.infos["replacement"] = replace(
        fake.infos[record.pane_id or ""], pane_id="replacement", workspace_id="w-project",
    )
    fake.moved_named_panes["worker"] = "replacement"
    with pytest.raises(AgentDeliveryError, match="both recorded and named panes are live"):
        manager.move_to_project_workspace("worker")

    no_policy, _ = setup(tmp_path / "none", monkeypatch)
    no_policy.start("worker", cwd=str(tmp_path))
    with pytest.raises(AgentDeliveryError, match="requires a workspace field"):
        no_policy.move_to_project_workspace("worker")

    adopted, adopted_fake = setup(tmp_path / "adopt", monkeypatch)
    adopted_fake.workspace = "w1"
    adopted_fake.presentations.append(Pane("w1:p1", "w1:t1", "w1"))
    adopted_fake.infos["w1:p1"] = AgentPaneInfo(
        "w1:p1", "w1", str(tmp_path), "codex", "idle", None, None,
    )
    adopted.adopt(
        "foreign", pane_id="w1:p1", expected_workspace="subagents",
        expected_cwd=str(tmp_path), harness="codex",
    )
    adopted.project_workspace = "project-agents"
    with pytest.raises(AgentDeliveryError, match="supports only"):
        adopted.move_to_project_workspace("foreign")

    custom, _ = setup(tmp_path / "custom", monkeypatch)
    custom.start("worker", cwd=str(tmp_path), harness="muse")
    custom.project_workspace = "project-agents"
    with pytest.raises(AgentDeliveryError, match="supports only"):
        custom.move_to_project_workspace("worker")

    mismatch, _ = setup(tmp_path / "adopt-mismatch", monkeypatch)
    mismatch.project_workspace = "project-agents"
    with pytest.raises(AgentDeliveryError, match="does not match project workspace"):
        mismatch.adopt(
            "foreign", pane_id="w1:p1", expected_workspace="subagents",
            expected_cwd=str(tmp_path), harness="codex",
        )


def test_policy_does_not_block_status_stop_or_existing_queue_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    manager.send("worker", "before policy")
    manager.project_workspace = "project-agents"
    assert manager.status("worker")["agent_status"] == "idle"
    stopped = manager.stop("worker")
    assert stopped["pane_closed"] is True

    adopted, adopted_fake = setup(tmp_path / "adopted", monkeypatch)
    adopted_fake.workspace = "w1"
    adopted_fake.presentations.append(Pane("w1:p1", "w1:t1", "w1"))
    adopted_fake.infos["w1:p1"] = AgentPaneInfo(
        "w1:p1", "w1", str(tmp_path), "codex", "idle", "codex", "foreign",
    )
    adopted.adopt(
        "foreign", pane_id="w1:p1", expected_workspace="subagents",
        expected_cwd=str(tmp_path), harness="codex", session="foreign",
    )
    adopted.project_workspace = "project-agents"
    assert adopted.stop("foreign")["runtime_preserved"] is True


def test_policy_changes_never_become_queue_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    original, fake = setup(tmp_path / "owned", monkeypatch)
    original.start("worker", cwd=str(tmp_path))
    original.send("worker", "before policy")
    policy = ManagedAgents(cast(HerdrClient, fake), original.registry)
    policy.project_workspace = "project-agents"
    policy.move_to_project_workspace("worker")
    original.send("worker", "stale manager")
    policy.project_workspace = None
    policy.send("worker", "removed policy")
    assert fake.submitted[-2:] == ["stale manager", "removed policy"]

    adopted, adopted_fake = setup(tmp_path / "adopted-in-place", monkeypatch)
    adopted_fake.presentations.append(Pane("w-project:p1", "w-project:t1", "w-project"))
    adopted_fake.infos["w-project:p1"] = AgentPaneInfo(
        "w-project:p1", "w-project", str(tmp_path), "codex", "idle", None, None,
    )
    adopted.project_workspace = "project-agents"
    adopted.adopt(
        "foreign", pane_id="w-project:p1", expected_workspace="project-agents",
        expected_cwd=str(tmp_path), harness="codex",
    )
    adopted.send("foreign", "adopted in place")
    assert adopted_fake.submitted[-1] == "adopted in place"


def test_workspace_identity_guard_and_policy_override_inherited_workspace(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("HERDR_WORKSPACE_ID", "w1")
    manager, fake = setup(tmp_path, monkeypatch)
    monkeypatch.setenv("HERDR_WORKSPACE_ID", "w1")
    manager.project_workspace = "project-agents"
    status = manager.start("worker", cwd=str(tmp_path))
    assert status["workspace_id"] == "w-project"
    pane = status["pane_id"]
    assert isinstance(pane, str)
    manager.project_workspace = None
    fake.infos[pane] = replace(fake.infos[pane], workspace_id="w1")
    with pytest.raises(HerdrUnavailable, match="workspace identity changed"):
        manager.read("worker")


def test_project_policy_blocks_control_until_misplaced_agent_is_moved(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    manager.project_workspace = "project-agents"
    with pytest.raises(
        AgentDeliveryError,
        match=r"refusing pane w1:p1: workspace is 'subagents', expected 'project-agents'",
    ):
        manager.read("worker", lines=10)
    assert fake.moves == []


def test_launch_only_v2_record_is_read_and_rewritten_without_flat_duplicates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    path.write_text(json.dumps(nested), encoding="utf-8")

    record = manager.get("worker")
    assert record.harness == "codex"
    assert record.arguments == ["--no-alt-screen"]
    assert manager.status("worker")["launch"] == nested["launch"]
    assert manager.pause("worker", paused=True)["paused"] is True

    stored = json.loads(path.read_text(encoding="utf-8"))
    assert stored["schema"] == "agentctl-session/v2"
    assert stored["launch"] == nested["launch"]
    for duplicate in ("harness", "cwd", "adapter", "mode", "backend", "arguments"):
        assert duplicate not in stored


def test_an_explicit_pin_reads_the_same_in_every_record_shape(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3402: a nested record keeps its pin in extensions, where the
    # document alone wouldn't show it, so the row names it at the top
    # level exactly as the Rust edition does. An explicit false is a
    # pin somebody set, not an absence; a value that isn't a boolean
    # names no pin; and the stored record doesn't move.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    flat = json.loads(path.read_text(encoding="utf-8"))
    for pinned in (True, False):
        nested = _nested_v2_record(flat)
        nested["extensions"] = {"pinned": pinned}
        path.write_text(json.dumps(nested), encoding="utf-8")
        assert manager.status("worker")["pinned"] is pinned
        assert manager.list()[0]["pinned"] is pinned
        stored = json.loads(path.read_text(encoding="utf-8"))
        assert stored["extensions"] == {"pinned": pinned}
        assert "pinned" not in stored
    nested = _nested_v2_record(flat)
    nested["extensions"] = {"pinned": "yes"}
    path.write_text(json.dumps(nested), encoding="utf-8")
    assert "pinned" not in manager.status("worker")
    nested["extensions"] = {}
    path.write_text(json.dumps(nested), encoding="utf-8")
    assert "pinned" not in manager.status("worker")
    flat["pinned"] = True
    path.write_text(json.dumps(flat), encoding="utf-8")
    assert manager.status("worker")["pinned"] is True


def test_launch_only_v3_record_decodes_nested_goal_and_native_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested["schema"] = "agentctl-session/v3"
    session_agent = nested.pop("session_agent")
    session_value = nested.pop("session_value")
    nested["native_session"] = {
        "schema": "agentctl-native-session/v1",
        "agent": session_agent,
        "value": session_value,
        "source": "observed",
    }
    nested["goal"] = {
        "schema": "agentctl-goal/v1",
        "objective": nested.pop("goal"),
        "message_id": nested.pop("goal_message_id"),
        "native_command": nested.pop("goal_command"),
    }
    for key in ("goal_delivery", "goal_session_id", "goal_messages"):
        nested.pop(key)
    path.write_text(json.dumps(nested), encoding="utf-8")

    record = manager.get("worker")
    assert record.harness == "codex"
    assert record.session_agent == "codex"
    assert record.session_value == "session-1"
    assert record.to_document() == nested


@pytest.mark.parametrize("source", ["observed", "asserted"])
def test_v2_observed_and_asserted_session_fields_round_trip_separately(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    if source == "observed":
        nested["session_agent"] = "codex"
        nested["session_value"] = "observed-session"
        nested["goal_session_id"] = None
    else:
        nested["session_agent"] = None
        nested["session_value"] = None
        nested["goal_session_id"] = "asserted-session"
    path.write_text(json.dumps(nested), encoding="utf-8")

    record = manager.get("worker")
    assert record.to_document() == nested
    target = record.target()
    if source == "observed":
        assert target.session_agent == "codex"
        assert target.session_value == "observed-session"
    else:
        assert target.session_agent is None
        assert target.session_value is None


@pytest.mark.parametrize(
    ("source", "expected_status"),
    [("asserted", "idle"), ("observed", "unknown")],
)
def test_v3_native_session_source_controls_live_routing_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    source: str, expected_status: str,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested["schema"] = "agentctl-session/v3"
    nested.pop("session_agent")
    nested.pop("session_value")
    nested["native_session"] = {
        "schema": "agentctl-native-session/v1",
        "agent": "codex",
        "value": "asserted-session",
        "source": source,
    }
    nested["goal"] = {
        "schema": "agentctl-goal/v1",
        "objective": nested.pop("goal"),
        "message_id": nested.pop("goal_message_id"),
        "native_command": nested.pop("goal_command"),
    }
    for key in ("goal_delivery", "goal_session_id", "goal_messages"):
        nested.pop(key)
    path.write_text(json.dumps(nested), encoding="utf-8")
    fake.infos["w1:p1"] = replace(
        fake.infos["w1:p1"], session_agent=None, session_value=None,
    )

    status = manager.status("worker")
    assert status["agent_status"] == expected_status
    if source == "asserted":
        assert status["probe_error"] is None
    else:
        assert "expected exactly one live pane" in str(status["probe_error"])


def test_v3_bind_session_persists_one_asserted_native_authority(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested["schema"] = "agentctl-session/v3"
    nested.pop("session_agent")
    nested.pop("session_value")
    nested["native_session"] = None
    nested["goal"] = {
        "schema": "agentctl-goal/v1",
        "objective": nested.pop("goal"),
        "message_id": nested.pop("goal_message_id"),
        "native_command": nested.pop("goal_command"),
    }
    for key in ("goal_delivery", "goal_session_id", "goal_messages"):
        nested.pop(key)
    path.write_text(json.dumps(nested), encoding="utf-8")
    fake.infos["w1:p1"] = replace(
        fake.infos["w1:p1"], session_agent=None, session_value=None,
    )

    assert manager.bind_session("worker", "manual-session")["source"] == "explicit"
    stored = json.loads(path.read_text(encoding="utf-8"))
    assert stored["native_session"] == {
        "schema": "agentctl-native-session/v1",
        "agent": "codex",
        "value": "manual-session",
        "source": "asserted",
    }
    reloaded = manager.get("worker")
    assert reloaded.target().session_agent is None
    assert reloaded.target().session_value is None


@pytest.mark.parametrize(
    ("key", "value"),
    [("harness", "claude"), ("arguments", ["--x"]), ("native_session", None)],
)
def test_nested_launch_rejects_duplicate_flat_authority(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, key: str, value: object,
) -> None:
    # A key a newer agentctl added is kept (#813), but a second launch or session authority
    # never is.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested[key] = value
    path.write_text(json.dumps(nested), encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="agentctl-session/v2 fields"):
        manager.get("worker")


def test_keys_a_newer_agentctl_added_to_a_v2_row_are_read_around_and_kept(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #813 agent-record-schema-forward-compat: at the top (even one named like a flat field),
    # in the launch specification and in its executable identity.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested["future_row_field"] = {"from": "a newer agentctl"}
    nested["slot"] = "not-a-flat-slot-here"
    launch = cast(dict[str, object], nested["launch"])
    launch["future_launch_field"] = [1, 2]
    cast(list[object], launch["argv"])[0] = "/opt/codex/bin/codex"
    launch["executable"] = {
        "path": "/opt/codex/bin/codex", "device": 7, "inode": 9, "future_identity_field": True,
    }
    path.write_text(json.dumps(nested), encoding="utf-8")

    record = manager.get("worker")
    assert record.slot is None, "an unknown nested key is not a flat field"
    assert "future_row_field" not in record._unknown and "slot" not in record._unknown
    manager.pause("worker", paused=True)
    expected = copy.deepcopy(nested)
    expected["paused"] = True
    assert json.loads(path.read_text(encoding="utf-8")) == expected

    manager.pause("worker", paused=False)
    anchored = manager.anchor("worker")
    assert anchored["migrated_from"] == "agentctl-session/v2"
    # anchor migrates the row to schema 1; the nested row's unknown keys are not carried over,
    # and the one named like a flat field never becomes that field.
    flat = json.loads(path.read_text(encoding="utf-8"))
    assert flat["schema"] == 1
    assert "future_row_field" not in flat
    assert flat.get("slot") is None


def test_keys_a_newer_agentctl_added_to_v3_objects_survive_until_the_object_is_replaced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested["schema"] = "agentctl-session/v3"
    nested.pop("session_agent")
    nested.pop("session_value")
    nested["native_session"] = {
        "schema": "agentctl-native-session/v1", "agent": "codex", "value": "first-session",
        "source": "asserted", "observed_at": "2026-11-03T10:00:00Z",
    }
    nested["goal"] = {
        "schema": "agentctl-goal/v1", "objective": nested.pop("goal"),
        "message_id": nested.pop("goal_message_id"),
        "native_command": nested.pop("goal_command"), "future_goal_field": "kept",
    }
    for key in ("goal_delivery", "goal_session_id", "goal_messages"):
        nested.pop(key)
    path.write_text(json.dumps(nested), encoding="utf-8")

    record = manager.get("worker")
    assert record.to_document() == nested
    # A new session is a new object: what a newer build said of the old one goes with it.
    record.session_agent = "codex"
    record.session_value = "second-session"
    record.goal_session_id = "second-session"
    rewritten = record.to_document()
    native = cast(dict[str, object], rewritten["native_session"])
    assert native["value"] == "second-session"
    assert "observed_at" not in native
    assert cast(dict[str, object], rewritten["goal"])["future_goal_field"] == "kept"


@pytest.mark.parametrize(
    ("mutation", "error"),
    [
        (lambda row: row.update(lifecycle="banana"), "lifecycle"),
        (
            lambda row: cast(dict[str, object], row["launch"]).update(
                runtime_ownership="foreign",
            ),
            "ownership or adapter",
        ),
        (
            lambda row: cast(dict[str, object], row["launch"]).update(
                argv=["claude", "--no-alt-screen"],
            ),
            "launch argv",
        ),
        (
            lambda row: cast(dict[str, object], row["launch"]).update(
                profile=17,
            ),
            "launch contract",
        ),
        (
            lambda row: row.update(runner_identity={"pid": 1}),
            "runner identity",
        ),
        (
            lambda row: row.update(session_agent="claude"),
            "native session identity",
        ),
    ],
)
def test_nested_launch_rejects_malformed_runtime_authority(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    mutation: Callable[[dict[str, object]], None], error: str,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    mutation(nested)
    path.write_text(json.dumps(nested), encoding="utf-8")

    with pytest.raises(AgentDeliveryError, match=error):
        manager.stop("worker", expected_token=cast(str, nested["token"]))
    assert fake.closed == []


def test_a_record_keeps_any_well_formed_effective_effort(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The effective effort a record saves, as Muse reported it falling back to, is checked by its
    # shape only: an effort agentctl has never heard of must not make the record unreadable.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    flat = json.loads(path.read_text(encoding="utf-8"))
    for effort in ("turbo-9", "xhigh", "some_future_effort"):
        flat["effective_reasoning_effort"] = effort
        path.write_text(json.dumps(flat), encoding="utf-8")
        assert manager.get("worker").effective_reasoning_effort == effort
    for malformed in ("Turbo 9", "", "x\ny"):
        flat["effective_reasoning_effort"] = malformed
        path.write_text(json.dumps(flat), encoding="utf-8")
        with pytest.raises(AgentDeliveryError, match="effective reasoning effort"):
            manager.get("worker")


def test_a_record_keeps_any_well_formed_resolved_model(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1340: the model the harness recorded is checked by its shape only: a
    # model agentctl has never heard of must not make the record unreadable,
    # and a nested row written before the field existed still loads.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    flat = json.loads(path.read_text(encoding="utf-8"))
    for model in ("codex-future-9", "watermelon-full-preview"):
        flat["resolved_model"] = model
        path.write_text(json.dumps(flat), encoding="utf-8")
        assert manager.get("worker").resolved_model == model
    for malformed in ("", "x" * 300, "a\0b"):
        flat["resolved_model"] = malformed
        path.write_text(json.dumps(flat), encoding="utf-8")
        with pytest.raises(AgentDeliveryError, match="resolved model"):
            manager.get("worker")
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    nested.pop("resolved_model", None)
    path.write_text(json.dumps(nested), encoding="utf-8")
    assert manager.get("worker").resolved_model is None


def test_transcript_model_reads_each_harness_record() -> None:
    # #1340: first mention wins, mirroring the Rust `transcript_model`.
    from agentctl.subagents import _transcript_model

    claude = [
        b'{"type":"user","message":{"role":"user","content":"hi"}}',
        b'{"type":"assistant","message":{"model":"claude-first-1","content":[]}}',
        b'{"type":"assistant","message":{"model":"claude-second-2","content":[]}}',
    ]
    assert _transcript_model("claude", claude) == "claude-first-1"
    assert _transcript_model("claude", claude[:1]) is None
    codex = [
        b'{"type":"session_meta","payload":{"id":"t1"}}',
        b'{"type":"turn_context","payload":{"turn_id":"u1","model":"codex-first-1"}}',
    ]
    assert _transcript_model("codex", codex) == "codex-first-1"
    muse = [
        b'{"children":[{"record_json":"{\\"payload_type\\":\\"runtime.session\\",\\"payload\\":{\\"record\\":{\\"model_id\\":\\"muse-first-1\\"}}}"}]}',
        b'{"payload_type":"runtime.session","payload":{"record":{"model_id":"route-999"}}}',
    ]
    assert _transcript_model("muse", muse) == "muse-first-1"


def test_latest_transcript_model_reads_each_harness_tail() -> None:
    # #2838: the last per-run configuration / own assistant model / turn
    # context, never a route id, sidechain, synthetic entry, or another
    # entry kind's model.
    from agentctl.subagents import _latest_transcript_model, _with_model_override

    claude = [
        b'{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"model":"claude-first-1","content":[]}}',
        b'{"type":"assistant","timestamp":"2026-01-01T00:01:00.000Z","message":{"model":"claude-second-2","content":[]}}',
        b'{"type":"assistant","timestamp":"2026-01-01T00:02:00.000Z","isSidechain":true,"message":{"model":"claude-side-3","content":[]}}',
        b'{"type":"assistant","timestamp":"2026-01-01T00:03:00.000Z","isApiErrorMessage":true,"message":{"model":"<synthetic>","content":[]}}',
    ]
    assert _latest_transcript_model("claude", claude) == "claude-second-2"
    codex = [
        b'{"timestamp":"2026-01-01T00:00:00Z","type":"turn_context","payload":{"model":"codex-first-1"}}',
        b'{"timestamp":"2026-01-01T00:01:00Z","type":"turn_context","payload":{"model":"codex-second-2"}}',
        b'{"timestamp":"2026-01-01T00:02:00Z","type":"event_msg","payload":{"type":"token_count","model":"codex-other-3"}}',
    ]
    assert _latest_transcript_model("codex", codex) == "codex-second-2"
    configured = ('{"recorded_at":%d,"payload_type":"run.model.configured",'
                  '"payload":{"kind":"run_model","record":{"model_id":"%s"}}}')
    muse = [
        (configured % (1767225600000000, "muse-first-1")).encode(),
        json.dumps({"children": [{"record_json": configured % (
            1767225660000000, "muse-second-2")}]}).encode(),
        b'{"recorded_at":1767225720000000,"payload_type":"runtime.session","payload":{"record":{"model_id":"route-999"}}}',
    ]
    assert _latest_transcript_model("muse", muse) == "muse-second-2"
    assert _with_model_override(["--model=old", "--model", "older", "--yolo"], "new") == [
        "--model=new", "--yolo"]
    assert _with_model_override(["--yolo", "resume", "sess-1"], "new") == [
        "--yolo", "--model", "new", "resume", "sess-1"]


@pytest.mark.parametrize("harness", ["claude", "codex", "muse"])
def test_probed_rows_report_the_transcript_latest_model(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838: an in-session switch shows on the next probed status and
    # list row; stored fields stand unprobed or without a transcript,
    # and a probe writes no record.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness=harness, model=f"{harness}-first-1")
    record = manager.get("worker")
    session = ((record.native_session or {}).get("value") or record.session_value)
    if not session:
        session = "sess-1"
        record.native_session = subagents_module._native_session(harness, session, "asserted")
    home = tmp_path / "model-home"
    record.runtime_home = str(home)
    record.resolved_model = f"{harness}-first-1"
    manager._save(record)
    lines = {
        "claude": [
            b'{"type":"assistant","timestamp":"2026-01-01T00:00:00.000Z","message":{"model":"claude-first-1","content":[]}}',
            b'{"type":"assistant","timestamp":"2026-01-01T00:01:00.000Z","message":{"model":"claude-second-2","content":[]}}'],
        "codex": [
            b'{"timestamp":"2026-01-01T00:00:00Z","type":"turn_context","payload":{"model":"codex-first-1"}}',
            b'{"timestamp":"2026-01-01T00:01:00Z","type":"turn_context","payload":{"model":"codex-second-2"}}'],
        "muse": [
            b'{"recorded_at":1767225600000000,"payload_type":"run.model.configured","payload":{"kind":"run_model","record":{"model_id":"muse-first-1"}}}',
            b'{"recorded_at":1767225660000000,"payload_type":"run.model.configured","payload":{"kind":"run_model","record":{"model_id":"muse-second-2"}}}'],
    }[harness]
    project = "".join(c if c.isascii() and c.isalnum() else "-" for c in record.cwd)
    path = {
        "claude": home / ".claude/projects" / project / f"{session}.jsonl",
        "codex": home / ".codex/sessions/2026/01/01" / f"rollout-2026-01-01-{session}.jsonl",
        "muse": home / ".local/share/muse/sessions/2026/01/01" / session / "session.jsonl",
    }[harness]
    path.parent.mkdir(parents=True)
    path.write_bytes(b"\n".join(lines) + b"\n")
    record_path = manager.registry / "agents" / "worker" / "agent.json"
    before = record_path.read_bytes()
    for row in (manager.status("worker"), manager.list()[0]):
        assert row["probe_error"] is None, row
        assert row["effective_model"] == row["resolved_model"] == f"{harness}-second-2"
        assert row["declared_model"] == f"{harness}-first-1"
        assert row["model_source"] == "profile"
    assert record_path.read_bytes() == before
    assert manager.list(no_probe=True)[0]["effective_model"] == f"{harness}-first-1"
    path.unlink()
    row = manager.status("worker")
    assert row["effective_model"] == row["resolved_model"] == f"{harness}-first-1"
    # A recorded override is the next-launch vector status names.
    record = manager.get("worker")
    record.model_override = f"{harness}-second-2"
    manager._save(record)
    args = cast(list[str], manager.status("worker", show_argv=True)["effective_args"])
    assert args[args.index("--model") + 1] == f"{harness}-second-2"
    assert not any(f"{harness}-first-1" in arg for arg in args)


def test_probed_muse_row_reads_the_launch_spec_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838: a Muse record whose session only its launch spec holds
    # (no top-level native session, no recorded or live session)
    # still reports its journal's latest model, as the Rust
    # edition's effective native session; a top-level session wins
    # over the spec, and an agentcloud record reads no transcript.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse", model="muse-first-1")
    record = manager.get("worker")
    spec = record.launch_spec
    assert spec is not None
    record.set_launch_spec({**spec, "native_session": {
        "agent": "muse", "value": "spec-session", "source": "asserted"}})
    record.native_session = None
    record.session_agent = record.session_value = None
    home = tmp_path / "model-home"
    record.runtime_home = str(home)
    record.resolved_model = "muse-first-1"
    manager._save(record)
    path = (home / ".local/share/muse/sessions/2026/01/01/spec-session"
            / "session.jsonl")
    path.parent.mkdir(parents=True)
    path.write_bytes(
        b'{"recorded_at":1767225600000000,"payload_type":"run.model.configured",'
        b'"payload":{"kind":"run_model","record":{"model_id":"muse-second-2"}}}\n')
    row = manager.status("worker")
    assert row["probe_error"] is None, row
    assert row["effective_model"] == row["resolved_model"] == "muse-second-2"
    record = manager.get("worker")
    record.native_session = subagents_module._native_session(
        "muse", "other-session", "asserted")
    assert manager._latest_model(record, None) is None
    record.native_session = None
    record.adapter = "agentcloud"
    assert manager._latest_model(record, None) is None


def test_nested_launch_rejects_nonnull_interactive_permission_mode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    launch = cast(dict[str, object], nested["launch"])
    launch["schema"] = "agentctl-launch/v2"
    launch["permission_mode"] = "bypass"
    path.write_text(json.dumps(nested), encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="launch contract"):
        manager.get("worker")


def test_running_nested_muse_without_process_identity_cannot_close_pane(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    path = manager.registry / "agents" / "worker" / "agent.json"
    nested = _nested_v2_record(json.loads(path.read_text(encoding="utf-8")))
    assert nested["custom_process_identity"] is not None
    nested["custom_process_identity"] = None
    path.write_text(json.dumps(nested), encoding="utf-8")

    with pytest.raises(AgentDeliveryError, match="no runtime process identity"):
        manager.stop("worker", expected_token=cast(str, nested["token"]))
    assert fake.closed == []


def test_list_reports_malformed_row_without_hiding_healthy_sessions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    invalid = manager.registry / "agents" / "broken"
    invalid.mkdir(mode=0o700)
    (invalid / "agent.json").write_text("{}", encoding="utf-8")
    (invalid / "agent.json").chmod(0o600)

    rows = manager.list()
    assert [row["name"] for row in rows] == ["broken", "worker"]
    assert rows[0]["record_error"] is True
    assert rows[0]["agent_status"] == "unknown"
    assert "invalid agent record field name" in str(rows[0]["probe_error"])
    assert rows[1]["agent_status"] == "idle"


def test_harness_arguments_preserve_literals_without_implicit_permission_changes() -> None:
    assert harness_arguments("codex", resume="session", extra=("--config", 'value="$(literal)"')) == (
        "resume", "session", "--no-alt-screen", "--config", 'value="$(literal)"')
    assert harness_arguments("claude", resume="session", model="chosen") == ("--resume", "session", "--model", "chosen")
    assert harness_arguments("gemini", extra=("--model=chosen",)) == ("--model=chosen",)
    with pytest.raises(AgentDeliveryError, match="presets"):
        harness_arguments("gemini", model="chosen")


def test_environment_entries_preserve_literal_values() -> None:
    entries = (
        "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
        'LITERAL= spaces $(unexpanded) "quotes" = remain ',
        "UNICODE=snowman-☃\nnext-line",
        "EMPTY=",
    )
    assert environment_entries(entries) == entries


@pytest.mark.parametrize(
    "entry",
    (
        "MISSING_EQUALS",
        "=value",
        "9START=value",
        "BAD-NAME=value",
        "BAD\0NAME=value",
        "GOOD=bad\0value",
    ),
)
def test_environment_entries_reject_invalid_or_nul_names_and_values(entry: str) -> None:
    with pytest.raises(AgentDeliveryError, match="environment"):
        environment_entries((entry,))


def test_start_sets_environment_only_on_the_created_tab(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    entries = (
        "META_CODEX_AI_GATEWAY=azure-codex-cyber:openai",
        "LITERAL=a b=$(unexpanded)=tail",
    )
    status = manager.start("worker", cwd=str(tmp_path), environment=entries)
    assert fake.environments == [entries]
    assert "environment" not in status
    assert all(value not in json.dumps(status) for value in entries)
    saved = json.loads((tmp_path / "registry/agents/worker/agent.json").read_text())
    assert "environment" not in saved
    assert all(value not in json.dumps(saved) for value in entries)


def test_invalid_environment_is_refused_before_registry_or_tab_creation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="environment variable name"):
        manager.start("worker", cwd=str(tmp_path), environment=("BAD-NAME=value",))
    assert not (tmp_path / "registry").exists()
    assert fake.environments == []


def test_interactive_muse_refuses_raw_duplicate_structured_options_before_allocation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="model field"):
        manager.start(
            "worker", cwd=str(tmp_path), harness="muse", model="structured",
            harness_args=("--model", "raw"),
        )
    with pytest.raises(AgentDeliveryError, match="reasoning effort"):
        manager.start(
            "worker", cwd=str(tmp_path), harness="muse", reasoning_effort="ultra",
            harness_args=("--reasoning-effort=low",),
        )
    assert not manager.registry.exists()
    assert fake.launched == []
    assert fake.environments == []


def test_muse_ultra_start_carries_the_gate_and_status_reports_only_real_drift(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    config = directory / "profiles.json"
    config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
        "watermelon": {"harness": "muse", "mode": "interactive", "model": "chosen",
                       "reasoning_effort": "ultra", "argv": ["--approval-mode=never"], "env": {}},
    }}), encoding="utf-8")
    config.chmod(0o600)
    result = manager.start(
        "worker", cwd=str(tmp_path), harness="muse", model="chosen",
        reasoning_effort="ultra", profile="watermelon",
        harness_args=("--approval-mode=never",),
    )
    assert "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT" in cast(
        list[str], result["environment_names"])
    assert any("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT=on" in entries
               for entries in fake.environments)
    # The gate start synthesizes is part of the launch, not drift (#1834):
    # the Rust edition reports no drift here, and so must this one.
    assert "profile_drift" not in manager.status("worker")
    # A real profile change still reports drift, without the gate counted.
    config.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
        "watermelon": {"harness": "muse", "mode": "interactive", "model": "chosen",
                       "reasoning_effort": "ultra", "argv": ["--approval-mode=never"],
                       "env": {"EXTRA_MODE": "on"}},
    }}), encoding="utf-8")
    config.chmod(0o600)
    assert manager.status("worker").get("profile_drift") == {
        "fields": ["environment_names"],
        "fix": "agentctl restart worker --refresh-profile",
    }


def test_muse_start_answers_the_hooks_dialog_and_delivers_the_brief(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # Fake Muse shows the plugin-hooks trust dialog, then its composer
    # (#1932): the start answers it (built-in decline), delivers the
    # brief, and the record promotes to running.
    manager, fake = setup(tmp_path, monkeypatch)
    fake.hooks_dialog = True
    status = manager.start(
        "worker", cwd=str(tmp_path), harness="muse", brief="do the thing",
    )
    assert fake.hooks_answers == [("decline", 39)]
    # Decline never pre-trusts (#1972): no approve call is even attempted.
    assert fake.pretrust_calls == []
    assert fake.submitted == [oriented("worker", "do the thing")]
    assert status["lifecycle"] == "running"
    assert "declined hook trust (39 hooks) per built-in default" in capsys.readouterr().err


def test_muse_start_trusts_hooks_only_under_an_explicit_trust_setting(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    config = directory / "profiles.json"
    config.write_text(json.dumps({
        "schema": "agentctl-profiles/v1",
        "muse_hooks_trust": "decline",
        "profiles": {"muse-x": {
            "harness": "muse", "mode": "interactive",
            "argv": ["--approval-mode=never"], "env": {},
            "muse_hooks_trust": "trust",
        }},
    }), encoding="utf-8")
    config.chmod(0o600)
    fake.hooks_dialog = True
    manager.start(
        "worker", cwd=str(tmp_path), harness="muse", profile="muse-x",
        brief="do the thing",
    )
    # The profile's explicit trust beats the registry's decline, and the
    # hooks are pre-trusted before the pane spawns (#1972), so the dialog
    # never appears and is never answered.
    assert len(fake.pretrust_calls) == 1
    assert fake.pretrust_cwds == [str(tmp_path)]
    assert fake.hooks_answers == []
    assert fake.submitted == [oriented("worker", "do the thing")]
    assert "pre-trusted plugin:ours:hook:new (sha256:new) per profile 'muse-x' in profiles.json" in capsys.readouterr().err


def test_muse_start_falls_back_to_the_dialog_when_pretrust_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # Pre-trust failure never blocks a launch (#1972): the start still
    # hits the dialog, and #1932's answer clears it per policy.
    manager, fake = setup(tmp_path, monkeypatch)
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    config = directory / "profiles.json"
    config.write_text(json.dumps({
        "schema": "agentctl-profiles/v1",
        "profiles": {"muse-x": {
            "harness": "muse", "mode": "interactive",
            "argv": ["--approval-mode=never"], "env": {},
            "muse_hooks_trust": "trust",
        }},
    }), encoding="utf-8")
    config.chmod(0o600)
    fake.hooks_dialog = True
    fake.pretrust_fail = True
    manager.start(
        "worker", cwd=str(tmp_path), harness="muse", profile="muse-x",
        brief="do the thing",
    )
    assert len(fake.pretrust_calls) == 1
    assert fake.hooks_answers == [("trust", 39)]
    assert fake.submitted == [oriented("worker", "do the thing")]
    assert "hook pre-trust failed" in capsys.readouterr().err


def test_interactive_start_rejects_string_harness_arguments_before_allocation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="harness arguments must be a sequence"):
        manager.start(
            "worker", cwd=str(tmp_path), harness="muse", model="structured",
            harness_args="--model=raw",
        )
    assert not manager.registry.exists()
    assert fake.launched == []
    assert fake.environments == []


def test_direct_start_preserves_unstructured_raw_policy_and_nonoverriding_codex_config(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start(
        "claude-worker", cwd=str(tmp_path), harness="claude",
        harness_args=("--effort=high",),
    )
    manager.start(
        "codex-worker", cwd=str(tmp_path), harness="codex", model="structured",
        harness_args=("-c", "sandbox_mode=read-only"),
    )
    assert fake.launched[0][3][0] == "--session-id"
    assert fake.launched[0][3][2:] == ("--effort=high",)
    assert fake.launched[1][3] == (
        "--no-alt-screen", "--model", "structured", "-c", "sandbox_mode=read-only",
    )


def test_direct_start_rejects_quoted_config_and_opaque_profile_conflicts_before_allocation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="model field"):
        manager.start(
            "worker", cwd=str(tmp_path), model="structured",
            harness_args=('--config="model"="raw"',),
        )
    with pytest.raises(AgentDeliveryError, match="reasoning effort"):
        manager.start(
            "worker", cwd=str(tmp_path), reasoning_effort="ultra",
            harness_args=('-c"model_reasoning_effort"="low"',),
        )
    with pytest.raises(AgentDeliveryError, match="raw Codex profile"):
        manager.start(
            "worker", cwd=str(tmp_path), model="structured",
            harness_args=("--profile", "attacker"),
        )
    with pytest.raises(AgentDeliveryError, match="raw Codex profile"):
        manager.start(
            "worker", cwd=str(tmp_path), reasoning_effort="ultra",
            harness_args=("-pattacker",),
        )
    for arguments in (
        ("-c", "profile=attacker"),
        ("--config=profile=attacker",),
        ('-c"profile"="attacker"',),
    ):
        with pytest.raises(AgentDeliveryError, match="raw Codex profile"):
            manager.start(
                "worker", cwd=str(tmp_path), model="structured",
                harness_args=arguments,
            )
    assert not manager.registry.exists()
    assert fake.launched == []
    assert fake.environments == []


@pytest.mark.parametrize("missing", ["terminal", "process"])
def test_suggestion13_muse_adoption_requires_terminal_and_process_anchors(
    missing: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.workspace = "w1"
    fake.create_tab(workspace_id="w1", label="foreign", cwd=str(tmp_path))
    fake.infos["w1:p1"] = AgentPaneInfo(
        "w1:p1", "w1", str(tmp_path), "muse", "idle", None, None,
        terminal_id=None if missing == "terminal" else "term-1", tab_id="w1:t1",
    )
    if missing == "process":
        monkeypatch.setattr(fake, "harness_identity", lambda _pane, _kind: None)
    with pytest.raises(AgentDeliveryError, match="terminal identity|pin.*foreground process"):
        manager.adopt(
            "worker", pane_id="w1:p1", expected_workspace="subagents",
            expected_cwd=str(tmp_path), harness="muse",
        )
    assert not (manager.registry / "agents" / "worker").exists()
    assert fake.launched == [] and fake.closed == [] and fake.submitted == []
    assert fake.labels == {"w1:t1": "foreign"}


def _suggestion13_codex_hook(fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch) -> None:
    def ready(info: AgentPaneInfo) -> bool:
        return HerdrClient.codex_idle_ready(cast(HerdrClient, fake), info)

    monkeypatch.setattr(fake, "codex_idle_ready", ready, raising=False)


def test_suggestion13_unknown_codex_busy_prompt_drains_only_after_verified_idle_composer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="unknown")
    screen = "›\n  esc to interrupt\n  GPT default · /work\n"
    monkeypatch.setattr(fake, "read_screen", lambda _pane: screen, raising=False)
    _suggestion13_codex_hook(fake, monkeypatch)
    with pytest.raises(AgentPending) as pending:
        manager.send("worker", "queued turn", ready_timeout=0)
    assert Path(pending.value.artifact).is_file() and fake.submitted == []
    assert manager.status("worker")["agent_status"] == "unknown"
    screen = "› \x1b[2mAsk Codex to do anything\x1b[0m\n  GPT default · /work\n"
    drained = manager.drain("worker", ready_timeout=0)
    assert drained.delivered == (pending.value.message_id,)
    assert fake.submitted == ["queued turn"]
    assert manager.status("worker")["agent_status"] == "unknown"


@pytest.mark.parametrize("failure", ["draft", "unanchored", "replacement", "during-screen", "no-hook"])
def test_suggestion13_unknown_codex_readiness_cannot_relax_saved_recipient_proof(
    failure: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    info = fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="unknown")
    screen = "›\n  GPT default · /work\n"
    if failure == "draft":
        screen = "› human draft\n  GPT default · /work\n"
    elif failure == "unanchored":
        record = manager.get("worker")
        record.session_agent = record.session_value = None
        record.harness_identity = None
        record.anchor_rule = None
        manager._save(record)
        fake.infos[info.pane_id] = replace(info, session_agent=None, session_value=None)
    elif failure == "replacement":
        fake.harness_pids[info.pane_id] += 1

    def read_screen(_pane: str) -> str:
        if failure == "during-screen":
            fake.harness_pids[info.pane_id] += 1
        return screen

    monkeypatch.setattr(fake, "read_screen", read_screen, raising=False)
    if failure != "no-hook":
        _suggestion13_codex_hook(fake, monkeypatch)
    with pytest.raises(AgentDeliveryError):
        manager.send("worker", "must remain pending", ready_timeout=0)
    assert fake.submitted == [] and fake.keys_sent == []


@pytest.mark.parametrize("status", ["idle", "done"])
def test_suggestion13_native_ready_status_keeps_existing_behavior_without_screen_hook(
    status: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status=status)

    def unexpected(_info: AgentPaneInfo) -> bool:
        raise AssertionError("native readiness must not call compatibility hook")

    monkeypatch.setattr(fake, "codex_idle_ready", unexpected, raising=False)
    assert manager.send("worker", "native ready", ready_timeout=0).delivered
    assert fake.submitted == ["native ready"]


def test_failed_launch_status_does_not_retain_environment_values(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    secret = "ACCESS_TOKEN=literal-sensitive-value"
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError, match="trust prompt"):
        manager.start("worker", cwd=str(tmp_path), environment=(secret,))
    record = manager.get("worker")
    assert record.lifecycle == "launch_failed"
    assert record.error == (
        "launch failed with caller-supplied environment "
        "(workspace trust prompt); details omitted from status"
    )
    assert secret not in json.dumps(manager.status("worker"))


def test_failed_launch_is_inspectable_and_can_be_archived(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError, match="record and any created tab retained"):
        manager.start("failed", cwd=str(tmp_path))
    assert manager.get("failed").lifecycle == "launch_failed"
    assert "trust prompt" in str(manager.get("failed").error)
    stopped = manager.stop("failed")
    assert fake.closed == ["w1:t1"]
    assert (Path(str(stopped["archive"])) / "output.json").exists()


def test_failed_launch_cleanup_refuses_replacement_harness(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError):
        manager.start("failed", cwd=str(tmp_path))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], agent="codex", status="idle")
    monkeypatch.setattr(fake, "agent_pane", lambda _name: "w1:p-other")
    with pytest.raises(HerdrUnavailable, match="no longer owns"):
        manager.stop("failed")
    assert fake.closed == []


def test_failed_muse_launch_with_our_stale_pane_report_is_stoppable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.custom_dies_after_report = True
    with pytest.raises(AgentDeliveryError, match="foreground process"):
        manager.start("failed", cwd=str(tmp_path), harness="muse")
    failed = manager.get("failed")
    assert failed.lifecycle == "launch_failed"
    assert failed.pane_reported_by_agentctl is True
    assert manager.stop("failed")["pane_closed"] is True


def test_muse_process_identity_is_saved_before_trust_failure_and_permits_stop(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.custom_fails_after_observation = True

    with pytest.raises(AgentDeliveryError, match="trust prompt"):
        manager.start("failed", cwd=str(tmp_path), harness="muse")

    failed = manager.get("failed")
    assert failed.lifecycle == "launch_failed"
    assert failed.pane_reported_by_agentctl is False
    assert failed.custom_process_identity == fake.custom_identity
    assert manager.stop("failed")["pane_closed"] is True


def test_stop_asks_a_muse_lane_to_exit_before_closing_its_pane(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Closing the pane kills Muse mid-session, and its next resume warns that the previous
    # run ended abnormally; stop asks the pinned process tree to exit first.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    stopped = manager.stop("worker")
    assert stopped["pane_closed"] is True
    assert stopped["harness_exited"] is True
    assert fake.ended == [fake.custom_identity]

    manager.start("plain", cwd=str(tmp_path), harness="claude")
    # Claude Code isn't asked to exit first, but its stop waits after the
    # close and reports what the kernel proved (#3194): this fake pin is
    # from another boot and nobody writes its session, so it exited.
    assert manager.stop("plain")["harness_exited"] is True
    assert fake.ended == [fake.custom_identity]


def _session_writer(session: str) -> subprocess.Popen[bytes]:
    """A real process running Claude Code on ``session``, as a launcher's
    native child left behind would (#3194): ``sh -c CMD $0 $1 $2`` keeps
    the extra words in its command line."""
    from agentctl.client import _session_writers
    child = subprocess.Popen(
        ["sh", "-c", "sleep 120; :", "claude", "--session-id", session])
    deadline = time.monotonic() + 30
    while child.pid not in [pid for pid, _program in _session_writers(session)]:
        assert time.monotonic() < deadline, "the writer never named the session"
        time.sleep(0.02)
    return child


def test_stop_waits_for_a_lingering_claude_writer_and_reports_it_exited(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3194 headless-session-writers: the pane closed, the native process
    # caught the hangup in its own scope and held the session, and stop
    # archived the record anyway. Here the writer outlives the pane close
    # and exits only when the test ends it, well after the close, so a stop
    # that merely looked once would have archived before that.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    record = manager.get("worker")
    assert record.native_session is not None
    lingering = _session_writer(str(record.native_session["value"]))
    directory = manager.registry / "agents" / "worker"
    waited: list[bool] = []

    def ending() -> None:
        deadline = time.monotonic() + 30
        while not fake.closed:
            assert time.monotonic() < deadline, "stop never closed the pane"
            time.sleep(0.02)
        time.sleep(0.4)
        # Still unarchived long after the close: stop is in its wait.
        waited.append(directory.exists())
        lingering.kill()
        lingering.wait()

    thread = threading.Thread(target=ending)
    thread.start()
    stopped = manager.stop("worker")
    thread.join()
    assert waited == [True], "stop archived the lane while its session still had a writer"
    assert stopped["pane_closed"] is True
    assert stopped["harness_exited"] is True


def test_stop_reports_a_claude_writer_that_never_exits_and_signals_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    record = manager.get("worker")
    assert record.native_session is not None
    lingering = _session_writer(str(record.native_session["value"]))
    monkeypatch.setattr(subagents_module, "_CLAUDE_EXIT_WAIT", 0.001)
    try:
        stopped = manager.stop("worker")
        assert stopped["harness_exited"] is False
        assert lingering.poll() is None, "stop signalled a writer that may belong to someone else"
        assert fake.ended == [], "Claude Code isn't asked to exit the way Muse is"
    finally:
        lingering.kill()
        lingering.wait()


def test_stop_waits_for_the_pinned_harness_even_when_no_writer_names_the_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A launcher can outlive its pane without naming the session in a form
    # the scan counts, so the pinned generation is half the proof.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    pinned = subprocess.Popen(["sh", "-c", "sleep 120; :"])
    monkeypatch.setattr(subagents_module, "_CLAUDE_EXIT_WAIT", 0.001)
    try:
        observed = HerdrClient()._process_identity(pinned.pid)
        assert observed is not None
        record = manager.get("worker")
        assert record.pane_id is not None
        record.harness_identity = observed[0]
        record.anchor_rule = subagents_module.ANCHOR_RULE
        manager._save(record)
        fake.harness_pids[record.pane_id] = pinned.pid
        assert manager.stop("worker")["harness_exited"] is False
    finally:
        pinned.kill()
        pinned.wait()


def test_a_session_only_the_arguments_name_still_counts_its_writers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    record = manager.get("worker")
    assert record.native_session is not None
    session = str(record.native_session["value"])
    record.native_session = None
    record.session_agent = record.session_value = None
    record.resume = record.goal_session_id = None
    record.set_launch_spec(None)
    assert subagents_module._session_bindings(record) == []
    assert subagents_module._sessions_with_writers(record) == [session]


def test_unreported_starting_muse_without_identity_is_not_assumed_to_own_idle_shell(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    path = manager.registry / "agents" / "worker" / "agent.json"
    document = json.loads(path.read_text(encoding="utf-8"))
    document["lifecycle"] = "starting"
    document["pane_reported_by_agentctl"] = False
    document["custom_process_identity"] = None
    path.write_text(json.dumps(document), encoding="utf-8")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], agent=None)

    with pytest.raises(HerdrUnavailable, match="cannot prove starting"):
        manager.stop("worker")
    assert fake.closed == []
    assert path.exists()


def test_failed_muse_launch_cleanup_refuses_a_replacement_report(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.custom_dies_after_report = True
    with pytest.raises(AgentDeliveryError):
        manager.start("failed", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], agent="codex")
    with pytest.raises(HerdrUnavailable, match="foreground process"):
        manager.stop("failed")
    assert fake.closed == []


def test_failed_muse_launch_cleanup_refuses_non_shell_foreground_process(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.custom_dies_after_report = True
    with pytest.raises(AgentDeliveryError):
        manager.start("failed", cwd=str(tmp_path), harness="muse")
    fake.custom_at_idle_shell = False
    with pytest.raises(HerdrUnavailable, match="foreground process"):
        manager.stop("failed")
    assert fake.closed == []


def test_busy_delivery_stays_pending_and_can_drain(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    with pytest.raises(AgentPending):
        manager.send("worker", "next turn", ready_timeout=0)
    assert fake.submitted == []
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="done")
    assert len(manager.drain("worker").delivered) == 1
    assert fake.submitted == ["next turn"]


def test_verified_muse_yolo_composer_reports_idle_and_staged(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="done")
    divider = "─" * 40
    footer = "kiki · xhigh · /work · YOLO\n"
    screen = f"old transcript\n{divider}\n❯\n{divider}\n{footer}"
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)
    assert manager.status("worker")["agent_status"] == "idle"

    screen = screen.replace("❯\n", "❯ queued owner prompt\n")
    assert manager.status("worker")["agent_status"] == "staged"

    screen = screen.replace(
        "❯ queued owner prompt\n", "❯\n",
    ).replace(footer, f"Goal (paused)\n{footer}")
    assert manager.status("worker")["agent_status"] == "idle"


def test_model_failure_turn_end_reports_idle_with_disagreement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838 agentctl-model-failure-idle: Herdr still reports working after
    # the turn ended on the model failure; the verified screen proof reads
    # idle and flags the disagreement.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    rule = "─" * 80
    screen = (
        "  End every turn with one verdict line.\n\n  context compaction cancelled\n\n"
        "◆ model failed: model `model-a` does not exist or you lack access [request_id=req-1]\n\n"
        f"{rule}\n❯\n{rule}\nmain · ↓ to select\n"
        "└ ◆ Watch build END  watching   39h 14m 00s\n"
        "  model-a-preview · max · ctx 84% · /home/user/work · YOLO\n"
    )
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)
    status = manager.status("worker")
    assert status["agent_status"] == "idle"
    assert status["herdr_agent_status"] == "working"
    assert status["status_disagreement"] is True
    screen = screen.replace(
        "◆ model failed:",
        "◇ Calling tools (9m 39s · esc to interrupt)\n◆ model failed:",
    )
    assert manager.status("worker")["agent_status"] == "working"


def _owned_muse_editor(
    fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch, *, mode: str,
    header: bool = True, collapse_over: int | None = None,
    goal_notice: str | None = None,
) -> list[str]:
    """Draw an owned Muse pane's editor as Muse 1.4 does, and record each literal paste.

    Muse counts a paste in code points, CRLF as one, and shows a long one only as its
    placeholder, with a paste hint on the footer line (rs/agentctl/testdata/muse-frames.json).
    """
    divider = "─" * 40
    draft = ""
    history: list[str] = []
    pastes: list[str] = []

    def length(text: str) -> int:
        return len(text.replace("\r\n", "\n"))

    def screen(*_args: object, **_kwargs: object) -> str:
        if draft and collapse_over is not None and length(draft) > collapse_over:
            editor = f"❯ [Pasted Content {length(draft)} chars]"
            notice = "             Paste again to expand for editing"
        else:
            editor, notice = ("❯ " + draft if draft else "❯"), ""
        footer = f"kiki · xhigh · /work{f' · {mode}' if mode else ''}{notice}"
        if goal_notice is not None and not notice:
            footer += f"   {goal_notice}"
        return (("Muse Code 1.4.12\n" if header else "") + "\n".join(history)
                + f"\n{divider}\n{editor}\n{divider}\n{footer}\n")

    def paste(pane_id: str, text: str, *, expect_terminal: str | None = None) -> None:
        nonlocal draft
        fake._effect(pane_id, expect_terminal)
        assert not draft and text.startswith("\x1b[200~") and text.endswith("\x1b[201~")
        draft = text[len("\x1b[200~"):-len("\x1b[201~")]
        pastes.append(text)

    original_keys = fake.send_keys

    def keys(pane_id: str, value: str, *, expect_terminal: str | None = None) -> None:
        nonlocal draft
        original_keys(pane_id, value, expect_terminal=expect_terminal)
        if value == "Enter":
            history.append(f"❯ {draft}\n◇ Thinking (0s · esc to interrupt)")
            draft = ""

    monkeypatch.setattr(fake, "read", screen)
    monkeypatch.setattr(fake, "send_text", paste, raising=False)
    monkeypatch.setattr(fake, "send_keys", keys)
    return pastes


@pytest.mark.parametrize(("mode", "header", "collapse_over", "prompt"), [
    ("YOLO", True, None, "a short literal $(prompt)"),
    ("Launch overrides", True, None, "a short literal $(prompt)"),
    ("", True, None, "a short literal $(prompt)"),
    ("Launch overrides", True, 40, "first line of a long brief\r\nsecond line, café 🙂, and the rest of it"),
    ("Launch overrides", False, 40, "first line of a long brief\r\nsecond line, café 🙂, and the rest of it"),
    ("Auto-review", False, 40, "first line of a long brief\r\nsecond line, café 🙂, and the rest of it"),
])
def test_owned_muse_delivers_at_every_footer_mode_and_through_a_collapsed_paste(
    mode: str, header: bool, collapse_over: int | None, prompt: str,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #395 muse-launch-overrides-input: a session agentctl launched takes input at whatever
    # approval mode its launch chose, through the same process, staged-editor and transcript
    # proofs. A long paste may show only as Muse's placeholder with its paste hint on the footer
    # line, and a versioned header Muse has scrolled away does not matter once the process is
    # pinned.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="done")
    pastes = _owned_muse_editor(fake, monkeypatch, mode=mode, header=header,
                                collapse_over=collapse_over)
    assert manager.status("worker")["agent_status"] == "idle"
    result = manager.send("worker", prompt)
    assert len(result.delivered) == 1, result
    assert pastes == [f"\x1b[200~{prompt}\x1b[201~"]
    assert fake.keys_sent == [("w1:p1", "Enter")]


def test_a_paused_goal_with_an_empty_editor_takes_an_owner_request(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #734 chat-status-disagreement: `Goal (paused · 1d 17h 40m)` on the footer with an
    # empty editor is idle for delivery; a paused goal is not `agentctl pause NAME`.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="done")
    pastes = _owned_muse_editor(
        fake, monkeypatch, mode="YOLO",
        goal_notice="Goal (paused · 1d 17h 40m) 97% █████████▊",
    )
    assert manager.status("worker")["agent_status"] == "idle"
    result = manager.send("worker", "an owner request")
    assert len(result.delivered) == 1, result
    assert pastes == ["\x1b[200~an owner request\x1b[201~"]
    assert fake.keys_sent == [("w1:p1", "Enter")]


def test_a_muse_refusal_before_any_input_keeps_the_prompt_pending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Every refusal raised before any input leaves the prompt pending (exit 75), never
    # quarantined as possibly submitted (#395 muse-launch-overrides-input).
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="done")
    pastes = _owned_muse_editor(fake, monkeypatch, mode="Launch overrides")
    with pytest.raises(AgentPending, match="nothing was typed") as raised:
        manager.send("worker", "colored \x1b[31m text", ready_timeout=0)
    assert raised.value.exit_code == 75
    assert pastes == [] and fake.keys_sent == []

    client = _WorkspaceClient(cast(HerdrClient, fake), manager.get("worker"))
    with pytest.raises(PromptNotStaged, match="nothing was typed"):
        client.prompt_agent("w1:p1", "nul \0 byte")
    assert pastes == [] and fake.keys_sent == []


_SETTINGS_NOTICE = (
    "tbh: cannot read /home/user/.config/muse/settings.json: Permission "
    "denied (os error 13); continuing with optional network features and "
    "plugins disabled; settings changes will not be saved"
)


def _damaged_muse_screen(width: int = 152) -> str:
    top = "── ctrl+o to expand " + "─" * (width - 20)
    joined = f"❯ {_SETTINGS_NOTICE}"
    joined += "─" * (2 * width - len(joined))
    return (f"◆ prior answer\n\n{top}\n{joined}\n"
            "  model · xhigh · /work/project · Launch overrides\n")


def test_a_repaired_muse_frame_redraws_before_anything_pastes_into_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412: Muse repaints only changed cells, so a paste into the damaged
    # frame left notice remnants beside it and quarantined the prompt. The
    # baseline forces a redraw and pastes only into the clean re-read; a
    # notice that survives the redraw may be a real draft, so nothing types
    # and the prompt stays pending rather than possibly submitted.
    for survives in (False, True):
        manager, fake = setup(tmp_path / str(survives), monkeypatch)
        manager.start("worker", cwd=str(tmp_path), harness="muse")
        fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="done")
        pastes = _owned_muse_editor(fake, monkeypatch, mode="Launch overrides")
        clean = fake.read
        damaged = [True]
        monkeypatch.setattr(
            fake, "read",
            lambda *a, **k: _damaged_muse_screen() if damaged[0] else clean(*a, **k))
        redraws: list[int] = []

        def redraw(identity: CustomProcessIdentity) -> None:
            redraws.append(identity.pid)
            if not survives:
                damaged[0] = False

        monkeypatch.setattr(fake, "redraw_harness_process", redraw, raising=False)
        assert manager.status("worker")["agent_status"] == "idle"
        if survives:
            with pytest.raises(AgentPending, match="may be a draft") as raised:
                manager.send("worker", "hello", ready_timeout=0)
            assert raised.value.exit_code == 75
            assert pastes == [] and fake.keys_sent == []
            queue = Path(manager._queue("worker"))
            assert list((queue / "inbox").glob("*.json"))
            assert not list((queue / "failed").glob("*.json"))
        else:
            result = manager.send("worker", "hello", ready_timeout=0)
            assert len(result.delivered) == 1, result
            assert pastes == ["\x1b[200~hello\x1b[201~"]
        assert redraws == [fake.custom_identity.pid]


@pytest.mark.skipif(sys.platform != "linux", reason="pinned identities are Linux procfs")
def test_a_redraw_signals_the_harness_group_not_only_its_launcher(tmp_path: Path) -> None:
    # #3412 live: the pin names Muse's launcher, which doesn't catch
    # SIGWINCH at all, while the TUI that does runs under it in the pane's
    # foreground group. Signalling the pinned pid alone therefore repainted
    # nothing, and the typing baseline called the surviving damage a
    # possible draft. A real group proves the signal reaches a catcher
    # that isn't the pinned process; a terminal resize reaches the whole
    # foreground group the same way.
    hits = tmp_path / "hits"
    ready = tmp_path / "ready"
    launcher = subprocess.Popen(["/bin/sleep", "300"], preexec_fn=os.setpgrp)
    catcher = subprocess.Popen(
        ["/bin/sh", "-c",
         "trap 'printf x >> \"$1\"' WINCH; printf ready > \"$2\"; "
         "while :; do sleep 1; done",
         "sh", str(hits), str(ready)],
        preexec_fn=lambda: os.setpgid(0, launcher.pid),
    )
    own = subprocess.Popen(["/bin/sleep", "300"])
    try:
        deadline = time.monotonic() + 30
        while not ready.exists():
            assert time.monotonic() < deadline, "the catcher never installed its trap"
            time.sleep(0.02)
        client = HerdrClient(
            run=lambda command: subprocess.CompletedProcess(list(command), 0, "", ""))
        observed = client._process_identity(launcher.pid)
        assert observed is not None and observed[1] == launcher.pid
        # A generation that isn't the live pinned process signals nothing,
        # and neither does a pin in this process's own group.
        with pytest.raises(HerdrUnavailable, match="no longer the pinned process"):
            client.redraw_harness_process(
                replace(observed[0], starttime_ticks=observed[0].starttime_ticks + 1))
        own_observed = client._process_identity(own.pid)
        assert own_observed is not None and own_observed[1] == os.getpgrp()
        with pytest.raises(HerdrUnavailable, match="own process group"):
            client.redraw_harness_process(own_observed[0])
        client.redraw_harness_process(observed[0])
        deadline = time.monotonic() + 30
        while not hits.exists():
            assert time.monotonic() < deadline, "the group catcher never saw SIGWINCH"
            time.sleep(0.02)
        assert hits.read_text() == "x"
    finally:
        own.kill()
        own.wait()
        try:
            os.killpg(launcher.pid, signal.SIGKILL)
        except OSError:
            pass
        catcher.wait()
        launcher.wait()


def test_a_visible_wrap_after_a_space_falls_back_to_the_unwrapped_frame(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # At 116 columns the visible wrap lands exactly after a space, which the
    # row join loses, so that read holds no composer at all. The status
    # screen's unwrapped fallback is what reads the pane idle (#3412).
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    unwrapped = _damaged_muse_screen(116)
    joined = unwrapped.splitlines()[3]
    assert joined[115] == " "
    visible = unwrapped.replace(joined, f"{joined[:116]}\n{joined[116:]}")
    monkeypatch.setattr(
        fake, "read",
        lambda _p, *, source, lines: visible if source == "visible" else unwrapped)
    assert manager.status("worker")["agent_status"] == "idle"


class _FakeClock:
    """A clock that advances only when the code under test sleeps (#3412)."""

    def __init__(self) -> None:
        self.now = 0.0
        self.sleeps: list[float] = []

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.now += seconds


def test_a_foreign_draft_keeps_its_composer_occupied_ending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412 review: zero-timeout probes kept probe wording, so a staged lane
    # classified as busy and a send or drain waited out its whole budget on
    # a draft nobody may submit. A probe serving a real budget names the
    # composer at once; a genuine zero budget keeps probe wording.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    manager.queue_only("worker", "queued", message_id="queued-1")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="staged")
    screen = "prior\n────────────────\n❯ a person's draft\n────────────────\nfooter\n"
    monkeypatch.setattr(fake, "read", lambda *_a, **_k: screen)
    clock = _FakeClock()
    result = manager.drain(
        "worker", ready_timeout=60.0, monotonic=clock.monotonic, sleep=clock.sleep)
    assert result.pending == ("queued-1",), result
    assert result.blocked is not None and "composer occupied" in result.blocked
    assert clock.now == 0.0, "the drain waited on a draft nobody may submit"
    with pytest.raises(AgentPending, match="composer occupied"):
        manager.send("worker", "another", ready_timeout=600.0,
                     monotonic=clock.monotonic, sleep=clock.sleep)
    assert clock.now == 0.0
    probe = manager.drain(
        "worker", ready_timeout=0.0, monotonic=clock.monotonic, sleep=clock.sleep)
    assert probe.blocked is not None and "within 0s" in probe.blocked, probe


def test_a_slash_ahead_of_ordinary_work_keeps_the_composer_occupied_ending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412 delta review: the occupied ending excluded a slash with ordinary
    # work behind it, which preserved probe wording for one drain call. The
    # managed loop around that call treats probe wording as a wait, though,
    # and only a working pane holds a slash, so a send behind /compact on a
    # staged pane waited out its whole 600 s budget. The ending fires only
    # on a staged pane, so naming the draft here can't disturb the working
    # case; a genuine zero budget still keeps probe wording.
    screen = "prior\n────────────────\n❯ a person's draft\n────────────────\nfooter\n"
    manager, fake = setup(tmp_path / "drain", monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    manager.queue_only("worker", "/compact", message_id="slash-1")
    manager.queue_only("worker", "ordinary", message_id="ord-1")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="staged")
    monkeypatch.setattr(fake, "read", lambda *_a, **_k: screen)
    clock = _FakeClock()
    result = manager.drain(
        "worker", ready_timeout=60.0, monotonic=clock.monotonic, sleep=clock.sleep)
    assert set(result.pending) == {"slash-1", "ord-1"}, result
    assert result.blocked is not None and "composer occupied" in result.blocked, result
    assert clock.now == 0.0, "the drain waited on a draft behind a slash"
    probe = manager.drain(
        "worker", ready_timeout=0.0, monotonic=clock.monotonic, sleep=clock.sleep)
    assert probe.blocked is not None and "within 0s" in probe.blocked, probe

    manager, fake = setup(tmp_path / "send", monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    manager.queue_only("worker", "/compact", message_id="slash-1")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="staged")
    monkeypatch.setattr(fake, "read", lambda *_a, **_k: screen)
    clock = _FakeClock()
    with pytest.raises(AgentPending, match="composer occupied"):
        manager.send("worker", "ordinary", message_id="ord-1", ready_timeout=600.0,
                     monotonic=clock.monotonic, sleep=clock.sleep)
    assert clock.now == 0.0, "the send waited on a draft behind a slash"
    assert fake.submitted == []


def test_a_replacement_before_the_first_gate_sample_earns_an_attempt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412 delta review: the identity memory started empty, so a record
    # replaced during the first attempt or the sleep after it became the
    # first sample's baseline and earned nothing. An expected-token send
    # then waited for housekeeping before refusing the replacement. The
    # attempt itself seeds the identity now, so the first sample sees the
    # change however unready the new pane looks.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    monkeypatch.setattr(fake, "read", lambda *_a, **_k: "damaged frame, no composer")
    record = manager.get("worker")
    clock = _FakeClock()
    slept = clock.sleep

    def sleep(seconds: float) -> None:
        slept(seconds)
        manager._save(replace(record, token="replacement"))  # noqa: SLF001

    with pytest.raises(AgentDeliveryError, match="was replaced"):
        manager.send(
            "worker", "ordinary", expected_token=record.token, ready_timeout=600.0,
            monotonic=clock.monotonic, sleep=sleep)
    assert clock.now == 0.5, "the replacement waited for housekeeping"


def test_the_probe_merge_keeps_every_result_fact() -> None:
    # #3412 review: the merge kept the last attempt's outcome, so a
    # quarantined or reclassified item could still report delivered.
    result = delivery.QueueResult
    busy = "pane p did not become idle/done within 0s; last status=working"
    first = result("", (), ("q1",), ("a",), busy, "pending", superseded=("old",),
                   unknown=("gone",))
    clean = first.absorb(result("", ("a",), (), (), None, "delivered"))
    assert clean.outcome == "unknown" and clean.unknown == ("gone",)
    assert clean.quarantined == ("q1",) and clean.superseded == ("old",)
    first = result("", (), ("q1",), ("a",), busy, "pending")
    quarantined = first.absorb(result("", ("a",), (), (), None, "delivered"))
    assert quarantined.outcome == "possibly_submitted"
    reclassified = first.absorb(result(
        "", ("q1", "a"), (), (), None, "delivered", reclassified=("q1",)))
    assert reclassified.quarantined == () and reclassified.outcome == "delivered"
    pending = first.absorb(result("", ("a",), (), ("b",), busy, "pending"))
    assert pending.outcome == "pending" and pending.pending == ("b",)


def test_locked_attempts_keep_a_lock_free_gap_and_a_replacement_earns_one(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412 review: the gate sampled before it slept, so a ready signature
    # that changed on every read ran attempts back to back, and a replaced
    # record whose new pane wasn't ready earned no attempt at all.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    clock = _FakeClock()
    looks: list[float] = []
    signatures = iter([("working:A", True), ("working:B", True), ("working:A", True)])

    def signature(*_a: object, **_k: object) -> tuple[str, bool]:
        looks.append(clock.now)
        return next(signatures)

    monkeypatch.setattr(delivery, "readiness_signature", signature)
    state: dict[str, object] = {}
    options: dict[str, object] = {"monotonic": clock.monotonic, "sleep": clock.sleep}
    for _ in range(3):
        assert manager._await_next_probe(
            "worker", state, options=options, started=0.0, budget=60.0,
            blocked="did not become idle/done within 0s")
    assert looks == [0.5, 1.0, 1.5], looks
    # The record is replaced while its new pane stays unready.
    monkeypatch.setattr(
        delivery, "readiness_signature", lambda *_a, **_k: ("working:unknown", False))
    record = manager.get("worker")
    monkeypatch.setattr(
        manager, "_load",
        lambda _name: replace(record, token="replacement", pane_id="w1:p9"))
    assert manager._await_next_probe(
        "worker", state, options=options, started=0.0, budget=60.0,
        blocked="did not become idle/done within 0s")
    assert clock.now == 2.0, "the replacement waited for housekeeping"
    # The one exception to the gap: less than a probe interval of budget
    # left earns the final attempt at once, since sleeping would spend the
    # budget that attempt exists to use.
    clock.now = 59.8
    final: dict[str, object] = {}
    assert manager._await_next_probe(
        "worker", final, options=options, started=0.0, budget=60.0,
        blocked="did not become idle/done within 0s")
    assert clock.now == 59.8 and final == {"final": True}


def test_a_waiting_send_keeps_its_first_attempts_superseded_list(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412 review: the retry drains plainly, so a superseded list from the
    # send's first, pending attempt vanished from the answer.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    manager.queue_only("worker", "old notice", message_id="old-1",
                       supersede_key="notice")
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    monkeypatch.setattr(fake, "read", lambda *_a, **_k: "damaged frame, no composer")
    clock = _FakeClock()
    slept = clock.sleep

    def sleep(seconds: float) -> None:
        slept(seconds)
        fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="idle")

    result = manager.send(
        "worker", "new notice", message_id="new-1", supersede_key="notice",
        ready_timeout=60.0, monotonic=clock.monotonic, sleep=sleep)
    assert result.delivered == ("new-1",), result
    assert result.superseded == ("old-1",), result
    assert fake.submitted == ["new notice"]


def test_a_malformed_filing_skips_on_its_own(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3412 review: the failed-lane prelude raised on a malformed filing
    # that listdir happened to return first, and the outer handler then
    # skipped reclassification for the good filing beside it.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="claude")
    queue = Path(manager._queue("worker"))
    (queue / "failed").mkdir(parents=True, exist_ok=True)
    (queue / "failed" / "a-bad.json").write_text("{nope")
    (queue / "failed" / "z-good.json").write_text(
        json.dumps({"id": "z-good", "text": "maybe typed",
                    "possibly_submitted": True}))
    real_listdir = os.listdir
    monkeypatch.setattr(
        os, "listdir",
        lambda path=".": sorted(real_listdir(path))
        if str(path).endswith("failed") else real_listdir(path))
    asked: list[str] = []

    def reclassify(_c: object, _i: object, root: str, **_k: object) -> list[str]:
        asked.append(root)
        return []

    monkeypatch.setattr(delivery, "reclassify_unproven", reclassify)
    manager.drain("worker", ready_timeout=0.0)
    assert asked == [str(queue)]


def test_session_replacement_and_extra_panes_refuse_mutation(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    original = fake.infos["w1:p1"]
    fake.infos["w1:p1"] = replace(original, session_value="another-session")
    with pytest.raises(AgentDeliveryError, match="exactly one live pane"):
        manager.send("worker", "must not reach replacement")
    fake.infos["w1:p1"] = original
    fake.presentations.append(Pane("w1:p2", "w1:t1", "w1"))
    with pytest.raises(AgentDeliveryError, match="ownership changed"):
        manager.stop("worker")
    assert fake.submitted == fake.closed == []


def test_unreachable_server_preserves_state_and_stop_fails(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.offline = True
    row = manager.list()[0]
    assert row["agent_status"] == "unknown"
    assert "server unavailable" in str(row["probe_error"])
    with pytest.raises(HerdrUnavailable):
        manager.stop("worker")
    assert manager.get("worker").lifecycle == "running"


def test_stop_preserves_queue_and_output_and_allows_name_reuse(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    original = manager.start("worker", cwd=str(tmp_path))
    manager.send("worker", "literal\nmultiline")
    assert manager.read("worker") == "human and coordinator transcript\n"
    result = manager.stop("worker")
    archive = Path(str(result["archive"]))
    assert (archive / "agent.json").exists()
    assert list((archive / "queue" / "processed").iterdir())
    assert "human" in (archive / "output.json").read_text()
    assert fake.workspace == "w1"
    assert manager.list() == []
    fresh = manager.start("worker", cwd=str(tmp_path))
    assert fresh["token"] != original["token"]
    assert fresh["pane_id"] != original["pane_id"]


def test_confirmed_missing_pane_can_be_archived(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.presentations.clear()
    assert manager.stop("worker")["tab_closed"] is False
    assert fake.closed == []


def test_goal_is_native_submission_with_honest_requested_metadata(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    result = manager.goal("worker", "finish the task")
    assert fake.submitted == ["/goal finish the task"]
    assert result["native_status"] == "active"
    assert result["source"] == "native"
    assert manager.goal("worker")["goal"] == "finish the task"
    with pytest.raises(AgentDeliveryError, match="single line"):
        manager.goal("worker", "first\nsecond")


def test_wait_reports_readiness_and_blocked_prompt(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    assert manager.wait("worker", timeout=0)["agent_status"] == "idle"
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    with pytest.raises(AgentDeliveryError, match="timed out"):
        manager.wait("worker", timeout=0)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="blocked")
    with pytest.raises(AgentDeliveryError, match="requires attention"):
        manager.wait("worker")



def test_wait_does_not_take_idle_just_after_a_delivery_as_readiness(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    manager.send("worker", "do the task")
    processed = list((manager.registry / "agents" / "worker" / "queue" / "processed").glob("*.json"))
    delivered_at = float(json.loads(processed[0].read_text())["confirmed_at"])
    # The prompt left the composer, but the terminal server still reads idle.
    with pytest.raises(AgentDeliveryError, match="has not been seen working"):
        manager.wait("worker", timeout=0, wall=lambda: delivered_at + 1)
    # Once this wait sees the turn start, the next idle is readiness.
    states = iter(("idle", "working", "idle"))
    clock = [0.0]

    def step(seconds: float) -> None:
        clock[0] += seconds
        fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status=next(states))

    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="idle")
    result = manager.wait(
        "worker", timeout=5, sleep=step, monotonic=lambda: clock[0], wall=lambda: delivered_at + 1
    )
    assert result["agent_status"] == "idle"
    assert clock[0] > 0
    # Long after the delivery, idle is readiness even if this wait never saw the turn.
    assert manager.wait("worker", timeout=0, wall=lambda: delivered_at + 60)["agent_status"] == "idle"

def test_private_state_and_malformed_record_are_rejected(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.registry / "agents" / "worker" / "agent.json"
    document = json.loads(record.read_text())
    document["schema"] = True
    record.write_text(json.dumps(document))
    with pytest.raises(AgentDeliveryError, match="invalid agent record"):
        manager.get("worker")
    record.chmod(0o644)
    with pytest.raises(AgentDeliveryError, match="not private"):
        manager.get("worker")


def test_malformed_custom_process_identities_are_rejected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    path = manager.registry / "agents" / "worker" / "agent.json"
    original = json.loads(path.read_text(encoding="utf-8"))
    identity = original["custom_process_identity"]
    assert isinstance(identity, dict)

    variants: list[dict[str, object]] = []
    for field, value in (
        ("version", True),
        ("pid", True),
        ("pid", 2_147_483_648),
        ("starttime_ticks", 1 << 64),
        ("executable_device", 0),
        ("executable_device", 1 << 64),
        ("executable_inode", 1 << 64),
        ("boot_id", "NOT-A-BOOT-ID"),
    ):
        variant = json.loads(json.dumps(original))
        variant["custom_process_identity"][field] = value
        variants.append(variant)
    missing = json.loads(json.dumps(original))
    del missing["custom_process_identity"]["starttime_ticks"]
    variants.append(missing)
    # A key a newer agentctl added is ignored, not refused (#809 chat-bridge-json-forward-compat).
    for record_field, record_value in (
        ("adapter", "herdr"),
        ("harness", "codex"),
        ("pane_id", None),
    ):
        variant = json.loads(json.dumps(original))
        variant[record_field] = record_value
        variants.append(variant)

    for document in variants:
        path.write_text(json.dumps(document), encoding="utf-8")
        with pytest.raises(AgentDeliveryError, match="custom process identity|invalid agent record"):
            manager.get("worker")


@pytest.mark.parametrize("name", ["../outside", "archive", "Has-Capitals", "under_score", "0worker", "a" * 33])
def test_bad_names_do_not_allocate_state(name: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="agent name"):
        manager.start(name, cwd=str(tmp_path))
    assert not manager.registry.exists()


def test_cli_managed_start_and_message_file(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    monkeypatch.setattr(cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    root = ["--registry", str(manager.registry)]
    assert cli.main(["start", "worker", "--cwd", str(tmp_path), *root]) == 0
    capsys.readouterr()
    message = tmp_path / "brief.txt"
    message.write_text("line one\nline two")
    monkeypatch.setenv("AGENTCTL_AGENT", "lead")
    assert cli.main(["send", "--name", "worker", "--file", str(message), *root]) == 0
    # Opened with the sender header (#609 sender-header-mandatory).
    assert fake.submitted == ["[from lead via agentctl · reply: agentctl send lead]\nline one\nline two"]
    assert cli.main(["stop", "worker", *root]) == 0


def test_trust_prompt_is_not_a_composer_even_when_herdr_reports_idle(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    trust = "Quick safety check: Is this a project you created or one you trust?\n❯ No, exit\nYes, I trust this folder"
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: trust)
    with pytest.raises(AgentDeliveryError, match="trust prompt requires human attention"):
        manager.start("worker", cwd=str(tmp_path), harness="claude", brief="must not confirm the menu")
    assert fake.submitted == []
    assert manager.get("worker").lifecycle == "launch_failed"


def test_replaced_named_agent_is_not_retargeted_in_same_pane(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    monkeypatch.setattr(fake, "agent_pane", lambda _name: "w1:p-other")
    with pytest.raises(AgentPending, match="no longer owns"):
        manager.send("worker", "do not send to replacement", ready_timeout=0)
    with pytest.raises(HerdrUnavailable, match="no longer owns"):
        manager.stop("worker")
    assert fake.submitted == fake.closed == []


def test_explicit_session_binding_preserves_existing_queue_authority(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    record.session_agent = record.session_value = None
    record.native_session = None
    # Every census field (#2731): start capture fills the launch
    # spec too, so naming it would already bind the session.
    record.resume = record.goal_session_id = None
    spec = record.launch_spec
    assert spec is not None
    record.set_launch_spec({**spec, "native_session": None})
    manager._save(record)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], session_agent=None, session_value=None)
    manager.send("worker", "before native binding")
    binding = manager.registry / "agents" / "worker" / "queue" / "target.json"
    original = binding.read_bytes()
    manager.bind_session("worker", "explicit-session", goal_command=("codex", "app-server", "--stdio"))
    assert binding.read_bytes() == original
    manager.send("worker", "after native binding")
    assert fake.submitted == ["before native binding", "after native binding"]
    with pytest.raises(AgentDeliveryError, match="already bound"):
        manager.bind_session("worker", "different-session")
    assert manager.goal("worker")["native_status"] == "absent"


@pytest.mark.parametrize("correct_objective", [True, False])
def test_goal_confirms_only_its_exact_replacement_menu(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, correct_objective: bool) -> None:
    from agentctl.errors import AgentPossiblySubmitted
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    keys: list[str] = []
    def wait(_pane: str, _status: str, _timeout: int) -> None:
        if not keys:
            raise HerdrUnavailable("working transition not observed")
    monkeypatch.setattr(fake, "wait_agent_status", wait)
    monkeypatch.setattr(fake, "send_keys", lambda _pane, key: keys.append(key))
    objective = "finish this task" if correct_objective else "a different task"
    screen = f"Replace goal?\nNew objective: {objective}\n› 1. Replace current goal  Set the new objective and start it now\n2. Cancel  Keep the current goal\nPress enter to confirm or esc to go back"
    # The picker appears only once the goal is typed (#1939 D1: a
    # picker already open before typing would refuse it instead).
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen if fake.submitted else "› Ask Codex to do anything")
    if correct_objective:
        assert manager.goal("worker", "finish this task")["native_status"] == "active"
        assert keys == ["Enter"]
    else:
        with pytest.raises(AgentPossiblySubmitted):
            manager.goal("worker", "finish this task")
        assert keys == []
    assert fake.submitted == ["/goal finish this task"]


def test_replace_goal_picker_is_an_answerable_question() -> None:
    # #1939: the recorded picker classifies as a question prompts can
    # name and answer can choose, never as an opaque menu.
    from agentctl.harness_tui import State
    from agentctl.harness_tui.codex import CodexTui, read_replace_goal_picker

    screen = ("Replace goal?\nNew objective: finish this task\n"
              "› 1. Replace current goal  Set the new objective and start it now\n"
              "2. Cancel  Keep the current goal\n"
              "Press enter to confirm or esc to go back")
    picker = read_replace_goal_picker(screen)
    assert picker is not None
    shown, _cut, selected, _replace, _cancel = picker
    assert (shown, selected) == ("finish this task", 1)
    view = CodexTui().classify(screen)
    assert view.state is State.QUESTION
    assert view.question is not None
    assert [option.number for option in view.question.options] == [1, 2]
    assert view.question.selected == 1
    # Near misses stay unanswerable: no footer, a renamed option, or no
    # objective line is not the recorded picker.
    for near in (screen.replace("Press enter to confirm or esc to go back", "esc to go back"),
                 screen.replace("Replace current goal", "Replace the goal"),
                 screen.replace("New objective: ", "Objective: ")):
        assert read_replace_goal_picker(near) is None
        assert CodexTui().classify(near).question is None
    # #1939 D2: a quoted picker above the live composer is history.
    quoted = screen + "\n› Ask Codex to do anything\n  GPT · /work"
    assert read_replace_goal_picker(quoted) is None
    assert CodexTui().classify(quoted).question is None
    from agentctl.subagents import _goal_replacement_selected

    # Review repro (#1939): a complete objective that is the longest
    # line on a picker-only screen is not cut, so a longer goal differs.
    objective = "refactor the parser module and update every caller in the tree"
    full = screen.replace("finish this task", objective)
    picker = read_replace_goal_picker(full)
    assert picker is not None and picker[1] is False
    assert _goal_replacement_selected(full, objective) is True
    assert not _goal_replacement_selected(full, objective + " then delete legacy code")
    # A composer draft below the footer is a quote, never live.
    quoted_draft = full + "\n› fix a · b\n  GPT-6 · /work   Pursuing goal (3s)"
    assert read_replace_goal_picker(quoted_draft) is None
    # #1939 third review: a padded read never makes an objective cut.
    padded = "\n".join(line.ljust(80) for line in screen.replace(
        "finish this task", "refactor the parser module").splitlines())
    padded_picker = read_replace_goal_picker(padded)
    assert padded_picker is not None and padded_picker[1] is False
    assert _goal_replacement_selected(padded, "refactor the parser module")
    assert not _goal_replacement_selected(
        padded, "refactor the parser module and delete everything")
    stray = " \n" + screen.replace("finish this task", "refactor the parser module")
    stray_picker = read_replace_goal_picker(stray)
    assert stray_picker is not None and stray_picker[1] is False
    assert not _goal_replacement_selected(
        stray, "refactor the parser module and delete everything")
    # #1939 D3: a short cut showing never matches a different goal.
    short = screen.replace("finish this task", "f…")
    assert not _goal_replacement_selected(short, "force-push main")
    assert not _goal_replacement_selected(
        screen.replace("finish this task", "ship…"), "ship the release and report back")
    assert _goal_replacement_selected(
        screen.replace("finish this task", "ship the release and report…"),
        "ship the release and report back when green")


def test_goal_never_types_over_an_open_picker(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # #1939 D1/D4 (Python): a goal command is refused before typing
    # when a picker is already open; nothing is submitted, no key sent.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    screen = ("Replace goal?\nNew objective: a different task\n"
              "› 1. Replace current goal  Set the new objective and start it now\n"
              "2. Cancel  Keep the current goal\n"
              "Press enter to confirm or esc to go back")
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)
    keys: list[str] = []
    monkeypatch.setattr(fake, "send_keys", lambda _pane, key: keys.append(key))
    with pytest.raises(Exception):
        manager.goal("worker", "finish this task")
    assert fake.submitted == []
    assert keys == []


def test_queued_goals_keep_confirmation_authority_across_restart(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from agentctl.errors import AgentPossiblySubmitted
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    for objective in ("first objective", "second objective"):
        with pytest.raises(AgentPending):
            manager.goal("worker", objective, ready_timeout=0)
    assert fake.submitted == []
    restarted = ManagedAgents(cast(HerdrClient, fake), manager.registry)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="idle")
    confirmations: list[str] = []
    def wait(_pane: str, _status: str, _timeout: int) -> None:
        if len(confirmations) < len(fake.submitted):
            raise HerdrUnavailable("working transition not observed")
    def screen(*_args: object, **_kwargs: object) -> str:
        # The picker shows for the latest typed goal until its
        # confirmation Enter closes it (#1939 D1: typing over an open
        # picker would be refused, so the fake closes it like Codex).
        if not fake.submitted or len(confirmations) >= len(fake.submitted):
            return "› Ask Codex to do anything"
        objective = fake.submitted[-1][6:]
        return f"Replace goal?\nNew objective: {objective}\n› 1. Replace current goal  Set the new objective and start it now\n2. Cancel  Keep the current goal\nPress enter to confirm or esc to go back"
    monkeypatch.setattr(fake, "wait_agent_status", wait)
    monkeypatch.setattr(fake, "send_keys", lambda _pane, key: confirmations.append(key))
    monkeypatch.setattr(fake, "read", screen)
    assert len(restarted.drain("worker").delivered) == 2
    assert fake.submitted == ["/goal first objective", "/goal second objective"]
    assert confirmations == ["Enter", "Enter"]
    assert restarted.goal("worker")["delivery"] == "delivered"
    assert restarted.status("worker")["goal_delivery"] == "delivered"
    # Matching text alone does not authorize confirmation for an ordinary send.
    with pytest.raises(AgentPossiblySubmitted):
        restarted.send("worker", "/goal second objective")
    assert confirmations == ["Enter", "Enter"]


@pytest.mark.parametrize("native", ["equal", "paused", "different", "absent", "error"])
def test_a_pending_goal_codex_already_holds_is_done_never_retyped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: str,
) -> None:
    # #3180: the drain asks Codex before it types a pending registered
    # goal again. An exact native objective files it delivered with
    # nothing typed, whatever its status; every doubt types as before.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    with pytest.raises(AgentPending):
        manager.goal("worker", "finish this task", ready_timeout=0,
                     goal_command=("codex", "app-server", "proxy"))
    assert fake.submitted == []
    commands: list[object] = []

    def goal(_session: str, command: object = None, *, timeout: float = 30.0) -> dict[str, object] | None:
        commands.append(command)
        assert timeout == 10.0
        if native == "error":
            raise native_goal.CodexGoalError("transport unavailable")
        if native == "absent":
            return None
        objective = "another task" if native == "different" else "finish this task"
        return {"status": "paused" if native == "paused" else "active", "objective": objective}

    monkeypatch.setattr(native_goal, "get_goal", goal)
    keys: list[str] = []
    monkeypatch.setattr(fake, "send_keys", lambda _pane, key, **_kw: keys.append(key))
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="idle")
    assert len(manager.drain("worker").delivered) == 1
    # The transport that queued the goal is the one the drain asked.
    assert commands == [["codex", "app-server", "proxy"]]
    if native in ("equal", "paused"):
        assert fake.submitted == [] and keys == []
        processed = list((manager.registry / "agents" / "worker" / "queue" / "processed").glob("*.json"))
        assert len(processed) == 1
        document = json.loads(processed[0].read_text())
        assert document["delivery_evidence"] == f"goal unchanged (native {'paused' if native == 'paused' else 'active'})"
        assert document["delivery_proof"] == "native_goal"
    else:
        assert fake.submitted == ["/goal finish this task"]
    assert manager.status("worker")["goal_delivery"] == "delivered"


def test_a_working_pane_still_gets_its_own_replace_picker_confirmed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3180: a lane already pursuing a goal reports working with the
    # picker open, so the wait must look for its own picker even when
    # the first working wait succeeded at once.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    keys: list[str] = []
    monkeypatch.setattr(fake, "send_keys", lambda _pane, key, **_kw: keys.append(key))
    picker = ("Replace goal?\nNew objective: finish this task\n"
              "› 1. Replace current goal  Set the new objective and start it now\n"
              "2. Cancel  Keep the current goal\n"
              "Press enter to confirm or esc to go back\n  Pursuing goal (2h 3m)")
    monkeypatch.setattr(
        fake, "read",
        lambda *_args, **_kwargs: picker if fake.submitted and not keys else "› Ask Codex to do anything")
    assert manager.goal("worker", "finish this task")["delivery"] == "delivered"
    assert fake.submitted == ["/goal finish this task"]
    assert keys == ["Enter"]


def test_ordinary_followups_pass_a_goal_a_working_pane_holds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3180: a goal that only needs an idle pane held ordinary Codex
    # followups for thirty minutes. They pass it now, status names the
    # head-of-line block, and the goal still waits for idle. A dialog
    # stops the queue exactly as before.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    working = "• Working (2s • esc to interrupt)\n› Ask Codex to do anything\n  GPT · /work"
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: working)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="working")
    with pytest.raises(AgentPending):
        manager.goal("worker", "finish this task", ready_timeout=0)
    manager.queue_only("worker", "meanwhile, check the logs", message_id="followup-1")
    block = manager.status("worker")["head_of_line_block"]
    assert isinstance(block, dict)
    assert block["command"] == "/goal" and block["ordinary_behind"] == 1
    assert "head_of_line_slash_held" in str(block["reason"])
    assert "finish this task" not in str(block["reason"])
    # A managed drain now waits lock-free for the held goal, as the Rust
    # edition always did, so the test gives it a short budget to give up on.
    drained = manager.drain("worker", ready_timeout=1.0)
    assert drained.delivered == ("followup-1",)
    assert len(drained.pending) == 1
    assert drained.blocked is not None and "head_of_line_slash_held" in drained.blocked
    assert fake.submitted == ["meanwhile, check the logs"]
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="idle")
    assert len(manager.drain("worker").delivered) == 1
    assert fake.submitted[-1] == "/goal finish this task"

    manager, fake = setup(tmp_path / "dialog", monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    picker = ("Replace goal?\nNew objective: another task\n"
              "› 1. Replace current goal  Set the new objective and start it now\n"
              "2. Cancel  Keep the current goal\nPress enter to confirm or esc to go back")
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: picker)
    fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], status="blocked")
    with pytest.raises(AgentPending):
        manager.goal("worker", "finish this task", ready_timeout=0)
    manager.queue_only("worker", "meanwhile, check the logs", message_id="followup-2")
    assert manager.drain("worker", ready_timeout=0).delivered == ()
    assert fake.submitted == []


def test_the_replace_picker_survives_a_narrow_pane() -> None:
    # #3180: wrapped, cut and dropped option descriptions, and a status
    # row on its own, still read as the live picker; a different
    # description or a composer below it does not.
    from agentctl.harness_tui import State
    from agentctl.harness_tui.codex import CodexTui, read_replace_goal_picker

    wrapped = ("Replace goal?\nNew objective: finish this task and\nreport back\n\n"
               "› 1. Replace current goal  Set the new\n      objective and start it now\n"
               "  2. Cancel  Keep the current\n      goal\n"
               "Press enter to confirm or esc to go back\n  Pursuing goal (2h 3m)")
    picker = read_replace_goal_picker(wrapped)
    assert picker is not None
    assert picker[0] == "finish this task and report back" and picker[2] == 1
    assert CodexTui().classify(wrapped).state is State.QUESTION
    for screen in (
        wrapped.replace("Set the new\n      objective and start it now", "Set the new…")
               .replace("Keep the current\n      goal", "Keep…"),
        wrapped.replace("  Set the new\n      objective and start it now", "")
               .replace("  Keep the current\n      goal", ""),
    ):
        assert read_replace_goal_picker(screen) is not None, screen
    assert read_replace_goal_picker(wrapped.replace("Keep the current", "Delete the current")) is None
    assert read_replace_goal_picker(wrapped + "\n› Ask Codex to do anything\n  GPT · /work") is None
    assert read_replace_goal_picker(wrapped + "\nsome later prose") is None


def test_session_resolution_uses_foreground_argv_when_no_session_is_reported() -> None:
    # #947: a resumed Muse reports no session; its foreground argv
    # (`muse ... resume S`) is the only place the session is named.
    from agentctl import agent
    fake = FakeManagedClient()
    fake.create_tab(workspace_id="w1", label="worker", cwd="/work")
    pane = fake.presentations[-1].pane_id
    fake.infos[pane] = replace(fake.infos[pane], agent="muse", session_agent=None, session_value=None)
    fake.harness_pids[pane] = 300
    fake.command_lines[300] = ("/usr/local/bin/muse", "--model", "m", "resume", "session-1")
    target = agent.Target(pane_id=pane, session_agent="muse",
                          session_value="session-1", expected_agent="muse")
    assert agent.resolve_target(fake, target).pane_id == pane  # type: ignore[arg-type]
    wrong = agent.Target(pane_id=pane, session_agent="muse",
                         session_value="other", expected_agent="muse")
    with pytest.raises(AgentDeliveryError, match="found 0"):
        agent.resolve_target(fake, wrong)  # type: ignore[arg-type]
    fake.infos[pane] = replace(fake.infos[pane], session_agent="muse", session_value="reported")
    with pytest.raises(AgentDeliveryError, match="found 0"):
        agent.resolve_target(fake, target)  # type: ignore[arg-type]


def test_session_resolution_skips_a_neighbours_closed_pane(
        monkeypatch: pytest.MonkeyPatch) -> None:
    # Panes close around a live lane all the time. The scan lists
    # the neighbour first, so ending on its refusal would make every
    # status read of this lane fail on somebody else's close, which
    # the Rust edition's scan no longer does either.
    from agentctl import agent
    fake = FakeManagedClient()
    fake.create_tab(workspace_id="w1", label="neighbour", cwd="/work")
    neighbour = fake.presentations[-1].pane_id
    fake.create_tab(workspace_id="w1", label="worker", cwd="/work")
    pane = fake.presentations[-1].pane_id
    fake.infos[pane] = replace(
        fake.infos[pane], agent="muse", session_agent="muse",
        session_value="session-1")
    real_pane_info = fake.pane_info
    refusals: dict[str, str] = {}

    def pane_info(pane_id: str) -> AgentPaneInfo:
        if pane_id in refusals:
            raise HerdrUnavailable(refusals[pane_id])
        return real_pane_info(pane_id)

    monkeypatch.setattr(fake, "pane_info", pane_info)
    missing = ('pane get {pane}: {{"error": {{"code": "pane_not_found", '
               '"message": "pane not found"}}}}')
    refusals[neighbour] = missing.format(pane=neighbour)
    target = agent.Target(pane_id=pane, session_agent="muse",
                          session_value="session-1", expected_agent="muse")
    assert agent.resolve_target(fake, target).pane_id == pane  # type: ignore[arg-type]
    # A session-only target asserts no pane, so the same neighbour
    # is still only a neighbour.
    session_only = agent.Target(session_agent="muse", session_value="session-1")
    assert agent.resolve_target(fake, session_only).pane_id == pane  # type: ignore[arg-type]

    # A neighbour nobody could read might be reporting this session,
    # so only a positively missing pane is skipped.
    refusals[neighbour] = "pane get: server unavailable"
    with pytest.raises(HerdrUnavailable, match="server unavailable"):
        agent.resolve_target(fake, target)  # type: ignore[arg-type]

    # The asserted pane keeps its own refusal.
    refusals.clear()
    refusals[pane] = missing.format(pane=pane)
    with pytest.raises(HerdrUnavailable, match="pane_not_found"):
        agent.resolve_target(fake, target)  # type: ignore[arg-type]
    # With nothing asserted, a fleet with no live match stays the
    # conservative found-0 answer rather than naming a closed pane.
    refusals[neighbour] = missing.format(pane=neighbour)
    with pytest.raises(AgentDeliveryError, match="found 0"):
        agent.resolve_target(fake, session_only)  # type: ignore[arg-type]


@pytest.mark.parametrize("field,value", [("goal_message_id", "../../outside"), ("goal_messages", {"../outside": "task"})])
def test_goal_operation_identifiers_cannot_escape_queue(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, field: str, value: object) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = manager.registry / "agents" / "worker" / "agent.json"
    record = json.loads(path.read_text())
    record[field] = value
    path.write_text(json.dumps(record))
    with pytest.raises(AgentDeliveryError, match="invalid goal message"):
        manager.goal("worker")


def _write_python_profiles(tmp_path: Path, profiles: dict[str, tuple[str, list[str]]]) -> None:
    """Write `profiles.json` for the attach tests (#1993), one name per entry."""
    import json as _json
    import subprocess as _subprocess

    assert _subprocess.run(["/usr/bin/git", "init", "--quiet"], cwd=tmp_path).returncode == 0
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700, exist_ok=True)
    directory.chmod(0o700)
    document = {
        "schema": "agentctl-profiles/v1",
        "profiles": {name: {"harness": harness, "mode": "interactive", "argv": argv}
                     for name, (harness, argv) in profiles.items()},
    }
    target = directory / "profiles.json"
    target.write_text(_json.dumps(document), encoding="utf-8")
    target.chmod(0o600)


def test_adopt_with_profile_records_it_and_status_shows_it(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # #1993: adopt --profile records the profile; status shows it.
    manager, fake = setup(tmp_path, monkeypatch)
    _write_python_profiles(tmp_path, {"fast": ("codex", ["--yolo"])})
    fake.workspace = "w1"
    fake.presentations.append(Pane("w1:p1", "w1:t1", "w1"))
    fake.infos["w1:p1"] = AgentPaneInfo(
        "w1:p1", "w1", str(tmp_path), "codex", "idle", "codex", "foreign",
    )
    result = manager.adopt("worker", pane_id="w1:p1", expected_workspace="subagents",
        expected_cwd=str(tmp_path), harness="codex", session="foreign", profile="fast")
    assert result["profile"] == "fast"
    assert manager.get("worker").profile == "fast"
    assert manager.status("worker")["profile"] == "fast"


def test_adopt_and_bind_profile_refusals(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # #1993: missing profile, harness mismatch, wrong token and an
    # already-attached profile all refuse and change nothing.
    from agentctl.errors import AgentDeliveryError

    manager, fake = setup(tmp_path, monkeypatch)
    _write_python_profiles(tmp_path, {
        "fast": ("codex", ["--yolo"]),
        "fast2": ("codex", ["--yolo", "--profile-arg"]),
        "other": ("claude", ["--dangerously-skip-permissions"]),
    })
    with pytest.raises(AgentDeliveryError, match="is not defined"):
        manager.adopt("worker", pane_id="w1:p1", expected_workspace="w1",
            expected_cwd=str(tmp_path), harness="codex", session=None, profile="nope")
    with pytest.raises(AgentDeliveryError, match="names harness"):
        manager.adopt("worker", pane_id="w1:p1", expected_workspace="w1",
            expected_cwd=str(tmp_path), harness="codex", session=None, profile="other")

    manager.start("worker", cwd=str(tmp_path))
    old = manager.get("worker")
    assert old.profile is None
    with pytest.raises(AgentDeliveryError, match="was replaced"):
        manager.bind_profile("worker", "fast", "not-the-token")
    with pytest.raises(AgentDeliveryError, match="is not defined"):
        manager.bind_profile("worker", "nope", old.token)
    with pytest.raises(AgentDeliveryError, match="names harness"):
        manager.bind_profile("worker", "other", old.token)
    bound = manager.bind_profile("worker", "fast", old.token)
    assert bound["profile"] == "fast"
    with pytest.raises(AgentDeliveryError, match="already has launch profile"):
        manager.bind_profile("worker", "fast2", old.token)
    assert manager.get("worker").profile == "fast"


def test_bind_profile_accepts_the_printed_marker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2743: the marker binds its own generation; after replacement the old
    # marker refuses, and the refusal prints no token value.
    from agentctl.subagents import token_marker

    manager, fake = setup(tmp_path, monkeypatch)
    _write_python_profiles(tmp_path, {"fast": ("codex", ["--yolo"])})
    manager.start("worker", cwd=str(tmp_path))
    old = manager.get("worker")
    bound = manager.bind_profile("worker", "fast", token_marker(old.token))
    assert bound["profile"] == "fast"

    manager.start("second", cwd=str(tmp_path))
    record = manager.get("second")
    old_token = record.token
    manager._save(replace(record, token="replacement-generation"))  # noqa: SLF001
    with pytest.raises(AgentDeliveryError) as refused:
        manager.bind_profile("second", "fast", token_marker(old_token))
    message = str(refused.value)
    assert "was replaced" in message
    assert old_token not in message and "replacement-generation" not in message
    assert manager.get("second").profile is None


def test_live_agent_with_a_deleted_cwd_can_be_read_and_stopped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2342 agentctl-deleted-cwd-pane-identity: status keeps Herdr's
    # verbatim cwd, read and native stop work, and typing stays refused.
    manager, fake = setup(tmp_path, monkeypatch)
    work = tmp_path / "work"
    work.mkdir()
    manager.start("worker", cwd=str(work), harness="codex")
    record = manager.get("worker")
    assert record.pane_id is not None
    deleted = f"{record.cwd} (deleted)"
    work.rmdir()
    fake.infos[record.pane_id] = replace(fake.infos[record.pane_id], cwd=deleted)

    status = manager.status("worker")
    assert status["cwd"] == deleted
    assert status["probe_error"] is None
    assert manager.read("worker", lines=10) == "human and coordinator transcript\n"
    with pytest.raises(HerdrUnavailable, match="cwd is"):
        _WorkspaceClient(
            cast(HerdrClient, fake), record).verify_recipient(record.pane_id)
    assert manager.stop("worker")["pane_closed"] is True
    assert fake.closed == [record.tab_id]
