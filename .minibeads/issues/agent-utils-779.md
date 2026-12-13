---
title: 'agent-teams-host-scoped-allow: team@host entries in may_send_to and accepts_from'
status: closed
priority: 2
issue_type: feature
labels:
- agent-teams
depends_on:
  agent-utils-773: blocks
created_at: 2026-11-02T17:19:48.879521886+00:00
updated_at: 2026-12-13T10:13:34.000000000+00:00
closed_at: 2026-12-13T10:13:34.000000000+00:00
---

# Description

[opus 5.5] Owner policy (2026-11-02): cross-team traffic goes only between the two teams' designated leads on one host ('through the front door'); lieutenants and lanes on other hosts never message the other team directly. Declarations allow lists are team-level only, so today the rule is enforced by giving each host's declarations different lists (one host allows the cross-team pair, the other restricts both teams to themselves). Add team@host (and optionally role) entries to may_send_to and accepts_from, so one synced policy expresses 'only lead@host-A <-> other-lead@host-A', with clear refusal messages naming the rule. Related: #773 agent-teams-cross-team-route-refused (the refusal seen there was this team-level list).

# Notes

[opus 5.5] 2026-11-02 12:24 ET the owner refined the policy: a team is entered only through its lead ("front door"): messages from another team go to that team's lead host instance; within a team both hosts stay open. Today this is enforced at the receiver with per-host lists (the non-lead host's declarations accept only their own team; send lists allow both teams). team@host entries would let one synced declaration say it.

## Resolution

[spacecraft-preview] The sender half was already delivered by #843 team-send-allowlist: `may_send_to` takes `fleet` or `fleet@host`, checked in `send` and `reply` after destination resolution. This change adds only the receiver half and does not re-touch `may_send_to`, `send` or `reply`. `init` and `join` needed no writer change, because they already write `--accepts-from` values verbatim.

- One parser in `rs/agent-teams/src/model.rs` splits an `accepts_from` sender at its first `@`. A bare sender matches any host, an empty envelope host included. A scoped sender matches only a valid host name equal to `from.host`, and `kinds` still gate both forms (empty means all kinds). Several rules for one sender are a union, with no precedence or deny rule. `service:NAME@host` falls out of the same split. Bare senders and kinds are not validated, so a legacy service name keeps working. The rule is parsed rather than compared with a formatted `sender@host`, so a peer-supplied sender carrying an `@` cannot match a scoped rule as a bare name.
- A scoped rule with an empty, uppercase or otherwise invalid host, or a second `@`, matches nothing. It still counts as explicit for its sender, as does a rule scoped to another host, so neither reopens the same-host designated-coordinator default in the ledger. Nothing else in that default moved.
- The refusal stays a durable policy `refused`, before the #2420 relay-never-lossy warn-and-deliver checks. Its detail names the address and only that sender's rules in declaration order, for example `sender sim@host-b may not send kind info to team tools (accepts_from for sim: sim@host-a [info, request])`, with `[all kinds]` for an empty kinds list and `no accepts_from rule for sim` when there is none. Peer-supplied and declaration strings are escaped, because the detail is stored and returned over serve and in a relay receipt.
- No second host proof was invented. On direct serve and local routes `from.host` is checked against the route peer. Signed chat-relay admission is for that exact team@host, with a local-key own-host proof. `relay_trace` is envelope-supplied and no hub relay produces it today (a later phase), so a relayed envelope is honoured only when its claimed hub equals the non-empty route peer and that hub is in `accepts_relay_from`; naming an accepted hub from another peer is route-refused before any ledger entry, and the hub peer then vouches for the origin host only as strongly as the route authenticated or asserted that peer. The weaker legacy poster mapping is only as strong as its mapping, and honours a mapped host when one is named.
- The pair caveat is in the guides: `accepts_from` pins the sender instance, `may_send_to` pins the destination, and only together, for a current sender, do they express lead-to-lead traffic. A receiver holding `sim@lead-host` alone still accepts that sender addressed to its non-lead instance if the sender's list allowed it. Same-fleet openness stays the operator's bare own-fleet rule; no same-team acceptance was hard-coded, because `accepts_from` has never had one.
- The rollout caveat is also in the guides: write scoped rules only once the receiver is updated. An old receiver never matches a scoped rule cross-host, but does not count it as explicit either, so its same-host default can still accept that fleet locally. Envelopes and bare declarations are unchanged in both directions. No persisted field, envelope, protocol or CLI flag changed, and no live declaration was edited.
- Role stays unbuilt. `prove_sender` already admits only a declared team's coordinator or a registered service, and the envelope `from.role` is asserted, so a role entry would add a claimed field rather than a proof.
- Tests added: model units for bare, scoped, dotted-host, union, service, legacy, peer-`@` and malformed-host rules; ledger refusal detail and escaping; cross-host accept and refusal with nothing delivered; a serve relay regression where another peer naming an accepted hub for `sim@lead-host` is route-refused with nothing delivered or recorded, an empty peer and an unlisted hub are refused, and the accepted hub itself is accepted; the same-host fixture extended with scoped-own, scoped-other and malformed cases; and a CLI end-to-end case where `init --accepts-from sim@lead-host` refuses a send from another synthetic host with the rule in its receipt, then accepts the front door under a new topic.
