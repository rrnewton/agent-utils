---
title: 'lease-token-error-redaction: a donor route error never carries the live lease token'
status: open
priority: 1
issue_type: bug
assignee: mu-tokenapply
labels:
- merge-queue
- security
created_at: 2026-12-17T20:55:17Z
updated_at: 2026-12-17T20:55:17Z
---

# Description

[galaxy mu-tokenapply] A token audit found one real credential leak in the
merge-queue donor. The guide promised the lease token never appears in logs,
because it travels on stdin rather than in arguments, but two error paths in
`rs/merge-queue/src/donor.rs` quoted the queue's answer back to the caller,
and the caller logs those errors. A claim's answer carries the live lease
token — that's what the donor asked for — so an answer the donor couldn't
read put a working credential in its log.

`Route::parse_reply` named the last line of an answer with no JSON it could
parse. Version skew on the job's shape or a line cut in transit leaves
exactly that answer, and the lease inside it is live either way.
`Route::call` built the same hazard on a nonzero exit, since it showed the
last three lines of stdout and stderr, and a claim printed before the route
failed sits in that tail. The queue's own errors don't echo a token, and
`donor status` already strips it. The exposure was the donor quoting output
it had no reason to trust.

# Design

One helper decides what an error may show. `Route::error_line` omits any
line holding JSON, whole, with only its byte count left behind, rather
than scrubbing key by key — a scrubber has to know every field a future
reply might carry, while omission doesn't. A request the route echoed
whole goes the same way.

A cold review of the first version showed that syntax alone wasn't the
credential, and its probe leaked the whole token six ways. A fragment
cut from a reply can hold the token with no brace or readable key beside
it: the value alone on its line, a wrapped continuation, or a key the
encoder escaped. A route can also echo the bare token in plain words,
or echo only a fragment of a report's JSON body, which matching the
whole request can't see. So the helper also withholds the credential's
own shape, wherever it sits:

- A lease token is 256 bits of hex, so any hex run at least 64
  characters long is treated as one and replaced by its length. Case
  doesn't matter, and no surrounding syntax has to survive.
- Tokens this donor itself sent are known exactly, whether the token
  travelled bare on stdin (renew, admit, bundle, release) or inside a
  report's JSON. Any substantial piece cut from one of those is
  withheld too, so a wrapped echo can't return the secret in halves.

Plain noise and remote errors stay readable, which matters, because the
tail exists so an operator sees the remote's own error instead of a
local banner. The remote's quoted schemas, its job ids and its
40-character commits all survive. The costs land on the other side: a
plain error that happens to contain a brace reads as `<JSON omitted,
N bytes>`, and a SHA-256-length object name is withheld because it is
exactly as long as the secret. I'd rather lose those than guess which
braces, or which 64 characters, are safe. One residual is worth naming:
a claim token this donor never sent, cut mid-string across several
plain lines with no JSON around any piece, isn't recognised piece by
piece. The queue prints one compact line and a cut in transit truncates
it rather than wrapping it, so the realistic shapes all carry either
the syntax or a whole token on one line.

# Acceptance Criteria

- An unreadable claim puts no token in the parse error: a job shape this
  donor can't read, a cut line behind a banner, and a token field alone
  on its line all read as JSON omitted.
- Syntax-free shapes don't leak either. The token's value alone, a
  wrapped continuation, an escaped key, the bare token and the token
  in plain words, in either case, all reach the error only as hex
  omitted.
- The nonzero-exit tails take the same care, so a claim on stdout
  before the failure, a route echoing the bare token to stderr, and a
  route echoing only a fragment of a report's body all stay out of the
  error. Either half of a wrapped echo of a sent token goes too.
- Plain output still shows. The leading-noise test asserts the last
  noise line in its error, the route-error test still finds the remote
  error and the local stderr with the banner dropped, and the token
  test pins a quoted schema, a job id and a 40-character commit as
  readable, with only secret-length hex withheld.
- The merge-queue guide says what a route error withholds, instead of
  promising the token never reaches a log without saying why.

# Notes

The fix and its tests are written, and this issue stays open because the
tests haven't run yet. Disk pressure held every heavy check while the patch
was applied, so no Cargo command ran beside it; what ran was reading,
formatting, the light repository checks the commit names, and a
standalone compile of the redaction helper alone against the cold
review's cases, which isn't a substitute for the crate's tests.
Integration owes the merge-queue unit tests — the new
`an_unreadable_claim_never_puts_its_lease_token_in_the_error` first, beside
`a_reply_with_leading_noise_still_parses` and
`a_route_error_shows_the_remote_stdout_tail_not_the_local_banner` — then
clippy and the path-selected gate before anyone calls this closed. No live
queue, donor or log was read to find or check any of it, and the test token
is a made-up hex string.
