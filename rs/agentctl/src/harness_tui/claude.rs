//! Claude single-question selection forms, distinct from permission menus.
use super::{
    navigation, option_row, plain, AnswerPlan, HarnessTui, Question, State, View,
    TEACH_AUTO_MODE_DIALOG, TEACH_AUTO_MODE_DISMISSAL,
};

/// Whether a non-option row is a rule or another form's marker, so the
/// box holds more than the one dialog it claims to.
fn second_marker(row: &str) -> bool {
    let trimmed = row.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = row.to_lowercase();
    (trimmed.chars().count() >= 3
        && trimmed
            .chars()
            .all(|c| matches!(c, '─' | '━' | '═' | '╌' | '┄' | '┈' | '-' | '—' | '_')))
        || trimmed.ends_with('?')
        || row.contains(['❯', '☐', '☑', '✔', '●', '⎿'])
        || [
            "do you want to proceed",
            "requires confirmation",
            "enter to select",
            "enter to confirm",
            "esc to cancel",
            "esc to interrupt",
            "to navigate",
            "tab to amend",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

/// The post-restore auto-mode dialog (#3012), bounded to one drawn form:
/// the box under the screen's last solid rule, its exact heading the
/// box's first row, a selection footer as its last, numbered options
/// `1..n` with exactly one cursor and exactly one `Not now`, no rule,
/// second question, tab, cursor or transcript marker on any non-option
/// row, and only blanks below the last option. A heading quoted in the
/// transcript sits above that rule, so it can never supply the title
/// for a different live form below it; the generic form cannot take the
/// dialog either (its body may name permissions, which reads as a
/// menu). `None` is no heading in the final box; a heading there that
/// fails any check is `Some(None)`, reported unanswerable rather than
/// handed to a looser recogniser that would still read it as the title.
fn teach_auto_mode(rows: &[&str]) -> Option<Option<Question>> {
    let end = rows.iter().rposition(|row| !row.trim().is_empty())? + 1;
    let rows = &rows[..end];
    let rule = rows.iter().rposition(|row| rule_row(row));
    let form = &rows[rule.map_or(0, |index| index + 1)..];
    if !form.iter().any(|row| row.trim() == TEACH_AUTO_MODE_DIALOG) {
        return None;
    }
    Some(teach_auto_mode_form(form, rule.is_some()))
}

fn teach_auto_mode_form(form: &[&str], ruled: bool) -> Option<Question> {
    if !ruled || form.len() > 21 {
        return None;
    }
    let heading = form.iter().position(|row| !row.trim().is_empty())?;
    if form[heading].trim() != TEACH_AUTO_MODE_DIALOG {
        return None;
    }
    let footer = form.last()?.to_lowercase();
    if !(footer.contains("enter to select") || footer.contains("enter to confirm"))
        || !footer.contains("esc to cancel")
    {
        return None;
    }
    // Between heading and footer: options and their plain body or
    // description rows, nothing that starts or marks another form.
    let interior = &form[heading + 1..form.len() - 1];
    let mut options = Vec::new();
    let mut selected = None;
    let mut last_option = None;
    for (index, row) in interior.iter().enumerate() {
        match option_row(row, '❯') {
            Some((option, is_selected)) => {
                if is_selected {
                    if selected.is_some() {
                        return None;
                    }
                    selected = Some(option.number);
                }
                options.push(option);
                last_option = Some(index);
            }
            None if second_marker(row) => return None,
            None => {}
        }
    }
    let last_option = last_option?;
    if options.len() < 2
        || selected.is_none()
        || options
            .iter()
            .enumerate()
            .any(|(position, option)| option.number != position + 1)
        || options
            .iter()
            .filter(|option| option.text == TEACH_AUTO_MODE_DISMISSAL)
            .count()
            != 1
        || interior[last_option + 1..]
            .iter()
            .any(|row| !row.trim().is_empty())
    {
        return None;
    }
    Some(Question {
        text: TEACH_AUTO_MODE_DIALOG.to_owned(),
        options,
        selected,
        total: 1,
        collapsed: false,
        notes: false,
        draft: String::new(),
    })
}
/// Claude Code's folder-trust dialog (#3088
/// claude-folder-trust-answer), as a question a caller may answer
/// explicitly: the screen's last rows are the one drawn form, its
/// question starting its own row (the explanation may follow it
/// there), exactly `1. Yes, I trust this folder` and `2. No, exit`
/// on neighbouring rows with one cursor, plain explanation rows
/// only between the question and the options, and a selection
/// footer last. Anything less exact is no question here and keeps
/// the classification it had, so a dialog quoted above a live
/// composer never becomes one, and the folder-trust recogniser the
/// send guard uses stays the looser one. Recognising it trusts
/// nothing: no automatic path answers it, and the watcher's
/// permission refusal still does not accept it (`No, exit` would
/// quit the harness).
fn folder_trust(rows: &[&str]) -> Option<Question> {
    use crate::harness::claude::{TRUST_ACCEPT, TRUST_QUESTION, TRUST_REFUSE};
    let end = rows.iter().rposition(|row| !row.trim().is_empty())? + 1;
    let rows = &rows[..end];
    let start = rows
        .iter()
        .rposition(|row| row.trim().starts_with(TRUST_QUESTION))?;
    let form = &rows[start..];
    if form.len() > 20 {
        return None;
    }
    let footer = form.last()?.to_lowercase();
    if !(footer.contains("enter to select") || footer.contains("enter to confirm"))
        || !(footer.contains("esc to cancel") || footer.contains("esc to exit"))
    {
        return None;
    }
    let interior = &form[1..form.len() - 1];
    let mut options = Vec::new();
    let mut selected = None;
    let mut first_option = None;
    for (index, row) in interior.iter().enumerate() {
        match option_row(row, '❯') {
            Some((option, is_selected)) => {
                if first_option.is_none() {
                    first_option = Some(index);
                } else if index != first_option.expect("checked") + options.len() {
                    return None;
                }
                if is_selected {
                    if selected.is_some() {
                        return None;
                    }
                    selected = Some(option.number);
                }
                options.push(option);
            }
            None if second_marker(row) => return None,
            None => {}
        }
    }
    let first_option = first_option?;
    if options.len() != 2
        || selected.is_none()
        || options[0].number != 1
        || options[0].text != TRUST_ACCEPT
        || options[1].number != 2
        || options[1].text != TRUST_REFUSE
        || interior[first_option + 2..]
            .iter()
            .any(|row| !row.trim().is_empty())
    {
        return None;
    }
    Some(Question {
        text: TRUST_QUESTION.to_owned(),
        options,
        selected,
        total: 1,
        collapsed: false,
        notes: false,
        draft: String::new(),
    })
}

pub struct ClaudeTui;
impl HarnessTui for ClaudeTui {
    fn working_followups(&self) -> bool {
        true
    }
    fn open_question_keys(&self) -> &'static [&'static str] {
        &[]
    }
    fn classify(&self, screen: &str) -> View {
        let clean = plain(screen);
        match teach_auto_mode(&clean.lines().collect::<Vec<_>>()) {
            Some(Some(question)) => return View::question(question),
            // The heading heads the final box but the form is not the
            // dialog exactly: unanswerable, never a generic question.
            Some(None) => return View::state(State::MenuOrPicker),
            None => {}
        }
        if let Some(question) = folder_trust(&clean.lines().collect::<Vec<_>>()) {
            return View::question(question);
        }
        // A Claude hook confirmation (`Hook PreToolUse:Bash requires
        // confirmation … Do you want to proceed? 1. Yes 2. No`) is an
        // owner-only decision (#1784): recognize it as a blocking question
        // naming the hook and the first line of its reason, so the watcher
        // can page a person instead of reporting unrecognizable text.
        // `answer_plan` refuses it: nothing answers it automatically.
        {
            let rows: Vec<_> = clean.lines().collect();
            let hook = rows.iter().position(|row| {
                let lower = row.to_lowercase();
                lower.contains("hook") && lower.contains("requires confirmation")
            });
            if let Some(hook) = hook {
                let mut options = vec![];
                let mut selected = None;
                for row in &rows {
                    if let Some((option, is_selected)) = option_row(row, '❯') {
                        if is_selected {
                            selected = Some(option.number);
                        }
                        options.push(option);
                    }
                }
                let proceeds = rows
                    .iter()
                    .any(|row| row.to_lowercase().contains("do you want to proceed"));
                if proceeds && options.len() >= 2 && selected.is_some() {
                    let reason = rows[hook + 1..]
                        .iter()
                        .map(|row| row.trim())
                        .find(|row| {
                            !row.is_empty()
                                && !row.to_lowercase().contains("do you want to proceed")
                                && option_row(row, '❯').is_none()
                        })
                        .unwrap_or_default();
                    let heading = rows[hook].trim();
                    let text = if reason.is_empty() {
                        heading.to_owned()
                    } else {
                        format!("{heading}: {reason}")
                    };
                    return View::question(Question {
                        text,
                        options,
                        selected,
                        total: 1,
                        collapsed: false,
                        notes: false,
                        draft: String::new(),
                    });
                }
            }
        }
        // A permission prompt (`Do you want to proceed? ❯ 1. Yes  2. No`,
        // under a `Bash command` form or a dangerous-operation warning) is
        // an answerable question, not a menu: until this recogniser it
        // classified as a menu, so `agentctl answer` refused it while
        // `agentctl prompts` showed it (#2011
        // agentctl-claude-permission-answer). Only the exact form counts:
        // the proceed line, then numbered Yes/No options with one selected.
        {
            let rows: Vec<_> = clean.lines().collect();
            if let Some(proceed) = rows
                .iter()
                .position(|row| row.to_lowercase().contains("do you want to proceed"))
            {
                let mut options = vec![];
                let mut selected = None;
                for row in &rows[proceed + 1..] {
                    if let Some((option, is_selected)) = option_row(row, '❯') {
                        if is_selected {
                            selected = Some(option.number);
                        }
                        options.push(option);
                    }
                }
                let yes_no = options
                    .iter()
                    .any(|option| option.text.to_lowercase().starts_with("yes"))
                    && options
                        .iter()
                        .any(|option| option.text.to_lowercase().starts_with("no"));
                // A permission context must head the form: a bare proceed
                // selection (the shared corpus's menu row) stays a menu.
                let context = rows[..proceed].iter().rev().find(|row| {
                    let lower = row.to_lowercase();
                    lower.contains("dangerous")
                        || lower.contains("requires confirmation")
                        || lower.contains("bash command")
                });
                if let (true, Some(context)) =
                    (options.len() >= 2 && selected.is_some() && yes_no, context)
                {
                    let text = context.trim().to_owned();
                    return View::question(Question {
                        text,
                        options,
                        selected,
                        total: 1,
                        collapsed: false,
                        notes: false,
                        draft: String::new(),
                    });
                }
            }
        }
        let all_rows: Vec<_> = clean.lines().collect();
        let border = all_rows.iter().rposition(|r| {
            r.trim().chars().count() >= 3 && r.trim().chars().all(|c| matches!(c, '─' | '━' | '═'))
        });
        let rows = &all_rows[border.map_or(0, |i| i + 1)..];
        let tail = rows[rows.len().saturating_sub(16)..]
            .join("\n")
            .to_lowercase();
        let footer = rows
            .iter()
            .rev()
            .find(|r| !r.trim().is_empty())
            .map_or(String::new(), |r| r.trim().to_lowercase());
        if footer.contains("enter to select") && footer.contains("esc to cancel") {
            if [
                "do you want to proceed",
                "trust",
                "select model",
                "permission",
                "bash command",
            ]
            .iter()
            .any(|s| rows.join("\n").to_lowercase().contains(s))
            {
                return View::state(State::MenuOrPicker);
            }
            let mut q = Question {
                text: String::new(),
                options: vec![],
                selected: None,
                total: 1,
                collapsed: false,
                notes: false,
                draft: String::new(),
            };
            for row in rows {
                if let Some((option, selected)) = option_row(row, '❯') {
                    if selected {
                        q.selected = Some(option.number);
                    }
                    q.options.push(option);
                } else if row.trim().ends_with('?') {
                    q.text = row.trim().to_owned();
                }
            }
            if !q.text.is_empty() && !q.options.is_empty() && q.selected.is_some() {
                q.total = rows
                    .join("\n")
                    .chars()
                    .filter(|c| matches!(c, '☐' | '☑'))
                    .count()
                    .max(1);
                return View::question(q);
            }
            return View::state(State::MenuOrPicker);
        }
        if tail.contains("esc to cancel") || tail.contains("enter to confirm") {
            return View::state(State::MenuOrPicker);
        }
        if crate::submission::composer_view("claude", screen).is_some() {
            return View::state(if tail.contains("esc to interrupt") {
                State::Working
            } else {
                State::IdleComposer
            });
        }
        View::state(State::Unknown)
    }
    fn answer_plan(
        &self,
        q: &Question,
        option: Option<usize>,
        text: Option<&str>,
    ) -> Result<AnswerPlan, String> {
        // A hook confirmation is never approved through agentctl (#1784):
        // `agentctl answer` refuses it outright; only the watcher's deny
        // sweep may answer it, and only with its refusal (#2421).
        if q.text.to_lowercase().contains("hook")
            && q.text.to_lowercase().contains("requires confirmation")
        {
            return Err(
                "this is an owner-only hook confirmation; answer it at the pane in person — agentctl never answers it"
                    .to_owned(),
            );
        }
        if text.is_some() {
            return Err("this Claude form supports --option only; free-text forms are not recognized safely".to_owned());
        }
        let number = option.ok_or("choose --option")?;
        let keys = navigation(q, number)?;
        if q.options.iter().any(|o| {
            o.number == number
                && ["other", "type something"]
                    .iter()
                    .any(|s| o.text.to_lowercase().starts_with(s))
        }) {
            return Err("this option opens another form; answer it interactively".to_owned());
        }
        Ok(AnswerPlan {
            submit_key: "Enter",
            keys,
            text: None,
            selected: Some(number),
        })
    }
}

/// Rows a Claude permission dialog may span between the rule Claude draws
/// over it and its proceed line (#2421).
const DENIAL_FORM_ROWS: usize = 20;

/// Whether `row` is the solid rule Claude draws over a dialog.
fn rule_row(row: &str) -> bool {
    let trimmed = row.trim();
    trimmed.chars().count() >= 3 && trimmed.chars().all(|c| matches!(c, '─' | '━' | '═'))
}

/// Whether `row` is a footer hint Claude draws under a permission dialog.
fn footer_row(row: &str) -> bool {
    let lower = row.to_lowercase();
    lower.contains("esc to cancel")
        || lower.contains("tab to amend")
        || lower.contains("ctrl+e to explain")
}

/// Whether `row` belongs to a question or picker form (AskUserQuestion and
/// friends), which is never a permission dialog however it is worded.
fn question_row(row: &str) -> bool {
    let lower = row.to_lowercase();
    lower.contains("enter to select")
        || lower.contains("to navigate")
        || row.contains('☐')
        || row.contains('☑')
        || row.contains('✔')
}

/// Claude Code's hook, safety-check or permission-rule confirmation, when
/// recognised well enough to refuse (#2421 agentctl-asks-never-block). This
/// is stricter than `classify`, which only names a prompt:
///
/// - the menu is the contiguous run of option rows right under the LAST
///   `Do you want to proceed?` line, numbered exactly 1..n (n >= 2), with
///   exactly one `❯` cursor; below it only footer hints, rules or blank
///   rows, so the dialog is the live bottom of the screen and no text drawn
///   above the proceed line (a command preview, a heredoc) is ever read as
///   an option;
/// - the dialog box runs from the last solid rule above the proceed line,
///   at most 20 rows up, and the permission context (a hook's `requires
///   confirmation`, a dangerous-operation warning, a permission rule, the
///   `Bash command` form) must be inside it;
/// - no row of the box or menu looks like a question form;
/// - the menu has a `Yes` option and exactly one refusal.
pub(crate) fn permission_denial(screen: &str) -> Option<super::Denial> {
    let clean = plain(screen);
    let all: Vec<&str> = clean.lines().collect();
    let last = all.iter().rposition(|row| !row.trim().is_empty())?;
    let rows = &all[..=last];
    let proceed = rows
        .iter()
        .rposition(|row| row.to_lowercase().contains("do you want to proceed"))?;
    let mut options = Vec::new();
    let mut selected = None;
    let mut selected_text = None;
    let mut index = proceed + 1;
    while let Some((option, is_selected)) = rows.get(index).and_then(|row| option_row(row, '❯')) {
        if is_selected {
            if selected.is_some() {
                return None;
            }
            selected = Some(option.number);
            selected_text = Some(option.text.clone());
        }
        options.push(option);
        index += 1;
    }
    if rows[index..]
        .iter()
        .any(|row| !(row.trim().is_empty() || footer_row(row) || rule_row(row)))
    {
        return None;
    }
    if options.len() < 2
        || options
            .iter()
            .enumerate()
            .any(|(position, option)| option.number != position + 1)
    {
        return None;
    }
    let selected = selected?;
    let rule = rows[..proceed].iter().rposition(|row| rule_row(row))?;
    if proceed - rule > DENIAL_FORM_ROWS {
        return None;
    }
    let form = &rows[rule + 1..proceed];
    if form
        .iter()
        .chain(&rows[proceed..])
        .any(|row| question_row(row))
    {
        return None;
    }
    let lowered: Vec<String> = form.iter().map(|row| row.to_lowercase()).collect();
    let kind = if lowered
        .iter()
        .any(|row| row.contains("hook") && row.contains("requires confirmation"))
    {
        "hook-confirmation"
    } else if lowered.iter().any(|row| {
        row.contains("dangerous")
            || row.contains("requires confirmation")
            || row.contains("bash command")
    }) {
        "permission"
    } else {
        return None;
    };
    if !options
        .iter()
        .any(|option| option.text.to_lowercase().starts_with("yes"))
    {
        return None;
    }
    let deny = super::sole_deny_option(&options)?;
    let prompt: String = form
        .iter()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty() && !row.chars().all(|c| matches!(c, '╌' | '─' | '┄')))
        .collect::<Vec<_>>()
        .join(" · ")
        .chars()
        .take(super::DENIAL_PROMPT_CHARS)
        .collect();
    Some(super::Denial {
        kind,
        prompt,
        options,
        selected: Some(selected),
        selected_text,
        deny,
        // Esc cancels every Claude permission dialog ("Esc to cancel"),
        // which refuses the call: it is the submit key, so a dialog that
        // replaced this one just before the key is refused too.
        submit_key: "Escape",
    })
}
