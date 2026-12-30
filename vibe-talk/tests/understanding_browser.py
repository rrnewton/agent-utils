#!/usr/bin/env python3
"""The glossary names what Daily didn't understand, behind the sign-in (`#3457`).

`#3457 understanding-metric-report`, against the REAL server (the release
binary, `--fake-discord` as its only fake beside a loopback model stub
nothing here calls, a throwaway store and message cache in
`browser_scratch`). The walk writes understanding records into the state
before the server starts — a busy truncated merge a Vertex summary
and two fallbacks shared, with a dangling term that missed the warm-up
beside a reviewed one that reached it and still failed, a capped day,
a quiet-unproven day that only extracted a pending reply, an
unattributed record an older build wrote, another channel's run and
one from last month — because a fake API handing the page its own rows
would let the page pass on names nobody serves.

The server's own answers come first: the drill-down names this channel's
runs newest first and neither the other channel's words nor last
month's, the read token gets a refusal rather than the words, and a
window past the bound refuses instead of clamping. Then the page, where
the ledger stands folded above the glossary — the reader opened a
glossary, often at a term — and one press opens runs whose terms read
as text, with a capped day saying it has no rate.

`--screenshots DIR` is the ungated evidence instead of the walk: phone
and desktop, light and dark, the ledger folded, opened at its mixed
merge and scrolled to its unattributed tail — twelve stills, because
four runs don't fit a phone and an opened frame alone pictured the
mixed label while the older run stood below the fold. Every state is
asserted in the viewport before its shutter, plus BUILD.txt in the
reader-bar walk's format. The daily page's own section is markdown the
shared fixture checks (`cross/understanding_report/section.md`), so no
still pretends to be that page.

Condition waits only, with `browser_waits.hot_host_timeouts` on every
context; the hang backstop reports a hang and budgets nothing.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import threading
import time
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import browser_scratch
import browser_waits
from documents_browser import READ_TOKEN, ROOT, WRITE_TOKEN, call, check, free_port
from glossary_grounding_browser import ModelStub, check_clean, new_page, until, write_build_stamp

if TYPE_CHECKING:
    from playwright.sync_api import Browser, Page

CHANNEL = "100000000000000303"
DAY = 24 * 60 * 60_000
EXTRACTOR = "shown-glossary-terms-plus-reported-unknowns/v20"

Json = dict[str, object]


def winner(backend: str, model: str, dialect: str | None = None) -> Json:
    held: Json = {"backend": backend, "model": model}
    if dialect is not None:
        held["dialect"] = dialect
    return held


VERTEX = winner("messages_api", "claude-sonnet-small-2026", "vertex")
ANTHROPIC = winner("messages_api", "claude-sonnet-small-2026", "anthropic")
GEMINI = winner("gemini_api", "gemini-fallback-flash")
MUSE = winner("muse_exec", "muse-watermelon-preview")


def record(now: int, *, channel: str = CHANNEL, end: int, outcome: str = "summarised",
           truncated: bool = False, capped: bool = False, source: str = "summary",
           shown: int = 4, candidates: list[Json] | None = None,
           attribution: Json | None = None, version: int = 9,
           extractor: str = EXTRACTOR) -> Json:
    """One understanding record as Daily files it, counts consistent enough to read.

    Attribution defaults to one Anthropic provider, and `attribution={}`
    plus an older version is how the caller writes a record that
    predates it — the key comes off below, since that build never
    wrote one (#3457).
    """
    terms = candidates or []
    summarised = outcome == "summarised"
    held = {
        "v": version, "extractor": extractor, "channel": channel,
        "period": [end - DAY, end], "outcome": outcome,
        "model": "claude-sonnet-small-2026" if summarised else "",
        "attribution": (attribution if attribution is not None else
                        {"summary": ANTHROPIC, "lookups": [ANTHROPIC]}
                        if summarised else {}),
        "prompt_fingerprint": 111 if summarised else 0, "warmup_fingerprint": 7,
        "coverage": {"scope": "main", "main_covers_period": True, "main_head_ms": end,
                     "main_head_listed_ms": end, "main_head_settled": True},
        "truncated": truncated, "gap_ms": 0, "chunks": 4 if truncated else 1,
        "unknowns_source": source if summarised else "",
        "unknowns_reported": summarised, "unknowns_listed": 90 if capped else len(terms),
        "unknowns_capped": capped, "summary_pass": "draft" if summarised else "none",
        "daily_max_messages": 400,
        "unanswered_definition_requests": {"batches": 1, "terms": 2, "terms_not_posted": 0},
        "denominators": {
            "period_messages_held": 500 if truncated else shown, "noise_hidden": 0,
            "system_hidden": 0, "shown_messages": shown, "shown_unread": shown,
            "shown_settled": 0, "shown_configured_owner": 0, "shown_bodies_cut": 0,
            "period_words_held": 9000 if truncated else 40, "shown_words": 31,
            "candidates": len(terms), "candidate_occurrences": 6, "summary_words": 11,
            "summary_terms": 3, "defined_candidates_seen": 1},
        "views": {
            "unknown_terms": len(terms), "grounded": 0, "grounded_reviewed": 0,
            "grounded_learned": 0, "reported_unknown_defined": 1,
            "dangling": {"no_definition": 1}, "capped": 1, "ineligible": 0,
            "unmeasured_candidates": 0, "glossary_cap": 8, "glossary_budget_remaining": 8,
            "newly_learned": 0, "learned_from_pending": 0,
            "recurring": {"terms": 1, "occurrences": 1, "not_in_warmup": 0,
                          "in_warmup_still_unknown": 1, "redefined_or_ambiguous": None},
            "summary_terms_with_sourced_definition": 2, "cited_messages": 2,
            "citations_attempted": 4 if summarised else None,
            "cited_shown_unread_messages": 2 if summarised else None},
        "rates": {key: None for key in (
            "unknown_per_100_shown_messages", "unknown_per_10000_shown_words",
            "grounded_of_candidates", "dangling_of_candidates", "recurring_of_defined_seen",
            "sourced_of_summary_terms", "reviewed_of_grounded",
            "cited_shown_unread_of_shown_unread", "citations_standing_of_attempted")},
        "not_measured": ["panel_links"], "candidates": terms,
    }
    if version < 8:
        del held["attribution"]
    return held


def term(name: str, status: str, *, reason: str | None = None, origin: str | None = None,
         in_warmup: bool | None = None, occurrences: int = 1) -> Json:
    return {"term": name, "occurrences": occurrences, "unknown": True, "origin": origin,
            "status": status, "reason": reason, "glossary_outcome": None,
            "in_warmup": in_warmup}


class Server:
    """One throwaway real server, understanding records seeded before it starts."""

    def __init__(self, work: Path, binary: Path) -> None:
        self.model = ThreadingHTTPServer(("127.0.0.1", free_port()), ModelStub)
        threading.Thread(target=self.model.serve_forever, daemon=True).start()
        port = free_port()
        self.base = f"http://127.0.0.1:{port}"
        self.now = int(time.time() * 1000)
        now = self.now
        (work / "model-key").write_text("understanding-stub-key\n")
        (work / "glossary.md").write_text(
            "# Synthetic glossary\n\n"
            "- **gate**: the validation run a change passes before it lands\n"
            "- **quiesce**: waiting for in-flight work to drain before a restart\n"
            "- **moonbase**: the crew that runs the nightly sweep\n")
        held = work / "understanding"
        held.mkdir()
        records = [
            # A truncated merge really has chunk calls, and this
            # one's fallbacks make the longest label a reader meets:
            # the stills have to show it wrapping on a phone (#3457).
            record(now, end=now - 60_000, truncated=True, source="merge", shown=400,
                   attribution={"summary": VERTEX,
                                "chunks": [VERTEX, VERTEX, GEMINI, GEMINI],
                                "lookups": [MUSE], "pending": [GEMINI]},
                   candidates=[
                       term("wave three", "dangling", reason="no_definition",
                            in_warmup=False, occurrences=4),
                       term("quiesce", "reported_unknown_defined", origin="reviewed",
                            in_warmup=True),
                       term("assembly lane", "capped", in_warmup=False, occurrences=2),
                   ]),
            record(now, end=now - DAY, capped=True, candidates=[
                term("splice", "dangling", reason="usage_only", in_warmup=False)]),
            record(now, end=now - 2 * DAY, outcome="quiet_unproven", shown=0,
                   attribution={"pending": [GEMINI]}),
            # An older build's record whole: shape 7, its extractor,
            # the configured model and no attribution key at all.
            record(now, end=now - 3 * DAY, version=7,
                   extractor="shown-glossary-terms-plus-reported-unknowns/v11",
                   candidates=[term("older term", "dangling",
                                    reason="no_definition")]),
            record(now, channel="another-channel", end=now - 60_000, candidates=[
                term("secret other term", "dangling", reason="no_definition")]),
            record(now, end=now - 30 * DAY, candidates=[
                term("ancient term", "dangling", reason="no_definition")]),
        ]
        (held / "records.jsonl").write_text(
            "".join(json.dumps(one) + "\n" for one in records) + "{torn\n")
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "understanding-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            '[summaries]\n'
            f'catchup_warmup_files = ["{work}/glossary.md"]\n'
            '[summaries.llm]\ndialect = "anthropic"\n'
            f'base_url = "http://127.0.0.1:{self.model.server_address[1]}"\n'
            f'api_key_file = "{work}/model-key"\n')
        self.log = work / "server.log"
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log.open("wb"), stderr=subprocess.STDOUT)
        browser_waits.wait_for_server(
            self.process, lambda: call(self.base, "GET", "/healthz", READ_TOKEN), self.log)
        answer = call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/fake-seed", WRITE_TOKEN,
                      {"author": "ada",
                       "text": "The gate passed once the moonbase sweep finished, "
                               "and quiesce held the restart open.",
                       "at_ms": now - 10 * 60_000})
        self.message_id = str(answer["id"])
        for query in ("view=main&limit=50", "view=flat&limit=50"):
            self.timeline(query)

    def timeline(self, query: str) -> Json:
        deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
        while True:
            page = call(self.base, "GET",
                        f"/api/v1/channels/{CHANNEL}/timeline?{query}", WRITE_TOKEN)
            pending = bool(page.get("older_pending")) or (
                bool(page.get("refresh_failed")) and not page.get("messages"))
            if not pending or time.monotonic() >= deadline:
                return page
            time.sleep(0.05)

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)
        self.model.shutdown()


def status_of(server: Server, token: str | None, query: str) -> int:
    request = urllib.request.Request(
        f"{server.base}/api/v1/channels/{CHANNEL}/glossary/understanding{query}")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(
                request, timeout=browser_waits.HANG_BACKSTOP_MS / 1000) as answer:
            return int(answer.status)
    except urllib.error.HTTPError as why:
        return int(why.code)


def check_server(server: Server) -> None:
    answer = call(server.base, "GET",
                  f"/api/v1/channels/{CHANNEL}/glossary/understanding?days=7", WRITE_TOKEN)
    runs = cast(list[Json], answer.get("runs") or [])
    check(len(runs) == 4 and answer.get("torn_lines") == 1,
          f"the drill-down doesn't hold this channel's four runs: {answer}")
    words = json.dumps(answer)
    check("secret other term" not in words and "ancient term" not in words,
          f"another channel's words, or last month's, reached this channel: {words}")
    check(runs[0]["truncated"] is True and runs[0]["unknowns_source"] == "merge"
          and runs[1]["measurement"] == "capped"
          and runs[2]["outcome"] == "quiet_unproven",
          f"the runs don't read newest first in their own shapes: {runs}")
    # Who actually answered, role by role on the record (#3457):
    # Vertex isn't Anthropic, a quiet run names pending extraction
    # rather than a bare provider, and the older record stays
    # unattributed beside the configured name.
    check([one["attribution"] for one in runs] == [
        "summary messages_api (vertex)/claude-sonnet-small-2026 · "
        "chunks gemini_api/gemini-fallback-flash, "
        "messages_api (vertex)/claude-sonnet-small-2026 · "
        "lookups muse_exec/muse-watermelon-preview · "
        "pending gemini_api/gemini-fallback-flash",
        "messages_api (anthropic)/claude-sonnet-small-2026",
        "pending gemini_api/gemini-fallback-flash",
        "unattributed (configured claude-sonnet-small-2026)"],
        f"attribution doesn't name who answered: {runs}")
    terms = {str(one["term"]): one for one in cast(list[Json], runs[0]["terms"])}
    check(terms["wave three"]["in_warmup"] is False
          and terms["quiesce"]["in_warmup"] is True
          and terms["quiesce"]["origin"] == "reviewed",
          f"the warm-up doesn't tell the recurring terms apart: {terms}")
    check(status_of(server, READ_TOKEN, "?days=7") == 403,
          "the read token got the channel's unknown words")
    check(status_of(server, None, "?days=7") == 401, "nobody signed in and still read them")
    check(status_of(server, WRITE_TOKEN, "?days=90") == 400,
          "a window past the bound clamped instead of refusing")
    print("server: this channel's four runs newest first, neither another channel's "
          "words nor last month's, the read token refused and a long window refused")


def open_panel(page: Page, server: Server, scheme: str, where: str) -> None:
    page.goto(f"{server.base}/?c={CHANNEL}&v=main", wait_until="load")
    until(page,
          f"() => document.querySelector('#discord-log > li[data-id={json.dumps(server.message_id)}]')"
          f" && document.documentElement.getAttribute('data-theme') === {json.dumps(scheme)}",
          f"{where}: the seeded channel didn't open in {scheme}")
    page.click("#channel-compose-text")
    until(page, "() => document.querySelectorAll('#discord-log .glossary-term').length >= 1",
          f"{where}: the glossary terms never linked")
    page.locator("#discord-log .glossary-term").first.click()
    until(page, "() => !document.getElementById('glossary-popover').hidden",
          f"{where}: the popover didn't open")
    page.click("#glossary-popover-open")
    until(page,
          "() => !document.getElementById('glossary-panel').hidden"
          " && document.querySelectorAll('.glossary-understanding-run').length === 4",
          f"{where}: the drill-down never arrived in the glossary")


def ledger(page: Page) -> Json:
    return cast(Json, page.evaluate("""() => {
      const box = document.querySelector('.glossary-understanding');
      const r = box.getBoundingClientRect();
      return {open: box.open, words: box.innerText, text: box.textContent,
        runs: [...box.querySelectorAll('.glossary-understanding-run')].map((one) => ({
          day: one.getAttribute('data-day'), outcome: one.getAttribute('data-outcome'),
          visible: one.checkVisibility(), words: one.innerText})),
        entries: document.querySelectorAll('#glossary-panel-list > ul .glossary-entry').length,
        left: r.left, right: r.right, width: window.innerWidth};
    }"""))


def check_states(page: Page, where: str, shots: Path | None, label: str) -> list[str]:
    names: list[str] = []

    def shot(state: str) -> None:
        if shots is not None:
            name = f"understanding-{label}-{state}.png"
            page.screenshot(path=str(shots / name))
            names.append(name)

    held = ledger(page)
    check(held["open"] is False,
          f"{where}: a week of runs pushed the glossary off the screen by default")
    check("What Daily didn't understand" in str(held["words"])
          and cast(int, held["entries"]) >= 3,
          f"{where}: the folded ledger or the glossary under it went missing: {held}")
    shot("folded")
    page.click(".glossary-understanding-summary")
    until(page, "() => document.querySelector('.glossary-understanding').open"
                " && [...document.querySelectorAll('.glossary-understanding-run')]"
                ".every((one) => one.checkVisibility())",
          f"{where}: one press didn't open the ledger whole")
    held = ledger(page)
    words = str(held["words"])
    for wanted in ("Summarised, truncated, unknowns reported (merge)",
                   "400 shown messages", "wave three",
                   "not grounded · no definition · 4 shown occurrences · missed the warm-up",
                   "defined, but the model still reported it unknown",
                   "reached the warm-up", "unknown list capped, no rate",
                   "Quiet, unproven", "pending gemini_api/gemini-fallback-flash",
                   "No summary stood, so this run judged no terms",
                   "messages_api (vertex)/claude-sonnet-small-2026",
                   "messages_api (anthropic)/claude-sonnet-small-2026",
                   "unattributed (configured claude-sonnet-small-2026)", "older term",
                   "1 record lines didn't parse"):
        check(wanted in words, f"{where}: the ledger doesn't say {wanted!r}: {words}")
    check("secret other term" not in words and "ancient term" not in words,
          f"{where}: the ledger carried words the server never sent it")
    check(cast(float, held["left"]) >= 0
          and cast(float, held["right"]) <= cast(float, held["width"]) + 1,
          f"{where}: the ledger isn't whole in the frame: {held}")

    def pictured(words: str, what: str) -> None:
        # In the viewport, not merely in the ledger (#3457 stills):
        # innerText carries every run however far below the fold it
        # stands, which is how an opened frame can pass its words
        # while picturing none of the older run.
        seen = page.evaluate("""(words) => {
          const run = [...document.querySelectorAll('.glossary-understanding-run')]
            .find((one) => one.innerText.includes(words));
          if (!run) return null;
          const head = (run.firstElementChild ?? run).getBoundingClientRect();
          const note = (run.children[1] ?? run).getBoundingClientRect();
          return {top: head.top, bottom: note.bottom, height: window.innerHeight};
        }""", words)
        check(seen is not None and cast(float, seen["top"]) >= 0
              and cast(float, seen["bottom"]) <= cast(float, seen["height"]) + 1,
              f"{where}: {what} isn't in the frame: {seen}")

    pictured("summary messages_api (vertex)", "the mixed merge's label")
    shot("opened")
    page.evaluate("""() => {
      const runs = [...document.querySelectorAll('.glossary-understanding-run')];
      runs[runs.length - 1].scrollIntoView({block: 'center'});
    }""")
    pictured("unattributed (configured", "the unattributed older run")
    pictured("Quiet, unproven", "the pending-only quiet run")
    shot("opened-tail")
    return names


def walk(browser: Browser, server: Server) -> None:
    corners: list[tuple[str, int, int, bool, Literal["light", "dark"]]] = [
        ("phone", 412, 915, True, "dark"), ("desktop", 1280, 800, False, "light")]
    for regime, width, height, touch, scheme in corners:
        page, requests, errors = new_page(browser, width, height, touch, scheme)
        open_panel(page, server, scheme, regime)
        check_states(page, regime, None, regime)
        reads = [one for one in requests if "/glossary/understanding?" in one]
        check(len(reads) == 1 and CHANNEL in reads[0],
              f"{regime}: the panel read the drill-down {reads}")
        # A search is a search of the glossary.
        page.fill("#glossary-panel-search", "moonbase")
        until(page, "() => !document.querySelector('.glossary-understanding')",
              f"{regime}: the ledger stood over a search")
        page.click("#glossary-panel-close")
        check_clean(page, errors, regime)
        page.context.close()
    print("page: the ledger folded above the glossary and opened on one press, a mixed "
          "truncated merge beside a capped day, a pending-only quiet one and an "
          "unattributed older run, on a phone and a desk")


def stills(browser: Browser, server: Server, folder: Path, binary: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    names: list[str] = []
    for regime, width, height, touch in (("phone", 412, 915, True),
                                         ("desktop", 1280, 800, False)):
        for scheme in ("light", "dark"):
            label = f"{regime}-{scheme}"
            page, _requests, errors = new_page(browser, width, height, touch, scheme)
            open_panel(page, server, scheme, label)
            names.extend(check_states(page, label, folder, label))
            check_clean(page, errors, label)
            page.context.close()
    write_build_stamp(folder, cast("object", server), binary)  # type: ignore[arg-type]
    check(len(names) == 12, f"{len(names)} stills, not twelve")
    print(f"understanding_browser: {len(names)} stills in {folder}")
    for name in names:
        print(f"  {name}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--screenshots", type=Path, default=None,
                        help="write the twelve-still evidence and BUILD.txt here, "
                             "instead of running the walk")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    args = parser.parse_args()
    args.binary = args.binary.absolute()
    if not args.binary.exists():
        raise SystemExit(f"no server binary at {args.binary}: cargo build --release first")
    from playwright.sync_api import sync_playwright
    with browser_scratch.run_scratch("understanding-") as work:
        server = Server(work, args.binary)
        try:
            check_server(server)
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                if args.screenshots is not None:
                    stills(browser, server, args.screenshots, args.binary)
                else:
                    walk(browser, server)
                browser.close()
        finally:
            server.close()
    print("understanding_browser: PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
