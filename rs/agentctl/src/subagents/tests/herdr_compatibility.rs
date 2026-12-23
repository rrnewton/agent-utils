use super::*;

#[derive(Default)]
pub(super) struct Clock(Mutex<Duration>);

impl agent::AgentRuntime for Clock {
    fn monotonic(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap() += duration;
    }
}

pub(super) struct MuseEditor {
    /// The footer's fourth field; empty draws the three-field standard footer.
    mode: String,
    staged: Option<String>,
    history: Vec<String>,
    /// Whether the versioned header is still on screen; Muse 1.4 scrolls it away.
    header: bool,
    /// Pastes longer than this many characters show only as Muse 1.4's placeholder, and the
    /// footer line carries its paste hint while one is staged.
    collapse_over: Option<usize>,
    /// A turn is running: Muse 1.4.14's progress row sits above the editor, and Enter steers
    /// the turn, printing the prompt as a user turn above that row (#505
    /// agentctl-muse-followup).
    pub(super) busy: bool,
    /// Enter leaves the staged prompt where it is, as from a Muse that never accepts it.
    pub(super) ignore_enter: bool,
    /// A clearing key accepts the staged prompt instead (it becomes a user
    /// turn), as when Muse took the prompt while agentctl was taking it back
    /// out (#2683 journal/transcript race model).
    pub(super) accept_on_clear: bool,
    /// A clearing key appends an accepted record for the staged prompt to
    /// this journal file WITHOUT drawing a user turn, as when Muse accepted
    /// in its journal before drawing (#2683 delta MUST B).
    pub(super) journal_on_clear: Option<std::path::PathBuf>,
    /// A command approval form takes the editor's place.
    pub(super) approval: bool,
    /// Muse's peer-approval dialog takes the editor's place (#974).
    pub(super) peer_approval: bool,
    /// A staged paste draws with its first character missing, so it never shows as the exact
    /// prompt, or as a start of it, as a wrap the proof cannot read once did.
    pub(super) garble: bool,
    /// The goal set, if any, as Muse 1.4.15 keeps one: `/goal OBJECTIVE` with another goal set
    /// asks whether to replace it.
    pub(super) goal: Option<String>,
    /// The open replacement question: the command, its new objective, and the selected option.
    pub(super) question: Option<(String, String, u8)>,
    /// The new objective the question shows, when it shows something other than the command's.
    pub(super) question_shows: Option<String>,
    /// Steers that Muse shows as a user turn and then refuses, as around a context compaction:
    /// a few screen reads later the turn is gone, `! steer failed` shows, and the prompt is back
    /// in the editor (#720 agentctl-muse-stale-draft).
    pub(super) failing_steers: usize,
    /// A goal notice drawn right-aligned on the footer, as `Goal (paused · 1d 17h 40m)`.
    pub(super) goal_notice: Option<String>,
    /// Screen reads between a failing steer and its return to the editor.
    pub(super) steer_fails_after_reads: u32,
    /// A failing steer on its way back to the editor: its prompt and the reads left.
    failing: Option<(String, u32)>,
    /// Presses of Enter that Muse misses entirely, leaving the prompt staged.
    pub(super) missed_enters: usize,
    /// Muse is not reading its terminal (#1085 muse-send-staged-unsubmitted): a paste draws only
    /// its first this-many characters, and the rest of it, and every key after it, waits in
    /// `held` until [`Self::release`].
    pub(super) stalled: Option<usize>,
    /// Draw the staged text wrapped at this many columns, as a real Muse editor does:
    /// `❯` on the first row and a two-space indent on every later row (#1323
    /// muse-drawn-prompt-missed). `None` draws it as typed.
    pub(super) wrap_columns: Option<usize>,
    /// Input a stalled Muse has not read yet, in the order it was typed.
    held: Vec<Held>,
    /// The footer's model and effort (#2988 agentctl-live-model-change).
    pub(super) model: String,
    pub(super) effort: String,
    /// The canonical model a switch answer names, when it differs from the footer.
    pub(super) model_answer: Option<String>,
    /// Model selection is unavailable in this session.
    pub(super) model_unavailable: bool,
    /// Enter clears a model command without an answer or footer change.
    pub(super) model_unproved: bool,
    /// Completion rows under a staged model command.
    pub(super) model_menu: bool,
    /// Enter opens a model picker instead of switching.
    pub(super) model_picker: bool,
    /// A second switch answer redraws beside the real one.
    pub(super) model_extra_answer: Option<String>,
    /// The footer model after a switch, when canonicalised.
    pub(super) model_footer: Option<String>,
    /// Muse printed its settings notice at the empty editor's cursor, over
    /// the bottom rule of a 152-column frame (#3412
    /// agentctl-muse-settings-notice). A redraw clears the damage unless
    /// `notice_survives_redraw`, which models a real draft that happens to
    /// be the notice text.
    pub(super) settings_notice: bool,
    pub(super) notice_survives_redraw: bool,
}

/// Input a stalled Muse has not read yet.
#[derive(Clone, Debug)]
enum Held {
    /// The rest of a paste.
    Paste(String),
    /// A key other than Enter.
    Key(String),
    /// Enter.
    Enter,
}

impl Default for MuseEditor {
    fn default() -> Self {
        Self {
            mode: "Auto-review".to_owned(),
            staged: None,
            history: Vec::new(),
            header: true,
            collapse_over: None,
            busy: false,
            ignore_enter: false,
            accept_on_clear: false,
            journal_on_clear: None,
            approval: false,
            peer_approval: false,
            garble: false,
            goal: None,
            question: None,
            question_shows: None,
            failing_steers: 0,
            goal_notice: None,
            steer_fails_after_reads: 3,
            failing: None,
            missed_enters: 0,
            stalled: None,
            held: Vec::new(),
            wrap_columns: None,
            model: "watermelon-preview".to_owned(),
            effort: "xhigh".to_owned(),
            model_answer: None,
            model_unavailable: false,
            model_unproved: false,
            model_menu: false,
            model_picker: false,
            model_extra_answer: None,
            model_footer: None,
            settings_notice: false,
            notice_survives_redraw: false,
        }
    }
}

/// `text` as a Muse editor of `columns` columns draws it: the first row after `❯`, every
/// later row under a two-space indent, long lines wrapped at a word or, for a word longer
/// than a row, at any character (#1323 muse-drawn-prompt-missed).
fn wrapped_editor(text: &str, columns: usize) -> String {
    let width = columns.saturating_sub(2).max(1);
    let mut rows: Vec<String> = Vec::new();
    for line in text.lines() {
        let mut rest = line;
        loop {
            if rest.chars().count() <= width {
                rows.push(rest.to_owned());
                break;
            }
            let head: String = rest.chars().take(width).collect();
            let cut = head.rfind(' ').filter(|at| *at > 0).unwrap_or(head.len());
            rows.push(head[..cut].to_owned());
            rest = rest[cut..].trim_start_matches(' ');
            if rest.is_empty() {
                break;
            }
        }
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            if index == 0 {
                format!("❯ {row}")
            } else {
                format!("  {row}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl MuseEditor {
    pub(super) fn new(mode: &str, header: bool, collapse_over: Option<usize>) -> Self {
        Self {
            mode: mode.to_owned(),
            header,
            collapse_over,
            ..Self::default()
        }
    }

    pub(super) fn screen(&self) -> String {
        if self.settings_notice && self.staged.is_none() {
            let notice = "tbh: cannot read /home/user/.config/muse/settings.json: \
                          Permission denied (os error 13); continuing with optional \
                          network features and plugins disabled; settings changes \
                          will not be saved";
            let top = format!("── ctrl+o to expand {}", "─".repeat(132));
            let joined = format!("❯ {notice}{}", "─".repeat(115));
            let progress = if self.busy {
                "\n◇ Calling tools (3s · esc to interrupt)"
            } else {
                ""
            };
            return format!(
                "{}{progress}\n{top}\n{joined}\n  model · xhigh · /work/project · \
                 Launch overrides\n",
                self.history.join("\n")
            );
        }
        // Muse counts code points, CRLF as one, a tab as four (rs/agentctl/testdata/muse-frames.json,
        // #1085 muse-send-staged-unsubmitted).
        let length = crate::client::muse_paste_length;
        let collapsed = self
            .staged
            .as_deref()
            .filter(|text| self.collapse_over.is_some_and(|limit| length(text) > limit));
        let editor = match (collapsed, self.staged.as_ref()) {
            _ if self.question.is_some() => {
                let (command, new, selected) = self.question.as_ref().expect("question");
                let mark = |option: u8| if *selected == option { "⟩" } else { " " };
                format!(
                    "❯ {command}\n  Replace the current goal?\n  Current  {}\n           active · \
                     40%\n  New      {}\n  Replacing ends the current goal. Its progress is not \
                     carried over.\n  {} 1. Keep current goal\n  {} 2. Replace with new goal\n  \
                     Enter to confirm · Esc to cancel",
                    self.goal.as_deref().unwrap_or_default(),
                    self.question_shows.as_deref().unwrap_or(new),
                    mark(1),
                    mark(2)
                )
            }
            _ if self.approval => "Would you like to run the following command?\n  $ date\n\
                                   ⟩ 1. Allow this stage once (y)\n  2. Abort the entire command (esc)"
                .to_owned(),
            _ if self.peer_approval => "Message from coordinator\n\ncoordinator sent a message to this session and is asking for a reply:\n  1. Allow once\n  2. Reject once\n  3. Allow for this session\n  4. Block"
                .to_owned(),
            (Some(text), _) => format!("❯ [Pasted Content {} chars]", length(text)),
            (None, Some(text)) if self.garble => {
                format!("❯ {}", text.chars().skip(1).collect::<String>())
            }
            (None, Some(text)) if self.wrap_columns.is_some() => {
                wrapped_editor(text, self.wrap_columns.unwrap())
            }
            (None, Some(text)) if self.model_menu && text.starts_with("/model ") => {
                format!("❯ {text}\n  /model  Change the model")
            }
            (None, Some(text)) => format!("❯ {text}"),
            (None, None) => "❯".to_owned(),
        };
        let progress = if self.busy {
            "\n◇ Calling tools (3s · esc to interrupt)"
        } else {
            ""
        };
        let header = if self.header { "Muse Code 1.3.0\n" } else { "" };
        let mode = if self.mode.is_empty() {
            String::new()
        } else {
            format!(" · {}", self.mode)
        };
        let notice = if collapsed.is_some() {
            "             Paste again to expand for editing"
        } else if let Some(goal) = self.goal_notice.as_deref() {
            return format!(
                "{header}{}{progress}\n────────────\n{editor}\n────────────\n{} · {} · /work/project{mode}   {goal}\n",
                self.history.join("\n"), self.model, self.effort
            );
        } else {
            ""
        };
        format!(
            "{header}{}{progress}\n────────────\n{editor}\n────────────\n{} · {} · /work/project{mode}{notice}\n",
            self.history.join("\n"), self.model, self.effort
        )
    }

    pub(super) fn paste(&mut self, prompt: &str) {
        assert!(
            self.staged.is_none(),
            "test input must target an empty editor"
        );
        if let Some(drawn) = self.stalled {
            let cut = prompt
                .char_indices()
                .nth(drawn)
                .map_or(prompt.len(), |(index, _)| index);
            if cut > 0 {
                self.staged = Some(prompt[..cut].to_owned());
            }
            self.held.push(Held::Paste(prompt[cut..].to_owned()));
            return;
        }
        self.staged = Some(prompt.to_owned());
    }

    /// The stalled Muse reads its terminal again: everything it held is applied in order.
    pub(super) fn release(&mut self) -> Vec<String> {
        self.stalled = None;
        let mut submitted = Vec::new();
        for input in std::mem::take(&mut self.held) {
            match input {
                Held::Paste(rest) => {
                    let mut staged = self.staged.take().unwrap_or_default();
                    staged.push_str(&rest);
                    self.staged = (!staged.is_empty()).then_some(staged);
                }
                Held::Key(key) => self.key(&key),
                Held::Enter => submitted.extend(self.enter()),
            }
        }
        submitted
    }

    /// One screen read passes: a failing steer comes closer to returning to the editor.
    pub(super) fn tick(&mut self) {
        let Some((prompt, reads)) = self.failing.take() else {
            return;
        };
        if reads > 1 {
            self.failing = Some((prompt, reads - 1));
            return;
        }
        let turn = format!("❯ {prompt}");
        if let Some(index) = self.history.iter().rposition(|row| *row == turn) {
            self.history.remove(index);
        }
        self.history
            .push("  ! steer failed: the context was compacted".to_owned());
        if self.staged.is_none() {
            self.staged = Some(prompt);
        }
    }

    /// The context compaction a failing steer waits on finishes now, however many reads were
    /// left: the steer fails and its prompt comes back to the editor.
    pub(super) fn finish_compaction(&mut self) {
        if let Some((_, reads)) = self.failing.as_mut() {
            *reads = 1;
        }
        self.tick();
    }

    pub(super) fn enter(&mut self) -> Option<String> {
        if self.stalled.is_some() {
            self.held.push(Held::Enter);
            return None;
        }
        if self.ignore_enter || self.approval {
            return None;
        }
        if self.missed_enters > 0 && self.staged.is_some() {
            self.missed_enters -= 1;
            return None;
        }
        if let Some((command, new, selected)) = self.question.take() {
            // Replace sets the new goal; Keep leaves the command's text in the editor.
            if selected == 2 {
                self.history.push(format!("◆ Goal set — {new}"));
                self.goal = Some(new);
            } else {
                self.staged = Some(command);
            }
            return None;
        }
        let prompt = self.staged.take()?;
        // Muse 1.4.29 (#2988): a direct model switch answers on its own
        // row and redraws the footer; an unavailable session says so.
        if let Some(model) = prompt.strip_prefix("/model ") {
            if self.model_unavailable {
                self.history
                    .push("◆ model selection is not available for this session".to_owned());
            } else if self.model_picker {
                self.history
                    .push("Choose a model\n  ⟩ model-first\n    model-second".to_owned());
            } else if !self.model_unproved {
                self.model = self
                    .model_footer
                    .clone()
                    .unwrap_or_else(|| model.to_owned());
                self.effort = "high".to_owned();
                let answer = self.model_answer.as_deref().unwrap_or(model);
                self.history.push(format!("  Model set to {answer}"));
                if let Some(extra) = self.model_extra_answer.clone() {
                    self.history.push(format!("  Model set to {extra}"));
                }
            }
            return Some(prompt);
        }
        // Muse answers a `/goal` command on a row of its own and prints no user turn for it.
        if let Some(argument) = crate::goal_command::argument(&prompt).map(str::to_owned) {
            let argument = argument.as_str();
            if self.goal.is_some() && !crate::goal_command::is_subcommand(argument) {
                self.question = Some((prompt.clone(), argument.to_owned(), 2));
                return None;
            }
            self.history.push(format!("◆ Goal set — {argument}"));
            self.goal = Some(argument.to_owned());
            return Some(prompt);
        }
        if self.busy {
            self.history.push(format!("❯ {prompt}"));
            if self.failing_steers > 0 {
                self.failing_steers -= 1;
                self.failing = Some((prompt.clone(), self.steer_fails_after_reads));
            }
        } else {
            self.history.push(format!("❯ {prompt}\n◆ response"));
        }
        Some(prompt)
    }

    /// `ctrl+u` deletes the editor's one row of text; `backspace` on an empty row does nothing.
    pub(super) fn key(&mut self, key: &str) {
        if self.stalled.is_some() {
            self.held.push(Held::Key(key.to_owned()));
            return;
        }
        if let Some((command, _, selected)) = self.question.as_mut() {
            match key {
                "Up" => *selected = 1,
                "Down" => *selected = 2,
                "Escape" => {
                    self.staged = Some(command.clone());
                    self.question = None;
                }
                _ => {}
            }
            return;
        }
        if key == "ctrl+u" && !self.approval {
            if let Some(journal) = self.journal_on_clear.clone() {
                if let Some(prompt) = self.staged.take() {
                    let record = serde_json::json!({
                        "payload_type": "runtime.user_intent.accepted",
                        "payload": {"model_messages": [
                            {"content": [{"kind": "text", "text": prompt}]}
                        ]},
                    });
                    let mut line = record.to_string();
                    line.push('\n');
                    let _ = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&journal)
                        .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()));
                }
            } else if self.accept_on_clear {
                if let Some(prompt) = self.staged.take() {
                    self.history.push(format!("❯ {prompt}\n◆ response"));
                }
            } else {
                self.staged = None;
            }
        }
    }

    /// Stage text as an operator typing into the editor would.
    pub(super) fn draft(&mut self, text: &str) {
        self.staged = Some(text.to_owned());
    }

    /// Show one transcript row above the editor.
    pub(super) fn show(&mut self, row: &str) {
        self.history.push(row.to_owned());
    }

    /// The staged editor text, if any.
    pub(super) fn staged(&self) -> Option<&str> {
        self.staged.as_deref()
    }
}

fn prepare_muse(fixture: &Fixture, report_native: bool) -> AdoptOptions {
    fixture.prepare_foreign();
    fixture
        .client
        .custom_reported
        .store(true, Ordering::Relaxed);
    fixture
        .client
        .report_session
        .store(report_native, Ordering::Relaxed);
    *fixture.client.muse_editor.lock().unwrap() = Some(MuseEditor::default());
    let mut options = fixture.adopt_options();
    options.harness = "muse".to_owned();
    options
}

fn quick_delivery() -> DrainOptions {
    DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_millis(50),
        ..DrainOptions::default()
    }
}

fn no_input(fixture: &Fixture) {
    assert!(fixture.client.literal_pastes.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    assert!(fixture.client.runs.lock().unwrap().is_empty());
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

#[test]
fn herdr_093_muse_adoption_keeps_foreign_ownership_and_initial_runtime_anchors() {
    for report_native in [false, true] {
        let fixture = Fixture::new();
        let options = prepare_muse(&fixture, report_native);
        fixture
            .client
            .expect_supported
            .store(true, Ordering::Relaxed);
        let manager = fixture.manager();
        let status = manager.adopt("foreign", options).unwrap();
        let record = manager.load("foreign").unwrap();
        assert_eq!(status["adapter"], "herdr-foreign");
        assert_eq!(status["agent_status"], "idle");
        assert_eq!(record.harness, "muse");
        assert_eq!(record.harness_anchor(), Some(&Fake::harness(300)));
        assert_eq!(record.terminal_id.as_deref(), Some("term-owned"));
        assert_eq!(
            record.foreign_shell_identity,
            Some(Fake::foreign_shell_identity())
        );
        assert!(record.custom_process_identity.is_none());
        assert!(!record.pane_reported_by_agentctl);
        assert!(fixture.client.labels.lock().unwrap().is_empty());
        assert!(fixture.client.herdr_names.lock().unwrap().is_empty());
        if report_native {
            assert_eq!(
                record.native_session,
                Some(NativeSession::new("muse", "thread", "observed"))
            );
        } else {
            assert!(record.native_session.is_none());
        }
        let prompt = "literal $(not-a-command) ; 'quoted'\nmentions Auto-review";
        let result = manager
            .send_identified_with_runtime(
                "foreign",
                prompt,
                quick_delivery(),
                "literal",
                &Clock::default(),
            )
            .unwrap();
        assert_eq!(result.delivered, ["literal"]);
        assert_eq!(
            *fixture.client.literal_pastes.lock().unwrap(),
            [(
                "owned".to_owned(),
                format!("{BRACKETED_PASTE_START}{prompt}{BRACKETED_PASTE_END}")
            )]
        );
        assert_eq!(
            *fixture.client.keys_sent.lock().unwrap(),
            [("owned".to_owned(), "Enter".to_owned())]
        );
        assert!(fixture.client.runs.lock().unwrap().is_empty());
        let processed = agent::read_private_json(
            &fixture
                .root
                .join("registry/agents/foreign/queue/processed/literal.json"),
        )
        .unwrap();
        assert_eq!(processed["delivery_state"], "processed");
        assert!(processed["confirmed_at"].is_number());
        assert_eq!(processed["delivery_attempts"], 0);
        manager.rename("foreign", "renamed").unwrap();
        let renamed = manager.load("renamed").unwrap();
        assert_eq!(renamed.token, record.token);
        assert_eq!(renamed.harness_identity, record.harness_identity);
        assert_eq!(
            renamed.foreign_shell_identity,
            record.foreign_shell_identity
        );
        assert_eq!(renamed.adapter, "herdr-foreign");
        assert!(fixture.client.herdr_names.lock().unwrap().is_empty());
        assert!(fixture.client.labels.lock().unwrap().is_empty());
        let stopped = manager.stop("renamed").unwrap();
        assert_eq!(stopped["pane_closed"], false);
        assert!(fixture.client.closed.lock().unwrap().is_empty());
        assert!(fixture
            .client
            .panes
            .lock()
            .unwrap()
            .iter()
            .any(|pane| pane.pane_id == "owned"));
        assert!(Path::new(stopped["archive"].as_str().unwrap())
            .join("queue/processed/literal.json")
            .is_file());
    }
}

#[test]
fn herdr_093_muse_adoption_requires_process_and_terminal_even_when_native_session_matches() {
    for report_native in [false, true] {
        for failure in ["process", "terminal", "empty_terminal", "replacement"] {
            let fixture = Fixture::new();
            let options = prepare_muse(&fixture, report_native);
            match failure {
                "process" => fixture
                    .client
                    .missing_harness_identity
                    .store(true, Ordering::Relaxed),
                "terminal" => fixture
                    .client
                    .missing_terminal
                    .store(true, Ordering::Relaxed),
                "empty_terminal" => {
                    fixture
                        .client
                        .terminals
                        .lock()
                        .unwrap()
                        .insert("owned".to_owned(), String::new());
                }
                _ => fixture
                    .client
                    .replace_harness_after_pin
                    .store(true, Ordering::Relaxed),
            }
            let error = fixture.manager().adopt("foreign", options).unwrap_err();
            assert!(
                error.to_string().contains("harness") || error.to_string().contains("terminal"),
                "{failure}: {error}"
            );
            assert!(!fixture.root.join("registry/agents/foreign").exists());
            no_input(&fixture);
        }
    }
}

#[test]
fn herdr_093_muse_adoption_refuses_native_contradictions_and_duplicate_owners() {
    for pair in [
        (Some("codex"), Some("thread")),
        (Some("muse"), None),
        (None, Some("thread")),
        (Some("muse"), Some("")),
    ] {
        let fixture = Fixture::new();
        let options = prepare_muse(&fixture, true);
        *fixture.client.session_override.lock().unwrap() =
            Some((pair.0.map(str::to_owned), pair.1.map(str::to_owned)));
        assert!(fixture.manager().adopt("foreign", options).is_err());
        assert!(!fixture.root.join("registry/agents/foreign").exists());
        no_input(&fixture);
    }
    let fixture = Fixture::new();
    let options = prepare_muse(&fixture, true);
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "another".to_owned(),
        tab_id: "another-tab".to_owned(),
        workspace_id: "another-workspace".to_owned(),
    });
    fixture
        .client
        .duplicate_session
        .store(true, Ordering::Relaxed);
    assert!(fixture.manager().adopt("foreign", options).is_err());
    assert!(!fixture.root.join("registry/agents/foreign").exists());
    no_input(&fixture);
}

#[test]
fn herdr_093_muse_adoption_archives_failed_final_generation_without_touching_runtime() {
    for failure in ["harness", "shell", "native"] {
        let fixture = Fixture::new();
        let options = prepare_muse(&fixture, true);
        match failure {
            "harness" => fixture
                .client
                .replace_harness_after_save
                .store(true, Ordering::Relaxed),
            "shell" => fixture
                .client
                .change_foreign_shell_after_save
                .store(true, Ordering::Relaxed),
            _ => fixture
                .client
                .change_session_after_save
                .store(true, Ordering::Relaxed),
        }
        let error = fixture.manager().adopt("foreign", options).unwrap_err();
        assert!(
            error.to_string().contains("was not registered"),
            "{failure}: {error}"
        );
        assert!(!fixture.root.join("registry/agents/foreign").exists());
        let archived = fs::read_dir(fixture.root.join("registry/archive"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let document = agent::read_private_json(&archived.join("agent.json")).unwrap();
        assert_eq!(document["lifecycle"], "adopt_failed");
        assert_eq!(document["harness_identity"], json!(Fake::harness(300)));
        no_input(&fixture);
    }
}

// Owner-directed: an adopted Muse pane takes input at whatever footer mode it shows, so an
// adopted coordinator running in YOLO, which cannot be cycled to Auto-review, still receives
// delivered messages. The process pin, the empty-editor baseline and the on-screen submission
// proof stay exactly as for Auto-review.
#[test]
fn herdr_093_foreign_muse_takes_input_at_every_footer_mode() {
    for mode in ["YOLO", "", "Launch overrides"] {
        let fixture = Fixture::new();
        let options = prepare_muse(&fixture, true);
        let manager = fixture.manager();
        manager.adopt("foreign", options).unwrap();
        {
            let mut editor = fixture.client.muse_editor.lock().unwrap();
            let editor = editor.as_mut().unwrap();
            editor
                .history
                .push("❯ a prior prompt mentions Auto-review\n◆ prior response".to_owned());
            editor.mode = mode.to_owned();
        }
        assert_eq!(
            manager.status("foreign").unwrap()["agent_status"],
            "idle",
            "{mode:?}"
        );
        let prompt = "a message for an adopted coordinator";
        let result = manager
            .send_identified_with_runtime(
                "foreign",
                prompt,
                quick_delivery(),
                "message",
                &Clock::default(),
            )
            .unwrap();
        assert_eq!(result.delivered, ["message"], "{mode:?}");
        assert_eq!(
            *fixture.client.literal_pastes.lock().unwrap(),
            [(
                "owned".to_owned(),
                format!("{BRACKETED_PASTE_START}{prompt}{BRACKETED_PASTE_END}")
            )],
            "{mode:?}"
        );
        assert_eq!(
            *fixture.client.keys_sent.lock().unwrap(),
            [("owned".to_owned(), "Enter".to_owned())],
            "{mode:?}"
        );
    }
}

/// A runtime whose caller cancels it once text has been pasted into a pane, as a service stop
/// that lands between pasting a Muse prompt and pressing Enter does.
struct CancelAfterPaste<'a>(&'a Fake);

impl agent::AgentRuntime for CancelAfterPaste<'_> {
    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }

    fn sleep(&self, _duration: Duration) {}

    fn cancelled(&self) -> bool {
        !self.0.literal_pastes.lock().unwrap().is_empty()
    }
}

#[test]
fn a_foreign_muse_prompt_its_caller_cancels_once_the_text_is_pasted_reports_the_cancellation() {
    // A stop can land while the prompt waits for its pasted text to show in the composer,
    // before Enter, and the prompt then fails as cancelled (#291 stop-lost-wakeup).
    let fixture = Fixture::new();
    let options = prepare_muse(&fixture, true);
    let manager = fixture.manager();
    manager.adopt("foreign", options).unwrap();
    let record = manager.load("foreign").unwrap();
    let error = manager
        .workspace_client(&record)
        .run_with_runtime(
            "owned",
            "guarded prompt",
            &CancelAfterPaste(&fixture.client),
        )
        .expect_err("the prompt went ahead after its caller cancelled");
    assert_eq!(error.kind(), AdapterErrorKind::Cancelled, "{error}");
    assert_eq!(
        fixture.client.literal_pastes.lock().unwrap().len(),
        1,
        "the text was pasted once, before the stop"
    );
    assert!(
        fixture.client.keys_sent.lock().unwrap().is_empty(),
        "nothing was pressed after the stop"
    );
}

#[test]
fn herdr_093_foreign_muse_refuses_changed_saved_anchors_before_input_and_quarantines_effect_races()
{
    for change in [
        "harness",
        "shell",
        "terminal",
        "screen_read",
        "effect_harness",
        "effect_terminal",
    ] {
        let fixture = Fixture::new();
        let options = prepare_muse(&fixture, true);
        fixture
            .client
            .expect_supported
            .store(true, Ordering::Relaxed);
        let manager = fixture.manager();
        manager.adopt("foreign", options).unwrap();
        match change {
            "harness" => {
                fixture
                    .client
                    .harness_pids
                    .lock()
                    .unwrap()
                    .insert("owned".to_owned(), 999);
            }
            "shell" => {
                fixture
                    .client
                    .foreign_shell_identity
                    .lock()
                    .unwrap()
                    .starttime_ticks += 1
            }
            "terminal" => {
                fixture
                    .client
                    .terminals
                    .lock()
                    .unwrap()
                    .insert("owned".to_owned(), "replacement".to_owned());
            }
            "screen_read" => fixture
                .client
                .replace_harness_on_read
                .store(true, Ordering::Relaxed),
            "effect_harness" => fixture
                .client
                .replace_harness_before_effect
                .store(true, Ordering::Relaxed),
            _ => fixture
                .client
                .swap_terminal_before_effect
                .store(true, Ordering::Relaxed),
        }
        let error = manager
            .send_identified_with_runtime(
                "foreign",
                "guarded prompt",
                quick_delivery(),
                "guarded",
                &Clock::default(),
            )
            .unwrap_err();
        assert!(
            fixture.client.keys_sent.lock().unwrap().is_empty(),
            "{change}: {error}"
        );
        assert!(fixture.client.runs.lock().unwrap().is_empty());
        assert!(fixture.client.closed.lock().unwrap().is_empty());
        if change == "effect_harness" {
            assert_eq!(fixture.client.literal_pastes.lock().unwrap().len(), 1);
            assert!(matches!(error, AgentError::PossiblySubmitted(_)));
            let document =
                agent::read_private_json(&error.undelivered().unwrap().artifact).unwrap();
            assert_eq!(document["delivery_state"], "inflight");
            assert_eq!(document["possibly_submitted"], true);
        } else {
            assert!(
                fixture.client.literal_pastes.lock().unwrap().is_empty(),
                "{change}: {error}"
            );
        }
    }
}

#[test]
fn herdr_093_managed_codex_unknown_status_drains_with_saved_recipient_checks() {
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.status.lock().unwrap() = Some("unknown".to_owned());
    *fixture.client.screen.lock().unwrap() =
        Some("Codex\n»\n  model high · ~/project\n".to_owned());
    let manager = fixture.manager();
    assert_eq!(manager.status("worker").unwrap()["agent_status"], "unknown");
    let result = manager
        .send_identified_with_runtime(
            "worker",
            "native confirmed prompt",
            quick_delivery(),
            "unknown",
            &Clock::default(),
        )
        .unwrap();
    assert_eq!(result.delivered, ["unknown"]);
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        ["native confirmed prompt"]
    );
    assert!(fixture.client.literal_pastes.lock().unwrap().is_empty());
    let document = agent::read_private_json(
        &fixture
            .root
            .join("registry/agents/worker/queue/processed/unknown.json"),
    )
    .unwrap();
    assert_eq!(document["delivery_state"], "processed");
    assert!(document["confirmed_at"].is_number());
}

#[test]
fn herdr_093_managed_codex_unknown_readiness_cannot_replace_saved_recipient_or_confirm_a_write() {
    for failure in ["pin", "read_pin", "busy", "working_ack"] {
        let fixture = Fixture::new();
        fixture.start(None);
        *fixture.client.status.lock().unwrap() = Some("unknown".to_owned());
        *fixture.client.screen.lock().unwrap() = Some("Codex\n»\n  ? for shortcuts\n".to_owned());
        match failure {
            "pin" => {
                fixture
                    .client
                    .harness_pids
                    .lock()
                    .unwrap()
                    .insert("owned".to_owned(), 999);
            }
            "read_pin" => fixture
                .client
                .replace_harness_on_read
                .store(true, Ordering::Relaxed),
            "busy" => {
                *fixture.client.screen.lock().unwrap() =
                    Some("Codex\nWorking (7s)\n»\n  ? for shortcuts\n".to_owned());
            }
            _ => fixture
                .client
                .fail_first_wait
                .store(true, Ordering::Relaxed),
        }
        let manager = fixture.manager();
        let error = manager
            .send_identified_with_runtime(
                "worker",
                "never duplicate",
                quick_delivery(),
                "guarded",
                &Clock::default(),
            )
            .unwrap_err();
        if failure == "working_ack" {
            assert!(matches!(error, AgentError::PossiblySubmitted(_)));
            assert_eq!(*fixture.client.runs.lock().unwrap(), ["never duplicate"]);
            assert!(manager
                .drain_with_runtime("worker", quick_delivery(), &Clock::default())
                .unwrap()
                .delivered
                .is_empty());
            assert_eq!(fixture.client.runs.lock().unwrap().len(), 1);
        } else {
            assert!(
                fixture.client.runs.lock().unwrap().is_empty(),
                "{failure}: {error}"
            );
            let document = agent::read_private_json(
                &fixture
                    .root
                    .join("registry/agents/worker/queue/inbox/guarded.json"),
            )
            .unwrap();
            assert_eq!(document["delivery_attempts"], 0);
            assert_eq!(document["delivery_state"], "pending");
        }
    }
}
