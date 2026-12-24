//! Command-line entry point: argument parsing, help, and wiring the real clock and runner.

use crate::classify::{classify, is_git_credential};
use crate::clock::RealClock;
use crate::config::{config_path, Config};
use crate::runner::{die_by_signal, stdin_is_tty, RealRunner};
use crate::state::{self, Paths};
use crate::status;
use crate::wrapper::{answers_quit, Outcome, Wrapper, EXIT_NO_GH, EXIT_REFUSED, EXIT_USAGE};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Exit status for a configuration error (bad config file, bad environment value, bad path).
pub const EXIT_CONFIG: i32 = 78;
/// Deepest allowed nesting of gh-paced inside gh (an extension or alias that calls gh again).
pub const MAX_DEPTH: u32 = 8;
/// Real gh locations tried, in order, when neither `--real-gh` nor `GH_PACED_REAL_GH` is set.
/// `PATH` is never searched: on a paced host `gh` on `PATH` is the wrapper itself.
pub const DEFAULT_REAL_GH: [&str; 2] = ["/usr/bin/gh", "/usr/local/bin/gh"];

const HELP: &str = "\
gh-paced: client-side rate limiting for the GitHub CLI

gh-paced sits between an account shim and the real gh. Every call is classified
(READ, SEARCH, WRITE, GIT_CREDENTIAL or LOCAL), charged against per-host,
per-account budgets shared by every process on the host through a locked state
file, and delayed with a loud stderr warning when a budget is exhausted. It
also watches GitHub's own account-wide numbers (GET /rate_limit), backs off
for at least 15 minutes after a rate-limit or abuse response (an HTTP 403
counts only when it is a rate limit; see GITHUB PUSHBACK), and refuses
oversized or base64-laden write bodies. It expands gh's ordinary
aliases itself and runs gh with the expansion, so gh never sees an ordinary
alias's name; a shell alias (`!...`) is passed to gh by name and charged one
WRITE, and what its shell command sends is paced only if the gh it runs is
gh-paced. gh still reads its config.yml again when it starts, and a config.yml
rewritten during the call is not guarded against. When config.yml cannot be
read, every line naming a command is refused (exit 78). It checks bodies given as arguments,
files or stdin, and text typed in the editor gh opens for a write (gh's
editor is pointed at `gh-paced --edit-guard`, which runs your editor and then
checks the file).
Body files are copied privately so gh sends exactly what was checked; bodies
gh would compose without an editor (`pr create` prompts, --fill, templates)
are refused.

The account isn't just a budget label. Before any non-local call — the
rate-limit refresh included, since admission may make that call itself —
gh-paced reads the configured account's stored token for the configured host
from gh's local credential store, with --no-refresh so the read can't contact
GitHub, and refuses (exit 78) when there's no such login. gh then gets that
credential in its token variables and no other real GitHub token there: ambient
token variables are removed, the
other host family's variable holds a plainly fake placeholder. That covers
nothing in the configured family, so a hostname, a repository in any spelling
gh accepts, an api or positional URL, or a git credential request naming
another host refuses first (exit 64), as does a target carrying a
credential of its own on any host - userinfo beyond a plain safe user
name, a credential parameter wherever one stands, an api field or a
typed @file or @- field's content, a JSON body or header naming one,
or a value that's wholly a credential - since gh would otherwise hold
a second real credential beside the proved one. The key grammar spells
out only the benign side, so unknown material around a key, code, phrase
or seed fails closed in both directions, invented and glued tails
included (key_string, key_thing, rsakeyfoo), and a negation can't borrow
a benign word (nonpublic_key); sid and id_rsa count, Designer and keyframe
run, and the owners fail closed on invented tails joined and separated,
behind a glued, separated, camel-cased or indexed prefix, with only whole
benign words spelled out (signing_hex, vault_hex, recovery_words,
capability_url, share_link, magiclinkfoo, encrypted_public_key,
hash_key_material, acmesigning_hex, acmeCertHex, signing2, vault_on, api2,
and code_signing2 as the price; identity_provider_url, concert_hall and
vaulting run, as indexed benign names do - vault2_name, api2_url,
code_signing_name, session2_count, secret2_name, auth2_status, with
signingDepartment beside them - where vault2_hex still refuses). A
benign modifier doesn't shelter material behind it except for
public_key_data and its kin and a plain status_code_value. The benign
lists are the only escape, so hash_key, calling_code: 44, seed_value,
keycode, key_value_store and exact metadata across fourteen stems and
thirty-eight words - oauth, jwt, signature, providers, rates and
sessions_per_day-shaped units included - run, while promo_code,
login_redirect_url, key_text, token_type, tokens=1 and a public
deploy_key refuse, and whole ordinary words means the reader's list rather
than English generally, since certificate_renewal refuses
where signing_department and identity_team are listed now and run. The stems and owners
are still a vocabulary, raw fullwidth keys run, and a literal \\u0074oken:
travels in a field file and stays in a searched audit.
JSON keeps every duplicate key and recurses through JSON-shaped strings;
{\"token\":false}, a status and a reference carry no material, and a number
can be a PIN, and a raw -f token=expired refuses by name. A container holding
nothing material is empty in the spellings strict JSON wouldn't read too -
[null,], {x:false}, {x=null} and ['expired',] run - and at any depth, since
one forward pass with an explicit stack settles it where its material token
stands rather than recursing or hiding behind a depth bound. {x} and [x: null]
stay material, as a number, a mismatched close or any other token does, and a
container the empty reading didn't excuse is material: token=(null] refuses on
the api routes where it ran, [null /*x*/,null] refuses everywhere where a
field file already did, and a reference is asked first, so {{ env.TOKEN }}
still runs, while a target's bound below still governs its own route. A loose
JSON document that doesn't parse refuses as uninspectable, clean or not, with
the markers in front of a document and between documents the whole list - //,
#, ;, %, -- tight or document-marked, and the /* */, <!-- --> and (* *) blocks
- while inside a container only // and /* */ comment. A carriage return ends a
line comment in every marker, CRLF counts once and two carriage returns are a
blank line, and furniture or a second document behind any of them keep
refusing. One block scan serves the shape reader, the credential index and the
number walk, and /* */ and (* *) nest in it, as Rust and OCaml write them, each
opener keeping its own cached answer. A block that never balances ends at its
first closer, a block with no closer holds the rest, an OCaml string inside a
comment stays a string where a quote in /* */ decides nothing, and HTML
doesn't nest, so a leftover closer, a stray closer or a mismatched one is prose
that shelters what's behind it. A comment alone doesn't turn a plain container into a document, so #
Title with [1] behind it runs without a blank line, and only # and an HTML
comment keep the heading bargain: a blank line behind % doesn't free the
document under it, that blank line is ASCII spacing, and a control byte isn't
spacing in the byte-level shape reading, so \\x01[1e999] travels. Unquoted
keys, UTF-16/32 and a number outside the finite f64 range count there too. Thirty digits and 1e308
run; The decimal edge is f64::MAX itself, the way hex already answered it, and the digits
answer for it in either build. Plain serde's edge depended on the spelling - it rejected
the maximum written out and the integer just under it while running the same values with
an exponent - and the workspace build turns on arbitrary precision, which rejects nothing,
so the per-package build and the build production ships disagreed. The maximum now runs
however it's spelled, in a document, alone, in a loose container, behind a tail, in a
range and inside a stringified level, and anything past it refuses, one sticky digit
included, with syntax errors around the number still serde's to judge. A float is a number
in either build beside that. Arbitrary precision handed every float over as a map, so an
ordinary {x:1.5} refused in the workspace build and a float among GraphQL variables
overflowed the stack; the reader takes that map back only when its string is one in-range
JSON number whole.
Every JSON entry point judges numbers from their digits, and it doesn't stop at range any
more, so one build answers whether a config, state file, cooldown, rate-limit snapshot or
audit line loads. An exact zero meets serde as 0 or 0.0 by its spelling, the private-number
map answers through the body reader's own helper in the seats that read a value, and
gh-paced declares float_roundtrip in its own manifest, so every float is the nearest f64 and
an ulp doesn't decide a bound or a printed digit. Numbers of at least 1e308 keep their
distinction now, durations and fractions refuse a huge number for their own range where
class rates clamp with a warning and git credentials have no ceiling, and a huge negative
level shows a real wait. Status prints its classes in paced order, with a shipped test
holding the whole report as exact JSON and exact text. A
byte-order mark names the encoding, so marked wide text decodes whole however
many units don't fit the ASCII pattern, with the shared spacing definition in
both decoders: spacing is spacing and a word is a word in every encoding, so
two zero-width spaces won't shelter a container and two CJK characters in
front of [1e999] are prose in front of one. Decoded text isn't UTF-8 in every
shape all the same, since a marked wide nested-null field file still refuses
at 64 where the UTF-8 spelling runs. Both UTF-16 decoders judge a surrogate
pair as the scalar it spells, so astral spacing reaches the shared predicate
in either width where a marked Egyptian format character once became two
question marks. Unmarked bytes are wide text when at least half their units
carry the pattern, spacing in the endianness a position names counting beside
the ASCII shape and a pair counting for both its units, and no unit gets a
vote of its own beyond that count, the first included. Spacing fits however
much of it stands in front of a payload, since counting only ASCII left eight
zero-width spaces past the half-units line as an issue body while the api
routes saw the same container; a zero unit still doesn't fit. Bytes whose
units mostly don't fit - a mostly CJK document, sparse binary, zero units
included - aren't read as wide text at
all, and unmarked UTF-32 with zero-width spacing in front of a broken document
answers 65 from the content guard rather than 64. Shape turns on furniture, and
punctuation inside a bracket isn't furniture: [2024-01-01] ERROR...,
[10:30] ..., [1.2.3] ..., [::1] ..., [1] First..., [true story], {} is
what the API returned, {3:2} aspect ratio, a checkbox, and a plain
container with only a comment on either side or both ([] # no labels
came back, {} # empty result, [1] /* unterminated) stay Markdown. A
comment is a label however loose the container is, so {'a': 1} # the
dict it printed, ['bug','ui'] # the labels, {3:2} # aspect ratio and
[NaN] or [01] with a label in any marker run on issue and api routes alike -
{'a':1} % note, {'a':1}(*tight*) and [1] % [2] among them - while furniture, a
second document of any shape and an unclosed container refuse. A number behind
a label answers at the guard, so [1e999] # a note is 65 on an api route where
it was 64, and a label frees the shape rather than a credential in the
comment. A loose container's strings aren't inspected as strings, with one
exception that isn't about the container at all: a quoted value behind a name
is a value the line reader introduces, so {'a':'[1e999]'} # note refuses on
the api routes where the loose array ['[1e999]'] # note travels and the strict
spelling refuses. Ordinary prose doesn't pay beyond that furniture,
but it isn't a promise prose never pays: the price is paid only where
a double-quoted key and its separator, a comment inside, a trailing
comma, a missing comma, or a quoted key with its separator or value
missing say somebody meant JSON, so {\"a\":1} is what came back,
[1,2,] in the docs and [1 2] pay it. The Log: price belongs to the
api routes, where an assignment introduces the container: Log:
{\"a\":1,} was in the middle., Log: {'a':1} and a pasted x = {'a': 1}
refuse at 64 as a field file, --input and a JSON body string, while
the same bodies run as an issue, the log said {\"a\":1,} in the middle
runs everywhere, and y = {\"a\": 1} or a labelled snippet runs. A fenced
example is prose however its lines are introduced, so a fenced Log: line and a
fenced Python snippet run everywhere, although a credential in the fence still
refuses on api routes. A strict container a line opens with answers for its
strings wherever the line stands - in a fence, under a heading, behind a
paragraph, quoted or listed, a second container behind the first included -
because no assignment has to introduce it for anyone to find it. Only a
container that parses answers that way, and only the shape stands down inside
a fence or under a heading, so {\"a\":1,} runs there while [\"[1e999]\"] and a
stringified token don't on the api routes. The bare escaped string keeps its
named limit, so \"{\\\"token\\\": \\\"...\\\"}\" on its own in a fence still
runs, and a container spread over several lines isn't read this way. A fence
is read the way Markdown writes one (three spaces at most, three or more
backticks or tildes, a matching closer, an unclosed fence to the end), in a
blockquote or a list item as readily as at the start of a line, nested quotes
and lists included, and its closer has to stand at the same quote depth and
within the list's indent. A pasted margin of other spacing counts where spaces
would, so the non-breaking-space fence runs on --input too, except that four
spaces at the very start of a field value or JSON string still reads as a
fence, since those readers trim first. An indented block isn't prose, because
a tab and four spaces are still an indented block rather than a fence (64 api,
65 issue), while indented text after a paragraph runs. A heading frees the
shape and the number under it, not the strings of a strict container on the
api routes: # t, a blank line and [1e999] runs, while the same heading over
[\"[1e999]\"] exits 64 there and the body runs. The other markers' blank lines
don't free the document under them. A whole input
that's one container is a document however its keys are joined
({count: 2}, {data-x: 1}, {'a': 1}, {3:2}), while the same containers
closing into prose or carrying a label run. A quoted
reference standing whole as a mapping value reads as config, which
gives the canonical Actions step back, with: {token:
\"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0} and env: {TOKEN:
\"$TOKEN\", CI: \"true\"} included,
a line or HTML comment inside that flow included, although a
/* ... */ block there still refuses at 64 as a field file, while a shaped literal under the
credential's own name refuses and one under any later name of its own
runs and remains in the audit (SHA: and OTHER: both ran). All quoted flow doesn't run: a
literal default, material concatenated beside a reference, a reference
in an array or a complex expression, one under a credential-named
container and clean flow without a reference keep refusing on api
routes. A prose answer doesn't stop the guard
inspecting: the escapes decode wherever they stand, in a prose container,
a table, a fence or behind a heading, so only a decoded run past the
limit counts and clean prose doesn't pay; a run split across two strings
or joined with a + isn't one run. A number outside the finite range
refuses alone or in an opening or mismatched container ([{] 1e999]),
where a sentence or a fence mentioning one runs. Two dots are a range or an
ellipsis rather than a fraction, and a dollar sign is money, so [x, 1..1e999],
[...1e999], 1..-1e999 and [costs $1e999] refuse where x.1e999 and v1..v2 run,
the digits answering for the edge behind both. Hex, binary, octal and
underscore-separated literals answer beside decimal through one number scan
the shape reader and the walk share. A fraction and a binary exponent belong
to a base literal, so [x, 0x1.8p9999], 0x1p1024, 0b1.1p9999 and 0o7.7p9999
refuse while a bare 0x1.8, 0x1.8p3, 0x0p9999 and the exact f64::MAX in hex run,
and underscores go where Rust allows them (1__000e999, 1_e999, 1e_999, 1e999_,
0x__1p9999). An underscore opening the token or behind a dot isn't a number in
any language this reader follows, so _1e999 and 1._5e999 are the stated price.
A word character in any script makes a number part of that word, so 1e999µs,
1e999_ms and 0x1p9999ms stay words, but spacing answers first: a Hangul or
Egyptian blank inside a loose container separates [x,<U+3164>1e999] exactly
as the same blank in front of one does, where the interior spelling travelled. An apostrophe isn't
a quote at either end beside that, and an address isn't a comment: where an
elision stands in front of a plural possessive - [x, 'tis, 1e999, users'],
[rock 'n roll, 1e999, dogs'] - the reader doesn't pair the two, while neither
end decides alone, so 'tis 1e999 today' stays a string somebody quoted. A
protocol-relative authority answers as an authority, in every spelling one
takes: an international, emoji or percent-encoded host (//café.com, //中文.com,
👩‍💻.com with its sequence kept whole, a bare emoji item included), userinfo, a
port, a bracketed IPv6 host, a path, query or fragment, and a bare intranet
host standing as a list's item. The pictographic class is its blocks rather
than the Emoji property point by point, so a trigram reads as a host where it
stands as one, where currency, mathematics and a plain arrow don't. A run of slashes is one marker or one
path however long it is, so [a///b, 1e999] doesn't hide the number and
$TOKEN///old joins the glued bargain below, and a balanced bracket pair
belongs to an address's path, which keeps a parenthesised title, an IPv6 host
and a URI template inside one address. [don't, 1e999, can't] and
[https://example.com, 1e999] refuse for the number, while a number genuinely
in a string or a real // or block comment runs. Quotes need a string token's
boundaries - curly quotes nest, a Python prefix counts, backticks run across
lines - and the walk reads an address rather than skipping it, a marker in a
path included. Inside a container it asks the shared reader only about // and
/* */, since those are the comments a container can hold; its opening position
takes the whole marker list above, so [1 # 1e999] refuses in its ;, %, --,
<!-- --> and (* *) spellings too, and a number between a nested block's first
closer and its matching one stays inside the comment. The prices sit where the
ambiguity does: a
single-quoted phrase opening with an elision and closing on a plural refuses,
an elision the reader's list doesn't know can still pair with a possessive,
[x,//note,1e999] refuses at 65 because a comment tight in front of a comma
looks like a bare host as an item, where // note and //note with words behind
it still comment, and a quote or an angle bracket ends an address, so
[https://e.com/'a'/*,1e999] runs. ['1e999'ms] and ['users' 1e999'] refuse for
a number meant as text, and the bare [\"/*\", /* 1e999 */ 1] refuses for its
content shape rather than the number, since the prose spelling runs. A string's contents
aren't numbers on their own, so {\"a\":\"1e999\"} runs, but a string that
opens as a container answers for its numbers, so
{\"body\":\"[1e999] is what it returned\"} refuses. Two refusals get wider:
a number behind a mismatched container, since nobody can name where it
ends, and the strings of a plain container closing into prose, so
[\"[1e999]\"] tail refuses where it travelled. Every copy of an api input or field
answers,
measured by the largest copy under each key, while a scalar flag
elsewhere keeps pflag's last occurrence. Sixteen stringified levels
aren't reachable, since the 8,192-byte limit answers first: a clean nest
runs at nine levels (4,173 bytes) and refuses for size at ten (8,276),
and [] in arrays runs at eleven (4,118) and is too big at twelve (8,216),
with more text reaching 8,192 bytes much earlier; the bound is defence
in depth. Every --input and field file is inspected
on the snapshot (past 1 MiB refuses, one stdin read for --input - and @-
together), and an api source meets the credential check first, so a
shared shape is 64 there and 65 in a non-api body or for size, escapes
and opening numbers; there's no guard-only JSON5 shape any more.
Each assignment answers where it stands, in the spellings the reader knows
rather than every format: canonical YAML, TOML and INI, a second shell
assignment, sudo and declare -x -r, command lines, set -x, os.environ,
flow mappings, block scalars, anchors, plain multiline values, //, /* */,
<!-- --> and -- comments, .netrc, Dockerfile ENV and a Markdown code
block, with token=\"\"FAKE-... looked past its empty concatenation and an
undefined YAML alias refusing by reference. References and reports run:
token: ${{ secrets.GITHUB_TOKEN }} in quoted flow or a block, $TOKEN,
Token: expired, YAML False/no/off, a Python KeyError: traceback
(key_error_data still refuses, although error labels carry the price
generally: ValueError:, Error: and KeyError: all travel and stay in a searched
audit, since a hash-shaped cache key can't be told from a secret named one
with, while TokenError: and AuthError: refuse as data and travel in a search
scrubbed; export TOKEN=$(gh auth token)
stays expressly priced), and a value-aware id-token: write in a
field file, a raw body, a JSON mapping and a JSON string, while
id-token: hunter, a shaped comment beside write and id_token refuse. A
JSON permission reads its whole string, so {\"id-token\":\"write\\nFAKE-...\"}
refuses rather than stopping at the newline. The scheme reader finishes the
curl question in either direction, so curl -H \"Authorization: Bearer
$TOKEN\" runs, Basic $CREDENTIALS and Token {{ env.TOKEN }} beside it,
while a shaped value behind the scheme refuses. Bearer $TOKEN beside
https://api.example.com/x?sha=abc123456, a bare ?per_page=100, a URL fragment
in a field, a parenthesised Wikipedia title behind a reference or a status
word, and 'Bearer ' + os.environ['TOKEN'] run too. Template literals and
f-strings joined the concatenations that run - a template Bearer
${process.env.TOKEN}, f-strings over os.environ, 'Bearer ' +
vault.read('token') and 'Basic ' + base64.b64encode(creds) - while a shaped
literal inside the call refuses, and neither process.env['TOKEN'] alone nor
vault.read('x') is a token value this reader accepts. Neither are
${TOKEN#prefix}, ${TOKEN:0:4} or ${TOKEN:-$OTHER}, which refuse at 64. A
Windows %TOKEN% isn't a comment at either percent, so token: %TOKEN%, sha:
abc123456 runs, and listed programs carry their ordinary arguments beside a
key now, as shapes rather than as the examples somebody named: python3
--version and script2.py, curl --http1.1, --tlsv1.3 and --socks5, docker run
python:3.12-slim, node:20-alpine and postgres:16.2-alpine3.19, ubuntu22,
ubuntu2204, python312, openssl3 and sqlite3, x86_64 beside the other architectures builds write,
sha-256, tar --file=backup2024.tar, ssh -o StrictHostKeyChecking=no, make
--jobs=4 and gpg --keyserver hkps://... run beside a reference or a status.
Both sides of every punctuation mark answer beside that, because judging one
was the same bug in the other direction: token: $TOKEN python3 FAKE-...:20,
token: expired FAKE-...=no, oauth 2.0 FAKE-...:20, abc123456:20,
syntheticsecret1.2 and python:FAKE-... refuse, in a comment and a header
included, since a plain key shelters nothing shaped and a shaped key is
sheltered by nothing plain. A shaped key hasn't introduced a field at all
either, so token: expired, FAKE-...:20 refuses where sha: abc123456 keeps its
bargain. The edges stay named: a bare abc123, elasticsearch8.11 and sha123456
keep refusing, because the families and architectures are finite sets.
Mixed-case base64 answers in every component of an atom, so oauth 2.0
dXNlcjpwYXNz and token: expired dXNlcjpwYXNz refuse where only a scheme's first
word did, while base64 that happens to read as a CamelCase name travels, which
is the price of GitHubActions running. A raw --input body isn't a place
for prose beside that, though, and refuses the
address spelling, and quoted-key JSONC remains uninspectable. Angle brackets, an error
message and a template don't excuse a shaped literal
(<FAKE-SYNTH-123456>, ${TOKEN:?FAKE-SYNTH-123456}, {{ FAKE-SYNTH-123456
}}), though <your-token> and a password that's really expired travel.
Furniture doesn't end the value question, because a per-line index reads
comment spans beside introduced assignments, so a comment hasn't
introduced a field in any marker. One reader draws the boundary for
the call, both scrubbers and the number walk, its opening position included: a
block marker opens a comment wherever it stands outside an address, and a line
marker opens one unless the punctuation is plainly doing another job - an
address, a marker glued to a word character on both sides (a//b; $ isn't one),
a run of slashes as one marker or one path, -- behind a known program on its
line, or a tight ; introducing an assignment, although a spaced ; is an INI
comment. The order is the rule for a flag, since a flag in front of curl is
still a comment although the line names curl. A block nests as above, so a
shaped word between a nested comment's first closer and its matching one
stands inside the comment, a C comment with a field there and a stray closer
behind it paying that price honestly; a line comment ends at its newline or
carriage return in every marker, and nothing knows quotes. Tight markers refuse and
scrub clean, }/* old, x: FAKE-... */, a bare }# FAKE-..., $TOKEN//
old, %%, --- old, and expired)# among them, beside token: expired #
rotated, old: FAKE-..., Bearer $TOKEN # old, x: FAKE-..., a block
closing lines later, indented continuations and
user?token=expired,x:FAKE-...; under token: ${TOKEN:?required, x:
FAKE-...} refuses, while a bare one runs everywhere with the audit
clean. {token: expired, /* build */ sha: abc123456} runs the other
way, with <!-- --> and (* *), every separator, chains and a next-line
block, although a shaped word inside the block refuses. A shaped word
under its own later name outside a comment stays that field's data,
in a URL query too, where nothing of it stays in the record. The
boundary charges ordinary text: $TOKEN//old, x: FAKE-... runs and the
record keeps the word, since a marker glued both sides belongs to the
word, while 100% done, a glob, an unlisted program's long flag, C# and
a YAML --- on a credential's line read as comments and refuse. The neighbours
the exact rule predicts belong here too, since nobody priced them for a round:
a tight semicolon cut doesn't recognise ;sha->, ;sha:=, ;café= or ;@scope=, so
those shapes refuse at 64 beside a credential, while ;2fa= is a credential key
anyway; f(*args), print(*args) and (*p).x run bare, and f(*args) with a shaped
field behind it refuses; #sha=abc123456 refuses where query and matrix
parameters run; https://[2001:db8::1]/x refuses on its own shaped atoms beside
a token, where https://[::1]/x#frag, sha: abc123456 runs; and
//café.com/x?sha=abc123456 beside a reference refuses, although the Wikipedia
title above runs. A
shaped word behind a comma and a colon in a
header refuses, and NOTE: \"# abc123456\" beside a token in a flow
refuses because the comment reader doesn't know quotes. A plain word in
a comment travels, a commit hash beside a key refuses, and a comment on
a later line, after a named field ended the wait, isn't the credential
line's comment, so that shaped word still travels. An unclosed quote
stays open whatever it opened with: TOKEN=\"expired with the value on
the closing line refuses, as $TOKEN and false do. XML comments and processing
instructions
can hold a value, although a shaped XML id=, a plain value after an
unlisted wrapper and a bare comment with no key travel. Any named auth
scheme counts, Negotiate, NTLM and a Digest read whole in any parameter
order included, a shaped descriptive pair (qop=FAKE-..., scope=,
algorithm=, type=, charset=) beside response=, while the realm alone
still doesn't answer. basic checks, oauth flows, jwt tokens and x: basic
checks run in a field and the audit, and so do oauth 2.0 flows, kerberos 5
tickets, ntlm v2 hashes, basic 401 errors, digest sha-256 and digest sha256
hashes, jwt hs256 tokens, basic utf8, oauth flows:, jwt tokens/claims, basic
(checks), basic checks—fast and basic café. The families came hyphenated only
at first, so hs256, how a JWT algorithm is normally written, refused where
hs-256 ran; sha256, md5, krb5, ntlmv2, base64, x509 and HS256 answer through
the same family test the atom reader uses, in any case, and every part of a
joined word answers on its own.
Capitalisation draws most of the line for every scheme in the named set the
guide lists whole, since headers write Basic and sentences don't, and the word
behind a lowercase scheme draws the rest: lowercase letters in any script
joined the way prose joins them, a number of at most four digits, a dotted
release, v2 or a family with its number is prose. A lowercase scheme with a plain word travels
in a field (basic hunter runs), a shaped or base64 mixed-case value refuses, a
capitalised scheme refuses however plain (Basic 401 errors, x: Token hunter
behind a colon or =), a tab behind token keeps refusing, and a real header
knows no prose, so Accept: oauth 2.0 flows refuses. A scheme in text answers
for the spacing behind it and the line its value stands on: spacing in the gap
can hold newlines, so a scheme with its value on the next line refuses, while
oauth 2.0 flows over a commit hash and Bearer $TOKEN over a sha: line run. A
backslash continues the line, and a comma continues a paired value, so a
folded Digest answers whole in the call and the scrubber alike. A bare shaped
word on the line under a finished scheme value travels all the same, and a
Digest whose comma folds onto a sha: line refuses. An empty X-HTTP-Method-Override: runs. A bare brace
meets GraphQL's grammar rather
than a character list, so an email, a nested labels: mapping, an
ellipsis, a shell brace group and quoted keys meet the config reading,
comma-separated key-colon pairs are a mapping, and query: {token: ...}
is a config key. Aliases and variable uses stay what they are, and a
default that actually feeds a credential argument refuses. A fragment
belongs only to the operations that spread it, so a two-operation
document runs where A's default never feeds the argument only B
reaches through ...F, and the invalid two-hop $y: String = $x refuses
rather than travelling; benign defaults run. A comment there is a
travelling limit: don't put a credential in one. The alias price is
wider than alias-only: commas between selections that are all aliases,
or no furniture and any alias ({a: b c}), meet config under a key that
doesn't say query, while a bare selection beside aliases and furniture
gets the GraphQL reading. Raw --input text
stays stricter than a field value, since that file is the request itself.
A shaped or quoted credential doesn't travel for standing in a sentence,
although plain words around a plain word run. The honest limit is that an
unquoted passphrase of plain words on one line, a GraphQL comment, a body
sentence, a plain word in a comment and a token alone in an array can
still travel, a bare escaped stringified credential under a heading or a fence
beside them (the plain object and a strict container holding that string
refuse on an api route, where clean JSON under a heading is prose on body,
title, gist, workflow and recover routes; the bare string's audit stays
clean). An escaped named credential needs its route beside that:
[\"{\\\"token\\\":\\\"FAKE-...\\\"}\"] # note refuses an api route, while the
same text as a search query keeps the value in a searched audit. Gh's own
search commands never refuse a credential: the query travels, a named one runs
scrubbed, and a bare shaped comment remains in the searched audit, while gh
api on search/... refuses a named one at 64 in endpoint, field and --input and
scrubs the bare comment. Shipped tests carry a named set of those spellings in
search issues, an api search field and a field file - KeyError:, ValueError:
and Error: staying in the searched audit, TokenError: and AuthError: travelling
scrubbed while they refuse as data, escaped and literal spellings, a bare
comment and the value alone, with two ordinary tracebacks beside them more narrowly, an
exit in the search and an exit plus a start as a field file, without the api search seat
or a check that the fake held their text - which an earlier version of these documents
claimed before any shipped test named ValueError: at all. The other search commands, an api search endpoint or --input, a GraphQL
search variable and the rest of the api routes still answer through probes. An endpoint, header or
positional value reads through decoded %0A, %0D and literal newlines,
so user?token=expired%0A... refuses where a real &sha= ends the value
and hello%0Aworld runs, although a spaced ; after a decoded newline
still comments. Spacing isn't pricing's alone beside that, because one spacing
definition serves the classifier, the credential readers, both scrubbers, the
loose reader and both wide decoders, and the places that split text into words
ask it now too. That last clause is the fix: the predicate was one for a round
while the scrubbers split on White_Space, so a literal space in repo clone
https://github.com/o/r?x=Bearer FAKE-... put the value into the refusal record
itself and token<U+200B>FAKE-... was one word to the named pass, where the six
invisible characters before them had leaked a refused value the round before.
Any spacing introduces a named value, a target's query or fragment goes whole
with the rest of its own text - see https://e.com/a#section and details records
only the address where that text is one argument, although the next argument
keeps its words - and an authority whose @ stands behind spacing stays one
token, while a plain spaced password with no marker beside it isn't a span any
reader can name. A + inside a query counts as the space a query spells with it,
Digest pairs, %2B and a link's query in a header or a field included; only a
query is that seat, so a path, a matrix parameter, a fragment, a header
carrying no query and a field's own q=Bearer+... keep their +, and Accept:
Bearer+FAKE-... travels. A scheme separated by a zero-width space, a bidi
embedding or a Hangul blank refuses where a space would and doesn't stay in
the audit either. The header's scheme readers see the decoded value beside
that, so
Bearer%20..., %09, %0A and %0D refuse, a whole-text scheme in a field or raw
input refuses across its decoded newline, and an unnamed scheme in an endpoint
query is scanned too, so user?x=Bearer ... refuses where user?x=oauth%20flows
runs. Config lines keep the line their value stands on, folded pairs and
backslashes aside. Only a target carries the strict scans' 1,024-byte bound,
and an earlier version of this help let it read as the endpoint's alone: every
place read as a target carries it, api endpoints and clone, homepage, gist and
search/issues targets among them, so the bound stays there, headers, a clone branch and positionals are
unbounded, and field, raw and inline values refuse at every length through
their other readers. The scans trim a value's opening spacing and then examine
its first 1,024 bytes; opening spacing doesn't spend the bound, a decoded
newline doesn't end the value, and the turn counts bytes, with a character
whose first byte stands inside the bound inside it whole, so an é whose first
byte is the 1,024th refuses where one starting at the 1,025th travels. Config
lines and the scrubber have no such bound now, the old 2,048- and 8,192-byte
caps being gone. _method=expired DELETE
travels only in data and _method=\"\" # DELETE in data, raw --input and
a note header, while a direct field, an endpoint or a direct JSON,
TOML or XML key refuses either - the same
passphrase indented onto the next line can't - and issue and
pull-request body files meet only the content guard,
so a token in an otherwise clean one isn't refused for being a token.
Config's --host and a clone's git-flag values answer as targets or
credentials, a bare secret@evil.example/o/r included, and the proper clone
branch through -- --branch refuses. Flag values on a command nobody modelled as a target travel beside that,
and that's the scope rather than a reading nobody widened: a target
command's parser already answers for the flag values it consumed, while
pr create --head token=FAKE-…, issue list --author, release download
--dir and run list --branch run with clean records. A homepage in either
its long or -h spelling, a TUF root and an OIDC issuer meet the target
credential reading without a host judgment, a bare single-label target
included. --cert-identity and its regex get their own readings: a bare email
runs again, a path, port, colon or query brings the target reading back, and
a password refuses in the pattern too, while FAKE-SYNTH-123456@intranet and a
token-only authority inside the regex run, because nothing can tell them from
what the flag names. A git credential request is read whole for get, store and
erase alike, only a clean one replayed byte for byte, so storing a password
through git can't run here. Checking a token or setting a webhook's secret
happens by hand for the same reason api data refuses in the spellings above,
not because no token can ever be typed as prose. A
gist name counts as the host beside it, and a positional counts by the
place it stands in, so a clone's directory or a skill path isn't a
target, unless an empty word or a bare - uncounts the places, when
every positional answers in both readings and every api positional
counts as an endpoint. A word past the judged places answers in both
readings too, and a plainly URL- or host-shaped word answers on any
other modelled command whose positionals aren't text, a run, a
release, a workflow, a codespace, browse and a project included;
search queries, bodies, a variable's value and an autolink's tracker
template stay text. An
unambiguous target flag is judged wherever it stands on a modelled
command, so `search issues --hostname tenant.ghe.com` refuses; only
--template and --source keep their scope, since a Go template and a
local path share those names. Plain http refuses
wherever a target stands, as do a clone's git --config/-c,
--template, --upload-pack/-u or --bundle-uri and a second repository
where its flags belong, which can retarget the fetch or replace what
runs for it, and a credential header, which gh would let win over the
environment. A flag gh-paced doesn't recognise before the command is
complete refuses too, because cobra strips it while it looks for the
command (put flags after the command); so does an unknown flag on a
modelled command, which may take the next word and shift every place
after it, and an empty word, a bare - or a bare --version below the
root before the command is complete. A newer gh flag stays unusable
until the tables name it, while extensions keep their own flags.
`codespace ports -c name forward 8080` refuses too, since ports is the
one runnable group; put the child first and its flag after it. One
endpoint normaliser cleans backslashes, empty and dot segments and
their percent escapes before the admin check or any record sees one.
Every spawn drops GIT_* apart from a short exact allowlist for the
index, prefix, discovery bounds, terminal prompting and commit
identity, SSH_ASKPASS included in the drop, beside the certificate and
TLS families and shapes the sweep knows: SSL or TLS governing a name
(CROSSLINE_DIR survives, since its letters govern nothing), OPENSSL_*,
CURL_*, GNUTLS_*, X509_*, keylogs, GODEBUG and a CA or trust store by its
components, glued or separated and in either number (CA_FILE,
MY_CA_PEM, TRUSTSTORE, CABUNDLE, TRUSTANCHOR, CA_BUNDLES, TRUST_ANCHORS,
CA_CERTIFICATES, KEYSTORES). Code loading answers by named
family whole - PYTHON, PERL, RUBY, NODE_, JAVA, CARGO_, RUSTUP_, NIX_ and
their kin, PYTHONPATH and a harmless PYTHONIOENCODING together - and Go as
GO_, a digit, CGO or a known Go word (GOPROXY, GOPATH, GOFLAGS, GOAUTH,
GOTELEMETRY), so GOLD and GORILLA stay and a Go variable built from a
stem nobody has used yet would stay too. A code path fails closed on its
last component in either number, so AWKPATH, NIX_PATH, FOO_PATHS,
MODULE_PATHS and an unlisted FOO_PATH go with CLASSPATH. Hooks and code
directories answer in either number, glued or separated, in any case
(FOO_HOOK, FOO_LIB, PLUGINS_DIR, MODULES_DIR, MODULES_HOME,
PLUGIN_CACHE_DIR, PLUGINSDIR). Those owners reach past plugins and
hooks: scripts, binaries, runtimes, compilers, packages, vendors, code, tools
and trust anchors go in either number, as a directory or a home, interpreters
to assemblers beside them, and apps, programs, software, services, installs,
venvs, classes, jars, functions, macros, keys, secrets and credentials joined
them in either number too. An indexed directory or home counts (GEMS_DIR2,
TOOL_HOME2), as bare TOOLS, GEMS and CODE and the _TOOLS, _CODE and _GEMS
endings do, while transcripts aren't scripts and a short glued owner answers
whole or not at all, so ACMEBIN_DIR and its kin stay. That's beside preload and startup shapes, SHELL,
the whole
LD_/DYLD_ loader family and the shell startup files; PATH, DATA_PATH,
MY_OUTPUT_PATH, FOO_HOME, PROJECT_HOME, DATA_DIR, CACHE_DIR, SOURCE_DIR,
BUILD_DIR and TARGET_DIR stay, since choosing where a checkout sits
doesn't choose what code runs,
and GH_PATH
is deliberately kept despite the shape, because it's how an extension calls
back through the wrapper. That's the named families plus those shapes, not
every stack anybody might install. GitHub token aliases answer by meaning:
a GitHub word anywhere in any run beside a credential goes (GHCR_TOKEN,
ACTIONSTOKEN, MY_GHTOKEN, githubtoken, GH_KEY, GITHUB_SID, and RIGHT_TOKEN
as the price), while GHOST, GITHUB_ACTIONS and ACTIONS_CACHE_URL stay and
there's no generic *_TOKEN sweep. GH_DEBUG and its kin, which log headers,
and the browser and pager programs go beside them. A prepared .git/config
can't arrive through GIT_DIR; gh keeps its own pager and
browser defaults through the pacer. Discovery therefore comes from
the working directory alone: a hook exporting GIT_DIR, and a bare
repository named only that way, won't find its repository here, and
the traces don't reach a clone. HOME, XDG_CONFIG_HOME, XDG_DATA_HOME
and GH_CONFIG_DIR stay, and every one of them is a per-invocation
variable: a caller can point any of them at a different standing
configuration for one call, gh's aliases, git's global config and a
certificate authority named there included, so that configuration is
the caller's own rather than something the pacer proved. They stay
because gh-paced reads the same config to resolve the call; dropping
one from the child alone would judge one config and run another.
SSH_AUTH_SOCK stays too, so an SSH clone authenticates
through a key rather than the proved token, which the guide names as a
limit. Every child also sees the settled identity in GH_PACED_ACCOUNT,
GH_HOST and GH_TEAM_HOST alike, whatever the ambient copies said.
Cobra's __complete and
__completeNoDesc refuse as well, since their dynamic completion
callbacks may call the API on the words embedded in them. What isn't
on the command line isn't judged:
an api_host or http_unix_socket already standing in gh's own config,
which gh-paced doesn't check, an installed extension's or skill's
recorded source, submodule remotes and an attestation oci:// image's host,
and ssh flags after a codespace's -- (see Limitations in the user
guide). GH_PATH is another limit of a direct call: gh-team pins it to
itself, so an extension calling back through it is paced and judged
again, while gh-paced alone isn't a gh-shaped entry point and can't, so
direct callers should set GH_PATH to their account wrapper. A same-host
URL spelled with a trailing dot or a default port in a positional, or
a --hostname like it outside api and attestation, may also receive the
placeholder rather than the real token, since only those two commands'
hostname values are rewritten. Identity is
never discovered from GitHub, the active account never answers for a
configured one, and the login has to be a non-expiring one, since nothing
here refreshes it. `auth login`, `logout`, `refresh`, `switch` and
`setup-git` refuse, as does a `config get` or `config set` that reaches
identity state or carries an extra word past its key (and a set's value)
(`config get oauth_token` prints the active login's token),
because they print, move or rewire shared stored state;
`auth status` gains --active beside the configured host (without it gh tests
every known account), `auth token` gains the host and account, and a token
read without --no-refresh is paced as a WRITE.
Local calls drop all four token variables, as gh-team already did, so a
direct call means what a wrapped one does.

gh's output passes through unchanged, including anything gh prints that
contains a credential (`gh auth token`, `gh auth status --show-token`, the git
credential helper). stderr, and stdout for `gh api --include`, are scanned for
GitHub's refusals as they stream. The audit log records a short summary of
each call (class, cost, command, and arguments with inline bodies replaced by
their sizes, headers dropped and credentials in URLs or named in the shapes
above scrubbed over-approximately, with the call's spacing definition and a
percent-decoded pass, so the six invisible characters that leaked a refused
value don't any more: schemes in any Digest order, a folded Digest whole
because both scrubber sites take the call's span, with a shaped descriptive
pair, a shaped word in a trailing comment (a comma
inside it, a flow mapping in front, a block comment closing lines
later, thousands of words in front, since the old caps are gone) or
behind a marker, tables, .netrc, block scalars and anchors included);
it holds no request bodies and no environment. A pushback's
audit detail names the reason and the cooldown the scanner itself called for,
since a late signal may drop the banner's words whole and the state files
alone can't always say whose scan set the pause. Free text such as a
query, label, branch, path or caller tag inside its charset is still
recorded as spelled where nothing names a credential in it, while a literal
\\u0074oken: stays in a searched audit and error labels such as ValueError:
and KeyError: stay there too. Gh's own search commands never refuse one, so a
named credential there runs scrubbed while a bare shaped comment and an
escaped named credential in a search query remain in the searched audit in
full; don't put a credential in one. An api search route refuses a named one
and scrubs the bare comment beside that. Shipped tests pin
the escaped limit on the five api routes and one named set of shape and
credential joins on title, gist, workflow, recover and stdin routes as well as
api data, thirteen routes in all, five api and eight prose, with the
credential joins splitting there on purpose. The set is the plain container
with a comment, the quoted Actions step, furniture, NDJSON, a mismatched
bracket, a comment comma and a shaped flow literal, beside the joins the table
gained in that round, which were the previous round's neighbours rather than
its own, whatever this help said at the time: a loose container's label, a
fenced Log: line and a closed block between fields run everywhere, [don't,
1e999, can't] refuses at 65 everywhere, and the unfenced Log: line and a shaped
word behind a tight marker pay the api price while prose carries them with the
audit clean. That round's newest neighbours - ranges, elisions and hosts, the
marker, fence and wide spellings, scheme spacing and the bound's routes -
answer through unit tests plus probes that crossed the routes. This round's
content joins stand in the table itself, and the exact cases are worth naming
rather than letting content do the work. Five shapes refuse at 65 on every one
of the thirteen routes: a hex float ([x, 0x1.8p9999]), a nested block comment
in both markers ((* (* c *) *) [1e999] and /* /* c */ */ [1e999]), an emoji
host ([x, //😀.com, 1e999]) and a Hangul blank, U+3164, inside a loose
container ([x,<U+3164>1e999]). Two ordinary neighbours run on every route
beside them, [x, 0x1.8p1] and (* (* c *) *) [1] - the table doesn't carry a
running /* */ neighbour, an emoji sequence or a Hangul blank in front of a
container - and a second document behind a nested comment, [1] (* (*c*) *)
[2], keeps the api 64 and the prose 65 apart. The thirteen are the five api
routes (input from a file and from stdin, a field file, an inline field and a
JSON body string) and the eight prose ones (a body file and body stdin, a
title, a gist file and gist stdin, workflow JSON and a workflow field, and
recover). The rest of that round didn't join it, and those shipped seats are
narrower than thirteen routes in a way worth stating rather than smoothing
over. Shipped cli tests name their seats exactly rather than distributing behaviours over
routes: only a clone gets both a literal space in its query and a +, a homepage, an issue
URL and -R get the space alone, a gist clone, a run URL, an api endpoint, search/issues
and a header carrying a link's query get the + alone, and a search audit gets a spaced
query; ten shaped atom and base64 cases run as a field file, inline and in a search audit,
--input gets one, a header gets two plus a strict jwt hs256 that refuses there, and the
eighteen ordinary and scheme-prose neighbours run as a field file only; a shipped unit test sweeps all 543 spacing spellings that aren't NUL behind a name in a
field file and the scrubber, behind a scheme in the scrubber, and in a target query in the
scrubber and the target reader, its header cases standing beside that sweep rather than in
it. The unit tests beside the table carry different cases in different readers: the walk
carries the nested blocks, hex floats, emoji hosts and Hangul blank, the shape reader
nested blocks in both markers, a hex float and astral spacing, and both wide decoders
astral spacing, one nested block and one hex float, with no emoji host or Hangul blank
there, while probes crossed the key shapes over the routes. Probes, rather than the table, carry the cli route cross of astral spacing in wide text -
the wide unit test itself ships in both widths and both endiannesses, marked and unmarked,
over body and input sources - beside wide credential reading beyond containers and shape,
since wide prose carrying a plain token: still runs; the scrubbers' word splitting and the
atom shapes on title, gist, workflow and recover routes; a query's + seats beyond the cli
and unit seats just named; and the route crosses of an HTML leftover or stray closer, a
trigram host, an emoji sequence such as a ZWJ family or a flag, and the exact f64 maximum
in hex, whose readers the unit tests price. That isn't a closing list either, since the
gist edit, release notes and editor named next and the other search seats named earlier
rest on probes too. A reader shouldn't
take the new cli tables wider than the routes and cases they name, so the table
shouldn't be read as covering every join this help names. A gist edit, release notes, a secret or
variable value, an alias's or extension's positional text and the editor route
aren't in that cli route table either, so those joins rest on probes there; a
gist edit refused at 65 for every case probed, clean containers included, so it
isn't a route those joins can be read on at all without understanding what gh
would do with the positional first. Every authority the text actually has answers, not the first marker in it, so a finished
link in front of a marked password refuses with clean records in a clone, a homepage and a
searched audit, while a password colon still owns every opening inside the password and no
bound decides how long a marked password may be. Plain words behind an empty colon are a
password only where shaped material stands there or the @ word names a host, a known scheme
needs a boundary in front of its name, and a bare password answers at every colon rather
than the last one; four plain words are still the bare bound that remains. An open query
isn't ended by a nested link, and a list's second link refuses for its own query in every
host spelling, a bare host behind a comma included, where a path, a matrix parameter, a
fragment and a field's own q= keep their +. GraphQL and the curl pair ask the shared spacing
predicate, a command stands by its bare name or basename in every piece a shell or list
separator cuts, and a colon doesn't separate one.

A bare list item's username has no one spelling, because the head test is inverted from the
guard it replaces. That guard listed the characters a name may hold, so
https://e.com/a,user+tag:FAKE-… put its password back into the refusal record, ~user ran as
a homepage, and a bracket in front of a plain name sheltered the password behind it; the
reader asks instead for the one thing the guard was actually protecting, which is a quoted
key with a quoted value. Only a matching quote pair keeps that price — the quote that closes
the head has to open it too, or stand there alone as an escaped named credential leaves it,
and the value has to open and close with that same quote — so {\"a\":1,\"sha\":\"abc123456\"} and
the escaped named credential travel while a stray trailing quote, an unclosed value,
user\":FAKE-…, \"user\":\"FAKE-… with nothing closing it, a mismatched pair, an empty item and
furniture around a name all refuse. Every shaped colon gets asked rather than the first one
beside that, since a furniture-headed colon used to hide the item behind it and a plain
segment in front of the shaped one put a colon in the head, which is why user:x:FAKE-…:xx,
user:8080:FAKE-…, user:::FAKE-…, :FAKE-… and four colons in a row refuse where a time or a
ratio stays digits in each segment it has. Sub-delimiters in any position, üser, user%x,
o'reilly, a CJK or emoji name, a combining mark and a percent head aren't enumerated either,
because nothing about a username is a list any more.

Where the item stands doesn't matter any more, and neither does what stands beside it. The
scan keeps the ranges its authorities took and asks the gaps between them, so an item before
the first link, between two finished links or after the last one refuses with a clean
record, however the later links are spelled and whether they carry ports, bracketed hosts,
userinfo or a %40 tail; asking only the suffix behind the last authority is how a finished
link behind the item first sheltered it. Context may stand anywhere in a tight word, behind
the item as readily as in front of it, and the marks that count are the ones a list, an
address or a path actually uses — comma, semicolon, pipe, ampersand, @, slash and backslash,
?, # and =, with the fullwidth spellings of each beside them — so b.com?user:FAKE-…,
b.com#user:FAKE-…, b.com#user:FAKE-…?x=1, docs？user:FAKE-… and user:FAKE-…,docs refuse,
although a scheme's own slash and query marks aren't company for its colon and a colon
inside a fragment whose segment holds only a query's material is that fragment's. Spacing is
a list too. A link, a bare host or address, a bracketed host, an endpoint path such as
repos/o/r, a separator standing as its own word, or percent-encoded context in front of or
behind the item claims it through as many as four plain words between the two, because the
context itself is the fifth word the reader looks at; five plain words between them travel
and keep the value in a searched record, in either order, and that's the spaced bound stated
exactly rather than rounded. An item in front of its context answers on the same terms, so
user:FAKE-… https://e.com/a and curl user:FAKE-… https://e.com/a refuse, and an opening
inside the item word (user:FAKE-…?https:b.com/docs) doesn't stop the join. Newlines are
spacing in a header and an --input body, CR, CRLF, blank lines and lines of plain words
between included, since a list item on the next line is still the list's item. A field file
still reads lines, though, so a spaced item there is prose until a command stands on its own
line, and an item on the line after a command runs there and as an inline field and a body
file; that's the field's standing distinction rather than a gap in the spacing. An api
endpoint scrubs before it's cleaned as well as after, because cleaning strips the scheme and
host that a spaced item claims through, and https://e.com/a user+tag:FAKE-… used to reach
the scrubber as a user+tag:FAKE-… and record the password the call had just refused.

An ordinary instant, address or UUID answers as an anchored subspan of the core that holds
it, which is what lets a label, a quoted key, an XML tag or a sentence period stand around
one. Judging the core whole made a well-formed JSON log line and an Atom feed refuse
outright; Log: {\"a\":1,\"created_at\":\"2024-01-01T10:30:00.123456Z\"}, a feed whose
updated carries that instant beside a urn:uuid: identifier, ts:2024-01-01T10:30:00.123456Z,
a chained pair of datetimes closing a sentence, an unpadded 9:30:00.123456Z, lowercase t and
z, a named zone and Java's bracketed zone all run now, with the calendar and clock still
asked of the subspan itself, so an impossible date refuses while 99:10:30:45.123456 and
24:00:00.123456Z run on the valid clock standing inside each, and nothing shaped in front of
the subspan or behind its separator travels on the instant's back. A zone index is an
interface name in a list and in a real authority alike, at most fifteen bytes with no list
inside it, so [fe80::1%eth0], [fe80::1%enp0s31f6] and [fe80::1%vlan100] run where
[fe80::1%eth0-FAKE-…] and [fe80::1%eth0,user:FAKE-…] refuse as a list item and as
https://[fe80::1%eth0-FAKE-…]/x too, and a shaped word where a host belongs behind a colon
(10:30:45@FAKE-…, doubled sign included) doesn't stay in the record for being a host. The
prices beside those are worth naming rather than smoothing over. A Content-Digest carrying
two algorithms refuses, as the one-algorithm spelling does, because shaped material behind a
colon in a list is the claim and a digest isn't a name this reader vouches for. A link
followed within four plain words by commit:3cda9943ff3f or host:buildhost030 refuses for the
same reason, since a labelled sha beside a link can't be told from a password beside one,
while and/or commit:3cda9943ff3f passed, Results, commit:3cda9943ff3f passed and hello,
host:buildhost030 is up run, because prose punctuation isn't a link; o/r user:FAKE-…, and/or
user:FAKE-… and Results, user:FAKE-… travelling is the other half of that bargain, since one
slash between two words isn't a link in either spelling. A shaped word with no colon at all
stands as a price of its own: https://e.com/a,FAKE-…, a shaped path, a shaped host and docs
FAKE-… travel and stay in a searched record, since a commit sha in a path is the honest
version of the same word, although shaped material behind an instant's separator or in front
of one is still the segment's and refuses the way a single colon's segment always held it.

An accented line isn't a panic, a dotted suffix isn't a hang, and Java's bracketed zone runs
where these documents say it does. The instant reader extends its 96-byte window to the end
of a character that starts inside it, the way the 1,024-byte bound already reads one, so x:
üü… in a field file or an --input body stops taking the pacer down before it writes any
record; the other fixed-byte slices in the crate were audited beside it and were already
guarded by an ASCII prefix, a digit or ASCII check, a byte slice, get, or a boundary walk of
their own, so that window was the only reachable one then; a colon search a later round
shared across signs sliced its own 96-byte window the same way until it learned to read the
bytes, which the tail paragraphs below name. The same reader judges a candidate before
anything behind it and answers the shaped question about a suffix once per trimmed range,
since hundreds of candidates nobody had judged each re-read the same long suffix, and a
valid clock in front of a run of parens would have kept much of the constant through the
reordering alone. Through the release binary the 40 KB dotted token went from 31.741 s to
about 0.06 s in a field file, with the bang and timestamp spellings beside it, and the
dotted, clock and paren shapes now stand in the charged table against the 64-times bound,
where the counter would have caught them at once. Java's zone needed three seams closed
rather than one: the furniture trim took the closing bracket off before the branch looked
for it, the slash inside the zone cut the core in half, and a labelled value lost its
bracket to a trailing trim, so 2024-01-01T10:30:00[America/New_York] now runs alone, behind
a link, with a fraction or an offset, labelled, quoted, chained and closing a sentence. The
name answers to the tzdb's shape rather than to a list — a known continent, legacy US/ and
kin included, in front of at most two capitalised components, the Etc/ offsets, an offset
zone, a lone country or short abbreviation, and the digit-bearing singletons that really
exist — so America/Argentina/Buenos_Aires, America/Port-au-Prince, EST5EDT and Factory run
while [America/FAKE-…] and a name with digits in it meet the ordinary shapes again. The
spellings Java prints run beside them: a dated instant with no seconds, a meridian offset
zone such as [GMT+01:00], and the seconds a historical offset carries,
1880-01-01T10:30:00-00:25:21[Europe/Dublin] among them, since a dashed date's year is the
calendar's alone where a compact date keeps the bound a digit run needs. A comma fraction
isn't Java's own spelling, but the dated grammar already read it whole, so a list and a
glued colon answer the way the instant alone does. One offset reader serves the clock, the
dated atom and the bracketed zone, and it doesn't call 10:30:45+99 a clock whole; an offset
past fourteen hours isn't one either, so a +15:00 or +14:30 instant refuses in a list
although Java itself allows eighteen, and an impossible date, an unclosed bracket and shaped
material inside the brackets, behind the close or behind its separator refuse with them.

An escape is context in any spelling, and furniture doesn't hide a host. The spaced reader
used to decode a word and ask whether the result held a list mark, which is how a%3Ab
user:FAKE-… travelled beside an a%2Fb that refused, with the api refusal keeping the value
in its own record; it reads the spelling now, so any percent escape counts whatever byte or
nesting it carries, beside %u, \\u and \\x, an HTML character reference named or numeric,
and the short escapes, a\\nb and a\\\"b included, while a percent sign doing a percent's
ordinary work (100%, 50%off, %TOKEN%) stay prose, while a regex's \\d standing alone is
context outside prose (\\d user:FAKE-… refuses there) and only the glued x\\d ran. A word
also answers for the pieces its furniture and list marks cut it into and for a host behind a
colon in one of them, so (b.com), [b.com], \"b.com\", <b.com>, **[::1]** and
[link](example.com) refuse the way b.com) already did, where (docs), [1] and (o/r) cut into
pieces that are still prose. localhost is the one single label that's a bare host, in any
case and with a trailing dot, a port or a path behind it, because no reader tells myhost
from a plain word without refusing prose. Non-percent escapes don't stop at context either.
One decoded reading answers wherever percent did, so a colon or a sign inside the item —
user\\u003aFAKE-…, user\\x3a…, user&#58;…, user&colon;…, a fullwidth colon or sign,
token\\u003d… — refuses or scrubs the way token%3D… always did, nested however the families
mix. Only structure decodes in it, so a letter stays in its escape and a literal
\\u0074oken: and a raw fullwidth key keep their prices, while ordinary entities in a field's
prose meet the same readers the punctuation would have met, which is what keeps a docs
sentence with &amp;, &mdash;, &#39; and %20 running. Compatibility marks answer for the
punctuation they spell whole, so a fullwidth ＆ isn't a list somebody has to remember beside
， and ；.

The joins beside those contexts answer on the same terms, in the call and in the record
alike. A backslash-continued command is one shell command in every seat: the reader joins a
group holding a command it knows, tight where the writer left it tight, a fold right at the
colon included (curl https://e.com/a user:\\ with the value on the next line refuses clean
in a header, a homepage, an api endpoint, a clone, a gist, --input, stdin, a field and a
searched record), where a plain newline after a command, a blank line, and folds that aren't
one command we know — gh and echo among them, beside a Windows path, LaTeX and a Markdown
hard break — don't join, and an ordinary fold keeps its backslash and newline in the record
exactly as written. A header keeps the mark its value opens with, so Accept: =user:FAKE-…
and ==user:… refuse where every other seat already did. An unnamed colon claims the shaped
word right behind it whether it stands alone beside a context (https://e.com/a : FAKE-…) or
glued to one ((b.com): FAKE-…, [localhost]: …, a%3Ab: …, b.com:8080: …, Java's zone and its
comma fraction), because the glued colon asks the spaced colon's context question now rather
than a narrower target test, and a host joined to its item by the colon itself
(b.com:user:FAKE-…, example.com:3cda9943ff3f standing alone) answers from the word's own
pieces. A shaped host behind a sign in a list refuses in every separator, empty and doubled
signs included — https://e.com/a,user@FAKE-…, ,git@FAKE-…, https://e.com/a,@@FAKE-…, b.com
@FAKE-… — and an empty sign is claimed by a link, a host, a pin or an instant behind it as
readily as by one in front, since a tight list says the same thing in either order; ordinary
addresses, numbered hosts (buildhost030, server2024), profile paths and mentions in a list
keep running, because an empty sign needs machinery beside it rather than another mention. A
target command's parser also answers for what it consumed: a shorthand it doesn't give that
meaning, a git branch, an upstream name, a template token a boolean letter stood in front
of, the api parser's method and bundled token, and a clone's directory and its -- spelling
all meet the reading a target gets, so -b.com user:FAKE-…, -https://e.com/a user:FAKE-… on
the api line and repo clone -- -localhost user:FAKE-… don't run in one seat alone. Text
keeps its exemption by meaning — a long name wherever it stands, and a shorthand only where
this command gives it the text — so an edit's body, a view's template spelled as itself and
a label name don't become targets. The record had its own half of most of these, and it
merges the raw join with the decoded one now, holds the shaped word behind a trailing sign,
and drops what an item claims beside a redacted dash-headed argument, so a spaced escaped
colon (b.com %3A FAKE-…, %253A included), localhost @ FAKE-…, [fe80::1] @ FAKE-…, a spaced
query, fragment or sign, and a cross-argument item a marker hid no longer keep the value in
the very refusal that refused it.

A pinned revision runs where people quote one, because the shaped-host claim took every
@<hex> pin with it at first. Hex is shaped on its own and a slash, a comma or a scheme gave
the sign its context, so - uses: actions/checkout@3cda9943ff3f9f715822b9cf94aa877dd32034b5 #
v4, a package manager's git+https://github.com/o/r.git@3cda9943ff3f, requirements lines and
an email regex all refused in prose, and a search record emptied the pin entirely. One
shared predicate now answers for the call and the record alike. A revision is lowercase hex
and nothing else, which is what git writes; a path names the thing being pinned —
actions/checkout@…, o/r@…, or the path of a URL where the sign isn't in the authority at all
— so seven hex are enough there, a single plain name takes twelve, since a name at a host is
the shape itself, and the ceiling is a SHA-256 revision whole at 64. Only a literal single
sign spells a pin, every path segment has to be plain, and a colon in front of the name ends
the question, because user:plain@3cda9943ff3f is a password however hex its host is;
capitals, six hex, more than 64, nine or eleven behind one name, a doubled or encoded sign,
shaped material in front of the sign, and shaped material a colon claims behind a pin all
keep refusing. A regular expression's character class built from ranges
([a-z0-9._%+-]+@[a-z0-9.-]+\\.[a-z]{2,}) runs beside the pins, where a bracket of lone
digits doesn't, since a class spells its digits as 0-9. An instant answers for its own
colons in the gaps as well as in the bare item, so a bracketed zone or a second clock in
front of a pin is ordinary tight and spaced, the pin stays in the record where a claimed
item in front of it leaves, and a second shaped item behind the pin takes the suffix whole
instead. The prices stand where they stood. Twelve hex behind a single plain name is a pin
as far as any reader can tell, so ,user@3cda9943ff3f travels in a header, raw input and a
field, and shaped material with no colon behind a pin alone keeps the standing no-colon
price a tag already carried, although a zone in front of that pin claims the bare word
behind it. Pin actions/checkout@3cda9943ff3f in CI. still refuses the field seats, not for
the pin but because pin is a credential name in front of a shaped word, and a port's colon
(git+https://github.com:443/o/r.git@…), an scp-like git@github.com:o/r@… and a tight
uses:actions/checkout@… still claim what stands behind them.

The four-word line stands as the bargain it is, and its prices are stated at the scope the
audits observed rather than the scope the examples suggested. Four plain words between a
context and an item claim it in either order, five travel with the value in a searched
record, and separator words don't extend the bound. One slash between two words travels
beside them, o/r user:FAKE-… and docs/x user:FAKE-… everywhere and not only and/or
user:FAKE-…, because no reader tells o/r from and/or without refusing ordinary prose in
non-prose seats too; the guide and the help carry that sentence with o/r as its example now,
where it once lived only in a verification paragraph. On the refusing side, a shaped
labelled item (commit:3cda9943ff3f, id:abc1234567) within four plain words of any escape
spelling (hello%20world, a%3Ab, \\u0061, &#65;, a short escape), a named entity as ordinary
text (fish &amp; chips commit:3cda9943ff3f, &copy; 2024 commit:…), furniture around a host,
localhost, an instant, or any dotted filename (report.pdf commit:3cda9943ff3f and demo.txt
commit:… exactly as libQt5Core.so.5 commit:… does) refuses in raw --input, a header and a
homepage, and a search record drops the item. That price lands only outside prose: a field,
a body, an inline field and a JSON string, {\"data\": …} included, keep the prose
distinction, so docs sentences with %20 URLs, entities, markdown links, (example.com) and
localhost  all ran, and in practice a custom header and the search record are where a caller
meets it, since raw --input markdown isn't valid GitHub JSON and a homepage doesn't take
spaces. A digest price is broader than two algorithms beside those, because Content-Digest
and Repr-Digest refuse with one algorithm and any structured-field byte sequence does too,
where old Digest: and Content-MD5 run. Prose in a JSON body string and a query continuation
in --input keep travelling on the field's distinction applied consistently, a command inside
the same JSON string refusing clean and the tight spelling refusing everywhere. An instant
is spaced context now in its own right, so a zone beside user:FAKE-… refuses and a zone
beside commit:3cda9943ff3f pays the labelled sha's price, while a spaced sign beside one
keeps its decided shape: targets refuse it with clean records and a header and raw input run
it, exactly as b.com @ FAKE-… always did. The residues are exact. Lookalike colons ˸, ∶ and
ː travel in every position tried, with the value in target and search records, where
fullwidth and small forms refuse clean, since only compatibility punctuation folds and a
ratio sign keeps its identity. docs,@FAKE-… runs in a header, input and a field with clean
records and refuses in targets, o/r,@FAKE-… runs everywhere, ctx = FAKE-… and b.com : one
FAKE-… travel, a bare user@FAKE-… or git@FAKE-… with no list or context beside it keeps its
bare price in the call although the record loses the shaped host, and a bare item in
furniture and a shaped word with no colon haven't moved. A name in front of its colon keeps
its own assignment, so https://e.com/a sha: FAKE-… runs in a homepage, a header and raw
input, and the value stays in a searched record and in the foreign-host refusal a clone, api
endpoint or gist already earned for the link, since sha: abc123456 in canonical spacing is a
log line and a link in front of it doesn't change what it is. The call still doesn't join
arguments either: a context in one argument and an item in the next run, usually with a
clean record, and the records that remain needled there are mostly a bare shaped word in its
own argument.

An escape context and an escaped colon meet now, because one joint reading replaces the raw
and decoded spellings running separately. The raw reading knew a%3Ab was context but held no
colon, and the decoded one held the colon in %3A beside an a:b that isn't context at all, so
a%3Ab %3A FAKE-… ran home, header, input, clone and gist with the value in records, a%2Fb
%3A FAKE-… ran in every seat tried including the search record, and hello%20world, a%41b,
a\\nb, \\u003a, &#58;, &colon;, a%253Ab and a fullwidth spelling went the same way on either
side of the mark, although b.com %3A FAKE-… and a%3Ab : FAKE-… each refused clean. Copying
the scrubber's range union into the call wouldn't have fixed it, since the scrubber
rescanned the decoded token alone and the call rescans a multi-word span the same way. The
decoder therefore carries one flag per byte when the caller asks for them — a byte an escape
produced is flagged however the families nest, a copied byte keeps its flag, and a
replacement character takes the flag of the invalid sequence it stands for — and the joint
reading adds what each raw word was before decoding split or changed it, so both halves of
hello%20world keep the word they came from and the nearest fragment preserves the raw word
bound. That reading threads through the join, the authority scan, the span rescan, the
cross-argument redaction and the record, with flag questions answered from prefix sums so a
colon chain whose only escape sits at the end still costs its length. Flags only ever add
context, and the claim still goes through the scan's taken ranges, instant and quoted-key
skips and pin handling rather than a shortcut that would reopen those neighbours; the blunt
decoded clause at the end of the bare item is gone with it, so a quoted key behind an
escaped colon answers the way its literal spelling does. An item's own mark isn't company
beside that. A bare %3A FAKE-…, docs %3A FAKE-… and a tight %3AFAKE-… keep the bare price, a
name in front of its colon keeps its assignment however the colon was spelled (b.com sha%3A
FAKE-…, and a%3Ab,sha%3A FAKE-… too, since the escape in front of the comma isn't in the
core), five plain words travel in either order, a plain word behind the colon still leaves
the shaped one the no-colon price, and prose in a field doesn't move because a field only
reaches this reader when a command stands on the line. A command an escape glued to its
arguments is that command all the same, so curl%20a%3Ab %3A FAKE-… in a field refuses where
it used to arrive only through the plain decoded candidate with its context already gone. A
colon in another width is machinery on the same terms: a：b user:FAKE-… refuses clean now,
where literal a:b is still no context at all, the other compatibility marks stay the
punctuation their script writes (（docs） and hello，world are prose where their ASCII forms
are), and a lookalike ratio sign keeps its identity. Spacing an escape produced right in
front of a core glued it to the word before it, a shaped host behind an escaped sign answers
beside the colon cases, and the labelled-sha price widens exactly where an escaped colon now
claims a shaped word outside prose.

The core GitHub calls run, and none of the three fixes needed an endpoint special case.
assignees was a missing English plural rather than a policy: the short stem sig crosses the
word, the tails listed nee, and that one omission is why {\"assignee\":\"alice\"} ran while
{\"assignees\":[\"alice\"]}, -F assignees[]=alice and the fenced spelling in a body refused
with any value. Adding the plural also covers Assignees, issue_assignees, assignees[0] and
a[assignees], which an exact-name carve-out would have missed. client_payload was an owner
with an unknown tail, and it's a container boundary now instead of a benign tail, because a
tail list would have to know every dispatch subkey somebody writes and client_payload[ref]
would keep refusing. The components behind the container still answer for themselves, so
client_payload[token], client_payload_secret, client_payload[signing_hex] and
client_payload_key keep refusing beside client_secret, client_data, client2_payload and an
invented tail, and values don't get a free pass either: the JSON reader recurses into a
benign key's value, so a nested token, a Bearer value or a userinfo URL refuses in an input
and a field file exactly as it does under inputs. A bare shaped string under a benign key
keeps the price it already had under body and inputs, and this round doesn't claim
otherwise. The two-timestamp query failed because the second instant arrived in two halves.
The segment behind the first timestamp of
repos/o/r/commits?since=2024-01-01T10:30:00Z&until=2024-12-31T23:59:59Z stops at the second
instant's own colon, so the deferred reader met until=2024-12-31T23, no colon left in the
slice and shaped all the same, although either bound alone ran and a bare truncated instant
would have survived. A plain benign key introducing a validated instant now explains its own
span, with the value validated in the full text and its end required to land on a real
boundary. Nothing about the key is a list — since, until, created, x and filter[since] run
because the value validates, in either order, three at a time, with dot and comma fractions,
offsets, a bracketed zone, no zone, &per_page=100 beside them and percent-encoded or nested
escapes — while 23:99, an impossible date, &sha=abc123456 after a good timestamp, shaped
material glued to an instant's end and a credential key holding a timestamp keep their
answers, since the truncated slice of an impossible time looks like a fine dated atom until
the minutes arrive. One realistic neighbour stays refused and belongs in words rather than
in a reviewer's notebook: a search range,
q=created:2024-01-01T10:30:00Z..2024-12-31T23:59:59Z, since no list mark cuts that core
before the instant reader judges it.

The rest of the ordinary audit's over-refusals stay, at the scope a probe of every seat just
confirmed rather than the scope an example suggests, and calling them standing shouldn't
hide that this stack is what introduces the guard: a decision to ship them anyway belongs to
the owner or the lead in words, not to this paragraph. Digest-pinned images refuse in the
api data seats and a header, fenced or not (image: ghcr.io/o/r@sha256:…, ubuntu@sha256:…,
The digest sha256:… matches., - uses: docker://alpine:3.19), where an input, a field file,
an inline field and a JSON string all refuse at 64 while an issue or pull-request body
inline, in a file or on stdin, a title, a gist and a workflow run, since those meet the
content guard alone; freeing the api seats honestly means one span the authority reader, the
scheme reader and the scrubber all share, which is a follow-up of its own. Every
Access-Control-Allow-* name refuses in those same api seats, Access-Control-Allow-Origin: *
included, and a raw TOML inline table refuses there too (x = { a = 1, b = 2 } and a real
Cargo.toml alike) although the same text fenced or in a sentence runs. Bearer <YOUR-TOKEN>
refuses where api data stands, but the bare placeholders beside it don't: YOUR_TOKEN_HERE,
-u user:xxxxxxxx and -u ${USER}:${TOKEN} run in an input, a field file, an inline field and
a JSON string, and a name or a curl line is what refuses them there (token: YOUR_TOKEN_HERE,
curl -u user:xxxxxxxx https://e.com), where Bearer $TOKEN and <redacted> run. Ordinary URLs
standing alone refuse, https://en.wikipedia.org/wiki/Special:Search?search=hello%20world as
a homepage, a header and in a field among them; the same link in a sentence runs in a field
file and an inline field, but a sentence still refuses in an --input body and a header,
which doesn't help a homepage either, and the search range above stands beside those. A search
always runs and passes its query intact to gh beside them, but its record still scrubs
ordinary text — email local parts, whole query strings and long arguments truncated, where
ordinary search syntax and now assignees alice stay intact.

An unseparated query tail behind a zone isn't a square any more, and no answer moves with
it. The labelled-instant loop cut its items only at spacing and ,;|&, so b.com
2024-01-01T10:30:00[UTC]?x?a=1?a=1… was one item and the shaped question in front of every
sign re-judged a growing prefix from that item's head; the review timed a minute past 51 KB
in a header, the input and the searched record paid it too, a labelled UUID reached the same
loop, and /a=1 kept what &a=1 and a tail with no sign in it never had. The shipped chain
couldn't show it, because that chain joins its instants with & and every item there stays
short. What the questions in one item share settles it now. A plain key stands right behind
a mark that ends an atom, so the key is its prefix's last atom whole and the atoms in front
of it were finished by their own marks; those answer once in order, while the key itself, 64
bytes at most and the one atom that can change its mind once its value joins it, meets the
predicate each time, which is why a shaped prefix can't simply latch. A joined-base64 window
spans 39 bytes at most in one spelling and 24 in the other, so a window a later prefix has
and the last one asked about didn't — its padding can be that question's own sign — stands
whole in a bounded stretch in front of it, and the stretch's own head is the one start the
cut can invent. The signs share one colon search across items as well, because a value with
no colon in the window an instant could stand in holds no instant, and remembering where the
item ends means an instant a key explained early doesn't make the next one search the tail
for a separator again. A shipped differential asks the predicate itself about every plain
key in thousands of generated items, windows ending at the sign and shaped keys included,
and the unseparated tail stands in the same charged table as the separated chain, in a
header, an embedded reading, an input and the record, with a real instant and shaped
material at the end of it. Material at the end of a long tail still refuses with a clean
record; nothing caps the tail.

An ordinary query ending in café isn't a panic, and a pin or class tail behind a zone costs
its length. The colon search reads the bytes now rather than slicing the text, since a colon
can't stand inside a multibyte character, which keeps the shared search and its charging as
they were; no unguarded fixed-byte slice remains beside it, because the instant window, a
target's bound and a bounded joined stretch all extend to the end of a character standing
astride their fixed byte, the rest walk to a boundary, demand ASCII first, or slice bytes,
and an unfinished escape's join reads no fixed stretch at all. The pin loop answers from the
item rather than from the segment in front of each pin: the atoms a mark finished and the
joined-base64 windows build once with their suffix answers beside them, only the atom a cut
clips meets the predicate itself, and the one window a cut can invent starts at the cut and
stands whole in a bounded stretch. A character class's outside is what its brackets say it
is now, rather than what an earlier scan happened to keep. A character stands in the outside
starting at a position exactly where its innermost opener stands in front of that position,
so an outside is the direct characters of the block the position sits in, from there to the
block's end, followed by one fixed tail for that block — its parent's direct characters
behind the block, then the parent's own tail. Each block keeps its direct text indexed once
and its tail as a summary it shares with every class inside it, however many blocks stand in
front of the same tail and whether that tail is plain, joined or shaped, and no state
travels from one class to the next. A summary answers for a string nobody builds, so atoms
and outsides both carry one that concatenates in bounded work: an atom summary holds what
the long-atom predicate reads, the assignment keys and final value, the last colon's name
and tag, the segment budget's runs, the bracket chain a plain name needs and the trimmed
core included, while a short core still meets the predicate itself and its own helpers
decide every bounded piece. Percent escapes are part of that summary rather than a reason to
leave it. Read with its right end open, an atom is its decoded prefix in front of at most
one unfinished escape per decoding round, so each suffix a class cuts into already knows the
prefix it decoded, a join settles the few pending escapes round by round against only the
characters they consume behind it, and nesting past the bound answers as written from the
summary. No fixed stretch stands behind a join, so a wide letter there isn't a panic, and a
25 chain costs its rounds rather than a square for the many classes in front of a long
unfinished atom. Joined-base64 windows are bounded beside that, so a summary keeps which of
its windows stand far enough from either end to survive a concatenation and re-reads only
the stretch around a join, where a window can appear, move or stop being one. Suffix and
tail summaries chain as deep as the text or the brackets, so dropping one doesn't recurse
along that chain either. Material behind pins or classes still refuses with a clean record,
and nothing caps the tail.

Spacing ends a fragment in a one-value seat, because an open query is the only seat that
needs to read through spacing there. https://a.com#frag b.com?x=Bearer+FAKE-… ran in a
header and as a homepage while the field file beside them refused, since the reader left a
fragment only at a fresh opening or a comma or semicolon; a bare second link behind a space,
a tab or a newline refuses for its own query now, /b.com…, //b.com…, custom:b.com…,
custom:/b.com…, user#frag ?x=Bearer+… and a spaced pipe or ampersand included. A query
opened behind that space still reads through the next one in one value — a#f b?x=1
Bearer+FAKE-… refuses in a target and a header — which is the control that proves the two
readings didn't collapse into one. A field line and an --input line still end that
continuation at their spacing, so the same text runs there, and the --input half of that
price is named here rather than left to the field's sentence. One fragment with no spacing
in it keeps its + whatever punctuation stands inside it, and only the pipe and ampersand
were named before: user#frag|b.com?x=Bearer+… and its & spelling travel with clean records
beside ), ], >, the quotes, a backtick, }, =, + and / in the same seat, a ? inside one
fragment, a query then a fragment then a query, and a fragment opened behind a spaced query,
while a matrix user;x=Bearer+…, a path user/x=Bearer+… and user#f Bearer+… travel and keep
the value in a searched record, since nothing form-decodes any of them.

Mixed-case base64 answers in the runs of its own alphabet, a slash inside the value
included; dXNlcj/wYXNz refuses beside a credential, where # dXNlcj/wYXNz and a comment
carrying it on its own run and keep the value in a searched record, and a version tail,
distribution extra and family tail answer in the case the text wrote them. A budget across
an atom's segments means chunking doesn't launder a value, and a distribution version
doesn't bypass it whole. Ordinary shapes came back by validating what makes them that thing,
and the canonical groups meet each other: server.log.1, libc.so.6, libstdc++.so.6,
access.log.2024-01-15 in a real sentence, -p8080:80, 1000ms, a CVE, C++ packages and cross
compilers, Debian and semver spellings, timestamped files and invoice-12345.pdf all run,
where a real header stays stricter than a field.

A list separator closes a port however the list is spelled, so a valid port in a pipe or
ampersand list runs the way the comma and semicolon spellings always did, and see
https://e.com:8080,docs and more runs beside them. Where no link stands behind the
separator, the segment up to the next opening has to hold neither shaped material nor a
sign, because shaped material with no @ only marks a span ambiguous and 8080,FAKE-… would
travel on that; https://e.com:8080,FAKE-…, the pipe spelling and
https://e.com:8080,hunter@host refuse, and a plain word behind the separator is the price a
port with a path already carried. An invalid port refusing is a settled bargain and it
hasn't moved. https://[v1.fe80::a+en1]/x refuses in every seat, which is a choice rather
than an oversight: the bracket reader asks IpAddr and a bounded zone, and it doesn't accept
the general IPvFuture grammar, because [v1.user:FAKE-…]/x satisfies that grammar —
unreserved characters and colons are all it asks for — so a zone index runs and an IPvFuture
address doesn't. The finite atom lists gained a CamelCase soname and a Debian experimental
upload beside those. libQt5Core.so.5, libQt6Widgets.so.6 and libKF5ConfigCore.so.5.15.2 run
beside a token, bounded whole at lib, a short capitalised identifier, one short digit run, a
CamelCase tail in the case it was written and the numeric components the C++ library already
bounds, because widening the general three-run component's lowercase tail would reopen the
base64 line it draws; a four-digit run (libSynth1234Core.so.5), digits in the tail, a base64
tail and a six-digit component refuse. 1.0-1~exp1 runs with 1.0-1~exp12 beside it, one more
finite revision suffix taking its own one or two digits, while 1.0-1~exp123 and
1.0-1~exp1synth1234 refuse, and those lists stay finite and incomplete.

The prices are exact rather than implied. Six-digit build numbers, a five-digit stem glued
to a word, a mixed GHSA- identifier, k3d5.6, scrypt16384 and app.9f3a.js refuse, a chain of
one- and two-digit numbers travels as a version, and the runtime and family lists stay
finite and incomplete. A port with only plain material behind it stays one, a plain empty
password to an undotted host travels, invisible spacing inside a name or flag runs as a
field, and a bare password past four plain words and an escaped named credential stay in a
searched audit. curl --ciphers runs as a field, a body and a header and refuses in a field
only with a URL behind it, and the cert-manager image refuses under any owner. The guide
names those prices at fuller length, and this summary doesn't close the list.

The new tests name their seats too. Unit tables carry all 543 spacing spellings in the list,
every second-link spelling in a target, a field file and a header, canonical joins in real
sentences, and number shapes in the seats the combined run can judge; cli tests carry clone,
homepage and search records for a finished link in front of a password and an endpoint,
field file and header for each second-link spelling. Clean pairs stand through production
readers where the caller stands. The wide tables don't claim those routes, the other
543-spelling positions stay probe evidence, and the combined workspace run stands in the
verification list because one package can't turn another crate's features on.

The shipped seats grew where the review and the audits found them missing, and they still
say so in their own comments. Unit tables carry a list item's username in the spellings the
guard used to shelter, tight, spaced, tabbed and bracketed, empty and multi-colon items,
quoted keys and their stray-quote and unclosed neighbours, datetimes, clocks, addresses and
UUIDs in lists beside the shaped material that rides with them, a finished link behind the
item, plain items and ordinary items between the context and the password, a bare host, an
endpoint path and the item in front of its context, ?#= context tight and percent-encoded,
zones in a list and in an authority, prose punctuation running, port lists through every
separator, the spaced second link beside the open-query continuation and the unspaced
prices, and the soname, experimental upload and bare base64 prices with their controls. The
cli tests carry the routes: repo clone, a homepage, a header and search issues for a
user+tag list item with no @ and its kin, a field file for the tight spelling and for a
command's line, a header, a homepage and a search for the spaced bare second link, an
endpoint and a search for a finished link behind the item, plain items between, a bare host
and the item first, the endpoint record by name, and a field file for the soname, the
experimental upload, a bare base64 comment and a port with ,docs behind it. The charged
authority shapes stand in the charged-test paragraphs rather than here, distant context included.
Those tables still don't claim the routes they don't carry. Extra routes, the full spacing
cross, inline and body and stdin spellings of the spaced shapes, a searched audit for every
atom or endpoint case and the timing rows themselves stay probe evidence, and that isn't a
closing list, since the search seats, gist edit, release notes and editor named around it
rest on probes too.

The shipped seats grew again where the review and the audits found them missing, and they
still say so in their own comments. Unit tables carry Java's zone in every seat that can
refuse, alone, behind a link, labelled, quoted, in JSON and XML, chained and closing a
sentence, the tzdb shapes and the grammar itself, historical offsets, no seconds, meridian
zones and a comma fraction, controls for an impossible date, an unclosed bracket and an
offset no zone has, and a multibyte character astride the 96-byte window in every alignment
in a field and an input alike. Beside those stand every ASCII percent escape, furniture
around every core that was context bare, localhost and the dots IDNA spells, continued
commands whichever command opened them with ordinary folds beside them, a header's own mark,
spaced and glued empty colons, a shaped host and an empty sign in a list in either order,
escapes inside the item for the colon, the sign and the separator, short escapes, mentions
and instants with no item beside them, pins in the seats people quote them in with a control
for every line the pin draws, a pin behind a zone or a second clock, a claimed item in front
of a pin keeping the record clean, and the standing prices whole. The cli tests carry the
routes: a clone, a homepage, a header, --input, a gist, the api endpoint, a field and a
search for spaced context and a dash-headed target, for an escaped or glued mark with a
bundled api flag and a clone's git flags among them, and for a pin beside an instant or an
item, the api command field and the search record included. The charged shapes and the
suffix differential stand in the charged-test paragraphs rather than here. Those tables
still don't claim the routes they don't carry. The full spacing and escape crosses, the
ordinary audit's standing over-refusals, a searched audit for every pin or zone case and the
timing rows themselves stay probe evidence, and that isn't a closing list, since the search
seats, gist edit, release notes and editor named around it rest on probes too.

The shipped seats for this round carry the cross itself rather than an example of it. One
unit test puts every escape context — percent colon, slash, space, letter and nested, a
short escape, \\u, numeric and named entities, &copy;, fullwidth and small colons, and a
host, localhost and a dotted filename beside them — against every colon spelling, spaced
unnamed in both orders, glued, tight and behind the colon, with a name between the context
and the colon, the four-word line in both orders, an escaped sign, furniture and a separator
in the same table. Its prices stand beside them: a bare escaped colon in every spelling, a
name in front of its colon, five plain words, a plain word behind the colon, literal a:b,
（docs）, hello，world, x\\d running where a lone \\d refuses outside prose, an instant behind
an escaped colon, prose in a field beside curl and curl%20, and charged chains with the
context at the very end. Another carries the keys and the query: assignees and dispatch
payloads through an input, a field file, typed and raw fields, duplicate JSON keys and a
fenced body, the nested-token and client_secret controls, both bounds in either order with
fractions, offsets, a zone, escapes and pagination in a target, an embedded reading, a
header, an input and a field file, an impossible second bound, a glued shaped tail,
&sha=abc123456, the search range, and a labelled-datetime chain in the charged table. The
cli test takes a representative subset on the routes — clone, homepage, header, gist, api,
input file and stdin, and a searched record for the leak in its families, a dash-headed
context beside it, a command an escape glued together in a field file — and then the
realistic calls themselves, with what the fake held beside the exit code: posting assignees
and a dispatch payload to their own endpoints, assignees[]= and client_payload[ref]= as
fields, the two-bounds commits query plain and percent-encoded, fenced assignees in a body,
a field file, an input and a JSON string, the unmodelled flag values running with clean
records, and the nested-token and impossible-bound controls. Those tables still don't claim
the routes they don't carry, and the remaining over-refusals above stay probe evidence at
their stated seats rather than shipped cases.

Everything after `--` arrives exactly apart from five named exceptions in the guide, a
shell alias's flags moving after its name among them. Output that a process started by gh writes after gh exits is
delivered by a separate `gh-paced --drain` process, so gh-paced exits when gh
does. `--edit-guard` and `--drain` are run by gh and gh-paced themselves.

USAGE
  gh-paced [--account NAME] [--hostname HOST] [--real-gh PATH] [--admin-allow-file PATH] -- <gh arguments...>
  gh-paced [--json] status [--account NAME | --all] [--json]
  gh-paced [--json] classify [--json] [--admin-allow-file PATH] -- <gh arguments...>
  gh-paced quickstart | userguide | help [status | classify] | --help | -h | --version

--json belongs to gh-paced's own reports, status and classify, and may stand
before or after the command (before `--`, in classify). A paced call refuses
it before `--`, because that call's stdout is gh's alone, credentials it
prints included; everything after `--` is gh's own argument list, its --json
included. A status or classify failure under --json prints one
gh-paced-error/v1 document on stdout, with the words still on stderr. Status
--all keeps every account it could read and puts that document where a failed
account stands. The guides are text and refuse extra arguments, while help
and --version stay text beside --json. There's no project to find: the
account and the real gh are named outright or by environment variable, since
a walk up from the current directory could let a checkout choose whose
budgets and credentials a call uses. There's no adv tier either, because two
reports beside the guides don't hide the paced call, and --drain and
--edit-guard keep the exact argv the programs that start them spell.

PASS-THROUGH OPTIONS (before the required `--`)
  --account NAME   GitHub login this call runs as, and whose budgets apply
                   (letters, digits, hyphens; at most 39). Default:
                   $GH_PACED_ACCOUNT. Required: there's no active-login
                   fallback, because whichever login happens to be active
                   isn't a configuration.
  --hostname HOST  GitHub host that login is stored for. The flag settles
                   it outright; without one, $GH_HOST and $GH_TEAM_HOST
                   must agree (a disagreement refuses, exit 78), and
                   neither means github.com. A hostname only — no
                   scheme, path or userinfo — with an optional port. A
                   host that normalizes to nothing is invalid, not the
                   default.
  --real-gh PATH   Absolute path of the real gh. Default: $GH_PACED_REAL_GH,
                   else /usr/bin/gh, else /usr/local/bin/gh. PATH is never
                   searched here, although a resolver may hand over a
                   canonical file it found there. Every candidate meets one
                   judgment here, the wrappers' files included, since they
                   exec gh-paced with this flag: gh-paced itself by device
                   and inode, a hardlink included, or a readable file that isn't
                   a plausible ELF binary and names gh-paced anywhere, a comment
                   or a missing shebang included, refuses at 78. Only a header
                   whose class, encoding, type and program-header table all agree
                   skips the scan, and that's a heuristic, not a proof the kernel
                   could load it: a crafted header satisfying every checked field
                   in front of a shell script skips it too, the kernel answers
                   ENOEXEC, gh-paced's pre-exec spawn retries it through /bin/sh,
                   and the script runs under whatever account it names. It stands
                   with a pacer copy and a symlink alias as a hostile limit. A
                   direct call skips a fixed location that fails for the next one;
                   a directory or a missing file stays at 127. The tools
                   that resolve programs for you split beside this: Python's
                   generic spawns keep a dispatching shim's name as spelled,
                   pathlib dropping any . component and collapsing repeated
                   slashes apart from exactly two at the front of an absolute
                   entry, and anchoring to the physical directory while ..
                   stays, as the guide states it exactly, but
                   the gh seats ask for the canonical file and Rust still
                   canonicalizes dagrun's git, gh and unzip, the planner's gh,
                   git, wrapper and bash, and perf and wprof in both forms,
                   where b3sum is bare and Python returns which spelled for a
                   bare name. A shebangless first Python candidate also
                   shadows a working copy with ENOEXEC, and a missing
                   interpreter gives ENOENT, although a directory, a loop or a
                   fifo yields; the guide has the inventory.
  --admin-allow-file PATH
                   Host-local admin allowlist file. Default:
                   $GH_PACED_ADMIN_ALLOW_FILE, else
                   ~/.local/etc/gh-paced/admin-allow when it exists. Each line
                   is `METHOD PATH [fields=a,b]` naming one exact admin call
                   the guard may admit (see userguide); anything else stays
                   refused. A branch's = is a field called feat for
                   branches/feat=x/protection, a colon can't stand in an
                   entry's path at all, and a valueless suffix changes the
                   path itself. The file must be mode 0600 or 0644 and owned by
                   the current user.

SUBCOMMANDS
  status           Show budgets, in-flight writes, cooldown, the cached GitHub
                   snapshot and recent audit records. Reads local state only;
                   never contacts GitHub. `gh-paced status --help` for options.
  classify         Print how a gh command line would be classified and charged.
                   Touches no state and runs nothing.
  quickstart       One-screen introduction.
  userguide        Full reference: classes, budgets with GitHub citations,
                   configuration, messages, multi-host arithmetic.

DEFAULT BUDGETS (per host, per account; four hosts assumed)
  READ             20/min, burst 10, 500/hour
  SEARCH           5/min, burst 2, 150/hour
  WRITE            1 per 30 s, burst 1, 30/hour, 1 in flight
  GIT_CREDENTIAL   1 per 10 s, burst 1, 120/hour; waits at most 30 s, and is
                   refused at once (exit 75) during a cooldown, so git fails
                   fast instead of holding its caller's locks
  LOCAL            unpaced, unaudited (help, completion, config, alias, ...)
  gh's aliases are expanded first and paced as the command they name.
  Unknown commands (extensions) are WRITE, even with --help.
  Each method on the line is priced on each api endpoint, and the
  call takes the tightest bucket beside the largest cost, so a benign
  GraphQL query can't reprice a delete as a read in either order; only
  GET and POST read GraphQL. An endpoint gets two readings. The standard
  one splits on & behind the first ? and decodes each name, which is the
  only reading anyone has evidence for; a decoded superset reads every
  assignment anywhere on the whole endpoint, a colon assigning beside an =
  unless it's doing a colon's ordinary job, a fragment counted, because the
  canonical segments already read hooks;private=true as hooks. That endpoint
  rule isn't the whole colon answer, though, since a body string charges a
  colon inside an open bracket through its glued value. A document
  the name reader claims in the URL doesn't hide behind a benign field, the
  two exotic spellings below excepted, a query there alone is a
  READ, and hooks;private:true answers to an admin entry's fields=. A valued
  parameter answers at any =; a valueless one is narrower, behind ? # & ; , |,
  whitespace or the punctuation a suffix hangs off a segment with, never
  behind a slash or a dot. One name reader judges a field, an input key at
  any depth and an endpoint parameter, so Query=, a.query=, qu ery=, --query=
  and nested[query]= can't answer two ways on the wire gh moves fields onto,
  while myquery stays data. Documents pool across endpoints; admin
  parameters answer per endpoint.
  Those readings charge stated prices. The word mutation in the variables or
  operation name writes only behind a URL query - before it, in a field
  either way, and as ordinary input data it reads, since the raw --input text
  isn't its own document any more - while a query-shaped key in the variables
  writes, an unreadable top-level input name writes where {\"!!!\":1},
  {\"\":1} and {\"é\":1} in the variables stay data, a typed @- or missing file writes under any name,
  and a 200-deep clean input writes for depth. A body string isn't a
  parameter list, and an assignment there doesn't inherit the sentence in
  front of it, so valueless names are skipped and free text before a
  qualifier reads: q=query.py is:issue paginated and slurped at the
  defaults, at cost 10 with ten read tokens charged, a pasted
  non-breaking space in it included, a version, a bracket tag, a bracketed log
  time, an @ mention and Fix the query. status: open beside it. A bracketed
  log time and a bracketed IPv6 literal are ordinary data too, although they
  weren't for one round: the name reader joins query [12 for the same reason
  it joins query [x], so q=query [12:30] is:issue and q=query [::1] is:issue
  priced as nested queries and pagination refused both at 75, where query
  12:30 is:issue and query ::1 is:issue read at ten. A colon inside a bracket
  its own word opened hasn't reached the end of a bracketed name, so it
  answers through the value glued to it instead, and a digit colon the name
  reader joined (query .12:30) answers the same way. [16:9],
  [fe80::1ff:fe23:4567:890a], [C:\\x], [perf:slow] and [src/main.rs:12] read
  on every body route. The colon keeps its assignment, because :mutation{y}
  needs one to exist, so [12:mutation] still writes, a mutation behind
  whitespace is another search term, and admin fields and the override check
  see exactly the parameters they saw before from the colon, although the
  spacing that joined the definition in the same rounds separates their
  parameters in the new spellings too, so hooks?name=x<U+180B>y names a
  valueless y. The prices: query [12]:1 writes on the routes where the colon
  assigns, since a bracket closed before the colon names a nested component,
  query[12:30] with no space writes, query ]12:30 and query [a]/12:30 write
  too, and query [12:30]=1 reads now, because the colon resets the hard
  segment. Real keys, endpoints and every = neighbour didn't loosen, and an
  ordinary colon can't supply a missing query. A digit value stringified twice or more is the exception this help once smoothed over,
  since three levels read for the same reason two do: digits ending at a slash or a
  backslash are a port, and the escaped quote supplies that backslash, so query [12]:1,
  query [x]:1 and query[ 12]:1 read stringified twice or more where they write elsewhere,
  pre-existing and carrying no mutation cheaply.
  The counts behind that are probes; the shipped test runs the bracketed pair
  at the default budgets. The assignment
  carries its contiguous name, extended across whitespace only inside a
  name, and the segment answers wherever the narrow key isn't already
  nested: x=query[ x ]=mutation{y} paginated refuses at 75 as WRITE 10,
  nested[ query]=1 writes, a word with no letters or digits can't
  disconnect a name (query _=, query (=, qu - ery=), and a closing
  bracket carries its opening one, while a readable word disconnects it
  (query a .x=1, query é .x=1) as query. x=1 and query/ x=1 read. A
  colon doesn't assign at a scheme, two slashes or backslashes or digits
  ending at a slash or a backslash, bracketed name included -
  query[x]://mutation{y} and
  query.py:8443/x read where query.py:12 writes - where a colon inside an open
  bracket above keeps its assignment and only the charging changes - and an
  empty name behind another assignment character isn't read again. An assignment
  in a body string whose segment holds no ASCII letters or digits at all
  answers through the value glued to it, so !!!=mutation{y}, a bare
  =mutation{y}, :mutation{y}, ..:mutation{y} and é=mutation{y} write where
  !!!=1 stays data. The segment is the boundary rather than the narrow key,
  because a readable word in it is a name however little the key says, so a=1
  !!!=mutation{y}, slow ..=mutation{y} and count -=mutation read at cost 1; an empty or unreadable
  real key, a field, an input's top or an endpoint name, stays
  uninspectable. query[ is:issue writes, because an opening bracket
  ending the word joins unconditionally, where query[0] is:issue reads.
  Whitespace isn't ASCII: the Unicode White_Space property, 25 characters, and
  the zero-width, bidi and blank characters pasted text carries separate words
  as a space does, the Mongolian vowel separator and the free variation
  selectors around it (U+180B-U+180F) included. The reader names the kin
  outright now rather than sampling it - every assigned format character, the
  full Egyptian range U+13430-U+1343F included, the other assigned
  default-ignorables, variation selectors in both planes, and the characters
  Unicode names as blanks, fillers or spaces outside those classes, spelled
  out in the guide - 544 code points in the union, with a shipped test pinning
  the count. Lost signs, viramas, visible separators, blank symbols and
  unassigned points stay outside. That set isn't pricing's alone, since the one
  spacing definition above serves the classifier, the credential readers, both
  scrubbers and their word splitting, the loose reader and both wide decoders,
  while the byte-level shape reading keeps
  single-byte controls out on purpose. A letter or digit in any alphabet stays
  itself, and every other non-ASCII mark is soft punctuation. Lookalikes aren't folded, so a fullwidth = isn't an
  assignment and a fullwidth query.x=1 reads, although its mutation
  spelling writes as a name nobody can read; a non-breaking space in an
  endpoint value separates parameters as an escaped space did. A nested name
  writes on every route tried, the bracketed and digit colons above and a digit
  value stringified twice or more aside, and
  the guide names the three
  disagreements that remain. The glued value answers only for the first
  unrelated assignment in the same hard segment: q=slow query a=mutation
  and query. x=mutation{y} write, while query is:issue a=mutation{y},
  query, a=mutation{y}, query 12:30 a=mutation{y}, an address in front
  and query a=1 mutation{y} read; query is:issue,mutation writes. The
  endpoint didn't
  loosen: a valueless query
  mid-document, q=slow+query on a URL and search(query:\"slow query\") there
  write, where JSON variables in the URL read. A wide segment that doesn't
  end in the word can't vouch, so z=query{a(b:1)} invents no document and
  benign graphql;query{x}=query{y} writes where its field reads; a narrow
  z={query:1} vouches, and a mutation in front of a snippet's colon reads as
  data beside a benign query while one behind it writes. Digits are a port
  only where a path follows them (query:/mutation{x} writes;
  query:1/mutation{x} and query://mutation{x} pass). An empty ;:x names
  no admin field, since ::1 has to run, although graphql;:x writes
  beside graphql;=x. Directives and aliases keep reading at cost one,
  which is why graphql;qu{ery}=mutation{y}, x=qu{ery}=mutation{y} in a
  body string and a valueless graphql;query x; read where the real field
  writes, and _me thod=DELETE still runs. A long endpoint or body grows
  with its length and a binary search's depth in the shapes timed,
  which isn't a claim that it's fast: 120 KB of a= answered in 13 ms at
  8 MB in release. One long atom behind thousands of ${x:? openings, repeated
  token fields and clean Digest pairs were squares beside it, and integrating
  the shapes exposed four more outside the counter - a line with no spacing,
  the endpoint scrubber behind repeated 12:30;, a container of addresses, and
  an unclosed or huge closed block. The next round hid a hang in the same gap:
  a closed [null, repeated 180 times is 1,266 bytes, and it didn't finish in 20
  seconds in the review that found it, while 200 levels didn't finish in 60 and
  4,000 didn't finish in 180; an earlier version of this help gave the shorter
  input the longer one's timing, which isn't the observation on record. A depth
  bound wouldn't have settled it, since a failed attempt would still have been
  retried level by level, so the empty reading judges the container in one
  forward pass with an explicit stack, asking strict JSON exactly where an
  escaped double-quoted value could make the grammars disagree. The hang's own
  neighbour was quadratic all the same, because its callers didn't share the
  answer: token= with {token: repeated took 0.572 s at 2,000 levels and 2.263 s
  at 4,000, with 16,000 timing out at 25 seconds. One container pass records
  every container it met now, material and mismatched included, and the
  assignments that follow borrow those readings under the same slice end, since
  the end is part of the question. A YAML anchor chain was the pre-existing
  square beside it, and it's fixed rather than named: one strip walks a chain
  and records where it ended for every anchor and tag in it. The range boundary
  counts two dots rather than the whole run, and an address doesn't recount its
  slash run at every slash, where [x, plus 64,000 dots took 1.539 s as a title.
  Caching an exact clipped range still left every assignment inside an excused
  container trimming a different length of the same closing braces, so the
  index records each shape predicate's trim runs and a search finds the core a
  range keeps, which ranges differing only in their furniture then share. That
  red work test wasn't a defect of joining the slices, whatever it looked like
  at first: the perf slice failed it alone, at 8,604,346 examined against the
  integrated tree's 8,624,351, so cred and content hadn't moved slice ends,
  indexes or cache keys under it, and the container cache had worked all along
  - the unshared question was each container's trim runs. The join audit did
  find real problems beside it. Prose question marks and hashes were quadratic
  in the scrubber, because the tail reader judged the whole segment at every
  mark, and one pass in truncate_target_tail took 120 KB of a? from 7.37 s to 0.096 s in the timed
  probe, with a shipped shape at half that size, a? and a# 30,000 times each, pinning
  prose marks beside a target's. The atom
  shapes had also lost glued releases the old list ran, which a finite runtime
  family restores, so ubuntu2204, python312 and kubectl129 run while hunter123
  and python123456 refuse. Clippy had never run on the integrated tree, either,
  where it found three errors, two of them the perf slice's. Marked UTF-16 token fields and curly quotes were quadratic beside it;
  the shape reader decodes wide text only as far as the reading needs now, the
  same UTF-8 label and block squares closed with it, and curly quotes take one
  stack pass per line. A cached block closer keeps the place its search
  started beside it, since borrowing a far closer swallowed a second document,
  and a long closed block on a wide line is closed rather than priced, its
  line's suffixes sharing one proved decoding (2.724 s to 0.037 s at 176 KB).
  Release timings are the whole wrapper, fake included, and the shapes they
  name are what they cover. That round's set at load 48 to 50 on 316 threads
  puts the 180-level null at 0.022 s and running, 16,000 levels at 0.021 s,
  pure brackets at 0.014 s for 32,000, marked UTF-16 token fields at 0.069 s
  for 480 KB where they took 6.5 s, wide benign text at 0.032 s, and curly
  quotes at 0.021 s, with doubling flat to linear. The earlier set stands by
  its shapes at load 48 to 65: the long atom took 0.214 s at 900 KB, ${x:?
  0.487 s and prose 0.779 s at 950 KB, credential-dense fields 0.586 s at 900
  KB, and 12:30; 8,000 times classifies in 18 ms, although a long bracketed
  name keeps a large constant at 382 ms for 8,000 brackets. None of those
  repetitions is hot-host evidence. 0.14.0's shapes ran whole in release at load 132 to
  140 on 316 threads, three runs each and the fastest named: token= with
  {token: repeated took 0.031 s at 2,000 levels (16 KB), 0.054 at 4,000,
  0.098 at 8,000 and 0.199 at 16,000 (128 KB) as a field file, where value:
  keys at 16,000 took 0.023 and a material centre 0.024, and the same excused
  container as a search took 0.118, its mismatch 0.057. Anchors took 0.014 s
  at 4,000, 0.028 at 16,000 and 0.087 at 64,000 (192 KB) beside tags at
  0.055, 120,000 dots took 0.020 s as a title beside commas at 0.020, and
  64,000 slashes in an address took 0.014 beside a glued run at 0.015.
  Anchors in front of that container took 0.351 s at 176 KB, 16,000 nested
  nulls 0.065 and a 16,000-deep nested comment 0.030. The field-file and title
  shapes exit 65 for size at these sizes, since the credential reader pays for
  the text first either way, and the search rows are the ones that show the
  scrubber. The tests assert work bounds
  rather than a measured constant or a clock, and the work tests replay the
  shapes the way the callers meet them now. That replay is the point the old
  test missed, since it charged the empty reader a flat multiple and called it
  once per shape, so a reader that was already one forward pass stayed green
  while every key inside its container asked it about the levels under that
  key. A chain of prose nouns isn't a square, and neither is a chain of pairs, in the header seat
  that once paid for both. The header's scheme call builds one index over the value now and
  shares it through the noun strip, the pairs fold and every trailing question, with
  anchors, the record's + reading, JSON, XML attributes and GraphQL strings getting the
  index their text needed beside it; nested XML shares one scan per text, where fifty benign
  documents once didn't finish in 180 seconds. Nothing caps a chain or a depth.
  Two adversarial XML shapes still aren't flat, and they're
  given closely enough here for a reader to check the numbers rather than guess at them.
  Both go through api_field_file_credential, with n the repetition count. The first is
  \"<token>\"*n + \"Digest \" + \"response=expired, \"*n + \"</token> x\"*n, nested elements whose
  texts share a start but each add a tail, so the pairs fold walks the pairs once per
  distinct end; it carries no credential, and it costs 171.8 units per byte at n=100 (3,507
  bytes) and 620.7 at n=400 (14,007 bytes). The second is \"x: \" + \"a=<?pi a=<token>expired
  ?> \"*n, many unclosed tokens inside instructions; it does carry a credential, and it costs
  89.2 units per byte at n=100 (2,703 bytes) and 283.9 at n=400 (10,803 bytes). Neither is a
  document anybody writes, and a correct fix would redesign the pairs cache so a step's
  boundary doesn't carry its end with it, so that scope is better named than capped —
  capping depth would cost a real document. Those two are the XML shapes that aren't flat
  rather than a claim about every reader, since the authority scan beside them needed its
  own counter before anybody could say even that much. Many addresses in one token aren't a
  square, and neither is the bare-item loop beside them. at_sign makes one pass to whichever
  spelling stands first, where searching for both regardless made the missing spelling cost
  the whole remainder at every sign, and the scan beside it collects every sign, host
  boundary and closing bracket once in a single pass, so a host with no path behind it and a
  bracket nobody closed answer from that list by binary search rather than reading the
  suffix again. A port asks the openings the scan already derived whether another link
  stands behind it instead of rediscovering them over the whole suffix, no address spelling
  is longer than 45 bytes so a bracket's zone stands inside a 46-byte window or the bracket
  holds no host, and an empty colon's question about everything behind its sign answers from
  one word list with suffix sums, only the partial word behind the sign judged on the spot.
  The bare join counts its whitespace gaps once before each word rather than all the way to
  a distant address at every step of every range, both scp-like loops take their candidates
  from one pass over the signs, colons and slashes, and the bare-item loop indexes every
  list mark and every spaced context in its word once, judges only the ordinary piece since
  its last mark or settled core, and charges each of those scans. A datetime's first colon
  doesn't hand its whole suffix to the assignment reader either, since an assignment whose
  key an instant already covers is skipped where it stands. Through the real release binary
  with a recorder fake, a@b repeated 100,000 times in a field file went from 25.595 s at 300
  KB to 0.348 s, a%40b at the same count from 56.703 s to 0.471 s, and a comma-joined
  mailing list of 30,000 addresses from 13.398 s to 0.530 s, at load about 33 to 44 on 316
  threads, so none of it is hot-host evidence; a search pays the same shape flat on a call
  that runs, which is the seat that made the square worth more than a refusal's cost.
  Nothing caps a chain, and material at the end of one still belongs to the chain. The
  charged tests need their scope beside them too: fourteen noun shapes and sixteen pairs
  shapes go through two indexes each test builds itself, which doesn't reach a caller that
  holds no index, so twenty-two charged shapes now go through production readers where the
  caller stands, twelve through credential_header itself, beside eighteen XML shapes. The
  authority machinery has a counter of its own now, and it stands apart from the line-index
  counter on purpose. The scan charged no index and no XML scan, which is exactly how a
  token full of addresses stayed quadratic beside twenty-two green production-reader shapes,
  while folding it into the older counter would move those tests' constants for reasons that
  aren't theirs. A pass charges the bytes it actually travelled — a sign search the distance
  to the sign it found, an openings or context build its whole input at each call so a
  suffix call still shows up whole, a shaped question the segment it judged, the bare item's
  mark index and ordinary piece included — because a fiat multiple of the input is where a
  square hides, and production keeps no counter at all. The shipped shapes go through
  production readers where the caller stands, at 500 repetitions against a bound of 64 times
  the length: addresses, escaped addresses, a mailing list, ports, hosts with no path,
  escaped hosts, unclosed brackets and links through a field file and the record, spaced
  passwords in the record's decoded token, bare and invisible chains and queries through a
  header and the record, addresses through a target and a repository value, and material at
  the end of a long chain. Distant or absent context stands in that table too, since every
  comma in the first half sits a few bytes from its item and none of these does: a shaped
  colon chain with no context at all, unseparated quoted shas, and datetimes, clocks and
  zoned addresses behind one leading comma with queries between them, beside a colon-joined
  datetime chain through a field file as well as a header and the record. What the two
  counters still can't see is worth stating in the same place. The line-index counter
  doesn't see the scheme name search, the spaced-name and value readers beyond their shared
  passes, the anchor reader's own cache, wide decoding, the number walk's string cache or
  anything a whole call does around one line's index; the authority counter doesn't see the
  rest of a scrubber pass around the scan it charges — percent decoding's fixed rounds, the
  target tail, segment, bearer and named-credential passes — or the sorting of the openings
  it charges once by length, the binary searches a scp candidate list makes, a shaped
  question's inner alphabet runs beyond the segment's width, and any reader that examines
  text without charging an index, a scan or the authority machinery at all. A scrubber pass
  a test doesn't read is still a pass no counter here judges. No shipped test asserts a
  clock for these readers.
  The audits found two clean squares beside the dotted token, and a dense constant behind
  them, so this round doesn't claim the timing clean on one shape. Repeated ordinary clocks
  colon-joined in one token made the bare item re-judge the whole rest of the token at every
  clock — 40 KB took 14.006 s as a homepage, 12.580 s in raw input and 19.337 s at just 20
  KB as an api endpoint, about 3.7 times per doubling, with field files paying the full scan
  before the size refusal fired — and a bare run of signs squared in positional argv seats,
  80 KB of @ taking about 3.31 s as a homepage and 19.582 s in api, because the record
  trimmed the run at every sign and charged nothing for it. A suffix index built once per
  piece answers the colon cuts from run sums, bracket jumps and assignment segments, with a
  short core still meeting the predicate itself and percent pieces decoded beside the raw
  copy, and a shipped differential checks it against that predicate at every colon cut of a
  corpus built to reach its branches, since a speedup that moves an answer in the leaking
  direction isn't one. The host behind a run of signs is settled once and the stretch it
  travelled is charged. The final timing run then found dense :@ runs linear with seconds of
  constant that hadn't been there before — 40 KB took about 11 to 12 s as a homepage and 18
  to 19 s in api — because each sign re-judged every slice within 96 bytes in both
  directions; the instants, addresses, ports and labelled UUIDs in a word build once per
  word now, lazily, from pieces that can open one, ip_or_clock rejects signs, missing digits
  and excess colons in one pass, and the counter charges the bounded windows the span build
  reads, which it didn't see at all before. On the release binary a 40 KB clock chain costs
  at most about 0.20 s outside api and 0.75 to 0.83 s in it, 80 KB of @ at most about 0.20 s
  anywhere, dense :@ at 40 KB runs in about 0.02 to 0.11 s by seat with @:, a:@ and the
  escaped spellings beside it, and the original dotted token, escaped chains and long pin,
  zone, escape and continuation lists a separator cuts are linear — an unseparated pin
  tail behind a zone was a square until the pin loop shared the item's atoms, which the
  tail paragraphs name — at loads well under the host's 316 threads
  and with no hot-host claim. The charged table grew with each shape rather than after it:
  the dotted suffix, clock and paren shapes, clock, IPv6, fraction, bang and datetime chains
  with a comma in front, behind and escaped, spaced and escaped sign runs, the api seat
  itself, and dense colons and signs in embedded, header and record readings, all against 64
  times the length. Its scope still has an edge worth stating. An escaped-comma clock chain
  in a field file timed linear in the audits and isn't a shape in the 64-times table, and
  api keeps a linear constant of its own — about 1.2 s at 40 KB on an IPv6-zone list and
  roughly 1 to 2.5 s at 80 KB on ordinary dense shapes — because the guard's endpoint and
  the classifier's winning endpoint can differ, so no single duplicate scan was safe to drop
  and the endpoint still meets more than one reading by design. Three scans that were
  genuinely the same question are gone beside that, which is why the api rows roughly
  halved. The two adversarial XML shapes above are unchanged in a field file, 3.620 s and
  1.264 s at n=1600 with the same exits and intermediate sizes confirming the square, and
  the api seat makes the first one much worse: 23.076 s at 56 KB, already 1.475 s at 14 KB,
  on a call that runs, with the second at 2.526 s there. Those were the only ratios above
  five in the final timing run, and they're named rather than capped for the reason the XML
  paragraph gives.
  The shipped replay asks every credential assignment on the line both
  value questions, excused, material, mismatched, unclosed, quoted-key,
  equals-key, mixed and side-by-side containers included, and asks the anchor
  reader for every anchor in chains of 16,000, with dot and slash runs charged in the walk alone, unbalanced block chains and deep
  balanced blocks charged in the shape and comment readers, and one unbalanced block chain
  in the walk, where no deep balanced block stands. Separate tests charge the walk's scans and the shape decoding:
  the sweep asserts sixteen times the length (11.62 units per byte for a closed
  ${x:? body at 80 KB, 13.20 at 950 KB, the long atom 7.80, 8.20 and 8.60 at 10,
  40 and 160 KB), one line's index asserts 64, the container replay 32, the
  anchor chains 32, the walk's runs twelve and the block chains eight in each
  reader that charges them. The line-index shapes measure, on this tree, token fields
  at 44.86 units per byte (120 KB), tight tokens at 47.33 (56 KB), a late tight = at 37.32 (76 KB), Digest pairs at 14.18 (176 KB), comment cuts at
  34.65 and block comment cuts at 34.80 (84 KB), blocks between fields at
  22.49 (180 KB), tight semicolons at 27.10 (288 KB), a comment chain before a
  key at 10.00 (96 KB), many addresses at 7.79 (156 KB) and a long atom line
  at 14.60 (80 KB), with the shapes that already held between 6.50 and 14.60.
  The container replay measures 9.99 to 22.24 against its bound of 32, the
  excused container itself at 21.83 and anchors in front of one at 22.24, and
  the anchor chains measured 2.00 to 4.54 against 16 before their count honestly
  included the line index's build and queries, which is why they assert 32 now.
  The line-index counter sees the index build, its queries, each credential field's bounded
  prefix and the shared passes asked through the index, a scheme's prose-noun strips and
  pairs among them; it doesn't see the scheme name search, the spaced-name and value readers
  beyond those shared passes, a reader that examines text without charging an index or a
  scan, the anchor reader's own cache, wide decoding, the number walk's string cache, any
  scrubber pass through this counter, since each scrubber builds indexes of its own that no
  test reads here, or anything a whole call does around one line's index. The authority
  machinery has a separate counter beside this one, since the scan charged no index and no
  XML scan and a token full of addresses stayed quadratic beside green production-reader
  shapes; its shipped shapes run through a field file, a header, the record, a target and a
  repository value, distant or absent context included, and it still can't see the rest of a
  scrubber pass around the scan, the sorting of the openings, a shaped question's inner
  alphabet runs beyond the segment's width, or any reader that charges nothing at all. Two
  adversarial XML shapes still aren't flat, with their exact generators and numbers above,
  and those two are the XML shapes rather than a claim about every reader. The authority
  counter's shipped shapes now also cover the dotted suffix the instant reader kept,
  ordinary clock and address chains colon-joined in one token, sign runs spaced and escaped,
  dense colons and signs, and the api seat itself, with a shipped differential holding the
  suffix index to the predicate it replaced at every colon cut; an escaped-comma clock chain
  in a field file timed linear in the audits and isn't in the 64-times table, api keeps a
  linear constant of about 1.2 s at 40 KB on an IPv6-zone list because the guard's endpoint
  and the classifier's winning endpoint can differ, and the first adversarial XML shape
  takes 23.076 s at 56 KB in the api seat although its field-file numbers didn't move.
  The empty nesting, walk
  scans and shape decoding are charged by their own tests rather than by that counter.
  Four squares hid in that gap one round, a hang the next, and the callers'
  square behind that hang beside a counter that charged a flat multiple. No
  shipped test asserts a clock for the readers. The windows a review named are
  redesigned rather than named, and so are the four shorter windows in three places that a later census found beside them, which is why no sentence here closes the list: the 100 ms
  late-signal loop, the header block, the stopped reader's test window and the
  stalled stderr synchronize on events, the reader in the pushback hook seen as
  the lock file's descriptor in /proc/<pid>/fd among them, and the lease child
  lives until the test kills it. A late signal still bounds its banner's stderr
  write to two seconds, since that's the behaviour, but no test needs the words
  inside them, because the audit's pushback record names the scanner's own
  cooldown and the replay suite pins the wording where nothing is flushed. A
  bucket that time can't refill replaces the credential knob's single second
  and the budget test's ten-second interval, and the clock tests assert the
  absolute timer and the deadline reached, although they still sleep 50 ms and
  0.6 s with no upper bound to miss and a suspend during the sleep itself isn't
  exercised. Simulated deschedules past every old window still passed, and
  disabling the rescan still reddened the held-reader and stopped-reader tests,
  the held one on the audit alone. What stays is a census in the user guide's classes section, and this help summarises it
  rather than carrying it, because help length is real and a second full enumeration here
  would only drift from the guide's: trust the guide for the numbers and items this
  summary drops, a watch's deadline and kill grace and production's own polls among them,
  the enumeration of the 300 s test polls, the /proc/<pid>/wchan dependency, a bucket
  frozen a week ahead, and the zombie and drainer waits. In short, the slow consumer
  sleeps four seconds on purpose, since reading late is the behaviour and a late gh makes
  the proof weaker rather than red; the cut-delivery tests write a 429 in three stdout
  steps a second apart, a real fixed window in the terminal half that nobody redesigned;
  and the identity capture's ten seconds are a production bound no setting moves, a wall
  in front of nearly every paced test rather than one interrupt, since every paced cli
  call needs the fake's identity read inside them, although the interrupt test also has to
  land its Ctrl-C there, where its refresh capture is given an hour and the first paced
  call in most sandboxes still needs the refresh fake inside the default twenty seconds.
  The unknown-403 wait is the longest the configuration allows at 300 s, the stopped
  reader keeps its three-second hook waits, the held reader holds the lock for at least
  2.5 s, and a late helper writes lines half a second apart. Generous walls stand beside
  those: test polls run to 300 s, most of the fake's release files expire after ten
  minutes while FAKE_GH_LATE_GO polls without a bound, lease, capture and descendant
  children live 300 s unless killed first, and chosen lock, budget, credential and refresh
  bounds are an hour, with defaults behind them of thirty seconds for the account lock and
  a credential wait and 900 seconds for an ordinary wait, the one-second credential bounds
  in the lock tests safe by outcome. The guide's census closes as a statement about the
  shapes it found rather than a promise that no other window stands in the suite, and no
  sentence in this summary closes it either.
  Read once is one classification: an ordinary call that reaches its snapshot
  classifies twice, a local call, a refused alias or one refused before its
  snapshot once, and a git-credential argument four times where it reaches a
  snapshot and three where it's local or refused first, store and erase
  included. A call refused before the wrapper exists - a bad account or host,
  nesting, a non-UTF-8 GH_PACED_REAL_GH, GH_PACED_DEPTH or
  GH_PACED_INFLIGHT_CHAIN, an unresolved real gh, or an unreadable config or
  state directory - classifies zero times, or once with git-credential as its
  own argument. Tests pin the wrapper's counts and the early credential check
  separately, an expanded alias at two and a refused alias at one included,
  beside an expansion that can't be made at one and exit 64 and an unreadable
  configuration at one and exit 78; a shell alias isn't pinned, and the
  composition in one process isn't either. A method override
  refuses in the spellings the readers know, in a header, a field, any
  endpoint parameter or a body file, XML and colon assignments
  included; an empty X-HTTP-Method-Override: runs. _method=expired
  DELETE travels only in data (a field's value, a field file, a JSON
  body string, a GraphQL variable, a search term), while a direct field,
  an endpoint query, colon or matrix parameter, an X-Note: header, raw
  --input and a direct JSON, TOML or XML key refuse at 64. _method=\"\"
  # DELETE travels in data, raw input and a note header, and refuses a
  direct field, an endpoint in any of those spellings, or a direct JSON,
  TOML or XML key. --preview or -p has to name a
  short hyphenated word, at most 32
  characters, lowercase first, single hyphens, no wholly hex run of 16 or
  more, no unbroken word of 20 or more, no credential-shaped name, one space
  behind a comma the only spacing; Inertia refuses, but hunter2 and
  abcd1234-efgh5678-ijkl9012 have that shape and read at cost one, since a
  shape is all the checker proves. Its value is redacted whole either way.
  Repeated priced flags all count, and a
  later --paginate=false doesn't unprice pagination an earlier word
  asked for. A limit that can't be priced - zero, negative,
  non-numeric, missing or past Go's 64-bit int - refuses at exit 64 on
  every read and search, as a missing watch interval does; the largest
  limit gh can read prices instead, and admission answers 75. Inside a
  shorthand group a priced inventory says which letter took the rest of a
  priced read or search, so -lLTS, -aLinus, browse -bL0 and status -eL0/x
  run again, while the body scan and target parser ask a broader arity table
  on purpose. They're two tables, and a test holds the inventory to exactly
  the commands the classifier prices, every listed letter known to the broad
  table too, without deriving one from the other or promising either matches
  gh; omitting a letter overprices, and a separate value that looks like the
  flag keeps the superset reading.
  `gh api --paginate` costs 10 tokens, for writes too. A call costing more
  than its class's burst (for example a SEARCH --paginate, or a --limit that
  needs more pages than the burst) is refused at once (exit 75): one gh call
  makes its requests back to back. A cost above the hourly cap is refused too.
  Watch loops (`gh pr checks --watch`, `gh run watch`) are refused (exit 64)
  unless GH_PACED_ALLOW_WATCH=1: gh-paced cannot count a poll's requests. With
  it they cost 20, an estimate, and are stopped (exit 75) once they outlast the
  polls that estimate allows; a large or failing run can make more requests.

GITHUB PUSHBACK
  A rate-limit signal in gh's output (secondary rate limit, rate limit, abuse,
  HTTP 429, Retry-After, X-RateLimit-Remaining: 0) pauses every paced call for
  the account on this host for max(Retry-After, 900 s). An HTTP 403 without one
  starts no cooldown: a permission denial (`Must have admin rights`, `Resource
  not accessible by integration`, ...) is reported and returns at once; any
  other failed call that got a 403 waits 30 s before returning
  (unknown_403_backoff_secs, at most GH_PACED_MAX_WAIT; never a GIT_CREDENTIAL
  call; INT, TERM, HUP or QUIT ends the wait). `gh api` calls to endpoints that need admin rights
  (webhooks, Actions permissions, rulesets, branch protection and collaborator
  changes, repository or organization settings) are refused before they reach
  GitHub (exit 64) unless GH_PACED_ALLOW_ADMIN_API=1 or the exact method, path
  (and, when the entry names fields=, every field that endpoint reading
  sends, its parameters included - query, fragment, matrix suffix, colon
  assignment or valueless name - so an unlisted ?per_page=100 or a
  priority:high label, hooks;private:1, a host and port with no path
  (two fields, api.example.com and com, every name the reader will show
  in the refusal, although T00 becomes <field>), a one-slash scheme or a
  bare T00:00 refuses, where a time, date, ratio, known scheme, two
  slashes, a port with a path, an authority shape like ?private:1/x and
  an empty ;:x don't) match the host-local admin allowlist. Listing both
  host names admits the classification rather than the call:
  ?name=api.example.com:8443 still refuses at 64 as a credential in the
  query, where localhost:8443 and a.b.c.d:8443 ran once listed, and a
  non-breaking space in a value names a valueless parameter too. A body
  bracket stays its top-level field where the endpoint
  spelling names the piece behind the bracket, or the last dotted piece,
  too, and an empty parameter name makes
  the set unknown. Every method-and-endpoint reading meets that check, a
  branch rename is a POST alone, only a DELETE naming exactly one collaborator
  is somebody removing themselves, and an admitted call keeps the price
  it was classified at. It prints one GH-PACED ADMIN-ALLOW line and is
  recorded in the audit log once the body and content checks pass.

ENVIRONMENT
  GH_PACED_ACCOUNT           default for --account
  GH_HOST, GH_TEAM_HOST      the host, under one rule: the flag outright,
                             else each nonempty variable validated and
                             normalized, a disagreement refusing, neither
                             meaning github.com. Every child sees the
                             settled host in both, and the settled account
                             in GH_PACED_ACCOUNT. An identity variable
                             that isn't UTF-8 refuses (exit 78) rather
                             than reading as unset
  GH_REPO                    read only to refuse a value naming another host
                             or carrying a credential of its own; otherwise
                             it passes through as gh's own variable
  GH_CONFIG_DIR              chooses gh's config, aliases included, for
                             gh-paced and gh alike; a standing
                             configuration the caller owns, like HOME
  GH_PACED_REAL_GH           default for --real-gh, an absolute path here; a
                             resolver resolves a bare value first
  GH_PACED_MAX_WAIT          longest total sleep before refusing, seconds
                             (default 900); a longer wait exits 75
  GH_PACED_GIT_MAX_WAIT      longest total wait for a GIT_CREDENTIAL call,
                             seconds (default 30; the smaller of this and
                             GH_PACED_MAX_WAIT applies), including its waits
                             for the state lock; a longer wait exits 75 (70
                             when the lock was not free in time). During a
                             cooldown a GIT_CREDENTIAL call is refused without
                             waiting at all, and one that becomes admissible
                             only after its bound is refused (75). A
                             GIT_CREDENTIAL call that fails before gh starts
                             (127 included) prints `quit=1` on stdout, which
                             makes git stop at once instead of prompting
  GH_PACED_LOCK_WAIT         longest wait for the state lock, seconds
                             (default 30, 0.1 to 3600); then exit 70
  GH_PACED_{READ,SEARCH,WRITE,GIT}_{PER_MINUTE,BURST,PER_HOUR}
                             tighten a budget (a looser value is ignored with
                             a warning)
  GH_PACED_PAGINATE_COST     raise the --paginate cost (lower is ignored)
  GH_PACED_DISPLAY_TZ        US-Eastern (default) or UTC for printed times
  GH_PACED_ALLOW_LARGE_BODY  1 = skip the write content guard for this call
  GH_PACED_ALLOW_WATCH       1 = run watch loops at their estimated charge
  GH_PACED_ALLOW_FAST_WATCH  1 = allow watch intervals under 30 s
  GH_PACED_ALLOW_ADMIN_API   1 = send `gh api` calls to admin-only endpoints
                             (for an account with admin rights there)
  GH_PACED_ADMIN_ALLOW_FILE  admin allowlist file (default
                             ~/.local/etc/gh-paced/admin-allow when it exists);
                             see --admin-allow-file. Empty or whitespace counts
                             as unset, since only the flag names a file outright,
                             and an empty flag refuses
  GH_PACED_EDITOR            set by gh-paced for gh's editor guard: the
                             editor you would have had (GH_EDITOR, gh's
                             `editor` setting, GIT_EDITOR, VISUAL, EDITOR,
                             nano); refused editor text is kept in the state
                             directory as ACCOUNT.refused-edit.*.md
  GH_PACED_STATE_DIR         state directory (default
                             $XDG_STATE_HOME/gh-paced or ~/.local/state/gh-paced)
  GH_PACED_CONFIG            config file (default
                             $XDG_CONFIG_HOME/gh-paced/config.json or
                             ~/.config/gh-paced/config.json)

EXIT STATUS
  gh's own status (or gh-paced dies by the same signal), except:
  75  refused: the wait would exceed GH_PACED_MAX_WAIT (GH_PACED_GIT_MAX_WAIT
      for GIT_CREDENTIAL), a GIT_CREDENTIAL call arrived during a cooldown,
      the cost is above the class's burst or can never fit the hourly cap, a
      watch outlasted the polls its cost allows, or nesting too deep
  65  refused by the write content guard (body > 8 KiB - a clean
      stringified nest runs at nine levels (4,173 bytes) and refuses at
      ten (8,276), the smallest chain runs at eleven (4,118) and is too
      big at twelve (8,216), and more text gets there much earlier, long
      before the sixteen-level bound - a base64 run > 1000 raw or after
      escapes decode wherever they stand, JSON the guard couldn't
      inspect - JSON5, marked wide text decoded whole or unmarked bytes at
      least half of whose units carry the pattern, an indented code block, a
      stringified level that doesn't parse - a number outside the finite range
      alone, in an opening or mismatched container or bracketed in a JSON
      string, although a log date, a plain container closing into prose, [] #
      no labels came back and a loose {'a': 1} # the dict run (a number behind
      a label is this 65, as [x,//note,1e999] is, and a fenced Log: line runs
      where the api spelling refuses), a body gh composes
      itself, or a body file that cannot be copied). Text
      refused in the editor makes the editor fail, so gh itself exits non-zero
      (gh reports its own status, usually 1) and sends nothing.
  64  usage error, or a refused command shape (a watch without
      GH_PACED_ALLOW_WATCH=1, a watch interval under 30 s, or one that is not
      a plain positive whole number of seconds, or an admin-only `gh api`
      endpoint with neither GH_PACED_ALLOW_ADMIN_API=1 nor an exact
      admin-allowlist match, a shared-state `auth` or identity `config`
      command, or a target
      naming another host or account than the configured one, or
      carrying a credential of its own; a limit that can't be priced,
      a missing interval, a method override, a --preview or -p value
      outside the short hyphenated shape, an --input or field file past the
      inspection bound, or api content the shared reader claims as JSON that
      couldn't be inspected, since the credential check runs before the write
      guard and that shape is 65 in a non-api body)
  70  internal error: pacing state cannot be read or written, or its lock was
      not obtained within GH_PACED_LOCK_WAIT (within what is left of
      GH_PACED_GIT_MAX_WAIT for GIT_CREDENTIAL)
  78  configuration error, a non-UTF-8 $XDG_STATE_HOME and a real gh
      that's gh-paced itself or a file that might wrap it included,
      and no usable stored login for the
      configured account on the configured host (a GIT_CREDENTIAL call then
      also prints `quit=1`, as it does for every failure before gh starts)
  127 the real gh cannot be found or run

EXAMPLES
  gh-paced --account octocat -- pr view 12 --json state
  GH_PACED_MAX_WAIT=60 gh-paced --account octocat -- issue comment 7 --body-file note.md
  gh-paced status --account octocat
  gh-paced classify -- api -X POST repos/o/r/issues/1/comments -f body=hi
";

const STATUS_HELP: &str = "\
gh-paced status: show one account's pacing state (local files only)

USAGE
  gh-paced [--json] status [--account NAME | --all] [--json]

OPTIONS
  --account NAME  Account to show. Default: $GH_PACED_ACCOUNT. Exclusive
                  with --all; a line naming both refuses before any file
                  is read.
  --all           Show every account with a state or cooldown file in the
                  state directory, a cooldown on its own included, since
                  that record is the one meant to survive a damaged state
                  file. A missing directory has no accounts; one that
                  cannot be listed is an error at exit 78, not an empty
                  report.
  --json          Print JSON instead of text, before or after the command.
                  One account is the established object and --all the
                  established array. A failure is one gh-paced-error/v1
                  document (schema, command, error, exit_code), except that
                  --all keeps the accounts it could read and puts that
                  document where a failed account stands, at exit 78.

Shows, per class: tokens available and burst, refill rate, cost used in the
last hour against the hourly cap, and seconds until the next one-token call
fits. Also in-flight writes (PID, age, liveness), any active cooldown with its
reason, the cached GET /rate_limit numbers and their age, and the last 5 audit
records. Takes no lock and creates no files; never contacts GitHub, never
refreshes, never writes state.

EXAMPLES
  gh-paced status --account octocat
  gh-paced status --all --json
";

const CLASSIFY_HELP: &str = "\
gh-paced classify: show how a gh command line would be paced

USAGE
  gh-paced [--json] classify [--json] [--admin-allow-file PATH] -- <gh arguments...>

OPTIONS
  --json  Print JSON (class, cost, command, reason, warnings, refusal,
          alias, admin_allow), before or after the command and before `--`.
          A refusal the report names stays in that report at exit 0. A bad
          line or configuration prints one gh-paced-error/v1 document
          (schema, command, error, exit_code) instead, with the words still
          on stderr. Everything after `--` is gh's, its --json included.
  --admin-allow-file PATH  Admin allowlist file (default
          $GH_PACED_ADMIN_ALLOW_FILE, else
          ~/.local/etc/gh-paced/admin-allow when it exists).

Runs nothing and touches no state or network. Classification depends only on
the arguments, the configuration (for --paginate and watch costs) and gh's own
aliases (read from gh's config.yml), which are expanded first, as a real run
expands them; the expansion is shown on an `alias:` line (an `alias` key with
--json). REFUSED shows only the refusals decided from the command line, the
configuration and gh's aliases: a watch without GH_PACED_ALLOW_WATCH=1, an
unreadable or too-short --interval on a watch, a limit that can't be
priced on a read or search, a method override or a
--preview or -p value outside the short hyphenated shape on the line, an
alias gh-paced cannot resolve, a gh api endpoint that needs admin rights,
where fields= applies to every field that endpoint reading sends, its
parameters included - query, fragment, matrix suffix, colon assignment or
valueless name, per endpoint, a branch's = counting as a field called feat,
a host and port counting as two fields, every name the reader will
show in the refusal (T00 becomes <field>), although listing both admits
only this classification, since a real ?name=api.example.com:8443
refuses at 64 as a credential classify can't see, and a body
bracket staying its top-level field - a shared-state auth or
identity config command (`config get oauth_token` included), a flag
gh-paced doesn't recognise before the command is complete, cobra's
__complete and __completeNoDesc, a malformed git-credential operation,
and every line naming a command when gh's config.yml cannot be read (a real
run refuses that with exit 78). The class it prints carries the stated
prices in the main help, a valueless query mid-document in a URL where
q=query.py is:issue in a field reads in both word orders, paginated and a
pasted non-breaking space included, a bracketed time or IPv6 literal beside it
(q=query [12:30] is:issue reads at ten, where query[12:30] with no space,
query ]12:30 and query [a]/12:30 write and query [12:30]=1 reads), assignments
carrying their own name in a body string (query[ x ]=mutation{y} and query
.x=1 write, query. x=1 reads, and an assignment whose segment holds no ASCII
letters or digits answers through its glued value), a 200-deep input, a
query-shaped key in the variables and a typed @- under any name among them, where ordinary directives and aliases read at cost one. Classify takes no account, so it can't judge a
call against a configured identity, and a real run can still refuse what it
accepts as an ordinary read or write: a target naming another host or
account or a credential of its own, plain http wherever a target
stands, an api call carrying a credential or JSON the shared reader
couldn't inspect, a clone's git config,
template, upload-pack, bundle URI or
second repository, or an auth line the
pin can't hold (`auth status --active=false` among them) at exit 64, no
usable stored login for the configured account at exit 78, a body the
content guard rejects (exit 65), and a cost larger than the bucket
or a wait beyond GH_PACED_MAX_WAIT (exit 75).

EXAMPLES
  gh-paced classify -- pr comment 5 --body hi
  gh-paced classify --json -- api graphql -f query='query { viewer { login } }'
";

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The variable as the operating system gives it, including a value that is not UTF-8 (which
/// [`env_var`] reports as unset).
fn env_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name)
}

/// An identity variable as text, or a refusal. A value that isn't
/// UTF-8 used to read as unset here, so a non-UTF-8 `GH_HOST` quietly
/// became github.com and a non-UTF-8 account became no account at
/// all; `$GH_REPO` already got the special case, and this is the rule
/// for the rest of them. The refusal stands however the call was
/// spelled, a flag beside it included, because a broken identity in
/// the environment is the caller's to fix rather than the wrapper's
/// to argue with.
fn env_text(name: &str) -> Result<Option<String>, (i32, String)> {
    match env_os(name) {
        None => Ok(None),
        Some(value) => value.into_string().map(Some).map_err(|_| {
            (
                EXIT_CONFIG,
                format!(
                    "${name} isn't UTF-8, so gh-paced can't tell what identity it names; \
                     unset it or spell it in UTF-8. Treating it as unset would run the \
                     call under a default nobody chose"
                ),
            )
        }),
    }
}

fn loud_error(text: &str) {
    eprintln!("GH-PACED ERROR {text}");
}

/// One failure of gh-paced's own command line, as the document a `--json` caller asked for.
///
/// The established status and classification shapes don't gain a wrapper or a schema field,
/// because callers already read them. This document is the new surface, so it's the one that
/// carries a version. `command` is null when the line never named one of gh-paced's own
/// commands, which covers a paced line refused before gh starts: no gh output exists yet, so
/// the document can't mix with it.
/// A typed struct rather than a `json!` map, because a
/// `serde_json::Map` keeps insertion order only where another
/// crate in the workspace turned `preserve_order` on, and a caller
/// diffing documents shouldn't see the build in them.
#[derive(serde::Serialize)]
struct ErrorDocument {
    schema: &'static str,
    command: Option<String>,
    error: String,
    exit_code: i32,
}

/// One account's place in a status answer: its report, or the
/// error document that takes a failed account's place.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum StatusOutput {
    Report(Box<status::Report>),
    Error(ErrorDocument),
}

fn error_document(command: Option<&str>, error: &str, exit_code: i32) -> ErrorDocument {
    ErrorDocument {
        schema: "gh-paced-error/v1",
        command: command.map(str::to_string),
        error: error.to_string(),
        exit_code,
    }
}

fn fail(json: bool, command: Option<&str>, exit_code: i32, error: &str) -> i32 {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&error_document(command, error, exit_code))
                .expect("a document of strings serializes")
        );
    }
    loud_error(error);
    exit_code
}

/// Whether argv asks for JSON, for a failure the parser raises itself.
///
/// Only the exact `--json` before the first `--` counts, because everything after the
/// separator is gh's own argument list and `--json=true` isn't a spelling gh-paced accepts.
/// A value flag's value doesn't count either, so `--account --json` judges an account named
/// `--json` rather than turning that broken line into JSON. Which flags take a value depends
/// on the command the line names, though: `--real-gh` isn't status's to spend a word on, so
/// `status --real-gh --json` still earns its document instead of losing the flag to a flag
/// that doesn't belong there, and the guides and help take no values at all. A line naming no
/// command of gh-paced's own is judged as the paced line it would be. The arguments stay
/// `OsString`s here, because a line that isn't UTF-8 is one of the failures this scan serves.
fn json_requested(argv: &[OsString], command: Option<&str>) -> bool {
    let values: &[&str] = match command {
        Some("status") => &["--account"],
        Some("classify") => &["--admin-allow-file"],
        Some(_) => &[],
        None => &["--account", "--hostname", "--real-gh", "--admin-allow-file"],
    };
    let mut i = 0;
    while i < argv.len() {
        match argv[i].to_str() {
            Some("--") => return false,
            Some("--json") => return true,
            Some(flag) if values.contains(&flag) => i += 2,
            _ => i += 1,
        }
    }
    false
}

/// The command of gh-paced's own that a line names, if it names one where commands stand.
///
/// Leading copies of `--json` are the only words that may stand before a command, so the next
/// word decides. A flag standing first blames no command instead of guessing at one further
/// down, and the protocol flags `--drain` and `--edit-guard` aren't commands a person types.
/// `--help` and `--version` name themselves alike, since a caller pinning the document
/// shouldn't have to know that one of them was once spelled as a command and the other wasn't.
fn command_in_argv(argv: &[OsString]) -> Option<&'static str> {
    match argv
        .iter()
        .find(|arg| arg.to_str() != Some("--json"))
        .and_then(|arg| arg.to_str())
    {
        Some("status") => Some("status"),
        Some("classify") => Some("classify"),
        Some("quickstart") => Some("quickstart"),
        Some("userguide") => Some("userguide"),
        Some("help" | "--help" | "-h") => Some("help"),
        Some("--version") => Some("version"),
        _ => None,
    }
}

/// An unknown argument as an error may show it: a plausible flag name
/// and nothing else, because the value a caller spelled there may
/// itself be a credential.
fn shown_argument(a: &str) -> String {
    if let Some(long) = a.strip_prefix("--") {
        format!(
            "--{}",
            crate::guard::shown_flag(long.split('=').next().unwrap_or(""))
        )
    } else if a.len() > 1 && a.starts_with('-') && a.as_bytes()[1].is_ascii_alphanumeric() {
        a.chars().take(2).collect()
    } else {
        "<argument>".to_string()
    }
}

fn to_strings(args: impl Iterator<Item = OsString>) -> Result<Vec<String>, String> {
    args.map(|a| {
        a.into_string()
            .map_err(|_| "an argument is not valid UTF-8; gh-paced cannot classify it".to_string())
    })
    .collect()
}

fn load_config(admin_allow_file: Option<&str>) -> Result<Config, (i32, String)> {
    // A path that isn't UTF-8 refuses rather than falling back to a
    // default config or allowlist nobody chose.
    env_text("GH_PACED_CONFIG")?;
    env_text("GH_PACED_ADMIN_ALLOW_FILE")?;
    let path = config_path(&env_var);
    let (path, explicit) = match &path {
        Some((p, e)) => (Some(p.as_path()), *e),
        None => (None, false),
    };
    match Config::load(path, explicit, &env_var) {
        Ok((mut cfg, warnings)) => {
            for w in warnings {
                eprintln!("GH-PACED WARNING {w}");
            }
            if let Some(f) = admin_allow_file {
                cfg.override_admin_allow_file(Path::new(f));
            }
            Ok(cfg)
        }
        Err(e) => Err((EXIT_CONFIG, format!("configuration: {e}"))),
    }
}

/// The state directory, with the same non-UTF-8 rule: a broken value
/// mustn't quietly move a call to the default budgets. That covers the
/// XDG home the default is built from, not just the explicit variable,
/// since a non-UTF-8 `XDG_STATE_HOME` read as unset here and the call
/// ran against the budgets under `HOME` nobody chose. A variable the
/// resolution won't consult doesn't refuse the call, so an explicit
/// state directory still answers with a broken XDG home beside it.
fn checked_state_dir() -> Result<PathBuf, String> {
    let explicit = env_text("GH_PACED_STATE_DIR").map_err(|(_, e)| e)?;
    if explicit.is_none_or(|v| v.is_empty()) {
        env_text("XDG_STATE_HOME").map_err(|(_, e)| e)?;
    }
    state::state_dir(&env_var)
}

fn account_from(opt: Option<String>) -> Result<String, (i32, String)> {
    let ambient = env_text("GH_PACED_ACCOUNT")?;
    let Some(account) = opt.or_else(|| ambient.filter(|a| !a.is_empty())) else {
        return Err((
            EXIT_USAGE,
            "no account: pass --account NAME or set GH_PACED_ACCOUNT (see gh-paced --help)"
                .to_string(),
        ));
    };
    if !state::valid_account(&account) {
        return Err((
            EXIT_USAGE,
            "the account is not a valid GitHub login (letters, digits, hyphens; at most 39)"
                .to_string(),
        ));
    }
    Ok(account)
}

/// The configured GitHub host, under the one rule every route follows.
///
/// The flag settles it outright, and every child then sees that host
/// in both variables, so an ambient value can't disagree with it
/// downstream. Without a flag, each nonempty `$GH_HOST` and
/// `$GH_TEAM_HOST` is validated and normalized, a disagreement
/// refuses, and neither means github.com. Reading only `$GH_HOST`
/// here sent a direct call in a team environment carrying only
/// `$GH_TEAM_HOST` to github.com, and a conflict silently preferred
/// one side. An empty flag refuses rather than meaning the default,
/// while an empty variable counts as unset, as it does for the admin
/// allowlist; a host that normalizes to nothing — `.`, `:`, `:443` —
/// is invalid rather than agreed, and so is one a second
/// normalization used to rescue.
fn hostname_from(opt: Option<String>) -> Result<String, (i32, String)> {
    let ambient = [
        ("GH_HOST", env_text("GH_HOST")?),
        ("GH_TEAM_HOST", env_text("GH_TEAM_HOST")?),
    ];
    let invalid = |what: &str| {
        (
            EXIT_USAGE,
            format!(
                "{what} isn't a hostname (a host name with an optional port, and no \
                 scheme, path or userinfo)"
            ),
        )
    };
    if let Some(host) = opt {
        let host = crate::identity::trim_ascii(&host);
        if host.is_empty() {
            return Err((
                EXIT_USAGE,
                "--hostname needs a host; an empty one doesn't name the default".to_string(),
            ));
        }
        if !crate::identity::valid_hostname(host) {
            return Err(invalid("the hostname"));
        }
        return Ok(crate::identity::normalize_hostname(host));
    }
    let mut named: Vec<(&str, String)> = Vec::new();
    for (name, value) in ambient {
        let Some(value) = value.filter(|v| !crate::identity::trim_ascii(v).is_empty()) else {
            continue;
        };
        let value = crate::identity::trim_ascii(&value);
        if !crate::identity::valid_hostname(value) {
            return Err(invalid(&format!("${name}")));
        }
        named.push((name, crate::identity::normalize_hostname(value)));
    }
    if named.len() == 2 && named[0].1 != named[1].1 {
        return Err((
            EXIT_CONFIG,
            format!(
                "GH_HOST={} and GH_TEAM_HOST={} name different GitHub hosts, so nothing \
                 here can say which one the configured account runs on; set them to the \
                 same host or unset one. Preferring either silently would run the same \
                 login name on a host nobody chose",
                named[0].1, named[1].1
            ),
        ));
    }
    Ok(named
        .into_iter()
        .next()
        .map(|(_, host)| host)
        .unwrap_or_else(|| crate::identity::DEFAULT_HOSTNAME.to_string()))
}

/// Whether two paths name one file, by device and inode. Canonical
/// path equality catches a symlink chain and misses a hardlink, and
/// a hardlink to gh-paced handed back as the real gh would pace the
/// pacer.
fn same_file(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(one), Ok(other)) => (one.dev(), one.ino()) == (other.dev(), other.ino()),
        _ => false,
    }
}

/// Whether *head* is a plausible ELF header, program headers inside
/// a file of *len* bytes included. The skip is a heuristic rather than
/// a proof the kernel could load the file: a crafted header satisfying
/// every checked field, a foreign machine and a newline in the
/// identification bytes among them, in front of a shell script earns it
/// too, the kernel answers `ENOEXEC`, and gh-paced's pre-exec spawn
/// retries the script through `/bin/sh`. That's a hostile limit beside
/// a pacer copy, not an accidental wrapper. Magic alone isn't enough
/// all the same, since a file opening with the four ELF bytes and a
/// newline is still a shell script to that fallback, so only a header
/// whose class, encoding, type and program-header table all agree
/// earns the skip. Anything else gets scanned.
fn plausible_elf(head: &[u8], len: u64) -> bool {
    if head.len() < 52 || head[..4] != *b"\x7fELF" {
        return false;
    }
    let (class, data) = (head[4], head[5]);
    if !matches!(class, 1 | 2) || !matches!(data, 1 | 2) || head[6] != 1 {
        return false;
    }
    let u16_at = |at: usize| {
        let bytes: [u8; 2] = head[at..at + 2].try_into().unwrap();
        if data == 1 {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let u32_at = |at: usize| {
        let bytes: [u8; 4] = head[at..at + 4].try_into().unwrap();
        if data == 1 {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    if !matches!(u16_at(16), 2 | 3) || u16_at(18) == 0 || u32_at(20) != 1 {
        return false;
    }
    let (ehsize, phentsize, phnum, phoff, entry, want_ehsize, want_phentsize) = if class == 2 {
        if head.len() < 64 {
            return false;
        }
        let u64_at = |at: usize| {
            let bytes: [u8; 8] = head[at..at + 8].try_into().unwrap();
            if data == 1 {
                u64::from_le_bytes(bytes)
            } else {
                u64::from_be_bytes(bytes)
            }
        };
        (
            u16_at(52),
            u16_at(54),
            u16_at(56),
            u64_at(32),
            u64_at(24),
            64,
            56,
        )
    } else {
        (
            u16_at(40),
            u16_at(42),
            u16_at(44),
            u64::from(u32_at(28)),
            u64::from(u32_at(24)),
            52,
            32,
        )
    };
    ehsize == want_ehsize
        && phentsize == want_phentsize
        && phnum != 0
        && phnum != 0xffff
        && phoff != 0
        && entry != 0
        && phoff
            .checked_add(u64::from(phnum) * u64::from(phentsize))
            .is_some_and(|end| end <= len)
}

/// Whether a readable file names gh-paced anywhere, comments
/// included — the resolvers' broad "don't wrap this again" reading,
/// in the one place every route passes through.
///
/// Wrapping an unmarked custom wrapper proves one account outside
/// and lets the inner wrapper drop those tokens and prove whatever
/// account it hard-codes, so the scan streams the whole file with
/// enough overlap that a mention straddling a chunk boundary still
/// counts, and a read that fails counts too — the first one
/// included — since the unread rest could name anything;
/// `Interrupted` retries, because a signal isn't a failure to read.
/// Only a plausible ELF header ([`plausible_elf`]) skips the scan,
/// since reading a large real binary on every call would be the
/// price otherwise, and a copy of the pacer binary stays the stated
/// limit it always was. Everything else is scanned, because the
/// kernel isn't the only reader: a spawn retries an `ENOEXEC` file
/// through `/bin/sh`, so deleting the shebang, or opening with a
/// BOM, a blank line, a space, bare ELF magic, or another format's
/// magic, still leaves a script the shell runs. Scanning a non-ELF
/// binary can therefore refuse one that merely carries the word,
/// and that's the safe direction on a Linux host, where such a file
/// reaches a shell or a `binfmt_misc` handler rather than loading.
/// A file nobody can open proves neither thing: execute-only is how
/// a real binary can stand, while a script in that state can't be
/// read by its interpreter or by the shell fallback. The cost is
/// plain, and it lands on tests first: a fake or a shim that merely
/// mentions gh-paced in a comment now refuses as the real gh, so the
/// fakes in this tree don't.
fn might_wrap_gh_paced(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let len = file.metadata().map(|found| found.len()).unwrap_or(0);
    let mut tail: Vec<u8> = Vec::new();
    while tail.len() < 64 {
        let mut chunk = [0u8; 64];
        match file.read(&mut chunk[..64 - tail.len()]) {
            Ok(0) => break,
            Ok(read) => tail.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return true,
        }
    }
    if plausible_elf(&tail, len) {
        return false;
    }
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
        };
        let mut data = std::mem::take(&mut tail);
        data.extend_from_slice(&chunk[..read]);
        if data.windows(8).any(|window| window == b"gh-paced") {
            return true;
        }
        if read == 0 {
            return false;
        }
        tail = data.split_off(data.len().saturating_sub(7));
    }
}

/// Whether this user can execute `path`, as the kernel reads it.
/// Any execute bit isn't enough, as the resolvers found: a 0o001
/// file this user owns has one set and still can't run.
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a live NUL-terminated string.
    path.is_file() && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0
}

/// Resolve the real gh from an explicit option, the environment, then the fixed locations.
///
/// Every candidate meets the same judgement here, because this is
/// the choke point: `gh-team` and the wrappers the guides print all
/// exec gh-paced with `--real-gh`, a direct caller names one or
/// takes a fixed location, and no route runs gh without passing
/// through this function. The judgement used to live only in the
/// tools' resolvers, so a configured hardlink to the pacer (canonical
/// paths differ) and a script naming another account both ran on
/// direct and `gh-team` routes while the guide claimed otherwise. A
/// configured file that fails refuses by name, since somebody named
/// it outright; a fixed location that fails is skipped for the next
/// one, as a PATH candidate is. A fixed location also has to be an
/// executable file this user can run, because a clean file nobody
/// can execute used to win here and then fail at the spawn, while the
/// real gh stood in the next location. A configured file keeps its
/// older answers instead: missing or not a file stays at 127, and a
/// non-executable one fails at the spawn somebody configured.
pub fn resolve_real_gh(
    opt: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    self_exe: Option<&Path>,
) -> Result<PathBuf, (i32, String)> {
    resolve_real_gh_from(opt, env, self_exe, &DEFAULT_REAL_GH.map(PathBuf::from))
}

/// [`resolve_real_gh`] with the fixed locations named, so a test can
/// stand its own files where the hard-coded ones would be.
fn resolve_real_gh_from(
    opt: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    self_exe: Option<&Path>,
    fixed: &[PathBuf],
) -> Result<PathBuf, (i32, String)> {
    let judged =
        |path: &Path| !self_exe.is_some_and(|me| same_file(path, me)) && !might_wrap_gh_paced(path);
    let chosen: Option<(PathBuf, &str)> = match opt {
        Some(p) => Some((PathBuf::from(p), "--real-gh")),
        None => env("GH_PACED_REAL_GH")
            .filter(|p| !p.is_empty())
            .map(|p| (PathBuf::from(p), "GH_PACED_REAL_GH")),
    };
    match chosen {
        Some((p, source)) => {
            if !p.is_absolute() {
                return Err((
                    EXIT_CONFIG,
                    format!(
                        "{source} must be an absolute path, got {}",
                        crate::identity::strip_credentials(&p.display().to_string())
                    ),
                ));
            }
            if !p.is_file() {
                return Err((
                    EXIT_NO_GH,
                    format!(
                        "{source} {} does not exist or is not a file",
                        crate::identity::strip_credentials(&p.display().to_string())
                    ),
                ));
            }
            if !judged(&p) {
                return Err((
                    EXIT_CONFIG,
                    format!(
                        "{source} {} is gh-paced itself or a file that might wrap it (a \
                         hardlink counts, since identity is device and inode), and pacing a \
                         wrapper again proves one account outside while the inner one proves \
                         another; point it at the real GitHub CLI",
                        crate::identity::strip_credentials(&p.display().to_string())
                    ),
                ));
            }
            Ok(p)
        }
        None => {
            let files: Vec<PathBuf> = fixed
                .iter()
                .filter(|p| is_executable_file(p))
                .cloned()
                .collect();
            if let Some(p) = files.iter().find(|p| judged(p)) {
                return Ok(p.clone());
            }
            if files.is_empty() {
                Err((
                    EXIT_NO_GH,
                    format!(
                        "no real gh found at {}; pass --real-gh PATH",
                        fixed
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(" or ")
                    ),
                ))
            } else {
                Err((
                    EXIT_CONFIG,
                    "the gh in the fixed locations is gh-paced itself or a file that might \
                     wrap it, so nothing there is the real GitHub CLI; pass --real-gh PATH"
                        .to_string(),
                ))
            }
        }
    }
}

fn short_host() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most buf.len() bytes into a valid buffer.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return "unknown".to_string();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let full = String::from_utf8_lossy(&buf[..end]).to_string();
    full.split('.').next().unwrap_or("unknown").to_string()
}

fn read_stdin_capped(limit: usize, within_secs: Option<f64>) -> std::io::Result<Vec<u8>> {
    use std::os::unix::io::AsRawFd as _;
    let Some(within) = within_secs else {
        let mut buf = Vec::new();
        std::io::stdin()
            .lock()
            .take(u64::try_from(limit).unwrap_or(u64::MAX))
            .read_to_end(&mut buf)?;
        return Ok(buf);
    };
    // A git credential request, read inside what's left of its wait bound.
    // Reading it to end of file with no clock on it held the helper past
    // that bound whenever a peer kept the pipe open, and git then never
    // heard `quit=1`. Polling also covers a terminal, which used to skip
    // the host judgement entirely: git pipes the request, but a person
    // testing the helper by hand types it, and gh answers a same-family
    // host from the environment token either way.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(within.max(0.0));
    let fd = std::io::stdin().as_raw_fd();
    let mut buf = Vec::new();
    while buf.len() < limit {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, valid for the call.
        let rc = unsafe {
            libc::poll(
                &mut pollfd,
                1,
                i32::try_from(left.as_millis()).unwrap_or(i32::MAX),
            )
        };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if rc == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the request didn't arrive within the git credential wait bound",
            ));
        }
        let mut chunk = [0u8; 8192];
        let want = chunk.len().min(limit - buf.len());
        // SAFETY: chunk is valid for `want` bytes.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), want) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..usize::try_from(n).unwrap_or(0)]);
    }
    Ok(buf)
}

fn run_paced(
    account: Option<String>,
    hostname: Option<String>,
    real_gh: Option<String>,
    admin_allow_file: Option<String>,
    gh_args: Vec<String>,
) -> i32 {
    // Recognised before anything can refuse it. Only a command line naming `git-credential` is
    // classified this early, so no other command pays for a reading here.
    let mut credential = is_git_credential(&gh_args, &Config::default());
    let mut gh_started = false;
    let outcome = paced_outcome(
        account,
        hostname,
        real_gh,
        admin_allow_file,
        &gh_args,
        &mut credential,
        &mut gh_started,
    );
    if answers_quit(credential, gh_started, outcome) {
        // git then stops at once instead of trying another helper or prompting on a terminal
        // while it holds its caller's locks.
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(b"quit=1\n").and_then(|()| out.flush());
    }
    match outcome {
        Outcome::Exit(code) => code,
        Outcome::Signal(sig) => die_by_signal(sig),
    }
}

/// Run one paced command line. Sets `credential` when the wrapper classifies it as
/// GIT_CREDENTIAL (after gh alias expansion), and `gh_started` once gh was started.
fn paced_outcome(
    account: Option<String>,
    hostname: Option<String>,
    real_gh: Option<String>,
    admin_allow_file: Option<String>,
    gh_args: &[String],
    credential: &mut bool,
    gh_started: &mut bool,
) -> Outcome {
    let account = match account_from(account) {
        Ok(a) => a,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let github_host = match hostname_from(hostname) {
        Ok(h) => h,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let depth: u32 = env_var("GH_PACED_DEPTH")
        .and_then(|d| d.trim().parse().ok())
        .unwrap_or(0);
    if depth >= MAX_DEPTH {
        eprintln!(
            "GH-PACED REFUSED [{account}] gh-paced is nested {depth} deep (limit {MAX_DEPTH}); \
             an alias or extension is probably calling gh in a loop (exit {EXIT_REFUSED})"
        );
        return Outcome::Exit(EXIT_REFUSED);
    }
    // The program and the nesting state get the same rule: a non-UTF-8
    // value read as unset would quietly fall back to the fixed
    // locations, or to no nesting at all.
    for name in [
        "GH_PACED_REAL_GH",
        "GH_PACED_DEPTH",
        "GH_PACED_INFLIGHT_CHAIN",
    ] {
        if let Err((code, e)) = env_text(name) {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    }
    let self_exe = std::env::current_exe().ok();
    let real_gh = match resolve_real_gh(real_gh.as_deref(), &env_var, self_exe.as_deref()) {
        Ok(p) => p,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let cfg = match load_config(admin_allow_file.as_deref()) {
        Ok(c) => c,
        Err((code, e)) => {
            loud_error(&e);
            return Outcome::Exit(code);
        }
    };
    let dir = match checked_state_dir() {
        Ok(d) => d,
        Err(e) => {
            loud_error(&format!("state directory: {e}"));
            return Outcome::Exit(EXIT_CONFIG);
        }
    };
    let chain: Vec<String> = env_var("GH_PACED_INFLIGHT_CHAIN")
        .map(|c| {
            c.split(',')
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let clock = RealClock;
    let runner = RealRunner;
    let pid = std::process::id();
    let now = crate::clock::Clock::now(&clock);
    let paths = Paths::new(dir, &account);
    let probe = paths.clone();
    let alive = move |h: &state::Holder| state::holder_alive_in(&probe, h);
    let mut w = Wrapper {
        clock: &clock,
        runner: &runner,
        cfg,
        paths,
        host: short_host(),
        real_gh,
        github_host,
        ambient_repo: env_var("GH_REPO").filter(|v| !v.trim().is_empty()),
        ambient_repo_unreadable: env_os("GH_REPO").is_some_and(|v| v.to_str().is_none()),
        identity_token: None,
        echo: true,
        messages: Vec::new(),
        printed: 0,
        stdin_is_tty: stdin_is_tty(),
        stdin_reader: Box::new(read_stdin_capped),
        chain,
        depth,
        alive: &alive,
        inherited_leases: state::inherited_locked_file_ids(),
        pid,
        start_ticks: state::process_start_ticks(pid).unwrap_or(0),
        nonce: state::new_nonce(now),
        gh_aliases: crate::alias::GhAliases::load_checked(&env_var, &env_os),
        alias_note: None,
        body_bytes_used: 0,
        editor_guard_env: crate::editor::guard_env(&env_var, self_exe.as_deref(), &account),
        self_exe,
        stderr_deadline: None,
        gh_started: false,
        credential_started: None,
        on_lock_contended: None,
    };
    let outcome = w.run(gh_args);
    *credential |= w.credential_started.is_some();
    *gh_started = w.gh_started;
    outcome
}

/// `gh-paced --drain ACCOUNT COMMAND STREAM`, started by gh-paced itself (see
/// [`crate::runner::drain`]). Pushback in what it delivers is recorded as a cooldown for
/// ACCOUNT and COMMAND, unless COMMAND is empty or the configuration or state directory cannot
/// be read; the bytes are delivered either way. Configuration warnings were already printed by
/// the gh-paced that started it, so they are not repeated into the stream.
fn run_drain(args: &[String]) -> i32 {
    use crate::clock::Clock;
    let (Some(account), Some(command), Some(which)) = (
        args.first(),
        args.get(1),
        args.get(2)
            .and_then(|s| crate::runner::Stream::from_name(s)),
    ) else {
        loud_error(&format!(
            "{} is started by gh-paced itself: gh-paced {} ACCOUNT COMMAND err|out",
            crate::wrapper::DRAIN_FLAG,
            crate::wrapper::DRAIN_FLAG
        ));
        return EXIT_USAGE;
    };
    let mut hook = None;
    if !command.is_empty() && state::valid_account(account) {
        let path = config_path(&env_var);
        let (path, explicit) = match &path {
            Some((p, e)) => (Some(p.as_path()), *e),
            None => (None, false),
        };
        if let (Ok((cfg, _)), Ok(dir)) =
            (Config::load(path, explicit, &env_var), checked_state_dir())
        {
            let paths = Paths::new(dir, account);
            let (account, command) = (account.clone(), command.clone());
            hook = Some(crate::runner::PushbackHook(std::sync::Arc::new(
                move |s: &crate::pushback::Scanner| {
                    let Some(pb) = s.verdict(&cfg) else {
                        return;
                    };
                    let recorded = crate::wrapper::publish_cooldown(
                        &paths,
                        cfg.lock_wait_secs,
                        RealClock.now(),
                        &pb,
                        &command,
                    );
                    let what = match recorded {
                        Ok(_) if pb.has_no_end() => {
                            "cooldown with no end time recorded".to_string()
                        }
                        Ok(_) => format!("cooldown of {:.0} s recorded", pb.cooldown_secs),
                        Err(e) => format!("the cooldown could not be recorded: {e}"),
                    };
                    let line = format!(
                        "GH-PACED PUSHBACK [{account}] {} in output written after gh exited \
                         (`{command}`): {what}. Never switch accounts to get around it.\n",
                        pb.reason
                    );
                    crate::runner::write_fd_all(2, line.as_bytes());
                },
            )));
        }
    }
    crate::runner::drain(which, hook.as_ref())
}

fn run_status(args: &[String], json: bool) -> i32 {
    let mut account = None;
    let mut all = false;
    let mut help = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => help = true,
            "--all" => all = true,
            "--json" => {}
            "--account" => {
                i += 1;
                let Some(a) = args.get(i) else {
                    return fail(json, Some("status"), EXIT_USAGE, "--account needs a value");
                };
                account = Some(a.clone());
            }
            other => {
                if let Some(a) = other.strip_prefix("--account=") {
                    account = Some(a.to_string());
                } else {
                    return fail(
                        json,
                        Some("status"),
                        EXIT_USAGE,
                        &format!(
                            "status: unknown argument {} (see gh-paced status --help)",
                            shown_argument(other)
                        ),
                    );
                }
            }
        }
        i += 1;
    }
    // Help stands alone apart from --json, which leaves it text. Printing it the moment the
    // parser met it let `status --help --bogus` succeed on half a line.
    if help {
        if all || account.is_some() {
            return fail(
                json,
                Some("status"),
                EXIT_USAGE,
                "status: --help stands alone (see gh-paced status --help)",
            );
        }
        print!("{STATUS_HELP}");
        return 0;
    }
    // The line is judged before any file is read, so a bad configuration can't turn a usage
    // error into a configuration error. The account itself may come from the environment,
    // which reading no file settles.
    if all && account.is_some() {
        return fail(
            json,
            Some("status"),
            EXIT_USAGE,
            "status: --all and --account are exclusive",
        );
    }
    let single = if all {
        None
    } else {
        match account_from(account) {
            Ok(a) => Some(a),
            Err((code, e)) => return fail(json, Some("status"), code, &e),
        }
    };
    let cfg = match load_config(None) {
        Ok(c) => c,
        Err((code, e)) => return fail(json, Some("status"), code, &e),
    };
    let dir = match checked_state_dir() {
        Ok(d) => d,
        Err(e) => {
            return fail(
                json,
                Some("status"),
                EXIT_CONFIG,
                &format!("state directory: {e}"),
            )
        }
    };
    let accounts = match single {
        Some(a) => vec![a],
        // A directory that can't be listed isn't a partial report, because there are no account
        // positions to be partial about. It's the one error, exactly as the same directory named
        // for one account already earned, instead of the empty array `--all` used to answer.
        None => match status::accounts(&dir) {
            Ok(accounts) => accounts,
            Err(e) => {
                return fail(
                    json,
                    Some("status"),
                    EXIT_CONFIG,
                    &format!("state directory: {e}"),
                )
            }
        },
    };
    let now = crate::clock::Clock::now(&RealClock);
    let mut reports = Vec::new();
    let mut rc = 0;
    for a in &accounts {
        match status::report(&Paths::new(dir.clone(), a), &cfg, now) {
            Ok(r) => reports.push(StatusOutput::Report(Box::new(r))),
            Err(e) => {
                let e = format!("status for {a}: {e}");
                loud_error(&e);
                rc = EXIT_CONFIG;
                // JSON used to answer null for one failed account and quietly drop a failed
                // one from --all, although status is the command people run when everything
                // else is stuck. The document takes the failed account's place, in account
                // order, and the accounts that could be read keep their established shape.
                if json {
                    reports.push(StatusOutput::Error(error_document(
                        Some("status"),
                        &e,
                        EXIT_CONFIG,
                    )));
                }
            }
        }
    }
    if json {
        if all {
            println!(
                "{}",
                serde_json::to_string_pretty(&reports).unwrap_or_default()
            );
        } else {
            let v = reports
                .into_iter()
                .next()
                .expect("one account makes a report or an error document");
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        }
    } else if reports.is_empty() && all && rc == 0 {
        println!("gh-paced: no account state in {}", dir.display());
    } else {
        for r in &reports {
            if let StatusOutput::Report(r) = r {
                print!("{}", status::render(r));
            }
        }
    }
    rc
}

fn run_classify(args: &[String], json: bool) -> i32 {
    let mut help = false;
    let mut admin_allow_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => help = true,
            "--json" => {}
            "--admin-allow-file" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return fail(
                        json,
                        Some("classify"),
                        EXIT_USAGE,
                        "--admin-allow-file needs a value",
                    );
                };
                admin_allow_file = Some(v.clone());
            }
            "--" => break,
            other => {
                if let Some(v) = other.strip_prefix("--admin-allow-file=") {
                    admin_allow_file = Some(v.to_string());
                } else {
                    return fail(
                        json,
                        Some("classify"),
                        EXIT_USAGE,
                        &format!(
                            "classify: unknown argument {}; put gh arguments after `--`",
                            shown_argument(other)
                        ),
                    );
                }
            }
        }
        i += 1;
    }
    if help {
        if admin_allow_file.is_some() || i < args.len() {
            return fail(
                json,
                Some("classify"),
                EXIT_USAGE,
                "classify: --help stands alone (see gh-paced classify --help)",
            );
        }
        print!("{CLASSIFY_HELP}");
        return 0;
    }
    if i >= args.len() {
        return fail(
            json,
            Some("classify"),
            EXIT_USAGE,
            "classify: missing `--` before the gh arguments",
        );
    }
    if admin_allow_file.as_deref() == Some("") {
        return fail(
            json,
            Some("classify"),
            EXIT_USAGE,
            "--admin-allow-file needs a path; an empty one doesn't name a file",
        );
    }
    let cfg = match load_config(admin_allow_file.as_deref()) {
        Ok(c) => c,
        Err((code, e)) => return fail(json, Some("classify"), code, &e),
    };
    let mut gh_args = args[i + 1..].to_vec();
    let mut alias_note = None;
    let mut alias_refusal = None;
    match crate::alias::GhAliases::load_checked(&env_var, &env_os).resolve(&gh_args) {
        crate::alias::Resolution::NotAlias => {}
        crate::alias::Resolution::Expanded { argv, chain } => {
            // Redacted as a message may show it: classify prints what
            // it was given, and an expansion can hold a body or a token.
            let c = classify(&argv, &cfg);
            alias_note = Some(format!(
                "`{}` -> `{}`",
                crate::identity::strip_credentials(&chain.join("` -> `")),
                crate::guard::redacted_line(&c, &argv).join(" ")
            ));
            gh_args = argv;
        }
        crate::alias::Resolution::Shell { argv, chain } => {
            alias_note = Some(format!(
                "shell alias `{}`, which gh runs with `sh -c`",
                crate::identity::strip_credentials(&chain.join("` -> `"))
            ));
            gh_args = argv;
        }
        crate::alias::Resolution::Refused { reason, .. } => alias_refusal = Some(reason),
    }
    let mut c = classify(&gh_args, &cfg);
    if let Some(r) = alias_refusal {
        c.refusal = Some(r);
    }
    // The classification is cleaned at its source; this is only the
    // backstop the audit append also applies.
    c.command = crate::identity::strip_credentials(&c.command);
    c.reason = crate::identity::strip_credentials(&c.reason);
    c.warnings = c
        .warnings
        .iter()
        .map(|w| crate::identity::strip_credentials(w))
        .collect();
    c.refusal = c.refusal.as_deref().map(crate::identity::strip_credentials);
    let alias_note = alias_note
        .as_deref()
        .map(crate::identity::strip_credentials);
    if json {
        // Typed for the same reason the error document is: field
        // order shouldn't depend on a workspace feature.
        #[derive(serde::Serialize)]
        struct Classification<'a> {
            class: &'a str,
            cost: u32,
            command: &'a str,
            reason: &'a str,
            warnings: &'a [String],
            refusal: &'a Option<String>,
            alias: &'a Option<String>,
            admin_allow: &'a Option<crate::admin_allow::AdminAllow>,
        }
        let v = Classification {
            class: c.class.name(),
            cost: c.cost,
            command: &c.command,
            reason: &c.reason,
            warnings: &c.warnings,
            refusal: &c.refusal,
            alias: &alias_note,
            admin_allow: &c.admin_allow,
        };
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        println!("class:   {}", c.class.name());
        println!("cost:    {}", c.cost);
        println!("command: {}", c.command);
        println!("reason:  {}", c.reason);
        if let Some(a) = &alias_note {
            println!("alias:   {a}");
        }
        for w in &c.warnings {
            println!("warning: {w}");
        }
        if let Some(a) = &c.admin_allow {
            let fields = if a.fields.is_empty() {
                "-".to_string()
            } else {
                a.fields.join(",")
            };
            println!("admin-allow: {} {} fields={}", a.method, a.path, fields);
        }
        if let Some(r) = &c.refusal {
            println!("REFUSED: {r}");
        }
    }
    0
}

/// Run the command line (without the program name) and return the exit status.
pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    let argv: Vec<OsString> = args.collect();
    let command = command_in_argv(&argv);
    let json = json_requested(&argv, command);
    let args = match to_strings(argv.into_iter()) {
        Ok(a) => a,
        Err(e) => return fail(json, command, EXIT_USAGE, &e),
    };
    // Leading copies of --json may stand before one of gh-paced's own commands and nothing
    // else. A paced call's stdout belongs to gh alone, and the protocol flags keep the exact
    // argv the programs that start them spell, so neither takes the flag in that position.
    let start = args.iter().take_while(|a| a.as_str() == "--json").count();
    if start > 0
        && !matches!(
            args.get(start).map(String::as_str),
            Some(
                "status"
                    | "classify"
                    | "quickstart"
                    | "userguide"
                    | "help"
                    | "--help"
                    | "-h"
                    | "--version"
            )
        )
    {
        return fail(
            json,
            None,
            EXIT_USAGE,
            "--json goes with status or classify; a paced call's stdout belongs to gh, \
             so put gh's own --json after `--`",
        );
    }
    let own = &args[start..];
    // Help and the version stay text beside --json, because neither is a report. The guides
    // refuse extra arguments outright instead of printing over half a line: `quickstart
    // --json` and `--version --bogus` both used to succeed while dropping what followed.
    let extra = |rest: &[String]| rest.iter().find(|a| a.as_str() != "--json").cloned();
    match own.first().map(String::as_str) {
        None => {
            print!("{HELP}");
            return EXIT_USAGE;
        }
        Some("help") => {
            let topics: Vec<&String> = own[1..].iter().filter(|a| a.as_str() != "--json").collect();
            match topics.as_slice() {
                [] => print!("{HELP}"),
                [t] if t.as_str() == "status" => print!("{STATUS_HELP}"),
                [t] if t.as_str() == "classify" => print!("{CLASSIFY_HELP}"),
                _ => {
                    return fail(
                        json,
                        Some("help"),
                        EXIT_USAGE,
                        "help takes at most one topic: status or classify",
                    )
                }
            }
            return 0;
        }
        Some("--help" | "-h") => {
            if let Some(a) = extra(&own[1..]) {
                return fail(
                    json,
                    Some("help"),
                    EXIT_USAGE,
                    &format!(
                        "unknown argument {} after --help; try `gh-paced help status`",
                        shown_argument(&a)
                    ),
                );
            }
            print!("{HELP}");
            return 0;
        }
        Some("--version") => {
            if let Some(a) = extra(&own[1..]) {
                return fail(
                    json,
                    Some("version"),
                    EXIT_USAGE,
                    &format!("unknown argument {} after --version", shown_argument(&a)),
                );
            }
            println!(
                "gh-paced {}\ncommit {}",
                env!("CARGO_PKG_VERSION"),
                build_stamp::commit_text(
                    option_env!("GH_PACED_BUILD_COMMIT"),
                    option_env!("GH_PACED_BUILD_DIRTY")
                )
            );
            return 0;
        }
        Some(name @ ("quickstart" | "userguide")) => {
            if start > 0 || !own[1..].is_empty() {
                return fail(
                    json,
                    command,
                    EXIT_USAGE,
                    &format!("{name} is text and takes no arguments"),
                );
            }
            print!(
                "{}",
                if name == "quickstart" {
                    crate::QUICKSTART
                } else {
                    crate::USER_GUIDE
                }
            );
            return 0;
        }
        Some("status") => return run_status(&own[1..], json),
        Some(crate::editor::EDIT_GUARD_FLAG) => {
            let cfg = match load_config(None) {
                Ok(c) => c,
                Err((code, e)) => {
                    loud_error(&e);
                    return code;
                }
            };
            return crate::editor::run_guard(&own[1..], &env_var, &cfg);
        }
        Some(crate::wrapper::DRAIN_FLAG) => return run_drain(&own[1..]),
        Some("classify") => return run_classify(&own[1..], json),
        _ => {}
    }
    // A paced line. Any exact --json before `--` refuses here, before gh starts, which is why
    // the error document can't mix with gh's output; a valid paced line therefore never asks
    // for JSON, and its runtime failures keep their established streams and statuses.
    let mut account = None;
    let mut hostname = None;
    let mut real_gh = None;
    let mut admin_allow_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--" => {
                if admin_allow_file.as_deref() == Some("") {
                    return fail(
                        json,
                        None,
                        EXIT_USAGE,
                        "--admin-allow-file needs a path; an empty one doesn't name a file",
                    );
                }
                return run_paced(
                    account,
                    hostname,
                    real_gh,
                    admin_allow_file,
                    args[i + 1..].to_vec(),
                );
            }
            "--json" => {
                return fail(
                    json,
                    None,
                    EXIT_USAGE,
                    "--json goes with status or classify; a paced call's stdout belongs to gh, \
                     so put gh's own --json after `--`",
                );
            }
            "--account" | "--hostname" | "--real-gh" | "--admin-allow-file" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return fail(json, None, EXIT_USAGE, &format!("{a} needs a value"));
                };
                if a == "--account" {
                    account = Some(v.clone());
                } else if a == "--hostname" {
                    hostname = Some(v.clone());
                } else if a == "--real-gh" {
                    real_gh = Some(v.clone());
                } else {
                    admin_allow_file = Some(v.clone());
                }
            }
            _ => {
                if let Some(v) = a.strip_prefix("--account=") {
                    account = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--hostname=") {
                    hostname = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--real-gh=") {
                    real_gh = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--admin-allow-file=") {
                    admin_allow_file = Some(v.to_string());
                } else {
                    return fail(
                        json,
                        None,
                        EXIT_USAGE,
                        &format!(
                            "unknown argument {}; gh arguments go after `--` (gh-paced --account NAME -- <gh args>)",
                            shown_argument(a)
                        ),
                    );
                }
            }
        }
        i += 1;
    }
    fail(
        json,
        None,
        EXIT_USAGE,
        "missing `--` before the gh arguments (gh-paced --account NAME -- <gh args>)",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// The scan as `main` runs it: the command first, then the flag it may spend words on.
    fn json(args: &[&str]) -> bool {
        let argv = argv(args);
        json_requested(&argv, command_in_argv(&argv))
    }

    #[test]
    fn only_the_exact_json_before_the_separator_counts() {
        assert!(json(&["--json", "status"]));
        assert!(json(&["status", "--bogus", "--json"]));
        assert!(json(&["classify", "--json", "--", "pr", "view"]));
        // gh's own flag, a spelling gh-paced doesn't accept, and a value flag's value.
        assert!(!json(&[
            "classify", "--", "pr", "view", "1", "--json", "state"
        ]));
        assert!(!json(&["--account", "x", "--", "pr", "view", "--json"]));
        assert!(!json(&["status", "--json=true"]));
        assert!(!json(&["status", "--account", "--json"]));
        assert!(!json(&[
            "classify",
            "--admin-allow-file",
            "--json",
            "--",
            "pr",
            "view"
        ]));
        assert!(!json(&["status", "--account=--json"]));
        // A paced line's own value flags still spend their word.
        assert!(!json(&["--real-gh", "--json", "--", "pr", "view"]));
        assert!(!json(&["--account", "--json", "--", "pr", "view"]));
        assert!(!json(&["--hostname", "--json", "--", "pr", "view"]));
        // A flag that doesn't belong to the command spends nothing, so the exact flag behind it
        // still earns the document the guide promises. The guides and help take no values.
        assert!(json(&["status", "--real-gh", "--json"]));
        assert!(json(&["status", "--admin-allow-file", "--json"]));
        assert!(json(&["classify", "--account", "--json", "--", "pr"]));
        assert!(json(&["help", "--account", "--json"]));
        assert!(json(&["--version", "--account", "--json"]));
        assert!(json(&["quickstart", "--account", "--json"]));
    }

    #[test]
    fn a_command_stands_first_or_behind_leading_json() {
        assert_eq!(command_in_argv(&argv(&["status"])), Some("status"));
        assert_eq!(
            command_in_argv(&argv(&["--json", "--json", "classify"])),
            Some("classify")
        );
        assert_eq!(command_in_argv(&argv(&["--help"])), Some("help"));
        assert_eq!(command_in_argv(&argv(&["--version"])), Some("version"));
        assert_eq!(command_in_argv(&argv(&["--bogus", "status"])), None);
        assert_eq!(
            command_in_argv(&argv(&["--account", "x", "--", "status"])),
            None
        );
        assert_eq!(command_in_argv(&argv(&["--drain"])), None);
        assert_eq!(command_in_argv(&argv(&[])), None);
    }

    /// A plausible ELF64 header with its one program header inside the
    /// file, and a mention behind it: the skip is for this shape, not
    /// for the magic a shell script can open with.
    fn elf_file() -> Vec<u8> {
        let mut text = vec![0u8; 64 + 56];
        text[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        text[16..18].copy_from_slice(&3u16.to_le_bytes());
        text[18..20].copy_from_slice(&62u16.to_le_bytes());
        text[20..24].copy_from_slice(&1u32.to_le_bytes());
        text[24..32].copy_from_slice(&0x1000u64.to_le_bytes());
        text[32..40].copy_from_slice(&64u64.to_le_bytes());
        text[52..54].copy_from_slice(&64u16.to_le_bytes());
        text[54..56].copy_from_slice(&56u16.to_le_bytes());
        text[56..58].copy_from_slice(&1u16.to_le_bytes());
        text.extend_from_slice(b"gh-paced");
        text
    }

    #[test]
    fn only_a_plausible_elf_skips_the_real_gh_scan() {
        let elf = elf_file();
        assert!(plausible_elf(&elf[..64], elf.len() as u64));
        // Each field the reading vouches for, broken one at a time,
        // plus a table past the end of the file and a short head.
        for at in [4, 5, 6, 16, 18, 20, 25, 32, 52, 54, 56] {
            let mut broken = elf.clone();
            broken[at] = 0;
            assert!(
                !plausible_elf(&broken[..64], broken.len() as u64),
                "byte {at}"
            );
        }
        assert!(!plausible_elf(&elf[..64], 100));
        assert!(!plausible_elf(&elf[..40], elf.len() as u64));
        assert!(!plausible_elf(b"\x7fELF\necho ran\n", 14));
    }

    #[test]
    fn a_fixed_location_that_cant_run_doesnt_block_the_next_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!(
            "gh-paced-fixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, bytes: &[u8], mode: u32| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let clean = put("clean", b"#!/bin/sh\nexit 0\n", 0o755);
        // Clean but not executable this user can run, a directory, and
        // a shebangless wrapper first: the real gh behind them wins.
        // Nothing here is executed, so writing from this process can't
        // meet the busy race the process tests write around.
        let plain = put("plain", b"#!/bin/sh\nexit 0\n", 0o644);
        let unusable = put("unusable", b"#!/bin/sh\nexit 0\n", 0o001);
        let wrapper = put("wrapper", b"exec /opt/gh-paced --account x\n", 0o755);
        let elf = put("elf", &elf_file(), 0o755);
        let env = |_: &str| None;
        assert_eq!(
            resolve_real_gh_from(None, &env, None, &[plain.clone(), clean.clone()]).unwrap(),
            clean
        );
        assert_eq!(
            resolve_real_gh_from(
                None,
                &env,
                None,
                &[unusable, wrapper.clone(), dir.clone(), clean.clone()]
            )
            .unwrap(),
            clean
        );
        // A plausible ELF carrying the word answers, since the scan
        // never reads a large real binary.
        assert_eq!(
            resolve_real_gh_from(None, &env, None, std::slice::from_ref(&elf)).unwrap(),
            elf
        );
        // Nothing executable is no gh at 127; only wrappers is a
        // configuration error, as before.
        assert_eq!(
            resolve_real_gh_from(None, &env, None, &[plain, dir.join("missing")])
                .unwrap_err()
                .0,
            EXIT_NO_GH
        );
        assert_eq!(
            resolve_real_gh_from(None, &env, None, &[wrapper])
                .unwrap_err()
                .0,
            EXIT_CONFIG
        );
        // A first read that fails counts, where it used to read as
        // clean: opening a directory succeeds and reading it doesn't.
        assert!(might_wrap_gh_paced(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A call refused before the wrapper exists classifies zero
    /// times, or once where `git-credential` stands on the line
    /// and the early check had to decide. This is the one count a
    /// shipped test can pin whole, because the refusal needs no
    /// environment, state or runner; the wrapper's own counts
    /// stand beside it in `wrapper::tests`, and the composition
    /// of the two in one process would take production
    /// instrumentation.
    #[test]
    fn a_call_refused_before_the_wrapper_classifies_nothing() {
        use crate::classify::{classify_calls, reset_classify_calls};
        reset_classify_calls();
        assert_eq!(
            run_paced(
                Some("bad account!".into()),
                None,
                None,
                None,
                vec!["api".into(), "repos/o/r".into()],
            ),
            EXIT_USAGE
        );
        assert_eq!(classify_calls(), 0);
        reset_classify_calls();
        assert_eq!(
            run_paced(
                Some("bad account!".into()),
                None,
                None,
                None,
                vec!["auth".into(), "git-credential".into(), "get".into()],
            ),
            EXIT_USAGE
        );
        assert_eq!(classify_calls(), 1);
    }
}
