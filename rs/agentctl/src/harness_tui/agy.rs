//! Antigravity CLI (`agy`) TUI screen classifier for mid-turn follow-ups and status.
use super::{option_row, plain, AnswerPlan, HarnessTui, Question, State, View};
use crate::harness::agy::{footer_running, trailing_queued_rows, Agy};
use crate::harness::HarnessAdapter;

/// Antigravity CLI screen classifier.
pub struct AgyTui;

/// Footer phrases that identify a live modal/picker control bar (only checked in a footer
/// region or a drawn selection menu, never in ordinary transcript prose or composer drafts).
fn is_modal_footer(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.contains("enter to select")
        || lower.contains("enter to confirm")
        || lower.contains("to navigate")
        || lower.contains("tab to amend")
}

/// Whether the trailing non-empty block of `text` is a drawn selection menu: at least 2
/// numbered options with a cursor (`❯`/`›`/`▸`) paired with a modal footer line (`enter to
/// select`, `enter to confirm`, or `esc to cancel`) in the same block. Ordinary transcript
/// prose mentioning `"select model"` or `"do you want to proceed"` does not match.
fn has_drawn_selection_menu(text: &str) -> bool {
    let rows: Vec<&str> = text.lines().collect();
    let tail = &rows[rows.len().saturating_sub(14)..];
    let mut numbered = 0usize;
    let mut selected = false;
    let mut has_footer = false;
    for row in tail {
        let lower = row.trim().to_ascii_lowercase();
        if is_modal_footer(row) || lower.contains("esc to cancel") {
            has_footer = true;
        }
        for cursor in ['❯', '›', '▸'] {
            if let Some((_, is_sel)) = option_row(row, cursor) {
                numbered += 1;
                selected |= is_sel;
                break;
            }
        }
    }
    numbered >= 2 && selected && has_footer
}

impl HarnessTui for AgyTui {
    fn working_followups(&self) -> bool {
        true
    }

    fn working_submit_key(&self) -> &'static str {
        "Enter"
    }

    fn open_question_keys(&self) -> &'static [&'static str] {
        &[]
    }

    fn classify(&self, screen: &str) -> View {
        let clean = plain(screen);
        let tail_box: String = clean
            .lines()
            .rev()
            .take(18)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        if Agy.trust_prompt(&tail_box) {
            return View::state(State::MenuOrPicker);
        }
        let Some(view) = crate::submission::composer_view("agy", screen) else {
            if has_drawn_selection_menu(&clean) || clean.lines().rev().take(6).any(is_modal_footer)
            {
                return View::state(State::MenuOrPicker);
            }
            return View::state(State::Unknown);
        };
        if view.footer.lines().any(is_modal_footer) || has_drawn_selection_menu(&view.transcript) {
            return View::state(State::MenuOrPicker);
        }
        if footer_running(&view) || !trailing_queued_rows(&view).is_empty() {
            View::state(State::Working)
        } else {
            View::state(State::IdleComposer)
        }
    }

    fn answer_plan(
        &self,
        _question: &Question,
        _option: Option<usize>,
        _text: Option<&str>,
    ) -> Result<AnswerPlan, String> {
        Err("agy question forms are not answered automatically".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    use super::*;
    use crate::agent::AgentRuntime;
    use crate::error::Result;
    use crate::submission::{submit_verified, PromptTerminal, Submission, SubmitTimeouts};

    /// Recorded from Antigravity CLI 1.6.5 idle composer (dim placeholder text).
    const AGY_IDLE: &str = "\
 Antigravity CLI 1.6.5
 /tmp/agy-capture
────────────────────────────────────────────────────────────────────────────────
> \x1b[2mAccept-edits mode: file edits auto-approved (shift+tab to cycle)\x1b[22m
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Hydrogen · low";

    /// Recorded from Antigravity CLI 1.6.5 while running a shell command.
    const AGY_RUNNING_COMMAND: &str = "\
○ Running (sleep 6 && echo SLEEP_DONE_MARKER) (ctrl+o to expand)
⣾ Running command... 3s
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Hydrogen · low";

    /// Recorded from Antigravity CLI 1.6.5 while thinking/generating.
    const AGY_THINKING: &str = "\
⣟ Generating...
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Hydrogen · low";

    /// Recorded from Antigravity CLI 1.6.5 with workflow helpers / background tasks running.
    const AGY_WORKFLOW_TASKS: &str = "\
● Running workflow helper (2 background tasks)
────────────────────────────────────────────────────────────────────────────────
> \x1b[2mAuto mode: edits & safe commands auto-approved\x1b[22m
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                  auto · Gemini 4 Neon · high · 2 task(s) · /tasks";

    /// Recorded from Antigravity CLI 1.6.5 with a mid-turn message queued.
    const AGY_QUEUED_MIDTURN: &str = "\
⣾ Running command... 3s
▸ Also include MIDTURN_FOLLOWUP_OK in your next reply. (alt+m to send immediately)
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
Press up to edit queued messages                   accept-edits · Gemini Hydrogen · low";

    /// Modal/picker drawn while an underlying agy composer is still visible.
    const AGY_MODAL_OVER_COMPOSER: &str = "\
Select model
❯ 1. Gemini Hydrogen (Low)
  2. Gemini Neon (High)
Enter to select · Esc to cancel
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Hydrogen · low";

    /// Quote control: transcript and draft mentioning modal/footer phrases must NOT trigger
    /// MenuOrPicker, running, or queued.
    const AGY_QUOTING_PHRASES: &str = "\
● Checked docs: select model, allow once, do you want to proceed, enter to select
  quoted footer: esc to cancel · 2 task(s) · /tasks
  ▸ old quoted line (alt+m to send immediately)
● Finished summarizing.
────────────────────────────────────────────────────────────────────────────────
> select model later
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Hydrogen · low";

    /// Cross-harness control: Claude Code idle screen quoting agy phrases must stay idle.
    const CLAUDE_QUOTING_AGY: &str = "\
● Checked agy footer: esc to cancel and 2 task(s) · /tasks
  ▸ quoted text (alt+m to send immediately)
────────────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────────────
  ? for shortcuts";

    /// Cross-harness control: Codex modal showing esc to cancel must not look like a running turn.
    const CODEX_MODAL_CANCEL: &str = "\
› 1. Keep current model
  2. Switch model
esc to cancel · enter to select";

    /// Cross-harness control: Muse idle screen quoting agy phrases must stay idle.
    const MUSE_QUOTING_AGY: &str = "\
◆ Done checking: esc to cancel
┃
  ? for shortcuts";

    #[test]
    fn classifies_recorded_agy_screens_blocks_modals_and_ignores_quotes() {
        assert_eq!(AgyTui.classify(AGY_IDLE).state, State::IdleComposer);
        assert_eq!(AgyTui.classify(AGY_RUNNING_COMMAND).state, State::Working);
        assert_eq!(AgyTui.classify(AGY_THINKING).state, State::Working);
        assert_eq!(AgyTui.classify(AGY_WORKFLOW_TASKS).state, State::Working);
        assert_eq!(AgyTui.classify(AGY_QUEUED_MIDTURN).state, State::Working);
        assert_eq!(
            AgyTui.classify(AGY_MODAL_OVER_COMPOSER).state,
            State::MenuOrPicker
        );
        // Quote control: prose + draft mentioning "select model", "esc to cancel", etc.
        assert_eq!(
            AgyTui.classify(AGY_QUOTING_PHRASES).state,
            State::IdleComposer
        );
        assert!(AgyTui.working_followups());
        assert!(Agy.verified_submission());
    }

    #[test]
    fn empty_agy_composer_is_not_a_draft_and_typed_text_is() {
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("agy"), AGY_IDLE),
            None
        );
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("agy"), AGY_RUNNING_COMMAND),
            None
        );
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("agy"), AGY_QUOTING_PHRASES).as_deref(),
            Some("select model later")
        );
        // Solid user draft starting with a global hint phrase must NOT be discarded.
        let hint_prefixed_draft = "\
⣾ Running command... 3s
────────────────────────────────────────────────────────────────────────────────
> Press up to edit queued messages — please check this bug
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Hydrogen · low";
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("agy"), hint_prefixed_draft).as_deref(),
            Some("Press up to edit queued messages — please check this bug")
        );
        // Solid user text that literally equals an agy placeholder string must NOT be discarded;
        // only dim/faint placeholder evidence is treated as empty.
        let solid_matching_placeholder = "\
⣾ Running command... 3s
────────────────────────────────────────────────────────────────────────────────
> Auto mode: edits & safe commands auto-approved
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Hydrogen · low";
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("agy"), solid_matching_placeholder)
                .as_deref(),
            Some("Auto mode: edits & safe commands auto-approved")
        );
        // Known Pi with a real lone `>` draft must preserve `Some(">")`.
        let pi_lone_gt = "\
─── Working ────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────";
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("pi"), pi_lone_gt).as_deref(),
            Some(">")
        );
    }

    #[test]
    fn turn_state_and_submission_detect_recorded_agy_screens_and_ignore_quotes() {
        assert!(!crate::turn_state::read_screen_for(Some("agy"), AGY_IDLE).running);
        assert!(!crate::turn_state::read_screen_for(Some("agy"), AGY_QUOTING_PHRASES).running);
        assert_eq!(
            crate::turn_state::read_screen_for(Some("agy"), AGY_QUOTING_PHRASES).queued,
            0
        );
        assert_eq!(
            crate::submission::running_turn_for(Some("agy"), AGY_IDLE),
            Some(false)
        );
        assert_eq!(
            crate::submission::running_turn_for(Some("agy"), AGY_QUOTING_PHRASES),
            Some(false)
        );
        // A quoted queue row at the very end of an otherwise idle transcript (right above
        // the top rule, with idle `? for shortcuts` footer) must not look running or queued.
        let idle_trailing_quoted_queue = "\
Here is the exact queued row format:
▸ quoted follow-up (alt+m to send immediately)
────────────────────────────────────────────────────────────────────────────────
> \x1b[2mAccept-edits mode: file edits auto-approved (shift+tab to cycle)\x1b[22m
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Hydrogen · low";
        assert_eq!(
            AgyTui.classify(idle_trailing_quoted_queue).state,
            State::IdleComposer
        );
        let idle_quoted =
            crate::turn_state::read_screen_for(Some("agy"), idle_trailing_quoted_queue);
        assert!(!idle_quoted.running);
        assert_eq!(idle_quoted.queued, 0);
        assert_eq!(
            crate::submission::running_turn_for(Some("agy"), idle_trailing_quoted_queue),
            Some(false)
        );

        for busy in [
            AGY_RUNNING_COMMAND,
            AGY_THINKING,
            AGY_WORKFLOW_TASKS,
            AGY_QUEUED_MIDTURN,
        ] {
            assert!(
                crate::turn_state::read_screen_for(Some("agy"), busy).running,
                "turn_state missed running agy turn:\n{busy}"
            );
            assert_eq!(
                crate::submission::running_turn_for(Some("agy"), busy),
                Some(true),
                "submission::running_turn_for missed running agy turn:\n{busy}"
            );
        }

        let queued = crate::turn_state::read_screen_for(Some("agy"), AGY_QUEUED_MIDTURN);
        assert!(queued.running);
        assert_eq!(queued.queued, 1);
    }

    #[test]
    fn cross_harness_controls_never_trigger_agy_markers() {
        for (harness, other) in [
            ("claude", CLAUDE_QUOTING_AGY),
            ("codex", CODEX_MODAL_CANCEL),
            ("muse", MUSE_QUOTING_AGY),
        ] {
            let turn = crate::turn_state::read_screen_for(Some(harness), other);
            assert!(!turn.running, "false running on {harness}:\n{other}");
            assert_eq!(turn.queued, 0, "false queued on {harness}:\n{other}");
            let generic = crate::turn_state::read_screen(other);
            assert!(
                !generic.running,
                "false generic running on {harness}:\n{other}"
            );
            assert_eq!(
                generic.queued, 0,
                "false generic queued on {harness}:\n{other}"
            );
            assert_eq!(
                crate::submission::running_turn(other),
                Some(false),
                "false submission::running_turn on {harness}:\n{other}"
            );
        }
    }

    struct ScriptedAgyTerminal {
        screen: RefCell<String>,
        staged: RefCell<String>,
    }

    impl PromptTerminal for ScriptedAgyTerminal {
        fn read_screen(&self, _pane_id: &str) -> Result<String> {
            Ok(self.screen.borrow().clone())
        }

        fn send_text(&self, _pane_id: &str, text: &str) -> Result<()> {
            *self.staged.borrow_mut() = text.to_owned();
            *self.screen.borrow_mut() = format!(
                "○ Running (sleep 6) (ctrl+o to expand)\n\
                 ⣾ Running command... 3s\n\
                 ────────────────────────────────────────────────────────────────────────────────\n\
                 > {text}\n\
                 ────────────────────────────────────────────────────────────────────────────────\n\
                 esc to cancel                                      accept-edits · Gemini Hydrogen · low"
            );
            Ok(())
        }

        fn send_keys(&self, _pane_id: &str, key: &str) -> Result<()> {
            if key == "Enter" {
                let text = self.staged.borrow().clone();
                if !text.is_empty() {
                    *self.screen.borrow_mut() = format!(
                        "⣾ Running command... 4s\n\
                         ▸ {text} (alt+m to send immediately)\n\
                         ────────────────────────────────────────────────────────────────────────────────\n\
                         >\n\
                         ────────────────────────────────────────────────────────────────────────────────\n\
                         Press up to edit queued messages                   accept-edits · Gemini Hydrogen · low"
                    );
                    self.staged.borrow_mut().clear();
                }
            }
            Ok(())
        }
    }

    struct TestRuntime(Cell<Duration>);
    impl AgentRuntime for TestRuntime {
        fn monotonic(&self) -> Duration {
            self.0.get()
        }
        fn sleep(&self, duration: Duration) {
            self.0.set(self.0.get() + duration);
        }
    }

    #[test]
    fn verified_submission_delivers_and_confirms_midturn_agy_followup() {
        let terminal = ScriptedAgyTerminal {
            screen: RefCell::new(AGY_RUNNING_COMMAND.to_owned()),
            staged: RefCell::new(String::new()),
        };
        let timeouts = SubmitTimeouts {
            stage: Duration::from_millis(50),
            stage_grace: Duration::from_millis(10),
            submit: Duration::from_millis(50),
            composer: Duration::from_millis(10),
        };
        let runtime = TestRuntime(Cell::new(Duration::ZERO));
        let result = submit_verified(
            &terminal,
            "w1:p1",
            "agy",
            "change plan: run check B next",
            timeouts,
            &runtime,
        )
        .expect("submit_verified succeeds");
        assert!(
            matches!(result, Submission::Verified(_)),
            "expected Verified submission for agy mid-turn followup, got {result:?}"
        );
    }

    /// Recorded 3-rule Antigravity CLI screen with 1 background timer drawer below the composer.
    const AGY_BG_DRAWER_ONE_TASK: &str = "\
● Finished initial check; waiting for timer.
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
  ● [17:13:13] 15m timer running
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Neon · medium · 1 task(s) · /tasks";

    /// Recorded 3-rule Antigravity CLI screen with cron background task and earlier pasted text in
    /// scrollback (must stay empty composer, never blocked_foreign_draft or blocked_dialog_open).
    const AGY_BG_DRAWER_CRON_WITH_PASTED_SCROLLBACK: &str = "\
> [Pasted 12 lines]
● Scheduled recurring check and went idle.
────────────────────────────────────────────────────────────────────────────────
> \x1b[2mAccept-edits mode: file edits auto-approved (shift+tab to cycle)\x1b[22m
────────────────────────────────────────────────────────────────────────────────
  ● [06:33:45] cron (every 5 minutes) running
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Neon · medium · 1 task(s) · /tasks";

    /// Recorded 3-rule Antigravity CLI screen with 2 background tasks while a turn is also active.
    const AGY_BG_DRAWER_TWO_TASKS: &str = "\
⣾ Running build... 8s
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
  ● [17:13:13] 15m timer running
  ○ [17:14:02] cargo check running
────────────────────────────────────────────────────────────────────────────────
esc to cancel                                      accept-edits · Gemini Neon · medium · 2 task(s) · /tasks";

    /// 3-rule Antigravity CLI screen with a non-empty user draft above the background-task drawer.
    const AGY_BG_DRAWER_WITH_DRAFT: &str = "\
● Waiting on timer.
────────────────────────────────────────────────────────────────────────────────
> check queue after timer fires
────────────────────────────────────────────────────────────────────────────────
  ● [17:13:13] 15m timer running
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Neon · medium · 1 task(s) · /tasks";

    /// Negative control: modal picker drawn inside the bottom rule band while status still counts
    /// a background task must NOT be treated as a passive task drawer.
    const AGY_MODAL_IN_BOTTOM_BAND_WITH_TASK_COUNT: &str = "\
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
Select model
❯ 1. Gemini Hydrogen (Low)
  2. Gemini Neon (High)
Enter to select · Esc to cancel
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Neon · medium · 1 task(s) · /tasks";

    /// Negative control: modal picker drawn above a 3-rule composer + background-task drawer must
    /// still classify as MenuOrPicker.
    const AGY_MODAL_ABOVE_BG_DRAWER: &str = "\
Select model
❯ 1. Gemini Hydrogen (Low)
  2. Gemini Neon (High)
Enter to select · Esc to cancel
────────────────────────────────────────────────────────────────────────────────
>
────────────────────────────────────────────────────────────────────────────────
  ● [17:13:13] 15m timer running
────────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    accept-edits · Gemini Neon · medium · 1 task(s) · /tasks";

    #[test]
    fn three_rule_background_task_drawer_parses_composer_and_keeps_footer_running() {
        for screen in [
            AGY_BG_DRAWER_ONE_TASK,
            AGY_BG_DRAWER_CRON_WITH_PASTED_SCROLLBACK,
            AGY_BG_DRAWER_TWO_TASKS,
        ] {
            let view = crate::submission::composer_view("agy", screen)
                .expect("3-rule bg-task drawer must still locate the > composer");
            assert!(
                view.footer.contains("running"),
                "task drawer lines must stay in view.footer:\n{}",
                view.footer
            );
            assert!(
                crate::harness::agy::background_tasks(&view.footer),
                "status bar task count must stay in view.footer:\n{}",
                view.footer
            );
            assert!(footer_running(&view));
            assert_eq!(AgyTui.classify(screen).state, State::Working);
            assert_eq!(
                crate::turn_state::composer_draft_for(Some("agy"), screen),
                None,
                "empty > composer above bg-task drawer must never report a foreign draft"
            );
            assert_eq!(
                crate::submission::running_turn_for(Some("agy"), screen),
                Some(true)
            );
            assert!(crate::turn_state::read_screen_for(Some("agy"), screen).running);
        }

        // Non-empty solid draft above a 3-rule background-task drawer is preserved.
        let draft_view = crate::submission::composer_view("agy", AGY_BG_DRAWER_WITH_DRAFT)
            .expect("3-rule bg-task drawer with draft must locate composer");
        assert!(footer_running(&draft_view));
        assert_eq!(
            crate::turn_state::composer_draft_for(Some("agy"), AGY_BG_DRAWER_WITH_DRAFT).as_deref(),
            Some("check queue after timer fires")
        );

        // Negative controls: modals/pickers with numbered options + cursor + modal footer must
        // stay MenuOrPicker even when a background-task count is in the status row.
        assert!(
            crate::submission::composer_view("agy", AGY_MODAL_IN_BOTTOM_BAND_WITH_TASK_COUNT)
                .is_none()
        );
        assert_eq!(
            AgyTui
                .classify(AGY_MODAL_IN_BOTTOM_BAND_WITH_TASK_COUNT)
                .state,
            State::MenuOrPicker
        );
        assert_eq!(
            AgyTui.classify(AGY_MODAL_ABOVE_BG_DRAWER).state,
            State::MenuOrPicker
        );
    }

    struct ScriptedAgyBgDrawerTerminal {
        screen: RefCell<String>,
        staged: RefCell<String>,
    }

    impl PromptTerminal for ScriptedAgyBgDrawerTerminal {
        fn read_screen(&self, _pane_id: &str) -> Result<String> {
            Ok(self.screen.borrow().clone())
        }

        fn send_text(&self, _pane_id: &str, text: &str) -> Result<()> {
            *self.staged.borrow_mut() = text.to_owned();
            *self.screen.borrow_mut() = format!(
                "> [Pasted 12 lines]\n\
                 ● Scheduled recurring check and went idle.\n\
                 ────────────────────────────────────────────────────────────────────────────────\n\
                 > {text}\n\
                 ────────────────────────────────────────────────────────────────────────────────\n\
                   ● [06:33:45] cron (every 5 minutes) running\n\
                 ────────────────────────────────────────────────────────────────────────────────\n\
                 ? for shortcuts                                    accept-edits · Gemini Neon · medium · 1 task(s) · /tasks"
            );
            Ok(())
        }

        fn send_keys(&self, _pane_id: &str, key: &str) -> Result<()> {
            if key == "Enter" {
                let text = self.staged.borrow().clone();
                if !text.is_empty() {
                    *self.screen.borrow_mut() = format!(
                        "> {text}\n\
                         ⣾ Working...\n\
                         ────────────────────────────────────────────────────────────────────────────────\n\
                         >\n\
                         ────────────────────────────────────────────────────────────────────────────────\n\
                           ● [06:33:45] cron (every 5 minutes) running\n\
                         ────────────────────────────────────────────────────────────────────────────────\n\
                         esc to cancel                                      accept-edits · Gemini Neon · medium · 1 task(s) · /tasks"
                    );
                    self.staged.borrow_mut().clear();
                }
            }
            Ok(())
        }
    }

    #[test]
    fn verified_submission_delivers_to_agy_with_three_rule_background_task_drawer() {
        let terminal = ScriptedAgyBgDrawerTerminal {
            screen: RefCell::new(AGY_BG_DRAWER_CRON_WITH_PASTED_SCROLLBACK.to_owned()),
            staged: RefCell::new(String::new()),
        };
        let timeouts = SubmitTimeouts {
            stage: Duration::from_millis(50),
            stage_grace: Duration::from_millis(10),
            submit: Duration::from_millis(50),
            composer: Duration::from_millis(10),
        };
        let runtime = TestRuntime(Cell::new(Duration::ZERO));
        let result = submit_verified(
            &terminal,
            "w1:p2",
            "agy",
            "urgent status check",
            timeouts,
            &runtime,
        )
        .expect("submit_verified succeeds");
        assert!(
            matches!(result, Submission::Verified(_)),
            "expected Verified submission with 3-rule bg-task drawer, got {result:?}"
        );
    }
}
