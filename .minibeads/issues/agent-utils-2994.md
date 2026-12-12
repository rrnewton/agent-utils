---
title: 'fleet-command-guard-hook: an opt-in PreToolUse guard against process substitution, device paths and filler pipes'
status: in_progress
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T17:42:00-05:00
updated_at: 2026-12-11T17:42:00-05:00
---

# Description

Agents reach by accident for command forms a fleet has ruled out:
process substitution, discarding stderr to a device, and a filler
pipe that keeps zero lines. A written rule is read once; a hook
refuses the call every time, with the remedy in the refusal.

The guard is opt-in per launch profile, because a lane whose profile
does not ask for it must launch exactly as before. It is an accident
guard, not a security boundary.

# Design

`command_guard: true` in a Claude launch profile renders a
PreToolUse hook at every launch, through the same rendered-settings
machinery as `coordinator_lean` (#2322): the operator's own
`--settings` is merged, the hook command ends in `|| exit 2` so a
hook that cannot run blocks the call, and a profile with both keys
keeps one settings file holding both hooks. A real launch reads the
operator's settings from the current profile argv (or the `agentctl
set` override replacing it), never the recorded vector a rendered
launch already rewrote, so a same-pane restart, revive and headless
relaunch keep them current beside the hooks, for lean as well as the
guard; losing both policies restores the operator's `--settings`
without the stale rendered hooks. The revive candidate comparison
compares the rest without the settings unit -- a refreshed spec holds
the operator's, its candidate the rendered merge -- and accepts the
unit only as a rendered file or exactly the generation's own
(guard-only keeps its MCP arguments, since the guard renders no MCP
configuration). Headless Claude is covered: the wrapper launch uses
the same renderer. Every real launch refuses a named profile that
cannot be read or is no longer defined, rather than replaying the
recorded vector stale (a same-pane restart included, before anything
is ended); a `set` override is the operator-settings source when one
replaces the profile argv, and a `--settings` left differing by a
moved profile is outside the allow-list and refuses. A takeover's interactive session is the owner's
own and is not guarded, as it is not lean.

The hook refuses:

- Bash process substitution, `<(...)` and `>(...)`;
- Bash `/dev/` device paths, including `2>/dev/null`, `</dev/null`,
  quoted redirection targets, repeated separators and `..` forms, a
  path after `=` such as `--output=/dev/null`, an attached option
  such as `curl -so/dev/null`, and a local `file:` URL at a word or
separator boundary (`file://`, empty, `localhost` or `127.0.0.1`
  authority, either case, one percent decoding; past that subset
  is a named residual below),
  the suffix scan linear either way, so a long candidate-filled word
  cannot run out the hook timeout;
- a filler pipe keeping zero lines. The asked form is `| head -0`;
  the implementation widens it, by name, to `-n 0`, `-n0`, `-n +0`,
  combined short forms, `--lines 0`, `--lines=0` and abbreviations,
  after a pipe only, by GNU head's last-count-wins rule (`-n5 -n0`
  refuses, `-n0 -n5` and `-n0 -c5` pass). The pipe is the stdin the
  component inherits: it reaches a nested `sh -c` or `env -S` behind
  wrappers, a `{fd}>err.log` prefix, and the whole compound
  (`cmd | if true; then head -0; fi`, a subshell, loop or `case` arm),
  while a function body, array or `xargs` (which eats the pipe) is no
  filler (an array, a `[[ ... ]]` test and a `case` pattern hold data,
  so a keyword or an alternation `|` there opens nothing, and the
  tokenizer matches a bracketed array element whole and consumes an
  extglob as one word except a `!(` where Bash takes a negation, so
  `a=([1<<2]=x [a #b])` and a
  comment, heredoc, redirection or bracket class in `@(...)` are text
  rather than tokens, and a command-position extglob is no definition;
  a function barrier is its body alone and its header is where it sits,
  so a compound opened before it keeps its pipe without destroying its
  `()` or a newline before its body, a plain `f()` in a brace-bodied
  loop included; one coprocess grammar (any one parser word but a
  reserved word, assignment or descriptor is a name, dynamic and
  runtime-rejected names included) serves the shape,
  the `[[ ... ]]` test and the command words, where `coproc time -p [[`
  runs an external `time`; a
  redirect-only component ends a pipeline; only an empty `()` after a
  name is a definition). Repeated unterminated text is bounded by a
  lookahead budget, so invalid Bash cannot make the scan quadratic
  against the timeout, and nesting, bracket lookahead and wrapper
  chains refuse past their bound rather than overflowing or passing
  uninspected;
- Read, Write and Edit whose `file_path` is lexically under `/dev/`
  after normalising `.`, `..` and repeated separators, resolving a
  relative path against the hook input's cwd (no cwd blocks).

Merging stderr with `2>&1` is the mandated form and is never
refused. The Bash scan is shell-aware, on narrower terms than
"quoted text passes": a device path in a fully quoted word as an
ordinary argument (any unquoted part makes the word scannable, so
`of='/dev/null'` refuses) or a quoted grep pattern
(`grep '/dev/null' file`),
comments and heredoc bodies pass, but a quoted redirection target,
an escaped device (`\/dev/null`), a quoted or escaped tool separator
(`dd of\=/dev/null`) and an unquoted grep device argument
(`grep x /dev/null`) refuse (an unquoted heredoc
body's substitutions are scanned, since those run; a here-string's
word is literal) and arithmetic passes (`for ((i=0;i<(n-1);i++))`,
`((a<(b)))`, a function or named-coprocess arithmetic body, an
assignment subscript `a[i<(j)]=1`; their substitutions are scanned,
and a subshell or an ordinary argument still refuses a process
substitution -- a declaration command's unquoted subscript
(`declare a[i<(j)]=1`) is one, since Bash expands it before `declare`
runs), while command substitution (including `$((`, resolved by the
closing parens as Bash resolves it, so `$((cat /dev/null); echo x)`
is a subshell and `$((a<(b)))` arithmetic), backticks, a
double-quoted `$(...)` and a nested `bash` or `sh -c` are scanned
recursively, behind `if`/`elif`/`while`/`until`/`time -p` and the
common wrappers (`env` including `-S`, split by env's own syntax so
its literal operators pass, `command`, `exec`, `timeout`,
`xargs`, `find -exec`, `sudo`, `nohup`, `setsid`, `stdbuf`, `nice`). A refusal names the rule and the remedy — stderr to an
absolute file in the lane's own folder — and the lane coordinator by
name, from the recorded manager or designated coordinator, for a
false-positive report; it says never to bypass the guard, and never
echoes the command or a path from it.

The subset is bounded rather than a Bash parser. Quoting is recorded
per character, so an assignment's name and `=` are grammar only
unquoted, and so is a `|` device alternative (`'a|'/dev/null` is one
literal argument) -- but a tool's own separators (`=`, a `,`/`:`/`;`
list, `+`, a curl `@`, a `{`/`(`/`[` in an option) survive quote
removal into the same argv, so `dd of\=/dev/null` and
`curl --output'='/dev/null` refuse while fully quoted discussion
passes; a heredoc delimiter is literal after quote
removal (`<<$(echo D)` ends at that line and runs no substitution, and
an ANSI-C `<<$'D\tE'` ends at the decoded line -- a line equals the
delimiter exactly, or tab-stripped under `<<-`, a CRLF script's
carriage return staying in both, and an ANSI-C span closes by
backslash pairs before decoding, so `$'\c\\'` eats nothing after it);
a delimiter the hook cannot take exactly
(invalid or fragment-split UTF-8, byte-oriented `\cé`, a `\u`/`\U`
past ASCII short of the range Bash drops whole -- `\U` at or past
`0x80000000` is that dropped range, ASCII is exact -- a control
character other than tab or carriage return, since Bash's quoting
bytes close `<<$'\x01'` at two 0x01 bytes and `\x7f` at 0x01 0x7f,
or ANSI-C/locale quoting inside a double-quoted expansion such as
`<<"$(echo $'D')"`) refuses by name rather than being guessed, the
same text elsewhere ordinary data; a
line continuation inside an operator is removed (`<\<newline>(` is a
process substitution, and one inside or around a `{fd}` prefix leaves
its redirection); digits are a descriptor only with the
redirection attached, the `time` keyword takes one `[-p] [--]`, and a
wrapper's arguments are argv, not grammar. Where exactness needs
state the hook is not given, the exotic reading fails closed instead
of being modelled: no shell option state reaches the hook, so `!(...)`
where Bash takes a negation is read as the negated subshell it is with
extglob off, and a glob used as a command name there can be refused
(`./!(x)` says it plainly, and an argument, pattern or test `!(...)`
stays a pattern); a
coprocess body under a name the runtime rejects as no identifier is
scanned as the compound the parser gave it. That is not soundness --
the residuals below rule that out for any subset that lets ordinary
shell through -- it is the line past which more parser stops paying.

Named residuals, because this is an accident guard: variables and
parameter, brace or arithmetic expansion values, `eval`, scripts and
other interpreters, aliases and functions defined elsewhere, a device
path in a fully quoted word passed as an ordinary argument (a quoted
redirection target is refused), a relative device path (`dev/null`
after a `cd`, `./dev/null`, `../dev/null` — the scan knows no cwd),
another wrapper (`ssh`, `su`/`runuser`/`doas`, `flock -c`, `watch`,
`parallel`, a container or namespace tool, a wrapper option this scan
does not know), a filler inside a command substitution on a pipe,
symlinks (file paths are normalised lexically, never resolved),
dynamically built words, a heredoc inside a command substitution,
encoded or dot-segment `file:` URLs past the
`file://` empty/`localhost`/`127.0.0.1` + one-decoding subset
(single-slash `file:/%64ev/null` and `file:/dev%2fnull`, a
separator before a dot segment as in `file:///a:b/../dev/null`,
other loopback or port spellings, an encoded form past one decoding,
another host or scheme, a scheme attached to other text; plain
`file:/dev/null` is caught by the path scan), a line continuation
splitting a multi-character opener the scan reads as a unit
(`<<$\<newline>'D'`, and like split quote/expansion openers;
continuations in operators and `{fd}` prefixes are handled),
dynamic values deciding a coprocess or other command's shape
beyond one parser word, and extglob/glob expansion results (no
shell option state reaches the hook),
tools other than Bash/Read/Write/Edit,
and byte-count filler such as `| head -c 0`. In the other direction,
a compound's own stdin
redirection after its close is not tracked, so `cmd | (head -0) <file`
still refuses, and a device path in a `case` extglob pattern refuses
too, multiline included: with extglob on, `case x in a) :;;` then
`!(b|/dev/null)) cat;; esac` only matches text, but the word scan
refuses its unquoted alternative before any `case` context could
excuse it. That is the named cost of scanning words where they sit,
not a claim the pattern runs anything. This is the final bound:
the sound subset ships as an opt-in accident guard, with no further
parser layer or example chase; the residuals above are accepted,
not a queue of spellings to model.

The Python edition parses and reports the key and refuses to launch
or relaunch it, like `coordinator_lean`, a legacy record with no
launch spec included.

## Muse and Codex, scoped rather than waved at

**Muse** has plugin hooks with trust, and agentctl already approves
exact hook capabilities through `muse plugins list` / `inspect` /
`approve` (#1972), but it installs no per-launch plugin. The route
would cost: author and version a bundle; install it with `muse
plugins install <path> --scope user|project`; approve its exact
`plugin:<id>:hook:...` capability at its current definition hash;
enable it. The blocker to prove first is isolation finer than those
scopes: a user-scope enabled plugin loads in future sessions
generally and a project-scope one in that project, so guarded and
unguarded lanes sharing either would share the guard, and
enable/disable would race concurrent launches. Then: carry the agent
and registry into the hook (no per-launch hook arguments are known
here, so a bundle per agent or a proved environment interpolation);
re-approve whenever the bundle or the agentctl path changes the hash,
without weakening the #1932 decline-by-default answer for other
hooks; clean up with `disable`/`remove` only when no live lane still
needs it, including after a crash or a profile losing the key; map
Muse's tool names and hook input fields; and prove the headless
transports load it.

**Codex** has no hook install path in this repository and no
per-launch settings file agentctl renders into, as Claude's
`--settings` gives it. The installed CLI's plugin route installs
from a configured or remote marketplace (`codex plugin add
PLUGIN@MARKETPLACE`), with no local-bundle form in its help. A
follow-up must first prove a per-profile isolation surface — a config
override, a per-lane Codex home, or project config — that mutates
neither the user's global config nor the repository for other lanes,
then Codex's hook event, tool names and input schema, its trust
step, and that a deny holds under the profile's bypass flag.

Until either is proved, the key refuses at load for every harness
but Claude, by name.

# Acceptance Criteria

- [x] Opt-in Claude profile key; other harnesses and a bad value
  refused at load; a profile without it launches as before.
- [x] Each refused form tested, `2>&1` allowed, and quoted, escaped,
  comment, heredoc, substitution, nested-shell and file-tool cases.
- [x] Both hooks in one file beside `coordinator_lean`, idempotent
  relaunch, revive verification.
- [x] Python parity: parse, report, refuse launch and relaunch.
- [x] User guide and harness support matrix in the same change.
- [ ] A disposable live Claude lane proves the real hook, or the
  live limit stays named below.
- [ ] Muse and Codex, each on the scoped route above, or their
  blockers re-proved.

# Notes

Claude slice delivered in the Rust edition (`command_guard` in
`rs/agentctl/src/profiles.rs`, `rs/agentctl/src/command_guard.rs`,
the hidden `command-guard-hook`, rendered through the generalised
settings renderer in `rs/agentctl/src/lean.rs`), with the Python
edition refusing it. `status` shows `command_guard`. No differential
case was added: the cross suite carries no lean or strict-MCP profile
case either, and the editions deliberately differ here (one renders,
one refuses), each tested in its own suite.

Not yet verified: a disposable live Claude lane. The PreToolUse
mechanism, settings merge and `|| exit 2` are the ones #2322 proved
live, and the hook binary is tested over stdin, but no real harness
has run this guard yet. This issue stays in progress for that proof
and for Muse and Codex.
