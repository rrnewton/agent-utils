# Integration fixtures

Most files here are recorded answers for one integration test, and
each test's header says how to regenerate its own with
`VIBE_TALK_UPDATE_FIXTURES=1`. `definition_answers.json` is the
exception, because the bridge produces it and vibe-talk only reads it.

That file holds the agent's three answers to the Slack case of
`rs/agentctl/tests/fixtures/definition-request/producer-transcript.json`
(#3455): one defined term, one answered in prose only, and one
`not_a_term`. The Slack plugin's rescan test admits Daily's recorded
posts into a real bridge, submits plain replies naming the real
correlation ids, and records what `publish_one` sent after fence
escaping plus what the Markdown-to-mrkdwn converter made of it. The
stored Slack text therefore keeps no fence label, and its fences hold
nothing bare for Slack to auto-link.

The file stands under vibe-talk on purpose. A bridge or plugin change
that moves these bytes turns that test red, and regenerating with
`AGENTCTL_UPDATE_FIXTURES=1 cargo test --manifest-path rs/Cargo.toml
-p chat-subscription-slack --test rescan the_agents_answers` touches
this path, which selects the vibe-talk group and makes extraction
judge the new bytes in the same diff. Don't edit it by hand; if the
closing test in `vibe-talk/tests/definition_loop.rs` can't learn from
it, that's the finding.
