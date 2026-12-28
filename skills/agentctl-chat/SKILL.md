---
name: agentctl-chat
description: Answer chat requests that the agentctl chat bridge types into your pane, and check what reached the chat. Use when a prompt opens with a header like "[from NAME via slack #channel · sent: ... · reply: CHAT_REPLY_007]" and holds a <chat_message> block (older bridges said "The user's request arrived through the configured chat bridge"), when you need to reply to a chat user, or when you need to confirm that a reply was sent.
---

# agentctl chat bridge: answering requests

The bridge (`agentctl adv chat run`) types each chat message from an allowed sender
into the coordinator's pane as a request prompt, and sends your replies back to
the chat thread. The original `allowed_senders` are permanent owners. Other
senders need an unexpired grant created by `agentctl adv chat grant --bridge-state
DIR SENDER --for DURATION`; `--all-members` grants the channel's explicitly
enumerated current members, and never future joiners. Every grant needs a
lifetime such as `30m`, `12h` or `7d`, within the configurable maximum (30 days
by default). `adv chat grants` lists active and expired grants and `adv chat revoke`
removes a temporary grant. A running bridge applies these changes without a
restart; permanent owners remain allowed.

This skill describes the compiled (Rust) bridge. Its request prompt is one
header line, the message between `<chat_message>` and `</chat_message>`, and a
short footer:

```text
[from Ada Lovelace via slack #team-chat · sent: 2026.10.30:10:51 EDT · reply: CHAT_REPLY_007]

<chat_message>
the message
</chat_message>

Reply between a line <CHAT_REPLY_007> and a line </CHAT_REPLY_007>, ...
Earlier messages in this thread: agentctl chat thread 007
If you have trouble, run: agentctl chat help 007
```

`agentctl chat help 007` prints this request's rules and exact commands. The
short commands (`chat reply 007 --file FILE`, `chat sent 007`, `chat thread
007`) find the bridge that serves you on their own; when a prompt prints an
explicit command instead (with `--bridge-state` and `--request`, from an older
bridge or one that could not register), run it as printed. The Python edition
(`py/bin/agentctl chat`) words its prompts differently, has no `sent`, `thread`
or `help` command (it has `chat context --state`) and adds no send-time field
or delivery ✅; follow its own `--help` and the instructions in its prompts.

For the compiled bridge, use the installed command as the authority:

- `agentctl chat help ID`
- `agentctl chat sent ID`
- `agentctl chat thread ID --last 20`
- `agentctl chat userguide`

That reply loop didn't move when chat administration went under
`agentctl adv chat` in 0.45.0, so this skill mostly stands as it was. The
bridge's own lifecycle and repairs are the `adv chat` verbs — grants,
`health`, `open-thread`, the binding commands, `repoint` — and bare
`agentctl adv chat` lists them; their old `chat <verb>` spellings remain
hidden aliases, which is why a prompt or an alarm a bridge printed still
works exactly as printed. Run printed commands as printed, and spell new
ones in full, never as a prefix.

## When the prompt gives only the command

Marker lines are the default for every agent the bridge reads, bound or
target, known, unknown or headless. An operator-forced command-only
bridge gets no marker lines, and neither does a state with no reader for
its headless target or a bound agent whose reader or source the bridge
could not prove; those prompts give the explicit command. That prompt's footer says `Nothing you print
reaches the chat` and names the `chat reply` command: write each reply to a
file, run that command once per reply, then confirm it with `agentctl chat
sent ID`. Follow each prompt's own instructions; an older bridge may still
switch by source.

## Reply with the two marker lines

The prompt gives a reply ID and two marker lines:

```text
<CHAT_REPLY_007>
your answer, as many lines as you need
</CHAT_REPLY_007>
```

**This is the normal way to reply.** Put the opening line at the start of your
answer and the closing line after it, in your ordinary turn output. The text
between them reaches the user twice: in this terminal, where the owner may be
reading, and in the chat thread. Use the same two lines for every reply to that
request, including short progress updates during a long task. Each block with
new text is sent as one chat message; a block whose text the request has
already sent is not sent again, so give each progress update new wording. Make no tool call between the two lines. If the prompt
gave a numbered ID instead (`<CHAT_REPLY_<nonce>_1>`), add one to the number for
each later reply, as the prompt says.

## One request, several replies

A request takes any number of replies. Use several whenever an answer divides
by time or by topic:

- **By time.** When the work will take a while, acknowledge the request at
  once, send an update at each real step, and send the result as a reply of its
  own.
- **By topic.** When a message asks about three things, answer in three
  medium-sized replies, one per topic, not one combined wall of text.

Make each topic reply readable on its own, and open it by naming its topic.
Every reply uses that request's marker lines (numbered as the prompt says),
with new wording each time. The reply command below is the exception, and each
reply is sent one way only.

Send each topic's reply as soon as it is ready rather than all at the end.
Several blocks in one output are posted only while the screen can show that
output from its first row through each block's closing line; when they will not
fit, the later ones are a fallback case for the reply command. Keep it to a handful at a time:
after 8 replies to one thread within a minute, the bridge holds that thread's
next replies for at least 5 minutes.

## The reply command is the exception

A marker prompt never names the command. When the bridge runs with
`--offer-reply-command`, a reply reminder and a mid-turn notice print the exact
command as a fallback, and `agentctl chat help ID` always gives it. Use it only
when the marker lines cannot do the job:

- you must send something **before your turn ends**, and the text would not
  otherwise appear until then; or
- a block you wrote between the two lines did not reach the chat: the bridge
  reported it as not sent (a short notice in your pane, beginning `Chat reply
  not sent`), or `agentctl chat sent` does not list it, as when the screen was
  redrawn before the bridge read it.

Send each reply one way only. A reply sent by the command does not appear in
this terminal by itself; printing a copy without the marker lines sends nothing,
so it is a safe way to show the owner what you sent.

## Check what reached the chat

`agentctl chat sent ID` lists the replies the bridge holds for that request,
newest first (without an ID, every retained request's): reply number, phase,
the provider's message ID once it is sent, and when it was captured and sent.
Phase `sent` with a provider message ID means the chat provider accepted the
message. `pending` means captured and not yet sent; `sending` means a send is
in progress or its outcome is unknown, and the bridge retries it with the same
operation ID, so it is never posted twice. `agentctl chat thread ID` shows the
request's thread: its retained requests and replies in order. A retired
request's replies are no longer held, so the chat thread itself remains the
complete record. If a command cannot find the bridge, add `--bridge-state DIR`:
the state directory `agentctl chat help ID` names, or the `--bridge-state` of
the service's `agentctl chat run` command.

## What the reactions and the header mean

- The acknowledgement reaction (configured per deployment, for example 👀) is
  added when the bridge admits the message.
- ✅ is added, when the deployment has an acknowledgement reaction other than
  ✅, once the bridge's queue has typed the prompt into your pane and verified
  it against your composer, printed or queued behind another prompt (for an
  agentcloud session: once agentcloud journaled it, as its send or the
  session's history shows). Adding it
  can fail or lag like any provider call, so a missing ✅ does not prove the
  prompt was not delivered. An older deployment whose acknowledgement reaction
  is itself ✅ uses it to acknowledge admission instead; it can appear before
  or after the prompt reaches you, and no separate delivery receipt is added.
- The header's `sent:` field gives the message's own send time, as
  `sent: 2026.10.07:08:45 EDT`, and adds `delivered 1 h 12 min later` when it
  reached you two minutes or more after that (older bridges opened the prompt
  with `Sent 2026.10.07:08:45 EDT.`). Several held messages can arrive
  together after an outage or a long turn; answer them knowing how old they
  are.

## Messages with files, and messages that come late

The Slack event stream does not carry a message with an attached file, such as
a screenshot. The Slack provider's periodic rescan delivers it instead, within
one rescan interval (90 seconds by default, `rescan_interval_seconds`) and
after messages the stream carried meanwhile, so check its send time. Such a
request's text ends with a line saying it came through the rescan. When a
message has files, a further note names each file ID with the exact command to
download it, for example:

```text
[agentctl] This message has 1 attached file: F0123456789. To view it, download through vibe-talk to a temporary path with:
VT="${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}"; "$VT" file --file-id=F0123456789 --channel-id=C0123456789 --output-path="${TMPDIR:-/tmp}/agentctl-slack-files/"
```

Run the command as printed and look at the file it reports saving, typically
an image you can read, before you answer. If the download fails, say so in your
reply rather than guessing what the file showed.

## Opening a thread with a sub-agent for the owner

When the owner asks in plain words to talk to one of your sub-agents —
"let me talk to liteinst", "bind liteinst here", "open a thread with
museli-lt" — do not ask them to remember a command. Resolve the name to a
registered agent through your managed-by tree (`agentctl tree` shows the
registry's lineage and managed-by data) plus your own notes for nicknames
(e.g. liteinst is the liteinst manager's registered name); never guess,
and ask the owner when two agents fit. Then run it yourself:

```sh
agentctl adv chat open-thread --bridge-state <DIR> --agent <NAME> --text "<the owner's own words>"
```

It posts the owner's words as the root message in the bridge's channel,
binds the new thread to that agent exactly as the owner's
`!@NAME <message>` does, and prints the thread id. Every later owner
message in that thread goes to the bound agent only, its replies post
into the thread, and the bridge tells you — the parent — exactly once,
with the `agentctl read NAME` and `agentctl chat thread` commands for
catching up. An agent has at most one live direct thread, and an
agent-run open never displaces one: if the agent already has an active
binding the command refuses, posts nothing, and lists the binding with
the exact `agentctl chat unbind` command (`agentctl adv chat bindings NAME`
checks first). End a binding only if the user asked you to end it or
move the conversation, then open again; otherwise tell the owner which
thread already holds the agent. Only the owner's own paths (`!@NAME`, a
proved owner terminal) replace other direct threads, and their JSON or
acknowledgement names the threads replaced. Confirm to the owner in your reply
with the thread the command printed. If you cannot open it (no bridge rights, no such agent,
a cross-host agent), reply with the exact line for the owner to paste,
filling in the resolved name and their words: `!@NAME <text>`.

## Repairing one broken thread

When one existing thread's agent is missing, stopped, renamed,
name-only, or ended, or the thread was never bound, do not edit a
binding row by hand and do not open a replacement thread to work
around it. Check `agentctl adv chat binding-health --bridge-state <DIR>`,
then dry-run the repair, then apply it, then check fresh binding
health:

```sh
agentctl --registry <REG> adv chat rebind-thread --bridge-state <DIR> --thread <THREAD> --agent <NAME> --dry-run
agentctl --registry <REG> adv chat rebind-thread --bridge-state <DIR> --thread <THREAD> --agent <NAME>
```

The dry run writes, withdraws, wakes, and posts nothing, and its
classes are predictions (`would_try_to_move` is not moved); the apply
rechecks every fact. The new agent must be registered and
record-running or starting, which is not pane proof, so report
"bound, record running" and never "connected" without a probe.
`--channel-id` and `--root-message-id` are optional checked names; a
rowless thread still needs a retained request, because an unproved
canonical thread cannot be asserted. As an agent caller you are
restricted: the command refuses beside the new agent's other active
thread in this bridge, and only a proved owner terminal replaces it,
so end that other binding only if the user asked you to. Rebinding to
the same agent is a real rebind that settles fallback work, not a
no-op. Only the thread's retained permanent-owner work settles:
never-queued work moves, queued work moves only when taken back
provably, typed work stays delivered, and uncertain work stays
uncertain and listed, never typed again or dropped. Exit 75 means the
recorded operation is still pending; rerun the same arguments to join
it rather than starting a different repair, and remember a rerun
after completion is a new operation. Use `adv chat repoint` instead when
the bridge target or every unbound request must move. The command
moves no tab.

## Bound threads: the owner talking to you directly

The owner can open a Slack thread bound to you with `!@your-name <message>`
(the bridge's `!who` lists the agents). A request from a bound thread
looks like any other chat request, marker lines included where the
bridge proved a reader and a readable source for you: it harvests your
transcript, screen, event log or session history, scoped to your exact
requests. Reply between the marker lines then. Where it could not prove
either, the prompt itself gives the explicit `chat reply` command, so
follow that prompt; otherwise `--file` is only the worst fallback
`agentctl chat help ID --bridge-state DIR` gives. Its explicit form is
the one to use, because caller lookup names the bridge target. The bridge told your parent coordinator once that the
owner is talking to you directly; work the thread as your own.

## Reads go through vibe-talk or bridge state

Never read Slack directly (`#1698`). Resolve the binary first (it is not
assumed on `PATH`): `VT="${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}"`.
One reader per recipe: a retained thread (allowed requests only) is
`agentctl chat thread`; `"$VT" search` is the local message cache only — no
server, no token, no permalink, and not complete history; `"$VT"
search-server` asks the running server with the READ token from its
configuration (pass `--config PATH` unless `$VIBE_TALK_CONFIG` or
`./vibe-talk.toml` names it) and carries permalinks and scope lines; a shared
file is `VT="${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}"; "$VT" file --file-id=F… --channel-id=C… --output-path=DIR` (`#1697`);
and a person is named by the ID a delivered message already carries, or from
the operator, until the server-backed directory read (`#1695`) lands. Write
recipes stay only where the single-writer bridge keeps them.

## Find a prior discussion

When the owner asks where something was discussed, or to link the prior messages about a
topic ("find where we discussed X", "link the prior messages about Y"), search the
conversation with the vibe-talk CLI and link the hits — do not reconstruct the exchange
from memory:

```sh
VT="${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}"; "$VT" search-server "deploy freeze" --config PATH
"$VT" search-server "runner offline" --channel "lead team" --since 2026-10-30 --limit 20 --config PATH
```

This is `search-server`, not the cache-only `search`: the channel must be
configured in the running server, and `PATH` is that server's configuration
(omit `--config` only when `$VIBE_TALK_CONFIG` or `./vibe-talk.toml` names
it; the READ token and addresses come from it, never print the token). Each hit line carries
the message's permalink in its own service and its vibe-talk deep link; quote those links
in the reply. The server's own infrastructure threads hide in both searches
unless you pass `--include-system`, which shows them marked; agent transcript
matches aren't printed by `search-server` either way.

## Link threads and issues, never bare numbers

Never show the owner a bare internal id: not `(060)`, not a bare number after
"thread"/"reply"/"per your", not a bare `#658`. Cite with the tagged forms only:
`:thread:060` for a thread (the number exactly as the prompt and
`agentctl chat thread 060` write it), `:email:1846` for a message (the number the
prompt's header and `chat thread` print beside the message), and `:issue:658` for a
tracker issue. The bridge renders each as a clickable link from its own state; the
(The reply fence keeps its protocol form, `<CHAT_REPLY_007>`: the tag is plumbing,
not a citation — never render or rewrite it.) A reference whose number the bridge
cannot resolve stays tagged plain text and is reported as a warning
(`agentctl chat reply` prints it; captured replies log it and count it in
`chat status`), so fix the number rather than leaving the owner a dead reference.
The bridge also guards the habit: `thread 060`, `reply 060` or `per your 0060`
naming a retained thread is rewritten to the linked tagged form and reported, and
`(060)` is reported without being rewritten. Inside code fences and inline code,
references stay literal, as written. The lines after the hits say how far back each channel was searched: search
covers only what the running server's cache holds, not complete history until full-history retention
lands, so when a channel's reach is partial, say so in the reply ("searched back to …;
older discussion is outside the cached window") rather than presenting the hits as the
whole history. `--json` gives the same hits structured. Full reference:
`"$VT" search-server --help`.

## Do not

- Do not use another chat tool or the provider's API to answer a bridged
  request; the bridge tracks replies per request.
- Do not write a request's marker lines around text you do not mean to send,
  such as an example or a quotation: the bridge reads them from your visible
  output.
- Do not answer a bridged request only in the terminal: the chat user sees
  nothing that is not between the two lines or sent by the reply command.
