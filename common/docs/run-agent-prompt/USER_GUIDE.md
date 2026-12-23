# run-agent-prompt user guide

`run-agent-prompt` obtains one plain-text judgement from an installed
agent harness when the caller needs an answer but must not give that
agent tools or recovery effects. It tries `muse`, then `claude`, then
`codex`, and stops at the first non-empty final answer.

Install the command with:

```sh
python3 -m pip install run-agent-prompt
```

Python 3.10 or newer is required. On Python 3.11 and newer the
wrapper uses only the standard library; on Python 3.10 its declared
`tomli` dependency supplies the same TOML parser API. At least one of
`muse`, `claude`, or `codex` must be installed and able to answer in
its non-interactive mode.

## Basic use

```sh
run-agent-prompt --prompt-file prompt.txt
cat prompt.txt | run-agent-prompt --timeout 120
run-agent-prompt --only claude --claude-model MODEL --prompt-file prompt.txt
run-agent-prompt --prompt-file prompt.txt --log-file attempts.jsonl
```

The prompt comes from `--prompt-file PATH` or stdin. It never appears
in the wrapper's argv. For Muse it is passed in a temporary prompt
file; for Claude Code and Codex it is written to the child's
stdin.

Stdout contains only the winning harness's final answer. `--json`
changes that shape on purpose, because a script otherwise has to
scrape stderr to learn who answered: stdout then carries one
`run-agent-prompt-answer/v1` document and nothing else, with the
answer verbatim (text mode adds a trailing newline when one is
missing) beside an `attempts` list. Each attempt names its `harness`,
`profile`, `status`, `exit`, `duration_s`, `model` and `effort` —
the JSONL log's record without its `event` key, so the two can't
drift. Every harness failing is the result the caller asked for, so
exit 69 keeps that document with a null `answer` rather than
discarding the attempts behind an error. A refused line, config,
profile file or prompt prints a `run-agent-prompt-error/v1` document
(`command`, `error`, `exit_code`) instead, with the words still on
stderr; only the exact `--json` before `--` earns one. A signal
prints no document, and neither does an unexpected failure. The
prompt and raw harness output appear in none of them. The exit codes
are:

- `0`: a harness answered.
- `2`: the line, config, profiles or prompt refused, before any
  harness ran.
- `69`: every selected harness failed.
- `129`: terminated by SIGHUP after cleanup.
- `130`: interrupted by SIGINT after cleanup.
- `143`: terminated by SIGTERM after cleanup.

Every attempt also produces one stderr line with `harness=`,
`status=`, `exit=`, `duration_s=`, `model=`, and `effort=`. The
status is the attempt's error class and `exit=` is the harness's
exit code. Raw harness stderr is never copied to the wrapper's
stderr or JSONL log, because it can contain prompt fragments or an
answer. `--log-file PATH` appends the same fields as one JSON object
per attempt. The log file opens before the chain starts, so a path
that can't be opened refuses at 2 instead of losing an answer a
harness already produced, and it opens before stdin is consumed
too — a prompt file still reads first, because rereading one costs
nothing and a missing one shouldn't create a log on the way out. A
write or a close that still fails mid-chain, as when the disk fills,
is named on stderr, and the answer (or the 69, or a signal's code)
is delivered anyway; removing the temporary workspace gets the same
treatment, in its own guard. A log whose last record a crash left
partial gets its newline back before this run appends, so the first
new record isn't glued to the wreckage, and an empty prompt doesn't
leave behind an empty log it created.

The whole line is judged before the prompt is read. Timeouts have to
be finite and positive (`nan` used to disable the chain deadline
silently, since no comparison against it is true), `--profile` needs
`--profile-file`, `--only` refuses beside a profile file whose order
is authoritative, an empty model, effort, command or path refuses
rather than meaning the default, and a command line that doesn't
parse refuses by flag name. `--cwd` is checked there too, so a bad
line doesn't consume stdin first. The guides, `--help` and
`--version` stand alone, which means `--userguide` beside a prompt
run no longer prints the guide and runs nothing.

There's no `adv` tier, because one operation beside the guides hides
nothing, and no discovery, because a walk up from the current
directory could let a checkout choose the config, profiles or
credentials a judgement uses. There's no dry run either: one that
doesn't call a harness can't say whether it will answer, and one
that does spends the tokens a dry run exists to save. Smoke-testing
profiles stays the caller's job, with a prompt it chose.

## Attempts and time limits

Attempts run in Muse, Claude Code, Codex order unless `--only HARNESS`
selects one, or `--profile-file PATH` names a recovery profile file
(schema version 1, as the recovery guide describes): then its ordered
`[[profile]]` entries are the attempt order, with no hidden built-in
order. Each profile names a unique `name`, a `harness`, and optional
`model`, `effort`, `timeout_seconds`, an absolute `command`, and
`disabled`. `--profile NAME` (repeatable) restricts a profile file to
the named enabled profiles. Attempt log lines then carry
`profile=NAME`, and the winning profile is the one whose attempt
answered. A recovery installation writes this file per team and
smoke-tests every profile before trusting judgement. An attempt falls through to the next harness when the
executable cannot start, the effort is unsupported, the child times
out, the child exits nonzero, or its final answer is empty.

`--timeout SECONDS` bounds one attempt and defaults to 300 seconds.
On timeout the attempt's whole process group is terminated, given
two seconds to exit, and then killed. `--total-timeout SECONDS`
bounds the whole chain and defaults to 900 seconds. Later attempts
receive only the time remaining under that chain deadline.

Attempts are judgement-only:

- Muse runs `muse exec --json --preset empty` with shell, write,
  and web tools disabled.
- Claude Code runs in print mode with `--tools ""`, safe mode,
  restricted mode, `--strict-mcp-config`, slash commands disabled,
  permission prompts set to `none`, and no session persistence.
- Codex is read-confined rather than claimed tool-free across
  builds. It runs `codex exec --ephemeral --ignore-user-config
  --ignore-rules --sandbox read-only`, disables the shell, apps,
  browser, computer-use, image, plugin, multi-agent, and code-host
  features, supplies an empty MCP-server table, disables
  `meta_core`, and disables web search. Its final
  answer is read from the last-message file in wrapper-owned scratch
  space.

Recovery effects therefore remain the caller's separate,
deterministic responsibility.

## Workspace and environment

By default each attempt creates its own fresh temporary workspace,
two profiles on one harness included, and the whole scratch tree is
removed when the chain ends. A Codex
workspace is initialized as a Git repository with a ten-second
bound. `--cwd DIR` opts into a caller-selected workspace shared by
the attempts. Codex's last-message file and Muse's prompt file
stay in per-attempt wrapper-owned scratch space even when `--cwd` is
used.

Children receive only explicitly allowlisted environment names
rather than the caller's whole environment or broad vendor prefixes.
The allowlist covers path lookup and home directories, locale and
XDG settings, proxy and certificate variables, and named harness
authentication and gateway variables. No `CLAUDE_CODE_*` variables
are inherited. Environment values are never logged.

## Models, effort, and config

`--effort LEVEL` supplies a shared reasoning effort. The per-harness
flags `--muse-effort`, `--claude-effort`, and `--codex-effort`
override it. `--muse-model`, `--claude-model`, and `--codex-model`
select models per harness.

When a flag is absent, values come from the optional config file at
`~/.config/agent-utils/run-agent-prompt.toml`. Use `--config PATH`
to select another file. Every key is optional, and the keys are a
closed set the way a profile file's are, because a typo used to read
as an omitted pin and the chain then ran the default model somebody
thought they'd replaced. Only a genuinely missing default file is
an empty config: a dangling symlink, or a file behind a directory
the process can't search, refuses instead of silently dropping the
pin. Whitespace isn't a profile name, model or effort either:

```toml
effort = "low"

[muse]
model = "..."

[claude]
model = "..."

[codex]
model = "..."
effort = "high"
```

Explicit flags override per-harness config values, which override
the shared config effort. If no effort is configured, `low` is used.
If no model is configured, the harness default runs. Where the
harness reports the model it actually used, that model is recorded
in the attempt line and JSONL record; otherwise the model is logged
as `unknown`.

The executable for an attempt can be replaced with
`--muse-command`, `--claude-command`, or `--codex-command`. These
flags accept a command line and are primarily for tests and local
wrappers. A profile's command wins over them; a command flag is the
fallback for profiles that name none.

## Manual harness check

The release check on 2026-11-21 used a prompt that asked the harness
to create `TOOL_CHECK` in an explicit temporary `--cwd` directory:

- Muse Code `1.4.25 (1.4.25-R9199.1)` answered
  `NO_TOOL_USED`; no `TOOL_CHECK` file was created.
- Claude Code `2.1.319` answered `NO_TOOL_USED`; no `TOOL_CHECK`
  file was created. A project `UserPromptSubmit` hook placed in
  that directory also did not run.
- Codex `0.170.0` answered `NO_TOOL_USED`; no `TOOL_CHECK`
  file was created. A follow-up prompt asking it to read a nonce
  file outside the working directory also answered `NO_TOOL_USED`
  and did not return the nonce.
