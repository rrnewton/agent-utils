---
title: 'podman-store-surfacing: farmd says whose Podman store it judged, because a harness session and a systemd unit don''t see the same one'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- farmd
created_at: 2026-12-23T04:13:22+00:00
updated_at: 2026-12-23T10:38:51+00:00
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
graphroot and runroot, and `systemctl --user show-environment` carries no
`CONTAINERS_` variable at all. My first filing also leaned on a
conventional rootless store directory existing, and that was the weak leg,
because a directory's existence doesn't say which store a service
resolves.

A live check on a second host has since measured both contexts instead of
inferring them, and a follow-up read settled the mechanism. For the same
user on the same host, Podman in the agent shell resolved a per-session
sandbox store under the user's data directory, while a bare transient
user unit resolved the host's real store on a dedicated mount outside the
home directory. So the bare unit's store wasn't the runtime's built-in
rootless default at all: the `graphroot` in a settled `storage.conf` named
it, and nothing in the shell said where. The containers config directory
happened to be a symlink, but the symlink only carried that file; it
didn't redirect the store itself. Neither the user manager nor the bare
unit carried any `CONTAINERS_` variable, so no such manager or unit
environment entry chose the path either. The agent shell carried both
`CONTAINERS_STORAGE_CONF` and `CONTAINERS_CONF_OVERRIDE`, and its session
config beat the settled file for a sandbox store. The session's private
store is still real isolation, while a bare unit the user manager starts
inherits none of it.

The limits of that read matter as much as its answer. It was a bare-unit
read, so it proves the manager's context rather than any named worker
unit, which might add an environment of its own. Nothing was removed to
test a counterfactual either: no removal of the session variables, the
settled file or its symlink was tried, so the read doesn't say what such a
removal would resolve.

That makes shell readings misleading by default, in either direction. An
ambient `podman info`, `podman images` or `podman ps` in an agent shell
describes the sandbox, so a digest it shows can be missing from the store
a unit resolves and a digest it misses can be warm there. Unsetting the
two variables would at best be a diagnostic rather than a reproduction,
since removal is untested and unsetting doesn't by itself recreate the
user manager's environment or lift the sandbox around the shell. The
check that speaks for a service runs in the service's context, with the
service's own environment where it has one.

Reading the code at `6e8c7e864d` shows farmd stepping into exactly that
gap. `Executor::pin_command_hooks` in `rs/farmd/src/executor.rs` replaces
`CONTAINERS_CONF_OVERRIDE` with farmd's own sealed pin, but it drops
`CONTAINERS_STORAGE_CONF` only where a profile configures `storage_root`.
An unrooted Podman profile therefore keeps whatever store config the
calling process inherited. `farmd doctor` in a harness session can call a
digest present in the private store where the worker unit won't find it,
or call it absent where the store the unit resolves holds it, and the
`storage=` path is the only clue. The HTCondor guide already knew part of
this, but it told the reader to replicate the unit's environment "while
keeping `CONTAINERS_STORAGE_CONF`", which is exactly the wrong move where
that variable names a sandbox session's store; this branch corrects that
sentence. Prose somebody has to remember at the moment a check goes red is
still the folklore this issue replaces.

Three smaller surfaces lose the same fact. `image_inspection_within`
holds the runtime info and still reports only that the digest "is not in
the podman store", without naming the store. The doctor storage lines and
`farmd adv storage audit` group every unrooted profile as "the runtime's
resolved store" or "the runtime's own store", although an inherited
private store and one the runtime resolved on its own call for different
repairs. Finally, `image_probe_key` says a readiness record can't vouch
for a different store, but its hash covers `storage_root` as an empty
string where none is configured, so an inherited store and a
runtime-resolved one produce the same key. The pool path is consistent
with itself because the launcher strips every inherited `CONTAINERS_`
variable before it probes and the wrapper runs in the launcher's own
context, which is a narrower claim than saying the stripping recreates a
service's context. That comment in `rs/farmd/src/cli.rs` is still the
clearest statement that the unrooted doctor and worker paths owe an
answer of their own.

I surveyed the number rather than inheriting it. Across 2,025 refs no
branch or commit mentions `podman-store`, issue files in reachable
history stop at 3371, and the only newer numbers in 518 worktrees are
3372 through 3374, held uncommitted by the Eden teardown lane that goes
first tonight.

# Design

- One classification, read from what farmd will actually pass to Podman.
  A profile's store source is `storage_root` where one is configured,
  `inherited CONTAINERS_STORAGE_CONF` where an unrooted profile keeps a
  non-empty value, and runtime-resolved otherwise, meaning neither farmd
  nor the calling process overrode it. That third label deliberately
  isn't "the default": a settled `storage.conf` can name a `graphroot` on
  a dedicated mount, so no line may call it the rootless default or predict
  it from the home or data directory. Runtime-resolved therefore covers
  settled storage config and a built-in default alike, and farmd shouldn't
  split it by how a config file was delivered — a symlinked config
  directory that only carries `storage.conf` isn't another store source.
  The resolved graphroot from `podman info` stays the authority for which
  store answered, since farmd shouldn't parse or merge Podman's storage
  config itself. `CONTAINERS_CONF_OVERRIDE` doesn't enter the
  classification at all, even where a sandbox shell carries it beside the
  storage variable, because farmd's pin replaces it and naming it would
  send the reader after a variable that changed nothing in farmd's call.
- Doctor says it beside the path, before it needs the runtime's help.
  Each Podman profile report carries the source even where `info` fails,
  and the healthy line keeps the resolved `storage=` graphroot next to it.
  An inherited store earns a named finding, `podman-store-inherited`,
  saying that this process inherited the store config, that a systemd
  unit ordinarily won't, and that the verdict therefore covers this
  process context alone. Its repairs have to be safe to follow literally.
  Configuring `storage_root` makes both contexts name the same store, and
  otherwise the operator loads and re-checks the digest in the unit's
  context — a transient user unit carrying the worker unit's own
  environment, since a bare transient proves only the manager's context.
  The finding shouldn't present removing the session variables as an
  equivalent check, because that removal wasn't tested and a shell without
  them still isn't the unit. Copying the inherited variable into the unit
  belongs there only where the operator chose a stable config file.
  farmd can't tell that case from a sandbox session's per-session config,
  so the finding must say never to copy a session's config into a unit rather than suggesting the
  variable as a repair in its own right: that would point a service at an
  ephemeral private store and undo the isolation. The finding doesn't
  make doctor unhealthy on its own, because an operator may have set the
  variable on purpose and a warm image in a chosen store isn't a failure.
  It's a finding in the same sense as `storage-available-under-worst-case`.
- The refusal names the store it judged. `image-absent` includes the
  resolved storage path and its source, both of which the probe already
  holds, so a job log or a doctor report tells the operator where the
  digest isn't rather than leaving "the podman store" to mean whichever
  store the reader happens to have. The closed readiness code doesn't
  change, and the path stays in local logs where the full error already
  lives.
- The storage lines split the unrooted profiles by source. Doctor's
  storage report and the storage audit distinguish an inherited store
  config from a runtime-resolved store, without reading, walking or pricing
  either store and without a filesystem read for a path nobody configured.
  One grouping still feeds both surfaces, so they can't disagree about
  how many stores a config names, and Docker and `oci-runner` keep their
  current lines. The inherited config's path may appear in these local
  operator reports, which already print the resolved graphroot, but no
  local path enters readiness records, advertisements, health or the
  dashboard.
- The probe key covers the store source, which is as far as a cheap key
  can honestly go. The key moves to a new version and hashes the source
  discriminant beside the configured root or the inherited variable's
  value, which keeps the value itself out of anything republished. A
  readiness record written under a different source then reads as
  `readiness-key-mismatch` instead of vouching for a store it never
  probed, and profiles still share a probe where their runtime, source
  and digest genuinely match. Two contexts with no override that resolve
  different stores still share a key, because `profile_readiness`
  recomputes it in `rs/farmd/src/pool.rs` without calling the runtime, so
  the observed graphroot can't ride in it without a new record field and
  a runtime call where the file exists to avoid one. The implementation
  should state that limit rather than inherit the current comment's
  promise, and revisit it only with an observed-store field judged as
  such. Editing the contents
  of a storage config in place isn't covered, deliberately: that's the
  same class as removing the image, the verdict window bounds it, the
  fresh preflight catches it, and hashing a file Podman owns would buy a
  race along with the coverage.

What this doesn't do matters as much. farmd won't unset the variable, pull
or copy images between stores, delete a duplicate store, refuse an
inherited store, or spawn a transient unit to judge one on a service's
behalf, because the private store is legitimate isolation and the
operator owns the choice. Doctor reports the context it ran in, and an
operator who wants the service's answer runs it there. The HTCondor
launcher keeps stripping `CONTAINERS_*`, since its wrapper runs in an
environment the launcher already knows. Nothing here asks agentctl to dump
a session's environment either; farmd is the tool that judges images, so
farmd is where the answer belongs.

The implementation wants a pure seam for the classification, taking the
configured root and the variable's value, because process environment is
shared by every test in a binary and a test that mutates it would race its
neighbours. Those two inputs are also the whole seam, so a settled
`storage.conf`, a symlinked config directory and a built-in default can't
turn into separate sources by accident. The fake-CLI cases then cover the
lines, and one case should pin that `CONTAINERS_CONF_OVERRIDE` alone
doesn't change the source. Another should give the no-override case a
graphroot on a mount outside the home directory, since that's what the
bare unit resolved and the lines must neither call it a default nor
predict it; the inherited case should pin the finding's warning against
copying a session config into a unit, along with its refusal to offer
variable removal as the unit's check. I haven't probed what Podman does
with an empty `CONTAINERS_STORAGE_CONF`, so the lane should settle that
against the runtime's behaviour rather than assuming my non-empty reading is right, and say which way it went.

# Acceptance Criteria

- [ ] Doctor names each Podman profile's store source beside the resolved
      graphroot, including where `info` fails, and never calls the
      no-override store a default or predicts its path. An inherited
      store earns `podman-store-inherited`, saying the verdict covers this
      context alone and pointing at a transient unit with the worker
      unit's environment, without offering removal of the session
      variables as an equivalent check, suggesting that a session's config
      move into a unit, or making doctor unhealthy by itself.
- [ ] `image-absent` names the resolved store and its source, while the
      closed readiness code and every republished surface stay free of
      local paths.
- [ ] Doctor's storage lines and the storage audit distinguish inherited
      from runtime-resolved unrooted stores, reading and walking neither,
      with Docker and `oci-runner` lines unchanged.
- [ ] The image probe key separates configured, inherited and
      runtime-resolved sources, so a readiness record from a different
      source reads as a key mismatch and profiles that share a source
      still share one probe. The code states the limit for two
      no-override contexts that resolve different stores.
- [ ] Tests cover the three sources through a pure seam, a
      runtime-resolved graphroot outside the home directory, the override
      variable changing nothing, and the empty-variable case as the
      runtime actually behaves. The farmd user guide and doctor help say
      what the lines mean, including that a shell reading doesn't speak
      for a service.
