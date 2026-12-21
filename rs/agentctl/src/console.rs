//! `agentctl console NAME`: the owner's input line for a local headless
//! agent (#670 agentctl-console).
//!
//! The console follows the agent's event log with the `tail --follow`
//! rendering and adds a raw-mode input line at the bottom. A submitted
//! line is not typed into any pane and is not queued by the console
//! itself: it goes to the wrapper as one `console.input` control
//! request, and the wrapper — after proving the peer — queues it as a
//! plain user turn, byte for byte, with its origin logged. Approval
//! answers (`approve a7`, `deny a7 too broad`) go through the existing
//! approval path and are never delivered as messages. `/interrupt`, or
//! `/interrupt MSG` (MSG becomes the next turn), or Ctrl-C twice on an
//! empty line inside the double-press window, asks the wrapper to
//! interrupt the running turn; a single Ctrl-C only
//! hints and never leaves. Ctrl-D, `/quit`, or a signal leaves the
//! console, every exit prints the disconnected notice, and leaving
//! never touches the agent. `/help` is answered locally, and any other
//! `/command` is refused locally with a `/help` hint: neither is ever
//! queued as a turn. A queued line names its queue position and the
//! running turn's age. The follower's rendered lines are emitted whole
//! above the input line, and a follower failure is printed in the
//! console rather than swallowed.

use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::headless::approval::parse_reply;
use crate::headless::control as hcontrol;
use crate::headless::tail::{self, TailOptions};
use crate::headless::wrapper::CONSOLE_INPUT_MAX_BYTES;
use crate::subagents::{ManagedAgents, ManagedApi};

/// Longest a control request may wait for the wrapper's answer.
const CONTROL_WAIT: Duration = Duration::from_secs(20);

/// A numbered local menu waiting for its pick (#1396): shown by a bare
/// `/effort` or `/model`, answered by the next submitted line, and never
/// queued as a turn. The wrapper and its inbox carry on untouched while
/// it waits.
struct Menu {
    kind: String,
    options: Vec<String>,
}

/// Shared console output: the event follower and the input line draw on
/// the same stdout, one locked section at a time.
struct Shared {
    out: Mutex<io::Stdout>,
    editor: Mutex<LineEditor>,
    menu: Mutex<Option<Menu>>,
    name: String,
    /// Whether this lane can ever ask an approval (`approve aN`).
    approvals: bool,
    /// Whether this lane's harness takes an interrupt at all.
    interrupt: bool,
}

impl Shared {
    fn redraw(&self, out: &mut io::Stdout) -> io::Result<()> {
        let editor = self.editor.lock().expect("editor lock poisoned");
        let (display, cursor) = editor.display();
        write!(out, "\r\x1b[K{} › {display}", self.name)?;
        let prompt = self.name.chars().count() + 3 + cursor;
        write!(out, "\r\x1b[{prompt}C")?;
        out.flush()
    }

    /// Print one finished line above the input line, then redraw it.
    fn print_line(&self, text: &str) {
        let mut out = self.out.lock().expect("stdout lock poisoned");
        let _ = write!(out, "\r\x1b[K{text}\r\n");
        let _ = self.redraw(&mut out);
    }
}

/// The follower's writer: it buffers until a whole rendered line has
/// arrived, then prints that line above the input line in one locked
/// section (raw mode needs CRLF) and redraws the input line.
///
/// Buffering is the whole point: `tail`'s printer writes each line
/// with `writeln!`, which reaches a writer as separate `write` calls
/// for the line text and for the trailing newline. Emitting (and
/// redrawing over) a partial line erases the text just written, so a
/// console that redrew on every `write` showed only blank lines.
struct ConsoleWriter {
    shared: Arc<Shared>,
    pending: Vec<u8>,
}

impl ConsoleWriter {
    fn emit_pending(&mut self, text: &[u8]) {
        let text = String::from_utf8_lossy(text);
        let text = text.strip_suffix('\r').unwrap_or(&text);
        self.shared.print_line(text);
    }
}

impl Write for ConsoleWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(bytes);
        while let Some(index) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=index).collect();
            self.emit_pending(&line[..line.len() - 1]);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            self.emit_pending(&pending);
        }
        self.shared
            .out
            .lock()
            .expect("stdout lock poisoned")
            .flush()
    }
}

/// What one key or byte did to the line.
enum Action {
    /// Nothing visible changed.
    None,
    /// Redraw the input line.
    Changed,
    /// Enter: submit the buffer.
    Submit,
    /// Ctrl-C twice on an empty line within [`DOUBLE_CTRL_C`]:
    /// interrupt the running turn.
    Interrupt,
    /// First empty-line Ctrl-C: show the interrupt hint. A stray
    /// Ctrl-C never leaves the console.
    Hint,
    /// Leave the console (Ctrl-D on an empty line, or `/quit`).
    Quit,
}

/// How soon a second empty-line Ctrl-C must follow the first to
/// interrupt the turn (thread 316).
const DOUBLE_CTRL_C: Duration = Duration::from_secs(2);

/// The input line: text as chars with a char cursor, an incremental
/// escape-sequence parser, and bracketed-paste collection.
#[derive(Default)]
struct LineEditor {
    text: Vec<char>,
    cursor: usize,
    escape: Escape,
    paste: Vec<u8>,
    utf8: Vec<u8>,
    ctrl_c_at: Option<std::time::Instant>,
}

#[derive(Default, PartialEq)]
enum Escape {
    #[default]
    Ground,
    Esc,
    Bracket(Vec<u8>),
    Paste,
}

impl LineEditor {
    fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    fn take_text(&mut self) -> String {
        let text: String = self.text.iter().collect();
        self.clear();
        text
    }

    fn insert(&mut self, ch: char) {
        self.text.insert(self.cursor, ch);
        self.cursor += 1;
    }

    fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert(ch);
        }
    }

    /// The one-row view of the buffer and the cursor column inside it:
    /// a buffer holding newlines (a paste) shows as a summary row.
    fn display(&self) -> (String, usize) {
        if self.text.contains(&'\n') {
            let text: String = self.text.iter().collect();
            let lines = text.matches('\n').count() + 1;
            let shown = format!("[paste: {lines} lines, {} bytes]", text.len());
            let cursor = shown.chars().count();
            (shown, cursor)
        } else {
            (self.text.iter().collect(), self.cursor)
        }
    }

    fn feed(&mut self, byte: u8) -> Action {
        match self.escape {
            Escape::Paste => return self.feed_paste(byte),
            Escape::Esc => {
                self.escape = if byte == b'[' {
                    Escape::Bracket(Vec::new())
                } else {
                    Escape::Ground
                };
                return Action::None;
            }
            Escape::Bracket(_) => return self.feed_bracket(byte),
            Escape::Ground => {}
        }
        if byte != 0x03 {
            self.ctrl_c_at = None;
        }
        match byte {
            0x03 => {
                // Ctrl-C: clear a non-empty buffer. On an empty buffer
                // the first press only hints; a second inside the
                // double-press window interrupts the turn. Ctrl-C
                // never leaves the console.
                if self.text.is_empty() {
                    let now = std::time::Instant::now();
                    if self
                        .ctrl_c_at
                        .is_some_and(|at| now.duration_since(at) <= DOUBLE_CTRL_C)
                    {
                        self.ctrl_c_at = None;
                        Action::Interrupt
                    } else {
                        self.ctrl_c_at = Some(now);
                        Action::Hint
                    }
                } else {
                    self.ctrl_c_at = None;
                    self.clear();
                    Action::Changed
                }
            }
            0x04 => {
                // Ctrl-D: delete under the cursor, else leave when empty.
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                    Action::Changed
                } else if self.text.is_empty() {
                    Action::Quit
                } else {
                    Action::None
                }
            }
            b'\r' => Action::Submit,
            b'\n' => {
                self.insert('\n');
                Action::Changed
            }
            0x7f | 0x08 => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                    Action::Changed
                } else {
                    Action::None
                }
            }
            0x01 => {
                self.cursor = 0;
                Action::Changed
            }
            0x05 => {
                self.cursor = self.text.len();
                Action::Changed
            }
            0x0b => {
                self.text.truncate(self.cursor);
                Action::Changed
            }
            0x15 => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
                Action::Changed
            }
            0x17 => {
                // Ctrl-W: drop the word before the cursor.
                let mut start = self.cursor;
                while start > 0 && self.text[start - 1] == ' ' {
                    start -= 1;
                }
                while start > 0 && self.text[start - 1] != ' ' {
                    start -= 1;
                }
                self.text.drain(start..self.cursor);
                self.cursor = start;
                Action::Changed
            }
            0x1b => {
                self.escape = Escape::Esc;
                Action::None
            }
            0x00..=0x1f => Action::None,
            _ => {
                self.utf8.push(byte);
                match std::str::from_utf8(&self.utf8) {
                    Ok(text) => {
                        let text = text.to_owned();
                        self.utf8.clear();
                        self.insert_str(&text);
                        Action::Changed
                    }
                    Err(error) if error.error_len().is_some() => {
                        self.utf8.clear();
                        Action::None
                    }
                    Err(_) => Action::None,
                }
            }
        }
    }

    fn feed_bracket(&mut self, byte: u8) -> Action {
        let Escape::Bracket(mut sequence) = std::mem::take(&mut self.escape) else {
            unreachable!("feed_bracket outside a bracket sequence");
        };
        if !(0x40..=0x7e).contains(&byte) && sequence.len() < 8 {
            sequence.push(byte);
            self.escape = Escape::Bracket(sequence);
            return Action::None;
        }
        self.escape = Escape::Ground;
        let sequence = String::from_utf8_lossy(&sequence).into_owned();
        match (sequence.as_str(), byte) {
            ("200", b'~') => {
                self.escape = Escape::Paste;
                self.paste.clear();
                Action::None
            }
            ("", b'D') => {
                self.cursor = self.cursor.saturating_sub(1);
                Action::Changed
            }
            ("", b'C') => {
                self.cursor = (self.cursor + 1).min(self.text.len());
                Action::Changed
            }
            ("", b'H') | ("1", b'~') | ("7", b'~') => {
                self.cursor = 0;
                Action::Changed
            }
            ("", b'F') | ("4", b'~') | ("8", b'~') => {
                self.cursor = self.text.len();
                Action::Changed
            }
            ("3", b'~') => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
                Action::Changed
            }
            _ => Action::None,
        }
    }

    fn feed_paste(&mut self, byte: u8) -> Action {
        self.paste.push(byte);
        const END: &[u8] = b"\x1b[201~";
        if self.paste.ends_with(END) {
            self.paste.truncate(self.paste.len() - END.len());
            let raw = String::from_utf8_lossy(&self.paste).into_owned();
            self.paste.clear();
            self.escape = Escape::Ground;
            let text = raw.replace("\r\n", "\n").replace('\r', "\n");
            self.insert_str(&text);
            return Action::Changed;
        }
        Action::None
    }
}

/// Raw mode with bracketed paste, restored on drop (exit, panic, or a
/// caught signal's unwind all pass through here).
struct RawTerminal {
    original: libc::termios,
}

impl RawTerminal {
    fn enter() -> io::Result<Self> {
        // SAFETY: tcgetattr writes only into the termios it is given.
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(0, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = original;
        // SAFETY: cfmakeraw rewrites only the termios it is given.
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b[?2004h")?;
        out.flush()?;
        Ok(Self { original })
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"\x1b[?2004l\r\n");
        let _ = out.flush();
        // SAFETY: restoring the saved termios for descriptor 0.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.original) };
    }
}

/// The process and terminal facts the owner-at-a-terminal proof
/// (#670, #2839 agentctl-bind-guard) is decided from. Gathered once
/// per command; tests supply each fact directly, as
/// `sender_header::Sources` does for sender resolution. No fact is
/// an identity claim: the environment variable can only restrict,
/// never prove, and message text is never read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OwnerTerminalFacts {
    /// Standard input is a terminal.
    pub stdin_terminal: bool,
    /// Standard output is a terminal.
    pub stdout_terminal: bool,
    /// Standard input is this process's controlling terminal in its
    /// foreground group.
    pub foreground: bool,
    /// `AGENTCTL_AGENT` is set to a non-empty value.
    pub agent_env_set: bool,
    /// `AGENTCLOUD_SESSION_ID` is set to a non-empty value: this
    /// process runs in an agent's cloud session, matched to a registry
    /// record or not, so it can never be the owner at a terminal.
    pub cloud_session_set: bool,
    /// The nearest coding-agent harness ancestor, as `(program, pid)`.
    pub harness_ancestor: Option<(String, u32)>,
}

/// [`OwnerTerminalFacts`] for this process.
#[must_use]
pub(crate) fn owner_terminal_facts() -> OwnerTerminalFacts {
    // SAFETY: isatty and the process-ID calls only inspect.
    let (stdin_terminal, stdout_terminal, foreground) = unsafe {
        (
            libc::isatty(0) == 1,
            libc::isatty(1) == 1,
            libc::tcgetsid(0) == libc::getsid(0) && libc::tcgetpgrp(0) == libc::getpgrp(),
        )
    };
    OwnerTerminalFacts {
        stdin_terminal,
        stdout_terminal,
        foreground,
        agent_env_set: std::env::var("AGENTCTL_AGENT").is_ok_and(|value| !value.is_empty()),
        cloud_session_set: std::env::var("AGENTCLOUD_SESSION_ID")
            .is_ok_and(|value| !value.is_empty()),
        harness_ancestor: crate::sender_header::harness_ancestor(
            Path::new("/proc"),
            std::process::id(),
        ),
    }
}

/// Whether `facts` positively prove the owner at a terminal: both
/// standard streams are terminals, standard input is the controlling
/// terminal in its foreground group, `AGENTCTL_AGENT` and
/// `AGENTCLOUD_SESSION_ID` are unset, and no coding-agent harness is
/// an ancestor. Every other combination is unproved, so a caller
/// reached through a pane runner, `setsid`, a service unit, or a
/// cloud session no record matches never passes.
#[must_use]
pub(crate) fn owner_terminal_proof(facts: &OwnerTerminalFacts) -> bool {
    facts.stdin_terminal
        && facts.stdout_terminal
        && facts.foreground
        && !facts.agent_env_set
        && !facts.cloud_session_set
        && facts.harness_ancestor.is_none()
}

/// The owner-at-a-terminal proof the console requires before it starts
/// (#670): both standard streams are terminals, standard input is this
/// process's controlling terminal in its foreground group,
/// `AGENTCTL_AGENT` is unset, and no coding-agent harness is an
/// ancestor. Returns the `(user, tty)` the input is logged under.
/// `send --raw-slash` takes the same proof for its owner sender (#2838
/// agentctl-model-failure-idle), so the two never drift apart.
pub(crate) fn authenticate() -> Result<(String, String), String> {
    let facts = owner_terminal_facts();
    if !facts.stdin_terminal {
        return Err("console needs a terminal on standard input".to_owned());
    }
    if !facts.stdout_terminal {
        return Err("console needs a terminal on standard output".to_owned());
    }
    if !facts.foreground {
        return Err("console must run in the foreground of its controlling terminal".to_owned());
    }
    if facts.agent_env_set {
        return Err(
            "console answers for the owner, not an agent (AGENTCTL_AGENT is set)".to_owned(),
        );
    }
    if facts.cloud_session_set {
        return Err(
            "console answers for the owner, not an agent (AGENTCLOUD_SESSION_ID is set)".to_owned(),
        );
    }
    if let Some((program, pid)) = &facts.harness_ancestor {
        return Err(format!(
            "console refuses to run inside a harness ({program} pid {pid}); a lane cannot type as the owner"
        ));
    }
    let user = std::env::var("USER")
        .ok()
        .filter(|user| {
            !user.is_empty() && !user.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        // SAFETY: getuid cannot fail.
        .unwrap_or_else(|| format!("uid{}", unsafe { libc::getuid() }));
    // SAFETY: ttyname returns a static buffer or null for descriptor 0.
    let tty = unsafe {
        let name = libc::ttyname(0);
        if name.is_null() {
            return Err("cannot name the terminal on standard input".to_owned());
        }
        std::ffi::CStr::from_ptr(name)
            .to_string_lossy()
            .into_owned()
    };
    Ok((user, tty))
}

/// Act on one submitted line: an approval answer when the line reads as
/// one (never delivered as a message), otherwise one `console.input`
/// request. The buffer is kept when nothing was queued, so a line is
/// never lost to a stopped wrapper.
/// Returns true when the line was `/quit`: leave the console.
fn submit<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    socket: &Path,
    name: &str,
    user: &str,
    tty: &str,
    shared: &Arc<Shared>,
) -> bool {
    let line = {
        let mut editor = shared.editor.lock().expect("editor lock poisoned");
        editor.take_text()
    };
    let line = line.trim_end().to_owned();
    // A waiting menu takes even an empty line (its cancel), never a turn.
    if shared.menu.lock().expect("menu lock poisoned").is_some() {
        return menu_answer(manager, name, &line, shared);
    }
    if line.is_empty() {
        return false;
    }
    if line == "/quit" {
        return true;
    }
    if line == "/interrupt" || line.starts_with("/interrupt ") {
        if !shared.interrupt {
            if line.len() > "/interrupt".len() {
                restore_buffer(shared, &line);
            }
            shared.print_line(
                "this lane takes no interrupt: its harness stream has no interrupt command, so stopping the lane is the route",
            );
            return false;
        }
    }
    if line == "/interrupt" {
        send_interrupt(socket, shared, None, user, tty);
        return false;
    }
    if let Some(message) = line.strip_prefix("/interrupt ") {
        let message = message.trim();
        if message.is_empty() {
            send_interrupt(socket, shared, None, user, tty);
        } else if message.len() > CONSOLE_INPUT_MAX_BYTES {
            restore_buffer(shared, &line);
            shared.print_line(&format!(
                "message too large (at most {CONSOLE_INPUT_MAX_BYTES} bytes); kept"
            ));
        } else if !send_interrupt(socket, shared, Some(message), user, tty) {
            // #3091 review: an idle lane used to queue MSG and now
            // refuses it, and the text went with the refusal. The
            // whole line stands in the editor again, as an ordinary
            // line's does, so the owner can send it plain or edit it.
            restore_buffer(shared, &line);
        }
        return false;
    }
    if line == "/help" {
        for help in console_help(shared.approvals, shared.interrupt) {
            shared.print_line(help);
        }
        return false;
    }
    if line == "/effort" || line == "/model" {
        show_menu(manager, name, &line[1..], shared);
        return false;
    }
    if let Some(level) = line.strip_prefix("/effort ") {
        apply_override(manager, name, "effort", level.trim(), shared);
        return false;
    }
    if let Some(model) = line.strip_prefix("/model ") {
        apply_override(manager, name, "model", model.trim(), shared);
        return false;
    }
    if line.starts_with('/') {
        shared.print_line(&format!(
            "unknown command {}; type /help for the console commands",
            line.split_whitespace().next().unwrap_or("/")
        ));
        return false;
    }
    if let Some(reply) = parse_reply(&line) {
        if !shared.approvals {
            shared.print_line(
                "this lane takes no approvals: its harness has no approval surface, so nothing waits for an answer",
            );
            return false;
        }
        let Some(id) = reply.id else {
            shared.print_line("name the approval: approve aN or deny aN [reason]");
            return false;
        };
        match manager.headless_answer(name, Some(&id), reply.decision, reply.reason.as_deref()) {
            Ok(_) => shared.print_line(&format!("{} {id} recorded", reply.decision.as_str())),
            Err(error) => shared.print_line(&format!("approval: {error}")),
        }
        return false;
    }
    if line.len() > CONSOLE_INPUT_MAX_BYTES {
        restore_buffer(shared, &line);
        shared.print_line(&format!(
            "message too large (at most {CONSOLE_INPUT_MAX_BYTES} bytes); kept"
        ));
        return false;
    }
    let body = json!({"op": "console.input", "text": line, "user": user, "tty": tty});
    match hcontrol::request(socket, &body, CONTROL_WAIT) {
        Ok(answer) if answer["ok"] == json!(true) => {
            let queue_id = answer["queue_id"].as_str().unwrap_or("?");
            match (
                answer["queue_position"].as_u64(),
                answer["queue_depth"].as_u64(),
            ) {
                (Some(position), Some(depth)) => {
                    let age = match answer["running_turn_age_seconds"].as_u64() {
                        Some(seconds) => format!("running turn {seconds}s old"),
                        None => "no turn running".to_owned(),
                    };
                    shared.print_line(&format!(
                        "queued {queue_id} (position {position} of {depth}; {age})"
                    ));
                }
                _ => shared.print_line(&format!("queued {queue_id}")),
            }
        }
        Ok(answer) => {
            restore_buffer(shared, &line);
            shared.print_line(&queue_failure(
                answer["error"].as_str().unwrap_or("the wrapper refused"),
                hcontrol::may_have_applied(&answer),
            ));
        }
        Err(hcontrol::ClientError::NotRunning(_)) => {
            restore_buffer(shared, &line);
            shared.print_line("the headless wrapper is not running; message kept");
        }
        Err(hcontrol::ClientError::NotSent(detail)) => {
            restore_buffer(shared, &line);
            shared.print_line(&queue_failure(&detail, false));
        }
        Err(hcontrol::ClientError::Unreachable(detail)) => {
            restore_buffer(shared, &line);
            shared.print_line(&queue_failure(&detail, true));
        }
    }
    false
}

/// Show the numbered menu of a bare `/effort` or `/model` (#1396): the
/// current declared and effective setting and its source, the harness's
/// options with the current one marked, then wait for a number.
fn show_menu<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    kind: &str,
    shared: &Arc<Shared>,
) {
    match manager.override_options(name, kind) {
        Ok(view) => {
            let options: Vec<String> = view["options"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let declared = view["declared"].as_str().unwrap_or("(none)");
            let effective = view["effective"].as_str().unwrap_or("(none)");
            let source = view["source"].as_str().unwrap_or("none");
            shared.print_line(&format!(
                "{kind} for {name}: declared {declared} (from {source}), effective {effective}"
            ));
            if options.is_empty() {
                shared.print_line(&format!(
                    "no {kind} options to list; set one directly: /{kind} VALUE"
                ));
                return;
            }
            for (index, option) in options.iter().enumerate() {
                let mark = if view["declared"].as_str() == Some(option.as_str()) {
                    " *"
                } else {
                    ""
                };
                shared.print_line(&format!("  {}. {option}{mark}", index + 1));
            }
            shared.print_line("pick a number, or Enter/q to cancel");
            *shared.menu.lock().expect("menu lock poisoned") = Some(Menu {
                kind: kind.to_owned(),
                options,
            });
        }
        Err(error) => shared.print_line(&format!("cannot show {kind}: {error}")),
    }
}

/// Take one line as the waiting menu's answer: a number picks, Enter or
/// `q` cancels, anything else re-prompts. Never queued as a turn.
fn menu_answer<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    line: &str,
    shared: &Arc<Shared>,
) -> bool {
    let menu = shared.menu.lock().expect("menu lock poisoned").take();
    let Some(menu) = menu else {
        return false;
    };
    let answer = line.trim();
    if answer.is_empty() || answer.eq_ignore_ascii_case("q") {
        shared.print_line("cancelled; nothing changed");
        return false;
    }
    match answer.parse::<usize>() {
        Ok(pick) if (1..=menu.options.len()).contains(&pick) => {
            let value = menu.options[pick - 1].clone();
            apply_override(manager, name, &menu.kind, &value, shared);
        }
        _ => {
            shared.print_line(&format!(
                "pick a number 1..{}, or Enter/q to cancel",
                menu.options.len()
            ));
            *shared.menu.lock().expect("menu lock poisoned") = Some(menu);
        }
    }
    false
}

/// Record one override through the shared `set-effort`/`set-model` path
/// and relaunch the wrapper at the next turn boundary (#1396).
fn apply_override<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    kind: &str,
    value: &str,
    shared: &Arc<Shared>,
) {
    if value.is_empty() {
        show_menu(manager, name, kind, shared);
        return;
    }
    let recorded = if kind == "effort" {
        manager.set_effort(name, value, false)
    } else {
        manager.set_model(name, value)
    };
    match recorded {
        Ok(result) => {
            let previous = if kind == "effort" {
                result["previous_effort"].as_str().unwrap_or("(none)")
            } else {
                result["previous_model"].as_str().unwrap_or("(none)")
            };
            shared.print_line(&format!(
                "{kind} declared {value} (was {previous}); relaunching at the next turn boundary"
            ));
            match manager.relaunch_headless(name) {
                Ok(relaunch) => {
                    if relaunch["answer"]["pending"] == json!(true) {
                        shared.print_line(
                            "a turn is running; the relaunch waits for it to end (or /interrupt first)",
                        );
                    } else {
                        shared.print_line(&format!(
                            "{kind} effective {value} after the resumed relaunch (same session)"
                        ));
                    }
                }
                Err(error) => {
                    shared.print_line(&format!("recorded; the relaunch answer was: {error}"))
                }
            }
        }
        Err(error) => shared.print_line(&format!("{kind} not changed: {error}")),
    }
}

/// A console line's failure, by what is proved (#3045): a request that
/// was not run is not queued, and one the wrapper took up without
/// answering is unknown — the line stands in the editor either way, but
/// Enter again would duplicate a line that did queue.
fn queue_failure(detail: &str, may_have_applied: bool) -> String {
    if may_have_applied {
        format!(
            "outcome unknown: {detail}; message kept in the editor — check the transcript before sending it again, since Enter would duplicate it if it queued"
        )
    } else {
        format!("not queued: {detail}")
    }
}

/// An interrupt's failure on the same terms: a claimed interrupt has
/// already reached the harness, and its message may stand queued.
fn interrupt_failure(detail: &str, may_have_applied: bool) -> String {
    if may_have_applied {
        format!(
            "interrupt outcome unknown: {detail}; check the transcript before interrupting again"
        )
    } else {
        format!("not interrupted: {detail}")
    }
}

/// Ask the wrapper to interrupt the running turn (the `/interrupt` line
/// and Ctrl-C on an empty line). With `message`, the wrapper queues it as
/// the urgent next turn (#1879 B); without one it holds the queue (#1879 C).
/// Interrupting never leaves the console.
fn send_interrupt(
    socket: &Path,
    shared: &Arc<Shared>,
    message: Option<&str>,
    user: &str,
    tty: &str,
) -> bool {
    let body = match message {
        Some(text) => json!({"op": "interrupt", "text": text, "user": user, "tty": tty}),
        None => json!({"op": "interrupt"}),
    };
    match hcontrol::request(socket, &body, CONTROL_WAIT) {
        Ok(answer) if answer["ok"] == json!(true) => {
            shared.print_line("interrupt sent");
            true
        }
        // Every other answer keeps the caller's line (#3091): a
        // refusal queued nothing, and an unknown outcome may have
        // queued the message, which the printed warning names.
        Ok(answer) => {
            shared.print_line(&interrupt_failure(
                answer["error"].as_str().unwrap_or("the wrapper refused"),
                hcontrol::may_have_applied(&answer),
            ));
            false
        }
        Err(hcontrol::ClientError::NotRunning(_)) => {
            shared.print_line("the headless wrapper is not running; nothing to interrupt");
            false
        }
        Err(hcontrol::ClientError::NotSent(detail)) => {
            shared.print_line(&interrupt_failure(&detail, false));
            false
        }
        Err(hcontrol::ClientError::Unreachable(detail)) => {
            shared.print_line(&interrupt_failure(&detail, true));
            false
        }
    }
}

fn restore_buffer(shared: &Arc<Shared>, line: &str) {
    let mut editor = shared.editor.lock().expect("editor lock poisoned");
    editor.clear();
    editor.insert_str(line);
}

/// The console's opening line; the agent's recorded purpose (#1342
/// agent-purpose-line) is named when it has one, and approvals only
/// when this lane can ask one.
fn console_banner(name: &str, purpose: Option<&str>, approvals: bool, interrupt: bool) -> String {
    let subject = match purpose {
        Some(purpose) => format!("{name} ({purpose})"),
        None => name.to_owned(),
    };
    let approvals = if approvals {
        "; approve aN / deny aN [reason] answers an approval"
    } else {
        ""
    };
    let interrupt = if interrupt {
        "; /interrupt [MSG] or Ctrl-C twice interrupts the turn (MSG becomes the next turn)"
    } else {
        ""
    };
    format!(
        "agentctl console {subject}: Enter sends a plain turn; /help lists the console commands{interrupt}; Ctrl-D or /quit leaves{approvals}"
    )
}

/// `/help`, with approval and interrupt lines only where they can work.
fn console_help(approvals: bool, interrupt: bool) -> Vec<&'static str> {
    let mut lines = vec![
        "console commands (handled here, never sent to the agent):",
        "  /help       show this help",
        "  /effort [LEVEL]  show or set the reasoning effort (menu without LEVEL)",
        "  /model [NAME]    show or set the model (menu without NAME)",
    ];
    if interrupt {
        lines.push(
            "  /interrupt [MSG]  interrupt the running turn; MSG (if given) becomes the next turn",
        );
    }
    lines.push("  /quit       leave the console (the agent keeps running)");
    if approvals {
        lines.push("  approve aN / deny aN [reason]  answer an approval");
    }
    lines.push(if interrupt {
        "keys: Enter sends a plain turn; Ctrl-C twice on an empty line interrupts the turn; Ctrl-D on an empty line leaves"
    } else {
        "keys: Enter sends a plain turn; Ctrl-D on an empty line leaves"
    });
    lines
}

/// Record this console's own Herdr tab as the agent's viewer tab
/// (#1225 workspace-goal-reconciler, Phase 1), when it runs inside
/// Herdr. Best-effort, exactly as `tail --follow` records its tab: no
/// value or an empty one records nothing, and a failure warns and
/// never stops the console. A viewer pass already holding the viewer
/// lock is not a failure and stays silent, because that pass owns the
/// decision and an automatic console commonly starts inside it.
fn record_own_tab<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    name: &str,
    tab: Option<&str>,
) {
    let Some(tab) = tab.filter(|tab| !tab.is_empty()) else {
        return;
    };
    if let Err(error) = manager.record_console_viewer(name, tab) {
        eprintln!("agentctl console: viewer tab not recorded for {name}: {error}");
    }
}

/// Run the console until the owner leaves it; `0` on a clean exit.
pub fn run<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    registry: &Path,
    name: &str,
    mut options: TailOptions,
) -> Result<i32, String> {
    let (user, tty) = authenticate()?;
    if !manager
        .is_headless(name)
        .map_err(|error| error.to_string())?
    {
        return Err(format!(
            "console is for local headless agents; {name:?} is not one (a pane agent has a terminal: agentctl attach)"
        ));
    }
    let directory =
        agent_queue::registry::directory(registry, name).map_err(|error| error.to_string())?;
    let events = crate::headless::events::directory(&directory);
    if !events.is_dir() {
        eprintln!("agentctl console: waiting for {name}'s first event (no event log yet)");
    }
    let socket = hcontrol::socket_path(&directory);
    // Only now, after the owner and headless gates, so a refused
    // console records nothing; before raw mode, so a warning is plain.
    let tab = std::env::var_os("HERDR_TAB_ID").map(|tab| tab.to_string_lossy().into_owned());
    record_own_tab(manager, name, tab.as_deref());
    let quit = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(libc::SIGTERM, quit.clone());
    let _ = signal_hook::flag::register(libc::SIGHUP, quit.clone());
    let _raw = RawTerminal::enter().map_err(|error| error.to_string())?;
    let shared = Arc::new(Shared {
        out: Mutex::new(io::stdout()),
        editor: Mutex::new(LineEditor::default()),
        menu: Mutex::new(None),
        name: name.to_owned(),
        approvals: manager.headless_takes_approvals(name),
        interrupt: manager.headless_supports_interrupt(name),
    });
    options.follow = true;
    options.console = true;
    // The banner goes first, so the transcript that follows cannot be
    // mistaken for it and the owner sees the commands before any event.
    shared.print_line(&console_banner(
        name,
        manager.purpose_of(name).as_deref(),
        shared.approvals,
        shared.interrupt,
    ));
    let follower_shared = shared.clone();
    let follower_quit = quit.clone();
    let follower = std::thread::Builder::new()
        .name("console-follow".to_owned())
        .spawn(move || {
            let mut writer = ConsoleWriter {
                shared: follower_shared.clone(),
                pending: Vec::new(),
            };
            // Never swallow the follower's fate: its failure (or an
            // unexpected stop) is printed in the console itself.
            match tail::run(&events, &options, &mut writer, &|| {
                follower_quit.load(Ordering::Relaxed)
            }) {
                Ok(_) if follower_quit.load(Ordering::Relaxed) => {}
                Ok(_) => follower_shared
                    .print_line("console follower stopped; the transcript is no longer updating"),
                Err(error) => follower_shared.print_line(&format!(
                    "console follower failed: {error}; the transcript is no longer updating"
                )),
            }
        })
        .map_err(|error| error.to_string())?;
    let mut socket_seen = socket.exists();
    let mut ticks: u32 = 0;
    let mut chunk = [0_u8; 4096];
    'input: loop {
        if quit.load(Ordering::Relaxed) {
            break;
        }
        // SAFETY: poll inspects descriptor 0 with the given timeout.
        let ready = unsafe {
            let mut pollfd = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            libc::poll(&mut pollfd, 1, 50)
        };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if ready == 0 {
            // About once a second: warn once when the wrapper's socket
            // goes away, so a dead wrapper is not mistaken for a quiet
            // agent. The buffer is kept either way.
            ticks += 1;
            if ticks >= 20 {
                ticks = 0;
                let present = socket.exists();
                if socket_seen && !present {
                    shared.print_line(
                        "the headless wrapper disconnected; the agent is untouched and your line is kept",
                    );
                }
                socket_seen = present;
            }
            continue;
        }
        // Read the descriptor directly: a buffered stdin reader would
        // hold bytes poll can no longer see.
        // SAFETY: read fills at most the chunk it is given.
        let read = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
        if read <= 0 {
            break;
        }
        for byte in &chunk[..usize::try_from(read).unwrap_or(0)] {
            let action = {
                let mut editor = shared.editor.lock().expect("editor lock poisoned");
                editor.feed(*byte)
            };
            match action {
                Action::None => {}
                Action::Changed => {
                    let mut out = shared.out.lock().expect("stdout lock poisoned");
                    let _ = shared.redraw(&mut out);
                }
                Action::Submit => {
                    if submit(manager, &socket, name, &user, &tty, &shared) {
                        break 'input;
                    }
                }
                Action::Interrupt if shared.interrupt => {
                    let _ = send_interrupt(&socket, &shared, None, &user, &tty);
                }
                Action::Hint if shared.interrupt => {
                    shared.print_line("press Ctrl-C again to interrupt");
                }
                Action::Interrupt | Action::Hint => {}
                Action::Quit => break 'input,
            }
        }
    }
    quit.store(true, Ordering::Relaxed);
    let _ = follower.join();
    shared.print_line(&format!(
        "Disconnected from {name}; the agent is still running"
    ));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(editor: &mut LineEditor, bytes: &[u8]) -> Vec<Action> {
        bytes.iter().map(|byte| editor.feed(*byte)).collect()
    }

    #[test]
    fn a_failure_says_only_what_the_wrapper_proved() {
        // #3045: not run is not queued; taken up without an answer is
        // unknown, with the duplicate risk named beside the kept line.
        assert_eq!(queue_failure("busy", false), "not queued: busy");
        let unknown = queue_failure("it may have applied", true);
        assert!(unknown.starts_with("outcome unknown:"), "{unknown}");
        assert!(unknown.contains("duplicate"), "{unknown}");
        assert!(!unknown.contains("not queued"), "{unknown}");
        assert_eq!(interrupt_failure("busy", false), "not interrupted: busy");
        let unknown = interrupt_failure("it may have applied", true);
        assert!(
            unknown.starts_with("interrupt outcome unknown:"),
            "{unknown}"
        );
        assert!(hcontrol::may_have_applied(
            &json!({"ok": false, "class": "outcome_unknown"})
        ));
        assert!(!hcontrol::may_have_applied(
            &json!({"ok": false, "class": "not_run", "retryable": true})
        ));
    }

    #[test]
    fn typing_and_enter_submit_the_line() {
        let mut editor = LineEditor::default();
        feed(&mut editor, b"run date");
        assert!(matches!(editor.feed(b'\r'), Action::Submit));
        assert_eq!(editor.take_text(), "run date");
    }

    #[test]
    fn bracketed_paste_is_one_multiline_buffer() {
        let mut editor = LineEditor::default();
        feed(&mut editor, b"\x1b[200~first\r\nsecond\x1b[201~");
        let (display, _) = editor.display();
        assert_eq!(display, "[paste: 2 lines, 12 bytes]");
        assert!(matches!(editor.feed(b'\r'), Action::Submit));
        assert_eq!(editor.take_text(), "first\nsecond");
    }

    #[test]
    fn ctrl_c_clears_then_quits_and_ctrl_j_inserts_a_newline() {
        let mut editor = LineEditor::default();
        feed(&mut editor, b"draft");
        assert!(matches!(editor.feed(0x03), Action::Changed));
        assert!(editor.text.is_empty());
        // Empty line: first Ctrl-C only hints, the second interrupts;
        // Ctrl-C never leaves the console.
        assert!(matches!(editor.feed(0x03), Action::Hint));
        assert!(matches!(editor.feed(0x03), Action::Interrupt));
        assert!(matches!(editor.feed(0x03), Action::Hint));
        feed(&mut editor, b"one");
        assert!(matches!(editor.feed(b'\n'), Action::Changed));
        feed(&mut editor, b"two");
        assert_eq!(editor.take_text(), "one\ntwo");
    }

    #[test]
    fn owner_terminal_proof_fails_closed_on_every_forged_shape() {
        // #2839 agentctl-bind-guard: only the full fact set proves
        // the owner; every forged or detached shape is restricted.
        let owner = OwnerTerminalFacts {
            stdin_terminal: true,
            stdout_terminal: true,
            foreground: true,
            agent_env_set: false,
            cloud_session_set: false,
            harness_ancestor: None,
        };
        assert!(owner_terminal_proof(&owner));
        let forged = [
            // AGENTCTL_AGENT spoofed to any value inside a harness.
            OwnerTerminalFacts {
                agent_env_set: true,
                harness_ancestor: Some(("muse".to_owned(), 42)),
                ..owner.clone()
            },
            // The variable unset, but a harness still runs the caller.
            OwnerTerminalFacts {
                harness_ancestor: Some(("claude".to_owned(), 42)),
                ..owner.clone()
            },
            // Pane-runner shape: no terminal on stdin.
            OwnerTerminalFacts {
                stdin_terminal: false,
                ..owner.clone()
            },
            // Detached shape: a terminal exists but this process is
            // not its foreground group (setsid, service unit).
            OwnerTerminalFacts {
                foreground: false,
                ..owner.clone()
            },
            // Redirected output.
            OwnerTerminalFacts {
                stdout_terminal: false,
                ..owner.clone()
            },
            // A plain agent pane: terminal facts pass, ancestry does
            // not.
            OwnerTerminalFacts {
                agent_env_set: true,
                ..owner.clone()
            },
            // An agy pane, the supported harness the ancestry list
            // once missed.
            OwnerTerminalFacts {
                harness_ancestor: Some(("agy".to_owned(), 42)),
                ..owner.clone()
            },
            // A cloud session no registry record matches, with every
            // terminal fact in its favour.
            OwnerTerminalFacts {
                cloud_session_set: true,
                ..owner.clone()
            },
        ];
        for facts in &forged {
            assert!(!owner_terminal_proof(facts), "{facts:?}");
        }
    }

    #[test]
    fn banner_names_the_purpose_when_one_is_recorded() {
        assert!(console_banner("worker", None, true, true).starts_with("agentctl console worker:"));
        assert!(console_banner("worker", Some("fix the parser"), true, true)
            .starts_with("agentctl console worker (fix the parser):"));
        // A lane that can't ask an approval isn't offered one (#1233).
        assert!(console_banner("worker", None, true, true).contains("approve aN"));
        assert!(!console_banner("worker", None, false, true).contains("approve"));
        assert!(console_help(true, true)
            .iter()
            .any(|line| line.contains("approve aN")));
        assert!(!console_help(false, true)
            .iter()
            .any(|line| line.contains("approve")));
        // Nor an interrupt where the stream has no such command.
        assert!(!console_banner("worker", None, false, false).contains("interrupt"));
        assert!(!console_help(false, false)
            .iter()
            .any(|line| line.contains("interrupt")));
    }

    #[test]
    fn ctrl_d_on_an_empty_line_quits() {
        let mut editor = LineEditor::default();
        assert!(matches!(editor.feed(0x04), Action::Quit));
    }

    #[test]
    fn editing_keys_move_and_delete() {
        let mut editor = LineEditor::default();
        feed(&mut editor, b"abc");
        feed(&mut editor, b"\x1b[D");
        feed(&mut editor, b"X");
        assert_eq!(editor.display().0, "abXc");
        feed(&mut editor, b"\x1b[3~");
        assert_eq!(editor.display().0, "abX");
        feed(&mut editor, b"\x01");
        feed(&mut editor, b"Y");
        assert_eq!(editor.display().0, "YabX");
    }
}

#[cfg(test)]
mod console_override_tests {
    use super::*;
    use crate::subagents::tests::Fixture;
    use crate::subagents::HeadlessStart;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    /// A fake headless wrapper on the agent's control socket: records every
    /// request and answers from its current busy flag. Tests wait on its
    /// channel, never on time.
    struct FakeWrapper {
        requests: Arc<Mutex<Vec<serde_json::Value>>>,
        relaunched: mpsc::Receiver<serde_json::Value>,
    }

    fn fake_wrapper(socket: &Path, session: &str) -> FakeWrapper {
        let listener = UnixListener::bind(socket).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let (send, relaunched) = mpsc::channel();
        let session = session.to_owned();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .is_err()
                {
                    continue;
                }
                let body: serde_json::Value =
                    serde_json::from_str(line.trim()).unwrap_or(json!(null));
                recorded.lock().unwrap().push(body.clone());
                let answer = match body["op"].as_str() {
                    Some("relaunch") => {
                        let _ = send.send(body.clone());
                        json!({"ok": true, "pending": false, "busy": false})
                    }
                    Some("console.input") => json!({"ok": true, "queue_id": "q-fake"}),
                    Some("interrupt")
                        if body["text"].as_str().is_some_and(|t| t.contains("REFUSE")) =>
                    {
                        json!({"ok": false, "class": "no_running_turn",
                               "error": "no turn is running"})
                    }
                    _ => json!({"ok": true, "status": "idle", "busy": false, "session": session}),
                };
                let mut bytes = serde_json::to_vec(&answer).unwrap();
                bytes.push(b'\n');
                let _ = stream.write_all(&bytes);
            }
        });
        FakeWrapper {
            requests,
            relaunched,
        }
    }

    fn shared_for(name: &str) -> Arc<Shared> {
        Arc::new(Shared {
            out: Mutex::new(io::stdout()),
            editor: Mutex::new(LineEditor::default()),
            menu: Mutex::new(None),
            name: name.to_owned(),
            approvals: true,
            interrupt: true,
        })
    }

    fn submit_line<A: ManagedApi + ?Sized>(
        manager: &ManagedAgents<'_, A>,
        socket: &Path,
        name: &str,
        shared: &Arc<Shared>,
        line: &str,
    ) {
        {
            let mut editor = shared.editor.lock().unwrap();
            editor.clear();
            editor.insert_str(line);
        }
        submit(manager, socket, name, "owner", "/dev/pts/test", shared);
    }

    #[test]
    fn a_console_records_its_own_tab_only_when_herdr_names_one() {
        // #1225 Phase 1: the value is handed in, so no process
        // environment is set and no terminal is faked. Outside Herdr
        // nothing is recorded; inside it the tab and kind are.
        let fixture = Fixture::new();
        let manager = fixture.manager();
        manager
            .start_headless(
                "lead",
                &fixture.root,
                HeadlessStart {
                    harness: "claude".to_owned(),
                    arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap();
        record_own_tab(&manager, "lead", None);
        record_own_tab(&manager, "lead", Some(""));
        let status = manager.status("lead").unwrap();
        assert!(status["viewer_tab_id"].is_null(), "{status}");
        assert!(status["viewer_kind"].is_null(), "{status}");
        record_own_tab(&manager, "lead", Some("w1:t5"));
        let status = manager.status("lead").unwrap();
        assert_eq!(status["viewer_tab_id"], "w1:t5", "{status}");
        assert_eq!(status["viewer_kind"], "console", "{status}");
    }

    #[test]
    fn effort_menu_pick_applies_at_the_boundary_and_resumes_the_same_session() {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        manager
            .start_headless(
                "lead",
                &fixture.root,
                HeadlessStart {
                    harness: "claude".to_owned(),
                    arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                    reasoning_effort: Some("xhigh".to_owned()),
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap();
        let before = manager.status("lead").unwrap();
        let session = before["session"].as_str().unwrap().to_owned();
        let directory = fixture.root.join("registry").join("agents").join("lead");
        let socket = hcontrol::socket_path(&directory);
        let fake = fake_wrapper(&socket, &session);
        let shared = shared_for("lead");

        // Bare /effort opens the menu with the harness's levels.
        submit_line(&manager, &socket, "lead", &shared, "/effort");
        let menu = shared
            .menu
            .lock()
            .unwrap()
            .as_ref()
            .map(|menu| menu.options.clone());
        assert_eq!(
            menu,
            Some(vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
                "xhigh".to_owned(),
                "max".to_owned()
            ])
        );
        // A message for the agent still delivers while the menu waits.
        let delivered = hcontrol::request(
            &socket,
            &json!({"op": "console.input", "text": "hello", "user": "owner", "tty": "/dev/pts/test"}),
            CONTROL_WAIT,
        )
        .unwrap();
        assert_eq!(delivered["ok"], json!(true));

        // Pick 3 (high): set-effort path, then a boundary relaunch.
        submit_line(&manager, &socket, "lead", &shared, "3");
        let relaunch = fake
            .relaunched
            .recv_timeout(Duration::from_secs(10))
            .expect("the wrapper was asked to relaunch");
        assert!(relaunch["arguments"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|pair| pair[0] == "--effort" && pair[1] == "high"));
        assert_eq!(manager.status("lead").unwrap()["reasoning_effort"], "high");
        let after = manager.status("lead").unwrap();
        assert_eq!(after["session"], session, "the same session resumed");
        assert_eq!(after["declared_effort"], "high");
        assert_eq!(after["effective_effort"], "high");
        // Nothing typed at the menu was queued as a turn.
        assert!(fake
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|body| body["op"] == "console.input")
            .all(|body| body["text"] == "hello"));
    }

    #[test]
    fn menu_cancel_and_invalid_picks_change_nothing() {
        let fixture = Fixture::new();
        let manager = fixture.manager();
        manager
            .start_headless(
                "lead",
                &fixture.root,
                HeadlessStart {
                    harness: "claude".to_owned(),
                    arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                    reasoning_effort: Some("high".to_owned()),
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap();
        let directory = fixture.root.join("registry").join("agents").join("lead");
        let socket = hcontrol::socket_path(&directory);
        let fake = fake_wrapper(&socket, "session");
        let shared = shared_for("lead");
        submit_line(&manager, &socket, "lead", &shared, "/effort");
        submit_line(&manager, &socket, "lead", &shared, "99");
        assert!(shared.menu.lock().unwrap().is_some(), "invalid re-prompts");
        submit_line(&manager, &socket, "lead", &shared, "q");
        assert!(shared.menu.lock().unwrap().is_none(), "q cancels");
        assert_eq!(manager.status("lead").unwrap()["reasoning_effort"], "high");
        assert!(fake
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|body| body["op"] == "status"));
        // Direct form still works without a menu.
        submit_line(&manager, &socket, "lead", &shared, "/model claude-direct-1");
        assert_eq!(
            manager.status("lead").unwrap()["model_override"],
            "claude-direct-1"
        );
        let _ = fake
            .relaunched
            .recv_timeout(Duration::from_secs(10))
            .expect("direct /model relaunches too");
    }
    #[test]
    fn a_refused_interrupt_message_stands_in_the_editor_again() {
        // #3091 review: an idle `/interrupt MSG` used to queue MSG;
        // the refusal took the text with it, unlike an ordinary line.
        let fixture = Fixture::new();
        let manager = fixture.manager();
        manager
            .start_headless(
                "lead",
                &fixture.root,
                HeadlessStart {
                    harness: "claude".to_owned(),
                    arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap();
        let directory = fixture.root.join("registry").join("agents").join("lead");
        let socket = hcontrol::socket_path(&directory);
        let shared = shared_for("lead");
        // A dead wrapper first: nothing listening at all.
        submit_line(
            &manager,
            &socket,
            "lead",
            &shared,
            "/interrupt keep this redirect",
        );
        assert_eq!(
            shared.editor.lock().unwrap().display().0,
            "/interrupt keep this redirect"
        );
        // Then a live refusal, and an accepted one that clears it.
        let _fake = fake_wrapper(&socket, "session");
        submit_line(
            &manager,
            &socket,
            "lead",
            &shared,
            "/interrupt REFUSE this one",
        );
        assert_eq!(
            shared.editor.lock().unwrap().display().0,
            "/interrupt REFUSE this one"
        );
        submit_line(
            &manager,
            &socket,
            "lead",
            &shared,
            "/interrupt accepted now",
        );
        assert!(shared.editor.lock().unwrap().display().0.is_empty());
    }
}
