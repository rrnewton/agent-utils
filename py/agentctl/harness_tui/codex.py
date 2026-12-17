"""Codex default-keymap questions; unknown layouts never receive answer input."""
from __future__ import annotations

import re

from . import AnswerPlan, Option, Question, State, View, navigation, plain


def read_replace_goal_picker(screen: str) -> tuple[str, bool, int | None, str, str] | None:
    """Codex's Replace-goal picker (#1939), strict recorded text: the exact
    title, objective line, both options and the confirm footer, or None.
    Returns (objective as shown, whether it was cut, selected option,
    option 1 text, option 2 text). The objective wraps at the pane edge,
    so a showing cut there (or ended with an ellipsis) counts as cut.
    A narrow pane wraps an option's description onto following rows, cuts
    it with an ellipsis, or drops it altogether (#3180
    codex-goal-pending-retype), so the exact option labels carry the
    match and a description only has to agree with the recorded one as
    far as it shows."""
    raw = screen.splitlines()
    lines = [line.rstrip() for line in raw]
    # The LAST title: a quoted picker in the transcript above a live
    # one is history, never the live question (#1939 D2).
    starts = [i for i, line in enumerate(lines) if line.strip() == "Replace goal?"]
    if not starts:
        return None
    start = starts[-1]
    rest = lines[start + 1:]
    # The footer must end the picker: only status rows may follow it,
    # and no composer may stand below it (#1939 D2).
    footers = [i for i, line in enumerate(rest)
               if line.strip() == "Press enter to confirm or esc to go back"]
    if not footers:
        return None
    footer_at = footers[0]

    def status_row(line: str) -> bool:
        # A composer row below the footer (prompt glyph first) means the
        # block is quoted text above the live composer, never live. The
        # status rows Codex draws under a picker name the model and path,
        # the goal it is pursuing, the context left, or its hints; a
        # narrow pane can leave any one of those on a row of its own,
        # without the separator the full row carries (#3180).
        trimmed = line.strip()
        if not trimmed:
            return True
        if trimmed.startswith(("›", "❯")):
            return False
        lower = trimmed.lower()
        return (" · " in trimmed or "pursuing goal" in lower
                or "context left" in lower or "context remaining" in lower
                or "? for shortcuts" in lower or "esc to interrupt" in lower
                or "tab to queue" in lower or lower.startswith("gpt"))

    if not all(status_row(line) for line in rest[footer_at + 1:]):
        return None
    body_rows = rest[:footer_at]
    objective_at = next(
        (i for i, line in enumerate(body_rows)
         if line.lstrip().startswith("New objective: ")),
        None,
    )
    if objective_at is None:
        return None

    def option_row(line: str, number: int) -> tuple[str, bool] | None:
        trimmed = line.strip()
        selected = trimmed.startswith(("›", "❯"))
        body = trimmed[1:].strip() if selected else trimmed
        if body.startswith(f"{number}. "):
            return body[len(f"{number}. "):].strip(), selected
        return None

    def any_option(line: str) -> bool:
        return option_row(line, 1) is not None or option_row(line, 2) is not None

    rows: list[str] = []
    for line in body_rows[objective_at:]:
        if any_option(line):
            break
        rows.append(line)
    if not rows:
        return None
    shown = rows[0].lstrip().removeprefix("New objective:").strip()
    for row in rows[1:]:
        if row.strip():
            shown += " " + row.strip()
    shown = shown.strip()
    # Only an ellipsis proves a cut (#1939 third review): pane-edge
    # inference from line widths misfires both ways (unpadded reads
    # make a complete longest-line objective look cut; ANSI reads
    # padded to full width make every objective look cut).
    cut = shown.endswith("…")
    if shown.endswith("…"):
        shown = shown[:-1].rstrip()
    if not shown:
        return None

    # Both options, in order, after the objective. A description that
    # wraps continues on the rows under its option, up to the next
    # option or the footer, so those rows join the option's text.
    def option(number: int, after: int) -> tuple[str, bool, int] | None:
        for at in range(after, len(body_rows)):
            found = option_row(body_rows[at], number)
            if found is None:
                continue
            label, selected = found
            for row in body_rows[at + 1:]:
                if any_option(row):
                    break
                if row.strip():
                    label = f"{label} {row.strip()}".strip()
            return label, selected, at
        return None

    first = option(1, objective_at + len(rows))
    if first is None:
        return None
    second = option(2, first[2] + 1)
    if second is None:
        return None
    (replace_label, replace_selected, _), (cancel_label, cancel_selected, _) = first, second

    def names(label: str, base: str, description: str) -> bool:
        # The exact label alone, or the label plus a description that
        # agrees with the recorded one as far as the pane showed it: in
        # full, wrapped back together above, or cut with an ellipsis. A
        # different description, or words after a cut, name another
        # picker and refuse.
        if label == base:
            return True
        if not label.startswith(f"{base} "):
            return False
        shown_description = " ".join(label[len(base):].split()).removesuffix("…").rstrip()
        return bool(shown_description) and description.startswith(shown_description)

    if (not names(replace_label, "Replace current goal",
                  "Set the new objective and start it now")
            or not names(cancel_label, "Cancel", "Keep the current goal")
            or (replace_selected and cancel_selected)):
        return None
    selected = 1 if replace_selected else 2 if cancel_selected else None
    return shown, cut, selected, replace_label, cancel_label


class CodexTui:
    """Codex accepts ordinary follow-ups on Enter while a turn is working."""

    working_followups = True
    working_submit_key = "Enter"
    open_question_keys: tuple[str, ...] = ("shift+left",)
    free_text_clear_key: str | None = "ctrl+u"

    def classify(self, screen: str) -> View:
        """Read default-keymap Codex forms, refusing missing or contradictory layout cues."""
        from agentctl.submission import codex_idle_composer, composer_view

        clean = plain(screen)
        # The Replace-goal picker (#1939): an answerable question, so
        # prompts names it and answer can choose either option. Nothing
        # auto-answers it here; only a goal delivery flow may confirm
        # its own offered goal.
        picker = read_replace_goal_picker(clean)
        if picker is not None:
            shown, _cut, selected, replace_label, cancel_label = picker
            return View(State.QUESTION, Question(
                f"Replace goal?\nNew objective: {shown}",
                (Option(1, replace_label), Option(2, cancel_label)), selected))
        rows = clean.splitlines()
        tail = "\n".join(rows[-16:]).lower()
        footer = next((row.strip().lower() for row in reversed(rows) if row.strip()), "")
        if footer == "enter select · esc back":
            rate_headings = [i for i, row in enumerate(rows) if row.strip() == "Approaching rate limits"]
            if rate_headings:
                rate_last = max(i for i, row in enumerate(rows) if row.strip())
                rate_body = [row.strip() for row in rows[rate_headings[-1] + 1:rate_last] if row.strip()]
                if len(rate_body) == 4:
                    rate_model = re.fullmatch(r"Switch to ([A-Za-z0-9][A-Za-z0-9._-]*) for lower credit usage\?", rate_body[0])
                    rate_parsed = [re.fullmatch(r"(›\s*)?(\d+)\.\s+(.+)", row) for row in rate_body[1:]]
                    rate_options = tuple(Option(int(row[2]), row[3].strip()) for row in rate_parsed if row is not None)
                    rate_selected = [int(row[2]) for row in rate_parsed if row is not None and row[1]]
                    if (rate_model is not None and [item.number for item in rate_options] == [1, 2, 3]
                            and len(rate_selected) == 1
                            and rate_options[0].text.startswith("Switch to " + rate_model[1] + " ")
                            and rate_options[1].text == "Keep current model"
                            and rate_options[2].text.startswith("Keep current model (never show again) ")):
                        return View(State.QUESTION, Question("Approaching rate limits\n" + rate_body[0], rate_options, rate_selected[0]))
            return View(State.MENU)
        if (footer.startswith("enter submit") and "^] skip" in footer
                and ("shift+→ main prompt" in footer or "shift+right main prompt" in footer)):
            # Async questions have a dedicated async_editor but no numbered Question header.
            queued = [i for i, row in enumerate(rows)
                      if row.strip() in ("• Queued follow-up inputs", "Queued follow-up inputs")]
            if queued:
                async_last = max(i for i, row in enumerate(rows) if row.strip())
                parts = re.split(r"\n\s*\n", "\n".join(rows[queued[-1] + 1:async_last]).strip())
                if len(parts) >= 2:
                    async_title = "\n\n".join("\n".join(line.strip() for line in part.splitlines())
                                        for part in parts[:-1]).strip()
                    if async_title and not re.search(r"(?m)^\s*Question \d+/\d+", async_title):
                        option_rows = [re.fullmatch(r"\s*(›\s*)?(\d+)\.\s+(.+)", line)
                                       for line in parts[-1].splitlines()]
                        matched_rows = [row for row in option_rows if row is not None]
                        if len(matched_rows) == len(option_rows):
                            async_options = tuple(Option(int(row[2]), row[3].strip()) for row in matched_rows)
                            async_selected = [int(row[2]) for row in matched_rows if row[1]]
                            if (len(async_selected) == 1 and [item.number for item in async_options]
                                    == list(range(1, len(async_options) + 1))):
                                return View(State.QUESTION, Question(async_title, async_options, async_selected[0]))
                        elif not any(option_rows):
                            async_editor = " ".join(line.strip() for line in parts[-1].splitlines()).removeprefix("›").strip()
                            draft = "" if async_editor == "Type your answer" else async_editor
                            return View(State.QUESTION, Question(async_title, draft=draft))
            return View(State.MENU)
        headers = list(re.finditer(r"(?m)^\s*Question (\d+)/(\d+) \(\d+ unanswered\)\s*$", clean))
        if headers and ("enter to submit answer" in footer or "enter to submit all" in footer):
            header = headers[-1]
            body = clean[header.end():].splitlines()
            options: list[Option] = []
            selected = None
            title: list[str] = []
            draft = ""
            notes = "tab or esc to clear notes" in tail
            editor = False
            for row in body:
                line = row.strip()
                if "enter to submit" in line:
                    break
                match = re.match(r"^\s*(›\s*)?(\d+)\.\s+(.+)$", row)
                if match:
                    number = int(match[2])
                    options.append(Option(number, match[3].strip()))
                    if match[1]:
                        selected = number
                elif line.startswith("›"):
                    editor = True
                    content = line[1:].strip()
                    if content not in ("Type your answer (optional)", "Add notes"):
                        draft = content
                elif line:
                    if options:
                        last = options[-1]
                        options[-1] = Option(last.number, last.text + " " + line)
                    else:
                        title.append(line)
            if not title or not options and not editor:
                return View(State.MENU)
            return View(State.QUESTION, Question("\n".join(title), tuple(options), selected,
                        int(header[2]), notes=notes, draft=draft))
        if "shift+← to answer" in tail or "shift+left to answer" in tail:
            return View(State.QUESTION, Question("Question collapsed; text and options are not visible.", collapsed=True))
        view = composer_view("codex", screen)
        modal_region = footer if view is not None else tail
        if any(label in modal_region for label in ("esc to cancel", "enter to confirm", "trust this folder",
                                                  "allow command?", "enter to submit", "select model")):
            return View(State.MENU)
        if view is not None and ("esc to interrupt" in tail or "tab to queue message" in tail):
            return View(State.WORKING)
        if codex_idle_composer(screen):
            return View(State.IDLE)
        return View(State.UNKNOWN)

    def answer_plan(self, question: Question, option: int | None, text: str | None) -> AnswerPlan:
        """Plan one visible option or empty text answer without guessing hidden state."""
        if option is not None:
            keys = navigation(question, option)
            item = next(item for item in question.options if item.number == option)
            if item.text.startswith("None of the above"):
                raise ValueError("the free-text option needs --text, not --option")
            return AnswerPlan(keys, "Enter", selected=option)
        if text is None or not text.strip() or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in text):
            raise ValueError("--text must be nonempty single-line text without terminal controls")
        if not question.options:
            if question.total != 1 or question.collapsed or question.notes or (question.draft and question.draft != text):
                raise ValueError("free-text question is not empty or has an unsupported layout")
            return AnswerPlan((), "Enter", text=None if question.draft else text)
        other = next((item.number for item in question.options if item.text.startswith("None of the above")), None)
        if other is None:
            raise ValueError("this question has no visible free-text option; choose --option")
        return AnswerPlan(navigation(question, other) + ("Tab",), "Enter", text=text, selected=other)
