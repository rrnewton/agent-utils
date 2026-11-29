---
title: 'chat-history-config-space: agentctl chat history fails for every request with "saved config space must be a string" on a current bridge, because it reads a config.space field the bridge configuration no longer has'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- chat
created_at: 2026-11-28T06:07:00-05:00
updated_at: 2026-11-29T00:20:00-05:00
---

# Description

The consumer's coordinator reported on 2026-11-28 (about 5:45 AM ET) that

    agentctl chat history --bridge-state <bridge state dir> <REPLY_ID>

fails on its Slack bridge for EVERY request, including one the bridge still holds, with:

    saved config space must be a string

The bridge ran the services build 4a26c00c (after a services turnover).

The message comes from `read_reply_history` in `rs/agentctl/src/chat_history.rs`, which starts with:

    let space = bridge.get("config").and_then(|config| config.get("space")).and_then(Value::as_str)
        .ok_or_else(|| invalid("saved config space must be a string"))?

and later checks each reply item against that `space` (`validate_reply_item`). The bridge configuration the Rust chat runtime saves (`BridgeConfiguration` in `rs/agentctl/src/chat_runtime.rs`) has no `space` field: it names its provider channels in `channel_ids`. A read-only look at another current Slack bridge's `bridge.json` shows the same: `config` has `channel_ids` and no `space`. The only test of the reader, `history_reads_python_format_state`, feeds it `{"config": {"space": "spaces/test"}}`, the older single-space format. So `chat history` probably fails on every bridge created or saved by the current runtime, not only the consumer's. That last point is a reading of the code, not yet shown by a test against a runtime-written state.

`read_context` in `rs/agentctl/src/chat_context.rs` (behind `chat context`) reads the same `config.space` with `get_text(&config, "space", ...)`, so it likely fails the same way. Not confirmed.

# Design

- Take the request's channel from the request record itself (its message names the channel), and check reply items against that, instead of a bridge-wide `config.space`. Keep accepting the old single-space format for states that still have it.
- Apply the same change to `chat context` if it has the same dependence.
- Add a test that runs `chat history` (and `chat context`) against a bridge state written by the current runtime (Slack-shaped `channel_ids`, several channels), through the CLI, not only the reader function.

# Acceptance Criteria

- `chat history <reply id>` prints the retained replies for a held request on a bridge whose saved configuration has `channel_ids` and no `space`.
- The old single-space state format still reads.
- A test through the CLI covers a runtime-written state; the existing Python-format test stays.
- `chat context` is checked for the same fault, and fixed or shown unaffected.

# Notes

Reported 2026-11-28 by the consumer's coordinator, relayed through the consumer's lead; acknowledged by the lead coordinator as three issues, #2454-#2456, to be staffed after the maintenance window. Related: #2455 (chat thread / chat sent after a request retires), #2456 (closure notice ids unknown to the bridge), #2338 (reply windows and retirement).

- Not known: whether the consumer's bridge state was first created by an older edition. The fix should not depend on it.
