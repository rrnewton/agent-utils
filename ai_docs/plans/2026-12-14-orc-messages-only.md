# #2157 wrkviz-ingest-orc-new-session-schema — scoping only

Current py/wrkviz/orc.py already detects messages vs conversation_state
(_session_storage_table) and has legacy messages-only logical-state mode,
but _session_meta and _logical_state unconditionally require content_blocks;
_session_geometry queries it unless messages-only; prefix scopes pack
content+message max ids; canonical semantic identity/aliases validate
against recorded modes. Naively dropping requirement risks changing
append_count/max_id/digest for mixed DBs and aliasing distinct histories.

Safe design: explicit geometry.has_content; only when messages present AND
content_blocks absent select new recorded mode (not legacy messages-only
unless digest proven identical), session_meta required, scopes=[messages],
semantic projection from
messages reader. Mixed/content paths byte-identical (golden digests before).
Neither shape refuses naming tables. Schema_version recorded, not selector
alone. Migration: old manifests never reinterpreted; new mode only fresh
ingest; if content_blocks later appears, refuse mode change named.

Tests: fixtures both/mixed/neither, golden old digests unchanged, append
growth, truncated/replaced messages, alias collision, later content table,
timeline shape equality. Need real current Orc fixture schema (columns)
before coding; do not guess.

Both editions (rs/wrkviz/src/orc.rs mirror) plus exact differential fixture.
Readers: skip _legacy_content_records, empty existing_block_turns, synthesized
turns; timeline equality is record shape, not mixed turn indices/dedup.
Encoding: new OrcSourceCopy session_mode field;
enumerate semantic schema/legacy retries/prefix candidates/spawn migration,
domain-separate digest ("messages-only-v1").
Canonical schema4 layout-independent may collide semantically; append identity
must not. Transitions both directions refuse before prefix compare, detached
reingest, full table matrix incl empty messages. Fixture covers session_meta,
prefix columns/search_text, message_json, schema_version; predecessor test.

Authoritative: session_mode="messages-only-v1" in memory+manifest, append_max_id
= raw max messages.id (0 empty), no tag; dispatches take mode, never tag
inference when field present; cross-validate field/tables. Omit field for
mixed/content/task (old byte-identical, old readers refuse new exact-key set
by design); ladder accepts old sets + new set only session.
Matrix: messages w/o content (conversation_state either) accept incl empty;
conversation_state alone refuse; mixed as today; detached same rules;
mode transitions refuse.
