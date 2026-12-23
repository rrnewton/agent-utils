# run-agent-prompt

Run one judgement-only prompt through the first agent harness that
answers (`muse`, then `claude`, then `codex`) and print only its
final answer. Muse and Claude Code attempts are tool-free; Codex
attempts are read-confined with their shell and MCP surfaces
disabled. Each attempt runs in its own fresh temporary workspace by
default and has its own timeout. The whole fallback chain also has a
deadline.

Install from the package index:

```sh
python3 -m pip install run-agent-prompt
```

Python 3.10 or newer and at least one installed harness are required.

```sh
run-agent-prompt --prompt-file prompt.txt
cat prompt.txt | run-agent-prompt --only claude
```

Stdout contains only the winning answer, unless `--json` asks for
one `run-agent-prompt-answer/v1` document carrying that answer beside
every attempt. Exit 0 means a harness answered, 69 means every
harness failed, and 2 means the line, config, profiles or prompt
refused before any harness ran. Attempt results are logged to stderr
without prompt or answer text.

Run `run-agent-prompt quickstart`, `run-agent-prompt --userguide`, or
`run-agent-prompt --help` for the operator contract.
