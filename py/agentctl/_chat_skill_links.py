"""A team a chat bridge serves links the ``agentctl-chat`` skill.

The bridge types chat requests into the coordinator's pane, and the
skill is what teaches that agent how to answer them. Setup links the
suite skills once, when the bridge may still be deferred, so a team
that connects chat later can run for weeks with no agent able to load
the skill at all. Nothing about the bridge fails in that state, which
is why the check belongs in ``doctor`` rather than in delivery
(#3136 chat-skill-link-check).

A user-level link counts too, because some teams install the skill
once per harness for the account rather than once per harness root.
The check reads the team root — the parent of a registry named
``.agentctl``, the layout setup writes — beside those user
directories, and only when discovery proves a bridge serves that registry. A registry that isn't a team's,
and a team nobody bridges to, owe no skill. A bridge discovery cannot
see (its state isn't under ``bridges/`` and the per-user index is off,
or its first run hasn't registered it yet) isn't proved either, so
this check doesn't claim to cover it; setup links the skill when it
configures the bridge, before that first run.
"""
from __future__ import annotations

import os
import stat
from pathlib import Path

from agentctl.skill_install import _user_skill_directories

#: Where setup links the chat skill, relative to the team root, with
#: the harnesses whose user-level link can stand in for each path.
#: Both paths matter: harnesses don't all read the same directory, and
#: setup usually makes the second a link to the first's parent, but a
#: team that keeps two real directories is just as correct when each
#: holds its own link. The agents path is the one Codex and Muse
#: share, so the shared user directory or either harness's own
#: covers it; a team that runs only one of them shouldn't owe the
#: other's.
SKILL_PATHS = (
    (".agents/skills/agentctl-chat", ("agents", "codex", "muse")),
    (".claude/skills/agentctl-chat", ("claude",)),
)

REMEDY = (
    "link .agents/skills/agentctl-chat to the agent-utils checkout's "
    "skills/agentctl-chat and point .claude/skills at ../.agents/skills "
    "(or link .claude/skills/agentctl-chat to the same skill), or link the "
    "skill at user level for the harnesses this team runs, then rerun "
    "agentctl doctor"
)


def team_root(registry: Path) -> Path | None:
    """The team root beside ``registry``, when the registry has the name
    setup gives a team's. An explicitly named registry elsewhere doesn't
    claim a harness around it, so nothing here can say where its agents
    look for skills."""
    return registry.parent if registry.name == ".agentctl" else None


def _names_the_chat_skill(path: Path) -> bool | None:
    """Whether ``SKILL.md`` at ``path`` names the chat skill in its
    frontmatter. ``None`` when the file can't be inspected at all, so an
    unreadable skill isn't reported as the wrong one. Only a regular
    file is opened, and only its head is read, because a doctor run
    shouldn't hang on a pipe or swallow a huge file to learn a name the
    first lines carry."""
    try:
        metadata = path.stat()
    except FileNotFoundError:
        return False
    except OSError:
        return None
    if not stat.S_ISREG(metadata.st_mode):
        return False
    try:
        with path.open("rb") as handle:
            head = handle.read(65_536)
    except OSError:
        return None
    lines = head.decode("utf-8", errors="replace").splitlines()
    if not lines or lines[0].rstrip() != "---":
        return False
    for line in lines[1:]:
        if line.rstrip() == "---":
            break
        if line.startswith("name:"):
            value = line.removeprefix("name:").strip()
            if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                value = value[1:-1]
            return value == "agentctl-chat"
    return False


def _problem(path: Path) -> tuple[str, str] | None:
    """What is wrong with one skill path, as a closed code beside the
    sentence doctor prints. The link itself is part of the contract: a
    copy reads correctly on the day it's made and goes stale at the next
    agent-utils update, which is the same silent drift the check exists
    to catch."""
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return ("missing", "does not exist, so an agent started in the team "
                "root cannot load the agentctl-chat skill")
    except OSError:
        return ("unreadable", "cannot be inspected")
    if not stat.S_ISLNK(metadata.st_mode):
        return ("not-a-link", "is not a link, and a copy goes stale when "
                "agent-utils updates")
    try:
        resolved = Path(os.path.realpath(path, strict=True))
    except OSError:
        return ("broken-link", "is a link that does not resolve")
    wrong = ("not-the-chat-skill", "does not resolve to a directory whose "
             "SKILL.md names agentctl-chat")
    if not resolved.is_dir():
        return wrong
    names = _names_the_chat_skill(resolved / "SKILL.md")
    if names is None:
        return ("unreadable", "cannot be inspected")
    return None if names else wrong


def findings(root: Path) -> list[dict[str, object]]:
    """One ``chat-skill-link`` finding per skill path a team under
    ``root`` can't load the chat skill through. A valid user-level link
    covers a team path that doesn't exist, because that's how some
    teams install the skill, but it doesn't excuse a team path that's
    present and wrong: a copy or a broken link in the harness can
    shadow the user one, and the operator should remove or repair it
    rather than hear that everything is clean. When the only attempt at
    a path is a bad user link, the row names that link, since telling
    the operator the skill is missing would send them looking in the
    wrong place."""
    user = _user_skill_directories()
    rows: list[dict[str, object]] = []
    for relative, harnesses in SKILL_PATHS:
        problem = _problem(root / relative)
        if problem is None:
            continue
        code, sentence = problem
        detail = f"a chat bridge serves this registry, but {relative} {sentence}"
        if code == "missing":
            attempts = [(user[harness] / "agentctl-chat",
                         _problem(user[harness] / "agentctl-chat"))
                        for harness in harnesses if harness in user]
            if any(found is None for _path, found in attempts):
                continue
            bad = next(((path, found) for path, found in attempts
                        if found is not None and found[0] != "missing"), None)
            if bad is not None:
                path, (code, sentence) = bad
                detail = (f"a chat bridge serves this registry, but {relative} "
                          f"does not exist and the user-level {path} {sentence}")
            else:
                detail = (f"a chat bridge serves this registry, but {relative} "
                          "does not exist and no user-level link covers it, so "
                          "an agent started in the team root cannot load the "
                          "agentctl-chat skill")
        rows.append({
            "finding": "chat-skill-link",
            "path": relative,
            "problem": code,
            "detail": detail,
            "remedy": REMEDY,
        })
    return rows
