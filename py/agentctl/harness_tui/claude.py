"""Claude Code single-question selection forms, distinct from approval menus."""
from __future__ import annotations

import re

from . import (
    TEACH_AUTO_MODE_DIALOG,
    TEACH_AUTO_MODE_DISMISSAL,
    AnswerPlan,
    Option,
    Question,
    State,
    View,
    navigation,
    plain,
)


def _teach_auto_mode(rows: list[str]) -> Question | None:
    """The post-restore auto-mode dialog (#3012), when it is the live
    bottom of the screen: its exact heading last, numbered options
    ``1..n`` with exactly one cursor and exactly one ``Not now``, no
    composer cursor below the heading, and below the last option only
    blank rows, rules or footer hints. The generic form cannot take it
    (its body may name permissions, which reads as a menu), and
    anything less certain -- a quoted dialog above a composer, a
    renamed dismissal, another form underneath -- stays unrecognised
    and is only reported."""
    heading = max(
        (i for i, row in enumerate(rows) if row.strip() == TEACH_AUTO_MODE_DIALOG),
        default=None,
    )
    if heading is None:
        return None
    form = rows[heading + 1:]
    if len(form) > 20:
        return None
    options: list[Option] = []
    selected = None
    last_option = None
    for index, row in enumerate(form):
        match = re.match(r"^\s*(❯\s*)?(\d+)\.\s+(.+)$", row)
        if match:
            if match[1]:
                if selected is not None:
                    return None
                selected = int(match[2])
            options.append(Option(int(match[2]), match[3].strip()))
            last_option = index
        elif "❯" in row:
            return None
    if last_option is None or len(options) < 2 or selected is None:
        return None
    if [option.number for option in options] != list(range(1, len(options) + 1)):
        return None
    if sum(option.text == TEACH_AUTO_MODE_DISMISSAL for option in options) != 1:
        return None
    for row in form[last_option + 1:]:
        lower = row.lower()
        if not (
            not row.strip()
            or (len(row.strip()) >= 3 and set(row.strip()) <= set("─━═"))
            or "esc to" in lower
            or "enter to" in lower
            or "to navigate" in lower
        ):
            return None
    return Question(TEACH_AUTO_MODE_DIALOG, tuple(options), selected, total=1)


class ClaudeTui:
    """Working Claude follow-ups retain the existing explicit opt-in policy."""

    working_followups = True
    working_submit_key = "Enter"
    open_question_keys: tuple[str, ...] = ()
    free_text_clear_key: str | None = None

    def classify(self, screen: str) -> View:
        """Recognize a single selection form without treating approval menus as questions."""
        from agentctl.submission import composer_view

        clean = plain(screen)
        rows = clean.splitlines()
        dialog = _teach_auto_mode(rows)
        if dialog is not None:
            return View(State.QUESTION, dialog)
        # A Claude hook confirmation (``Hook PreToolUse:Bash requires
        # confirmation … Do you want to proceed? 1. Yes 2. No``) is an
        # owner-only decision (#1784): recognize it as a blocking question
        # naming the hook and the first line of its reason, so the watcher
        # can page a person. ``answer_plan`` refuses it: nothing answers
        # it automatically.
        hook = next(
            (i for i, row in enumerate(rows)
             if "hook" in row.lower() and "requires confirmation" in row.lower()),
            None,
        )
        if hook is not None and any("do you want to proceed" in row.lower() for row in rows):
            hook_options: list[Option] = []
            hook_selected = None
            for row in rows:
                match = re.match(r"^\s*(❯\s*)?(\d+)\.\s+(.+)$", row)
                if match:
                    number = int(match[2])
                    hook_options.append(Option(number, match[3].strip()))
                    if match[1]:
                        hook_selected = number
            if len(hook_options) >= 2 and hook_selected is not None:
                reason = next(
                    (
                        row.strip()
                        for row in rows[hook + 1:]
                        if row.strip()
                        and "do you want to proceed" not in row.lower()
                        and not re.match(r"^\s*(❯\s*)?\d+\.\s+", row)
                    ),
                    "",
                )
                heading = rows[hook].strip()
                text = f"{heading}: {reason}" if reason else heading
                return View(
                    State.QUESTION,
                    Question(text, tuple(hook_options), hook_selected, total=1),
                )
        # A permission prompt (`Do you want to proceed? ❯ 1. Yes  2. No`,
        # under a `Bash command` form or a dangerous-operation warning) is
        # an answerable question, not a menu (#2011
        # agentctl-claude-permission-answer). Only the exact form counts:
        # the proceed line, then numbered Yes/No options with one selected.
        proceed = next(
            (i for i, row in enumerate(rows) if "do you want to proceed" in row.lower()),
            None,
        )
        if proceed is not None:
            proceed_options: list[Option] = []
            selected = None
            for row in rows[proceed + 1:]:
                match = re.match(r"^\s*(❯\s*)?(\d+)\.\s+(.+)$", row)
                if match:
                    number = int(match[2])
                    proceed_options.append(Option(number, match[3].strip()))
                    if match[1]:
                        selected = number
            yes_no = (any(o.text.lower().startswith("yes") for o in proceed_options)
                      and any(o.text.lower().startswith("no") for o in proceed_options))
            # A permission context must head the form: a bare proceed
            # selection (the shared corpus's menu row) stays a menu.
            context = next(
                (row.strip() for row in reversed(rows[:proceed])
                 if "dangerous" in row.lower() or "requires confirmation" in row.lower()
                 or "bash command" in row.lower()),
                None,
            )
            if len(proceed_options) >= 2 and selected is not None and yes_no and context is not None:
                return View(State.QUESTION, Question(context, tuple(proceed_options), selected, total=1))
        # Transcript questions above the current form cannot supply its title/options.
        border = max((i for i, row in enumerate(rows) if len(row.strip()) >= 3
                      and set(row.strip()) <= set("─━═")), default=-1)
        rows = rows[border + 1:]
        tail = "\n".join(rows[-16:]).lower()
        footer = next((row.strip().lower() for row in reversed(rows) if row.strip()), "")
        if "enter to select" in footer and "esc to cancel" in footer:
            # Approval/trust and command pickers must never masquerade as questions.
            if any(word in "\n".join(rows).lower() for word in ("do you want to proceed", "trust", "select model", "permission", "bash command")):
                return View(State.MENU)
            options: list[Option] = []
            selected = None
            question = ""
            for row in rows:
                match = re.match(r"^\s*(❯\s*)?(\d+)\.\s+(.+)$", row)
                if match:
                    number = int(match[2])
                    options.append(Option(number, match[3].strip()))
                    if match[1]:
                        selected = number
                elif row.strip().endswith("?"):
                    question = row.strip()
            if question and options and selected is not None:
                count = "\n".join(rows).count("☐") + "\n".join(rows).count("☑")
                return View(State.QUESTION, Question(question, tuple(options), selected, total=max(1, count)))
            return View(State.MENU)
        if "esc to cancel" in tail or "enter to confirm" in tail:
            return View(State.MENU)
        view = composer_view("claude", screen)
        if view is not None:
            return View(State.WORKING if "esc to interrupt" in tail else State.IDLE)
        return View(State.UNKNOWN)

    def answer_plan(self, question: Question, option: int | None, text: str | None) -> AnswerPlan:
        """Plan only a recognized numbered selection; refuse unmodeled text editors."""
        # A hook confirmation is owner-only (#1784): never answered through
        # agentctl, automatically or otherwise; a person answers at the pane.
        if "hook" in question.text.lower() and "requires confirmation" in question.text.lower():
            raise ValueError(
                "this is an owner-only hook confirmation; answer it at the pane "
                "in person — agentctl never answers it"
            )
        if text is not None or option is None:
            raise ValueError("this Claude form supports --option only; free-text forms are not recognized safely")
        keys = navigation(question, option)
        item = next(item for item in question.options if item.number == option)
        if item.text.lower().startswith(("other", "type something")):
            raise ValueError("this option opens another form; answer it interactively")
        return AnswerPlan(keys, "Enter", selected=option)
