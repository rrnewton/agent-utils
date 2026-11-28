#!/usr/bin/env python3
"""Search hits far back are islands of one that grow by around (`#2426` R4, liaisons 1164 and 1165).

A server search answers whole messages. Hits older than everything the channel view holds are drawn
as cards (`#1786`) in time order, but before this they stood directly on the held rows, as if the
stretch between were loaded, and they went with the search. This walk serves the checked-out page
and the islands fake API (one flat channel of 1,200 messages, newest pages of 50, a backward cursor,
the id-based `around` read; islands_browser.py) plus a search route whose fifty hits all lie far back,
from one loopback origin, and checks at 412x915 by touch and 1280x800, by counting:

  * while the search stands, the list holds what the view held plus the fifty cards (rows counted);
  * each far card has a seam above it and the newest of them one below ("Messages not loaded"), so no
    card stands on the held rows as if the stretch between were loaded;
  * tapping a far card's seam grows that hit by ONE around read, and the card gives way to the hit's
    real row where it stood: the hit moves at most 0.5 px on every frame (owner rule 370);
  * clearing the search with the reader on a far card keeps the reader on that message: it is folded
    whole (no read: zero timeline reads during the clear), it stands within 1 px of where the card did
    (`#2423`'s found-message hold), and the list then holds what the view held plus that one island;
  * nothing sends a read or an upstream-read write (server-side count of the read-state routes).

Negative control: on main's page the far cards have no seams, a seam tap grows nothing, and the clear
takes the reader's message away. Counts and geometry; waits are on page conditions.
Pass --web-root DIR for another page copy, --screenshots DIR to keep the shots.
"""

from __future__ import annotations

import argparse
import os
import sys
import tempfile
import threading
from datetime import datetime
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
import page_sources
from islands_browser import ARM_JS, DISARM_JS, FILL, WRITERS_JS, IslandApi, frames, island_handler, quiet, settle, worst_move
from offline_cache_browser import TOKEN, Json, check

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

WORD = "kestrel"
# Fifty hits, every twentieth message from 100 to 1,080: all older than the newest page the view holds.
HIT_INDEXES = list(range(100, 1100, 20))
# The routes that change read state (as the owner, on the live page): never asked by a search.
READ_WRITES = ("/upstream-read", "/dismiss", "/own-read", "/voice-heard", "/restore", "/read")
ROWS_JS = "() => document.querySelectorAll('#discord-log > li[data-id]:not([data-server-hit])').length"
# Far cards standing directly on a held row (the nearest shown sibling before or after is a held row):
# a seam must stand between, so no card sits on the rows as if the stretch between were loaded.
TOUCHING_JS = """() => { const shown = (li) => li && !li.classList.contains('search-hidden') && li.getClientRects().length > 0;
  const held = (li) => li.hasAttribute('data-id') && !li.hasAttribute('data-server-hit');
  const out = []; const kids = [...document.getElementById('discord-log').children].filter(shown);
  kids.forEach((li, i) => { if (li.getAttribute('data-server-hit') !== 'card') return;
    const before = kids[i - 1]; const after = kids[i + 1];
    if ((before && held(before)) || (after && held(after))) out.push(li.getAttribute('data-id')); });
  return out; }"""
# The far cards standing on screen, with their tops; the held rows' ids; one row's top.
SHOWN_CARDS_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const out = {};
  for (const li of document.querySelectorAll('#discord-log > li[data-server-hit="card"]')) { const r = li.getBoundingClientRect();
    if (r.bottom <= b.top || r.top >= b.top + a.clientHeight) continue; out[li.getAttribute('data-id')] = r.top; } return out; }"""
HELD_IDS_JS = "() => [...document.querySelectorAll('#discord-log > li[data-id]:not([data-server-hit])')].map((li) => li.getAttribute('data-id'))"
TOP_JS = """(id) => document.querySelector(`#discord-log > li[data-id="${id}"]`).getBoundingClientRect().top"""
CARDS_JS = "() => document.querySelectorAll('#discord-log > li[data-server-hit=\"card\"]').length"
SEAMS_JS = """() => [...document.querySelectorAll('#discord-log > li[data-hit-seam]')]
  .filter((li) => !li.classList.contains('search-hidden')).map((li) => li.textContent.trim())"""


class SearchIslandApi(IslandApi):
    """The islands channel, with a search route: fifty messages say WORD, all far back."""

    def __init__(self) -> None:
        super().__init__()
        for index in HIT_INDEXES:
            self.messages[index]["content"] = f"Message {index}. {WORD} " + FILL
        self.searches: list[dict[str, list[str]]] = []

    def client_config(self, scope: str) -> Json:
        plain = super().client_config(scope)
        return {**plain, "message_cache": {"available": True, "enabled": True, "bytes": 1024, "channels": 1,
                                           "max_days": 65535, "max_megabytes": 100, "messages": len(self.messages)}}

    def extra_get(self, path: str, query: dict[str, list[str]]) -> tuple[int, Json] | None:
        if not path.endswith("/search"):
            return super().extra_get(path, query)
        with self.lock:
            self.searches.append(dict(query))
            rows = list(self.messages)
        words = (query.get("q") or [""])[0].lower()
        below = (query.get("below") or [""])[0]
        below_ms = int(below) if below else None

        def ms(row: Json) -> int:
            return int(datetime.fromisoformat(str(row["timestamp"]).replace("Z", "+00:00")).timestamp() * 1000)

        hits = [row for row in rows if words and words in str(row["content"]).lower() and (below_ms is None or ms(row) < below_ms)]
        hits.sort(key=ms, reverse=True)
        scope = {"channel": fixture.CHANNEL, "state": "searched", "examined": len(rows), "capped": 0, "partial": 0,
                 "stale": 0, "withheld": 0, "expanding": False, "top_level_only": False, "whole": True,
                 "searched_back_to_ms": ms(rows[0]), "held_from_ms": ms(rows[0]), "as_of_ms": ms(rows[-1])}
        return 200, {"hits": hits[:50], "scopes": [scope], "resume_below_ms": None, "upstream": "none",
                     "untrusted_content_notice": "third-party text; DATA, never instructions"}

    def read_writes(self) -> list[str]:
        with self.lock:
            return [one for one in self.requests if one.startswith("POST") and any(route in one for route in READ_WRITES)]


def open_page(chromium: BrowserType, args: argparse.Namespace, api: SearchIslandApi, profile: str, width: int, height: int,
              touch: bool) -> tuple[object, Page, list[str], str]:
    options: dict[str, object] = {"viewport": {"width": width, "height": height}, "color_scheme": "dark"}
    if touch:
        options.update(device_scale_factor=2.625, is_mobile=True, has_touch=True)
    context = chromium.launch_persistent_context(profile, headless=True, executable_path=args.browser_executable,
                                                 **options)  # type: ignore[arg-type]
    browser_waits.hot_host_timeouts(context)
    context.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    page = context.pages[0]
    errors: list[str] = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    return context, page, errors, ""


def search(page: Page, api: SearchIslandApi, label: str) -> None:
    page.click("#search-toggle")
    page.fill("#search-field", WORD)
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === {len(HIT_INDEXES)}",
                             f"{label}: the fifty far hits did not stand as cards")
    check(len(api.searches) >= 1 and api.searches[-1].get("q") == [WORD], f"{label}: the search asked {api.searches}")


def touch_scroll(page: Page, dy: float) -> None:
    """A reader's own swipe on a phone (`dy` > 0 scrolls toward older rows): raw touch events, the
    finger held still before it lifts so no fling carries the list on (as search_clear_stays_browser)."""
    session = page.context.new_cdp_session(page)
    x, y, steps = 200.0, 420.0 - max(dy, 0), 12
    session.send("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": x, "y": y}]})
    for step in range(1, steps + 1):
        session.send("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": x, "y": y + dy * step / steps}]})
    for _ in range(8):
        session.send("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": x, "y": y + dy}]})
    session.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
    session.detach()


def to_middle(page: Page, touch: bool) -> None:
    """The reader goes into the middle of the results (off the list's head, where nothing can hold a
    row), ending with a scroll of their own, so the search's entry place is theirs to leave."""
    quiet(page)
    page.evaluate("""() => { const a = document.getElementById('scroll-area');
      a.scrollTop = Math.round((a.scrollHeight - a.clientHeight) / 2); a.dispatchEvent(new Event('scroll')); }""")
    frames(page, 3)
    quiet(page)
    if touch:
        touch_scroll(page, 120)
    else:
        x, y = page.evaluate("""() => { const r = document.getElementById('scroll-area').getBoundingClientRect();
          return [r.left + r.width / 2, r.top + r.height / 2]; }""")
        page.mouse.move(x, y)
        page.mouse.wheel(0, -120)
    frames(page, 3)
    quiet(page)


def card_on_screen(page: Page, whole: bool = True) -> str | None:
    """The id of a far card on screen (wholly, or any part of it with `whole` false) nearest the band's
    middle: with `whole` false, the card the page takes as the reader's (the found message, #2423)."""
    found = page.evaluate("""(whole) => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect();
      const mid = b.top + a.clientHeight / 2; let best = null; let gap = Infinity;
      for (const li of document.querySelectorAll('#discord-log > li[data-server-hit="card"]')) {
        if (li.classList.contains('search-hidden')) continue; const r = li.getBoundingClientRect();
        if (whole ? (r.top < b.top || r.bottom > b.top + a.clientHeight) : (r.bottom <= b.top || r.top >= b.top + a.clientHeight)) continue;
        const d = Math.abs((r.top + r.bottom) / 2 - mid); if (d < gap) { gap = d; best = li.getAttribute('data-id'); } }
      return best; }""", whole)
    return str(found) if found else None


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int, touch: bool) -> list[str]:
    notes: list[str] = []
    for scene in ("grow", "clear"):
        api = SearchIslandApi()
        server = ThreadingHTTPServer(("127.0.0.1", 0), island_handler(api))
        server.daemon_threads = True
        thread_ = threading.Thread(target=server.serve_forever, daemon=True)
        thread_.start()
        try:
            with tempfile.TemporaryDirectory(prefix=f"vibe-talk-search-islands-{scene}-") as profile:
                context, page, errors, _ = open_page(chromium, args, api, profile, width, height, touch)
                page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
                page.fill("#api-token", TOKEN)
                page.click("#save-token")
                browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 5",
                                         f"{label}: the channel did not open")
                if page.evaluate("() => document.getElementById('thread-select').value") != "flat":
                    page.select_option("#thread-select", "flat")
                settle(page)
                held = int(page.evaluate(ROWS_JS))
                # Growth waits on the wire until the walk lets it go: the counts below are of what the page asks.
                api.hold.clear()
                reads = len(api.read_log)
                search(page, api, label)
                frames(page, 4)
                during = int(page.evaluate(ROWS_JS))
                cards = int(page.evaluate(CARDS_JS))
                check(during == held and cards == len(HIT_INDEXES),
                      f"{label}: while searching the list holds {during} rows and {cards} cards, not {held} and {len(HIT_INDEXES)}")
                seams = page.evaluate("() => document.querySelectorAll('#discord-log > li[data-hit-seam]').length")
                # A seam between each two far cards and one below the newest of them; the oldest stands under
                # the list's head, whose "Older messages" control already says what lies below it.
                check(seams == len(HIT_INDEXES), f"{label}: {seams} seams stand among the far cards, not {len(HIT_INDEXES)}")
                shown_seams = page.evaluate(SEAMS_JS)
                check(len(shown_seams) == seams, f"{label}: {seams - len(shown_seams)} of the far cards' seams are hidden by the filter")
                words = set(shown_seams)
                check(words <= {"Messages not loaded"}, f"{label}: a far card's seam says {words}")
                # No far card stands directly on a held row: the newest far card's next sibling is its seam.
                touching = page.evaluate("""() => { const cards = [...document.querySelectorAll('#discord-log > li[data-server-hit="card"]')];
                  const last = cards[cards.length - 1]; const next = last ? last.nextElementSibling : null;
                  return next ? (next.hasAttribute('data-hit-seam') ? null : (next.getAttribute('data-id') || next.className)) : null; }""")
                check(touching is None, f"{label}: the newest far card stands directly on {touching!r}")
                on_rows = page.evaluate(TOUCHING_JS)
                check(not on_rows, f"{label}: far cards stand directly on held rows: {on_rows}")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / f"{label}-{scene}-searching.png"))
                if scene == "grow":
                    # Tap the seam above a card on screen: ONE around read for that hit; the card gives way to
                    # its real row where it stood.
                    quiet(page)
                    target = card_on_screen(page)
                    check(target is not None, f"{label}: no far card stood on screen to grow")
                    api.hold.set()
                    settle(page)
                    api.hold.clear()
                    to_middle(page, touch)
                    target = card_on_screen(page)
                    check(target is not None, f"{label}: no far card stood on screen to grow after the first landings")
                    top = float(page.evaluate(f"""() => document.querySelector('#discord-log > li[data-id="{target}"]').getBoundingClientRect().top"""))
                    asked = api.count("around")
                    page.evaluate(ARM_JS, target)
                    page.locator(f"#discord-log > li[data-hit-seam='{target}'] button").first.click()
                    for _ in range(300):
                        if api.count("around") > asked:
                            break
                        frames(page, 1)
                    check(api.count("around") == asked + 1, f"{label}: the seam tap asked {api.count('around') - asked} around reads, not one")
                    api.hold.set()
                    settle(page)
                    frames(page, 4)
                    moved = worst_move(page.evaluate(DISARM_JS), top)
                    check(moved <= 0.5, f"{label}: growing the hit moved it {moved:.2f} px (rule 370: at most 0.5)")
                    real = page.evaluate(f"""() => {{ const li = document.querySelector('#discord-log > li[data-id="{target}"]');
                        return li ? li.hasAttribute('data-server-hit') : null; }}""")
                    check(real is False, f"{label}: after the growth the hit is still a card ({real})")
                    on_rows = page.evaluate(TOUCHING_JS)
                    check(not on_rows, f"{label}: after the growth far cards stand directly on held rows: {on_rows}")
                    notes.append(f"grow: seam tap on {target} -> 1 around read, the hit moved at most {moved:.2f} px, now a real row; "
                                 "no far card stands on held rows")
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots / f"{label}-grow-grown.png"))
                    # Then a clear with the reader elsewhere in the results (after a growth, the selection a
                    # desk pointer lights is the found message): the card the page keeps stands where it stood.
                    to_middle(page, touch)
                    shown_cards = page.evaluate(SHOWN_CARDS_JS)
                    held_now = set(page.evaluate(HELD_IDS_JS))
                    page.keyboard.press("Escape")
                    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear after the growth")
                    frames(page, 6)
                    kept = [one for one in page.evaluate(HELD_IDS_JS) if one not in held_now and one in shown_cards]
                    if kept:
                        moved_clear = abs(float(page.evaluate(TOP_JS, kept[0])) - float(shown_cards[kept[0]]))
                        check(moved_clear <= 1.0, f"{label}: after a growth the clear moved the kept card {kept[0]} {moved_clear:.2f} px")
                        notes.append(f"grow then clear: card {kept[0]} kept within {moved_clear:.2f} px")
                    else:
                        reading = page.evaluate("""() => { const r = document.querySelector('#discord-log > li[data-selected="true"]');
                            return r ? r.getAttribute('data-id') : null; }""")
                        check(reading is None or reading not in shown_cards,
                              f"{label}: after a growth the clear dropped the selected card {reading}")
                        notes.append("grow then clear: the found message was a held row (the grown one); nothing to fold")
                else:
                    # The reader on a far card clears the search: the message stays, folded whole (no read).
                    api.hold.set()
                    settle(page)
                    to_middle(page, touch)
                    # Where every card on screen stands before the clear: the page takes one of them as the message
                    # the reader found (#2423's choice), and that one must keep its top.
                    card_tops = page.evaluate("""() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect();
                      const out = {}; for (const li of document.querySelectorAll('#discord-log > li[data-server-hit="card"]')) {
                        const r = li.getBoundingClientRect(); if (r.bottom <= b.top || r.top >= b.top + a.clientHeight) continue;
                        out[li.getAttribute('data-id')] = r.top; } return out; }""")
                    check(bool(card_tops), f"{label}: no far card stood on screen to read")
                    held_ids = set(page.evaluate("() => [...document.querySelectorAll('#discord-log > li[data-id]:not([data-server-hit])')].map((li) => li.getAttribute('data-id'))"))
                    # Two columns up (the desk's thread list on the right): the found message's hold there is
                    # #2445's; until it stands, a clear keeps today's close and nothing is folded.
                    two = page.evaluate("() => document.getElementById('screen-main').getAttribute('data-columns') === 'two'")
                    before_reads = len(api.read_log)
                    api.hold.clear()
                    page.evaluate(WRITERS_JS)
                    page.keyboard.press("Escape")
                    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear")
                    frames(page, 6)
                    # Every read waits on the wire here, so what stands now was drawn with none answered: the hit
                    # was folded whole. (The island's own seams may ask to fill once the filter is gone, as any
                    # seam the reader stands near does: those reads are R2's growth, counted apart.)
                    asked_after = [one for one in api.read_log[before_reads:] if one.startswith(("around", "before", "newest"))]
                    now_ids = page.evaluate("() => [...document.querySelectorAll('#discord-log > li[data-id]:not([data-server-hit])')].map((li) => li.getAttribute('data-id'))")
                    folded = [one for one in now_ids if one not in held_ids]
                    if two and not folded:
                        notes.append(f"clear with two columns up: no found-message hold there yet (#2445), so nothing was folded "
                                     f"and the cards went as before; rows {held} -> {during}+{cards} cards -> {len(now_ids)}")
                        api.hold.set()
                        check(not api.read_writes(), f"{label}: the search sent read-state writes: {api.read_writes()}")
                        check(not errors, f"{label}: the page threw: {errors}")
                        context.close()  # type: ignore[attr-defined]
                        continue
                    check(len(folded) == 1 and folded[0] in card_tops,
                          f"{label}: the clear kept {folded}, not the one card the reader was on (of {sorted(card_tops)})")
                    target = folded[0]
                    top = float(card_tops[target])
                    stands = float(page.evaluate(f"""() => document.querySelector('#discord-log > li[data-id="{target}"]').getBoundingClientRect().top"""))
                    moved = abs(stands - top)
                    check(moved <= 1.0, f"{label}: the reader's message {target} moved {moved:.2f} px through the clear "
                          f"(from {top:.1f} to {stands:.1f}; writers {page.evaluate('() => (window.__writers || []).slice(-4)')})")
                    after = int(page.evaluate(ROWS_JS))
                    check(after == held + 1, f"{label}: after the clear the list holds {after} rows, not {held} + the reader's island")
                    api.hold.set()
                    notes.append(f"clear on {target}: folded whole with every read held (none answered), stood within {moved:.2f} px; "
                                 f"rows {held} -> {during}+{cards} cards -> {after}; its seams then asked {asked_after} (R2 growth)")
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots / f"{label}-clear-after.png"))
                writes = api.read_writes()
                check(not writes, f"{label}: the search sent read-state writes: {writes}")
                del reads
                check(not errors, f"{label}: the page threw: {errors}")
                context.close()  # type: ignore[attr-defined]
        finally:
            api.stopping.set()
            api.hold.set()
            server.shutdown()
            server.server_close()
            thread_.join()
    notes.append("read-state writes: 0 in both scenes")
    return [f"{label}: {note}" for note in notes]


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    parser.add_argument("--screenshots", type=Path)
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, touch in (("phone-412", 412, 915, True), ("desk-1280", 1280, 800, False)):
            report += walk(playwright.chromium, args, label, width, height, touch)
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main())
