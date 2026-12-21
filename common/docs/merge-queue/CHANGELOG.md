# merge-queue changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.2.1] - 2026-12-17

### Fixed

- A donor route error never carries the live lease token. An answer the donor can't parse and the stdout and stderr tails of a failed route omit any line holding JSON or a request the route echoed, and they withhold any hex as long as the token itself — a fragment cut from a reply, the bare token, a piece of a report echoed back — leaving only counts. Plain noise and remote errors still show, job ids and 40-character commits included (#3170 lease-token-error-redaction).

## [0.2.0] - 2026-12-16

### Changed

- The binary's revision now comes from the hash-bound stamp beside it, or from a commit a deliberate build named, instead of from a build script that watched HEAD (#3199 head-provenance-stamping). Build donors with `python3 scripts/build_stamped.py merge-queue` and copy the `.provenance` stamp with the binary; an unstamped binary still refuses to donate, and the dirty flag now counts every path dependency.

## [0.1.4] - 2026-12-15

### Fixed

- Receipt failure lines are deduplicated inside their flat first-40-unique
  and 8 KiB bound, so repeated teardown lines don't crowd out distinct
  causes; receipts without the field still parse empty and fall back to the
  tail (#1066 merge-queue-early-red-receipt-cause).

## [0.1.3] - 2026-12-15

### Fixed

- Donor log tails start on a line boundary and failure lines include
  `AssertionError` (#1066 merge-queue-early-red-receipt-cause).

## [0.1.2] - 2026-12-14

### Changed

- Catch-up bump (#3064 semver-enforcement).

## [0.1.1] - 2026-12-13

### Fixed

- A bad results row now outranks an early-red verdict instead of being
  dropped by it, and present-but-non-UTF-8 or unreadable results are
  refused as host-scope could-not-run rather than ignored (an absent
  file is still absent; the valid prefix of non-UTF-8 results is kept).
  Bad-row details no longer embed the raw row, outcome, or test id, so
  marker-like text cannot be reclassified as pacing, quarantine, or a
  stale base. A donor sends the refusal on the existing
  `merge-queue-receipt/v1` receipt instead of declining without one: the
  queue records the parsed rows and counts the refusal toward the
  could-not-run bound despite probe-pass, pacing, quarantine, and flap
  markers. Partial fix; #929 merge-queue-unparseable-result-row stays
  open for its diagnosis edges and causal early/donor tests.

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
