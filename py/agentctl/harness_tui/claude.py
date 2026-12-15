"""Claude Code single-question selection forms, distinct from approval menus."""
from __future__ import annotations

import re

from . import (
    CLAUDE_TRUST_ACCEPT,
    CLAUDE_TRUST_QUESTION,
    CLAUDE_TRUST_REFUSE,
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


def _second_marker(row: str) -> bool:
    """Whether a non-option row is a rule or another form's marker, so
    the box holds more than the one dialog it claims to."""
    trimmed = row.strip()
    if not trimmed:
        return False
    lower = row.lower()
    return bool(
        (len(trimmed) >= 3 and set(trimmed) <= set("─━═╌┄┈-—_"))
        or trimmed.endswith("?")
        or any(marker in row for marker in "❯☐☑✔●⎿")
        or any(
            marker in lower
            for marker in (
                "do you want to proceed",
                "requires confirmation",
                "enter to select",
                "enter to confirm",
                "esc to cancel",
                "esc to interrupt",
                "to navigate",
                "tab to amend",
            )
        )
    )


def _teach_auto_mode(rows: list[str]) -> tuple[bool, Question | None]:
    """The post-restore auto-mode dialog (#3012), bounded to one drawn
    form: the box under the screen's last solid rule, its exact heading
    the box's first row, a selection footer as its last, numbered
    options ``1..n`` with exactly one cursor and exactly one ``Not
    now``, no rule, second question, tab, cursor or transcript marker
    on any non-option row, and only blanks below the last option. A
    heading quoted in the transcript sits above that rule, so it can
    never supply the title for a different live form below it; the
    generic form cannot take the dialog either (its body may name
    permissions, which reads as a menu). ``(False, None)`` is no
    heading in the final box; a heading there that fails any check is
    ``(True, None)``, reported unanswerable rather than handed to a
    looser recogniser that would still read it as the title."""
    while rows and not rows[-1].strip():
        rows = rows[:-1]
    rule = max(
        (i for i, row in enumerate(rows)
         if len(row.strip()) >= 3 and set(row.strip()) <= set("─━═")),
        default=None,
    )
    form = rows[rule + 1:] if rule is not None else rows
    if not any(row.strip() == TEACH_AUTO_MODE_DIALOG for row in form):
        return False, None
    return True, _teach_auto_mode_form(form, rule is not None)


def _teach_auto_mode_form(form: list[str], ruled: bool) -> Question | None:
    if not ruled or len(form) > 21:
        return None
    heading = next((i for i, row in enumerate(form) if row.strip()), None)
    if heading is None or form[heading].strip() != TEACH_AUTO_MODE_DIALOG:
        return None
    footer = form[-1].lower()
    if not (
        ("enter to select" in footer or "enter to confirm" in footer)
        and "esc to cancel" in footer
    ):
        return None
    # Between heading and footer: options and their plain body or
    # description rows, nothing that starts or marks another form.
    interior = form[heading + 1:-1]
    options: list[Option] = []
    selected = None
    last_option = None
    for index, row in enumerate(interior):
        match = re.match(r"^\s*(❯\s*)?(\d+)\.\s+(.+)$", row)
        if match:
            if match[1]:
                if selected is not None:
                    return None
                selected = int(match[2])
            options.append(Option(int(match[2]), match[3].strip()))
            last_option = index
        elif _second_marker(row):
            return None
    if last_option is None or len(options) < 2 or selected is None:
        return None
    if [option.number for option in options] != list(range(1, len(options) + 1)):
        return None
    if sum(option.text == TEACH_AUTO_MODE_DISMISSAL for option in options) != 1:
        return None
    if any(row.strip() for row in interior[last_option + 1:]):
        return None
    return Question(TEACH_AUTO_MODE_DIALOG, tuple(options), selected, total=1)


def _folder_trust(rows: list[str]) -> Question | None:
    """Claude Code's folder-trust dialog (#3088
    claude-folder-trust-answer), as a question a caller may answer
    explicitly: the screen's last rows are the one drawn form, its
    question starting its own row (the explanation may follow it
    there), exactly ``1. Yes, I trust this folder`` and ``2. No,
    exit`` on neighbouring rows with one cursor, plain explanation
    rows only between the question and the options, and a selection
    footer last. Anything less exact is no question here and keeps
    the classification it had, so a dialog quoted above a live
    composer never becomes one, and the folder-trust recogniser the
    send guard uses stays the looser one. Recognising it trusts
    nothing: no automatic path answers it."""
    while rows and not rows[-1].strip():
        rows = rows[:-1]
    start = max(
        (i for i, row in enumerate(rows)
         if row.strip().startswith(CLAUDE_TRUST_QUESTION)),
        default=None,
    )
    if start is None:
        return None
    form = rows[start:]
    if len(form) > 20:
        return None
    footer = form[-1].lower()
    if not (
        ("enter to select" in footer or "enter to confirm" in footer)
        and ("esc to cancel" in footer or "esc to exit" in footer)
    ):
        return None
    interior = form[1:-1]
    options: list[Option] = []
    selected = None
    first_option = None
    for index, row in enumerate(interior):
        match = re.match(r"^\s*(❯\s*)?(\d+)\.\s+(.+)$", row)
        if match:
            if first_option is None:
                first_option = index
            elif index != first_option + len(options):
                return None
            if match[1]:
                if selected is not None:
                    return None
                selected = int(match[2])
            options.append(Option(int(match[2]), match[3].strip()))
        elif _second_marker(row):
            return None
    if first_option is None or selected is None:
        return None
    if options != [Option(1, CLAUDE_TRUST_ACCEPT), Option(2, CLAUDE_TRUST_REFUSE)]:
        return None
    if any(row.strip() for row in interior[first_option + 2:]):
        return None
    return Question(CLAUDE_TRUST_QUESTION, tuple(options), selected, total=1)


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
        headed, dialog = _teach_auto_mode(rows)
        if dialog is not None:
            return View(State.QUESTION, dialog)
        if headed:
            # The heading heads the final box but the form is not the
            # dialog exactly: unanswerable, never a generic question.
            return View(State.MENU)
        trust = _folder_trust(rows)
        if trust is not None:
            return View(State.QUESTION, trust)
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
