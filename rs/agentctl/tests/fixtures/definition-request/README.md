# Definition-request fixtures

These files pin the `vibe-talk-definition-request/v1` wire from #3454
chat-system-sender-class, so the bridge that validates today and the
vibe-talk producer in #3455 definition-requests-weekly-thread can't
drift apart on canonical JSON, the hash, or the fence escaping that
keeps a provider from auto-linking inside a code block. That escaping
is the relay's, dates and bullet glyphs included, so the valid excerpt
carries both beside a bare domain. Its dates wear the punctuation a
person writes — `2026-12-21: landed 2026-12-22, then noted
(2026-12-23) and **2026-12-24**.` — since the escaper scans a token
for linkable cores rather than stripping a named set of marks from its
ends, which is how a colon and bold used to leave a date bare. A bare
date alone wouldn't pin that rule in both crates. The ids are the
producer's own shape too: a `daily-glossary-<fingerprint>-<ms>-<n>`
stem serving as id and posting key alike, in the charset both sides
admit. No source crosses channels here, because admission refuses one
that does; a saved record from before that rule still reads.

`valid.json` and `hostile.json` hold readable envelopes.
The matching `.txt` files hold the exact provider posts, and a test
renders each envelope and compares the bytes. `slack-stripped.txt` is
the valid post after Slack strips the fence label and an older rescan
appends its note. The bridge must still admit that framing.

The hostile excerpt carries instructions, bang commands, an approval,
a forged sender header, reply markers, and a fence. It stays valid
evidence about a term, because that's the point: the prompt has to
quote it as data inside a definition request. `invalid-hash.txt`,
`unknown-key.txt`, and `oversize-terms.txt` pin three refusals.

`batch.json` is one day's four terms before the provider's cap gets a
say, and `batch-1.txt` and `batch-2.txt` are the exact posts the
producer's greedy split makes of them at 2,400 characters.
vibe-talk renders those bytes from the batch and the bridge admits
both posts, so the split can't drift into a shape admission refuses.
`response.txt` pins the other direction: prose a person can read,
with one `vibe-talk-definition-response/v1` fence beside it naming
the verdict, the definition, its site, its dependencies, the scope
and the date. It's the escaped wire form the bridge sends, not the
plain JSON the prompt asks the agent for: the href, the `moonbase.rs`
label with its bullet, and the bare date all travel as `\u` escapes,
so Slack finds nothing to auto-link or rewrite inside the block. The
bridge's prompt asks for that shape, and extraction reads it back
without a model.

`producer-transcript.json` is the recorded loop, and it's the file
that matters most here. The fixtures above pin rendering from both
sides, but nobody fed what Daily actually constructs through bridge
admission, so a tab inside a term and a day that overruns the daily
cap hid between two green suites. Vibe-talk's `definition_loop` test
runs real Daily passes — Slack at the defaults through the real
client against the loopback fake, Discord under a tight post cap
with a backlog — and holds this file exact against what the
providers received. The bridge admits the Slack days at its own
default cap of 16, which Daily's recorded budget has to match, and
the Discord days at their tight budget of 2. The Slack rescan doesn't
insert the transcript text as sent, either: it inserts each request
the way Slack stores it, fence label stripped, then carries it
through plugin classification into a real bridge. The Discord plugin
delivers one envelope verbatim from its native thread into bridge
admission too, and the answer to it goes back out through `publish_one`.

The file stands here, under `rs/agentctl/`, on purpose, but placement
alone doesn't do the whole job. This path on its own selects the
agentctl component and both plugins, and it doesn't select vibe-talk
at all, so a hand-edited fixture wouldn't run the side that generated
it. What closes the loop is the sequence: a producer change selects
vibe-talk and turns its freshness check red first, and regenerating
the transcript then touches this path, which adds admission and the
plugins to the same diff. The contract test in
`py/tests/test_validation_graph_contract.py` pins both halves of that
claim, including that the files exist. Rewrite the transcript with
`VIBE_TALK_UPDATE_FIXTURES=1 cargo test --test integration
definition_loop::` in vibe-talk, and read the diff before believing
it. The answers travel the mirror-image way, in
`vibe-talk/tests/fixtures/definition_answers.json`, with the same
limit in the other direction.
