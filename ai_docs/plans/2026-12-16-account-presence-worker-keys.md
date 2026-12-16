# Account presence and worker keys

Date: 2026-12-16. Issue: #3130 account-presence. This plan settles how
machines under one user account know about each other, and how a farm
worker proves which machine it is. The code in this slice is only the
typed registration contract in `rs/farmd/src/registration.rs`. Nothing
here contacts a live farm, a hub, or another host, and no deployment
names, hosts, accounts, or credentials appear in it.

The short decision is that registration does the work disclosure
settings used to do. A machine the user registers under an account is
named, the account's other machines learn about it, and the system
keeps a route to it. There are no silent or reachable-only presence
tiers. The job server sees every registered worker, because dispatch
across a whole farm is its job, but seeing a machine never makes that
machine eligible for work its owner didn't grant or its data tier
can't take.

A worker proves itself with a key it generates itself. The registration
page takes the Ed25519 public SSH key, the user binds that key to an
account, a machine, and a data tier, and worker traffic then
authenticates by restricted SSH or by a signed challenge instead of a
bearer token wherever the transport allows it. Clients still pin the
server key, so the change makes authentication mutual rather than
trading one direction for the other.

## Four settlements this plan carries

The owner settled four questions on 2026-12-16, and the mesh and farm
designs now say the same thing in each place. Other lanes own the code
for the first three. This plan records what presence and registration
must assume about them, so the contracts don't drift apart again.

1. Warm cargo and Kache earn the same CI and ledger credit as a clean
   build. The receipt records the non-hermetic assumptions instead of
   capping the credit, and a hermetic profile stays available for work
   that asks for one.
2. HTCondor is a trusted scheduler, run in containers, and cooperation
   is the assumption. The two worker tiers differ only by data
   sensitivity. A tier is never a claim that Condor, or a machine in
   it, is untrusted.
3. Dagrun inputs and outputs, with their data sizes, are core to a
   distributed job description. This repository's own validation graph
   proves the contract first, and consumer-a's larger graph tests the
   scale afterwards.
4. Presence ties to the user account, as above. SSH durability still
   gets measured, and a daemon only earns itself if restricted keys
   can't survive ordinary life.

Three different words used to compete for "tier," so it's worth being
exact. Presence has no tiers at all. A worker's data tier, `internal`
or `trusted-external`, says which data may travel to it, and it's the
same boundary the store-transfer contract uses when it chooses a
route. A profile's shape — plain, trusted, or host, in the self-serve
design — says what the sandbox gives job code. None of the three
implies another. A trusted-external machine is fully named and visible
to its account, and an internal machine can still refuse every trusted
profile.

## The account roster

Registration is the one opt-in. Before it, the account knows nothing
about a machine. After it, the machine appears in the account roster
with its name, and every other machine in the account receives that
roster when it next pulls. Deregistering is how a machine leaves, and
the roster carries a tombstone long enough for peers to drop its
routes and keys. There's no third state where a machine takes work or
mail while hiding from its own account, because that state is what
made presence a disclosure matrix instead of a fact.

The roster is small and mostly slow-moving:

- The account and machine identities, plus the name the user chose.
  Machine identity is minted at registration and never reused, so it
  isn't a hostname and it doesn't change when a key rotates or a box
  is renamed. Names are unique inside an account, since two machines
  answering to one name would make every later message ambiguous.
- What the machine offers: worker roles, profile and label summary,
  capacity, data tier, software versions, and coarse load. Argv,
  storage roots, image names, grant lists, transcripts, and session
  contents don't belong here, for the same reasons the self-serve
  catalog keeps them off the wire.
- How to reach it, as logical routes: the hub or job-server pull route
  that registration creates by construction, plus any direct
  forced-command or command route the user has enrolled. Route details
  stay inside the account and the job server. An unauthenticated
  caller learns nothing, not even whether a name exists, because a
  discovery oracle is a service nobody asked us to run.
- Freshness the server observed: last pull on the server's clock, and
  a roster revision so a peer can tell a missed update from a quiet
  week.

Reachable means addressable, not online. A registered machine always
has the outbound route it pulls on, so mail and job offers queue for it
by name even when no direct inbound path exists. Direct routes are an
optimization the roster can advertise once they're enrolled and
observed working, never a precondition for being in the account.
When a machine stops pulling, its record reads stale with its age. It
doesn't read down, because a partition, a sleeping laptop, and a dead
box look identical from the hub, and only an operator's explicit
decision — a veto, a drain, a deregistration — should carry that
weight. Freshness follows the pull cadence the server actually sees
for that machine. A farm worker polling twice a second and a session
host pulling once a minute shouldn't share one threshold by analogy.

Presence decides less than it might look like it should. It doesn't
decide custody or exactly-once delivery, which stay with the hub spool
and the final receiver's ledger in agent-teams. It doesn't decide
admission, which the box re-decides from its own config, veto, and
accounting. And it doesn't decide eligibility, which comes from
grants, the data tier, and the profile. A stale or vetoed or full
machine is still named. Static fit, current availability, and mere
existence stay separate answers, so "no box carries this profile"
never gets confused with "the box that carries it is asleep."

Machines and sessions also stay separate. The roster names machines,
because a worker key, a data tier, and a route all belong to a box.
Agent-teams declarations and the one authenticated hub hop from #3115
mesh-relay-auth keep naming who is speaking on that box. A session
presence record can point at a machine identity, which finally gives
those records something stable to point at, but registering a machine
doesn't publish anyone's sessions.

Only three writers touch a roster entry, and each owns different
fields. The user, through the registration page, owns the name, the
tier, the key history, and deregistration. The machine, authenticated
by its own key, owns its dynamic claims: load, capacity, versions,
and which enrolled routes it believes work. The server owns last-seen
and the revision, stamped from its own clock rather than trusted from
a client. A machine can't rename itself into a sibling, raise its own
tier, or edit another entry, and that's a property of which credential
made the call rather than a check somebody has to remember.

## What the job server sees, and what it may do with it

The job server gets the global view: every registered worker across
accounts, with tier, profiles, capacity, load, cache warmth, data
locality, freshness, and veto state. Dispatch optimization needs that
view, since the cheapest placement often depends on a warm store or a
bundle already sitting on a box the submitter has never heard of.
Users don't get the global view in return. An account sees its own
machines in full, and it sees other accounts' workers only as the
farm catalog already shows them: profile coverage and capacity, with
grants, routes, and names kept to what that catalog decides. Global
visibility is a tool the scheduler holds, not a roster everyone reads.

Seeing isn't eligibility, and the order of the checks matters more
than any single check:

1. Classification first. An internal-only job is only ever a candidate
   for internal-tier workers, and that rule is derived from the job's
   classification rather than typed by a submitter who might get it
   wrong. On HTCondor it becomes a Requirement, so Condor won't match
   or transfer private inputs to the wrong tier at all.
2. Grants, profile, labels, and resources narrow the eligible set
   further, exactly as the self-serve design has them. A box in
   another account joins that set only where its owner granted the
   profile.
3. Only then does preference run. Warmth, bundle locality, declared
   data sizes, and load order the eligible workers — Rank on HTCondor,
   the same vocabulary on the reference backend. Warmth can move a job
   inside its tier and its grants. It can't move a job across either.
4. The box re-decides admission locally before it spends an attempt,
   because configs change after matching and advertisements are
   claims, cooperative ones included.

HTCondor carries this as the trusted scheduler rather than as a
suspect tier somebody contains. The schedd and collector run in one
Podman container, execute containers run per worker, and Condor does
the network, queue, ranking, and dispatch it's good at, with farmd
keeping profiles, the executor, and the records behind the scheduler
trait. The reference backend stays as the local and fallback path and
as the executable specification, not as a rival scheduler. Capability
refusals in the wrapper — governed profiles, devices, delegated
cgroups, and the other shapes nobody has proven there — remain, but
they're honesty about what the wrapper can honour, and the docs should
stop dressing them as distrust. Migration keeps the live reference
farm running throughout: a loopback pool with disposable state first,
then two hosts after the coordinator approves disk and ports.

Dagrun sizes are what make global dispatch worth having. Each
distributed step declares typed inputs and outputs — producer artifact
or external content hash, path, and expected bytes where they're
known — and runs measure the real outputs, hash large files with
parallel BLAKE3, and learn sizes beside CPU and memory. Missing bytes
stay missing, because a partitioner that turns no sample into zero
will happily ship a large tree across the farm for free. Transfer cost
uses the learned size first and the declared size second, a bundle is
paid for once per destination, and undeclared local data is never an
input a remote step may assume. This repository's validation graph,
with its three measured adapter bundles, proves the contract before
consumer-a's 277-node graph tests it at scale, and a job emitted from
a graph still names a profile rather than a command.

Warm caches are a placement input and a receipt obligation, not a
credit question. A job that reused an old cargo target, a Kache store,
or both earns the same CI and ledger credit as a clean run, and the
blanket DevOnly cap goes away. In exchange, the receipt says plainly
what the result relied on:

- which holes the sandbox poked — old target, Kache, the checkout they
  belong with — or the named reason the run went plain;
- the target's provenance and ownership: whose directory it was, under
  which lease farmd held it, in place or as a snapshot, and which
  checkout it was paired with;
- the Kache store's logical identity and the basis that proved it,
  since a store nobody verified is a second daemon waiting to happen;
- the cargo, Kache, and rustc versions, plus the flags and environment
  that matter, such as the wrapper, the pinned switches, `RUSTFLAGS`,
  and the target triple.

Logical names only, because host paths leak layout and the manifest
already refuses them. The point of the record is forensics. When a
Kache version turns out to have a bug, whoever investigates can find
every receipt that relied on that version and that store, then
invalidate or rerun them as a separate record rather than editing
history. A hermetic profile stays available, and a consumer whose
claim needs a clean run — a release artifact, say — reads the mode
from the receipt and asks for one. That's that consumer's policy,
stated where it belongs, instead of a verdict baked into credit for
everyone. Sampled shadow comparisons against plain runs keep checking
that warm and clean outputs match, because equality is a property to
keep measuring rather than a fact established once.

## An adapter, not a rival registration

The registration page already exists outside this repository, owned by
another team, so farmd doesn't grow a second one. What farmd needs is one
adapter. The page and its account service own who a user is, which
machines belong to them, and what tier each machine holds. Farmd imports
those facts, verifies them, and maps them into the records below. Until
the page's formats land, farmd keeps its local config shape behind the
adapter rather than guessing at a wire and then defending the guess.

Data tiers arrive as signed registration facts, never as caller claims.
A fact binds the account, the machine, its name, the worker public key,
the tier, and a revision, and the adapter checks the signature against a
pinned registration-service key before any of it reaches dispatch. That's
the same shape as the pinned server key in the other direction: farmd
trusts a key it was configured with, not an address that answered. If the
page also issues an account key that attests which machines belong to a
user, that key signs facts for the account and stays with the service. It
never gets copied to a worker, because a shared account credential on
every box is the bearer token with better manners.

Revisions and tombstones make the sync honest. The adapter pulls facts
past a cursor, refuses a revision that goes backwards, and keeps
deregistration and revocation tombstones long enough for peers to drop
routes and keys. A farm that can't reach the service keeps running on the
last verified registry and says how old it is. How stale that registry may
get before new claims stop is a deployment policy the integration has to
name, since it trades a service outage against acting on a revocation
nobody has seen yet.

### Two authentication surfaces, one account

External and internal registration authenticate people differently, and
the account below the adapter stays one thing:

- External registration uses Cloudflare identity, with the verified email
  as the subject. The page verifies that identity itself. An email typed
  into a form isn't an identity, here or anywhere else in this design.
- Internal registration sits behind an identity proxy and trusts only the
  authenticated identity header that proxy injects, never a form field.
  The proxy strips any copy of the header a client sent, and the adapter
  then admits only unix usernames on an explicit allowlist. A missing
  header, a malformed username, or a name the allowlist doesn't hold all
  refuse, and an empty allowlist admits nobody rather than everybody.

The adapter doesn't merge accounts by resemblance. An email whose local
part matches a unix username is a coincidence until the account service
links them, and farmd receives an account identity rather than deriving
one. Below that line there is no external machine record and no internal
one: both surfaces produce the same account, machine, key, and tier
records, which is what lets one person's machines share a roster wherever
they were registered from. The typed identity constructors in this slice
cover the header and allowlist handling and the verified-email shape.
They can't prove where a header came from, so the code says plainly that
only a proxy-injected header may reach them.

### One user, or a pool

A one-user pool is the simple case and shouldn't pay for machinery it
doesn't need. Every machine belongs to one account, warm caches are that
account's to share, and quotas exist mainly to stop a runaway queue.

A multi-user pool — several people's machines pooled for CI — keeps
isolation where it matters and shares only what the owners meant to share:

- A job from another account runs in a container, full stop. Host profiles
  stay a local choice for the box owner's own work, and the trusted shapes
  need explicit per-profile grants exactly as the self-serve design has
  them. Network stays off for controlled work, no runtime socket appears,
  and CPU, memory, pids, and disk come from the job's declaration.
- Quotas are per account as well as per submitter: active jobs, resources,
  state, and cache bytes. On HTCondor those map to accounting groups; on
  the reference backend they're farmd's own caps. Class credits keep
  deciding order, so one account's backfill doesn't starve another's CI.
- Cache directories belong to an account. A target directory never crosses
  accounts, and a Kache store is per account by default, since a compiler
  cache shared by default would let one account's hits describe another's
  code. Owners who want a shared store can say so for a tier and a group,
  and the receipt records which store actually served the run either way.
- Bundles, logs, and artifacts keep the boundary the server already holds:
  a submitter sees its own, a worker fetches only its current fenced
  attempt's input, and hash knowledge isn't possession.
- Classification Requirements still run before Condor transfers anything.
  Pooling machines doesn't pool data, and an internal-only job in a
  multi-user pool matches internal-tier workers or it waits.

Cooperation is still the assumption. Container isolation here is about
ordinary accidents — a job filling a disk, a cache leaking across
accounts, a queue starving a colleague — rather than about treating the
other people in the pool as attackers.

The integration points to agree with the page's team are specific, and
naming them beats designing around their absence: the account-key format
if there is one, the machine record and its revision rules, the tier
vocabulary and who may change it, the signature and its canonical encoding,
how revocation and deregistration are published, and how a worker proves
it's the registered machine. This plan fixes farmd's side of each. If the
page's landed format differs, the adapter maps it, and the records below
don't change shape to match two masters.

## The worker key

A worker generates its Ed25519 keypair on the machine, in its state
directory, with the private key at mode 600 and outside anything home
sync carries. The private key never leaves, including during rotation
and including to the registration page, which asks only for the public
half. One key serves one worker registration. Machines don't share a
key because they share an owner, and the worker key isn't the user's
personal SSH key, an agent-teams pair key, or an HTCondor IDTOKEN.
Key separation is right; what registration removes is four separate
ceremonies, by recording the machine and its boundary once and letting
each system hold its own credential under that record.

Registration itself is an account action on the page, so its
authenticated identity names the person and the uploaded key
authenticates nobody yet:

1. The user names the machine, chooses its data tier, and uploads the
   public key. The tier comes from the user, never from a worker
   advertisement, because a box that could advertise itself internal
   would make the classification Requirement decorative.
2. The registry parses the key strictly. Only `ssh-ed25519` passes —
   no certificates, no other algorithms, no authorized_keys options
   smuggled in front of the key, no private key pasted by mistake —
   and the comment is dropped rather than trusted. The canonical key
   and its OpenSSH `SHA256:` fingerprint are what get stored.
3. The key sits pending until the machine proves it holds the private
   half, either by signing a registration challenge or by making its
   first restricted SSH connection. Uploading a public key proves
   nothing on its own, and a registry that activated one would let
   anyone bind someone else's key to their own account and tier.
4. Proof activates the registration, and the machine joins the roster
   in the same revision peers pull next.

Uniqueness is global where it matters. A fingerprint belongs to one
registration ever, across accounts and across key history, so a key
can't quietly serve two machines or come back after revocation under a
fresher name. Machine identities are global too. Names only have to be
unique inside an account, since that's the scope where people use them.

### Forced-command SSH, where the transport is SSH

The SSH path follows the pattern agent-teams already ships for
`ssh enroll`, with the registry as the source. Whatever serves SSH for
the job server derives its authorized keys from active registrations —
an `AuthorizedKeysCommand`, or a managed file published atomically
from the registry — and nobody hand-edits a second copy of the truth.
Each key gets `restrict` and a forced command that runs only the worker
protocol endpoint for that registration. There's no shell, no
forwarding, no agent, no terminal, and the client's requested command
isn't consulted, because protocol frames on stdin carry everything the
endpoint needs.

Identity therefore comes from which key connected, which is the whole
improvement over a bearer token riding an operator's general SSH
alias. The endpoint serves worker verbs only: poll and claim, renew,
fetch the current fenced attempt's input, report, upload declared
outputs, and the presence update that rides the poll. A worker key
can't submit jobs, read another machine's entry, add a machine, or
change a tier, because those verbs aren't in the endpoint it can
reach. The client, for its part, checks host keys strictly and allows
no forwarding, exactly as the shipped agent-teams driver does when it
isn't borrowing the owner's SSH configuration.

### A signed challenge where SSH isn't the transport

Loopback, a Unix socket, and a tunnel somebody else terminated don't
give farmd an SSH key to look at, so the wire itself learns the same
trick. Farmd already makes the server sign a fresh client nonce, and
the client verifies that signature against the pinned server key
before it sends anything worth stealing. The worker half mirrors it.
The server's proof carries its own nonce, and the worker signs a
transcript binding the wire schema, the server's public key, both
nonces, the verb, and the lengths and hashes of the body and blob.
One request rides one connection today, which makes that transcript
cover the whole request rather than just its opening, and the server
can verify the key, look up the one registration it belongs to, and
apply per-verb caps before it reads a blob byte.

Honesty about the limits belongs in the same paragraph as the design.
A signature authenticates the request; it doesn't encrypt it, and
over plaintext it can't stop a live relay from reading the bytes. The
reference transport's existing rule therefore stands: numeric loopback
or a Unix socket, with SSH as the way across a network. The nonce
exchange does close the simpler holes, since a squatter acting alone
gets no usable signature and a recorded request won't replay against a
fresh server nonce.

The server pin doesn't move in any of this. Clients still carry the
pinned Ed25519 server key in the operator-issued config, and a server
that can't prove that key gets no request, key-signed or otherwise.
Worker keys replace the worker bearer token. They don't replace the
pin, and they don't turn the server into something workers trust by
address.

### What stays a credential, for now

"Where possible" deserves an inventory rather than a shrug:

- The worker bearer token is what this design retires. It's also the
  most sensitive token in the farm, since a stolen one can advertise a
  profile and claim the bundle that answers, so it goes first.
- Submitter and admin tokens stay in the first slices. The same
  pattern fits submitters well, and a registration page that takes
  worker keys can take submitter keys later, but widening who may
  submit is the self-serve design's problem and this plan shouldn't
  smuggle it in. Admin authority stays mostly local filesystem access,
  as it is today.
- An HTCondor IDTOKEN still joins an execute container to its pool,
  because that's how Condor authenticates its own daemons. The worker
  key doesn't become that token. Registration is the ceremony that
  issues the token under the machine's record, at the tier the user
  chose, and revoking the registration revokes both together.
- Agent-teams pair keys and envelope signing keys stay separate for
  the same reason. The roster gives them a stable machine to attach
  to, and a compromised worker key shouldn't also be a mail identity.

Cooperation is the assumption throughout, so none of this is aimed at a
lying worker inventing results. Keys earn their keep against the
ordinary failures: a token copied into a synced home directory, a
credential that outlives the box it was minted for, a shared alias
that can't say which machine connected, and a revocation that has to
mean one machine rather than everyone who held a copy.

## Rotation, revocation, and tier changes

Rotation keeps the machine and replaces the key, in an order that
never leaves the worker unable to connect. The machine generates a new
keypair beside the old one, the user or the machine's own authenticated
session stages the new public key as pending, and the new key proves
possession while the old one still works. Proof flips the record in
one write: the pending key becomes active and the old key becomes
superseded, with both stamps kept. Only then does the machine delete
the old private key. At most one key is active and at most one is
pending at any moment, because a registration with two live keys is a
registration nobody can revoke with confidence, and the transition
functions in the typed contract refuse the states that would get
there. Validation of a stored record judges the shape as well as the
counts — terminal keys first, then at most an active key, then at most
a pending one — because a revoked key after an active one is a history
no transition produces, and it would otherwise still take work.
History stays in the record, since "which key held this machine
in March" is exactly the question an incident asks.

Revocation is the opposite shape: immediate, and allowed to break
things. Revoking the active key refuses new connections at once, drops
any pending key with it, and leaves the fingerprint tombstoned so it
can't be registered again. It doesn't, by itself, stop a running
attempt or cancel queued work, because the box holding the attempt is
the one that just lost its credential. The written sequence is
therefore revoke, cancel or let expire that machine's fenced attempts
as admin, then deregister or stage a fresh key once somebody has looked
at the box. A machine with no active key stays named in the roster and
reads as what it is — registered, keyless, taking no work — rather than
vanishing in a way peers can't distinguish from a roster bug.

Tier changes are user actions with asymmetric friction. Moving a
machine out of the internal tier takes effect for matching at once, so
no new internal-only job can land there, and the operator drains or
cancels whatever private work is already running rather than letting a
config edit pretend the bytes weren't transferred. Moving a machine
into the internal tier is a deliberate approval on the page, and it
should ask the user to confirm the box really sits inside the boundary,
since that's the one assertion the whole classification story rests on.
Neither direction is a worker verb.

## Measuring whether restricted keys survive

A daemon is still not the default answer, and this plan doesn't build
one. The question the owner kept open is narrower than "SSH or mTLS":
can a restricted key, enrolled once, keep working through ordinary
life without a person repairing it? That's measurable, and it should
be measured before anyone pays for a certificate lifecycle, a
listening port, and a new service to operate.

The measurement has two halves, because performance and durability fail
in different ways. The bounded probe already prepared covers the first
half — direct latency, command-spawn cost, reconnect cost, and transfer
by size, with method and sample count beside every number. The
durability half is a longer soak on disposable registrations, and its
events are the ones that actually break SSH arrangements in practice:

- reboots at both ends, a logout, and a user manager that stops;
- the hub or job server restarting, its container being recreated, and
  its authorized keys being rederived from the registry;
- a network drop, an address change, NAT idle timeouts, and a machine
  that sleeps for a day and wakes somewhere else;
- host key rotation, a jump host's master dying, and an interactive
  credential expiring where the route still depends on one;
- home-directory sync and configuration management touching the files
  around the key, which is the quiet way authorized keys usually die.

The pass bar should be written down before the soak starts. A
reasonable one: across the event list, the worker reconnects on its own
and resumes polling inside a few minutes, no event needs a person to
re-enroll a key or edit a file by hand, and command-spawn plus poll
cost stays small beside a job's setup time at the number of spokes the
farm actually has. Numbers leave the report without confidential names,
as the interconnect survey already insists.

If the soak fails, the failure class decides what to build, and a
daemon only fixes some of them. An outbound daemon with a persistent
connection helps where inbound SSH is unavailable, where connection
setup dominates, or where nobody supervises reconnects today. It
doesn't help where the key itself got wiped, synced away, or
overwritten, because the daemon would have held the same key in the
same place. It also doesn't change the identity design either way: the
daemon would authenticate with the registered worker key and pin the
server key, so registration, tiers, and the roster carry over whole.
That's the real reason to settle identity first. Transports will
change more often than ownership will.

## Slices

This slice is the contract and the plan. `registration.rs` carries the
typed record — account, machine, name, data tier, and key history —
with strict OpenSSH Ed25519 parsing, fingerprint derivation, the two
identity surfaces with their allowlist handling, the rotation and
revocation transitions, and registry-wide uniqueness, all
as pure functions with tests. Nothing calls it yet. Farmd's server
state is the clean boundary for it, since token records, worker records,
`safe_id`, and the Ed25519 dependency already live there, and the module
follows the manifest module's precedent of settling a pure contract
before wiring it. It should also be the only registration contract:
when the transfer crate moves to a shared library, its boundary fact
comes from this record rather than from a second tier enum. The record
isn't complete on its own, though. It carries no deregistration
tombstone, revision, or tier-change transition, and the adapter owns
those. The adapter must also make a signed registration fact the only
way into a record: `VerifiedIdentity` has private fields and checked
constructors, but nothing consumes it yet, while
`MachineRegistration::new` still takes an account ID and a tier as
plain values, and that side door shouldn't survive wiring.

The wiring then goes in an order where each step is useful alone:

1. The adapter: signed registration facts into server state, with
   revisions, tombstones, and proof of possession, plus a local import
   path that keeps the slice testable before the page's formats land.
   No registration page belongs in this repository.
2. Challenge authentication on the wire for worker verbs, beside the
   bearer token while a farm migrates, then the token path for workers
   removed in a wire break the changelog names. The server pin check
   runs first in both shapes.
3. The forced-command endpoint and derived authorized keys, proved on
   a disposable SSH server before any standing box sees it.
4. The account roster over the authenticated pull, once agent-teams
   has the hub spool and pull verb that #3115 mesh-relay-auth prepared
   the gate for. Presence rides that pull, so no new listener or trust
   root appears.
5. Global dispatch inputs — tier from the registration, classification
   as a Requirement, warmth and data sizes in Rank — with the Condor
   and dagrun lanes that own those contracts.

Acceptance for the wiring slices should include the awkward cases, not
just the happy path. A pending key can't claim work. A revoked key
can't reconnect, re-register, or ride a recorded request against a
fresh nonce. A worker advertising a different tier than its registration
is dispatched by the registration. An internal-only job never matches a
trusted-external worker, on either backend, however warm that worker
is. A rotated machine keeps its identity, name, and history, and its
peers see one machine rather than two. And a machine that stops pulling
reads stale with an age, while its queued mail and job offers wait for
it by name. A form field never becomes an identity on either surface, a
username off the allowlist doesn't register anything, an unsigned or
backwards registration fact changes no tier, and a cross-account job in a
multi-user pool never lands on a host profile or in another account's
cache.

Two things stay open on purpose. The page's exact formats belong to the
team landing it, and the integration points above are what farmd needs
from them; how stale a cached registry may get before new claims stop is
a deployment policy that integration has to name. Standby hubs
also stay open, since nobody should promise high availability until
someone decides who owns a spool and a roster during a partition and
tests it.
