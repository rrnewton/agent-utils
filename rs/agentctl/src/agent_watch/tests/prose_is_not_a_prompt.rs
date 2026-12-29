//! #3474 false-approval-prompt: an agent's own words, a file it quoted and the changed-files rows
//! a tool result draws are never a decision, so a pane whose last reply says "approval required"
//! stays reachable, while every dialog a harness draws in the input box's place still blocks.
//!
//! The screens are the captured Muse ones (`testdata/muse-busy`) and Claude Code's own layout,
//! with one row swapped for prose; each test names what the swap proves.

use super::*;

const MUSE_IDLE: &str = include_str!("../../../testdata/muse-busy/muse-idle.txt");
const MUSE_PANEL: &str = include_str!("../../../testdata/muse-busy/muse-subagent-panel.txt");
const MUSE_APPROVAL: &str = include_str!("../../../testdata/muse-busy/muse-approval.txt");
const MUSE_PEER: &str = include_str!("../../../testdata/muse-busy/muse-peer-approval.txt");
const MUSE_PEER_FOCUSED: &str =
    include_str!("../../../testdata/muse-busy/muse-peer-approval-focused.txt");
const CLAUDE_PERMISSION: &str =
    include_str!("../../../tests/fixtures/tui/claude-permission-proceed.txt");
const CLAUDE_TRUST: &str = include_str!("../../../tests/fixtures/tui/claude-folder-trust.txt");

/// The last reply row of [`MUSE_IDLE`], and the row of [`MUSE_PANEL`] that stands in its place.
const MUSE_IDLE_REPLY: &str =
    "◆ Loop cancelled after tick 35 — it did not finish. ALPHA BETA GAMMA";
const MUSE_PANEL_REPLY: &str = "◆ Spawned subagent · counter ·3";

const RULE: &str = "────────────────────────────────────────";

/// The harness names a Muse pane can carry in a record or a Herdr row: the one that names it,
/// and the ones that do not, which are guarded by the screen's shape alone.
const MUSE_PANES: [Option<&str>; 4] = [Some("muse"), None, Some(""), Some("unknown")];

/// The same for a Claude Code pane.
const CLAUDE_PANES: [Option<&str>; 4] = [Some("claude"), None, Some(""), Some("unknown")];

/// A sentence of reply prose that carries `phrase`, as an agent hands work over in its last
/// answer: once lowercase and once as the first words of a sentence.
fn sentences(phrase: &str) -> [String; 2] {
    let mut capital = phrase.to_owned();
    capital[..1].make_ascii_uppercase();
    [
        format!(
            "The worker starts from the fifth revision in its own slot, with {phrase} before code."
        ),
        format!("{capital}, then the next step; nothing else is waiting."),
    ]
}

fn muse_idle_saying(prose: &str) -> String {
    let screen = MUSE_IDLE.replace(MUSE_IDLE_REPLY, &format!("◆ {prose}"));
    assert!(screen.contains(prose), "the reply row was not replaced");
    screen
}

fn muse_panel_saying(prose: &str) -> String {
    let screen = MUSE_PANEL.replace(MUSE_PANEL_REPLY, &format!("◆ {prose}"));
    assert!(screen.contains(prose), "the reply row was not replaced");
    screen
}

/// Claude Code idle, its last reply `prose`, above the input box and its footer.
fn claude_idle_saying(prose: &str) -> String {
    [
        "❯ hand the work over",
        "",
        &format!("● {prose}"),
        "",
        RULE,
        "❯ ",
        RULE,
        "  ? for shortcuts",
    ]
    .join("\n")
}

/// Claude Code working: a Bash result whose changed-files view draws the rows of a file another
/// process wrote, one of them `quoted`, above the spinner and the input box.
fn claude_working_over_changed_rows(quoted: &str) -> String {
    [
        "● Bash(cat notes.txt && sleep 1500)",
        "  ⎿  Created repro/notes.txt +3",
        &format!("       1 +{quoted}"),
        "       2 +  $ date > stamp.txt",
        "       3 +end",
        "",
        "✻ Running… (26m 42s · ↑ 1.2k tokens · esc to interrupt)",
        "",
        RULE,
        "❯ ",
        RULE,
        "  ? for shortcuts",
    ]
    .join("\n")
}

/// Claude Code working over the changed-files view of a whole file another process wrote: every
/// row of `file` drawn as the view draws one, numbered and marked `+`, above the spinner and the
/// input box. The live case was a view of this shape, 25 rows long.
fn claude_working_over_a_changed_file(file: &str) -> String {
    let rows: Vec<&str> = file.lines().collect();
    let mut screen = vec![
        "● Bash(cat fixture.txt && sleep 1500)".to_owned(),
        format!("  ⎿  Created repro/fixture.txt +{}", rows.len()),
    ];
    screen.extend(
        rows.iter()
            .enumerate()
            .map(|(index, row)| format!("{:>8} +{row}", index + 1)),
    );
    screen.extend(
        [
            "",
            "✻ Running… (26m 42s · ↑ 1.2k tokens · esc to interrupt)",
            "",
            RULE,
            "❯ ",
            RULE,
            "  ? for shortcuts",
        ]
        .map(str::to_owned),
    );
    screen.join("\n")
}

/// Claude Code idle with the label it draws into the top border, coloured as it draws it, the last
/// reply `prose`, and `above` quoted in the transcript over the box.
fn claude_idle_with_a_labelled_box(prose: &str, above: &[&str]) -> String {
    let top = format!(
        "\u{1b}[38;5;244m{RULE}\u{1b}[0m \u{1b}[38;5;147multracode \u{1b}[38;5;244m─\u{1b}[0m"
    );
    let mut rows: Vec<String> = above.iter().map(|row| (*row).to_owned()).collect();
    rows.extend([
        format!("● {prose}"),
        String::new(),
        top,
        "❯ ".to_owned(),
        RULE.to_owned(),
        "  ⏵⏵ auto mode on".to_owned(),
    ]);
    rows.join("\n")
}

/// [`MUSE_PANEL`] with the objective of its one sub-agent row replaced by `prose`.
fn muse_panel_row_saying(prose: &str) -> String {
    let screen = MUSE_PANEL.replace("Run the shell command `sleep 30`", prose);
    assert!(screen.contains(prose), "the panel row was not replaced");
    screen
}

/// [`MUSE_IDLE`] with Muse's terminals panel drawn under its editor, one watching monitor per
/// `monitors` entry, as the live pane drew four of them.
fn muse_idle_over_a_panel(monitors: &[&str]) -> String {
    let mut rows: Vec<String> = MUSE_IDLE.lines().map(str::to_owned).collect();
    let status = rows.pop().expect("the status line");
    rows.push("main · ↓ to select".to_owned());
    for (index, monitor) in monitors.iter().enumerate() {
        let glyph = if index + 1 == monitors.len() {
            '└'
        } else {
            '├'
        };
        rows.push(format!("{glyph} ◆ {monitor}  watching     3h 39m 02s"));
    }
    rows.push(status);
    rows.join("\n") + "\n"
}

/// `screen` must read as an idle Muse editor with a footer under it, or a case built on it proves
/// nothing about the rows below the editor.
fn assert_editor_verified(screen: &str) {
    assert!(
        crate::client::muse_verified_process_rows_below_editor(&crate::harness_tui::plain(screen))
            .is_some(),
        "the screen does not read as an idle Muse editor:\n{screen}"
    );
}

/// `screen` read by every reader that gates on a decision: the phrase scan, the typing gate, the
/// blocked finding the watcher and the quick check report, and the coordinator's own variant.
fn assert_no_decision(screen: &str, harness: Option<&str>, context: &str) {
    assert_eq!(
        approval_prompt_line(screen, harness),
        None,
        "{context} {harness:?}\n{screen}"
    );
    assert!(
        !crate::agent::screen_blocks_typing(harness, screen),
        "{context} {harness:?}\n{screen}"
    );
    assert!(
        blocked_finding(screen, harness).is_none(),
        "{context} {harness:?}\n{screen}"
    );
    assert!(
        blocked_finding_for(screen, harness).is_none(),
        "{context} {harness:?}\n{screen}"
    );
}

#[test]
fn muse_reply_prose_above_the_idle_editor_is_no_decision() {
    // The 2026-12-27 deadlock: the last reply row, four rows above the rule that opens the
    // editor, carried "approval required", and every typed delivery was refused until a
    // later turn pushed the row out of the window.
    for phrase in crate::harness::approval_patterns() {
        for prose in sentences(phrase) {
            for harness in MUSE_PANES {
                assert_no_decision(&muse_idle_saying(&prose), harness, phrase);
            }
        }
    }
}

#[test]
fn muse_reply_prose_above_the_editor_and_its_panel_is_no_decision() {
    // The same row with the terminals panel and status line under the editor, as the live
    // pane drew them: the panel rows take room from the bottom twelve, never from the proof.
    for phrase in crate::harness::approval_patterns() {
        for prose in sentences(phrase) {
            for harness in MUSE_PANES {
                assert_no_decision(&muse_panel_saying(&prose), harness, phrase);
            }
        }
    }
}

#[test]
fn claude_reply_prose_above_the_input_box_is_no_decision() {
    for phrase in crate::harness::approval_patterns() {
        for prose in sentences(phrase) {
            for harness in CLAUDE_PANES {
                assert_no_decision(&claude_idle_saying(&prose), harness, phrase);
            }
        }
    }
}

#[test]
fn claude_changed_files_rows_quoting_a_dialog_are_no_decision_while_a_tool_runs() {
    // The second case of the packet: a working pane whose Bash result drew the rows of a
    // file another process was writing, one of them a dialog question. Neither reply prose nor
    // a dialog, so a reply-bullet rule alone would not have caught it.
    for phrase in crate::harness::approval_patterns() {
        for harness in CLAUDE_PANES {
            assert_no_decision(
                &claude_working_over_changed_rows(&format!("{phrase}?")),
                harness,
                phrase,
            );
        }
    }
}

#[test]
fn a_draft_typed_into_the_input_box_is_no_decision() {
    // What a person typed into the box is their text; the drain's own draft guards decide
    // whether to type behind it.
    let muse = MUSE_IDLE.replace("\n❯\n", "\n❯ should this wait for approval required?\n");
    assert!(muse.contains("❯ should this wait"), "the draft was not set");
    for harness in [Some("muse"), None] {
        assert_eq!(approval_prompt_line(&muse, harness), None, "{harness:?}");
    }
    let claude = claude_idle_saying("done").replace("❯ \n", "❯ is approval required here?\n");
    for harness in [Some("claude"), None] {
        assert_eq!(approval_prompt_line(&claude, harness), None, "{harness:?}");
    }
}

#[test]
fn a_dialog_still_blocks_whatever_the_transcript_above_it_says() {
    // Prose that names a phrase stands inside the scanned window, in the queued-input row
    // just above the form's rule, and the form's own question is what blocks. The form's
    // two detail rows are dropped so the queued row falls inside the bottom twelve.
    let quoted = MUSE_APPROVAL
        .replace("  Stage 1/1\n", "")
        .replace("  Current argv: [\"date\"]\n", "")
        .replace(
            "└ QUEUED-ZETA: reply with the word ZETA.",
            "└ the next step needs approval required from the owner",
        );
    assert!(
        quoted
            .lines()
            .rev()
            .take(PROMPT_WINDOW_LINES)
            .any(|row| row.contains("needs approval required")),
        "the prose must stand inside the scanned window"
    );
    for harness in [Some("muse"), None, Some("unknown")] {
        let line = approval_prompt_line(&quoted, harness);
        assert_eq!(
            line.as_deref(),
            Some("Would you like to run the following command?"),
            "{harness:?}"
        );
    }
}

#[test]
fn every_dialog_a_harness_draws_in_the_input_boxs_place_still_blocks() {
    for harness in [Some("muse"), None, Some("unknown")] {
        for screen in [MUSE_APPROVAL, MUSE_PEER, MUSE_PEER_FOCUSED] {
            assert!(
                approval_prompt_line(screen, harness).is_some(),
                "{harness:?}\n{screen}"
            );
            assert!(
                crate::agent::screen_blocks_typing(harness, screen),
                "{harness:?}\n{screen}"
            );
            assert!(
                blocked_finding(screen, harness).is_some(),
                "{harness:?}\n{screen}"
            );
        }
    }
    // A user turn echoed above the dialog's own top rule is not an input box: the unframed
    // reading of the composer would take it for one.
    assert!(
        CLAUDE_PERMISSION.starts_with("❯ "),
        "the fixture opens on the echoed turn"
    );
    for harness in [Some("claude"), None, Some("unknown")] {
        for screen in [CLAUDE_PERMISSION, CLAUDE_TRUST] {
            assert!(
                approval_prompt_line(screen, harness).is_some(),
                "{harness:?}\n{screen}"
            );
            assert!(
                crate::agent::screen_blocks_typing(harness, screen),
                "{harness:?}\n{screen}"
            );
        }
    }
}

#[test]
fn a_prompt_drawn_below_a_drawn_input_box_still_blocks() {
    // The proof covers the box and what stands above it. Whatever is drawn after the box is
    // still live, so a prompt there is read as it was before (the watcher's own backstop and
    // scrolled-pane tests build their prompts this way).
    let screen = format!(
        "{}\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n",
        claude_idle_saying("done")
    );
    for harness in CLAUDE_PANES {
        assert_eq!(
            approval_prompt_line(&screen, harness).as_deref(),
            Some("Do you want to proceed?"),
            "{harness:?}"
        );
        assert!(
            crate::agent::screen_blocks_typing(harness, &screen),
            "{harness:?}"
        );
    }
}

#[test]
fn a_picker_standing_between_two_rules_is_not_an_input_box() {
    // The first row after a rule is a cursor on option 1, not a prompt row, so the frame
    // proves nothing and the phrase above it still blocks.
    let screen = [
        "● Bash(make)",
        "Do you want to proceed?",
        RULE,
        "❯ 1. Yes",
        "  2. No",
        RULE,
        "  Esc to cancel",
    ]
    .join("\n");
    for harness in [Some("claude"), None, Some("unknown")] {
        assert_eq!(
            approval_prompt_line(&screen, harness).as_deref(),
            Some("Do you want to proceed?"),
            "{harness:?}"
        );
    }
}

#[test]
fn a_codex_banner_above_its_composer_still_blocks() {
    // Codex draws its banner directly above the `»` composer and no ruled box, so a drawn
    // composer is no proof of anything there: the phrase scan stays as it was.
    let screen = "Codex\nApproval required\n»\n  ? for shortcuts\n";
    for harness in [Some("codex"), None, Some("unknown")] {
        assert_eq!(
            approval_prompt_line(screen, harness).as_deref(),
            Some("Approval required"),
            "{harness:?}"
        );
    }
}

#[test]
fn a_named_harness_that_is_neither_muse_nor_claude_keeps_the_phrase_scan() {
    // The proof is for the two harnesses whose dialogs are known to take the box's place;
    // another named harness is judged as before, however its screen is framed.
    let screen = muse_idle_saying("The step needs approval required from the owner.");
    for harness in [Some("codex"), Some("agy"), Some("agentcloud")] {
        assert!(
            approval_prompt_line(&screen, harness).is_some(),
            "{harness:?}"
        );
    }
}

#[test]
fn a_phrase_in_muses_terminals_panel_is_no_decision() {
    // The panel rows are text the agent wrote (a sub-agent's objective, a monitor's
    // description), drawn under the editor, so a lane that watches an "approval required"
    // monitor must stay reachable.
    for phrase in crate::harness::approval_patterns() {
        for prose in sentences(phrase) {
            let working = muse_panel_row_saying(&prose);
            let idle =
                muse_idle_over_a_panel(&[&prose, "Landing terminal", "Design seats", &prose]);
            assert_editor_verified(&working);
            assert_editor_verified(&idle);
            for harness in MUSE_PANES {
                assert_no_decision(&working, harness, phrase);
                assert_no_decision(&idle, harness, phrase);
            }
        }
    }
}

#[test]
fn a_phrase_in_a_row_under_muses_editor_that_is_not_the_panel_still_blocks() {
    // Only the known panel is set aside; the notice on the status line, and a panel header
    // that has no tree rows under it, are read as before.
    let notice = MUSE_IDLE.replace(
        "Launch overrides",
        "Launch overrides        approval required",
    );
    let headless_panel = MUSE_IDLE.replace(
        "  watermelon-full-preview",
        "main · ↓ to select\n  approval required\n  watermelon-full-preview",
    );
    for screen in [notice, headless_panel] {
        assert_editor_verified(&screen);
        for harness in MUSE_PANES {
            assert!(
                approval_prompt_line(&screen, harness).is_some(),
                "{harness:?}\n{screen}"
            );
            assert!(
                crate::agent::screen_blocks_typing(harness, &screen),
                "{harness:?}\n{screen}"
            );
        }
    }
}

#[test]
fn a_whole_file_in_a_changed_files_view_is_no_decision_while_a_tool_runs() {
    // The live shape: not one quoted row but every row of a fixture, numbered and marked `+`.
    let permission = claude_working_over_a_changed_file(CLAUDE_PERMISSION);
    assert!(
        permission
            .lines()
            .rev()
            .take(PROMPT_WINDOW_LINES)
            .any(|row| row.to_lowercase().contains("do you want to proceed")),
        "the question row must stand in the scanned window"
    );
    for file in [CLAUDE_PERMISSION, CLAUDE_TRUST, MUSE_APPROVAL, MUSE_PEER] {
        let screen = claude_working_over_a_changed_file(file);
        for harness in CLAUDE_PANES {
            assert_no_decision(&screen, harness, "whole file");
        }
    }
}

#[test]
fn a_labelled_top_border_is_still_an_input_box() {
    // Claude Code draws session state into the top border of its box. A plain-ruled reading
    // that takes a quoted rule for the top, and then fails the picker test on the options the
    // transcript quotes under it, must not hide the labelled reading.
    let quoted = [
        RULE,
        "❯ 1. quoted first option",
        "  2. quoted second option",
        "",
    ];
    for phrase in crate::harness::approval_patterns() {
        for prose in sentences(phrase) {
            for above in [&[][..], &quoted[..]] {
                let screen = claude_idle_with_a_labelled_box(&prose, above);
                for harness in CLAUDE_PANES {
                    assert_no_decision(&screen, harness, phrase);
                }
            }
        }
    }
}

#[test]
fn a_draft_that_starts_like_a_numbered_list_is_still_a_draft() {
    // One numbered first row with no option under it is text a person typed, not a picker.
    for phrase in crate::harness::approval_patterns() {
        let screen = claude_idle_saying(&sentences(phrase)[0]).replace("❯ \n", "❯ 1. next step\n");
        assert!(screen.contains("❯ 1. next step"), "the draft was not set");
        for harness in CLAUDE_PANES {
            assert_no_decision(&screen, harness, phrase);
        }
    }
}

/// Every screen of the prose families above, for one `prose`: a Muse idle screen with and without
/// the terminals panel, and Claude Code idle, labelled and working screens.
fn prose_screens(prose: &str) -> Vec<String> {
    vec![
        muse_idle_saying(prose),
        muse_panel_saying(prose),
        muse_panel_row_saying(prose),
        muse_idle_over_a_panel(&[prose, "Landing terminal"]),
        claude_idle_saying(prose),
        claude_idle_with_a_labelled_box(prose, &[]),
        claude_working_over_changed_rows(&format!("{prose}?")),
    ]
}

#[test]
fn the_generic_menu_detector_reads_no_phrase_in_or_above_a_drawn_box() {
    // The detector behind an unknown harness's status, its typing and Enter guards and the
    // watcher's approval episode knows no harness, so either box proof applies.
    for phrase in crate::harness::approval_patterns() {
        for prose in sentences(phrase) {
            for screen in prose_screens(&prose) {
                assert_eq!(
                    crate::screen_heuristics::menu_open(&screen, None),
                    None,
                    "{phrase}\n{screen}"
                );
                assert_ne!(
                    crate::unknown_harness::status(&screen, std::time::Duration::ZERO),
                    "blocked",
                    "{phrase}\n{screen}"
                );
            }
        }
    }
}

#[test]
fn the_generic_menu_detector_still_reads_a_menu_or_a_phrase_below_the_box() {
    let below = format!("{}\nDo you want to proceed?\n", claude_idle_saying("done"));
    let picker = [RULE, "❯ 1. Yes", "  2. No", RULE, "  Esc to cancel"].join("\n");
    for screen in [
        below.as_str(),
        picker.as_str(),
        MUSE_APPROVAL,
        CLAUDE_PERMISSION,
    ] {
        assert!(
            crate::screen_heuristics::menu_open(screen, None).is_some(),
            "{screen}"
        );
        assert_eq!(
            crate::unknown_harness::status(screen, std::time::Duration::ZERO),
            "blocked",
            "{screen}"
        );
    }
}

#[test]
fn the_watcher_reports_an_unknown_pane_only_for_a_dialog() {
    // classify_generic reads the same detector: prose above a drawn box is no approval episode,
    // a phrase below the box is.
    let approval_kinds = |screen: &str| -> bool {
        let mut row = observation("lane", "idle", Some(screen));
        row.harness = Some("unknown".to_owned());
        let mut probe = ScriptedProbe(vec![vec![row.clone()], vec![row]]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let options = options();
        let mut seen = false;
        for at in [0.0, 300.0] {
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            seen |= report["episodes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|episode| episode["kind"] == "approval-prompt");
        }
        seen
    };
    for screen in prose_screens("The lane waits on design approval required before code.") {
        assert!(!approval_kinds(&screen), "{screen}");
    }
    let below = format!("{}\nDo you want to proceed?\n", claude_idle_saying("done"));
    assert!(approval_kinds(&below));
    assert!(approval_kinds(MUSE_APPROVAL));
}

#[test]
fn a_dialog_hint_above_a_drawn_box_does_not_stop_the_auto_interrupt() {
    // `interactive_prompt` keeps the auto-interrupt off a dialog, since Escape would answer it.
    // The words it looks for read the same window as the phrase scan.
    for hint in DIALOG_HINTS {
        for screen in prose_screens(&format!("then {hint} the owner")) {
            assert!(!interactive_prompt(&screen, None), "{hint}\n{screen}");
        }
    }
    let below = format!("{}\n  Esc to cancel", claude_idle_saying("done"));
    for screen in [below.as_str(), CLAUDE_PERMISSION, MUSE_APPROVAL] {
        assert!(interactive_prompt(screen, None), "{screen}");
    }
}

#[test]
fn a_trust_file_above_an_idle_input_box_is_no_trust_screen() {
    use crate::harness::claude::trust_prompt_with_refusal;
    // The launch and send guards refuse an idle Claude Code pane that shows its folder-trust
    // screen. A pane that printed that file's changed-files view, or quoted it in a reply,
    // stands over a drawn box and is no trust screen.
    let spinner = "✻ Running… (26m 42s · ↑ 1.2k tokens · esc to interrupt)";
    let view = claude_working_over_a_changed_file(CLAUDE_TRUST).replace(spinner, "");
    let reply = claude_idle_saying(&CLAUDE_TRUST.replace('\n', " "));
    for screen in [view.as_str(), reply.as_str()] {
        assert!(!trust_prompt_with_refusal(screen), "{screen}");
        assert!(
            !crate::client::relay_trust_prompt("claude", screen),
            "{screen}"
        );
    }
    // The real screen, which draws no box, still is one.
    assert!(trust_prompt_with_refusal(CLAUDE_TRUST));
    assert!(crate::client::relay_trust_prompt("claude", CLAUDE_TRUST));
    // A trust screen under a drawn box (anything drawn after it) is still read.
    let below = format!("{}\n{CLAUDE_TRUST}", claude_idle_saying("done"));
    assert!(trust_prompt_with_refusal(&below), "{below}");
}

#[test]
fn a_relay_reads_only_its_own_harnesss_trust_dialog() {
    let codex = "Trust this folder?\n› 1. Trust and continue\n  2. No, quit\n";
    assert!(crate::client::relay_trust_prompt("codex", codex));
    assert!(!crate::client::relay_trust_prompt("claude", codex));
    assert!(!crate::client::relay_trust_prompt("codex", CLAUDE_TRUST));
    assert!(!crate::client::relay_trust_prompt("muse", CLAUDE_TRUST));
}

#[test]
fn the_watcher_reports_no_approval_episode_for_a_pane_that_only_said_it() {
    let screens = [
        (
            "muse",
            muse_idle_saying("The lane waits on design approval required before code."),
        ),
        (
            "claude",
            claude_working_over_changed_rows("Would you like to run the following command?"),
        ),
    ];
    for (harness, screen) in screens {
        let status = if harness == "claude" {
            "working"
        } else {
            "idle"
        };
        let mut row = observation("lane", status, Some(&screen));
        row.harness = Some(harness.to_owned());
        let mut probe = ScriptedProbe(vec![vec![row.clone()], vec![row]]);
        let mut notifier = RecordingNotifier::default();
        let mut state = WatchState::default();
        let options = options();
        for at in [0.0, 7200.0] {
            let report = pass(&mut probe, &mut notifier, &mut state, at, &options);
            let kinds: Vec<_> = report["episodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|episode| episode["kind"].as_str().unwrap_or_default().to_owned())
                .collect();
            assert!(
                !kinds.iter().any(|kind| kind == "approval-prompt"),
                "{harness}: {report}"
            );
        }
        assert!(
            notifier
                .sent
                .iter()
                .all(|(_, text, _)| !text.contains("approval")),
            "{harness}: {:?}",
            notifier.sent
        );
    }
}
