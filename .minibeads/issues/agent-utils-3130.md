---
title: 'account-presence: registered machines know each other, workers prove a key'
status: open
priority: 2
issue_type: feature
labels:
- farmd
- agent-teams
created_at: 2026-12-16T19:45:00Z
updated_at: 2026-12-16T20:33:40Z
---

# Description

[galaxy_preview_int] Presence ties to the user account, and a farm worker
proves a key it generated itself rather than holding a bearer token. The
plan is `ai_docs/plans/2026-12-16-account-presence-worker-keys.md`, and
it carries the owner's four settlements together: warm cargo and Kache
earn the same CI credit with their assumptions in the receipt, HTCondor
is a trusted scheduler in containers whose two worker tiers differ only
by data sensitivity, dagrun inputs and outputs with their sizes are core
with this repository's validation graph first, and registered machines
are named, mutually aware, and reachable with no disclosure tiers while
the job server holds the global view dispatch needs.

Registration is the one ceremony, and main now carries a self-service portal under rs/farmd/portal, so farmd builds an adapter to it rather than a rival.
The user names a machine, chooses its data tier, and uploads the worker's
Ed25519 public SSH key; the machine proves possession before the key can do
anything, and tiers arrive as signed registration facts rather than caller
claims. External registration uses Cloudflare identity and email, internal
registration trusts only the identity proxy's authenticated header with an
allowlist of unix usernames, and a form field never becomes an identity on
either surface. Both produce the same records below the adapter, and a
multi-user pool keeps container isolation, per-account quotas, and
per-account caches while classification still runs before any transfer.
Restricted SSH gets one forced command per registration from the registry, other transports get
a signed challenge binding both nonces and the request hashes, and the
pinned server key doesn't move. SSH durability still gets measured, and a
daemon only earns itself if restricted keys can't survive ordinary life.

# Design

## This slice

The typed registration contract in `rs/farmd/src/registration.rs`, pure and
unwired like the manifest module: strict OpenSSH Ed25519 parsing that never
echoes its input, OpenSSH fingerprints, the two identity surfaces,
pending and active and superseded
and revoked key history with rotation and revocation transitions, and
registry-wide uniqueness for machines and fingerprints with names unique
inside an account. Farmd's server state was the clean boundary, since token
records, `safe_id`, and the Ed25519 dependency already live there.

# Acceptance Criteria

- [x] `ssh-keygen` public keys parse to their OpenSSH fingerprints, while
  options, certificates, other algorithms, two lines, a pasted private key,
  truncation, and non-canonical base64 all refuse without echoing the input.
- [x] A pending key takes no work, rotation keeps the machine and never
  strands it between keys, revocation drops active and pending keys and
  tombstones their fingerprints, and a revoked key can't return under
  another machine or account.
- [x] The identity constructors admit only a verified email or an
  allowlisted username from the injected header, and an empty allowlist
  admits nobody.
- [ ] The adapter imports signed registration facts into server state,
  with revisions, tombstones, and proof of possession. The integration
  points — account key, machine record, tier vocabulary, signature
  encoding, revocation, and machine proof — are agreed with the page's
  team, and no registration page lands here.
- [ ] Worker verbs authenticate by challenge or by the forced-command SSH
  endpoint, and the worker bearer token leaves in a named wire break.
- [ ] The account roster rides the authenticated hub pull, and dispatch
  takes tier from the registration with classification before warmth.
- [ ] The restricted-key durability soak runs against a pass bar written
  down first, and a daemon is built only for the failure classes it fixes.

# Notes

The contract slice is done and the cold review's one hole is closed in
farmd 0.24.2: validation judges the key-history shape, not just the live
counts, so terminal keys come first, then at most an active key, then at
most a pending one. A revoked key after an active one no longer passes
and takes work. The wiring checkboxes above are what remains, and the
record shouldn't be read as complete when they start — the adapter owns
revisions, deregistration tombstones, and tier changes, and it must make
a signed registration fact the only way into a record rather than leaving
plain account and tier values beside the checked identity constructors.

Assembly has one named hazard. A 63-line registration sketch on another
branch creates the same `rs/farmd/src/registration.rs` with a different
tier vocabulary. Whoever assembles that branch should drop the sketch
rather than merge the two files, because two tier enums is exactly what
the plan says not to build.
