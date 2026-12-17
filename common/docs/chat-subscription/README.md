# Ordered chat subscriptions

This Rust library defines a provider-neutral contract for ordered inbound chat
events. It keeps an opaque provider replay cursor distinct from a live delivery
identifier, groups events by their upstream acknowledgement boundary, and
allows only one uncommitted delivery by default.

The host persists every child event and the accompanying provider cursor before
calling `commit_durable`. A successful commit is the backend's permission to
acknowledge the upstream delivery or advance its local replay position. A
disconnect before commit leaves the batch unacknowledged. Typed checkpoint and
gap events make initial-head and retention-loss boundaries explicit.

The object-safe traits support statically linked provider implementations.
Provider event loops supply bounded in-memory values and do not persist host
state through this API. Normalized routing fields can carry a bounded opaque
provider payload so a provider package can retain its typed full resource.
The 262,144-byte provider-payload bound covers the complete compact JSON
`{"schema":...,"data":...}` envelope, and `ProviderPayload::encoded_bytes`
reports that same complete size.
Batch limits count compact JSON encoding and string escaping rather than raw
UTF-8 alone, so bounded process adapters accept the same domain values.
An optional `MessageRejected` event carries only bounded channel, message, and
sender IDs plus a typed `SenderNotAllowed`, `IgnoredPrefix` or `TargetRefused` reason. It allows a
host to persist rejection feedback without retaining rejected text or granting
request authority. Its channel must remain inside the subscription authority;
`MessageCreated` still requires an allowed sender. The provider excludes known
bot/app message types, edits, deletions, and non-message events. An unknown
account type may still produce a candidate; the outbound adapter must verify
that the exact authenticated author account is human before reacting. A feedback
reference is not that proof. It uses the same durable batch commit and byte
bounds as other events and does not replace an initial checkpoint or gap.
The host may also attach a bounded, schema-identified JSON configuration object
for non-secret resource names. Credentials remain outside the subscription
contract. A process host may inherit credential values through a separate,
operator-controlled allowlist of environment-variable names; neither this
request object nor a provider manifest can select or persist those values.

`contains_no_bots_token` is the one copy of the `!nobots` rule (#3171): the
exact lowercase token anywhere in a message, with no Unicode letter, digit
or `_` on either side. It lives here because a provider and its host judge a
message at different moments, and a provider that had already reduced a
tagged stranger to `MessageRejected` would have thrown away the text the
host needed. Bundled providers checkpoint a tagged message, and the bridge
drops one again at admission; a listed relay peer is exempt in both, since
its signed envelope can quote the token as prose. An unbundled provider that
doesn't call it still can't get a tagged message admitted, though a
rejection it builds will still draw the reaction it asked for.
