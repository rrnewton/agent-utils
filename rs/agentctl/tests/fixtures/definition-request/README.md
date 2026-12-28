# Definition-request fixtures

These files pin the `vibe-talk-definition-request/v1` wire from #3454
chat-system-sender-class, so the bridge that validates today and the
vibe-talk producer in #3455 definition-requests-weekly-thread can't
drift apart on canonical JSON, the hash, or the fence escaping that
keeps a provider from auto-linking inside a code block.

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
and the date. The bridge's prompt asks for that shape, and
extraction reads it back without a model.
