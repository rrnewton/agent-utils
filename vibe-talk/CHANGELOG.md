# Changelog

Every version of vibe-talk, newest first. The version lives in `Cargo.toml` and
here; the running server reports it in `vibe-talk --version`, in `/healthz`, at
the top of `vibe-talk doctor` output, and in Settings under Server.

How versions move (semver while below 1.0):

- **MINOR** for a feature or behaviour change you would notice: the interface,
  the sync model, a default, or a removed setting. A removed setting is a
  MINOR bump, and its entry says what to do instead.
- **PATCH** for fixes.
- **MAJOR** (from 1.0) for a breaking contract or configuration change;
  below 1.0 that is a MINOR, saying what to do instead.
- The bump rides in the change that earns it, or in a bump commit landed right
  after a batch. A feature is not done until the version says it exists, so
  "make sure it is at least X.Y.Z" is a statement about features.
- Release tags come later, with their own tooling. Until then, this file and
  the crate version are the record.

## 0.47.6 — 2026-12-29

The daily page names who actually answered, and 0.47.0's promise that series differing in model aren't pooled needs correcting plainly, because the model in that identity was the configured first backend's (`#3457 understanding-metric-report`). Daily read it from the configuration after the calls returned, whatever happened at runtime, and none of its seven call sites asked for the winner the completion already held. A week where the primary sat quota-exhausted and a fallback wrote everything therefore pooled seamlessly with the week before, under the primary's name, and no break appeared — while a saved Daily summary read "failover" beside a model that may not have written a word of it. Records written that way can't be repaired after the fact, which is why this lands before data accumulates rather than as a follow-up.

Every call site captures its winner now, once for the three issues that share them. The record keeps the summary, each chunk, the repair, the learning lookups and pending extraction by role, backend beside an optional model, because chunks and a merge can land on different providers as cooldowns expire mid-run and pending runs before the fetch, so even a quiet day can carry attribution. The series identity carries a normalized form — the summary's winner beside every distinct winner — since which phases happened to run isn't the ruler, while a fallback answering anything is. The same model name through a different harness splits too, an unknown model stays unknown, and a call every backend failed has no winner at all. A lookup's log line names the winner its outcome rests on with the first attempt's beside it where a scope retry ran, a learned row's author is the call that verified it, and a repaired summary's stamp names the repair. Discuss stops borrowing the configured name for an unnamed winner, and its chunks log theirs.

Older records read as unattributed beside their configured model, in the export, the text report and the panel alike. They never pool with a measured run, however the name reads, because nothing in them can reconstruct who answered.

Two rates stop flattering the days they can't measure. The sourced share now needs a whole unknown list and a scanned summary, the way the language rates do: its term set is defined terms plus the unknowns the parser kept, so a missing heading left defined terms alone in the denominator and the fixture printed a perfect score for a day nobody measured. The counts stand beside the absent share. A WTF? model row also says what it conditions on — only the presses that reached a model and got an answer from it — while cache hits, no-evidence misses, unattempted presses and calls every backend failed stand where no model answered. The fixture no longer stamps a model on a no-evidence press the resolver would never produce that way.

The extractor moves to `v12`, the record shape to 8, the export to `understanding-export/v3`, the lookup engine to `wtf-engine-6` and the lookup shape to 4, because a formatter that still read a model string would draw the old claim over new numbers and an older export meets the regenerate message. Nothing denies unknown fields, so a rollback build still reads what this one wrote. The review's smaller notes still stand by name: the formatter's privacy check is a denylist where an allowlist would be true, unanswered requests drop how old a snapshot is, torn lines cover the whole history rather than the window, and nothing in the repository writes the export on a schedule yet. Nothing here enables Daily, restarts a service, or changes a live asking switch.

## 0.47.5 — 2026-12-29

The label count stops inventing verbs, initials and separated counts, and 0.47.1's claim that its corpus finally measured ordinary English in quantity needs narrowing before it's true (`#3463 glossary-reference-classes`). That entry had fixed sentence starts and measured them properly, but four ordinary lines still produced more invented labels than the whole corpus reported: seven closed heads used as verbs, three people's initials, and five counts a comma or a dash had separated. A precision number that stops at the shapes the fix handled doesn't mean what a reader takes it to mean.

The rules refuse those shapes now. A digit with a plural noun behind it quantifies that noun where the head hasn't earned its capital, modifiers and partitives included, so `we test 3 new lanes`, `Run 4 checks` and `Team 5 members` hold no label while `Gate 3 checks failed` and `PR 12 checks failed` keep theirs, because a capital mid-sentence is what a capital is for. A subject, a modal or an imperative adverb settles a lowercase verb head even where the noun went unsaid. A lone capital behind an open head doesn't count at all, since shape can't tell `Alice B replied` from `Moonbase B is next`; the closed heads keep `Plan B` and `Model S`, and a hyphen keeps `Zephyr-B`. Commas, dashes, pipes, slashes, bullets and a token's own quote or bracket all open a fragment the way a heading colon already did, and a colon on the head itself makes a heading whose value is a count.

The corpus carries every one of those shapes in quantity and expects what English means, so the numbers show the price rather than hiding it. Labels read 108 hits with 3 invented and 26 missed, linked references 12 with none of either, bare references 17 with a bus route and a tilde fence invented, and deictic phrases 20 with a grammar example invented. Real labels behind a separator, a plural noun or a lone capital are misses in there by name, because precision is what this class was asked for and a label nobody can tell from a count is cheaper missed than invented. Fixture precision still isn't live precision.

Two overclaims beside them close as well. A recognised scheme without slashes masks whole, so `mailto:`, `data:`, `urn:`, `tel:` and their kin don't leak bare references, while an unrecognised word in front of a colon isn't a scheme here and `note:#3463` still counts. A stylesheet colour is read from its declaration rather than the word in front of the hex, which is what `border: 1px solid #123456`, a gradient's second stop and `box-shadow: 0 0 4px #123456` needed; an issue standing beside the colour still counts. A press's log line also keeps which way its scope retry failed instead of the API overwriting the resolver's code, a retry's shape errors keep their evidence, and the last internal comment still saying "labels nobody registered or reported" now says what the record says.

Reference shapes move to `v3` and the extractor to `v11`, because neither count is the `v10` count and no series should pool them; the record shape stays 7 and the export schema doesn't move, since no field changed. Candidates don't move, an older series keeps its own versions, and nothing here enables Daily, restarts a service, or changes a live asking switch. Which model answered a lookup is still the configured one in this commit, and the attribution fix that serves this issue beside `#3457 understanding-metric-report` and `#3464 daily-repair-pass` lands as its own slice rather than half of it here.

## 0.47.4 — 2026-12-29

Discuss gets its credential capture at last, and two claims 0.46.1 made need correcting plainly (`#3469 system-messages-page`). That entry listed Discuss among the owners that capture where they start, but the page passed the capture to a view that didn't declare it and the panel kept a default that always answered true, so every check there was dead code in production and a saved summary could draw and persist its coverage behind a swap. A hosted call could also stay connected with no microphone, because standing the recording down returned from `onopen` whole after the initiation frames had gone out. The capture now runs through the view, one held capture covers the open, rescope, preview and record reads, the quiet record reads carry their landing's capture, and read-aloud asks before the summary reaches the speech owner.

The rest is the review's short list of fresh captures, which only validate a replacement once the forget has already run. Settings re-asks behind adoption, pointing, the channel box and each picker fill, with the client-config apply judged whole again; the view switch, filter place, archive's autoplay advance, and navigation's preliminary step and jump highlight each keep their act's capture in front of helpers that would capture afresh. The unpack queue pumps with a fresh capture when room frees and on a repeated queue, while a call that stands its recording down still names itself and builds its microphone, including where drawing the recap notices the swap after the frames leave. The architecture check now proves production reaches every optional capture — 60 types, forwards resolved and unrecognized shapes refused — and the typecheck that would have caught Discuss is part of the focused evidence. Stills are retaken at this commit as its evidence packet, and the 0.46.1 entry's bare issue number now carries its slug.

Smaller instances from the same review still stand by name rather than by silence: gathered rows, timeline notices and the live baseline over a clear; the thread picker's conflated refusal with the pinned and island routes; autoplay's trail and the stored transcript's kept state; the diagnostics scroll trace, stream status flags and catalogue picker; the delivery interval and a titled send's thread opening; the major-view selector's pressed residual; and device speech checking only its ticket for the utterance itself, though its archive is guarded here. None of that needs another sixty-file sweep to name, and this commit doesn't claim it.

## 0.47.3 — 2026-12-29

A daily repair can't flip the claim it's glossing and file as repaired any more, and 0.46.3's promise needs correcting plainly rather than standing as written (`#3464 daily-repair-pass`). That entry said every changed sentence still made its claim under its own citations, with numbers and negations kept. The check behind it counted words, so it kept three quarters of a sentence in any order beside a few new ones, and the delta review proved the gap through the real handler: a rewrite glossed quiesce honestly while inserting "do not" in front of "survive", and the server replaced the summary, marked quiesce repaired, and cleared it from the reader's unknown terms. Trading "survive" for "vanish", deleting quiesce into "survive a reload after.", and adding "999" beside an honest gloss all filed the same way, and inside one sentence two claims could trade places around citations that never moved. Numbers and negations only had to survive at their old count, which catches a dropped "not" and doesn't see an added one, while an honest gloss easily earned the small foreign-word allowance an inserted "not" then spent.

The check now asks for what the prompt already promised. One scan reads a sentence's words and citations together — citation spans from the citation grammar itself, target spans from the one term-matching rule — so a malformed `[m: [not]` can't hide its negation, a lowercase `row` isn't spent as the registered `Row` beside it, and overlapping targets don't remove more than they cover. The draft's content words and citations, targets aside, have to stand in the new sentence in their old order, because a gloss is an insertion and a plain-words replacement removes only the target; a citation that merely moves across a word reads as a claim change, while a dropped or swapped one keeps its own refusal name. Negations and numbers then answer as counts in both directions, `can't` and spelled cardinals and `#3457` included, with the sentence's own targets plus the supporting definitions as the allowance — one target's "not" doesn't launder a flip in another target's sentence, a numeric target doesn't fail its own replacement, and keeping one twice doesn't exceed an allowance of one. The first sentence of the draft answers for each target, too, so a term that's gone there has to leave a definition word the rewrite added, which separates "the wait" from nothing and closes the first-use deletion a proper later gloss used to cover. The prompt says what the check does at last: first use in prose, the gloss inside that sentence, and the claim's order. Honest shapes pay for this, and the draft standing is the intended cost — a verb that conjugates irregularly, a number reformatted from `6,000` to `6000`, and any reordering for readability all refuse.

The two smaller findings are in, and the versions say which numbers moved. The unknown-terms parser dedupes with a set, since a terms section with tens of thousands of bullets shouldn't burn the task quadratically before anything can refuse it, and the structural test holds the exact distinct count at that size without asserting a clock. An oversized draft counts itself beside the parser-cut terms, through the record, the aggregate, the text report, the daily page's formatter and the shared fixture, whose truncated merge carries one; a draft between the repair bound and the metric's own used to read as a quiet day, and a handler test now sits in exactly that band. The extractor moves to `v10` rather than quietly rewriting what `v9` meant a commit after an earlier slice introduced it, the record shape moves to 7 for the new field, and the export moves to `understanding-export/v2` because the Python formatter requires the key the way it requires every other count, so a `v1` export meets the regenerate message. An older series keeps its own versions and reads that count unmeasured rather than as a zero. The checked identity also rides into unresolved terms and their unasked receipts, but the asking dedupe itself is deliberately deferred and named where it lives: standing requests, attempt history and the wire envelope all outlive the run and carry no key, so a wrong-case `row` can still be suppressed by `Row`'s standing request, which can only suppress or duplicate a definition request rather than clear an unknown.

What stands is the limit the code already named, with its neighbours priced beside it. Definition words worked in without sense pass, and so do an inserted "zeta" and an antonym beside an intact claim, because the allowance ordinary paraphrase needs can't tell those from "to finish filing" and judging sense is the second model call this pass exists not to make. Counting leaves its own edges, too: a packet negation can be spent in the wrong run of the right sentence, a supporting definition of a different target still counts because the plan carries no provenance, and a grammar insertion like "may survive" weakens a claim for free. None of that flips a claim the way an inserted "not" did, the tests pin each shape so a later tightening flips them only on purpose, and nothing here enables Daily, restarts a service, or changes a live asking switch.

## 0.47.2 — 2026-12-29

Delete doesn't report success over a term that stands any more, because the recording stamp now sits behind the store lock with the read it belongs to (`#3456 dated-glossary-definitions`). 0.46.2 was right that a meaning couldn't move between the read and the write, and the delta review found what that sentence didn't cover: replay sorts by the recording instant rather than by who appended first, while the Delete route stamped its retraction as an argument before the lock, coding-agent and reply-extraction rows carried a stamp from before their blocking tasks started, and the CLI stamped a decision the same way. Nothing makes the lock queue fair, so a meaning stamped half a second later that won the lock first stood over a deletion that had seen its scope, retracted it and answered `{"deleted": true}`. The judged twin was quieter but just as inconsistent, since a definition named a `supersedes` that replay placed after it and never became the standing gloss, although its caller returned it as defined.

All three judged writers therefore take no timestamp from a caller at all. `append_judged`, `retract_term` and `decide` evaluate a private clock closure after the migration and after their own locked read or checks, which puts each event behind everything the migration pass actually read, a legacy row a row-only process appended included. The store stamps a judged row itself before the caller makes the event, too, so the effective dates and the id describe the instant that really happened rather than one a caller took earlier; a coding-agent row now arrives with no stamp, and a reply row keeps its own only for the unconditional branch beside the proposal. `decide` getting the same treatment is the narrower case, because its moved-standing refusal protected the ordinary one, but proposal ids are deterministic and a proposal filed while the CLI waited sorted behind the decision that accepted it, where replay found nothing to decide. The library function loses its timestamp parameter with that change, while the crate isn't published and the operator's CLI behaves exactly as it did.

What stands is named where the code stands. The guarantee covers what the migration read while the host's clock doesn't step backwards and the store doesn't carry a future stamp, since taking the later of now and the latest stamp seen would record a time when the server plainly didn't record anything and let one hand-written 2030 event poison every later stamp for its term. Writers that append against a snapshot stay caller-stamped, because a later stamp wouldn't make them judged: a lookup can still land on top of a concurrent press, a reply definition has the same shape, detection proposes against a history loaded outside the lock and relies on `decide`'s refusal to make a stale proposal safe, and an observed use orders by its message's instant rather than by when it was recorded. A definition stamped at the same instant as a decision that accepted the standing meaning also sorts in front of that decision, which is a restored or hand-written store's shape rather than one these stamps make across a lock and a sync. This pass bounds the recording stamp of judged events and nothing broader, so a future citation instant, a future observed use and the rest of the review's hunted date paths stand as they were. The 0.46.2 entry below also says out loud where its own claims needed qualifying: which half of a contradictory date pair only the loader repairs, and which copy wins when the rollback-stable id collapses two intermediate rows.

## 0.47.1 — 2026-12-29

A body holding `www.` doesn't hang Daily any more, and several of 0.46.0's claims need correcting out loud rather than standing as written (`#3463 glossary-reference-classes`). The hang was the worst of it. The address scanner gave `www.` a scheme length of 0 and advanced by that length wherever the host didn't pass, so it examined the same character forever, and Daily counts every shown body synchronously after the summary lands. Truncation could manufacture the trigger, too, since a body cap can end an ordinary address at exactly `www.`. Every step now consumes a run or moves one character, with that guarantee written down beside a named regression test. Refused address-shaped runs and schemes a reader couldn't open get masked without earning a count, so `https://x/#3463` and `ftp://example.com/#42` no longer leak their insides into other classes, a bracketed IPv6 host counts as the real address it is, and a cut body drops only the token nobody saw whole. That last rule also corrects 0.46.0's "addresses the text carried whole", because a cap ending inside `www.example.com/plan` left a host that looked perfectly good.

A model that chooses another channel's definition no longer turns a locally defined term into a false miss. 0.46.0 said a reader got a miss naming where the definition stood and Daily asked its own coding agent, and both could be wrong at once: the gate refused the foreign source, which was right, and then said nothing in this channel defined the term without looking at the eligible evidence already in front of the model. A seed now gets one bounded second attempt over this channel's messages and the documents it mentioned alone, and only where an eligible source carries an explicit gloss for the term the model named, so the common disobedience beside local usages doesn't buy a call that can only decline again. Both attempts run the same checks. Only an explicit decline earns `miss_cross_channel_definition`, reworded to "I didn't find a definition in this channel" because bounded retrieval has never proved the stronger sentence, while garbage, an outside-seed term, an unlinked source or usage dressed up reads as a lookup error. The retry belongs to each seed outside the shared pool — a pathological first term can't spend a later term's call — and the lookup log names it (shape 3) under `wtf-engine-5`, with the receipt reporting every call that happened.

Message search runs this channel and the rest as two disjoint scopes, because 0.46.0's line about four foreign link hits not closing the list wasn't the limiting case. Ranking applied only to what a merged search returned, and that merge cut one limit across channels and then discarded everything older than the newest point any channel stopped on, row budget included, so a busy foreign channel could spend this channel's limit before ranking saw anything. Each planned query keeps today's limit per scope, 6 for a link token and 12 for a query, counts once against the budget, and fails in each half on its own, so a foreign store error doesn't take the local answer with it. Saturation tests now fill both limits rather than asserting an order. What partitioning doesn't promise matters just as much: within one channel, search is still newest-first under a limit, so this channel's own newer usages can still bury its older definition. Document search takes one pass per spelling with the mention scope beside each hit, keeping both lists and their ranking exactly where they were.

The label count stops calling ordinary counts labels, and it says what it actually checked. A spaced digit tail behind an open capitalised head counts only where the head doesn't open a sentence, line starts, headings and quotes included, while hyphenated labels and letter tails count anywhere and a number in front of a count word never labels anything. 0.46.0 called these labels nobody registered or reported, and the set the code checks can't support that: it now says labels outside the kept register everywhere, reads a registered `row-7`, `GPT-6`, `slot_9` and `ci/cd` in the spellings the extractor produces, and names the cut or missing unknown list unmeasured on exactly those days. The fixture counts look worse on purpose, because the corpus finally measures ordinary English in quantity instead of one example per shape — labels read 84 hits with 6 invented and 10 missed, linked references 12 with none of either, bare references 12 with a bus route and a tilde fence invented, and deictic phrases 20 with a grammar example invented. Short references follow the renderer's own grammar rather than a looser idea of it, stylesheet colours don't count as issues however the colon stands, and `#2026` stays a bare reference where the corpus prices it.

Candidates still don't move, but 0.46.0 shouldn't have said grounded rates didn't either, since scoping defining evidence plainly moves learning outcomes and so does this pass. The series split accordingly: reference shapes `v2`, extractor `v9`, `wtf-engine-5` and lookup shape 3, while the record shape stays 6 and the export schema doesn't move, because no field changed there. An older record's silence still reads as unmeasured, an empty reference extractor gets its own series rather than pooling with a measured one, and the shared fixture's old day keeps `v1` shapes on purpose. Tilde fences, indented code, shouted lists, hex hashes, file paths, user mentions and the emoji and noun forms of short references stay named residuals, ambiguous definitions inside one channel and model-proposed dependencies remain unmeasured by name, and fixture precision still isn't live precision. Nothing here enables Daily, restarts a service, or changes a live asking switch.

## 0.47.0 — 2026-12-29

The daily measurements page carries what Daily Discuss understood, and the glossary panel names the terms behind it (`#3457 understanding-metric-report`). Rust still owns the metric whole: `understanding-report --days 7 --day YYYY-MM-DD --json` exports counts, rates, denominators, reasons and versions for the ET days ending on the page's own day, and `scripts/gate_stats.py` formats that export beside gate timing without summing, dividing or grouping anything. Shared fixtures in `cross/understanding_report/` pin the boundary in both languages, and one Python test hands the formatter a rate its counts contradict to prove the printed number is the exported one. A missing or stale export reads as a visible gap in the section rather than a failed page or last week's numbers wearing today's date, and a malformed or private one refuses outright.

Series that aren't comparable don't pool, and the old aggregate did exactly that. It split on the extractor alone and then listed the models it had summed together, as though naming them made the sum honest, so the identity now carries the record shape, model, prompt fingerprint, reference extractor and both caps beside the extractor. Quiet, empty, truncated, merged, capped and unreported days stay apart inside one series, roll-ups sum denominators inside one population and never average daily percentages, and no headline rate spans a break. A day no Daily run ended on is no data in the day list, because a zero there would read as a quiet day somebody measured. The warm-up's content deliberately doesn't split a series, since it's supposed to move as the glossary learns, while channel composition isn't part of the identity either — a channel enabled mid-window changes what an aggregate covers, and the channel count and the caveats say so rather than a hash of private ids pretending to solve it.

The counter-measures stand on the same page, because a week where unknowns fall while citations collapse isn't progress. The record (shape 6, extractor v8) now counts the citations the draft attempted and the shown unread messages the standing ones reach, beside summary output terms and the reviewed share of grounded terms; a repair only ever sees the cleaned draft, so counting attempts there would have flattered every day it touched. Unanswered definition requests are each channel's latest snapshot summed across channels and never across days, since seven snapshots of one waiting term aren't a growing backlog. WTF? presses needed a fix underneath before they could mean anything: Daily files its unattended lookups in the same log through the same resolver, so the log now says who asked (shape 2), older lines count as unclassified rather than as a reader, and a cache hit that called no model keeps its own row instead of borrowing a neighbour's.

Term names stay behind the sign-in. The glossary panel carries a folded "What Daily didn't understand" ledger for the channel on screen, newest run first, with each term's status, reason, occurrences and whether it reached the warm-up, all as text and all behind the write scope the Discuss record itself takes; `--terms` does the same for the local text report, and `--terms --json` refuses. Whether recurring names may also appear in a private report is still the owner's decision, and the export doesn't pre-empt it. No target and no alert stand on these numbers yet — a few weeks of quiet and busy days kept apart come first — and nothing here enables Daily, restarts a service, or changes a live asking switch.

## 0.46.3 — 2026-12-29

The server checks that a daily repair actually repaired something, because 0.45.0's version of that check trusted a changed answer (`#3464 daily-repair-pass`). The cold review filed a rewrite through the handler that added the word "today", left quiesce bare and swapped the two citations between claims, and the receipt called it repaired while the reader stopped being told quiesce wasn't understood. Model output is the untrusted input here, so length answers first now, before anything scans a rewrite against the glossary, and sections plus each section's ordered citation sequence follow, counts included. The gloss itself is a sentence-scoped diff: the same sentences in the same order, every sentence that used no target copied exactly, and every changed sentence still making its claim under its own citations, with numbers and negations kept and the words it gained coming mostly from the definitions it was given. Each target then has to stand glossed with its definition's substance where the reader first meets it, or be gone from the summary altogether. An unchanged or trivial rewrite, a lost or extra section, a new checked term and either length bound all leave the draft standing, and only an accepted repair clears an unknown term.

Checked identities travel through learning, targets, marking and cleanup instead of being rebuilt from normalized names. A case-sensitive `Row` beside an unknown `row` therefore stays two terms, where repairing one used to mark both repaired and clear the unknown, and a draft that spelled only `Row` no longer invents a wrong-case term beside it. The merge gets the warm-up on a chunked day too, since the merge writes the final draft and a warm-up only the chunks saw proved nothing about it; a discarded chunk's term still can't spend the room a shown term needed. What the record claims stops at what the code knows. The warm-up not keeping a term isn't proof the model never met a definition in the messages, a grounded term the reader still meets bare reads unglossed with its reason rather than grounded, and the call count says logical calls because failover attempts inside one aren't reported to this layer. Terms the parser cut past its cap stand in the repair record as a count, the repair prompt fences the draft and both definition lists like every other block of channel-derived text, and term matching folds a character at a time instead of lowercasing the whole text once per definition. An oversized draft isn't scanned against the glossary at all, learning spends no summary-only lookup on it, and the metric names its summary terms unmeasured past the same bounds.

One expansion from 0.45.0 needs saying out loud: where asking is already enabled, a summary-only term learning couldn't resolve can now post a definition request for a term the model never reported, within the existing learning cap. Nothing turns asking on, and no second budget appeared, but an enabled channel can post more than the model's own list would have bought. The check's limits stand where the code names them. Definition words worked into a sentence in the wrong sense pass, because judging sense is the second model call this pass exists not to make, while an honest claim reworded past the word bound fails and leaves the draft standing. A crash between the summary's store write and its receipt also leaves a repaired summary with no repair record, since making two stores atomic for that window is out of proportion where the ordering already protects the summary. A label nobody has registered or reported still isn't checked, which remains `#3463 glossary-reference-classes` territory rather than a number this pass invents.

## 0.46.2 — 2026-12-29

A skipped glossary rewrite doesn't report success any more, and a rollback can't split an intermediate row's identity (`#3456 dated-glossary-definitions`). The cold delta review of 0.45.1's migration found the pass counting only the rewrites that landed, so a row-only writer appending during the pass left tagged lines in a legacy file while startup logged that interleaved events had moved out. The pass now answers that the migration is still pending, which is the words every caller already had: startup warns and serves, an append refuses the way it refuses a failed pass, and the operator's `migrate` says the store isn't normalized yet, with the next pass rereading the store whole. The rollback fixture also models the other side's shape at last, with the stack-base row and source verbatim instead of the old algorithm over the current struct, and it showed what the review said it would. Intermediate builds wrote dependencies and a date into rows, whatever 0.45.1's comment claimed, so a rollback compaction stripped them and the row came back as a phantom earlier meaning with the same words. Migrated ids hash the rollback-stable projection now, while these ids have never shipped, and the loader prefers the stored copy over a stripped row under the same id, because keeping the first reading whole would still have served the strip.

Dates stop claiming what the bytes contradict. An intermediate event dated after its recording — 2030, say — loses its known start where the loader reads it, a definition site ahead of the recording gets the established date's treatment, and an answer whose established date falls after its verification keeps neither of that pair, since nothing says which one was wrong. A message site after the verification's day, with no established date beside it, isn't judged that way where it's filed: the stored event can carry the known site start and the verification together, and the loader reduces that pair to an unknown start with no verification where it's read, so "keeps neither date" is the loader's truth for that half of the shape rather than the stored bytes'. A dated fence answer also goes through the parser, the site check and filing into the store in a fixture at last, rather than `dates()` standing alone. Delete says so where the store refuses it, too: the route answers an error instead of `{"deleted": true}` whatever happened, and the popover keeps the term with the reason showing. Its scopes and the standing meaning a filing is judged against now sit under the store lock with their appends, as `decide` already showed, so a meaning another process files can't move between the read and the write. Tagged lines dedupe by raw bytes as well as by event, an undated note calls a clamped replacement a recording, `glossary-history migrate` on a missing directory is an error rather than a normalized store, and an idle pass tightens the events file it found.

What stands is named rather than silent. A plausible known start an intermediate build dated from the old ambiguous prompt stays exactly as claimed, because nothing distinguishes it from a legitimate established date, and a start with no parseable recording has nothing to clamp to. An undated tombstone still clears an undated meaning and no dated one, a relearn at a deletion's own instant still goes with the kind rank, and fixtures now pin both costs so a later sort change flips them only on purpose. Delete keeps its scope rule — this channel's own scope beside the legacy one — since whether a reader here may retract a meaning every channel reads is a product call this fix doesn't make, and `until_known` stays required in the contract because the schema describes what a sender emits, at the cost of a validator refusing an older server's meanings. Two intermediate rows that differed only in the fields a rollback strips also become one meaning under the projection, and the backup copy wins whichever dependencies and dates it carried — or the first line's, where both sat in one file — because migration reads the backup first and copies the first id it meets. This build could have told those rows apart, so that collision is a cost of the stable id rather than a fact about what a rollback knew. Nothing bounds the events file, by design, and detection stays off with `#3456 dated-glossary-definitions` open for it.

## 0.46.1 — 2026-12-29

An act asks its own credential again behind calls that don't look like requests (`#3469 system-messages-page`). Noting a moved revision, ensuring pins, starting a refresh, asking for summaries and saving the scope can each take a capture, so another tab's replacement could run the whole forget nested inside a landing and the landing then folded, saved or drew the old credential's data over the clear. The thread directory was the clearest case, since its pin read ran before the fold and the old list then saved into the replacement's cache envelope, and a swap nothing had captured yet did the same thing without any pin read at all, because the landing only checked a generation that swap never moved. The bookmark and the menu labels now sit behind the pins noting, Documents' minute tick doesn't put its timer back behind a forget it noticed itself, and the side column answers for its credential so the poll and the navigation entry read don't re-arm a timer the forget stopped. Two seams where newer work met this sweep get the same treatment: the widening layout's reader carry captures its credential before the snapshot, so a forget during the side thread's landing drops the carry instead of shelving the old read under the replacement's identity, on the throw path as well as the landing; and the render stamp forgets its pending read, tried stamps, flat channels and flight by generation, since a stale-safe request still left its `finally` free to replay an old payload over the replacement's store or take the replacement's own flight down with it.

The sweep went by capture-capable calls rather than by timers, and it found the same two shapes through most of the page. Channel reads, islands, placing, search walks, summary and unpack queues, outbox jobs, live frames, jumps, Documents, Transcripts, Discuss, Settings' boxes and read-aloud now capture where they start and re-ask that capture before they fold, save, arm anything or draw old data. A capture taken after a proof matters here, since noticing a swap and reading anyway would read under a token nobody proved. What stands is deliberate or unavoidable: a voice call that was working keeps talking with its recording stood down, a swap in the instructions between the last check and a save still lands until the storage event clears it, and a request already on the wire can't be cancelled. Stills weren't retaken for this change.

## 0.46.0 — 2026-12-29

Another channel's definition no longer lands in this channel's glossary (`#3463 glossary-reference-classes`). Retrieval still crosses channels for context, because another team's usage can tell a model what kind of thing it's looking at, but the scope now travels with every source and only this channel's messages and the documents it mentioned may define a term. This channel's evidence also takes the slots and the evidence cut first, so four foreign link hits can't close the list in front of an older defining message here, and a strong hit elsewhere doesn't stop the searching any more. The prompt calls foreign sources context only and code enforces it at the filing gate anyway, since a boundary a model may ignore isn't one. A reader gets a miss that says where the definition stood rather than a claim that nothing was found, Daily asks its own coding agent, and the lookup log calls it `miss_cross_channel_definition` under `wtf-engine-4`. Rows an older build already filed keep the source they came with, because nothing here retroactively distrusts a definition a person may already have read.

The understanding record counts the reference shapes the shown bodies held, beside the candidates rather than inside them. A versioned extractor finds labels nobody registered or reported unknown, addresses the text carried whole, bare issue and short references, and a closed list of phrases that point outside themselves, with code and channel markup wearing the hashtag parser's own mask. Labelled fixtures count false positives and misses for each class instead of only hits — labels read 73 hits with 2 invented and 7 missed, linked references 8 with none of either, bare references 9 with a bus route invented, and deictic phrases 19 with a grammar example invented — and the exact counts stand in the test, so a rule that gets noisier has to say so in the same commit. Candidates and grounded rates don't move, because a caps word isn't a term with a status, and no shape spends a learning budget or asks a coding agent anything.

What the shapes can't claim stays named unmeasured, one remainder at a time. A label's meaning, a bare reference's target, a deictic phrase's antecedent, configured id rules, ordinary pronouns, ambiguous definitions inside one channel and model-proposed dependencies all need evidence a record hasn't got, and fixture precision isn't live precision until an operator labels real days. The record and the extractor series both move, so an older record's silence reads as unmeasured in the report rather than pooling as a measured zero, and the export still carries counts alone, with no label or address in it. Nothing here enables Daily, restarts a service, or changes a live asking switch.

## 0.45.3 — 2026-12-29

A forget that runs inside a landing no longer watches the landing put the old credential back (`#3469`). The cold delta review blocked 0.44.3 on a shape its checks beside a request couldn't see: a capture notices another tab's replacement synchronously, so the whole clear can run nested inside whatever synchronous stretch took that capture, and the stretch then carries on over the cleared page. Client-config was the worst of it, since the apply marked the old config applied and saved its shell under the replacement's fingerprint, after which recovery found no proof owed and never proved the new token at all. The capture travels into the apply and through sign-in's tail now, with a check after every act that can read, prove or ask, and the toggle answers the question its entry capture couldn't — `recheck` says whether this act was the one that noticed, where a null capture meant that, no token and a refused token alike, so a just-noticed swap used to start the replacement's pins, stream and reset read before recovery's timer could fire. Settings sync carries the session's capture beside its epoch, because an epoch doesn't notice anything: a swap nothing captured during a landing left it standing while the old document applied whole and persisted a record scoped to the replacement. The landing checks at entry, after every apply and before it persists, a frame takes its capture at entry, and the key in flight is reconciled on the way out, since a canonicalized value or a default written back over a forgotten key otherwise came back as the reader's own pending change for the next pass to push.

Automatic continuations got the capture the sweep had missed. A threaded read that loses its credential answers false now, an ordinary failure that loses it in its own catch included, so the poll doesn't read the side column under an unproved token or re-arm the timer the forget stopped; the invalid refusal still throws, because the reader is owed its words and every caller already stands down for it. The forget cancels the deferred full-search pass and moves both jump tickets, the server search stands down until a config applies without registering its key — a key held with nothing asked was exactly why the post-proof pass never asked — and a seek captures before it ends anything, then asks that capture everywhere it asked its ticket and in the waits where nothing asked at all. The replay ledger, the column walk's cached answer across a placement, far-seam measures, the filter place's asynchronous restart, the picker's Back and pin write, and the pull's wait on somebody else's read all took the same treatment where the same shape was real.

Work the reader wrote under the replacement stays theirs. The owed ask-only settle marked nothing at proof time any more, since the forget marked its own entries when it ran: two messages written during a slow recovery used to meet a proof that marked both, and the second then failed with "Sign-in changed" for a token it had never been written under. Reading the mark rather than snapshotting ids keeps a dismissed send put back during the recovery, and leaves a Retry's fresh decision alone. A stopped placing job gives its entry back too, and a stopped continuation touches no entry and settles no waiter, because deleting the ownership alone would have let the old read clobber a retry that was genuinely running; the placing read is bounded like every other timeline read, and a posting job still stays, since its cancel really does abort the wire. The smaller notes went with them: the noise, agent, prefix and cache boxes judge their continuations, the mention census and the server thread hues clear in the forget, a Save whose store won't stick ends on the sign-in screen with its error showing, and draft words whose timer fired during recovery flush when the proof lands.

Some limits stand, and 0.44.3's wording needs the corrections above rather than standing as written — its settings landing was atomic only against a forget queued beside it, and its boxes didn't all check a generation. A pressed read still has no proof gate, so a switch moved during recovery reads under a seen but unproved token; a deep link's apply keeps its sign-out epoch and can seek under the replacement, which stays a product call about an address the reader opened; an old filter anchor can still move the scroll after recovery, though it can't start a walk; and the device's remembered hues stay in storage as a fallback the replacement's first read writes over, thread ids and hues only. A live call still isn't torn down, speech tickets keep their ten minutes, and a request already on the wire can't be cancelled.

## 0.45.2 — 2026-12-29

A dependency defined later no longer vanishes from an old message's grounding check (`#3462 wtf-grounding-page`). The dated check discovered mentions in the definitions that stood at the tapped instant, so a words-only definition naming a term defined next month came back grounded, with the popover claiming it named no glossary terms at all. Explicit edges hid the bug in the fixtures, even though reviewed and model-learned definitions never carry one. Discovery now reads a register built from the all-time glossary, while presence still comes from the dated snapshot: reviewed names stand at every date, a learned term contributes its dated spelling and case rule where it stood and its first meaning's where it hadn't arrived, a deleted term contributes its last accepted name, and a proposal alone registers nothing. The deleted term dangles at every date rather than only after the deletion, because a retraction clears a scope's meanings whole instead of ending their intervals; dating deletions belongs to the store. The page says "no definition stood for it" now, because the glossary may well define the term today.

The dependency bound also bounds the work behind it. A graph owns the register, the explicit edges' spellings, and the adjacency, so the term list builds edges once for every root and a single popover check memoizes only the nodes it visits; 2,000 chained definitions took about nine seconds of repeated word matching before and under half a second after, with identical checked and unattempted counts. Grounding reads definition events without the uses file, source checks group messages by channel into one ids-only cache query for both the page verdict and the resolver snapshot, and loading, graph building, and closures run in blocking tasks. A task that doesn't finish fails the request rather than reporting an empty snapshot as grounded. One pass of names against texts remains the honest cost of discovery, and a cache that opens or closes during a channel's source query can still leave that one channel unchecked or dangling, since a batch is a point in time.

## 0.45.1 — 2026-12-29

Legacy glossary history now migrates into the events file, because 0.44.1's rollback story still wasn't true (`#3456 dated-glossary-definitions`). That entry said the legacy backup and live file are only ever read and that an event an intermediate build interleaved there still reads where it stands, and those two sentences were the defect. History that existed nowhere but the row files was one rollback compaction from gone, since that compaction keeps the latest row per term and removes the backup, while an interleaved rejected proposal would be served as a row and then rewritten by compaction into a clean undated row this build would read back as a meaning at every date. One pass at startup and before every event this build writes copies every parseable legacy row into `definition-events.jsonl`, superseded meanings and tombstones included, unless that id already stands there. It copies rather than moves, so a rollback still serves the standing glossary it left, and it keeps no marker: appending whatever ids are missing means rows a rollback learns while it's back get picked up on the next pass. The same pass moves every tagged line out of both legacy files, raw where this build can't parse it, syncs the events file, and only then rewrites a legacy file that held tagged lines, preserving every other line byte for byte. A crash between those steps leaves duplicates the loader dedupes, loads stay pure so inspecting a copied store doesn't mutate it, and `vibe-talk glossary-history migrate STATE_DIR` normalizes a store by hand. Startup warns and serves if the pass fails, since the glossary shouldn't take chat down and every later append retries it.

The writers of this build coordinate at last, and the smaller review findings mostly go with them. A blocking file lock beside the events file covers migration and every append, which the async paths now run in blocking tasks so a hung CLI holding it can't consume workers, while startup stays synchronous before the listener binds and can be delayed by that same CLI. The lock reaches no older process, though, so a rewrite re-reads the file it's about to replace and skips it where the bytes moved, and the gap between that check and the rename rests on a deploy stopping the old server first. Loading reads bytes line by line too, since one append torn inside a multibyte character used to discard the whole events file. `decide` holds the lock over its load, its moved-standing check and its append together, so a definition the server files between the CLI's read and its write can't slip past the refusal; `decide --reviewed GLOSSARY.md` also catches a term reviewed after the proposal was made, although naming no file still falls back to the flag the proposal captured and the set stays global across channels. An empty legacy row retracts instead of reviving a term with no gloss, an undated learned meaning says it carries no date rather than reading as reviewed, recording order reads full instants instead of milliseconds, detection proposes the latest later site by its own date rather than whichever the report listed last, and uses group once per view so the terms route stops scanning every observation once per term. Callers that never read a use don't parse the use file any more.

Two limits belong to the rollback boundary rather than to the migration. The old build misses event-only terms altogether, so a legacy term somebody deleted through an event retraction reappears during a rollback and an accepted proposal rolls back to the old gloss; projecting events back into rows would be a second writer into that build's file, and the history doesn't need one. A store that only ever meets this binary through `show` isn't normalized either, and an undated empty row sorts before everything dated and retracts nothing standing. Detection stays off and `#3456` stays open with it, since nobody has measured the detector on a real lookup log with labels, and undated search-hit rows and a WTF? press inside an old message remain where the review left them.

## 0.45.0 — 2026-12-29

A daily summary now gets checked against its own terms, once, and the check isn't allowed to cost more than it saves (`#3464 daily-repair-pass`). Daily used to file the draft, learn what the model reported unknown, and leave a reader with a label like quiesce standing unexplained even where the deeper search had just verified exactly what it meant. The draft still stands first, because a crash during the glossary cycle shouldn't lose a summary somebody already has. A pure check then names the registered terms the merged draft used plus the reported unknowns it actually used, learning spends what's left of its existing cap on registered terms without cheap grounding, and one repair call runs only where a grounded definition the draft didn't see can gloss a term it used. That call carries the draft and a bounded packet of definitions with their closures whole, never the messages, chunks or warm-up again. Undefined and dangling terms get a mark rather than a call, since the model has nothing true to add about them, and a term the warm-up already carried doesn't get a second showing just because the model still reported it unknown.

A rewrite has to earn the draft's place. It must keep exactly the product and ops sections, match the draft's surviving citation set, name no checked term the draft didn't use beyond the definitions it was given, and stay within length bounds on both sides, because glossing a few terms neither grows a summary past its packet nor shrinks it by a third. A failure, a rejection or an unchanged answer leaves the draft standing and ends the pass, so there's no loop arguing with the model. The replacement also happens in place and only where the draft still stands, which means a manual summary that landed while the cycle ran doesn't get clobbered. The filed summary drops a repaired term from what the reader is told wasn't understood, while learning's receipt keeps the draft's own list.

Every budget leaves its term unattempted rather than unknown. That covers the learning cap, a closure that doesn't fit the definition packet whole, a draft too large to send back, and a switched-off glossary cycle, and the daily receipt names each checked term with its verdict and what the call spent. The understanding record moves to version 4 and extractor `v6` with it: candidates, grounded rates and the unknown count still describe the draft and the snapshot it was written from, while summary words, summary terms and citations describe the text that stands, and `summary_pass` says which pass that was. Pooling those numbers with the old series would read a repair as the model getting better on its own. The warm-up also ranks the bodies the kept chunks showed rather than a second rendering of the whole period, so a term in a discarded chunk no longer spends room a shown term needed; there's deliberately no paid grounding before summarising, because the candidates the server can name then are registered terms alone and looking a dangling one up early would spend the cap on terms the summary may never use.

Two limits stand where they were. A label nobody has registered or reported unknown still isn't checked at all, since `#3463 glossary-reference-classes` owns that extractor and the metric keeps calling it unmeasured; a sourced term whose dependency dangles gets marked rather than looked up, because the lookup would short-circuit to the row already held. Nothing here enables Daily, restarts a service, or changes a live asking switch.

## 0.44.3 — 2026-12-29

Saving a replacement token reads the channel back on its own, and a token another tab saved gets noticed whether or not anything was in flight (`#3469`). The delta review reproduced both failures on the ordinary path rather than in a race. Save forgot before it stored, so the clear claimed the screen for the token going away; sign-in then applied client-config and started the stream, but the reopen had settled and the owed read refused to owe anything once a timeline read had gone out, which left a threaded channel empty with no read and no poll behind it. The first manual read made it worse, because the fingerprint mismatch ran the whole forget again behind a session that had just been proved. The screen is claimed for the token being saved now, a successful sign-in owes the channel its read unconditionally, and a read that finds the screen belonging to someone else stands down instead of reading on regardless. For another tab, the session remembers the token it last saw, which is what an old request in flight used to be needed for. The request that notices a swap doesn't go out at all — a settings PUT built from the old archive is exactly the request that shouldn't travel — and a storage listener finds the change sooner where the browser offers one. Recovery owns its own timer rather than borrowing the channel poll, since that poll dies off-channel; it proves the replacement at once, retries a transient failure whatever view is up, and leaves a hidden page owed the proof on its return. Documents and Transcripts standing where the forget emptied them read their lists again after the proof, though not the open document or the day, and a preference changed while a token stood refused no longer loses to the server's older value when a replacement is saved.

A refused token stands down in the transports themselves, and work queued around a request answers to the credential it started under. Only the client-config interval had consulted the refusal, so every stray timer spent a full clear rather than a wasted request. The client, both streams and the speech fetch send nothing for a refused or empty token now, a body that drops mid-read takes the same guard the fetch had, and a gateway's uncoded refusal names no credential on any of them. Queued and sleeping Done writes, pins, bookmark slides, draft sync, transcript records and the call's watches each capture at the act and check at every wait, because clearing a queue can't reach a sleeping retry or a continuation about to draw; the forget wakes sleepers and starts a fresh queue beside those checks, so new work doesn't wait behind a dead chain. Unconfirmed sends settle again after a change, but only as an ask: the mark lives on the entry, so a stream echo or an Undo can't turn "the server says it never left" into a fresh post, and only the reader's own Retry clears it. A Discuss follow-up gained a device home in the process, since its unsynced words lived only in the pending sync the forget has to drop.

The standing surfaces go with the rest. The floating reply keeps no message, quote or route for its Send to cross with, speech preparation cancels rather than minting tickets for the next groups, and the device-voice offer can't read a document aloud after a sign-out, and a reader shelved by an accidental departure — nothing standing, which is exactly the case an ordinary stop has to spare — leaves no place in memory or either storage, with the restore latches reset for the replacement's own voice and channel reading. Thread cards empty instead of hiding, Settings' own timers and armed confirmations stop with the other activity, its boxes check their generation before adopting an answer or issuing the next request, and settings sync landing is atomic against a forget queued in the same microtask. A call that's starting or reconnecting carries its own capture, since it's got no socket to stand down yet. The toggle also stops discarding a transcript index the toggle is documented to keep, and the weak tests the review named now stage their negatives: a threaded replacement that fails on the old code, an other-tab reconnect with the stream dropped first, the classification table scanned out of the server's own modules, and a documents poll whose waits belong to the test.

0.43.2 said every transport captures the generation, and that wasn't true as written. A prepared speech ticket is a capability the server checks on its own and stays playable for its ten minutes, the voice socket carries no token of this page's, and pairing redemption sends a single-use code instead of a token. A live call still isn't torn down, although its recording and watches stand down and the next call starts clean. The core channel directory, client-config's deployment facts and a few Settings answers that arm nothing stand until sign-in restates them, a kept draft keeps the words it quotes, and the Drafts list doesn't know about Discuss words yet. A request already on the wire can't be cancelled either, so a slow restore from the old credential can still reach the server after the replacement's Done; those limits are named beside the code, including another dead page's unsettled turns and a gateway that spells the server's whole error body, which nothing can tell apart from this server.

## 0.44.2 — 2026-12-29

A date before a colon no longer travels bare inside a definition fence, and a rarely recurring term can't be asked forever (`#3455`). Both were claims 0.43.1 made more strongly than the code supported. The escaper stripped a named set of marks from a token's ends, so ordinary prose reading "2026-12-21: landed" — beside bold, underscored, hashed, and slash-written dates — still stood in plain sight, since the colon escaping on its own does nothing for the date beside it. Slack linking one would have failed the hash at the bridge after this server recorded the post, and the rewritten cache copy wouldn't have proved the envelope stood either, so the term would have stood ninety days rather than twenty-eight. Both crates scan each token for linkable cores now instead of maintaining a list the next mark would defeat, while letters keep timestamps, namespaced ids, and hashes plain. The tests ask every ASCII mark rather than a list copied from the code, and the shared fixture carries a colon date and a bold one.

Eviction takes only records nothing rests on. Sparing terminal records still evicted an `unknown` at one attempt, and five hundred newer terms fill in well under a year at the default cap, so a rare term got evicted between its first and second ask every time and returned as attempt one indefinitely. Every record carrying a spent attempt or a verdict now stands, the way terminal records and the flat list already did, and the bound covers refunded asks alone, since the agent never saw one of those. A state an older build wrote may still hold a standing batch whose record it dropped, so an answer still restores at least the envelope's attempt number there.

The operator-facing numbers say what they cost, too. `daily_glossary_terms` reads as two budgets in the config and the example — the whole cap for learning, plus a cap-sized prose budget at three model calls a term, with fence scans free however many terms stand — where it used to call itself the most terms a run tries to define. The probe split before a weekly root also uses a thread id shaped like the provider's own, because nineteen zeros answered the wire-length question for neither: a Slack timestamp's dot travels escaped, so the real id renders longer than the placeholder and a borderline term could slip to a root the exact split left empty. Three prose candidates whose model answers are malformed every time still keep their turns and block a fourth until day ninety, and the code names that price now rather than leaving it to be discovered. Live asking stays off.

## 0.44.1 — 2026-12-29

Definition events get their own file, because 0.43.0's rollback story was wrong (`#3456 dated-glossary-definitions`). That entry said an older build reads the rows it left and misses every event written since, and a cold review showed it misses nothing of the kind: its reader runs each line through the row type, serde ignores the fields a row hasn't got, and a definition or proposal event carries enough of a row to parse as one. A rollback would therefore have served a proposal a person rejected, and its next compaction past the cap would have rewritten the file to the latest such row per term and deleted the history outright, decisions and dates included. Events now land in `definition-events.jsonl`, a filename no row-only build opens, while the legacy backup and live file are only ever read; an event an intermediate build did interleave there still reads where it stands rather than being dropped. The fixture stages the parent's own parsing rule and its compaction, including a row the rollback learns while it's back, since the three files merge by recording instant and that row shouldn't stand under an event that predates it.

One channel also gets one history per term. A scope holding only a proposal — exactly what a coding agent's different answer makes for a reviewed term with a legacy learned row and no scoped one — used to return beside the legacy history, the terms route removed only the first match, and the page linked the legacy gloss next to the reviewed one. The store owns the rule now: a scoped meaning takes the term whole, while scoped proposals sit beside the legacy meanings they were judged against, and accepting one redefines that channel alone. Detection follows the same scope, so one channel's presses can't propose a redefinition every channel reads, and its scorer counts per channel and term with the unlabelled count taken from the proposals themselves; a legacy proposal judged in two channels used to make that count go negative, which is a panic in a debug build and nonsense in a release one.

Dates say which thing they are, in the prompt and in the store together. The bridge asks for `verified_on` always and `established_on` only where the evidence shows when the meaning began, because one field that could mean either became a known start here, and an agent that honestly wrote today made old messages read as though nobody had defined the term before today. A migrated row's one ambiguous date and an answer to the earlier prompt both survive only as a verification, a future established date drops rather than leaving the standing meaning one that hasn't started, and a definition site that already proves the meaning stood beats a later claimed start. The honesty reaches the end of an interval too: `until_known` travels in the contract, so the popover, the panel span and the CLI no longer call the day somebody filed a clamped replacement a redefinition.

Detection stays off, and `#3456` stays open with it. Nobody has measured the detector on a real lookup log with labels, which is what the issue asks for before anything turns it on, and this change only makes the measuring tool safe to point at a store with legacy rows. The review's smaller findings also remain where it left them — undated search-hit rows, a WTF? press inside an old message, the role check freezing at proposal time, concurrent decisions, empty or undated legacy rows coming back, and a terms route that's quadratic in uses — so the issue shouldn't close on this version either way.

## 0.44.0 — 2026-12-29

The glossary popover now says whether a definition's dependencies hold, so a row explaining pidgin with more pidgin doesn't read as understood (`#3462 wtf-grounding-page`). The resolver has closed definitions over their dependencies since `#3452`, and the metric and the warm-up both read that verdict, while the page never saw it: a lookup carried one definition and one source, and the term list served a learned row whose source had moved without checking it, which is the gap the `#3452` review named. Every surface a reader meets reads one bounded closure now. A WTF? press and an agent's extracted reply carry the verdict with the terms checked, the term list carries the standing verdict beside every row — so the link in a message, the popover and the glossary panel can't disagree, and a moved source keeps its history and its Delete without serving as known — and a tapped term asks a new read route for its message's own instant, since which meaning of a dependency stood changes inside an interval and no verdict in the term list could be true of every message in it.

What the server checks is the glossary the page links, at the instant being asked about, over `#3456`'s dated events. Reviewed entries stand at every date and a learned term contributes the meaning that stood then, its own dated edges included, while a dependency first defined later isn't in the snapshot at all: it dangles for an old message and holds for a new one. The bound is on the checking rather than on the display, because a list checked whole and then cut would call work the server really did unattempted. Twelve dependencies get read, direct terms first, the verdicts come from the resolver's own closure so a cycle, a moved source and a missing dependency mean here what they mean to the metric, and the known remainder travels counted as unattempted. A proven dangling term still decides its parent, since checking more couldn't close that one, and only an otherwise-clean closure reads not fully checked. No dependency spends a retrieval or a model call — a press returns the selected term as soon as it's sourced, and learning what's missing is Daily's cycle and the coding agent's job — although the term list does pay one source check per distinct source now, which the resolver's snapshot already paid on every press.

The popover says "not grounded" outright and names the missing term, which isn't in the term list for the page to have found. Each checked term wears its verdict and the reason behind it, a defined one opens in place with its definition and source under the same link check the definition's own source gets, and a message source still jumps in the app even where the disposable cache dropped it, because the message may well open upstream and the verdict is about what this server can link. A definition draws at once from the term list while its dated check runs behind it; a check that couldn't be read says the dependencies weren't checked for that message rather than borrowing today's verdict, a slow answer can't land under the next popover or the next credential, and an older server's terms say they weren't checked without the page spending a request on a route it hasn't got. A lookup whose model budget ran out travels as `unattempted` at last instead of as a miss nobody searched for.

Two limits stand named. The underline in a message follows the standing verdict, because the linker doesn't know which message a text node will be read in, so an old message can carry a plain underline under a popover that then says the dependency hadn't arrived yet; the popover is the dated answer. Legacy unchannelled terms also stay in the page's closure, since linking is the one surface that still reads them, while the metric keeps its exact-channel snapshot, so the two can still differ over a legacy term. The glossary's bodies became roots of the generated wire contract along the way — they never were, so the schema said nothing about what the page reads here — and the schema, samples, validators and declarations were regenerated through `make -C vibe-talk contract` rather than edited.

## 0.43.2 — 2026-12-29

A refused token is judged by the server's code now, and everything it read goes with it (`#3469`). The refusal fix in 0.42.1 let the status decide, which was too broad and too narrow at once. The server answers 403 for a valid token meeting a route outside its scope, so a read token opening Discuss wiped the channel it may perfectly well read, and the test credential could blank the very timeline it exists to measure; `unauthenticated` alone is a gone token now, the scoped codes keep every row, and a gateway's 401 with no code of ours names no credential at all. The test fakes send the server's real code, since the old spelling was what let that distinction go unnoticed.

What the clear reaches is the other half. It took the channel screen and the device cache while an open thread picker kept its pinned page, a server search kept its hits, and a transcript day kept following itself, and Discuss, Documents, the glossary, summaries, labels and message pop-outs weren't reached at all. One owner forgets a credential now — refused, replaced, signed out, or replaced by another tab — and it shares the toggle's read surfaces rather than keeping a second list that drifts, differing only in what may stand and what asks again. The session's activity stops in the same act, because settings sync retrying its PUT every couple of seconds ran the whole clear each time, and a poll or a stream left running would meet the same 401. Drafts, unsent words, bookmarks, stars, coverage, folds, search words and preferences stay, since a rotated token on the reader's own device shouldn't cost them their bookmarks.

Underneath both sits a credential generation captured per request. Every transport takes it — the central client, both streams at each attach and again for every frame, the speech fetch that carries bytes, and the thread-pin records, which went raw because their route ignores the toggle and were still read with a credential. The generation moves before anything is cleared, so a directory read, a pinned page, a search or a buffered stream frame started earlier can't land inside the clear and write the cache again, and an old token's 401 arriving after the reader saved its replacement clears nothing the new one read. Server search's ticket moves through `forget` at last, which was the in-flight residual 0.42.1 named, and the loops central discarding can't reach — document bulk runs, the summary pump, the glossary's agent check — check their own generation before their next ask, since a request that hasn't gone out yet starts under the new one. A voice call still isn't torn down by a refusal, and the channel directory and client-config's deployment facts stand until sign-in restates them; those are named here rather than claimed.

## 0.43.1 — 2026-12-29

The definition-request loop no longer stalls when an agent doesn't answer, and a batch that couldn't post can't wedge its channel (`#3455`). Pending work runs per post rather than per batch now: fence scans and settled checks are free for every standing term, prose extraction spends a cap-sized budget of its own, and learning keeps the whole `daily_glossary_terms`, so an unanswered Monday doesn't read Tuesday's unknowns as capped for a month. Posted envelopes read first whatever happened to the rest, the fit check runs before a post goes out so a shrunk provider cap leaves no fragments, and unposted terms expire at seven days with their attempts refunded. Today's batch isn't blocked behind them either, because one envelope budget spans backlog and today, oldest first, under the new `daily_definition_request_envelopes` (16 by default, and it must not exceed the bridge's `daily_request_cap`). The budget is counted the bridge's way, per UTC day in the channel's persisted ledger, since attempts stand 24 hours apart by their frozen start while a slow pass can post after midnight and be followed on that same day by another one. Fresh posts, failures that may have landed, and adopted copies nobody had charged all pay into it; a certain refusal doesn't, because the provider said plainly that it took nothing. Inside a season, nothing retires or settles on a thread walk that couldn't prove what stood below it, on a read that doesn't hold the request's own envelope whole, or while prose candidates the model hasn't read still stand — a term at day 28 whose fourth candidate holds the answer hasn't been read whole, and neither has a reviewed term whose proposal sits fourth. Ninety days leaves no posted term standing, though, so a pruned thread, a bound walk, a down model, or a filing failure that repeats can't be re-read forever while it blocks re-asking.

The producer won't post what the bridge would refuse. Terms clean where learning meets them — a tab inside one, or the trailing space a backticked unknown keeps, used to poison the whole envelope — and dependencies and converted prose intents clean the same way, with a wire check beside the bridge's rules before anything goes out. Excerpts don't cross channels, which is now an explicit call rather than an accident of retrieval: global search still reaches a model, while a readable weekly thread doesn't repost another channel's words, and the bridge refuses a source from elsewhere too. A crash retry reconciles a standing envelope against the cached thread and adopts the earliest copy that is the envelope whole, in its place, from this server where the state knows the bot — a fragment or a foreign copy holds the id, schema, and hash without being a request the bridge admitted, so neither counts as posted or as proof — instead of reposting it a day later past the post-key window, correlation answers clear no recorded-time bound, and the batch saves after each landed post and stops when a save fails. Prose defines or says nothing, because a model calling a passing mention `not_a_term` was terminal without a code check, and examined candidates stand recorded per request so a definition sitting fourth comes up on the next run, with malformed JSON leaving its candidate unexamined rather than discarding it on one bad answer. Punctuation around a date no longer leaves it bare in a fence, either: chat prose writes "landed 2026-12-21, then" far more often than a date standing alone, and the comma used to disqualify the token whole.

The bounds say what their comments promised. The re-ask gap measures from the answer message, converted intents keep their ask time, standing prose questions read first and expire afterwards, and eviction skips terminal records while moving touched terms back, and a verdict for a record eviction did drop restores at least the envelope's attempt number, so "nothing nags forever" doesn't rest on five hundred newer terms staying away. Daily's state is version 2 — version 1 loads, every save writes 2 — which means a rollback to an older build refuses with a sentence rather than dropping the request loop whole on its first save, and that's worth knowing before rolling back after any run at all. Sources reserve room for period usages and model-seen evidence both, with the hits standing first so a tight provider cap drops usages instead of undoing that reservation, and every excerpt clips around its term and has to name it, a probe split keeps a too-large week from getting a root, every run files each independent asking refusal including quiet days, and a cited message or cached document has to mention the term it defines. The pass instant is Daily's only clock for content now, too, since model latency used to decide an envelope's period, id, and week; the envelope budget alone runs on that instant plus the time the pass has really spent, which is what charges a post that crossed midnight to the day it landed on without letting latency move a single envelope byte. `#3456`'s dated events didn't move in any of this: reviewed terms stay in the read set so a losing answer stands as a proposal, site times stay distinct from answer times, and observed uses still record before the cap.

The fake-provider loop finally connects the two halves. Real Daily passes — Slack through the real client against the loopback fake, tabbed terms and all, plus a Discord outage under a tight envelope budget — record a transcript the bridge and both plugins admit byte for byte, and the bridge's own escaped answers come back through the live poller to teach the next pass, fence, prose, and verdict alike. Neither fake auto-links, which the escaped fence is exactly why it doesn't matter; whether a busy deployment's poller reliably fills a hidden thread stays an open ingestion question, and a bridge that was down yesterday can still admit yesterday's posts against today's cap. Live asking stays off.

## 0.43.0 — 2026-12-29

An old message now gets the meaning a term had when it was written, because the glossary keeps dated definitions as append-only events and derives the standing view from them (`#3456 dated-glossary-definitions`). One event carries the term, its channel scope, the definition, the site it rests on, who wrote it, when it was recorded, what it supersedes where somebody said so, and the terms its own words depend on, since edges belong on the dated event rather than on whatever meaning happens to stand today. Tapping a term inside a message shows the meaning that stood at that message's instant — the exact message in a grouped row, not the row's first — and the glossary shows the standing definition with the earlier meanings and their dates under it. Nothing compacts or rotates the store any more. Compaction kept the standing view by deleting every earlier meaning, and the rotation before it renamed the only readable file away, so no size rewrites these files now; the price is a file that grows with definitions, and a rollback to an older build reads the rows it left while missing every event written since.

Today's rows migrate on load without anything being written. A row whose answer named the date its definition was established keeps that date, shown as written, while a row that named none gets the instant it was recorded and is labelled as recording having started there, because compaction may already have taken what came before it. Use is its own record in its own file, since a definition's dates and a term's dates aren't the same thing: Daily records the earliest and latest message of its window that used each term it knew or reported unknown, deduped by message, and the page says "first seen" instead of pretending to know more. A channel without Daily therefore has no observed uses, and a meaning's interval is honestly the span between one accepted definition and the next, with the observations inside it. Meanings stand in acceptance order, so a replacement citing an old message stands from when it was accepted rather than leaving a moved source live; discovering a genuinely older meaning after a newer one records it as standing from now, and that limit is named in place.

Reviewed entries win in every view and at every date, which needed two fixes beside the store itself. The snapshot no longer carries a learned meaning of a reviewed term, and a lookup matches reviewed spans anywhere in a selection where it used to match prefixes alone, so a reviewed name in the middle of a selection can't be answered by the learned gloss under it. A coding agent's different answer for a reviewed term stays a proposal with its site, for a person to decide, while the agent that owns a learned term accepts its own redefinition by answering and the event names the meaning it supersedes. `vibe-talk glossary-history` lists proposals, records a decision with its citations kept either way, and shows the dated history; it refuses the wrong role, a proposal whose standing meaning has moved, and a proposal that says a gloss looks stale without a sourced definition to accept.

Detection proposes and never decides, and it stays off. `wtf-replay detect` is its only caller — nothing on the server runs it, and writing proposals into a store takes an explicit flag — and it ranks a later explicit definition site that disagrees, the defining document now defining a term differently, usage moving, and repeated presses, with the two weak signals only proposing together because precision matters more than recall. Replay reports now carry each lookup's definition site with its date and how often the log held the selection, and `--labels` reports precision and recall over the terms somebody labelled. Nobody has measured it on real lookup-log misses yet, so no rate is claimed here: the synthetic fixtures prove the rules and the arithmetic, while a real log's eligible set is small by construction, since most misses name a term nobody has defined and a reviewed term short-circuits a probe before retrieval. That measurement, with labels, is what has to happen before anything turns detection on. One neighbouring bug fell out en route: an `https` definition site with credentials in front of its host became a link on the page, because the pattern let the host run past the `@`, and it doesn't any more.

## 0.42.1 — 2026-12-29

The three smaller items 0.41.1's delta review left unnamed, and the leak that fold itself introduced (`#3469`). A refusal isn't the toggle's to discard. The epoch loop used to throw a stale 401 or 403 away and ask again, and fixing that alone wouldn't have taken the rows anywhere, because a read the toggle overtook reports no failure at all; the refusal therefore ends the credential's read centrally now, the screen with the device cache, so a revoked token followed by a dropped connection can't leave what it read standing as offline. Any 401 and any 403 on a read clears the screen by that path, where only a channel read or sign-in did before, and a refusal landing after the page gave a read up clears it too; a 403 on a write is still a read-only channel and touches nothing. The Pinned filter a synced toggle finds standing open is read again from its first page rather than left saying there are no pinned threads until the reader reopens it, while a closed one still waits to be asked. An abandoned read's re-issue asks whether live news lifted its hold meanwhile, which the object it carries couldn't say, and the read's own news count decides it rather than whether a hold still stands in the map — a hold that simply ran out is exactly when the replacement needs one. The overtaken stream open lets its body go, refused or not, on the watch-all stream as well as the channel's; that connection was held open by design and would otherwise have stayed for the life of the page.

The browser walk has its grip back, too, and it turned out to need more than a wider slice. Judging hiding from the reset read was right about the forty-five-second poll and wrong about what the slice held, since the page reads the pins and starts the replacement stream synchronously and only then queues the reset; the walk's server also had no live delivery configured, so there was no stream in it to check in the first place. Ingest gives a page of its own a real one now — a stream's replay moves the unread state the rest of the walk judges, which still says delivery is off — and the pins and the stream are judged by route beside the slice, taking the last of each before the reset, which is the toggle's own whatever a poll did earlier. Sticking the stream flag on fails that check, which the old slice couldn't have seen. Four residuals stand named rather than fixed. The page fixture still serves `delta.deleted` and `removed_threads` unfiltered where the server filters both, and its `has_more` derives from filtered rows, so nothing stages a page of pure infrastructure coming back empty with a raw cursor; that path was traced, not shown. Server search still has no in-flight act, because its ticket moves through `schedule` rather than `forget`. No still shows Discuss's new covers count, and `write_build_stamp` still names current HEAD for a binary at the default path, so a stills set is tied to its tip by page-build hash rather than by the stamp. Daily still doesn't name its noise count, either, and the preview carries `system_hidden` without displaying it.

## 0.42.0 — 2026-12-29

Discuss now asks the channel's coding agent about the terms it couldn't ground cheaply, and the answer is in the next summary's warm-up (`#3455 definition-requests-weekly-thread`). One thread per channel per week carries the exchange, created only in a week where something dangled and recorded as this server's own before anything posts inside it, so the whole thing stays infrastructure on every surface that hides it. Each day's batch goes in as validated `vibe-talk-definition-request/v1` envelopes — the shape the bridge settled in `#3454`, pinned from both sides by shared fixtures — split wherever the provider's own cap says, with the term's dangling reason, the dependencies already tried, and the source messages that actually named it. A batch doesn't wait for yesterday's answer, and it doesn't expire with its week either: a later run reads the thread each batch stands in, so an answer that arrives a week late still counts.

Extraction reads the agent's response fence deterministically and spends no model call where it answers. Prose is the fallback for a reply that ignored the fence, and either way a definition needs a source that links — an `https` site the page opens in a new tab, a message the cache holds, or a document the index holds — so a file and line files nothing. Reviewed entries win at filing as well as before it, and the dependencies an answer names join the closure beside the terms its words mention, which means a missing one keeps the term dangling instead of reading as plain English; the understanding extractor moves to `v5` for exactly that change. A recurring term may be asked once more, with its attempt count in the envelope, while `not_a_term` is terminal and two asks is the end of it. A prose question an older build already posted still reads its replies, and one it never posted becomes an envelope batch rather than posting words no bridge would admit.

**Enabling Daily enables the whole cycle, and `daily_ask_coding_agent` is the kill switch — but nothing starts posting on a live instance.** A deployment whose Daily state already exists was enabled under the old default, so an absent key there keeps asking off until an operator writes it, while a fresh state file records the new default. Asking still needs a writable channel, a classable thread (Slack, or native Discord; a Discord-protocol bridge and threads-off have none), and the sender-class list from 0.41.0, and the daily record names whichever one is missing. Two limits stand. An outside site is judged by its shape and never fetched, so one that later moves stays linked until a newer answer or a person replaces the row. And a dependency nobody has defined isn't asked about on its own yet: the term that leans on it stays out of the warm-up whole, which is honest, while candidate classes of their own are `#3463`'s work.

## 0.41.1 — 2026-12-29

Three surfaces the system-messages page reasoned about rather than reaching, from its second review (`#3469`). A same-channel far search hit is a real card placed among the loaded rows, and the render pass deliberately never dresses a placed hit, so a weekly card had no chip, a visible Done, and no mark for `e`, Shift+E, the unread keys or the sweep to read — the central dismissal filter caught the id, and every guard in front of it was bypassed. A row is marked where it's built now, and the dress still revisits a kept one. The empty-thread check behind a deep link waited for the channel's whole read lock to go quiet, so a cached thread reading slowly behind its rows held an ordinary message link for the full thirty seconds while its message stood on screen; drawn rows satisfy the check, as a drawn target always satisfied the seek. And the server does name a hidden thread in its notice, which the page was discarding for a claim that hidden, deleted and gone couldn't be told apart, so the status line now says which switch opens it. Discuss and the Daily summary get the count the server was already sending, too: every window carries how much system traffic stood inside its bounds, the panel narrowed that window a copy apiece with every copy dropping it, and a day whose only traffic was one definition exchange hid the line that should have said so.

The generation guards are staged rather than asserted. A stream's generation is asked for every frame and again after its open, since one chunk can hold a whole burst and an open is a wait like any other; a step back the toggle overtook holds the record it was started on, so its `finally` no longer unlocks the walk that replaced it or retries beside it, and a pending transcript poll and a queued island measure carry theirs the same way. Unpack reads, the thread directory, the thread list's walk back, island fills and measures, and the pending-replies layout each have a test now that starts the replacement beside the read on the wire, which is the only arrangement that can see a guard missing. The browser walk judges hiding from its own reset read rather than from a snapshot taken before the switch moved, because the channel polls every forty-five seconds and a hot host's walk crosses that easily.

## 0.41.0 — 2026-12-29

Asking the coding agent now needs the operator to say where the bridge can classify the bot, and a channel left out posts nothing at all (`#3454 chat-system-sender-class`). `[summaries] daily_definition_request_channels` names the daily channels whose chat bridge configures this bot in its system sender class, by id or `*` pattern as `daily_channels` names them. Chat carries no handshake, so the list is an assertion about the other side rather than a probe: without it, a term learning couldn't define stays unattempted as `sender_class_not_configured`, and an unposted intent waits under the same reason, which is what keeps an older bridge beside a newer vibe-talk from ever meeting a request it can't classify. A posted question's replies still read, since that request already went out. Naming a channel while its bridge lacks the class posts into silence until the pending bound clears it, and nothing here can tell the two silences apart. **Operators with `daily_ask_coding_agent = true` need the new list, or asking stops** — deliberately, because the question it used to post never reached an agent either way.

## 0.40.0 — 2026-12-29

The page gets the switch the rest of #3453 was making honest: **Show system messages**, in Settings under Messages, synced across devices because it decides how messages are shown, and off by default because hidden is the feature. Turning it on shows this server's own infrastructure — the weekly glossary definition thread today — where it stands, in Main, All, the thread list, the picker, search and a transcript day's reference to it, marked System in its meta line. Nothing was archived in the meantime, so the whole exchange is there a week later, and replying in such a thread still surfaces it as ordinary work, because then it's yours.

**Upgrade and restart the server before the clients that talk to it.** Since 0.34.0, flagged CLI tools have refused a server that doesn't report `system_messages_supported`, in either flag state, so a new client against an old server stops answering rather than answering wrong. The new page is gentler about the same lag — on an older server it leaves the switch disabled and unticked, saying why beside it, rather than offering a live checkbox that silently does nothing — but that's no substitute for server-first, since the old server can't class its own threads at all and its feed still carries them unmarked. The kept choice survives the lag either way and comes back where the server can act on it.

Toggling isn't a refresh, and that's most of the work. Hidden, the server never sent the rows, so there's nothing here to unhide; shown, every cover was drawn over them. The central client therefore owns the flagged routes and an epoch, a read that was on the wire when the switch moved has its answer discarded, success or failure alike, and is asked again in the new state under a bound of its own, so a late answer of a flagged read can't put hidden rows back or keep shown ones out. Covers, cursors, contexts and search walks go with it, an open transcript day goes synchronously before its re-read — timer and cursor included, since what stands there is exactly what was just hidden — a pin write already on the wire is judged by the state standing when its answer lands, and hiding purges the canon explicitly, other channels' side choices and thread presence included. System rows never enter the message cache in either state, and the UI record strips a system thread's summary as it writes, keeping only the id; that's what makes showing a real refetch by construction rather than by good intentions. A capability arriving late counts as the toggle moving and owes the channel its read itself, because an offline reopen may already have spent the one sign-in would have made. Drafts, bookmarks, hues and the reader's own Done aren't touched — a Done the server didn't store cancels the bookmark slide it staged, rather than sliding past work nobody dealt with — and Discuss, the Daily summary and Documents don't move, since their exclusion was never the toggle's to undo.

Shown infrastructure carries a third read state, because the page used to read "not to do" as "read". It isn't read, so nothing dims it, Fold read leaves it standing between the runs around it (Hide read isn't in the mode cycle any more, so there's no live hiding to keep it from); it isn't unread, so no count, chip, card, picker badge, unread key or autoplay sweep wants it, in either direction, and row counts follow the rows while unread never includes it. There's no Done to give it — `e`, a swipe and Through here all leave it alone, and Shift+O folds it without marking it, since Fold read leaving it alone shouldn't refuse the reader's own hand. A tap still reads one aloud, because an explicit request is the owner's, and hearing it whole doesn't grey it. The chip says System in words at full strength, with the server's kind in its tooltip, because dimming already means read here and a quieter row would be the wrong claim rather than a milder one; extra dark's unread stripe excludes it for the same reason. Infrastructure isn't arrival news in any channel, plain ones included: the arrival baseline counts only rows that can be news, so a weekly reply landing below the reader doesn't become "1 new", the toggle itself invents no chip in either direction, and the count of rows below the reading position still follows the rows whole. One thing stands as it was and is named in place: the unreads unpack scope stands infrastructure open rather than folding it by a read state it hasn't got. A link to a thread the server positively says holds nothing here — hidden, deleted or gone, which that answer can't tell apart — shows the channel instead of standing in an empty thread, while an ordinary thread this device has never cached still opens. (#3469 system-messages-page)

## 0.39.0 — 2026-12-29

- **Native `vibe-talk status` subcommand:** reports server version, per-provider sign-in and quota reset state (`signed in [serving]/[standby]`, `NOT SIGNED IN` with `vibe-talk login <provider>`, or `USED UP (resets in ...)`), and one-line Discord, voice, and live-update summaries; exits `1` when a configured provider is not signed in or the server is unreachable.
- **Host CLI wrapper (`vibe-talk/scripts/vibe-talk`):** forwards subcommands into the running container via `podman exec` (`-it` only on TTY), handles headless `vibe-talk login [codex|claude]` on the host, and supports `-h`/`--help` on every command and subcommand.

## 0.38.1 — 2026-12-29

Widening a thread into two columns keeps its read playing in the right column. The layout puts Main on the left first, and Main doesn't draw a thread reply, so the view switch judged the carry against Main alone, said the message wasn't in this view, and shelved the read held a moment before the right column drew that very message — you owed a Resume for a layout change you'd only asked to widen, and the status line was simply wrong. The layout captures that thread's read itself now and takes it up once the side thread lands, at its exact paragraph and sentence, still held where it was held; a remembered side thread and a read in Main or All keep the view switch's own rules, and a reader who moves on while the thread is landing — Voice, Documents, another screen, a read of their own — finds the capture shelved held or dropped rather than sound starting over whatever they went to. A root Main draws too waits for the side thread's read rather than resuming on the left at once, though it keeps its exact place through the silence. The gate that caught this also caught its own harness building today's server into a slot's cargo cache while the walks ran an earlier checkout's binary from `target/release`, which is how a screenshot came back without the toggle being gated and a Discord walk waited on a server with no render stamp; every vibe-talk cargo step and the screenshot launcher name the workspace's own target now, with a graph contract saying so. (#3505 reader-exact-resume, #3510 discord-short-links, #3506 mobile-search-unread-only)

## 0.38.0 — 2026-12-29

Search can keep only what you haven't dealt with. Unread only stands in the open search bar over the channel, just after the calendar, and it works with nothing typed as well as with words: one press leaves the unread messages and thread cards among what's loaded, counted, and typing then narrows those rather than bringing everything read back with the matches. A thread whose first message you've read still stands while its replies are waiting, because rows and cards answer by the one read rule the rest of the page shares. The toggle composes with dates, whole threads, whose messages, links, labels and pinned instead of replacing any of them, an emptied list says which filters emptied it, and closing the bar turns it off with the rest, so a list is never quietly missing everything read behind a control that isn't on screen. Older hits obey it too, within the answer the server sends. Each search scope now names which of its hits you've dismissed, since the page's own set only covers its window, and the page judges far cards, quotes from other channels and transcript hits before any of them is counted or placed; an older server that names no dismissals can't prove a far hit unread, so those hits don't stand under the toggle. One answer still carries fifty hits chosen before read state is asked about, though, so an unread hit behind fifty newer read ones arrives through the server details and More rather than in the first answer, and nothing here claims otherwise.

The bar was already full, and two cold reviews measured where it actually runs out rather than where its window queries guessed. The page measures the column the bar stands in now, so a tablet, a narrowed window, two columns, a dragged split and docked Discuss all follow the same regimes: two rows below 720px, Whose hung at 410px or under, Unread only beside it at 380px, the count out of the visual bar at 340px — that last one was still a window query, which is why a 300px Main column in a 1000px window wrapped the X onto a third row — and Whole threads hung as a third disc at 290px, where docked Discuss can leave Main 260px. Over the thread list the discs stay in the bar, since that row has room and nothing reserves a hung line above its heading. Everything under the bar is priced once as a stack beside that. The long count's line, the Links menu as it stands, the hung discs and the bucket panel each name their own room, and the list or the heading starts a small gap under whichever pieces are standing; the call view, whose bar never takes rows, no longer pays for a second one. Counts landing therefore move no reader in either scroller, whether they grow the count's line in Main or wrap the chips over a scrolled thread list. Go to message and the field's basis also stopped growing in rem with the reader's type, which had wrapped the X at 412px and left a 106px field at 720px under larger type. A read act this page wrote outranks a search answer's marks either way, so the Undo beside a far card brings it back, and `dismissed_within` settles before it reads the store's marks, which had let a search call the owner's own messages waiting where the background fill queued them. Two seams stand. A far root you've dismissed whose replies don't match the words doesn't stand while those replies are waiting, since no scope names a thread's unread state, and an active label with a long name can still widen a wide column's Labels button past what the measurement assumed. (#3506 mobile-search-unread-only)

## 0.37.0 — 2026-12-29

A full Discord link to a thread, or to a reply in one, is a short link in the app now instead of a whole address that leaves it. Discord puts the thread where a channel stands in that address, and the page only kept a link whose channel it served, so no such link ever qualified. The server places the segment under its parent where a bridge snapshot, a thread this run has read, or a name the store held at startup knows the thread — the filed names come back before the first body draws, bounded, so a thread named last week places its link after a restart — and a bare link to a numbered message draws as ✉️942 while the Discord address under it stays exactly as written. Learning any of that reaches rows you're already looking at, which took three fixes rather than the one it looked like. The timeline draws bodies after it learns a page's thread keys, so the answer that first meets an unnamed thread places its link instead of leaving it external for a delta that never carries the row again, and the pinned threads take the same order. The server's render cache keys on the references and on learned keys, captured before a body renders, because a snapshot landing mid-render used to pin the old body under the new stamp. Every channel read also carries that stamp, deltas included, and when it moves the page redraws just the held rows a link could change — saved rows, rows older than the newest page, card roots, a flat channel's kept rows — by id from the server's own copy, keeping your place and Done and asking no more than 128 ids at a time. A row the copy doesn't hold stays on screen as it was, but its stale HTML isn't saved and the saved stamp doesn't advance, so a reload tries again instead of trusting it. That stale layering was much of the "ever broken" feel. A name its writer gave the link stays too. An emoji may carry one space before its number, a Markdown label like `✉️942` keeps every digit it was written with, the go-to box places a pasted thread link the same way, and the received snapshot directory is scanned as it stands, so a channel added in the app isn't left with a snapshot nobody reads, while taking a channel off the list clears its received document instead of keeping its numbers alive. A label shaped like a short reference over an outside address no longer borrows the "Opens here" title. A thread no bridge numbered, this server hasn't read and the store held no name for stays external rather than jumping to a guessed parent. Two limits are worth knowing: keys are learned where threads are named, so a server with naming off places links from snapshots and filed names alone, and a channel the provider says this server can no longer read loses its received snapshot even while it stays listed, although a bridge heartbeat can push it again. (#3510 discord-short-links)

## 0.36.1 — 2026-12-29

The sentence marker follows the audio itself at 120%, instead of assuming the voice says every sentence at one rate. Inside a block the light used to place each boundary by character share alone, so it ran ahead into pauses the voice was still in and then stood behind a sentence already being heard; the streaming player now records the quiet stretches in the audio it actually schedules, and a boundary takes the pause the voice left near its share — where that pause ends, since the next sentence isn't being said until the speech resumes — keeping the share itself where the audio holds no such pause. Boundaries and pauses are matched together, in order and each pause once, so a comma can't spend the next sentence's pause on the one before it. The look also reads the clock at the speaker, output latency out, as the block announcement already did, which matters most on a Bluetooth route where the raw clock stands most of a short sentence ahead of anything heard. A pause and resume keep the marker on the sentence heard and advance it only when the audio does, and a stall, a burst and a resumed skip keep the resync they had. There's still no boundary event on this wire, so a block whose voice pauses somewhere the text doesn't — a long breath mid-sentence near a share — can still take that pause for its boundary; the window bounds how far that can move it. The numbers aren't guesses any more either: measured on local synthesized speech at 100% and 120% and on a recorded human reading, commas and table colons paused as long as sentences did, so the match judges a pause by its middle rather than its end — the end lets a label's colon steal a cell — and one breath-length blip inside a pause doesn't cut it in two. A pace changed mid-read takes the marker to the new audio with it, and a sentence squeezed between an evidenced boundary and its share still gets its time. (#3509 elevenlabs-marker-drift)

## 0.36.0 — 2026-12-29

Tap a document link by accident, press Back, and the reader is standing just where you left it, mid-paragraph with its sentence lit, except paused. One Resume goes on from there. That accident is what the owner reported, and it's the centre of this version: entering Documents used to stop a message read outright, a reload lost the read entirely, another channel let it play on over the new list, and a thread drill-in — the one crossing that already had a carry — wasn't exact where it mattered, because blocks are scheduled well ahead on the audio clock and a timer announces each one. A switch taken after the clock crossed into the next paragraph captured the paragraph the voice had already left, and could then drop the new one entire.

One precise snapshot serves every departure now, and the speaker clock names the place in it, output latency out, so a Bluetooth headset's quarter of a second doesn't put the sentence and the heard time on different clocks. The record names the read's own channel, its exact voice, the pace its milliseconds were measured at and a digest of its words, beside the paragraph, sentence, heard time and hold; it's written as the voice moves, in the page's last moments, and again as you walk away. A thread drill-in still carries the read playing, while Documents, Voice, another channel, Main and All, a reload, the screens that take a device read's sound away and a change of voice source all shelve it held, because sound nobody asked for would be its own accident. The cue asks for no audio on either cloud route — preparing a ticket costs the vendor nothing, and Resume makes the ask — so a reader who never resumes was never charged for, and a place older than two hours is dropped rather than standing a reader up over a message nobody still means to hear.

The record's extra facts earn their keep at the edges. A pace you doubled while held resumes at the words you heard, scaled into the faster audio instead of skipping half a paragraph, and a pace press mid-read retakes the paragraph being heard rather than replaying it from its top. Another cloud voice won't take the place up, a chosen catalogue voice included, and it doesn't throw the capture away either: choosing that voice back cues the exact place, a device voice that took a cloud read over cues by its own chunks under the selection it spoke under, and a quiet channel can't leave a reader waiting for news. Words edited during playback or while you were away, a part deleted meanwhile, and a cue preparation couldn't cut into blocks all start at the message, since their old indexes name other words or no inside at all. A stop and a read heard to its end still leave nothing. A few limits stand, plainly: a vendor that speaks the same paragraph differently on the second ask can shift what the dropped milliseconds contain by a word or so, an unchosen pace counts as the 100% the box shows, a one-block message keeps its place and lights no sentence, a read whole has no inside to resume from, a message the view doesn't draw isn't fetched back for the reader, a fallback chain's actual speaking voice isn't in the place's identity, a chosen voice whose catalogue won't list keeps waiting for it, and concurrent windows keep one place between them. Document reads keep their own bookmarks. (#3505 reader-exact-resume)

## 0.35.3 — 2026-12-29

A message that may already have posted doesn't hold the ones after it any more. When an answer was lost and the outcome check couldn't settle it, the row said to check the thread and every later message to that channel or thread sat queued until you did, because send order kept every earlier send that wasn't confirmed in front. The queue now drains past an uncertain send with nothing armed to move it — the may-have-posted row, one a closed page left unconfirmed, and the rest of a partial post the server wouldn't call safe to resume — and the row says later messages still go out. Nothing the page is still moving gets passed over while it's moving it, so a transient failure waiting to retry, a send held for the connection, and an accepted post whose confirmation is still being asked for all keep their place. A confirmation that never settles doesn't keep it for good, though, since a row stuck asking piles messages up exactly as one stuck on may-have-posted does: after six asks that couldn't settle the post while the server was reachable, the reader gets the may-have-posted row and the queue drains, while asks that never reached the server don't count, so coming back from a long stretch offline still confirms on its own. A send the page holds as not sent does keep its place, a permanent refusal among them, because holding the queue is what keeps its Retry landing where it was written. That line is the state the page holds the send in rather than a proof about the post, so one once known not to have landed is passed over too once a reload, a changed sign-in or a read-only channel leaves it merely unconfirmed. The uncertain send still never re-posts by itself; if it hadn't landed after all and you retry it once later messages have gone, it lands after them under its own key. Reopening the app still sends nothing on its own, although the next message behind an unconfirmed one now waits for a Retry of its own rather than for the head, so one tap drains the rest. (#3507 uncertain-send-blocks-later)

## 0.35.2 — 2026-12-29

A search doesn't leave an empty row above "Thread list" on a phone any more. The room for the bucket chips was guessed from the width, and at phone width it always guessed two rows, but whether the chips share a line depends on the counts and on the phone's own font — so wherever they fit on one line, the second reserved row stood there as blank space, and wherever larger type wrapped them to three, the panel covered the heading it was meant to clear. The page measures the panel where it draws the chips, and again whenever the panel resizes, so a rotation or a type change moves the room with it. The cards don't move for any of that, which took a hold of its own: this room stands outside the thread list's scroller, so the hold that keeps Main's row — where the same room is padding inside the scroller — left a reader scrolled into the list to slide with the list's whole window whenever the room stood or changed rows. The hold every head change goes through now keeps both lists, measuring what the cards did on the screen and putting them back by exactly that, which leaves the foot the foot whether the room grows or shrinks there. At the very top the list lays out below the panel as it always did, and two columns, whose side column carries no such room, don't move at all. A search carried in from All keeps the cards' short count on the bar's own line too, instead of growing a third row into the panel. The heading's own wrapping went with it: the chips stand a little closer on a phone, at the height they had, and the All and Last K controls flow with the rest, so the packed heading is one line and the unpacked one two at most, with the K field keeping its full tap height. A desk keeps the scope controls on their own line. (#3508 mobile-thread-list-blank)

## 0.35.1 — 2026-12-29

- **Wit.ai read-aloud catalogue race fix:** when `loadWitVoices()` settles with a saved voice while reading mode is already armed, `useWitVoice()` cancels the in-flight `prepareSpeech()` that was awaiting the catalogue; re-trigger `prepareSpeech()` once the active catalogue settles so prepared speech is never stranded empty (#724).

## 0.35.0 — 2026-12-29

- **Failover attribution & partial-quota visibility:** summary and Discuss answers now persist and report the exact provider and model that completed each request (even after failover), the Discuss stamp line shows `Provider (model)`, and both `client-config` and live `summaries_health` events surface partial quota exhaustion (`Using <active> (<exhausted> out of tokens; next reset in <wait>)`) while a fallback serves.
- **Google Gemini API backend (`gemini_api`):** add a direct tool-free `generateContent` HTTP backend (`api_key_file`, default `gemini-2.5-flash-lite`, configurable via `summaries.llm.model`) usable standalone or inside `[[summaries.llm.backends]]` failover.
- **Discuss setup guidance:** disabled Discuss button hints point to `vibe-talk status` / `vibe-talk login`, and `README.md` documents dedicated server sign-ins and Google's Unpaid Services privacy terms.

## 0.34.0 — 2026-12-28

A second review found 0.33.1's fixes holding one shape short of the cases that mattered, and this is a minor rather than a patch because more clients now refuse a server they used to answer from. A held recap could still look exact while rows were missing. Its walk recorded doubt only from the newest page, a withheld snippet below that page produced no doubt at all, the thread list contributed nothing when it was absent or the page bound had just run out, and a historical window dropped any thread updated again after its end, however much of it stood inside. Every cache step now says whether its own rows may be missing, the walk carries that from every page, the list always contributes evidence — proven empty, not needed, or doubted — and a summary counts from its latest activity alone, the way the upstream sweep already judged it. A thread nobody could place also marks the held answer truncated. A forum thread's name no longer arrives too late to matter, either. The upstream recap read the thread list only after the ceiling stopped its walk, and an opening couldn't stand in for it, because reaching a forum root proves where its replies stand while the root's own text is ordinary. Hidden replies therefore spent the cap, the summary hid them a moment later, and nobody went back for the ordinary rows below them. The list is read first now, at no extra request, since a successful recap always read it; an owner's reply met later still surfaces a thread the list has just hidden, and a list the provider refuses is judged once the flat walk settles, because only a backend that refuses both has no replies to lose. The sweep reads threads newest activity first, and an empty flat page claiming more behind it says `truncated`. Labels were the live consumer that still ignored a stamped threadless root, so a hidden subscriber got the label names for a root the message stream was suppressing in the same moment. The labels path now teaches the hub copy the way message egress does, owner replies included, and a connection keys what it suppressed on the identity its classification knows rather than on each copy's own ids, which is what lets a rootless owner reply earn the reset a suppressed root should have given it.

**Breaking, below 1.0: upgrade and restart the server before the clients that talk to it.** A generated tool whose manifest entry offers `include_system` checks `system_messages_supported` before it asks for anything, so `read-page`, `count-messages`, `find-message` and `recent-activity` join `recap` and `search-server` in refusing a server without the capability, in either flag state. The descriptor decides rather than a list of names, and tools without the argument make no config request. `search-server` keeps refusing the same servers, but it no longer claims they ignore the flag: 0.32.0's search route declared it while its classifier leaked a blocked forum root and left shown threadless roots unmarked, and `/page` learned it earlier still. The capability is all-or-nothing, and 0.33.1's entry says that now instead of the plainer story. Cache-only commands and unflagged tools keep working during the lag. Smaller things rode along. A pending recap doesn't hide its truncated note in markdown, activity's head names the newest message the answer shows rather than the newest overall, the CLI's stale line counts only the hits it prints, and a placeholder root names and dates its thread instead of promoting the first reply in its place. Comments that claimed more than the code also say less, about blocked replies, a deleted thread's 404, and the cache-first count's raw doubt.

The named limits are narrower, and a few stay for their own changes. A counting path still reads no summary, so a forum thread can count as ordinary work on a fresh deployment, while a recap is in that position only where no summary was read at all. Nothing chose a total request budget for the recap sweep yet, and each thread end re-places everything held so far; both want a number and a fixture rather than a ride-along. Id equality still joins a root to a thread for every provider, because provider kind can't separate the bridge the guess exists for from one whose opaque ids collide, and an explicit root doesn't undo a guessed promotion. A forum trace whose scope is in doubt can still join the Transcripts index and become durable through a recording read past a confirmed erase, since filtering the index alone wouldn't tag the evidence as doubted. Blocked replies also aren't blocked in every read, and putting that exclusion in SQL before the limits deserves its own lane. (#3468 system-search-tools)

## 0.33.1 — 2026-12-28

A cold review of 0.33.0 found the plumbing holding and the walks underneath it judging their caps before they knew what they were holding. A count whose first batch was nothing but weekly replies counted them as ordinary work and stopped on the cap they'd spent, and a `since` ask could answer an exact total of hidden replies in a span holding no ordinary row at all, while recap fetched its openings only after cutting its window, so a thread an opening proved freed no room for the ordinary rows already dropped. Every counting walk and every recap walk opens the threads it can't place before it judges a cap, a boundary or the end of a channel now, and it keeps walking where hidden rows free room. The openings stay bounded, and a bound leaves its mark rather than an exact-looking answer: a count keeps unplaced replies out under `at_least`, and a recap still shows the chat while `truncated` says its counts may include infrastructure it couldn't place. Recap's older cap sloppiness went with it, since a window exhausted at exactly 2,000 isn't truncated on any of its walks, the thread sweep stops whole at the ceiling and every bound or refusal it meets says so, and a held copy's doubt travels into the answer instead of leaving the scope complete. Two forum roots still reached readers who never asked, because a forum root's text isn't its title. A blocked thread scope keeps its held name and join for classification while serving stays blocked, the way the trace root already modelled it — the Transcripts index therefore names a blocked forum trace, as it named one whose Main root carried the class — and live egress trusts a stamped threadless root, since the stamp moved onto the message precisely because an unanswered root may have no thread record. The optional week that takes is the shape the store already used, so nothing invents a date. The cache CLI places roots everywhere the server does, from the column, the `extra` or a thread record through one shared definition, so a shown thread and a trace alike open with their root and `threads` counts what opening prints. It also classifies before it resolves, which means ambiguity errors and counts name only what the caller may learn about, a slug an ordinary thread shares with a weekly one opens the ordinary one, and a long id outside the channel selection answers the same way in either class. `recap` and `search-server` check `system_messages_supported` before asking for data and refuse a server without it in both flag states. The capability is all-or-nothing, since recap's route never declared the parameter while 0.32.0's search did and still leaked a blocked forum root, so a declared parameter wasn't yet the semantics either command promises. Smaller things rode along: search refuses a channel whose cache evidence it can't read instead of searching it with an empty view, though it still isn't the CLI's one snapshot; `stale` counts the hits an answer hands out rather than the ones the merge trimmed; activity names only a newest line it actually shows; the cache-first count reads a copy's doubt and trusts one that reaches the channel's start; `find_message` reuses its window's view; and the search scope labels say what their counters count. Two limits stand, and neither is hidden. A thread the provider names apart from its root can still count as ordinary work on a fresh deployment, since no counting path reads a summary and nothing in hand separates that root from an ordinary rooted one; the name classes it from the first summary read onward. A recap is in that position only where no summary was read at all — both views refused, a copy no summary has reached yet, or a provider whose list never names the thread — while a summary past the list's bound, or behind a refusal partway through it, leaves `truncated` set. An applied thread erase drops the record while the root stays in Main, so a store-less deployment can serve that root unmarked again, and keeping a held name past a confirmed erase would argue with what the erase means. 0.32.0's entry also says less now: its shown hits came back marked only where a thread carried the stamp. (#3468 system-search-tools)

## 0.33.0 — 2026-12-28

Search isn't alone any more: every agent-facing door includes vibe-talk's own infrastructure only when it's asked for, and `system_messages_supported` is true at last because the claim finally covers all of them rather than the ones that happened to land first. The six MCP reads that list or count a channel offer a boolean `include_system`, the generated window subcommands spell it `--include-system` from the manifest, and the routes underneath declare it by hand — the query on activity, digest, count, page, recap and search, a boolean field in `resolve`'s body — since a manifest argument nobody declares in a struct falls on the floor. `search-server` and `recap` take the standalone flag, and so do the cache-only `search`, `threads` and `thread`. Shown infrastructure stands where it stands and reads as system on the message itself, threadless weekly roots included, in place of a read state it hasn't got; `unread_only` leaves it out whatever the flag says. Counts follow the flag's rows on all three counting paths, and hidden traffic spends no count cap, search limit or cache limit, although a count walk that meets nothing but infrastructure still ends at its request bound and says `at_least`. Activity, digest, find and a page keep reading the same fixed raw stretch either way, so those answers can come back short while their completeness and cursors stay raw. Discuss follow-ups don't offer the argument and strip it if a model invents one, a message named by id and a document named by key stay explicit, and `prompts` and `search --mine` in every form are never filtered at all. Transcripts stay where each surface already had them: the tools, the cache and recap keep them, REST `/page` goes on dropping trace roots always — a split the tests pin in both directions now, rather than leaving it to which door you used — and search's transcript bucket still isn't shown by any agent surface. Naming a hidden system thread in the cache answers a notice rather than the thread, and those commands run nearly the whole server resolver offline over the cache and the store alone, so a thread the running server surfaced from its own post can still read as system there until it records it. Two bugs fell out en route: a recap answered from the cache printed placeholders its own noise count never saw, with no spoken time on any row, because nothing had stamped or marked those rows, and the digest read the store's dismissals raw, so own-read never labelled a digest line while a legacy mark could call a weekly envelope read. 0.32.0's closing debts are settled clause by clause — the glossary's evidence searches keep the hidden default deliberately, since evidence shouldn't come from infrastructure, the MCP search tool and `search-server` offer the flag instead of merely inheriting it, the cache-only CLI is filtered, and the capability is true with a store configured and true without one, because the title-only classifier honours the flag either way. Three generated subcommands remain broken and are named in #3468 rather than fixed in passing: `fetch-document`, `fetch-document-section` and `mark-read`, each of which needs more than the spelling fix it looks like. (#3468 system-search-tools)

## 0.32.0 — 2026-12-28

Message search hides vibe-talk's own infrastructure unless you ask for it, and classed hits don't spend the slots ordinary ones needed any more. Each channel resolves the same classification its raw surfaces ask before the copy tests anything — store rows, the copy's title candidates and forum names, the transcript classes its whole rows carry, and surfacing from held replies — so search answers the same way whether it's the first surface you open or the last, with a store or without one. Hidden system traffic leaves in the SQL before the budget and the limit, on the scan and the index alike, and its capped rows don't count as hits an answer may have missed. `include_system=true` brings it back in `hits` where it stands and carrying no read state, marked where a thread record carried the stamp — a threadless weekly root had nothing to carry one until 0.33.0 put the stamp on the message — while `false` or an absent flag hides it and `=1` isn't accepted. Transcript matches take the limit again in their own bucket instead of partitioning away after the merge had cut everything, and a partial or blocked match counts as withheld without taking a slot in either partition. One price is named rather than hidden: the bucket's cap doesn't move where the search resumes, because one resume point can't cap both partitions and revisit both, so older transcript matches inside a vouched stretch aren't carried. A store that can't answer refuses the search whole, a read-scope search still writes nothing at all, and noise is judged from the view that filtered the rows, so a placeholder in a thread the search itself surfaced carries its flag on the first answer. This is search alone. The glossary's evidence searches take the hidden default, and the MCP search tool and `search-server` inherit it through the core and the routes, but no tool or CLI offers the flag yet, the cache-only CLI isn't filtered, and `system_messages_supported` stays false until the rest of #3468 closes those doors. (#3468 system-search-tools)

## 0.31.3 — 2026-12-28

The checked-in wire contract catches up with 0.31.0. That change rewrote the Rust doc comment on `CatchupWindow.system_hidden` — catchup fills the count now, and a delta-only window carries none — without regenerating the files the comment feeds, so the schema still said every window carries zero and the contract test rightly called it stale. `make -C vibe-talk contract` regenerates the schema and the two TypeScript declarations, and nothing else moves: the samples and the runtime validators didn't change at all, because no shape did. (#3467 system-derived-exclude)

## 0.31.2 — 2026-12-28

A delta review of 0.31.1 found the one scope that asks for a thread whole still treating its ceiling as a target it had filled. That reasoning is right for a channel, where the target is the limit somebody asked for, but a thread scope ignores the caller's limit precisely because it was asked for whole: the walk broke as soon as the clean count reached 2,000, before it looked at its own end or bound, and the final cap split the excess off without a word, so a Discuss read could present 2,000 of 2,201 messages — the root among the cut — as the whole thread. The cap names `CacheWalkBound` now where a whole thread's clean messages pass the ceiling, which is the place that catches the cache and a fill together, since an explicit `All` fill that reaches the start rightly clears the walk's reasons before the cap cuts what it brought. The loop keeps the boundary the cap can't see: exactly 2,000 with more standing below names the bound too, because nothing read those rows and nothing knows they're only placeholders, while a thread the copy exhausted at exactly 2,000 earns no reason at all. The fixtures pin all three cache shapes beside the filled one, with a `Step` starting no provider fill past the ceiling in the cache shapes. (#3467 system-derived-exclude)

## 0.31.1 — 2026-12-28

A cold review of 0.31.0 found the gate standing before the final cap but not before the walk's, and a document sync that could advance past what it sent. The walk took the newest 99 raw rows and stopped wherever they filled the target, so a limit of 99 could answer the same 98 messages as a limit of 98, fifty weekly roots could crowd an ordinary root and its newest reply out of Flat altogether, and Daily's period form dropped messages the copy held while saying it wasn't truncated. The walk cleans each page now — placeholders and system traffic alike, with the threads that page rooted riding in the same batch — and keeps stepping back until the clean window reaches its target, the copy runs out or stops proving itself, or a real bound ends it with a truncation reason of its own. A window its first page already fills still reads one page, because walking 2,000 rows under every small read isn't the answer either. Documents capture the fold as one snapshot before classification's awaited reads, so a sync describes the revision and change log belonging to the entries it classified rather than whatever folded in meanwhile. Its cursor also carries a classification digest beside the revision: a matching digest syncs the fold's own changes, while anything else resyncs whole, which is what brings back a document whose thread was renamed away from the weekly title — yesterday's classed key, which reconciling today's classed keys could never name. The label tally takes its caller's scope, so the test credential counts a thread the owner joined without leaving a surfacing note behind. Two sentences say less, too: 0.31.0 names the follow-up tools and glossary searches #3468 still owns, and the understanding metric no longer claims its denominators shrink by exactly the system traffic, since a capped window admits older ordinary work in its place. (#3467 system-derived-exclude)

## 0.31.0 — 2026-12-28

Discuss and Daily summary windows, and the documents surfaces, don't ingest vibe-talk's own infrastructure any more, and no flag can ask them to. One gate in the catchup fetch drops system traffic beside placeholders and before the message cap, classed through the same resolved view the raw surfaces ask — fill summaries and held roots included, so a cold cache and a threadless Discord root answer like a warm one — which means the summary, its citations, the answer packet, the warm-up and the metric's denominators all read a window that's already clean. A citation the cache resolves outside the window answers to the fetch's own classification too, since that's the one door the gate doesn't stand in. Coverage now counts `system_hidden` inside the request's bounds and before any limit, unlike the whole-walk noise count, so Daily never claims a definition exchange from outside its day; a day whose only traffic was one exchange lands in the empty path with the record naming what it left out, rather than blaming ingest for a gate working as intended, and the understanding metric starts a `v4` series because clean denominators aren't comparable with ones that credited the summary with its own envelopes. Reply extraction is the counter-case that makes the loop work: a question standing in a recorded definition thread is read from that thread explicitly, cache only, because a term search with system included returns the envelope that asked and one without it never finds the answer. Documents filter at list, search and fetch-recent time rather than in the fold, by mention rather than by document, so a source only an answer linked doesn't surface as reading you never did, the same document linked in conversation stands stripped, a revision sync reconciles classed keys whose classification moved without the fold moving, and the glossary's evidence search reads the same visible copies. Label counts exclude in the scan's SQL before its budget, typed and menu labels alike. Transcripts aren't touched anywhere here, an explicit fetch by key stays explicit, and `system_messages_supported` stays false until #3468 closes the doors this slice doesn't own: the Discuss follow-up tools, plus the glossary lookup's global and link searches, can still read system traffic through search meanwhile. (#3467 system-derived-exclude)

## 0.30.0 — 2026-12-27

Short references from a Discord bridge (`:thread:NNN`, `:email:NNN`) are links, as Slack's already were. The bridge sends Discord's own ids, and the server marks the links as Discord's (#694 short-message-references).

## 0.29.1 — 2026-12-27

`scripts/verify-deployment.sh` works again against a server that sends only on the owner's explicit ask. It says the ask, as the voice page would, and quotes it. A refused request now fails the check instead of reading as a proposal.

## 0.29.0 — 2026-12-27

Diagnostics checks the voice settings against what the provider really has. A configured ElevenLabs voice that is gone from the account now fails its row, where it used to pass and fail at the first read. A new row says whether the agent's model can speak and whether it suits the voice. Wit.ai and the local sidecar get a row for their configured voice too. When a list cannot be fetched, or the key may not look things up, the row says it could not be checked and does not call the voice missing. In Settings, the Wit.ai picker no longer offers a configured voice that is known not to work, and says to choose one instead (#693 voice-settings-validation).

## 0.28.4 — 2026-12-27

Jumping back in a message, or hearing it again, no longer costs ElevenLabs credits. The server keeps what ElevenLabs has spoken in memory, for up to 30 minutes and 64 MiB, and plays it again when the same words are asked for at the same speed. A part you jump away from is still kept whole. Failed or silent audio is never kept, and erasing the store drops it all (#683 elevenlabs-credits).

## 0.28.3 — 2026-12-27

When a fallback speaks, the next health check tests the primary again. A read waiting for a Wit.ai voice list now follows a newer list request if one starts in the meantime.

## 0.28.2 — 2026-12-27

Read-aloud limits how much speech a fast voice buys ahead of playback. A jump discards less unused audio. The whole-message fallback keeps the selected voice and pace. A saved Wit.ai voice waits for the current catalogue, and a secondary Wit.ai provider can use its configured credentials.

Health checks exercise the primary voice even with fallbacks enabled. A complete, non-silent stream can postpone the next paid check. An interrupted or silent stream cannot.

## 0.28.1 — 2026-12-27

The Pace button now keeps its percentage legible in both light and dark themes, including the red number above the voice’s natural speed.

A saved Wit.ai voice is used only when the current catalogue lists it. If the voice is missing or the list cannot be loaded, Settings explains the fallback to the configured voice.

## 0.28.0 — 2026-12-27

Pace offers only what the voice that reads can really say. Each voice service states its own slowest and fastest pace, and the control stops there; it is greyed, with the reason, where a voice takes no pace. Changing to a voice with a narrower range moves the pace to the nearest one it has and says so. The server holds every request to the same range, whoever sends it.

A pace faster than the voice service speaks itself (above 120% with ElevenLabs) is shown in red with the words "Sped up", because there the finished audio is sped up. The fastest is still 200%.

- Client-config: `read_aloud.pacing` (`min`, `max`, `step`, `own_max`, or null for a voice that takes no pace) replaces `read_aloud.pace_supported`, and `device_voice_pacing` is new.

## 0.27.9 — 2026-12-27

- All no longer says "Refresh failed · showing messages from …" while its
  messages are current. That line stood for days in a busy channel because a few
  old threads there had replies the server had not read in full. It now says
  "Updated 12:28 · some replies not read yet"; a refresh that did fail, and a
  newest end last read over two minutes ago, still say so.
- Right after a restart the voice agent answers from the server's own copy. When
  that copy lacks replies in some thread, it now says it could not check instead
  of "no unread messages".
- `find_message` says that replies in threads are not searched, on Discord.
- A read stretched past 120% that brings no sound at all is reported as that.
- `run.sh` clears the restart policy of the container it keeps, so that an old
  one does not start beside the new one after a reboot.

## 0.27.8 — 2026-12-27

The voice agent no longer says "no unread messages" about a channel whose news is in its threads: on Discord itself a catch-up now reads thread replies too. When a channel cannot be read, or the copy is old, it says it could not check.

A Discord channel with more than 256 threads is shown again. The 256 most recently active threads are read, and a page that may lack older ones says so. The All view asks Discord only about threads that can reach the page.

Read-aloud with ElevenLabs works at every Pace. The vendor refuses anything outside 70% to 120%, which failed every message at 150%; the server now makes up the rest itself, at the same pitch.

An ElevenLabs account with no credits left is named as that, on a voice call and on read-aloud, instead of a bad key or a general error. The health check listens to the reads you make and pays for speech of its own only when there has been none for six hours, or the last one failed.

The list follows the sentence being read. It stopped after its first move, because the page took its own smooth scroll for the reader's, and a message a little taller than the space above the reading controls was centred with its first sentences off screen. Sentences also light up in a message that was slow to look up: the page asks for its parts again before it falls back to the route that has none.

When a read started by Autoplay fails, the page says that Autoplay went on to the next message, and gives the voice service's reason. The server's log says why each failed read was asked for.

A message Discord pushes shows at once in All and in its thread. It was kept back until the thread was next read, minutes later, as if its text could be only a snippet.

The exact time beside each message the voice agent reads is written in your time zone, not UTC, so it cannot read out a time hours off your clock.

`scripts/run.sh` keeps the container it replaces, under another name, and prints how to go back to it. It refuses a launch that would drop a mount the current container has; list such mounts in `VIBE_TALK_EXTRA_MOUNTS`. `VIBE_TALK_CONFIG` is passed on to the container.

## 0.27.7 — 2026-12-26

A review of 0.27.6 found two statements its new shapes made without the evidence for them. A forum whose only thread was hidden kept its miss, as that release promised, and then the recount undid it: threads past a cursor were inferred from `has_more` alone, and a miss has more because nothing proves it empty rather than because a cursor names threads past it, so every hidden read answered no titles beside `has_threads=true` while its own channel summary counted none. That term needs a cursor beside the claim now, which only a merged list ever needed it for and exactly what a merged list has. The merged list also inherited the miss's sentence about an empty answer that wasn't empty any more, redated and nothing else, so a list showing everything still said some threads weren't shown yet. Keeping the field is right, since a record the copy learned after that upstream read really may not be in the list, but the words say what the answered twin says now — the copy may be missing threads it cannot list yet, with no count, because the miss counted no unlisted subset to name. A restart's empty answer keeps the miss's own words, and the same test pins both sides of that line. (#3470 system-raw-surfaces)

## 0.27.6 — 2026-12-26

The #3470 gate caught two reds in shapes its reviews hadn't driven, and both were real. A read behind a dated answer published every root in its page ahead of every reply, so a newer plain message reached the live stream before older replies it had nothing to do with; the page does insert arrivals by time, but a row put in above the foot can't join the row over it, and a call hears the stream in its own order. The page's order stands now, oldest first, with the one exception a subscriber needs — a root the page carries after a reply of its thread moves to just ahead of that reply, since egress classes a frame from the roots it holds and the page counts a fresh reply on a root it has. A forum where nobody had answered anything also came back with an empty thread list and nothing saying why. The copy's list can't carry an unanswered thread, so there was no stale list for the remembered upstream one to merge into, and a titled post counted where the derived titles beside it hadn't, which gave the miss a shortfall nobody could date: a forum Main page carries a notice and records no head. A copy that can list nothing merges the upstream list now, where that list carries a thread the view may see, and a shortfall with no instant beside it still names itself, so a restart says its empty answer is coming rather than settled. (#3470 system-raw-surfaces)

## 0.27.5 — 2026-12-26

0.27.4 said a transcript the resolved view already knows takes no read state, and bankruptcy still gave it some: settling rightly wrote nothing for a known trace, then the clearing filter asked only about system traffic and claimed the hidden root and entries from its deliberately unfiltered window, returned them in the exact undo set, and spent your dismissal bound on work the list never showed, a bot named in `coding_agent_user_ids` included. Bankruptcy skips transcript messages beside system traffic now, tested first — with a threadless root whose join the entry beside it teaches — after a known trace, and in that coding-agent shape. The claim still doesn't cover everything, and #3470 now says so as the code stands: a threadless copy of a known root settled alone can start Done because the thread may be recorded while the join isn't anywhere the view can answer for, explicit dismissal and applying own-read remain system-only, and a trace mark already written keeps counting. The same fold narrows `Classification::transcripts()` to the transcript threads the resolved copy-and-store view classes, with the unanswered-root and cache-less gaps named, and it sweeps three minors — the counted-threads drop measured at zero cache observations for a forum name standing only in `counted_threads`, the public unlisted doc's held-reply complement, and clock records counting in cache stats. (#3470 system-raw-surfaces)

## 0.27.4 — 2026-12-26

A reply that arrives after a clearing read lists its thread again. The clock record the last release added kept that read's count of none, so the totals described an ordinary answered thread the cached list wouldn't carry for as long as a Threads refresh was scheduled, rate-limited or failing; the list now takes the same held-reply rescue the counted predicate already had, a held reply that names no root included, and the unlisted count spells the complement. A transcript the resolved view already knows also takes no read state now, since `decide` asked only whether a row was system and a trace whose store row was standing still got its next entry decided Done. A trace the view doesn't know yet can still be decided, and a trace mark already written keeps counting, so #3470 names those two halves plainly rather than leaving them in a review packet. The same fold narrows four sentences that claimed more than the code — reconciliation orders copies by arrival rather than by when they were read, the queue bound protects an answer from concentrated trace traffic rather than from every shape of it and a held transcript pauses its adapter channel, the index lists exactly the transcript threads the copy-and-store view classes, and a thread route on the page never refreshes — and it gives the malformed-row rebuild and the eviction split between layout and All the sentences an earlier review asked for. (#3470 system-raw-surfaces)

## 0.27.3 — 2026-12-26

A third review followed one shape through the holes it named: a resolver that consulted one evidence kind and dropped another it already held. A threadless Discord root wearing a transcript title now classes through its join, and its unanswered and forum-named halves hide like their weekly twins, while a long root discussing traces stays conversation. Accounts take the self a client actually learned rather than the token alone, so an identity read landing — Discord's or a bridge's — can't let the bot's own answer surface a weekly thread for good, and the Discord fake can finally show pending and learned states. The drain reconciles what it held against edits, reactions and deletions the hub learned meanwhile, past any bounded memory, and the relist diff and threads egress see what the queue and hub hold. The queue bound stops letting trace traffic spend itself on the one answer, an unreconciled mark stands until restart because nothing later proves recovery, and adapter ingest answers a held event with a retryable `503 store_unavailable` rather than acknowledging the one message nothing can read again. The Transcripts index lists what the resolved view classes with or without a store, clearing reads leave their clock and classless re-reads keep a held class, and a reply captures the view you acted in, so a background read in the other column can't move an unknown reply onto its thread. (#3470 system-raw-surfaces)

## 0.27.2 — 2026-12-26

A review of that fix found the same shapes one surface over from where it stopped. The copy's snapshot now carries the transcript classes its whole rows hold, indexed in cache schema 9, so a trace nobody has recorded yet is in the resolver before a cached list spends its limit, before All writes its notice, and before layout counts anything — which surface you open first doesn't decide what you see any more, and a store-less server heals the same way. A forum name can come off again, too, since a summary whose root explains its title proves nobody's holding one and the name's own clock keeps an older page from putting it back. 0.27.1 said automatic provider marks wouldn't move a cursor for a system thread, and that wasn't true of the request the page actually sent: Shift+E never sent the thread. It captures it when you act now, sent replies remember it on the outbox, the server takes it as a guard alone, and voice passes through the thread its first landed part joined. A store outage holds the publishes the hub funnel would have dropped and drains them when the store answers, relist, the behind page, corrections, older and labels all ask the hub for roots only it holds, and live egress trusts this server's own stamp in memory while a cache offer is still queued. Surfacing is noted wherever it's derived except by the test credential, bankruptcy re-marks noise from the taught view before it clears anything, and around a hidden target keeps the `has_threads` it just recounted. A Discord thread configured as its own channel still has no thread identity to class, and #3470 now says that on its own rather than folding it into the unknown-root residual. (#3470 system-raw-surfaces)

## 0.27.1 — 2026-12-25

A cold review of the raw surfaces found the shapes a warm Slack cache couldn't show, and this fixes them. A threadless Discord root joins its thread in either arrival order, layout reads the thread a NULL row names in its rows and every count, and the copy keeps a forum thread's held name, so a server with no store doesn't need one for forum channels. Both live streams end on a reset during replay and class a whole tail before deciding it, every producer classes before the hub funnel, and a thread that surfaces live resets a connection that suppressed its earlier rows. Provider pages carry what they counted, so `has_threads` and All's notice recount from the taught view beside first-sight and cached-list counts, while the channel cursor finally reads the thread id it was sent and settling shares the request's classification. Recording degrades to memory where a load still fails closed, surfacing waits while Slack hasn't learned its own account, and automatic provider marks won't move a cursor for a system thread. A reply whose root is nowhere findable still reads as ordinary, which #3470 now says plainly rather than claiming otherwise. (#3470 system-raw-surfaces)

## 0.27.0 — 2026-12-25

Hidden means one thing on the raw server surfaces now. One resolved classification per channel — the store's rows, the copy's indexed title candidates judged through the typed entry points, and surfacing re-derived from held replies — decides the feed, threads, thread detail, around, both layouts, pins, labels and live egress, so layout no longer counts an unanswered weekly root the timeline hides, a long conversation with the fixed title on its first line or under a quote classes nowhere, and a server with no store hides, shows and surfaces from the title alone. Counts and the copy's own sentences follow the rows a view carries, while unread never includes system traffic and noise returns no kind for it. Read-state guards stop dismissal, bankruptcy, own-read and the channel cursor from writing marks, with legacy marks timed out on the way out, and shown layout rows carry bit 9 with neither Done nor noise. Live keeps system traffic in the hub, the cache and the replay tails and decides at egress per subscription, labels events included, and the owner's reply — in Slack, on the page, or by voice, a partial post included — surfaces the thread for good. `system_messages_supported` stays false, because search and the agent tools don't honour the flag until #3468, and Thread naming's sweep and turn recheck come with it, as do a message summary's model context losing system neighbours and catchup dropping system dismissal marks, so Discuss isn't quite unchanged; documents and the page are. Transcript roots also leave `/messages` and `/page`, the CLI's `read_page` included, while explicit message pins and menu labels keep coming back because they aren't views. (#3470 system-raw-surfaces, part of #3453 vibe-talk-system-messages)

## 0.26.4 — 2026-12-25

Channel search and history keep vibe-talk's name on a timeout, because both answer from this server's own copy and cache state even though their paths carry a channel. Every official Discord host and API version also counts as Discord itself now, so an operator on discordapp.com or api/v9 still gets Discord's setup advice and its nonce. The provider-name guard counts its caller inventory exactly and reads joined chains, the build files and lowercase sentences. (#3471 provider-name-from-backend)

## 0.26.3 — 2026-12-25

A timeout now names vibe-talk unless the request really was one channel's read. Every timed request used to borrow the selected channel's service when the timer fired, so a slow client-config, an all-channels search or a Discuss record blamed a chat service nobody had asked — and switching channel mid-read renamed the read you'd left. Channel reads capture their channel's service from their own path as they go out, and the rest stay honest. Discord's setup steps in the probe and diagnostics also follow the backend's kind rather than its display name now, so "Discord (work)" still gets them and a bridge named Discord doesn't, each token row judges its own identity, and the guard reads whole files past their test modules, the styles and scripts, and an exact inventory of deployment-name callers. (#3471 provider-name-from-backend)

## 0.26.2 — 2026-12-25

A slow confirmation names the chat service the channel is actually on. The outbox row hard-coded "Slack is slow to confirm…" and a browser test asserted those words, so a Discord channel blamed Slack; the retry wording beside it already took the channel's service, and the confirming wording now does too. The audit behind that row found the same assumption in quieter forms, and each one now asks the backend that serves the channel: pins, upstream read marks, search walks, jump links and the write-source sentence on the page, plus the startup probe's per-channel report, channel diagnostics, unnamed channel additions, the directory refusal and citation links on the server, all of which could carry the router's list of services where one channel belonged. Where no backend is known the words stay generic instead — the summariser's banner no longer blames Slack for a model gateway's rate limit, and a channel no configured service serves gets "the chat service" rather than a guess. A guard test reads every server, page, HTML and prompt literal from here on, with an allowlist for trait and backend-specific surfaces alone, so the next hard-coded name fails where it's written. (#3471 provider-name-from-backend)

## 0.26.1 — 2026-12-25

The system-thread contract becomes the whole shape the later slices need, and still nothing visible changes. The synced toggle key exists in both settings lists while nothing reads it, so the page slice stays page-only, and `include_system` now has one spelling per surface — a bool in REST and live-stream queries, a boolean MCP argument, `--include-system` in every CLI — with #3468 named as the slice that flips the capability and no earlier slice allowed to. Layout reserves bit 9 for system rows and moves its cap to 1023, because a bit added when it's first set would make an older page refuse the whole layout answer; the contract, its samples and the generated validators are rebuilt beside it, and a label event deliberately carries no class, leaving the egress filter to look its id up. The title parser goes private behind typed root and summary entry points, since a summary title derived from a root's first line equals the fixed title exactly and would otherwise class a long conversation whole, while the spoofed-title residual is written down for what it buys rather than argued away from adoption safety. The store's merge gives a validated envelope its rank in both backends: it upgrades and corrects a wrong title, a weaker sighting touches nothing, an unknown source ranks with the title, facts that couldn't be true refuse, and a week is answered by first sighting rather than by whichever own record arrived first. No route stamps a class or honours a flag in this build, so a hand-posted weekly title still hides nothing. (#3453 vibe-talk-system-messages)

## 0.26.0 — 2026-12-25

The server gains the vocabulary for its own infrastructure threads, and nothing visible changes yet. A system class names the weekly glossary definition thread by an exact title with a real calendar date, with kind and source kept as open strings so a future kind still reads as system on an older page. The store records one row per thread in a new additive table outside the migration ladder: an own record upgrades a title sighting and corrects the facts it brings, missing facts backfill, surfacing is terminal, only own records answer for a week, a disabled store refuses, and the purge erases the table by name. The wire contract defines the whole shape at once — the stamp on threads, summaries and pins, the catchup coverage count, and a capability — with samples present and omitted and the generated page artifacts rebuilt. No route stamps a class or honours a flag in this build, so the capability stays false, every stamp stays absent, and the coverage count stays zero. A bridge, adapter or cache copy claiming a system class is scrubbed on the way in all the same, since only this server gets to decide one. Discuss, Daily, search, the agent tools, documents, the feed, layouts, live streams, read state and the page toggle still behave exactly as they did, and a hand-posted weekly title hides nothing. (#3453 vibe-talk-system-messages, with #3467–#3469 filed for the slices that follow)

## 0.25.2 — 2026-12-25

A calibration fixture stops borrowing the real README's name, so the validation graph doesn't count the module as a reader of that file. (#3461 glossary-calibration)

## 0.25.1 — 2026-12-25

Calibration keeps the claims its receipt and its closures make. A definition naming a learned spelling a reviewed entry covers — `dagrun` beside `dag-run` — now depends on the reviewed entry instead of losing the edge with the shadowed row, so a tight budget can't print the term alone by a name nothing defines. Reviewed terms the window never uses don't spend in the capped phase any more either, since filler there could evict both the hottest learned closure and, when a tiny learned hit triggered the cap, the hottest reviewed one; they backfill only the room that's left, while a big closure can still lose to smaller terms the window does use. The receipt counts a failed reply-search page and its time, names standing terms a linked learned row already settled, and says whether the summary reported unknowns at all, which keeps a malformed heading from reading as a None. Daily saves after pending and the warm-up, and learning's receipt rides the question intent's own save before the question posts, so a crash can't leave a summarised day and a standing question under no learning. Smaller wording now matches the fields: counted searches are reply pages and all-channel lookup searches rather than document searches, scans or snapshot source checks, only normalized duplicates collapse where reviewed punctuation variants still print as two, and known closure means the resolver's edges rather than semantic closure. A learned-only circle arriving whole under the unreviewed heading is stated and pinned as a decision. (#3461 glossary-calibration)

## 0.25.0 — 2026-12-25

A warm-up term now arrives with the definitions it leans on, or it doesn't arrive at all. One calibration module owns replies to a standing glossary question, warm-up assembly, and learning from a summary's unknown terms, while Daily schedules those steps and files a receipt naming the model calls and counted searches each one spent, the terms the cap or a standing question left alone, and what the warm-up kept and omitted. Summaries move in four stated ways. A learned row whose source moved stops entering the warm-up, along with any term that leans on it, so the server no longer teaches a gloss nobody can open the source for, while definitions that circle each other arrive together rather than whichever half ranking kept. Relevance counts a term as its own words rather than as a substring, case included where a term asks for it. The third of the budget once split off as text now reserves learned terms as seeds, because a closure crosses the reviewed and learned headings, and reviewed terms backfill what the reservation doesn't use instead of standing capped beside empty room. A normalized duplicate across files arrives once from the first file, prose keeps its place and counts whole before terms are selected, and a README that alone exceeds the budget is cut inside it. The pending question keeps its switch, bound, intent and key exactly, the manual Ask hasn't changed, and nothing here asks anybody anything new or repairs a summary. Page linking still serves a moved row until #3462 takes that surface. (#3461 glossary-calibration)

## 0.24.1 — 2026-12-25

A glossary definition has to survive its own clause. Hyphens stay whole through the check, so "in-memory cache" defines while "anti-frob" can't hand another term a boundary, and negation, questions and corrections governing a gloss refuse it without killing the bullet list a coding agent answers in. Daily's retrieval caps went back per term, since only model calls can pool without overrunning, and learned-store compaction syncs around its rename because it replaces the whole store. (#3452 glossary-resolver-calibration)

## 0.24.0 — 2026-12-25

Usage alone doesn't become a glossary definition any more. One resolver now owns what a term means for WTF?, Daily's unknown terms, a coding agent's reply and the understanding metric, and code checks that the part of the chosen source the model actually saw defines the term rather than merely using it, negating it, asking about it or reporting its status, with more than two thirds of the definition's distinct content words coming from that gloss; the bullet list an agent answers in still learns, hyphenated modifiers and verb terms included. A usage-only miss keeps the messages it found instead of filing a meaning a small model coined, a learned row whose source moved stops answering from cache, and Daily's terms each keep their own retrieval caps, so a slow first term can't leave a later one reading as a miss nobody searched for. The understanding series splits to v3 for the same reason, since sourced now means the source still links and grounded rates across that change wouldn't compare. Two blockers ride along: learned-glossary compaction keeps the latest row per channel and term, tombstones included, and syncs the replacement before and after the rename, where rotation used to rename the only readable file, and the terms route needs a channel this server holds before it serves learned rows, rather than serving every channel's together. Daily sequencing and warm-up selection haven't changed, though the manual Ask has in the way this slice intends: its post is the same, while its extraction now answers to the defining check instead of a model's word that a reply defined something. Old coinages stay trusted while their source links, because rows carry no evidence kind, and a moved source still reaches the warm-up and page linking until #3461 and #3462 take those surfaces. (#3452 glossary-resolver-calibration, #3465 learned-glossary-rotation)

## 0.23.1 — 2026-12-25

Summaries keep one home apiece for citations and windowing, and nothing a reader sees changes. Five handlers used to copy the same citation closure with their policies buried in it; one packet builder now takes those policies by name — whether cache-resolved cites outside the window count, whether the owner's own citations are flagged or dropped, and which footer the answer carries — while Daily keeps its wider citable set exactly as it stood. The Discuss fetch likewise takes one window request carrying scope, period, limit and fill, applies the period itself, and returns truncation with its reasons instead of a boolean the caller recomputed; Daily's chunk cap adds its reason to the fetch's answer rather than ORing a second flag. A full fetch that held messages well before the period can still read as truncated, because this extraction preserved that rule whole and pinned it with a test rather than fixing it quietly. (#3451 summary-shared-homes)

## 0.23.0 — 2026-12-25

A daily summary now records what Discuss understood, with the day it came from beside the count. Each run appends one private record holding period rows held, bodies actually shown, the raw unknown-term count where the model reported one, and grounded, dangling-by-reason, capped, ineligible and recurring views; a missing unknown heading is no data rather than a perfect day, and a channel with nothing held from its period files quiet_unproven, since cache coverage can't prove silence yet (#3458). One-click coverage stays unmeasured because the Discuss panel draws no glossary links yet. The summary itself doesn't change: the job still marks nothing read. (#3447 daily-understanding-metric)

## 0.22.9 — 2026-12-25

The reader bar belongs to the view you're looking at. An open document's Last mention and Discussion jumps used to follow you into Channel and Voice, because Documents hid them only on its own list; the control pane draws them now, on every switch, so they stand only with the document they act on. Their visible words say as much as their accessible ones did, a jump with nowhere to go looks that way before you press it, and the press explains itself in the panel that stays — a missing discussion offers the last mention instead of leaving you at a dead end. Pace doesn't need to be big like Read, so it takes the tile's narrow column on a phone and a compact button on a desk, which is what makes room for the jumps' longer word and for Stop. The hamburger keeps Expand all, Collapse all and Fold read together, too: Summaries no longer splits them, and toolbar promotion restores the menu's order whenever it moves anything, where a demoted item used to land after the empty line. (#3448 reader-bar-view-buttons)

## 0.22.8 — 2026-12-24

The build follows agent-usage to 0.3.0, whose breaking change is to its own command line rather than to anything this server calls. Quota-reset reading and the Codex app-server handshake use the same library surface as before, but a caret requirement below 1.0 stops at the next minor, so leaving the pin at 0.2.0 made the manifest unresolvable outright; the requirement and the lockfile move with the crate. (#3407 agent-usage-cli)

## 0.22.7 — 2026-12-24

A phone composer sticks to its panel's foot while composing too, which is where the farm found it a hundred pixels below a 200px half sheet. The walk was composing at that height, the Summarize bar had stepped aside, and the rule that unstacked the composer from that bar also made it static, so a solo pane pushed it out of the sheet entirely. It sticks to the foot itself now rather than above a bar that isn't there, and a roomy sheet doesn't move, because a sticky box only moves when its own place is past the foot. The solo height also comes from the sticky rows' heights rather than their positions, since a composer standing past the foot had reported the overflow itself as room and sized that pane at 195px in a 200px sheet. (#3433 clipped-stills)

## 0.22.6 — 2026-12-24

The timeline stands again in the roomy Discuss panels the base always showed it in. The farm found the room manager evicting it from scene 140's panel and the split walk's 420px cap, because the Latest pair's two-line reservation counted as a floor of its own: the panes' real floors fit both panels comfortably, and the reservation alone pushed the total past them. Where every floor fits, every pane now stands and flex shares what's left exactly as it did before the manager existed, with the reservation only breaking ties under scarcity, where it still keeps the pair's two lines while composing. The containment case also names the desk composer's sticky rule beside its phone twin, since both stick inside the panel's own scroller and escape nothing. Scenes 74 and 76 passed every frame in that farm; the status-detail and Android search reds reproduced on the base control, and 142–146 still haven't drawn on this tip. (#3433 clipped-stills)

## 0.22.5 — 2026-12-24

A Discuss panel that relaxes settles back into the layout its cap calls for. The solo height a pane took in an overflowing panel didn't clear until a second pane fit beside it, so a panel squeezed to 192px and then relaxed a little went on scrolling at a cap whose layout should fit; the mark stands only while the panel overflows around that pane now. The split browser test walks its floating caps back up besides down, checking the middle cap where the solo pane fits normally and nothing fits beside it, and the half sheet, full sheet and docked column ascend through their heights the same way. (#3433 clipped-stills)

## 0.22.4 — 2026-12-24

The one pane a 192px Discuss panel keeps is readable now, rather than standing at its header and about a pixel with the answer unreachable at any scroll position. Standing alone in a panel whose fixed rows overflow it, a pane takes the window between the sticky head and composer plus its own header, capped at its content, so the panel can scroll a full window of body into view and the caps that share a roomy panel don't apply. Observer refreshes land an animation frame later too, since a resize callback that hides a pane can shrink the panel it watches and Chromium reports that loop as a page error; the same frame coalesces the channel composer's lift while the channel scrolls. The manager counts floors by their computed sizing — the stylesheet is border-box, so a floor already carries its padding and border, and a content-box pane would be charged for both — and the browser test now says a panel keeping more than one pane fits, which is the check that would have caught miscounted accounting. A boundary drag and a block being read aloud keep their pane as the focus does, a reopened search can't lose its field's focus to a stale room mark, and a short Latest answer no longer reserves two lines it hasn't got. (#3433 clipped-stills)

## 0.22.3 — 2026-12-24

The Discuss panes can't land between gone and their header at any panel size now, which the first cut of this fix couldn't promise: it held in the photographed frames, and a panel one size over sliced first its summary and then its timeline header, because flex shrink passes through every height as a cap falls. The split measures the room instead — the panel's real cap, which the channel composer's lift can squeeze to 192px in a tall window, and every fixed row the panel is showing — then keeps the panes whose floors fit what's left, an open search first, then the Latest pair with its two lines reserved, the summary and the timeline, with a pane holding the focus before all of them. A desk composer sticks to the foot at every height for the same reason. The summary's floor is its header as measured, so the keyboard-up half sheet fits with nothing under its composer rather than overflowing by the few pixels a fixed floor cost it; with the follow-up box holding the keyboard the Latest pair keeps two whole lines, and with the channel composer holding it the Summarize bar stays and the pair gets the one line that sheet has. A late image or a font swap re-marks a pane's fades too, a pane at its header alone carries no fade over that header, and scene 143 focuses the follow-up box its expects always described. The split browser test sweeps the floating caps by the composer's lift alone, then the half sheet, full sheet and docked column across their heights. The stills still haven't been redrawn, and Chromium eliding the iPhone picker doesn't establish that iOS Safari does. (#3433 clipped-stills)

## 0.22.2 — 2026-12-24

A short Discuss panel keeps its composer whole and visible now, and a pane that ends mid-line fades that edge instead of slicing it. A floating desk panel squeezed to its 192px floor over the channel composer had held more than it fits, because its own pane floors out-specified the short-pane rules that were supposed to let them give way, so the composer sat sliced at the panel's foot or entirely below it; the short rules reach that panel now, and the composer sticks to its foot on solid ground while the rest scrolls between it and the head, exactly as a phone's already did. A phone's half sheet with the keyboard up keeps the summary's header row instead of 12px of its heading, with the timeline stepping aside whoever holds the keyboard and the summary itself stepping aside whole where a Latest pair needs the room for its two lines. The half sheet's summary floor is its header rather than 9rem, since the panes' floors together were 10px more than that sheet holds and the sticky composer was covering the timeline's last line; a floor only binds when room runs short, so an opened explanation or search now takes its room from the summary instead of pushing the panel into scroll. Each pane's fade marks say which edges really have more past them, so nothing fades at a scroll end, and only the timeline fades its top, because the other panes' sticky headers stand there. The bar's pickers elide a name that doesn't fit in every regime too: an iPhone's pack gives "lead team" well under the width it wants, and the name was running under the arrow cut mid-letter. The stills that showed all of this haven't been redrawn yet, so the issue stays open for that farm run. (#3433 clipped-stills)

## 0.22.1 — 2026-12-23

Documents and the picker's Hidden submenu now share the bar without losing each other. All stands first at either level and still includes hidden channels' documents, and a hidden channel picked from the submenu scopes the list while the channel you're reading stays put. Looking through Hidden can't quietly widen a visible scope, leaving it settles on the scope rather than the channel behind it, and another device hiding the scoped channel doesn't move the list at all; only removing that channel from the server sends Documents back to All. (#3417 docs-channel-filter, #3418 hide-channel)

## 0.22.0 — 2026-12-23

Settings can hide a channel as well as remove it, and the two couldn't be more different underneath. Removing takes a channel off the server's list, so neither search nor the command line can find it. Hiding is a synced setting about the picker alone: the channel leaves the bar picker's list on every device, and everything else keeps seeing it. While any channels are hidden, the picker ends with a Hidden entry that opens them as a submenu, where you pick one to read it; the channel you're reading is never lost at either level. The fold of channels taken off the list is called Removed channels now, since "hidden" belongs to the picker. (#3418 hide-channel)

## 0.21.2 — 2026-12-23

Changing channel in Documents no longer waits out a batch of document events: the new channel paints, and the updates that arrived while it loaded follow in one re-read. A Fetch run that counted or finished in another view also leaves the filter chips the room its button really needs when you come back. (#3417 docs-channel-filter)

## 0.21.1 — 2026-12-23

The Documents channel filter now fits with the bar in the header as well as in the dock, and a long Fetch run can't cover the filter chips. Scrolling just after changing channel no longer mixes the old channel's documents into the new list, a background refresh can't leave the new list at the old channel's place, and opening a document link doesn't use up the first visit that shows All.

## 0.21.0 — 2026-12-23

Documents now has the bar's channel selector, in the same place it stands in Channel, with an All choice at its head. The first visit shows All, which is the global list Documents always showed; after that, switching from a channel stays in that channel, and a choice in Documents moves neither the channel you're reading nor the voice call. A channel's list orders and counts its documents by that channel's own mentions, paging and full-text search stay inside it, and the type chips, Downloaded and Starred compose with it as before. On a phone Fetch moves to the right end of the filter row above the bar, since the row itself has no room for both it and the selector; a desktop keeps Fetch in the bar.

## 0.20.10 — 2026-12-23

A busy daily window keeps the chat bridge's warnings as context now, the way a quiet one already did, while placeholders still go. The daily job's own glossary question is also the one dismissal a pass may add: read state that stood before it ran doesn't move, and the owner's mark-own setting decides where that new post starts. (#3233 vibe-talk-glossary-calibration)

## 0.20.9 — 2026-12-23

Every channel id mints a glossary question key the poster accepts, however long or punctuated the id is, and an unposted intent written under the old key format is rewritten to the key its question would carry today. (#3233 vibe-talk-glossary-calibration)

## 0.20.8 — 2026-12-23

The daily glossary question's idempotency key is one the poster accepts now, so an enabled channel's question posts instead of standing as an intent that fails validation every pass. (#3233 vibe-talk-glossary-calibration)

## 0.20.7 — 2026-12-23

The generated contract carries the recorded-citation fields, a term the channel already learned isn't extracted again, and a glossary refetch only unlinks terms the standing channel no longer holds. (#3233 vibe-talk-glossary-calibration)

## 0.20.6 — 2026-12-23

Update actually propagates an incomplete citation record now, so the summary it files doesn't claim a completeness the earlier one never had. (#3233 vibe-talk-glossary-calibration)

## 0.20.5 — 2026-12-23

A channel's own glossary term wins over a legacy entry with the same name now, and the reply search knows whether its pages actually reached the question instead of passing silently when the budget ran out. (#3233 vibe-talk-glossary-calibration)

## 0.20.4 — 2026-12-23

Fresh summaries record exactly the citation addresses the server shaped, and the page stamps its glossary terms with the channel they came from. (#3233 vibe-talk-glossary-calibration)

## 0.20.3 — 2026-12-23

Model prose can't mint links any more, because Update resolves old citations from the ids the server recorded rather than addresses parsed back out of a summary. The page's glossary list asks for its channel now, and a delete tombstones the rows actually shown there. (#3233 vibe-talk-glossary-calibration)

## 0.20.2 — 2026-12-23

An unattended daily summary can't erase a reader's Discuss work, move existing read state, or invent a quiet day. Every Discuss writer re-reads its scope under a lock, glossary retrieval carries its caller's scope, a cold cache is a visible failure, and busy days chunk within a hard call bound instead of emptying message bodies. (#3233 vibe-talk-glossary-calibration)

## 0.20.1 — 2026-12-23

A daily failure can't read as a healthy job now: health says how many channels the config named and whether the state file could be read, so an unregistered channel or a malformed receipt doesn't look like a quiet success. (#3233 vibe-talk-glossary-calibration)

## 0.20.0 — 2026-12-23

Discuss, the voice agent, and the terse message and thread summaries now separate product changes from ops and infrastructure churn, so a disk, build, or gate story can't pose as progress. Naming channels in `[summaries] daily_channels` also turns on one unattended daily Discuss summary per channel, with a bounded glossary cycle for unknown terms and a separate switch before it asks the coding agent anything. The job is off until a channel is named, and the upgrade enables nothing by itself. (#3233 vibe-talk-glossary-calibration)

## 0.19.6 — 2026-12-23

Autoplay comes back out of a thread it opened. It hears the thread's unread replies as one unit, whichever way the sweep outside it runs, then returns to the root or card it left from and carries on the same way, so threads and plain messages beyond the first one aren't left behind a status line saying nothing is unread. The banner after a thread counts the list behind it, Back at a thread's first reply reaches the older unread outside it, and a thread that arrives already read — or holding only your own replies, which go read — doesn't strand the sweep inside it. (#3416 reverse-autoplay-unread)

## 0.19.5 — 2026-12-23

Autoplay opens a thread whose root is archived and reads from its first unread reply, in Main and on a card alike, so a sweep never says nothing is unread while a reply stands waiting and the banner counts the thread. Back made while the read is paused cues the previous unread held on both voices, a grouped row that's half archived still lands on screen and lights its unread half, and Back marks your own unread messages read as it skips them. (#3416 reverse-autoplay-unread)

## 0.19.4 — 2026-12-23

Backwards autoplay doesn't read archived messages any more. Back at the top of a message exits to the previous unread one and starts it at its top, so K presses land K unread messages back, and it marks nothing you heard read, because only the first paragraph was heard. Forward still goes chunk by chunk and marks a message read past its end, and a banner switch skips archived messages standing between unread ones. The mode decides what Back means however the read was started, so with autoplay off or forward it still rejoins what was heard before. (#3416 reverse-autoplay-unread)

## 0.19.3 — 2026-12-23

The Not noise rescue typechecks, and the documented limits say classed traces and split drafts plainly. (#3401 bridge-warnings-auto-read)

## 0.19.2 — 2026-12-23

Every read set and thread card agrees a bridge warning is read, so a warning-root thread folds and hides as a thread. (#3401 bridge-warnings-auto-read)

## 0.19.1 — 2026-12-23

Converted Slack warnings match the shape vibe-talk stores, warnings stay available to agents labelled read instead of disappearing like placeholders, and classed transcript traces and push snippets aren't judged as warnings. (#3401 bridge-warnings-auto-read)

## 0.19.0 — 2026-12-23

The chat bridge's own warnings count as read the moment they arrive, so Fold read folds them away and autoplay never reads one aloud in either direction. Each warning stays visible in its thread, dimmed, and "Not noise" brings one back. The server holds a built-in library of the bridge's warning families and requires the bridge's account as well as the exact shape, which is what keeps a real reply posted under a warning line, an approval request waiting for an answer, and anybody quoting a warning unread. Nothing is recorded per message, so a held-messages alarm stays read after its resolved line lands under it and an edit out of the shape brings a message back. (#3401 bridge-warnings-auto-read)

## 0.18.4 — 2026-12-23

Each pane keeps rooms of its own now, so a channel filter change that needs room for the row it places no longer spends a parked document's place in the same breath, and the other column can't evict this one's room either. A hidden room also stops counting at the shown view's foot: parking a short document won't stop the channel following its newest line through ordinary chrome changes, and room left past another view's foot won't make the view you're looking at read nearer its own. (#3400 document-bookmarks)

## 0.18.3 — 2026-12-23

A hidden document keeps the room it was parked in now, whatever another view does in the shared scroller: a channel scroll, a filter change, or an arrival following the channel's foot no longer trims or clears a floor nobody can see, so you come back to the place you left rather than a foot that moved. A search that shortens the thread list to one screen also holds its substitute card exactly, since the floor makes the correction's excess scroll reachable instead of letting it clamp. (#3400 document-bookmarks)

## 0.18.2 — 2026-12-23

The room a bookmark clear holds a block with now accounts for itself wherever it stands. A second clear on a different parent — a synced line arriving below what you're reading, say — gives back the earlier room instead of jumping the block by it, the room stays while it's still on screen and goes unseen once it isn't, and a room left in a hidden reader spends neither the documents list's scroll nor a gap over the next document you open. Thread cards get the same measured room, since their gap seam was releasing a margin the correction had already counted. (#3400 document-bookmarks)

## 0.18.1 — 2026-12-23

Clearing a bookmark before a list's first item no longer drops that item a few pixels. The item's top margin only ever collapsed through the list, so the room the reader adds to hold the item at the head was counting it a second time; the first item carries no top margin now, and a document standing still keeps its tops. (#3400 document-bookmarks)

## 0.18.0 — 2026-12-23

A document can carry a bookmark now, the channel's blue line inside the reader. The bottom bar's icon beside the hamburger puts it at the first chunk that starts on the screen, not one that started above the fold and runs through it. While a document reads, the same press stands in the strip where Auto was — Autoplay sweeps unread messages and a document read never asked it anything — and it bookmarks just before the highlighted chunk, playing or held. One line per document rides the synced per-document state beside the star, so your phone and desktop agree, and it follows its paragraph where a changed copy moved it rather than staying on whatever paragraph took its number. (#3400 document-bookmarks)

## 0.17.5 — 2026-12-23

A deliberate scroll in the frontier row restores against the painted row, so a place near the end isn't clamped by a width that only exists before the current title lands. (#3397 frontier-top-row)

## 0.17.4 — 2026-12-23

A capped jump takes its strip and chrome with it, Pause and Stop included, since the flags that held them up were the pretence of a rebuild. (#3397 frontier-top-row)

## 0.17.3 — 2026-12-23

A seek inside a wait keeps its navigator, and a read the re-ask cap refuses ends outright rather than standing painted over nothing. (#3397 frontier-top-row)

## 0.17.2 — 2026-12-23

A read that ends in a prepare or a recovery wait still clears its document, so the navigator and the light don't outlive a voice that isn't coming back. (#3397 frontier-top-row)

## 0.17.1 — 2026-12-23

A jump hasn't stopped, so the reader keeps its navigator and its block light through the rebuild instead of forgetting the whole row on every Next. (#3397 frontier-top-row)

## 0.17.0 — 2026-12-23

The document player's top row slices the section tree at the read instead of listing every section flat, so scrolling past your place no longer shows detailed subsection numbers for parts you aren't in yet. Reading 13.1.2 shows its neighbouring siblings, an ellipsis button for each hidden run, aunts and uncles such as 13.2, and then 14 whole; the top level stands entire and scrolls off either edge, and the backwards side mirrors the forwards one. Pressing 14 starts at its heading, and the row expands as the read crosses the headers below it. Only the current section carries its title now, because titles on every cell spent the strip before the neighbours got any room — the outline still carries them all. (#3397 frontier-top-row)

## 0.16.7 — 2026-12-23

Focus a press left behind stays leftovers rather than a place, which is what lets the frontier row tell your own walk through it from its own refills. (#3397 frontier-top-row)

## 0.16.6 — 2026-12-23

Stale focus and a lost drag can't freeze the frontier row, so a cancelled press leaves nothing standing to swallow the next tap. (#3397 frontier-top-row)

## 0.16.5 — 2026-12-23

The frontier row centres its section when the read crosses into it, and it keeps a place you chose yourself rather than dragging the row back on every block. (#3397 frontier-top-row)

## 0.16.4 — 2026-12-23

The document player's top row slices the section tree at the read instead of listing every section flat, so the neighbours of the section being read get the room and later parts stay whole until the read reaches them. (#3397 frontier-top-row)

## 0.16.3 — 2026-12-23

The highlighted paragraph stays with the voice in a huge document. Documents past the chat renderer's size bound weren't reaching its Markdown parser at all, so the server read blank-line runs while the reader drew every heading and list item, and the light fell hundreds of blocks behind; the server now cuts a document with the reader's own block model, so a spoken block names the drawn block it came from. A pause no longer lights segments scheduled minutes ahead either, since only the audio clock says when a segment is playing, and the lit paragraph holds its screen place through a refreshed copy, a banner or a reflow until you scroll away. (#3398 highlighted-paragraph-hold)

## 0.16.2 — 2026-12-23

A jump target no longer drifts a fraction at a time as messages load around it. Each load restored the row to the top it found, and the browser lands that write on a whole pixel, so the fractions added up while the stay-put hold, which knew where the jump had put the row, ignored anything under a whole pixel. It now holds the row within half a pixel of its landing.

## 0.16.1 — 2026-12-22

The edge-space search keeps its meaning at the surfaces around it. Picking dates, or `--since` in the search command, no longer swallows the date into an unclosed phrase or makes it an alternative after a stray OR, and the Documents reader reads a block across its inline markup, so bold inside "refused" can't invent the boundary the search rejected. Both search commands explain the rule in their help. (#3364 search-spaces)

## 0.16.0 — 2026-12-22

A space at the edge of a search asks for a word boundary on that side, so ` fused` finds "fused" without every "refused", and a trailing space drops longer words that merely start with the term. A space just inside a phrase's quotes does the same wherever the phrase stands; internal spaces, field values and plain substring matching didn't change. Loaded rows, the server's copy, full-text Documents search, highlighting and the search commands all read the one rule, where before the parser trimmed those spaces away and there was no way to ask. (#3364 search-spaces)

## 0.15.0 — 2026-12-22

Consecutive replies to one message share one bridge: a spine down the gutter with a branch into each reply, a rounded end, and one head that meets the parent where the run stands under it and leaves diagonally where it doesn't. Every row keeps its own button, so any branch still jumps to the parent and two taps still gather. A lone reply's arrow also takes the gutter it was given, its shaft well out from the box instead of leaving more than half the gutter empty. (#3363 vibe-talk-reply-bridges)

## 0.14.14 — 2026-12-22

The hold 0.14.13 put in every destination nests now, because an arrival can pass through several of them. A jump's Back to two columns showing another thread or the cards first restores the remembered side thread, and that thread used to ask for a waiting reply on the way through — docking a reply Main doesn't draw there, where the place you were actually going to put it away. Only the outermost destination asks now, in a finally, so refusals, a narrow window and a thread with nothing to draw yet each leave the reply ready, while Transcripts' close and the thread or columns after it share one scope. The right column's X takes only a reply actually open under its thread as well, where the column a waiting reply was put away from let the X clear one waiting for a different thread. (#3359 vibe-talk-mode-popup)

## 0.14.13 — 2026-12-22

The hold 0.14.12 gave the picker now lives in the destinations themselves, because the ordinary routes lost the reply the same way. With Pinned standing behind the Main-off cards, opening a thread from its card cleared the filter on the way, and that redraw put Main in sight long enough to dock a waiting reply there for the thread to put away; Escape from the list to a thread, Ctrl+S through the list's way back, and a place key whose preliminary return is itself a settled layout each did it too, while All and Main happened to draw the message and looked clean. A card in either layout, a badge or a drill-in, the list's Escape and a whole arrival — Back, Forward or a link, side thread included — keep it waiting until the place they were going to stands, and leaving a thread gives it back at once rather than on the next poll. Pinned under a transcript day captures its own rows in sight as well, so Ctrl+\\ parking Main on the left returns you to the first pinned row Main also draws, not the clamped Pinned offset. (#3359 vibe-talk-mode-popup)

## 0.14.12 — 2026-12-22

Two routes 0.14.11 still decided by accident answer the same way as the rest now. A thread chosen from the picker while Transcripts stood asked for a waiting reply among the uncovered cards first, so with Main on it docked there and opening the thread put it away for good, while Main off left it waiting; the reply now stays waiting through the whole transition — no list on the way may dock it, Main redrawn in sight as the list goes included — and the thread that drew is what asks, a sent card's Thread chip and two columns in a window too narrow to move them likewise. The tall day had the same kind of gap where the layout moved under it: Ctrl+\\ puts Main on the left, and a place taken on a thread reply in All then named a row Main doesn't draw, so closing left the day's offset standing. Opening captures the rows in sight beside the anchor now, and closing gives back the first row both lists show, or the offset you left clamped to the list standing where replies filled the screen. A fling still standing in the day doesn't queue that return behind a returning reply or a label's filter either. (#3359 vibe-talk-mode-popup)

## 0.14.11 — 2026-12-22

A tall transcript day no longer costs you your place in the channel, and a waiting reply's life answers the same way on every route. Transcripts shares one scroller with the lists it covers and captured nothing, so scrolling a day and then choosing Channel, or a Settings label, came back at the day's offset; opening now captures the left list's anchor before anything hides it, and closing restores it before a returning reply or a filter reads where you are. The reply itself was only asked for on two routes, so Escape to Main left it for a poll to revive unasked, Ctrl+1 and Ctrl+2 did the same against their own rule, and Voice or Documents decided it by whether Main channel happened to be on. Every layout that settles asks once now, explicit modes and non-columns views put a waiting reply down for good, and only an empty channel or side box the reply will really hide lets go of the keys — a reply with nowhere to go doesn't blur a box in sight, and Discuss's follow-up keeps them. Words holding the keys keep their box, while a box you already left doesn't, which is narrower than 0.14.10 promised. (#3359 vibe-talk-mode-popup)

## 0.14.10 — 2026-12-22

A waiting reply only comes back where you can see it, and a Settings label doesn't throw away your place in the channel it filters. Preferring a list in sight wasn't enough for the reply: with Main channel off the cards don't draw a lone Main message, so the layout button, a narrowed window, and closing Transcripts could each reopen it in Main behind the thread list, hiding both columns' boxes for a reply Ctrl+S couldn't reach. It waits now until a list in sight draws its message, which turning Main channel on or bringing two columns back provides. Escape from the empty box at Transcripts' foot also works in the right order, since closing the view lets go of a box with nothing in it before asking for the reply — words still holding the keys keep the box, though a box already left doesn't (0.14.11 says it exactly). The label had the opposite problem: entering a channel that was already up isn't an entry, so it acted on whatever place an earlier departure had left, scrolling a tall channel to its newest line or to that stale place and re-reading a channel whose poll never stopped. Choosing the channel whose pane already stands now just closes Transcripts, whether a label or the mode popup asked, while Voice and Documents still enter it with its read. (#3359 vibe-talk-mode-popup)

## 0.14.9 — 2026-12-22

Ctrl+S and Ctrl+Enter leave Settings and Help standing where no message box waits for them. Over Documents both chords used to close the screen and only then find nothing to write in — Ctrl+Enter changing the screen for a key it still left to the browser — and a reply among the cards Transcripts covers was the same case on the channel. The covered reply is judged by the layout closing the screen will show, so a window widened behind Settings writes in the reply coming back beside Transcripts, while one narrowed beside a day writes at Transcripts' foot: a pending reply now prefers a list in sight and reopens nowhere under a day covering the cards, and closing Transcripts asks again. A label in Settings > Labels jumps whole for its part, since it was a search opener the keys couldn't see (the glass over Transcripts is #3360's): from the Documents reader, Voice or Transcripts it brings the channel up and only then filters, where it used to open the channel's hidden bar behind the view standing; over sign-in, with no channel to jump to, it stays in Settings. The key list and Help's paragraph above it stop promising the search and the message box "from anywhere" and name where each does nothing instead, Ctrl+Enter's text-field and link exceptions, a refused search's mode-popup exception and the browser defaults the full-screen glossary keeps included. (#3359 vibe-talk-mode-popup)

## 0.14.8 — 2026-12-22

The search's guards answer for Welcome, sign-in and Documents too, not only for Settings and Help. A Go to message box left open on the way to Welcome used to go down to a Ctrl+/ that then found no main screen, and the Go to message chord closed the pace popover there for a box it didn't open; both chords now ask whether the main screen is up or waits behind a covering screen, before either closes anything. In Documents, where the stylesheet hides the channel's floating bar, Ctrl+/ no longer loses the outline to a search nobody can see and a bare / doesn't open that hidden bar, in Settings or Help over Documents either. Go to message keeps its box in Documents, since that one shows there. The mode popup is still the exception a refused chord loses, by the selector's own rule for every chord. (#3359 vibe-talk-mode-popup)

## 0.14.7 — 2026-12-22

A search chord the guards refuse no longer takes an open menu with it, apart from the mode popup itself, which the selector dismisses on any chord so no chord leaves its list standing. Ctrl+/ used to close every menu and only then check whether Settings stood over sign-in or a list was in sight, so Recently dismissed's pop-out went down on a press that searched nothing, and the action menu over Transcripts standing alone did too; the chord is still the page's either way. Main's Unread chip also follows a reply dealt with in the thread beside it now, because the pass that redraws the roots' counts decides the chip with them — marking the last unread reply Done takes the chip away, and putting it back offers it again. (#3359 vibe-talk-mode-popup)

## 0.14.6 — 2026-12-22

The search chord judges a resize behind Settings by the layout closing it will actually show. Narrowing no longer closes Settings to search Transcripts standing alone, because the right thread beside the day won't fit; widening from the covered list now searches the cards that are about to come back, rather than refusing them. Go to message and Ctrl+S also leave Settings and Help standing over sign-in, as search already did, since neither a jump nor a message box waits there. An empty right thread also can't hide Main's Unread chip any more, and its own jump won't name a draft standing in the left column. (#3359 vibe-talk-mode-popup)

## 0.14.5 — 2026-12-22

Resizing the window behind Settings or Help rebuilds the layout from the left column again, whichever column's key closes the screen. Narrowing used to put All into the hidden right column and leave Main standing, because a key under Settings knows its column now and the layout went on in it; widening from the thread list could bring back a thread you'd deselected. The Newest jumps of the lists shown are decided again on return too, so a held thread that redraws nothing still offers its way to the foot. The search chord also leaves Settings and Help standing over sign-in, where closing either screen goes back to nothing to search. (#3359 vibe-talk-mode-popup)

## 0.14.4 — 2026-12-22

A key with the focus on the body acts in the column you last used, so a right thread beside Transcripts keeps PgUp, `h`, the search chords and Escape after the focus goes, and its heading and chips claim it just as its list does. Ctrl+/ searches from Settings and Help again — over a plain thread list, and over a right thread beside a day — while still refusing cards Transcripts covers. Escape in a day goes back to the index rather than spending itself on a lit or linked card beside it, which the cards' own Escape still puts out. (#3359 vibe-talk-mode-popup)

## 0.14.3 — 2026-12-22

The keys no pane owns don't reach the channel Transcripts covers either. The left arrow used to leave a hidden thread and move its history, Escape cleared All's invisible thread selection, and the bookmark, fold steps, read mode, filters and search all acted unseen; each now asks whether the column it changes is in sight, so the right thread beside Transcripts keeps its own fold, read-mode, search and way back while the left column's bookmark and filters stay refused from either side. A live reply also can't light that right column, hand it a focus you lost in a day, or let `c` copy from it, because the pane in use is the one you last used while the view stands, and a poll no longer clears the selection under it. The channel's box stands at Transcripts' foot unless a reply is open among the covered cards, since an open reply hides both column boxes and has nowhere in sight to go. (#3359 vibe-talk-mode-popup)

## 0.14.2 — 2026-12-22

Transcripts covers what it stands over for the keys as well as the eye. Its cover of the thread list was paint alone, so PgUp, Home and End moved or selected unseen cards, `a` changed a kept choice nobody could see, and Ctrl+S either took the list down underneath the view or sent the focus to the covered box at the cards' foot, depending on Main channel; the view has the channel's box at its foot in both settings now, and closing it finds the list, its place and its focus where they were. A poll or a reopen in the right column no longer blanks that column's thread while Transcripts stands on the left, closing a day leaves the keys on the view in sight rather than the body, and a lit card nobody can see doesn't take the first Escape. (#3359 vibe-talk-mode-popup)

## 0.14.1 — 2026-12-22

Escape acts in the column holding the keys while Transcripts stands on the left, so the right column's reply, thread or empty box gets its own Back instead of closing a view the reader isn't looking at; the browser's Back has no column and still takes Transcripts from anywhere. An open transcript day is a level of its own, as each open document is, so Back, Escape and the place key find the index first. Transcripts over the thread list is painted over the cards too, where the button used to name a view the list still covered. (#3359 vibe-talk-mode-popup)

## 0.14.0 — 2026-12-22

The lower-right button opens a checked list of modes — Voice, Channel, Documents and Transcripts — instead of cycling on every press, and nothing changes until a row is chosen. Shell stands in the list disabled, since it has no backend yet, and a read-scope page doesn't see it at all. Ctrl+7 (Cmd+7 on a Mac) goes to Transcripts, Tab leaves the list choosing nothing, and Back and Escape leave Transcripts itself before anything underneath, while the other view chords and deep links land where they always did. (#3359 vibe-talk-mode-popup)

## 0.13.4 — 2026-12-21

A document's end stays where the reader put it when the chips or the read strip change the room under it. That room is new, and the keepers still treated Documents like the call transcript: the Newest chip going at the end let the browser's clamp drop every block by the chip's room, and Read pressed there lit the first block on screen before the strip's measure took the reader down to the new foot its own room had just made. Documents now hold the block being read through both changes, as a channel list holds its row, while the call transcript still follows its foot.

## 0.13.3 — 2026-12-21

Tapping a paragraph while a document read stands no longer yanks the reader a moment later. The scroll guard covered only the jump's first position report, while the rebuilt read and the next spoken piece of the same paragraph reported it again, so a paragraph cut off at the top or ending under the read strip got scrolled clear against the reader's own placement. The reader now remembers the tapped block until the read moves to another block, the document draws afresh, or a start that isn't a body tap — a navigator cell, a fresh Read — asks for its own landing.

## 0.13.2 — 2026-12-21

A document's last blocks can scroll clear of a desk's floating read strip. The reader kept no foot room for the chips or the strip, so the navigator could cover the end of a document for good and a tap meant for a paragraph landed on it instead. The document now keeps their measured room underneath, and the reading light's keep-in-view treats a block under the strip as out of view and lifts it clear.

## 0.13.1 — 2026-12-21

A bot reply keeps the exact message it answered. The bridge already proved that parent and carried it in the sink record, but ingest never read it and provider reads cannot return another poster's metadata, so long threads lost the edge. The parent now enters the reply-pointer store when the record lands, and the existing arrow jumps to it through reconciliation and restarts.

## 0.13.0 — 2026-12-21

Add a warm Codex (`codex_session`, default `gpt-5.4-mini`) summarizer backend beside `claude_session` (which now also serves Discuss), and add ordered multi-harness failover (`[[summaries.llm.backends]]`) with shared rate-limited/timeout-bounded session pooling that marks quota-exhausted backends out of rotation until their reset time (via `agent-usage`) and surfaces an all-exhausted notice in the UI.

## 0.12.1 — 2026-12-21

Surface unconfigured summarizers loudly instead of silently disabling thread summaries and Discuss: startup logs warn when `[summaries.llm]` is absent, `/healthz` reports explicit summarizer capability fields, and the UI health banner shows "Summaries are off: no model configured". Automatic thread summarization now also queues due threads from flat and main timeline views.

## 0.12.0 — 2026-12-20

Native Discord pushes new messages in configured guild channels and visible threads to the cache and app over the Discord Gateway. Configured REST polling and refresh remain available during outages.

Discord history backfill refreshes expired thread inventories and continues from the last message boundary.

## 0.11.18 — 2026-12-18

The rate-limit notice is genuinely page-level now: one surface paints it, a successful refresh clears it, five quiet minutes end the borrowing, and another provider or an offline failure never borrows it (#3331).

## 0.11.17 — 2026-12-18

One provider rate limit now paints one dated cause across columns and the thread list, instead of a plain refresh failure per view (#3331).

## 0.11.16 — 2026-12-18

The half-sheet Latest answer keeps two whole lines after Send ends composing and the Summarize bar returns (#3319).

## 0.11.15 — 2026-12-18

Autoplay marks the owner's erroneously unread messages read and skips them forwards, backwards and in its banner. Unknown actors still read, because only identity mapping can prove ownership (#3327).

## 0.11.14 — 2026-12-18

Fold read shows a dotted mixed state when some read runs are open. One tap folds them all, the toggle is two-way after that, and the hamburger menu stays open (#3326).

## 0.11.13 — 2026-12-18

A one-chunk read keeps Back and Next beside Auto and React, reverse autoplay no longer reverts through a stale redo, and the phone Auto button has room to show ↓ or ↑ (#3325).

## 0.11.12 — 2026-12-18

The Discuss question box now disables with Send while the model thinks, so text typed during the wait can't be cleared when the answer lands (#3319).

## 0.11.11 — 2026-12-18

A scroll correction deferred through a fling now clamps at the end the reader reached. It had replayed an old delta by inventing thousands of pixels of room past the rows, which also hid the next arrival's count (#3322).

## 0.11.10 — 2026-12-17

A binding word stays unmolested. The composer had expanded `@kvm` inside `!@kvm-score2` into a person link; a mention now needs whitespace before it and whitespace, a comma, a period or the end after the name (#3320).

## 0.11.9 — 2026-12-17

Discuss Send answers the press itself: it says Sending, the question stands in Latest, and a second press can't double-send while the model thinks. Follow-up entries pack from the top like normal text, with no blank before Latest (#3319).

## 0.11.8 — 2026-12-17

The iPhone keyboard fix's async gate found four misses, now fixed at source: the new viewport suite is owned, the geometry census carries the visible height, the first-share sentence keeps one phone row at 16px, and the status pill stands down while the keyboard is up (#3302).

## 0.11.7 — 2026-12-17

The iPhone keyboard no longer covers Send by the width of Safari's pan. WebKit measures rects against the visible viewport while Chrome doesn't, and the page now calibrates one visible band for the composer fit, popups, and panels instead of counting the pan twice; the call box and thread title get fits, keeper corrections wait out a fling, and phone fields keep a 16px floor (#3302).

## 0.11.6 — 2026-12-17

Two Backs and two Forwards now return the whole way, a read left part-way comes back where it stood, and the device voice has Forward too (#3239).

## 0.11.5 — 2026-12-17

Back and Forward walk one connected stream. Back lands on the previous post's last sentence even when it was archived and skipped, Forward returns where Back left, and the trail keeps what was read whether autoplay was on or not (#3239, closing #2623).

## 0.11.4 — 2026-12-17

The reader has one intent, and it exists before the audio does. A reply pauses a read that's still loading, jumping or recovering, on the press itself, so arriving audio no longer talks over the reply window; stale timers can't unpause it either. The sentence light resyncs to the speech that has arrived in both directions instead of holding a pace estimate that ran it ahead (#3238).

## 0.11.3 — 2026-12-17

An older step asks the cache in its own order. The cursor carries a timestamp while the cache orders by the id's instant, and where they disagree an unproven step handed back the same page for ever, so citations and reply views never landed. The freshness pill also keeps its dismiss control inside itself, and fake servers refresh at once because they have no quota to protect (#3235).

## 0.11.2 — 2026-12-17

A failed background refresh retries on its own short schedule again. The back-off scaled with the new hourly cadence, so one failure silenced a view for two hours here and eight on a deployment cranked to four; only a success earns the long quiet (#3235).

## 0.11.1 — 2026-12-17

A colon clause is no longer a title, so "That's the gap, honestly: neither place teaches it reliably." stays one sentence in the body instead of spilling the header; short labels and timed titles still promote. The promotion estimate counts the thread slug and labels that share the line, and a promoted heading never wraps inside itself (#3237).

## 0.11.0 — 2026-12-16

Delivery evidence survives restarts, so a quiet gap after a deploy no longer reads as push being down. The banner uses the owner's words and opens a Settings doctor naming the tail, its cursor and restarts, sink deliveries and the degraded reason, while supervision restarts a dead or silent tail from its cursor with bounded backoff (#3236).

## 0.10.5 — 2026-12-16

A text no read proved whole is withheld and named in the step's notice, as a newest page already did, instead of refusing every held row below it (#3235).

## 0.10.4 — 2026-12-16

The refresh cadence is read before the configuration moves into the state (#3235).

## 0.10.3 — 2026-12-16

An older step now serves the rows this server holds even where no coverage claim reaches them, without claiming anything is absent, and the viewed thread's older walk wins over refresh instead of queueing behind it. Pending steps stop the page asking again, notices carry a dismiss control and name vibe-talk rather than the chat service the client never called, and a build check keeps every automatic request same-origin (#3235).

## 0.10.2 — 2026-12-16

A thread entered on held rows with nothing unread leaves its landing to the read behind them, and that landing now skips anything that stood read when it was left owed. A message the read flips back therefore stays where it is instead of pulling the reader to it, while an unread the read genuinely brings still lands (#3234 vibe-talk-unread-flip-scroll).

## 0.10.1 — 2026-12-16

The counts line is shorter and the summary pane keeps a taller floor, so its first citation no longer sits behind the sticky header or below the pane. The short-refs route also joins both route inventories, and the saved coverage sentence comes off the drawn tree rather than the server's render (#3232, #3196).

## 0.10.0 — 2026-12-16

POST /api/v1/live/short-refs takes one bridge's whole short-reference document for one channel under the ingest credential, checked before the body is read and bounded at 1 MiB. Validation covers the v1 document whole, the file lands atomically for the existing reader, an unchanged heartbeat rewrites nothing, and a channel a local file already covers is refused rather than merged (#3196 chat-short-refs-push).

## 0.9.9 — 2026-12-16

The generated element ids module gains the push banner's two ids, which its commit hand-wrote into the markup without regenerating it. The async gate caught the stale module in both page suites (#3226 vibe-talk-push-delivery-banner).

## 0.9.8 — 2026-12-16

Discuss prints one line for what a summary is about, naming the unread messages summarised, the read ones that were context and any noise hidden. The briefing no longer states a count of its own, and saved summaries lose the old coverage sentence when they draw (#3232 vibe-talk-discuss-counts).

## 0.9.7 — 2026-12-16

Label chips carry the thread colour's tint and coloured border, so a label no longer reads as quieter than Pinned beside it. Pinned keeps the gold, which is its own meaning (#3231 vibe-talk-label-chip-tint).

## 0.9.6 — 2026-12-16

Shorthand links in the forms people actually send. The renderer now reads the emoji a client makes of a tag, 🧵060 and ✉️1847, and narrow bare forms such as my 063, thread 216 and reply 216, linking only where a bridge file names the number in that channel. A number that is both a message and a thread isn't guessed at, versions, dates, ranges, fractions, small counts and code stay plain, and an unknown tagged reference stays dotted rather than becoming a wrong link (#3230 vibe-talk-short-ref-forms).

## 0.9.5 — 2026-12-16

The push-down banner takes its red and its ink from the theme tokens every other danger surface uses, instead of carrying the only hard-coded colour in the page. That literal was the sole deterministic red another stack's gate found on main (#3226 vibe-talk-push-delivery-banner).

## 0.9.4 — 2026-12-16

Settings says whether push delivery is live, in one row in the Server head naming the event stream, the bridge sink and when each last delivered, or the degraded reason while either half is missing. A banner that only speaks when something breaks could not answer the question, and the service line claimed messages were checked for every two minutes even with push whole; it now says channels are also re-read on that interval, and the row is clear that a rate-limited re-read delays the refresh rather than push (#3229 vibe-talk-settings-push-status).

## 0.9.3 — 2026-12-16

Hide sits beside Glossary on the glossary popup now, as a matching rectangle in the term's row with the X after them. The popup ends at its words instead of carrying blank space and a lower-right footer, because an actions row or state line with nothing in it takes no room at all; Ask and Delete still get their row while either shows (#3228 vibe-talk-glossary-hide-button).

## 0.9.2 — 2026-12-16

A table a bridge flattened into a code block draws as a table again. The bridge sizes each column before stripping the links from its cells, so the owner's table arrived with its second column at character 540, and a folded code block wraps, which turned the padding into screens of blank lines. The renderer now recognises an unlabelled block whose lines are plainly aligned columns and writes it back as a table, so it scrolls inside its row and reads aloud by row; labelled fences, indented code, and code that only looks aligned stay code (#3227 vibe-talk-code-block-table).

## 0.9.1 — 2026-12-16

The push banner only speaks where push is expected, so a server with no ingest token stays quiet, and its refresh timer no longer breaks a page shell without timers (#3226).

## 0.9.0 — 2026-12-16

Push delivery down is now a full red banner at the top, naming which half is missing and how stale messages may be, with no way to dismiss it into silence. Degraded polling targets the channels you're watching and reads the rest every fourth pass, and refresh keeps half the rate ceiling instead of three quarters (#3226 vibe-talk-push-delivery-banner).

## 0.8.2 — 2026-12-16

A !who tree keeps every level of its hierarchy. The bridge writes its third level with a variation selector after the bullet, and the renderer wanted a space there, so everything below the second level collapsed into a paragraph (#3223 vibe-talk-who-nested-bullets).

## 0.8.1 — 2026-12-16

The Main thread box shows its whole line of the newest message, cut where the box truly ends rather than at 38 characters in code. The agent's name and a leading speaker tag don't spend that line any more, since the page already knows who is speaking; a person's name stays, and thread card titles lose the tag too (#3222 vibe-talk-thread-snippet-full-width).

## 0.8.0 — 2026-12-16

A summary link inside a thread jumps inside that thread again, with the summary standing as the index you're working from; the jump had fallen through to the root-message branch and opened All. Summaries now cite unread messages only, never a read one or your own, and a heading's prose runs one to five sentences instead of one sentence a link. The page doesn't take that on trust: a link whose target is read shows crossed out wherever it stands, and a link to your own message shows crossed out in red (#3225 vibe-talk-discuss-summary-links).

## 0.7.1 — 2026-12-16

The composer keeper prices its whole move before it writes, so a row change while you type can't move the list and then move it back within the same frame. The rest of this release is the browser walks learning the wider rows of 0.7.0: a classified test cast, fixtures that count rows rather than pixels, and tolerances that say what the browser's own scroll quantization allows (#3224 vibe-talk-full-width-gate-fallout).

## 0.7.0 — 2026-12-16

Only your own messages show narrower on a phone now, plus a bot you deliberately call another bot, because those should stand out. The coding agent, a person, and a bot nobody has classified all run edge to edge in All, in Main, and in a thread, with the thread strip's colour on the edge itself, and the inner room is tighter as well: All's left lane follows the strip's bar rather than its whole touch box, so a threaded agent message at iPhone 16 width went from about 40 to about 48 characters a line. A person's name wears a pill that says they are one, since width no longer sets them apart from the agent. An unclassified bot — the case that caused this, a Slack agent presented as classified "other" — carries a warning banner at the top of its message, and tapping it opens Settings straight to Who is who for that account, where the picker says unclassified instead of showing a bucket nobody chose. A desk keeps its reading column, with a person inset as before and an unclassified bot in the agent's frame (#3221 vibe-talk-full-width-messages).

## 0.6.0 — 2026-12-15

Autoplay is a three-way toggle now — off, forward (Auto ↓), and reverse (Auto ↑), which reads the unread above you newest first while each message still plays forwards from its top. When a sweep runs out with unread still standing the other way, a banner at the foot of the list offers the turn in one click, so you can sweep through a few recent messages and switch backwards without stopping; the oldest end offers its mirror (#3220).

## 0.5.12 — 2026-12-15

Fix-forward from the async gate (#3219, provisional): the viewed thread keeps its own priority with one try while Slack limits, an All refresh reads eight costly threads again, and fatal_error stays a dead continuation rather than a transient send.

## 0.5.11 — 2026-12-15

The thread on screen refreshes ahead of All refresh in Slack's shared budget, so other open channels can't starve it at a learned ceiling, and a refresh that couldn't run now says the messages are as of a stated time because Slack rate-limited (#3219, provisional).

## 0.5.10 — 2026-12-15

An archived message stays archived when a delayed message or another view's page lands (#3216), activating search and typing no longer run the full search inside the keystroke on an ordinary resident list (#3217), and a Slack `internal_error` is a transient, uncertain send checked upstream before any retry rather than a refusal (#3218).

## 0.5.9 — 2026-12-14

A rate-limited or failing channel no longer silences the live poller: each channel waits only for its own due instant (a rate limit's `Retry-After` plus a second, not the interval doubled), healthy channels and their hints keep the cadence, refresh cannot take the last quarter of a method's call ceiling from live work, and the first offer of a recent message logs its delivery lag (#3215).

## 0.5.8 — 2026-12-14

The quote chip's touch still pauses a playing read (#3213).

## 0.5.7 — 2026-12-14

Unit test for deleting a draft from the drafts menu and store (#3214).

## 0.5.6 — 2026-12-14

Test inventories for the quote chip's touch listener and drafts trash.

## 0.5.5 — 2026-12-14

Each row of the prior-drafts menu has a trashcan (and Delete on a focused row) that deletes that draft in place (#3214).

## 0.5.4 — 2026-12-14

The Quoted reply chip acts on a finger's way down, so Android Chrome collapsing the selection and sending no click cannot eat the tap (#3213).

## 0.5.3 — 2026-12-13

The screenshot harness proves its browser by launching and closing it headless, so a headless-shell-only Playwright install runs instead of being refused for the missing full Chromium.

## 0.5.2 — 2026-12-13

WTF candidate terms: clean and partial selections trim deterministically where they stand; only neighbouring-word, sentence or clumsy-edge selections ask the model (#3211).

## 0.5.1 — 2026-12-13

About's commit/date/uptime stands below the server line, which keeps its one-line height on a phone.

## 0.5.0 — 2026-12-13

GitHub document fetches can use separate token files for each repository owner
and an allowlist of repositories. Scoped reads use GET requests to GitHub's
API without following redirects.

## 0.4.0 — 2026-12-13

What you get: five days of features since 0.3.0, caught up in one minor
(#3212). From here the rule above is kept per land: a user-visible change
bumps the version and adds its entry here in the same commit; a focused
check that a vibe-talk land touched this file belongs in the land tool,
proposed to the repository policy, not invented in one tool's tests.

**Settings and lists.** Appearance is a top-level Settings section, its
Preview a sidebar that reflows the columns instead of overlaying them;
channel lists are alphabetical in the selector and Cmd-K; Settings shows
the version, commit, build date and server uptime (#3208, #3212). The
trouble banner is one dismissible line, glossary terms can be
case-sensitive or hidden, and paste links are marked for the reader.

**Reading and search.** Documents and Discuss answer from the server's
copy at once with fetches behind; older threads pend honestly and an
empty older step retries by itself; Links keeps whole messages with a
kind menu; mentionable people come from the cache; the channel directory
answers kept or pending. Search typing and archive/fold place-keeping
are several times faster on long lists (#1976).

**Voice.** Dropped calls reconnect and say what was restored; tool
results are journalled and restored in the recap; read-aloud lights the
sentence by the speech alone; huge messages start at the top; the reader
reply indicator is a mic toggle.

**Summaries and providers.** Summaries can run through an isolated Muse
harness process; credential fingerprints keep dated answers honest
across restarts; shared files fetch once per key; MCP read tools are
capped at 32 KiB.

Upgrading: replace the binary and restart; no configuration change.

## 0.3.0 — 2026-12-08

What you get: the server always keeps its own copy of the messages it reads
and always answers from it, for every token, and full history is gathered by
default. There is no pass-through mode left to select.

The decoupling set — #2845, #2846 (deleting the mode), #2848 — and full
history by default.

**The saved-messages copy is always on** (#2846 delete-the-mode). The
`[message_cache] enabled` and `serve` settings are removed. Every read the
copy can answer is answered from it at once, whatever token asks; the check
against the chat service happens behind the answer, under the server's own
maintenance grant and its usual schedule and budgets, so read traffic cannot
make the server fetch more often or fetch beyond the channels a token may
read. Settings › Saved messages on this server loses its switch: Erase
saved messages empties the copy and saving carries on in an empty one, and
Try again appears only while something is troubled. On the wire,
`PUT /api/v1/message-cache {enabled:false}` now means erase and
`{enabled:true}` means try again; the status no longer carries `enabled`
or `serve`, and gains `ephemeral` and `erase_pending`. The page ships in
the binary, so page and server move together. The old refusals
`message_cache_not_enabled` and the `config_disabled` / `switched_off`
status reasons are retired; an erase the server cannot record answers 500
`message_cache_erase_unsaved`.

**Trouble degrades, it does not switch off.** If the copy's file cannot be
opened, the server keeps the copy in memory only — Settings says so, and
the copy is forgotten when the server restarts. The one exception is a
file another copy of the server already holds: this copy then keeps no
saved messages and reads everything live, rather than keeping a second,
diverging copy. An erase that cannot finish at once is recorded and
finished at the next start or the next Try again, before anything is
served from the file; the status says an erase is still waiting. If the
server cannot write the record beside its store, Settings says to erase
again before restarting, because an unrecorded erase does not survive a
restart. An explicit `message_cache.path` with no `storage.path` now
opens the file cache (it was refused); its record lives beside the cache
file, and changing the path carries a waiting erase with it.

**Upgrading.** Replace the binary and restart; the cache migrates itself.
An old configuration with `enabled = false` refuses to start, naming the
setting: delete the line (saving is always on now), or use Erase saved
messages when you want the copy gone. `serve` and `enabled = true` are
accepted with one warning each and ignored; no `[message_cache]` table
means the defaults. A deployment that had saving switched off under the
old switch serves from its copy again after the upgrade: the old off
marker is honoured once, as an erase, at the first start, and then
cleared, so the copy refills from empty. Full history is the default
walk: at the measured cost of about 43.8 MB per 10,000 messages, the
256 MB ceiling holds roughly 58,000 messages with the oldest trimmed
past it, and the walk reads at the usual paced background budgets. To
keep only recent days instead, set `backfill = "recent"` (or `"off"`
for no older-history walks; reads, the poller and re-listing still keep
the copy current) and keep `max_days` at the retention you want.

## 0.2.0 — 2026-12-08

What you get: search that covers the whole history honestly, a Discuss panel
that remembers, documents you can read in the app, more voices for read-aloud,
thread cards that say which agent a thread is pinned to, a go-to-message box,
and a version number you can check in Settings.

Upgrading from 0.1.0: replace the binary and restart. The message cache
migrates itself on first start, and your settings carry over.

**Reading channels and threads.** Thread cards keep their root's formatting
and carry their summary with the page (#528 thread-card-markdown-and-cap); a
reply to a plain message shows in its new thread at once, in every view (#466
reply-promotes-thread); packing a card leaves it exactly where it sits while
the cards below slide into the gap (#459 pack-keeps-card-still, #460
pack-gap-slide); a jump target — a bookmark, a link, a back-link — stays put
while rows load around it (#2617 vibe-talk-jump-target-stays-put). Typed
hashtags become labels you can filter by, from card chips, search and Settings
(#1825 vibe-talk-hashtag-labels, #1853 vibe-talk-labels-dropdown-pinned-builtin,
#2279 vibe-talk-post-facto-labels). Thread cards now say which agent a thread
is pinned to, struck through when a newer thread took the pin (#2812
vibe-talk-thread-card-bound-agent). A thread selected in All says so in a
floating mark naming it, whose × lets go (#2920
vibe-talk-thread-selected-mark). How much history loads is a per-device
choice — Lazy, Balanced or Eager (#2862). Quote-replying a post low on the
screen keeps the post whole above the reply box, which shrinks to the room
below it (#2119 vibe-talk-quote-reply-dock-keeps-post-visible). A page left
open across a deploy says it is running an older build and offers a reload,
instead of quietly showing the old interface (#529 page-build-stale-notice).

**Search and catching up.** Search runs on the server over the folded text of
the whole cached history, follows the view you are in, and says plainly what
was searched, where, and how far back, with no gaps (#603, #604, #605, #606,
#607 and #608 server-side-search; #578 search-status-clarity). "Search further
back" deepens the crawl for the channel you are searching (#608). The same
history is searchable from the command line (#1338 vibe-talk-search-cli), and
page links can name a view and one message (#462 webapp-deep-links). A
go-to-message box (Ctrl+Cmd+M, or the button in the open search bar) takes a
message number or link — including the mangled shapes agents produce — and
lands on that message, with Back returning to where you were (#2927
goto-message).

**Voice.** Read-aloud gained voices: a Wit.ai voice (#552 wit-tts-provider), a
local CPU voice (#561 local-tts-provider), and an ordered fallback chain so
one provider failing mid-message hands the next block to the next voice (#563
read-aloud-fallback-chain). A read that fails now stops and says why instead
of reading on in silence (#548 cloud-read-failures), and a lost read prepares
again and goes on (#487 read-aloud-recovery). A resumed call gets its recap on
the deployment's own bridge (#512 voice-recap-private-stack), and the voice
agent sends to a chat or coding agent only on an explicit ask (#511
voice-explicit-send-only).

**Summaries and Discuss.** Discuss is a panel you can resize, whose record is
saved on the server — reopening never re-summarizes — with grouped catch-up
summaries and linked citations (#1344 discuss-panel-resize, #1345
discuss-transcript-persist, #1350 discuss-summary-structure). Terms the
catch-up cannot explain are counted and can be looked up (#1351
discuss-unknown-terms-metric, #2189 vibe-talk-wtf-lookup-miss-diagnosis).
Summary cards wait for a thread's third message (#484
summary-card-threshold), and when summarising is degraded the page says so at
once and clears the warning when it recovers, without a re-read (#2722
vibe-talk-summaries-health-live-push) — the banner coming and going no longer
moves what you are reading (#2831 vibe-talk-summarizer-health-banner-jump).

**Documents.** Documents linked in chat get their own view and reader: an
index of what agents linked, fetched on demand, readable in the app with its
own toolbar, reactions and jumps into the discussion (#544
documents-view-design, #628 documents-index-server, #2266
vibe-talk-doc-reader-navigator-campaign, #2006 vibe-talk-documents-react, #2242
vibe-talk-documents-reader-toolbar). Private documents load with the
deployment's own login helper, and a failed fetch says what failed in the
app's own words (#1980 vibe-talk-docs-private-github-load, #2634
vibe-talk-docs-github-fetch-502).

**Providers, cache and sync.** What the page, the server and the chat service
each replicate — and how copies merge — is modelled and enforced, so a late
copy of an older version never replaces a newer one (#454 replication-model,
#465 replication-c6-op-key-marker, #473 replication-c7-server-versions). Page
reads answer from the server's message cache with the chat service behind the
answer (#622 cache-first-reads), Slack's live tail is ingested directly (#452
slack-live-ingest), and settings outside Screen and keys live on the server
and follow you to every device (#457 settings-server-side). A send the chat
service refuses says why and is never called unconfirmed (#444
send-refusal-reason), and a slow send that only looks failed is not posted
twice on Retry (#448 send-dedupe). A send the server accepted whose
confirmation is lost now asks again on its own instead of stopping, and
waiting sends count down to their next try (#2869
vibe-talk-sends-not-stuck-offline).

**Settings and appearance.** Settings gained an Appearance choice — Light,
Dark, System (#1845 vibe-talk-appearance-setting) — and a denser layout with
the channel selector in the header (#1815
vibe-talk-settings-density-and-channel-header). "Mark read on reply" and its
quoted-reply guards are settings you can see and change (#1537
mark-read-on-reply-settings). Per-channel history mode and crawl progress
live in Settings (#602 history-settings-and-limits).

**Setup and operations.** First run is guided: clear setup routes, a pairing
guide, a Welcome that explains the app, and Channel as the default view (#1780
vibe-talk-setup-routes-and-pairing-ux, #1781
vibe-talk-first-run-welcome-channel-default). `vibe-talk doctor` checks the
configuration before the first start and names each problem with its fix.
The health endpoint alerts when a route fails outright (#1848
vibe-talk-route-health-alert), and when the server posts as an account that
is not yours, the page and the health output name that account instead of
showing a raw refusal (#2723 vibe-talk-summaries-agent-cert-named).

## 0.1.0 — 2026-10-23

What you get: the first versioned build — the deployed baseline, tagged as
0.1.0 so later versions have something to be newer than (#456 vibe-talk-0-1-0).
