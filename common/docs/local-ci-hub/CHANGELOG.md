# local-ci-hub changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.3.4] - 2026-12-22

### Fixed

- The Python 3.10 separator split now applies only when `land` is the actual subcommand after the global options, and it keeps any command words before the separator, so `land run echo -- hi` still runs echo and `--config land health -- junk` still refuses the junk. Both editions carry 0.3.4, since 0.3.3 never reached the Rust copies.

## [0.3.3] - 2026-12-21

### Fixed

- `land run -- <command>` works on Python 3.10. The parser splits the landing command off before argparse sees it, since that interpreter refuses the separator itself where newer ones accept it.

## [0.3.2] - 2026-12-20

### Fixed

- The Python edition starts on Python 3.10 without its declared
  `tomli` dependency, so `--help`, `--version` and the user guide
  work in an environment that installed the distribution alone —
  exactly the environment the hosted wheel contract builds, and
  the one that died on a module-scope import (#2895
  hosted-recovery-gate). The TOML reader now loads where a file
  is actually read. The local-only defaults need no reader at
  all, a present config without one refuses as a config error
  naming the install that repairs it, and a host-limits or gate file keeps its old behaviour. A present
  defer or gate-slots file that can't be read now defers deletions
  in both editions, and the gate-slots fallback gets the same
  protection because nothing can prove it holds no defer keys.
  The sweep is stricter than scripts/gate.py here, since deletions
  deserve the stronger guard.

## [0.3.1] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).
## [0.3.0] - 2026-12-16

### Changed

- The transfer policy folds three review blockers before a caller
  exists (#3119 store-transfer-routes). **Breaking** for the unlanded
  0.2.0 Rust shape, which nothing consumed, so
  `store-transfer-manifest/v1` keeps its name.
  - `DirectLanFacts` now describes a pull: `sender_identity_pinned`,
    `receiver_identity_pinned`, `scoped_grant_available`,
    `max_object_bytes` and `receiver_can_dial_sender` replace
    `pinned_identity_enrolled` and `receiver_awake_and_reachable`, and
    `PinnedIdentityNotEnrolled` becomes `SenderIdentityNotPinned` and
    `ReceiverIdentityNotPinned`. The direct route judges both pins, the
    grant and `object-too-large` before the dial.
  - `Chunker::FastCdc` gains `profile: FastCdcProfile`, a closed list
    whose one entry is `fastcdc-2020-nc2-seed0`, beside its explicit
    sizes. Another revision, level or seed, a private name and a missing
    profile refuse; test vectors still belong to the chunking slice.
  - External approval is an opaque `approval_ref`, a domain-separated
    SHA-256 of the record the control plane holds, rather than free text
    a canonical manifest could carry anywhere. `approval: String`
    becomes `approval_ref: ApprovalRef`, `MAX_APPROVAL_CHARS` goes, and a
    refusal never echoes what it refused.
  Resolving a reference, proving the route claims at both ends and
  moving bytes still belong to later slices, and the CLI and Python
  surface don't move.

## [0.2.0] - 2026-12-16

### Added

- The Rust `transfer` module, which validates immutable content manifests
  and selects among an internal object store, a direct pull and private
  external staging with classification before availability (#3119
  store-transfer-routes). Internal-only content can't cross to an external
  route on a failure, approved content needs consent for the transfer in
  hand, and skipped refusals stay on the record. No connector, hasher or
  live route exists, and neither the CLI nor the Python surface moves.

## [0.1.1] - 2026-12-14

### Added

- Version prints its build commit (#3064 semver-enforcement).

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
