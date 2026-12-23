---
title: 'podman-store-surfacing: farmd says whose Podman store it judged, because a harness session and a systemd unit don''t see the same one'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- farmd
created_at: 2026-12-23T04:13:22+00:00
updated_at: 2026-12-23T04:13:22+00:00
---

# Description

[galaxy-preview mu-shadow] A pinned image can be present, absent and
duplicated on one host at the same time, depending on who asks. farmd
prints the store path in `doctor` when the runtime answers, but it never
says where that store came from, so a reader can't tell a configured
store from a store the calling session quietly handed it.

The field case behind this wasn't a farmd verdict, and I don't want the
issue to claim it was. An agent checking pinned images by hand found the
digests only after unsetting `CONTAINERS_STORAGE_CONF` and
`CONTAINERS_CONF_OVERRIDE` for that check, and disk work on a neighbouring
host later recovered a duplicate Podman store. I re-checked the shape
without touching either store: the harness session has both variables set
to existing private config files, its storage config names its own
graphroot and runroot, the default rootless store directory also exists,
and `systemctl --user show-environment` carries no `CONTAINERS_` variable
at all. That's the whole mismatch. The session's private store is real
isolation, while a service the user manager starts inherits none of it
and sees the host's default rootless store instead.

Reading the code at `6e8c7e864d` shows farmd stepping into exactly that
gap. `Executor::pin_command_hooks` in `rs/farmd/src/executor.rs` replaces
`CONTAINERS_CONF_OVERRIDE` with farmd's own sealed pin, but it drops
`CONTAINERS_STORAGE_CONF` only where a profile configures `storage_root`.
An unrooted Podman profile therefore keeps whatever store config the
calling process inherited. `farmd doctor` in a harness session can call a
digest present in the private store where the worker unit won't find it,
or call it absent where the unit's default store holds it, and the
`storage=` path is the only clue. The HTCondor guide already explains
this in prose — "a systemd service ordinarily inherits neither shell
variable, so the pinned image has to be pulled into the store the service
sees" — but prose somebody has to remember at the moment a check goes red
is the folklore this issue replaces.

Three smaller surfaces lose the same fact. `image_inspection_within`
holds the runtime info and still reports only that the digest "is not in
the podman store", without naming the store. The doctor storage lines and
`farmd adv storage audit` group every unrooted profile as "the runtime's
resolved store" or "the runtime's own store", although an inherited
private store and the default store call for different repairs. Finally,
`image_probe_key` says a readiness record can't vouch for a different
store, but its hash covers `storage_root` as an empty string where none
is configured, so two environments pointing at different stores produce
the same key. The pool path is currently safe because the launcher strips
every inherited `CONTAINERS_` variable before it probes, for precisely
this reason, and that comment in `rs/farmd/src/cli.rs` is the clearest
statement that the unrooted doctor and worker paths owe an answer of
their own.

I surveyed the number rather than inheriting it. Across 2,025 refs no
branch or commit mentions `podman-store`, issue files in reachable
history stop at 3371, and the only newer numbers in 518 worktrees are
3372 through 3374, held uncommitted by the Eden teardown lane that goes
first tonight.

# Design

- One classification, read from what farmd will actually pass to Podman.
  A profile's store source is `storage_root` where one is configured,
  `inherited CONTAINERS_STORAGE_CONF` where an unrooted profile keeps a
  non-empty value, and the runtime's default otherwise. The resolved
  graphroot from `podman info` stays the authority for which store
  answered, since farmd shouldn't parse or merge Podman's storage config
  itself. `CONTAINERS_CONF_OVERRIDE` doesn't enter the classification at
  all, because farmd's pin replaces it, and naming it would send the
  reader after a variable that changed nothing.
- Doctor says it beside the path, before it needs the runtime's help.
  Each Podman profile report carries the source even where `info` fails,
  and the healthy line keeps the resolved `storage=` graphroot next to it.
  An inherited store earns a named finding, `podman-store-inherited`,
  saying that this process inherited the store config and a systemd unit
  ordinarily won't, with the repairs that make the two agree: configure
  `storage_root`, put the variable in the unit's own environment, or load
  the digest into the store the unit sees. The finding doesn't make doctor
  unhealthy on its own, because an operator may have set the variable on
  purpose and a warm image in a chosen store isn't a failure. It's a
  finding in the same sense as `storage-available-under-worst-case`.
- The refusal names the store it judged. `image-absent` includes the
  resolved storage path and its source, both of which the probe already
  holds, so a job log or a doctor report tells the operator where the
  digest isn't rather than leaving "the podman store" to mean whichever
  store the reader happens to have. The closed readiness code doesn't
  change, and the path stays in local logs where the full error already
  lives.
- The storage lines split the unrooted profiles by source. Doctor's
  storage report and the storage audit distinguish an inherited store
  config from the runtime default, without reading, walking or pricing
  either store and without a filesystem read for a path nobody configured.
  One grouping still feeds both surfaces, so they can't disagree about
  how many stores a config names, and Docker and `oci-runner` keep their
  current lines. The inherited config's path may appear in these local
  operator reports, which already print the resolved graphroot, but no
  local path enters readiness records, advertisements, health or the
  dashboard.
- The probe key covers the store it claims to cover. The key moves to a
  new version and hashes the source discriminant beside the configured
  root or the inherited variable's value, which keeps the value itself out
  of anything republished. A readiness record written under another
  environment then reads as `readiness-key-mismatch` instead of vouching
  for a store it never probed, and profiles still share a probe where
  their runtime, store and digest genuinely match. Editing the contents
  of a storage config in place isn't covered, deliberately: that's the
  same class as removing the image, the verdict window bounds it, the
  fresh preflight catches it, and hashing a file Podman owns would buy a
  race along with the coverage.

What this doesn't do matters as much. farmd won't unset the variable, pull
or copy images between stores, delete a duplicate store, or refuse an
inherited store, because the private store is legitimate isolation and the
operator owns the choice. The HTCondor launcher keeps stripping
`CONTAINERS_*`, since its wrapper runs in an environment the launcher
already knows. Nothing here asks agentctl to dump a session's environment
either; farmd is the tool that judges images, so farmd is where the answer
belongs.

The implementation wants a pure seam for the classification, taking the
configured root and the variable's value, because process environment is
shared by every test in a binary and a test that mutates it would race its
neighbours. The fake-CLI cases then cover the lines, and one case should
pin that `CONTAINERS_CONF_OVERRIDE` alone doesn't change the source. I
haven't probed what Podman does with an empty `CONTAINERS_STORAGE_CONF`,
so the lane should settle that against the runtime's behaviour rather
than assuming my non-empty reading is right, and say which way it went.

# Acceptance Criteria

- [ ] Doctor names each Podman profile's store source beside the resolved
      graphroot, including where `info` fails, and an inherited store
      earns `podman-store-inherited` with the repairs that make a session
      and a unit agree, without making doctor unhealthy by itself.
- [ ] `image-absent` names the resolved store and its source, while the
      closed readiness code and every republished surface stay free of
      local paths.
- [ ] Doctor's storage lines and the storage audit distinguish inherited
      from default unrooted stores, reading and walking neither, with
      Docker and `oci-runner` lines unchanged.
- [ ] The image probe key separates configured, inherited and default
      stores, so a readiness record from another environment reads as a
      key mismatch and genuinely shared stores still share one probe.
- [ ] Tests cover the three sources through a pure seam, the override
      variable changing nothing, and the empty-variable case as the
      runtime actually behaves; the farmd user guide and doctor help say
      what the lines mean.
