#!/usr/bin/env python3
"""Search hits far back are islands of one that grow by around (`#2426` R4, liaisons 1164 and 1165).

A server search answers whole messages. Hits older than everything the channel view holds are drawn
as cards (`#1786`) in time order, but before this they stood directly on the held rows, as if the
stretch between were loaded, and they went with the search. This walk serves the checked-out page
and the islands fake API (one flat channel of 1,200 messages, newest pages of 50, a backward cursor,
the id-based `around` read; islands_browser.py) plus a search route whose fifty hits all lie far back,
from one loopback origin, at 412x915 by touch, 1280x800, and 1920x1080 with two columns up (`#2445`:
the channel list on the left, the thread list or a thread on the right; the fixture adds one thread so
the layout button is offered). Every scene first checks, while the search stands: the list holds what
the view held plus the fifty cards; a seam stands between each two far cards
and below the newest of them (the oldest stands under the list's head control), each in a blank of
one medium message's height and, once measured, saying its seeded count ("N messages not loaded",
`#2867`); no far card stands
directly on a shown held row. Then:

  * grow (two held messages say the word too, so the newest page shows rows): a seam tap (touch on the
    phone) grows that hit by ONE around read, and the hit moves at most 0.5 px on every frame (owner
    rule 370), now a real row; no far card stands on a shown held row after the growth either (the
    newest far card's next shown sibling is its seam). Then a clear with every read held: a row the
    reader had on screen is kept where it stood (the desk's lit row, where one is lit), and at most one
    card, one from the screen, is folded;
  * interrupt-scroll: the reader scrolls (the list moves at least 40 px, the read still out) while a
    growth's read is out, and the landing leaves their row where it was;
  * interrupt-page: the PAGE moves the list (a scroll owner's write, no reader input) while a growth's read
    is out: the hit takes the place its card has as the read lands, not the place it had at the tap;
  * interrupt-close: the reader scrolls on and closes the search while a growth's read is out (the card
    the clear keeps is not the tapped one): the read, answered before any of the kept island's fills,
    lands nothing, and the reader's message stays where the clear put it;
  * links (`#2507`, liaison 1206): words with Links on, half the far hits holding a link. The server is
    asked for the words alone, but a far card stands only where its row would pass Links once loaded: the
    cards, their seams and the bucket chip's count are the linked hits only. The top-edge case (review
    7bb8): the reader's top row is a far card standing across the list's top edge, and its own seam is
    tapped: the row being read holds (rule 370);
  * author (`#2507`): as links, with the author filter on Mine and half the far hits the owner's: only
    the owner's cards stand, with their seams and count, and a growth holds the reader. The growth is the
    top-edge case at every size: on the phone, where the bar and its chip panel float over the list's head,
    it is a tall card (a table, drawn whole by the fold) that stands across the edge (`#2548`);
  * in links and author (`#2551`): the grown hit's island stands with its gap seam during the search, and
    a tap on it fills the stretch toward the reader (twice under Mine, once under Links): each fill is one
    around read whose rows pass the filter like every other row (none it hides stands), the reader's row
    holds (rule 370) and the unmatched counts add up after it. The filter steps then walk over the filled
    island (`#2557 filter-walk-past-far-cards`): no plain older read, the list in time order, every found
    message a card or a row. In every filter step and around every fill, no two "Messages not loaded" seams
    stand with nothing loaded between them: such a pair stands as one, the one tapped (`#2584`);
  * clear (every loaded row hidden by the search): the reader scrolls among the far cards and clears
    with every read held: the card #2423's hold takes as the found message is folded whole (no read
    answered) and keeps its top (rule 370), and the list holds what the view held plus that one island;
    a search typed again asks the server below the newest page, not below the island;
  * note: with R5's announced sentence (`#2442`): a selected message hidden by the search says "Filtered
    out — the nearest is here."; the clear on a far card folds and keeps it as above, and the sentence
    is gone once the clear shows the selection again;
  * closed: every loaded row hidden and no scroll: the clear folds nothing and the newest message stands
    where it stood before the search (today's close);
  * closed-moved: as closed, but the PAGE moves the list among the cards first (no reader input): still
    nothing folded, the newest message back where it stood;
  * label: the Labels filter (a lone `label:#kestrel`), the reader among its far cards, then "All
    messages": the card the reader is on is folded and kept, as a clear keeps it;
  * late-fill (`#2551`): with Mine chosen, one of the owner's far cards grown into an island; the search
    closed, the reader at the island's gap seam, its fill asked (reached, else tapped) with the read held; the
    words typed again with Mine still chosen,
    and only then the read answers: none of the rows it brought that Mine hides stands, and the reader's
    row holds (rule 370);
  * label-fill (`#2551`): the Labels filter, a far card grown, then its island's gap seam tapped until
    the stretch to the next card is loaded: what the fill brings is judged by the label;
  * open-thread (two columns): a long thread whose root is older than every far hit is open on the right,
    read mid-thread; the seams still stand (the view's own oldest row decides what is far, not the
    channel store's); the reader scrolls the LEFT list among the far cards by their own wheel, then a click
    chooses a far card there, and the clear keeps it; every row of the thread on screen mid-thread before
    the search stands where it stood after the clear (`#2506`: the left list's wheel is not the reader
    moving the thread on the right);
  * filterwalk (`#2557 filter-walk-past-far-cards`): grow a far hit under Mine, press the island's
    seam line twice, then Theirs, then Everyone: no plain older page is read while far cards stand,
    the list stays in time order, and every found message keeps a card or a row;
  * refine (`#2504 search-ask-floor-counts-cards`, read in UTC): with the far cards of "kes" up, the step back
    at the list's head says the same as with them gone (the in-main chip off and on); "kestrel" typed on asks
    the server below the oldest held row, not below the oldest far card, and all fifty cards stand after its
    answer; a date window typed (its answer held; a guard, since `#2507` drops the far cards outside it at
    once) is judged against the held rows: from Jan 6 the step back still offers to search before them, from
    Jan 7 it says the older history lies outside the dates;
  * threads-reply and no-threads (`#2503 far-card-not-islandable-no-seam`): a far card that cannot stand as an
    island (a far thread reply in Main with "in threads" on; every far card on a chat service without threads,
    whose page reads `/channels/<id>/page`) stands on a passive seam, never on the held rows: a muted line, no
    control (nothing to press or focus inside, no role, no pointer, not thumb-tall), a tap on it asks nothing
    and moves nothing; fifty cards keep fifty seams. Its words name the step back ("“Search before” at the top
    loads them") while that is drawn offering to search further back, and say to close the search while it is
    not (a walk further back under way); after the walk no passive seam says "not loaded" over what it loaded;
  * in every scene nothing sends a read-state write (server-side count of the read-state routes).

Negative control: on main's page the far cards have no seams (the first check fails). Counts and
geometry; waits are on page conditions. Pass --web-root DIR for another page copy, --screenshots DIR to
keep the shots, --profiles and --scenes to run part of the walk.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import tempfile
import threading
from datetime import datetime, timezone
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Callable

import browser_waits
import offline_cache_browser as fixture
import page_sources
from islands_browser import ARM_JS, DISARM_JS, FILL, PAGE, TOTAL, WRITERS_JS, IslandApi, frames, island_handler, quiet, settle, worst_move
from offline_cache_browser import TOKEN, Json, check

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

WORD = "kestrel"
# The hashtag label the far hits carry: the Labels filter's lone `label:#kestrel` query (`#1853`).
LABEL = "#kestrel"
# Fifty hits, every twentieth message from 100 to 1,080: all older than the newest page the view holds.
HIT_INDEXES = list(range(100, 1100, 20))
# `#2507`: the far hits holding a link (the links scene), and those the owner wrote (the author scene).
LINK_HITS = frozenset(HIT_INDEXES[::2])
MINE_HITS = frozenset(HIT_INDEXES[1::2])
# `#2548`: with `mine`, two neighbouring far hits in the middle hold a table, as the server renders one
# (`content_html`). A fold shows three lines of prose however long the message (a far card stands about
# 125 px), but draws a table whole, so these two cards stand tall: on the phone the bar and its chip panel
# float over the list's head about 204 px down, and only a card taller than that can stand across the list's
# top edge with its own seam (below it) in the reader's view. One is the owner's (Mine passes it), one is not.
TALL_THEIRS = HIT_INDEXES[24]
TALL_MINE = HIT_INDEXES[25]
TABLE_ROWS = 8
# The routes that change read state (as the owner, on the live page): never asked by a search.
READ_WRITES = ("/upstream-read", "/dismiss", "/own-read", "/voice-heard", "/restore", "/read")
ROWS_JS = "() => document.querySelectorAll('#discord-log > li[data-id]:not([data-server-hit])').length"
# `#2557`: the shown rows and cards in list order, and every message standing as a card or a row.
ORDER_JS = """() => [...document.querySelectorAll('#discord-log > li[data-id]')]
  .filter((li) => !li.classList.contains('search-hidden')).map((li) => li.getAttribute('data-id'))"""
PRESENT_JS = "() => [...document.querySelectorAll('#discord-log > li[data-id]')].map((li) => li.getAttribute('data-id'))"
# Far cards standing directly on a held row (the nearest shown sibling before or after is a held row):
# a seam must stand between, so no card sits on the rows as if the stretch between were loaded.
TOUCHING_JS = """() => { const shown = (li) => li && !li.classList.contains('search-hidden') && li.getClientRects().length > 0;
  const held = (li) => li.hasAttribute('data-id') && !li.hasAttribute('data-server-hit');
  const out = []; const kids = [...document.getElementById('discord-log').children].filter(shown);
  kids.forEach((li, i) => { if (li.getAttribute('data-server-hit') !== 'card') return;
    const before = kids[i - 1]; const after = kids[i + 1];
    if ((before && held(before)) || (after && held(after))) out.push(li.getAttribute('data-id')); });
  return out; }"""
# The held rows' ids; one row's top.
HELD_IDS_JS = "() => [...document.querySelectorAll('#discord-log > li[data-id]:not([data-server-hit])')].map((li) => li.getAttribute('data-id'))"
TOP_JS = """(id) => document.querySelector(`#discord-log > li[data-id="${id}"]`).getBoundingClientRect().top"""
CARDS_JS = "() => document.querySelectorAll('#discord-log > li[data-server-hit=\"card\"]').length"
# The words of each standing far card's seam: its own line (`#2502`: the seam may also carry the line of the hidden
# stretch after it, a gap line of its own).
SEAMS_JS = """() => [...document.querySelectorAll('#discord-log > li[data-hit-seam]')]
  .filter((li) => !li.classList.contains('search-hidden')).map((li) => (li.querySelector('.island-gap-line')?.textContent
    || li.querySelector('.island-gap-passive-text')?.innerText || '').trim())"""
# `#2867`: every far seam standing — its count, blank and height, and the stretch it stands for (the
# nearest card or held row on each side, seams skipped) — beside one medium message's height (the
# median measured height of the held rows standing, the page's own rule).
FAR_SEAMS_JS = """() => {
  const heights = [...document.querySelectorAll('#discord-log > li[data-id]')]
    .filter((li) => !li.hasAttribute('data-server-hit'))
    .map((li) => li.getBoundingClientRect().height).filter((h) => h > 0).sort((a, b) => a - b);
  const median = heights.length ? Math.round(heights[Math.floor(heights.length / 2)]) : 84;
  const idsOf = (li) => (li.getAttribute('data-ids') || li.getAttribute('data-id') || '').split(' ').filter(Boolean);
  const isSeam = (li) => li.hasAttribute('data-hit-seam') || li.hasAttribute('data-island-gap');
  const seams = [...document.querySelectorAll('#discord-log > li[data-hit-seam]')]
    .filter((li) => !li.classList.contains('search-hidden') && !li.hasAttribute('data-seam-merged')).map((li) => {
      let older = null; let newer = null;
      for (let p = li.previousElementSibling; p; p = p.previousElementSibling) {
        if (isSeam(p)) continue; const ids = idsOf(p); if (ids.length) { older = ids[ids.length - 1]; break; }
      }
      for (let p = li.nextElementSibling; p; p = p.nextElementSibling) {
        if (isSeam(p)) continue; const ids = idsOf(p); if (ids.length) { newer = ids[0]; break; }
      }
      const r = li.getBoundingClientRect();
      return { hit: li.getAttribute('data-hit-seam'), side: li.getAttribute('data-hit-side') || '',
        passive: li.classList.contains('island-gap-passive'),
        count: li.getAttribute('data-gap-count') || '', blank: li.getAttribute('data-gap-blank') || '',
        height: r.height, older, newer };
    });
  return { median, seams };
}"""


def check_far_seams(page: Page, api: SearchIslandApi, label: str, where: str) -> int:
    """`#2867`: every far seam standing draws its blank at one medium message's height (each stretch
    here prices past the cap), names that height, and — where its measure has landed — says the
    seeded count of messages between its edges. Answers how many seams were counted."""
    raw = page.evaluate(FAR_SEAMS_JS)
    median = float(raw["median"])
    view = page.evaluate("() => { const s = document.getElementById('thread-select'); return s ? s.value : 'flat'; }")
    rows = [str(m["id"]) for m in api.messages
            if view != "main" or fixture.thread_of(m).get("is_root", True)]
    index = {one: at for at, one in enumerate(rows)}
    counted = 0
    for seam in raw["seams"]:
        height = float(seam["height"])
        check(abs(height - median) <= 1.0,
              f"{label}: {where}: far seam {seam['hit']}|{seam['side']} stands {height:.1f} px, not one medium message ({median:.0f} px)")
        check(str(seam["blank"]) == str(round(height)) or abs(float(seam["blank"] or 0) - height) <= 1.0,
              f"{label}: {where}: far seam {seam['hit']}|{seam['side']} names blank {seam['blank']!r} but stands {height:.1f} px")
        if str(seam["count"]).isdigit():
            counted += 1
            older, newer = seam["older"], seam["newer"]
            check(older in index and newer in index,
                  f"{label}: {where}: counted far seam {seam['hit']}|{seam['side']} stands between unseeded edges {older!r}..{newer!r}")
            want = index[str(newer)] - index[str(older)] - 1
            check(int(str(seam["count"])) == want,
                  f"{label}: {where}: far seam {seam['hit']}|{seam['side']} says {seam['count']}, not the {want} seeded between {older} and {newer}")
    return counted


class SearchIslandApi(IslandApi):
    """The islands channel, with a search route: fifty messages say WORD, all far back (and the held
    messages in `held_hits` too, which the page's own filter matches and the server is not asked for)."""

    def __init__(self, held_hits: tuple[int, ...] = (), linked: bool = False, mine: bool = False) -> None:
        super().__init__()
        for index in [*HIT_INDEXES, *held_hits]:
            # `#2507`: with `linked`, the hits in LINK_HITS hold a link (Links passes them, and only them).
            link = f" https://example.test/kestrel/{index}" if linked and index in LINK_HITS else ""
            # With `linked` or `mine` the far hits are long: a card standing across the list's top edge must
            # reach below the search bar and its chips floating over the list's head for its seam to be tapped.
            self.messages[index]["content"] = f"Message {index}. {WORD}{link} " + FILL * (5 if linked or mine else 1)
            # The far hits carry the hashtag label LABEL too (the server's `labels`), for the Labels filter. `#2551`: as the
            # server serves it, the bare slug (`#1825`; core/channels/labels.ts), so the page's own match on a loaded row
            # (`label:#kestrel` names the slug `kestrel`) finds it as the server's search did.
            self.messages[index]["labels"] = [LABEL.lstrip("#")]
            # `#2507`: with `mine`, the owner wrote the hits in MINE_HITS (the author filter's Mine).
            if mine and index in MINE_HITS:
                self.messages[index].update(author="owner", author_id=fixture.OWNER_ID, author_is_bot=False)
            if (mine or linked) and index in (TALL_THEIRS, TALL_MINE):
                # `#2548`: a line, then a table: what the message says, and the HTML the server renders for it.
                rows = [(str(n), f"row {n} of the findings") for n in range(1, TABLE_ROWS + 1)]
                self.messages[index]["content"] = (f"Message {index}. {WORD}{link} a table of findings\n\n| step | what it found |\n"
                                                   "|---|---|\n" + "".join(f"| {a} | {b} |\n" for a, b in rows))
                self.messages[index]["content_html"] = (f"<p>Message {index}. {WORD}{link} a table of findings</p><table><thead><tr>"
                                                        "<th>step</th><th>what it found</th></tr></thead><tbody>"
                                                        + "".join(f"<tr><td>{a}</td><td>{b}</td></tr>" for a, b in rows)
                                                        + "</tbody></table>")
        self.mine = mine
        self.searches: list[dict[str, list[str]]] = []
        # A growth's own read (an `around` read with rows asked both ways; an island seam's fill asks one way)
        # waits here while cleared, its ask logged first ("grow") and its answer after ("grow-answered"). With
        # `grow_apart` it waits on nothing else, so a walk can let it answer before the fills (review b241 W-A).
        self.grow_hold = threading.Event()
        self.grow_hold.set()
        self.grow_apart = False
        # `#2504`: the server's search answers wait here while cleared, each ask logged first (`searches`) and its
        # answer after ("search-answered"), so a walk can read the page with a refined ask out and the old cards up.
        self.search_open = threading.Event()
        self.search_open.set()
        self.older_open = threading.Event()
        self.older_open.set()

    def search_rows(self) -> list[Json]:
        """The messages the server's search reads, oldest first (a subclass may add rows no page carries)."""
        return list(self.messages)

    def timeline(self, query: dict[str, list[str]]) -> Json:
        around: str | None = (query.get("around") or [""])[0] or None
        below = int(query.get("below", ["10"])[0])
        above = int(query.get("above", ["10"])[0])
        if around is None and query.get("before"):
            # `#2503`: an older page (a walk further back, a scroll's step) waits here while `older_open` is cleared.
            self.record("older")
            self.older_open.wait(120)
        if around is None or below <= 0 or above <= 0:
            answer = super().timeline(query)
            if around is not None:
                # `#2603`: every around read's answer is logged once it is written (here an island's fill; a far
                # card's growth below), so a walk can wait until each read it asked has answered before it judges
                # what the list holds ("around-answered" is no "around" read: `count` keys on the kind or "kind:").
                self.record("around-answered")
            return answer
        self.record("grow")
        self.grow_hold.wait(20)
        if not self.grow_apart:
            answer = super().timeline(query)
        else:
            # The islands fixture's own `around` answer, without its shared hold.
            view = query.get("view", ["flat"])[0]
            with self.lock:
                rows = list(self.messages)
            self.record(f"around:{below}:{above}")
            at = next((i for i, row in enumerate(rows) if str(row["id"]) == around), -1)
            first = max(0, at - below)
            last = min(len(rows) - 1, at + above)
            answer = self.page_of(rows[first:last + 1] if at >= 0 else [], view, at >= 0 and first > 0,
                                  f"c:{first}" if at >= 0 and first > 0 else None)
            answer["around"] = {"target": around, "held": at >= 0, "below": below, "above": above,
                                "more_below": at < 0 or first > 0, "more_above": at < 0 or last < len(rows) - 1}
        self.record("around-answered")
        self.record("grow-answered")
        return answer

    def client_config(self, scope: str) -> Json:
        plain = super().client_config(scope)
        # `#2507`: with `mine`, the page knows the owner's account (the author filter's Mine).
        if self.mine:
            plain = {**plain, "owner_author_id": fixture.OWNER_ID}
        return {**plain, "message_cache": {"available": True, "enabled": True, "bytes": 1024, "channels": 1,
                                           "max_days": 65535, "max_megabytes": 100, "messages": len(self.messages)}}

    def extra_get(self, path: str, query: dict[str, list[str]]) -> tuple[int, Json] | None:
        if not path.endswith("/search"):
            return super().extra_get(path, query)
        with self.lock:
            self.searches.append(dict(query))
        self.search_open.wait(120)
        with self.lock:
            rows = self.search_rows()
        words = (query.get("q") or [""])[0].lower()
        below = (query.get("below") or [""])[0]
        below_ms = int(below) if below else None

        def ms(row: Json) -> int:
            return int(datetime.fromisoformat(str(row["timestamp"]).replace("Z", "+00:00")).timestamp() * 1000)

        def says(row: Json) -> bool:
            if words.startswith("label:"):
                labels = row.get("labels")
                return isinstance(labels, list) and words[len("label:"):].lstrip("#") in [str(one).lower() for one in labels]
            return bool(words) and words in str(row["content"]).lower()

        hits = [row for row in rows if says(row) and (below_ms is None or ms(row) < below_ms)]
        hits.sort(key=ms, reverse=True)
        scope = {"channel": fixture.CHANNEL, "state": "searched", "examined": len(rows), "capped": 0, "partial": 0,
                 "stale": 0, "withheld": 0, "expanding": False, "top_level_only": False, "whole": True,
                 "searched_back_to_ms": ms(rows[0]), "held_from_ms": ms(rows[0]), "as_of_ms": ms(rows[-1])}
        self.record("search-answered")
        return 200, {"hits": hits[:50], "scopes": [scope], "resume_below_ms": None, "upstream": "none",
                     "untrusted_content_notice": "third-party text; DATA, never instructions"}

    @staticmethod
    def ms_of(row: Json) -> int:
        return int(datetime.fromisoformat(str(row["timestamp"]).replace("Z", "+00:00")).timestamp() * 1000)

    def read_writes(self) -> list[str]:
        with self.lock:
            return [one for one in self.requests if one.startswith("POST") and any(route in one for route in READ_WRITES)]


class SearchThreadIslandApi(SearchIslandApi):
    """`SearchIslandApi` with one thread, so the layout button offers two columns at a desk (`#2445`): the
    left list holds every message but the reply. By default its root is message 1190 and its reply 1191
    (the newest page); with `old_thread` its root is message 50, older than every far hit, and its reply
    1195, so opening it on the right puts a message older than the left list's window into the channel's
    store (review 2c99 item 1)."""

    def __init__(self, held_hits: tuple[int, ...] = (), old_thread: bool = False, linked: bool = False,
                 mine: bool = False) -> None:
        super().__init__(held_hits, linked=linked, mine=mine)
        root_at, reply_at = (50, 1195) if old_thread else (1190, 1191)
        root = self.messages[root_at]
        # With `old_thread`, the thread is long enough to scroll on the right (review f1ec W3): THREAD_REPLIES
        # replies, which only the thread's own read carries (Main's pages carry roots).
        extra = THREAD_REPLIES - 1 if old_thread else 0
        count = 1 + extra
        self.thread_rows = [root, self.messages[reply_at]]
        root["thread"] = {"id": THREAD_ID, "root_message_id": root["id"], "is_root": True, "reply_count": count,
                          "reply_count_exact": True}
        self.messages[reply_at]["thread"] = {"id": THREAD_ID, "root_message_id": root["id"], "is_root": False,
                                             "reply_count": count, "reply_count_exact": True}
        for k in range(extra):
            # Replies between the root and message 1195, each a copy of a newest-page message's time + 30 s.
            base = self.messages[1150 + k]
            reply = {**base, "id": str(9000 + k), "content": f"Reply {k + 1} in the long thread. " + FILL,
                     "timestamp": str(base["timestamp"]).replace(":00Z", ":30Z"),
                     "thread": {"id": THREAD_ID, "root_message_id": root["id"], "is_root": False, "reply_count": count,
                                "reply_count_exact": True}}
            reply.pop("labels", None)
            self.thread_rows.insert(-1, reply)
        self.threads_held: list[Json] = [{"id": THREAD_ID, "root": root, "title": "Thread", "reply_count": count,
                                          "reply_count_exact": True, "updated_at": self.messages[reply_at]["timestamp"],
                                          "summary": "One thread, so two columns are offered."}]

    def timeline(self, query: dict[str, list[str]]) -> Json:
        if query.get("view", [""])[0] == "thread" and query.get("thread_id", [""])[0] == THREAD_ID:
            self.record("thread")
            answer = self.page_of(list(self.thread_rows), "thread", False, None)
            answer["thread"] = self.threads_held[0]
            return {**answer, "threads": list(self.threads_held), "has_threads": True}
        return {**super().timeline(query), "threads": list(self.threads_held), "has_threads": True}


THREAD_ID = "spaces/A/threads/islands"
# The long thread's replies (review f1ec W3): enough to scroll the right column at 1920x1080.
THREAD_REPLIES = 30

# `#2503 far-card-not-islandable-no-seam`: the far thread reply the threads-reply scene's server search finds.
REPLY_ID = "9500"


class ReplyHitIslandApi(SearchThreadIslandApi):
    """`#2503`: the thread fixture (its root message 50, older than every far hit), plus one more reply in that thread
    saying the word at message 1100's time + 30 s: older than the newest page, newer than every far hit, so with "in
    threads" on it is the newest far card. Only the server's search reads it: Main's pages carry roots, and no read of
    the thread is made. A reply cannot stand as an island in Main (nothing in Main would grow)."""

    def __init__(self) -> None:
        super().__init__((), old_thread=True)
        base = self.messages[1100]
        root = self.thread_rows[0]
        self.reply: Json = {**base, "id": REPLY_ID, "content": f"A reply in the long thread: {WORD} spotted again. " + FILL,
                            "timestamp": str(base["timestamp"]).replace(":00Z", ":30Z"),
                            "thread": {"id": THREAD_ID, "root_message_id": root["id"], "is_root": False,
                                       "reply_count": THREAD_REPLIES + 1, "reply_count_exact": True}}
        self.reply.pop("labels", None)

    def search_rows(self) -> list[Json]:
        return sorted([*self.messages, self.reply], key=self.ms_of)


class NoThreadsIslandApi(SearchIslandApi):
    """`#2503`: the same channel on a chat service without threads (`threading_supported` false). Its page reads the
    channel with `GET /channels/<id>/page`, answered as the timeline is; no far card can stand as an island there."""

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "threading_supported": False}

    def extra_get(self, path: str, query: dict[str, list[str]]) -> tuple[int, Json] | None:
        if path.endswith("/page"):
            return 200, self.timeline(query)
        return super().extra_get(path, query)


# `#2442` R5: the sentences the place-keeper says for a selection a filter hides; this walk can say the first.
SENTENCES = ("Filtered out — the nearest is here.", "Not pinned — the nearest pin is here.",
             "Hide read hides it — nearest is here.", "Not in this view — nearest is here.")
# Two held messages say WORD in the note scene, so the search shows them and the list is not emptied.
NOTE_HELD_HITS = (1160, 1170)
# The selected message in the note scene: the newest, which does not say WORD.
NOTE_SELECTED = 1199
# Keeps the sentence up once said (its own timer let go, `shellNotices.holdStatus`, as
# search_clear_note_browser.py does), so only the page's own acts end it, on a quiet host or a hot one.
NOTE_WATCH_JS = """(sentences) => {
  const line = document.getElementById('status-line'); const status = document.getElementById('status');
  const up = () => !line.hidden && sentences.includes(status.textContent || '');
  window.__noteSaid = false;
  new MutationObserver(() => { if (up()) { window.__noteSaid = true; shellNotices.holdStatus(); } })
    .observe(line, {attributes: true, childList: true, characterData: true, subtree: true});
  window.__noteUp = up;
  return typeof shellNotices.holdStatus === 'function'; }"""


def select_row(page: Page, mid: str, touch: bool) -> None:
    """Select message `mid`: a desk reader's pointer resting on it lights it; a phone reader taps it (a
    silent choice, `#239`: noted, not drawn, so the sentence said for it is what shows it was chosen)."""
    spot = page.evaluate("""(id) => { const li = document.querySelector(`#discord-log > li[data-id="${id}"]`);
      const body = li && li.querySelector('.body'); if (!body) return null; const r = body.getBoundingClientRect();
      return {x: r.left + 20, y: r.top + Math.min(10, r.height / 2)}; }""", mid)
    check(isinstance(spot, dict), f"message {mid} draws no body to select")
    if touch:
        page.touchscreen.tap(float(spot["x"]), float(spot["y"]))
        quiet(page)
        return
    page.mouse.move(float(spot["x"]), float(spot["y"]))
    browser_waits.wait_until(page, f"""() => document.querySelector('#discord-log > li[data-id="{mid}"]')?.getAttribute('data-selected') === 'true'""",
                             f"selecting message {mid}")


def rule_370(moved: float) -> bool:
    """Owner rule 370: at most 0.5 px, or 1 px where the move is one whole pixel."""
    return moved <= 0.5 or (moved <= 1.0 and abs(moved - round(moved)) < 0.01)


def open_page(chromium: BrowserType, args: argparse.Namespace, api: SearchIslandApi, profile: str, width: int, height: int,
              touch: bool, timezone: str | None = None) -> tuple[object, Page, list[str], str]:
    options: dict[str, object] = {"viewport": {"width": width, "height": height}, "color_scheme": "dark"}
    if timezone:
        # `#2504`: a scene whose dates must fall on known days reads them in a fixed zone, not the host's.
        options["timezone_id"] = timezone
    if touch:
        options.update(device_scale_factor=2.625, is_mobile=True, has_touch=True)
    context = chromium.launch_persistent_context(profile, headless=True, executable_path=args.browser_executable,
                                                 **options)  # type: ignore[arg-type]
    browser_waits.hot_host_timeouts(context)
    context.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    # `#2673`: count the channel reads the page has out, so a step can wait for a fill it started.
    context.add_init_script(browser_waits.CHANNEL_READS_JS)
    page = context.pages[0]
    errors: list[str] = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    return context, page, errors, ""


def search(page: Page, api: SearchIslandApi, label: str, query: str = WORD, cards: int = len(HIT_INDEXES)) -> None:
    page.click("#search-toggle")
    page.fill("#search-field", query)
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === {cards}",
                             f"{label}: the {cards} far hits did not stand as cards")
    check(len(api.searches) >= 1 and api.searches[-1].get("q") == [query], f"{label}: the search asked {api.searches}")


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
    # `#2545`: the reader's hand first (a wheel), so this scroll is theirs, not a page write.
    page.evaluate("""() => { const a = document.getElementById('scroll-area');
      a.dispatchEvent(new WheelEvent('wheel', {deltaY: 0, bubbles: true}));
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
    stand_still(page, "the list never stood still for five frames after the reader went into the middle of the results")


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


# Every message row on screen (cards and held rows, not hidden): its top, whether it is a card, and how far
# the middle of its part on screen is from the middle of the list's band.
ON_SCREEN_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect();
  const foot = b.top + a.clientHeight; const middle = b.top + a.clientHeight / 2; const out = {};
  for (const li of document.querySelectorAll('#discord-log > li[data-id]')) {
    if (li.classList.contains('search-hidden') || li.getClientRects().length === 0) continue;
    const r = li.getBoundingClientRect(); if (r.bottom <= b.top || r.top >= foot) continue;
    out[li.getAttribute('data-id')] = { top: r.top, bottom: r.bottom, card: li.getAttribute('data-server-hit') === 'card',
      whole: r.top >= b.top && r.bottom <= foot, mid: Math.abs((Math.max(r.top, b.top) + Math.min(r.bottom, foot)) / 2 - middle) }; }
  return out; }"""
SELECTED_JS = """() => { const r = document.querySelector('#discord-log > li[data-selected="true"]'); return r ? r.getAttribute('data-id') : null; }"""
# A held (not card) row's top where it shows, else null.
HELD_TOP_JS = """(id) => { const li = document.querySelector(`#discord-log > li[data-id="${id}"]`);
  return li && !li.hasAttribute('data-server-hit') && li.getClientRects().length ? li.getBoundingClientRect().top : null; }"""
# Any row's top by id (card or held), else null.
ANY_TOP_JS = """(id) => { const li = document.querySelector(`#discord-log > li[data-id="${id}"]`);
  return li && li.getClientRects().length ? li.getBoundingClientRect().top : null; }"""
# The newest far card's next SHOWN sibling: a seam, never a held row (review 2c99 item 3, after a growth too).
NEWEST_CARD_NEXT_JS = """() => { const shown = (li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0;
  const cards = [...document.querySelectorAll('#discord-log > li[data-server-hit="card"]')].filter(shown);
  const last = cards[cards.length - 1]; if (!last) return 'no card';
  for (let next = last.nextElementSibling; next; next = next.nextElementSibling) {
    if (!shown(next)) continue; return next.hasAttribute('data-hit-seam') ? null : (next.getAttribute('data-id') || next.className); }
  return null; }"""
# The thread open on the right: each of its rows on screen in the right column, by id, with its top.
SIDE_ROWS_JS = """() => { const box = document.getElementById('side-column').getBoundingClientRect(); const out = {};
  for (const li of document.querySelectorAll('#side-log > li[data-id]')) { if (li.getClientRects().length === 0) continue;
    const r = li.getBoundingClientRect(); if (r.bottom <= box.top || r.top >= box.bottom) continue; out[li.getAttribute('data-id')] = r.top; }
  return out; }"""
# The right column's scroller (the nearest ancestor of the thread's list that scrolls): its offset and room.
SIDE_SCROLL_JS = """() => { for (let el = document.getElementById('side-log'); el; el = el.parentElement) {
    const style = getComputedStyle(el); if (/(auto|scroll)/.test(style.overflowY) && el.scrollHeight > el.clientHeight + 1)
      return { id: el.id || el.className, top: el.scrollTop, room: el.scrollHeight - el.clientHeight }; }
  return null; }"""
# Whether the hit is still a card: its growth's read has not landed.
STILL_CARD_JS = """(id) => !!document.querySelector(`#discord-log > li[data-id="${id}"][data-server-hit="card"]`)"""
# The page moves the list itself: a scroll owner's own write (no reader input), as a late answer placed under
# preservingScroll or a chip's jump does. (The page's script binds `scrollKeeping` at its top level.)
OWNER_MOVE_JS = """(dy) => { const a = document.getElementById('scroll-area'); scrollKeeping.toPosition(a, a.scrollTop + dy); return a.scrollTop; }"""


# `#2538`: where the far card `target`'s seam button stands, and whether the reader can see and tap all of it: wholly
# below the bar's foot (the lowest box of the search bar and its bucket chips, which overflow it), above the list's
# foot, and the button itself at its centre. The bar floats over the list, so a seam can be in the list's view and
# still under the bar.
SEAM_SPOT_JS = """(target) => { const button = document.querySelector(`#discord-log > li[data-hit-seam='${target}'] button`);
  if (!button || button.getClientRects().length === 0) return null; const r = button.getBoundingClientRect();
  const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  let bar = b.top; for (const one of document.querySelectorAll('#search-float, #search-float *, #search-bucket-row, #search-bucket-row *')) {
    if (one.getClientRects().length === 0) continue; const box = one.getBoundingClientRect();
    if (box.bottom > bar && box.top < b.top + a.clientHeight / 2) bar = box.bottom; }
  const x = r.left + r.width / 2; const y = r.top + r.height / 2; const hit = document.elementFromPoint(x, y);
  return { x, y, top: r.top, bottom: r.bottom, bar, foot, tappable: !!hit && button.contains(hit) }; }"""
# `#2538`: resolves once the list's scroll position and `target`'s seam have stood still for `still` frames running (a
# fling's momentum and a late layout settled), or false after `limit` frames: a condition, no clock.
STILL_JS = """([target, still, limit]) => new Promise((done) => { const a = document.getElementById('scroll-area');
  const at = () => { const b = document.querySelector(`#discord-log > li[data-hit-seam='${target}'] button`);
    return `${a.scrollTop}|${b ? Math.round(b.getBoundingClientRect().top * 10) : 'none'}`; };
  let last = at(); let run = 0; let seen = 0;
  const step = () => { const now = at(); run = now === last ? run + 1 : 0; last = now; seen += 1;
    if (run >= still) done(true); else if (seen >= limit) done(false); else requestAnimationFrame(step); };
  requestAnimationFrame(step); })"""


def seam_spot(page: Page, target: str, label: str) -> tuple[float, float]:
    """`#2538`: where to tap `target`'s seam, once the list stands still and the seam stands wholly in the reader's view.

    The tap goes to these coordinates, never through a locator: Playwright's tap first scrolls its element into view by
    itself, through the browser and not through `scrollTop` (so the walk's write log never sees it), whenever it judges
    the element not wholly in view. On a starved host that moved the list 124 px under a seam the walk had placed on
    screen, while the fling of the walk's own swipe was still settling (`#2538`, nightly main gate 2026-11-28)."""
    stand_still(page, f"{label}: the list never stood still for five frames before the tap on {target}'s seam", target)
    spot = page.evaluate(SEAM_SPOT_JS, target)
    check(isinstance(spot, dict), f"{label}: far card {target}'s seam has no button drawn to tap")
    assert isinstance(spot, dict)
    check(spot["top"] >= spot["bar"] and spot["bottom"] <= spot["foot"] and spot["tappable"],
          f"{label}: far card {target}'s seam does not stand wholly in view below the bar before its tap (button "
          f"{spot['top']:.1f}..{spot['bottom']:.1f}, the bar's foot {spot['bar']:.1f}, the list's foot {spot['foot']:.1f}, "
          f"tappable {spot['tappable']})")
    return float(spot["x"]), float(spot["y"])


def tap_at(page: Page, spot: tuple[float, float], touch: bool) -> None:
    """A tap where the reader sees the seam: by touch on the phone (touch events, review 2c99 T5), a click at a desk."""
    if touch:
        page.touchscreen.tap(spot[0], spot[1])
    else:
        page.mouse.click(spot[0], spot[1])


def tap_seam(page: Page, target: str, touch: bool, label: str, api: SearchIslandApi | None = None) -> None:
    """The reader taps a far card's seam where it stands (`#2538`: no scroll into view first). `#2867`:
    the seam in view is measured first — its count stands in its words, checked against the seeded
    order — and the tap lands in its blank."""
    spot = seam_spot(page, target, label)
    browser_waits.wait_until(
        page,
        f"""() => {{ const s = document.querySelector('#discord-log > li[data-hit-seam="{target}"]');
          return !!s && /^\\d+$/.test(s.getAttribute('data-gap-count') || ''); }}""",
        f"{label}: far card {target}'s seam never said its count")
    if api is not None:
        check_far_seams(page, api, label, f"the tap on {target}'s seam")
    tap_at(page, spot, touch)


def wait_grown(page: Page, target: str, label: str) -> None:
    """Wait (a condition, no clock) until the hit is a real row: its growth's read has landed."""
    browser_waits.wait_until(page, f"""() => {{ const li = document.querySelector('#discord-log > li[data-id="{target}"]');
        return !!li && !li.hasAttribute('data-server-hit'); }}""", f"{label}: the growth of {target} did not land")


def wait_asked(page: Page, api: SearchIslandApi, kind: str, before: int) -> None:
    for _ in range(300):
        if api.count(kind) > before:
            return
        frames(page, 1)


# `#2504 search-ask-floor-counts-cards`: the refine scene types the word's first letters, then the word. The step back
# at the list's head as the reader reads it: its words, or None while it is not drawn.
REFINE_FIRST = WORD[:3]
STEP_BACK_JS = """() => { const b = document.getElementById('load-older');
  return b && !b.hidden && b.getClientRects().length > 0 ? b.textContent.trim() : null; }"""
CARD_IDS_JS = "() => [...document.querySelectorAll('#discord-log > li[data-server-hit=\"card\"]')].map((li) => li.getAttribute('data-id'))"
# Read in UTC (the scene's zone), the oldest far hit is on Jan 5 and the oldest held row on Jan 6, so a window from Jan 6
# starts between them (older history inside it lies below the held rows: the step back offers it), and one from Jan 7
# starts above every held row's day (nothing older is inside it: the step back says so).
DATE_INSIDE = "after:2026-01-06"
DATE_OUTSIDE = "after:2026-01-07"


def search_asked(page: Page, api: SearchIslandApi, query: str, before: int, label: str) -> dict[str, list[str]]:
    """Wait (no clock) until the page asked the server's search for `query` after the first `before` asks; that ask."""
    for _ in range(300):
        for one in api.searches[before:]:
            if one.get("q") == [query]:
                return one
        frames(page, 1)
    check(False, f"{label}: the page never asked the server's search for {query!r} (asks after: "
                 f"{[one.get('q') for one in api.searches[before:]]})")
    return {}


def refine(page: Page, api: SearchIslandApi, label: str) -> str:
    """`#2504 search-ask-floor-counts-cards`, with the far cards of "kes" standing: (1) the step back at the list's head
    says the same with the cards up as with them gone (the "in main" chip off and on), not the oldest card's minute;
    (2) the word typed on asks the server below the oldest HELD row, not below the oldest card, and all fifty cards
    stand after its answer (below the card nothing matches, so on main every older match went); (3) a guard, which
    cannot fail on main: a date window typed (the server's answer held) is judged against the held rows: from a day
    after the oldest card's but before the oldest held row's, the step back still offers to search before the held
    rows (`olderOutsideDates`); from a day after every held row's, it says the older history lies outside the dates."""
    by_id = {str(row["id"]): row for row in api.messages}
    held_ms = min(api.ms_of(by_id[one]) for one in page.evaluate(HELD_IDS_JS) if one in by_id)
    cards = [one for one in page.evaluate(CARD_IDS_JS) if one in by_id]
    check(len(cards) == len(HIT_INDEXES), f"{label}: {len(cards)} far cards stand for {REFINE_FIRST!r}, not {len(HIT_INDEXES)}")
    card_ms = min(api.ms_of(by_id[one]) for one in cards)
    check(card_ms < held_ms, f"{label}: the oldest far card ({card_ms}) is not older than the oldest held row ({held_ms})")
    # (1) The step back's words, with the cards up and with them gone. They name the oldest HELD row's minute, read in
    # UTC (the scene's zone; the page's own format, "Jan 6, 04:10 AM"), never the oldest far card's. (The words with
    # the cards gone alone would not tell: a chip's toggle does not draw the step back again, so on main both read the
    # card's minute.)
    def minute(ms: int) -> str:
        return datetime.fromtimestamp(ms / 1000, tz=timezone.utc).strftime("%b %-d, %I:%M %p")

    held_words = f"Search before {minute(held_ms)}"
    with_cards = page.evaluate(STEP_BACK_JS)
    check(with_cards == held_words, f"{label}: with the far cards up the step back says {with_cards!r}, not {held_words!r} (the "
          f"oldest held row's minute); the oldest far card's is {minute(card_ms)!r}")
    page.evaluate("() => document.getElementById('search-bucket-main').click()")
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the far cards stood with the in-main chip off")
    frames(page, 3)
    without_cards = page.evaluate(STEP_BACK_JS)
    check(with_cards == without_cards, f"{label}: with the far cards up the step back says {with_cards!r}, with them gone "
          f"{without_cards!r} (a far card read as loaded)")
    page.evaluate("() => document.getElementById('search-bucket-main').click()")
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === {len(HIT_INDEXES)}", f"{label}: the far cards did not come back with the chip on")
    frames(page, 3)
    # (2) The word typed on: the refined ask's floor, and the cards after its answer.
    before, answered = len(api.searches), api.count("search-answered")
    page.fill("#search-field", WORD)
    asked = search_asked(page, api, WORD, before, label)
    floors = [(one.get("below") or [""])[0] for one in api.searches[before:]]
    check(floors != [] and all(floor == str(held_ms) for floor in floors),
          f"{label}: the refined search asked below {floors}, not below the oldest held row ({held_ms}); the oldest far card is "
          f"{card_ms}")
    wait_asked(page, api, "search-answered", answered + len(api.searches[before:]) - 1)
    settle(page)
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === {len(HIT_INDEXES)}",
                             f"{label}: after the refined search's answer the far cards did not all stand")
    frames(page, 3)
    check_counts(page, label, "the refined search")
    refined_words = page.evaluate(STEP_BACK_JS)
    check(refined_words == with_cards, f"{label}: after the refined search the step back says {refined_words!r}, not {with_cards!r}")
    # (3) A date window typed, its answer held. A GUARD, not a negative: `#2507` places only the far cards the filter
    # passes, so the old cards (all before Jan 6) go the moment the window is typed, and a card that could stand is
    # inside the window, where `olderOutsideDates` answers the same counting it or not. It holds that the step back
    # judges the window against the held rows.
    api.search_open.clear()
    said: list[str] = []
    for window, offered in ((DATE_INSIDE, True), (DATE_OUTSIDE, False)):
        query = f"{WORD} {window}"
        before = len(api.searches)
        page.fill("#search-field", query)
        search_asked(page, api, query, before, label)
        frames(page, 4)
        standing = int(page.evaluate(f"() => ({CARDS_JS})()"))
        words = page.evaluate(STEP_BACK_JS)
        if offered:
            check(isinstance(words, str) and words.startswith("Search before") and "outside your dates" not in words,
                  f"{label}: with {window!r} (older history inside it lies below the held rows) the step back says {words!r}, "
                  f"not an offer to search before the held rows")
        else:
            check(isinstance(words, str) and words.endswith("outside your dates"),
                  f"{label}: with {window!r} (every held row's day before it) the step back says {words!r}, not that older "
                  f"history lies outside the dates")
        said.append(f"{window}: {words!r} ({standing} far cards standing)")
    api.search_open.set()
    settle(page)
    return (f"refine (#2504): with {len(HIT_INDEXES)} far cards up for {REFINE_FIRST!r} the step back said {with_cards!r}, the "
            f"same with them gone; {WORD!r} typed on asked below the oldest held row ({asked.get('below')}), not the oldest far "
            f"card ({card_ms}), and all {len(HIT_INDEXES)} cards stood after its answer; a date window typed, its answer out (a "
            f"guard): {'; '.join(said)}")


# `#2503 far-card-not-islandable-no-seam` (liaisons 1324, 1325): what a passive seam says while the step back is not
# drawn offering to search further back; and, while it is, the words naming it (the phone opens shorter).
PASSIVE_FALLBACK = "Older messages not loaded · close the search to load them"


def passive_named(page: Page, name: str) -> str:
    narrow = bool(page.evaluate("() => window.matchMedia('(max-width: 480px)').matches"))
    return f"{'Not loaded' if narrow else 'Older messages not loaded'} · “{name}” at the top loads them"


def passive_words(page: Page) -> set[str]:
    return {passive_named(page, "Search before"), PASSIVE_FALLBACK}


# `#2867`: a passive seam whose stretch is measured says its count in either wording.
PASSIVE_COUNTED = re.compile(
    r"^(\d+\+? messages? not loaded · (“Search before” at the top loads them|close the search to load them)"
    r"|\d+\+? not loaded · “Search before” at the top loads them)$")


def passive_counted(text: str) -> bool:
    return bool(PASSIVE_COUNTED.match(text))


def passive_expected(page: Page, api: SearchIslandApi, hit: str, offering: bool) -> str:
    """`#2867`: the words the passive seam under far card `hit` says: its seeded count where the
    stretch is measured (the count standing in the words), else the uncounted wording. The count
    is the seeded messages between the seam's edges as they stand now."""
    raw = page.evaluate(FAR_SEAMS_JS)
    seam = next((one for one in raw["seams"] if str(one["hit"]) == hit and one["passive"]), None)
    if seam is None or not str(seam["count"]).isdigit():
        return passive_named(page, "Search before") if offering else PASSIVE_FALLBACK
    count = int(str(seam["count"]))
    if not offering:
        return f"{count} {'message' if count == 1 else 'messages'} not loaded · close the search to load them"
    narrow = bool(page.evaluate("() => window.matchMedia('(max-width: 480px)').matches"))
    opening = f"{count} not loaded" if narrow else f"{count} {'message' if count == 1 else 'messages'} not loaded"
    return f"{opening} · “Search before” at the top loads them"


# Each far card standing, with what stands next below it: [card id, kind, the seam's hit id].
PASSIVE_CENSUS_JS = """() => { const shown = (li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0;
  const out = [];
  for (const card of document.querySelectorAll('#discord-log > li[data-server-hit="card"]')) {
    if (!shown(card)) continue;
    let next = card.nextElementSibling; while (next && !shown(next)) next = next.nextElementSibling;
    const kind = !next ? 'none' : next.classList.contains('island-gap-passive') ? 'passive'
      : next.hasAttribute('data-hit-seam') ? 'seam' : next.hasAttribute('data-server-hit') ? 'card' : 'row';
    out.push([card.getAttribute('data-id'), kind, next ? next.getAttribute('data-hit-seam') : null]); }
  return out; }"""
# Each standing passive seam's words as drawn (one opening of the two shows).
PASSIVE_TEXTS_JS = """() => [...document.querySelectorAll('#discord-log > li.island-gap-passive')]
  .filter((li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0)
  .map((li) => [li.getAttribute('data-hit-seam'), (li.querySelector('.island-gap-passive-text')?.innerText || '').trim()])"""
# Why a passive seam would read as a control: a button or focusable in its words, a role or tab stop, taking focus,
# a pointer cursor. [hit id, reasons] for each that does. (The "N unmatched messages" line a
# search puts on a seam, `#2502`, is that stretch's own control, not the seam's: not judged here.
# `#2867`: the seam stands in a blank one medium message tall, but its words are plain centred text:
# height alone is not a target; the tap leg below proves a tap on it does nothing.)
PASSIVE_CONTROL_JS = """() => { const out = [];
  for (const li of document.querySelectorAll('#discord-log > li.island-gap-passive')) {
    if (li.getClientRects().length === 0) continue; const why = [];
    const words = li.querySelector(':scope > .island-gap-passive-words');
    if (!words) { out.push([li.getAttribute('data-hit-seam'), 'no words']); continue; }
    if (words.querySelector('button, a[href], input, select, textarea, [tabindex], [role], [contenteditable]')) why.push('a control in its words');
    if (li.hasAttribute('role') || li.tabIndex >= 0) why.push(`role ${li.getAttribute('role')} tabindex ${li.getAttribute('tabindex')}`);
    li.focus(); if (document.activeElement === li) why.push('takes focus');
    if (getComputedStyle(words).cursor === 'pointer') why.push('a pointer cursor');
    if (why.length) out.push([li.getAttribute('data-hit-seam'), why.join(', ')]); }
  return out; }"""
# A passive seam wholly on screen, uncovered: [hit id, x, y] of its middle, or null.
PASSIVE_SPOT_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  for (const li of document.querySelectorAll('#discord-log > li.island-gap-passive')) {
    if (li.classList.contains('search-hidden') || li.getClientRects().length === 0) continue; const r = li.getBoundingClientRect();
    if (r.top < b.top + 60 || r.bottom > foot - 60) continue; const x = r.left + r.width / 2, y = r.top + r.height / 2;
    const hit = document.elementFromPoint(x, y); if (!hit || !li.contains(hit)) continue;
    return [li.getAttribute('data-hit-seam'), x, y]; }
  return null; }"""


def passive_seams(page: Page, api: SearchIslandApi, label: str, touch: bool, scene: str) -> str:
    """`#2503 far-card-not-islandable-no-seam` (liaisons 1324, 1325): a far card that cannot stand as an island (a far
    thread reply in Main with "in threads" on; every far card on a chat service without threads) stands on a PASSIVE
    seam, never on the held rows: under each such card a muted line, no control (nothing inside to press or focus, no
    role, no pointer, not thumb-tall), and a tap on it does nothing (no read asked, the reader 0.00 px); R4's fifty
    cards keep fifty seams. Its words, both ways: while the step back at the list's head is drawn offering to search
    further back, the seam names it by its own name ("Search before"); while it is not (a walk further back under way,
    its reads held), the seam says to close the search instead; and after the walk, each seam that names it again
    finds it drawn so."""
    if scene == "threads-reply":
        # "in threads" on: the far reply joins the cards, the newest of them.
        page.evaluate("() => document.getElementById('search-bucket-threads').click()")
        browser_waits.wait_until(page, f"() => ({CARDS_JS})() === {len(HIT_INDEXES)}",
                                 f"{label}: with in-threads on, the far reply did not join the cards")
        settle(page)
    census = page.evaluate(PASSIVE_CENSUS_JS)
    cards = [str(one[0]) for one in census]
    passive = {REPLY_ID} if scene == "threads-reply" else set(cards)
    check(len(cards) == len(HIT_INDEXES), f"{label}: {len(cards)} far cards stand, not {len(HIT_INDEXES)}")
    check(scene != "threads-reply" or REPLY_ID in cards, f"{label}: the far reply {REPLY_ID} is not among the cards")
    seams = int(page.evaluate("() => document.querySelectorAll('#discord-log > li[data-hit-seam]').length"))
    check(seams == len(HIT_INDEXES), f"{label}: {seams} seams stand among the {len(HIT_INDEXES)} far cards (R4: one each)")
    wrong = [one for one in census
             if one[1] != ("passive" if str(one[0]) in passive else "seam") or str(one[2]) != str(one[0])]
    check(not wrong, f"{label}: not every far card stands on its own seam, passive where it cannot be an island: {wrong[:4]}")
    check(page.evaluate(NEWEST_CARD_NEXT_JS) is None and not page.evaluate(TOUCHING_JS),
          f"{label}: a far card stands directly on a held row ({page.evaluate(NEWEST_CARD_NEXT_JS)!r}, {page.evaluate(TOUCHING_JS)})")
    controls = page.evaluate(PASSIVE_CONTROL_JS)
    check(not controls, f"{label}: a passive seam reads as a control: {controls[:3]}")
    # Its words while the step back offers to search further back: it names that control, which is drawn so.
    step_back = page.evaluate(STEP_BACK_JS)
    texts = page.evaluate(PASSIVE_TEXTS_JS)
    named = passive_named(page, "Search before")
    check(isinstance(step_back, str) and step_back.startswith("Search before"),
          f"{label}: the step back says {step_back!r}, not an offer to search further back")
    check(len(texts) == len(passive) and all(text == passive_expected(page, api, str(hit), True) for hit, text in texts),
          f"{label}: the passive seams say {sorted({text for _, text in texts})}, not {named!r} (or its counted form)")
    counted_passive = check_far_seams(page, api, label, "passive seams")
    # A tap on one: nothing asked, nothing moved, nothing focused.
    spot = page.evaluate(PASSIVE_SPOT_JS)
    if spot is None:
        page.evaluate("""() => { const li = document.querySelector('#discord-log > li.island-gap-passive:not(.search-hidden)');
          if (li) li.scrollIntoView({block: 'center'}); }""")
        stand_still(page, f"{label}: the list never stood still after bringing a passive seam into view")
        spot = page.evaluate(PASSIVE_SPOT_JS)
    check(isinstance(spot, list), f"{label}: no passive seam stood uncovered on screen to tap")
    assert isinstance(spot, list)
    seam_id = str(spot[0])
    before_top = page.evaluate(TOP_JS, seam_id)
    asked = (api.count("grow"), len(api.searches), api.count("older"))
    tap_at(page, (float(spot[1]), float(spot[2])), touch)
    frames(page, 6)
    quiet(page)
    after_top = page.evaluate(TOP_JS, seam_id)
    moved = abs(float(after_top) - float(before_top))
    check(rule_370(moved), f"{label}: a tap on far card {seam_id}'s passive seam moved the card {moved:.2f} px")
    check((api.count("grow"), len(api.searches), api.count("older")) == asked,
          f"{label}: a tap on a passive seam asked something (grow, search, older: {asked} -> "
          f"{(api.count('grow'), len(api.searches), api.count('older'))})")
    focused = page.evaluate("() => !!document.activeElement && !!document.activeElement.closest('li.island-gap-passive')")
    check(not focused, f"{label}: a tap on a passive seam focused it")
    # The step back not drawn so (a walk further back under way, its reads held): every passive seam says to close the
    # search instead.
    api.older_open.clear()
    older = api.count("older")
    page.evaluate("() => document.getElementById('load-older').click()")
    wait_asked(page, api, "older", older)
    frames(page, 4)
    walking = page.evaluate(STEP_BACK_JS)
    texts_walking = page.evaluate(PASSIVE_TEXTS_JS)
    check(not (isinstance(walking, str) and walking.startswith("Search before")),
          f"{label}: with a walk further back under way the step back still says {walking!r}")
    check(texts_walking != [] and all(text == passive_expected(page, api, str(hit), False) for hit, text in texts_walking),
          f"{label}: with the step back saying {walking!r}, the passive seams say {sorted({t for _, t in texts_walking})}, not "
          f"{PASSIVE_FALLBACK!r} (or its counted form)")
    api.older_open.set()
    browser_waits.wait_until(page, """() => { const b = document.getElementById('load-older');
      return !b || b.hidden || !/^(Fetching|Stopping)/.test(b.textContent.trim()); }""", f"{label}: the walk further back never ended")
    settle(page)
    # After it, both ways again, whatever the walk loaded: a seam naming the step back finds it drawn so, and one
    # saying to close the search finds it not.
    after = page.evaluate(STEP_BACK_JS)
    texts_after = page.evaluate(PASSIVE_TEXTS_JS)
    offering = isinstance(after, str) and after.startswith("Search before")
    check(all(text == passive_expected(page, api, str(hit), offering) for hit, text in texts_after),
          f"{label}: after the walk the step back says {after!r} and the passive seams say {sorted({t for _, t in texts_after})}")
    # And none says "not loaded" over a stretch the walk loaded: a passive seam stands only under a card older than the
    # oldest row the list now holds.
    by_id = {str(row["id"]): row for row in api.search_rows()}
    held_now = [api.ms_of(by_id[one]) for one in page.evaluate(HELD_IDS_JS) if one in by_id]
    oldest_now = min(held_now) if held_now else None
    stale = [one for one, _ in texts_after if oldest_now is not None and str(one) in by_id and api.ms_of(by_id[str(one)]) >= oldest_now]
    check(not stale, f"{label}: after the walk (the list holding back to {oldest_now}) passive seams still say not loaded under "
          f"cards {stale[:5]} inside what is loaded")
    return (f"{scene} (#2503): {len(cards)} far cards, {seams} seams, {len(passive)} of them passive (under "
            f"{'the far reply' if scene == 'threads-reply' else 'every card'}), none a control, none on a held row; their words "
            f"{named!r} with the step back saying {step_back!r}, {PASSIVE_FALLBACK!r} with it saying {walking!r}; a tap on "
            f"{seam_id}'s moved it {moved:.2f} px and asked nothing; after the walk ({after!r}) {len(texts_after)} passive "
            f"seam(s) stood, worded to match; every far seam in a one-medium-message blank, {counted_passive} of them counted")


def reader_scroll(page: Page, touch: bool, dy: float) -> None:
    """The reader's own scroll toward older rows: a swipe on the phone, the wheel over the list at a desk. It ends when
    the list stands still, so what the walk reads next is where the reader's scroll left them."""
    if touch:
        touch_scroll(page, dy)
    else:
        x, y = page.evaluate("""() => { const r = document.getElementById('scroll-area').getBoundingClientRect();
          return [r.left + r.width / 2, r.top + r.height / 2]; }""")
        page.mouse.move(x, y)
        page.mouse.wheel(0, -dy)
    frames(page, 3)
    quiet(page)
    stand_still(page, "the list never stood still for five frames after the reader's scroll")


def stand_still(page: Page, failure: str, target: str = "") -> None:
    """`#2538`, `#2545`: wait until the list stands still: its place (and `target`'s seam, where one is named) unchanged
    for five frames, a condition with no clock. A starved host can turn the walk's own swipe into a fling that is still
    moving when the next step reads the list: `#2545`'s capped runs caught a 90 px swipe flinging on 1200 px, with the
    walk's "before" read taken mid-fling (the reader's row then "moved" 26 px through a read that held it), and a far
    card picked from a moving list that had flown off screen by its tap."""
    for _ in range(40):
        if page.evaluate(STILL_JS, [target, 5, 600]):
            return
    check(False, failure)


# The far cards whose own seam stands wholly on screen and uncovered (a tap on it scrolls nothing), bottom first.
TAPPABLE_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  const out = []; for (const seam of document.querySelectorAll('#discord-log > li[data-hit-seam]')) {
    if (seam.classList.contains('search-hidden') || seam.getClientRects().length === 0) continue; const r = seam.getBoundingClientRect();
    const id = seam.getAttribute('data-hit-seam'); const card = document.querySelector(`#discord-log > li[data-id="${id}"][data-server-hit="card"]`);
    if (!card || r.top < b.top + 60 || r.bottom > foot - 60) continue;
    // Not under anything floating over the list (the dock, the list's tools, the composer): the tap lands on it.
    const button = seam.querySelector('button'); if (!button) continue; const c = button.getBoundingClientRect();
    const hit = document.elementFromPoint(c.left + c.width / 2, c.top + c.height / 2); if (!hit || !button.contains(hit)) continue;
    out.push([r.top, id]); }
  out.sort((x, y) => y[0] - x[0]); return out.map((one) => one[1]); }"""


# `#2507` (review F8): the row the scroll keeper holds right now, as it would capture it: [id, server-hit mark].
KEEPER_ANCHOR_JS = """() => { const mark = scrollKeeping.captureScroll(); const a = mark && mark.anchor;
  return a ? [a.getAttribute('data-id'), a.getAttribute('data-server-hit')] : null; }"""

# `#2507`: the message row drawn below the far card `id` (a card or a loaded row, never a seam): [id, top] or null.
BELOW_JS = """(id) => { const card = document.querySelector(`#discord-log > li[data-id="${id}"][data-server-hit="card"]`); if (!card) return null;
  for (let one = card.nextElementSibling; one; one = one.nextElementSibling) {
    if (!one.hasAttribute('data-id') || one.classList.contains('search-hidden') || one.getClientRects().length === 0) continue;
    return [one.getAttribute('data-id'), one.getBoundingClientRect().top]; }
  return null; }"""


# `#2547`: the bucket chip panel's box, its chips' boxes, and points on its own background (inset 8 px, clear of every
# chip): the corners and the middles of its two sides. Null while the panel is down.
PANEL_JS = """() => { const row = document.getElementById('search-bucket-row'); if (!row || row.hidden || row.getClientRects().length === 0) return null;
  const r = row.getBoundingClientRect(); const chips = [...row.querySelectorAll('.search-bucket-chip')].filter((c) => !c.hidden && c.getClientRects().length > 0)
    .map((c) => { const b = c.getBoundingClientRect(); return [b.left, b.top, b.right, b.bottom]; });
  const mid = (r.top + r.bottom) / 2; const xs = [r.left + 8, r.right - 8]; const ys = [r.top + 8, mid, r.bottom - 8];
  const points = []; for (const x of xs) for (const y of ys) {
    if (!chips.some(([l, t, rr, b]) => x >= l - 2 && x <= rr + 2 && y >= t - 2 && y <= b + 2)) points.push([x, y]); }
  return { box: [r.left, r.top, r.right, r.bottom], mid, chips: chips.length, points }; }"""
# `#2547`: what a tap at each point lands on: "panel" (the chip panel's own box, not a chip), "chip", or the element hit.
PANEL_HITS_JS = """(points) => { const row = document.getElementById('search-bucket-row');
  return points.map(([x, y]) => { const hit = document.elementFromPoint(x, y); if (!hit) return 'nothing';
    if (hit.closest('.search-bucket-chip')) return 'chip'; if (row.contains(hit)) return 'panel';
    const li = hit.closest('#discord-log > li'); return `${hit.tagName}.${String(hit.className).slice(0, 30)}${li ? ` in ${li.getAttribute('data-id') || 'seam ' + (li.getAttribute('data-hit-seam') || '')}` : ''}`; }); }"""
# `#2547`: the far card standing whose seam is lowest on screen, and the move that puts its seam's button at `y`.
COVER_PICK_JS = """(y) => { const seams = [...document.querySelectorAll('#discord-log > li[data-hit-seam]')]
    .filter((one) => !one.classList.contains('search-hidden') && one.getClientRects().length > 0 && one.querySelector('button'))
    .map((one) => { const b = one.querySelector('button').getBoundingClientRect(); return [one.getAttribute('data-hit-seam'), (b.top + b.bottom) / 2]; })
    .filter(([, at]) => at > y); if (!seams.length) return null; seams.sort((a, b) => a[1] - b[1]);
  const [id, at] = seams[Math.min(1, seams.length - 1)]; return [id, at - y]; }"""
# `#2547`: the seam button of far card `id`, as [left, top, right, bottom], or null.
SEAM_BOX_JS = """(id) => { const b = document.querySelector(`#discord-log > li[data-hit-seam='${id}'] button`); if (!b) return null;
  const r = b.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom]; }"""
# `#2502` (liaison 1247): while a search stands, every hidden held message is said exactly once. The counts of the
# "N unmatched messages" lines standing, plus the messages of the held rows shown, are the messages held.
COUNTS_JS = """() => { const rows = [...document.querySelectorAll('#discord-log > li[data-id]')]
    .filter((li) => !li.hasAttribute('data-server-hit') && !li.hasAttribute('data-card'));
  const weight = (li) => Math.max(1, (li.getAttribute('data-ids') || '').split(/[\\s,]+/).filter(Boolean).length);
  const held = rows.reduce((sum, li) => sum + weight(li), 0);
  const shown = rows.filter((li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0).reduce((sum, li) => sum + weight(li), 0);
  let said = 0; let lines = 0; const misplaced = [];
  const standsNext = (from, below) => { let one = below ? from.nextElementSibling : from.previousElementSibling;
    while (one && !one.getClientRects().length) one = below ? one.nextElementSibling : one.previousElementSibling; return one; };
  for (const line of document.querySelectorAll('#discord-log .row-seam')) { if (!line.getClientRects().length) continue;
    const m = /(\\d+)\\s+unmatched/.exec(line.textContent || ''); if (!m) continue; said += Number(m[1]); lines += 1;
    // A line said is a line the reader can see: in its own room against the row (or seam) it belongs to, just
    // below its foot or above its head, and clear of the next thing standing on that side.
    const host = line.parentElement; const below = line.classList.contains('row-seam-below');
    const l = line.getBoundingClientRect(); const h = host.getBoundingClientRect(); const next = standsNext(host, below);
    const n = next ? next.getBoundingClientRect() : null;
    const placed = (below ? Math.abs(l.top - h.bottom) <= 3 : Math.abs(l.bottom - h.top) <= 3) && l.height > 0
      && (!n || (below ? l.bottom <= n.top + 1 : l.top >= n.bottom - 1));
    if (!placed) misplaced.push(`${m[1]} on ${host.getAttribute('data-id') || 'seam ' + (host.getAttribute('data-hit-seam') || host.className)}`
      + ` at ${Math.round(l.top)}..${Math.round(l.bottom)} (its row ${Math.round(h.top)}..${Math.round(h.bottom)}`
      + `${n ? ', next ' + Math.round(n.top) + '..' + Math.round(n.bottom) : ''})`); }
  const standing = [...document.querySelectorAll('#discord-log > li')].filter((li) => (li.getAttribute('data-server-hit') === 'card'
    || li.hasAttribute('data-hit-seam') || li.hasAttribute('data-island-gap')) && li.getClientRects().length > 0).length;
  return { held, shown, said, lines, standing, misplaced }; }"""

# `#2502`: the unmatched lines a seam carries (a far card's or an island's), with where to tap each and whether it stands
# wholly in view below the search bar's foot, as `SEAM_SPOT_JS` judges a seam.
LINE_SPOTS_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  let bar = b.top; for (const one of document.querySelectorAll('#search-float, #search-float *, #search-bucket-row, #search-bucket-row *')) {
    if (one.getClientRects().length === 0) continue; const box = one.getBoundingClientRect();
    if (box.bottom > bar && box.top < b.top + a.clientHeight / 2) bar = box.bottom; }
  const lines = [...document.querySelectorAll('#discord-log > li.island-gap > .row-seam')]
    .filter((l) => l.getClientRects().length && /\\d+\\s+unmatched/.test(l.textContent || ''));
  return { bar, foot, lines: lines.map((l) => { const r = l.getBoundingClientRect(); const x = r.left + r.width / 2; const y = r.top + r.height / 2;
    const hit = document.elementFromPoint(x, y); const host = l.parentElement;
    return { x, y, top: r.top, bottom: r.bottom, said: Number(/(\\d+)\\s+unmatched/.exec(l.textContent)[1]),
      seam: host.getAttribute('data-hit-seam') || host.getAttribute('data-island-gap') || '', hostTop: host.getBoundingClientRect().top,
      at: [...host.parentElement.children].indexOf(host), below: l.classList.contains('row-seam-below'),
      inView: r.top >= bar && r.bottom <= foot, tappable: !!hit && l.contains(hit) }; }) }; }"""


# How many times a walk found nothing standing in the list to carry a line (no held row shown, no far card or seam).
EMPTY_LISTS: list[str] = []


def check_counts(page: Page, label: str, where: str) -> dict[str, int]:
    """`#2502` (liaison 1247): the unmatched lines' counts plus the shown held rows are the held rows, and each line
    counted stands where the reader sees it, in its own room beside the row or seam it belongs to. With nothing
    standing in the list at all (no held row shown, no far card or seam), no line has a place to stand, and none is
    said: that state is recorded (`EMPTY_LISTS`), not passed over."""
    settle(page)
    frames(page, 2)
    raw = page.evaluate(COUNTS_JS)
    misplaced = [str(one) for one in raw.pop("misplaced")]
    got = {k: int(v) for k, v in raw.items()}
    check(not misplaced, f"{label}: {where}: an unmatched line is said where the reader cannot see it: {'; '.join(misplaced[:3])}")
    if got["shown"] == 0 and got["standing"] == 0:
        check(got["said"] == 0, f"{label}: {where}: nothing stands in the list, yet lines say {got['said']}")
        EMPTY_LISTS.append(f"{label}: {where} ({got['held']} held)")
        return got
    check(got["said"] + got["shown"] == got["held"],
          f"{label}: {where}: the unmatched lines say {got['said']} and {got['shown']} held messages are shown, but "
          f"{got['held']} are held ({got['lines']} lines)")
    return got


def press_seam_line(page: Page, label: str, touch: bool, where: str) -> str:
    """`#2502` (liaison 1247, (a)): a line a seam carries is pressable, and a press opens its stretch. The first seam-carried
    line is brought wholly into view (as `to_middle` does: the list put there, then a scroll of the reader's own) and
    tapped where the reader sees it; the rows it said are shown, the other lines keep their counts, and the invariant
    holds after it. What stood just above the stretch holds its place through the press, within 0.5 px (rule 370):
    `#2552` made the press hold the pressed line's place, and liaison 1250 asks whichever of the two lands second to
    assert it. The line is read and the place measured only on a still list (`#2544`: a fling still running at a
    measure reads as the page's move). Answers a note."""
    stand_still(page, f"{label}: {where}: the list never stood still for five frames before the line press")
    spots = page.evaluate(LINE_SPOTS_JS)
    check(bool(spots["lines"]), f"{label}: {where}: no seam carries an unmatched line (a hidden stretch beside a far card's seam)")
    pick = next((one for one in spots["lines"] if one["inView"]), None)
    moved_list = pick is None
    if pick is None:
        first = spots["lines"][0]
        # As `to_middle`: the list put there, then a scroll of the reader's own, so the place is theirs.
        quiet(page)
        page.evaluate("(by) => { const a = document.getElementById('scroll-area'); a.scrollTop += by; a.dispatchEvent(new Event('scroll')); }",
                      first["y"] - (spots["bar"] + spots["foot"]) / 2)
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
        stand_still(page, f"{label}: {where}: the list never stood still for five frames after bringing the line into view")
        spots = page.evaluate(LINE_SPOTS_JS)
        pick = next((one for one in spots["lines"] if one["at"] == first["at"]), None)
    check(pick is not None and pick["inView"] and pick["tappable"],
          f"{label}: {where}: the unmatched line on seam {pick['seam'] if pick else '?'} does not stand wholly in view and "
          f"tappable below the bar ({pick})")
    assert pick is not None
    before = page.evaluate(COUNTS_JS)
    room = "() => { const a = document.getElementById('scroll-area'); return [a.scrollTop, a.scrollHeight - a.clientHeight]; }"
    room_before = page.evaluate(room)
    # What stands just above the stretch the press opens (the seam itself for a line below it, else the thing standing
    # before the seam) is where the reader's eye is; it is measured across the press.
    above = page.evaluate_handle("""([at, below]) => { const host = document.getElementById('discord-log').children[at]; if (below) return host;
      let one = host.previousElementSibling; while (one && !one.getClientRects().length) one = one.previousElementSibling; return one; }""",
                                 [pick["at"], pick["below"]]).as_element()
    check(above is not None, f"{label}: {where}: nothing stands just above the stretch of the line on seam {pick['seam']}")
    assert above is not None
    above_box = above.bounding_box()
    tap_at(page, (float(pick["x"]), float(pick["y"])), touch)
    settle(page)
    frames(page, 4)
    after = page.evaluate(COUNTS_JS)
    check(after["shown"] == before["shown"] + pick["said"] and after["said"] == before["said"] - pick["said"],
          f"{label}: {where}: pressing the line that said {pick['said']} on seam {pick['seam']} showed "
          f"{after['shown'] - before['shown']} held messages and left the lines saying {after['said']} (they said {before['said']})")
    check_counts(page, label, f"{where}, after pressing the line on seam {pick['seam']}")
    after_box = above.bounding_box()
    check(above_box is not None and after_box is not None,
          f"{label}: {where}: what stood just above the stretch of the line on seam {pick['seam']} has no box (before {above_box}, "
          f"after {after_box})")
    assert above_box is not None and after_box is not None
    shift = abs(after_box["y"] - above_box["y"])
    room_after = page.evaluate(room)
    check(rule_370(shift), f"{label}: {where}: pressing the line that said {pick['said']} on seam {pick['seam']} moved what stood "
          f"just above its stretch {shift:.2f} px (rule 370: at most 0.5; the list's position {room_before[0]:.0f} of "
          f"{room_before[1]:.0f} before, {room_after[0]:.0f} of {room_after[1]:.0f} after)")
    return (f"pressed the unmatched line on seam {pick['seam']} ({'brought into view first' if moved_list else 'in view'}): "
            f"its {pick['said']} messages shown, the lines then said {after['said']}; what stood just above the stretch moved "
            f"{shift:.2f} px (rule 370, #2552)")


# `#2551 search-fill-unfiltered`: every island gap seam in the list: whether it stands (shown, not merged into the seam
# before it), the message shown just before it, the far card standing just after it (before any shown row), where to tap
# its line, and whether a tap there lands on it; with the bar's foot, the list's middle and its foot.
ISLAND_SEAMS_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  let bar = b.top; for (const one of document.querySelectorAll('#search-float, #search-float *, #search-bucket-row, #search-bucket-row *')) {
    if (one.getClientRects().length === 0) continue; const box = one.getBoundingClientRect();
    if (box.bottom > bar && box.top < b.top + a.clientHeight / 2) bar = box.bottom; }
  const shown = (li) => li.getClientRects().length > 0 && !li.classList.contains('search-hidden');
  const kids = [...document.getElementById('discord-log').children];
  const seams = []; kids.forEach((li, at) => { if (!li.hasAttribute('data-island-gap')) return;
    const standing = shown(li) && !li.hasAttribute('data-seam-merged');
    let prev = null; for (let i = at - 1; i >= 0; i -= 1) if (kids[i].hasAttribute('data-id') && shown(kids[i])) { prev = kids[i].getAttribute('data-id'); break; }
    let card = null; for (let i = at + 1; i < kids.length; i += 1) { const one = kids[i]; if (!one.hasAttribute('data-id') || !shown(one)) continue;
      if (one.getAttribute('data-server-hit') === 'card') card = one.getAttribute('data-id'); break; }
    const button = li.querySelector('button'); const r = (button || li).getBoundingClientRect(); const x = r.left + r.width / 2; const y = r.top + r.height / 2;
    const hit = button && standing ? document.elementFromPoint(x, y) : null;
    seams.push({ key: li.getAttribute('data-island-gap'), standing, hidden: li.classList.contains('search-hidden'), prev, card, x, y,
      top: r.top, bottom: r.bottom, tappable: !!hit && button.contains(hit) }); });
  return { bar, foot, middle: b.top + a.clientHeight / 2, seams }; }"""
# `#2551`: resolves once the list's scroll position and island seam `key` have stood still for `still` frames running, or
# false after `limit` frames (as `STILL_JS` for a far card's seam): a condition, no clock.
ISLAND_STILL_JS = """([key, still, limit]) => new Promise((done) => { const a = document.getElementById('scroll-area');
  const at = () => { const s = document.querySelector(`#discord-log > li[data-island-gap='${key}']`);
    return `${a.scrollTop}|${s ? Math.round(s.getBoundingClientRect().top * 10) : 'none'}`; };
  let last = at(); let run = 0; let seen = 0;
  const step = () => { const now = at(); run = now === last ? run + 1 : 0; last = now; seen += 1;
    if (run >= still) done(true); else if (seen >= limit) done(false); else requestAnimationFrame(step); };
  requestAnimationFrame(step); })"""
# `#2551`: the ids of every held message (each row's own, a gathered row's all), and of those shown.
# `#2551`: what the scroll keeper's anchor is, in words: a message's id, or the seam it is.
ANCHOR_NAME_JS = """(el) => el.getAttribute('data-id') || (el.hasAttribute('data-hit-seam') ? `far card ${el.getAttribute('data-hit-seam')}'s seam`
  : el.hasAttribute('data-island-gap') ? `island seam ${el.getAttribute('data-island-gap')}` : `${el.tagName}.${el.className}`)"""
HELD_SHOWN_JS = """() => { const ids = (li) => (li.getAttribute('data-ids') || li.getAttribute('data-id') || '').split(/[\\s,]+/).filter(Boolean);
  const rows = [...document.querySelectorAll('#discord-log > li[data-id]')].filter((li) => !li.hasAttribute('data-server-hit') && !li.hasAttribute('data-card'));
  return { held: rows.flatMap(ids), shown: rows.filter((li) => li.getClientRects().length > 0 && !li.classList.contains('search-hidden')).flatMap(ids) }; }"""


def island_seam_in_view(page: Page, key: str, touch: bool, label: str, where: str, fill_held: bool = False) -> tuple[float, float]:
    """`#2551`: island seam `key` brought into the reader's view below the list's middle, so its fill comes toward the reader
    (islandview `sideTowardReader`: the reader stands on its older side): the list put there, then a scroll of the reader's
    own (as `to_middle`), then the list standing still. Answers where to tap it, checked wholly in view and tappable.

    `#2673`: the positioning scroll can itself start a fill of a seam standing in the band (an `around` read of 50 rows),
    which lands after the list first stands still and stands the seam about 950 px lower, below the rows it inserted. So
    each attempt waits for the channel's reads to land and for the list to stand still again before judging, and when a
    fill it started has moved the seam out of view, positions it again (conditions only; the failure names every attempt).
    `fill_held`: the scene holds the seam's fill at the fake server on purpose (late_fill: it must answer only once the
    words and Mine are in), so it cannot land here and is not waited for."""
    attempts: list[str] = []
    for attempt in range(3):
        state = page.evaluate(ISLAND_SEAMS_JS)
        seam = next((one for one in state["seams"] if one["key"] == key), None)
        check(seam is not None, f"{label}: {where}: island seam {key} is not drawn"
              + (f" (after {len(attempts)} attempt(s): {'; '.join(attempts)})" if attempts else ""))
        assert seam is not None
        # Where it should end: a third of the way from the middle to the foot. The reader's own scroll (toward older
        # rows) carries the list down about 120 px, so the list is put that much higher first.
        target = state["middle"] + (state["foot"] - state["middle"]) / 3
        quiet(page)
        page.evaluate("(by) => { const a = document.getElementById('scroll-area'); a.scrollTop += by; "
                      "a.dispatchEvent(new Event('scroll')); }", seam["y"] - (target - 120))
        frames(page, 3)
        quiet(page)
        reader_scroll(page, touch, 120)
        for _ in range(40):
            if page.evaluate(ISLAND_STILL_JS, [key, 5, 600]):
                break
        else:
            check(False, f"{label}: {where}: the list never stood still for five frames before the tap on island seam {key}")
        # `#2673`: a fill the positioning started lands after the first stillness; wait for it, then for stillness again.
        if not fill_held:
            browser_waits.wait_channel_reads_settled(page, f"{label}: {where}: the reads the positioning of island seam {key} "
                                                     "started")
            for _ in range(40):
                if page.evaluate(ISLAND_STILL_JS, [key, 5, 600]):
                    break
            else:
                check(False, f"{label}: {where}: the list never stood still for five frames after the reads around island "
                      f"seam {key} landed")
        state = page.evaluate(ISLAND_SEAMS_JS)
        seam = next((one for one in state["seams"] if one["key"] == key), None)
        if seam is not None and seam["standing"] and seam["tappable"] and seam["top"] >= max(state["bar"], state["middle"]) \
                and seam["bottom"] <= state["foot"]:
            return float(seam["x"]), float(seam["y"])
        attempts.append(f"attempt {attempt + 1}: {seam}; the bar's foot {state['bar']:.1f}, the middle "
                        f"{state['middle']:.1f}, the list's foot {state['foot']:.1f}")
    check(False, f"{label}: {where}: island seam {key} does not stand wholly in view below the list's middle, tappable, "
          f"after {len(attempts)} attempts: {' | '.join(attempts)}")
    raise AssertionError("unreachable")


# `#2551`: the owner's filter state, pressed round until the author filter reads `value` (Everyone -> Mine -> Theirs).
def choose_author(page: Page, label: str, value: str) -> None:
    for _ in range(3):
        if page.evaluate("() => document.getElementById('author-filter').getAttribute('data-author')") == value:
            break
        page.click("#author-filter")
        frames(page, 3)
    browser_waits.wait_until(page, f"() => document.getElementById('author-filter').getAttribute('data-author') === '{value}'",
                             f"{label}: the author filter did not turn to {value}")
    browser_waits.wait_until(page, "() => document.getElementById('author-filter-chip').hidden", f"{label}: the author chip did not go")
    settle(page)


def late_fill(page: Page, api: SearchIslandApi, label: str, touch: bool) -> str:
    """`#2551 search-fill-unfiltered` (liaison 1261, #2551a): a fill that lands while a search stands lands filtered. With
    Mine chosen, one of the owner's far cards is grown into an island; the search is closed (the island stays, its gap
    seam standing) and the reader goes to the seam, which asks its fill (by reaching it, else a tap) with the read held;
    the words are typed again with Mine still chosen, and only
    then the read answers. None of the rows it brought that Mine hides may stand, and the reader's row (the scroll
    keeper's anchor) holds within rule 370. Answers a note."""
    mine = {str(api.messages[i]["id"]) for i in MINE_HITS}
    choose_author(page, label, "mine")
    api.hold.set()
    settle(page)
    api.hold.clear()
    to_middle(page, touch)
    target = tappable_card(page)
    check(target is not None, f"{label}: no far card's seam stood wholly on screen to grow")
    assert target is not None
    asked = api.count("grow")
    tap_still(page, target, touch, label, api)
    wait_asked(page, api, "grow", asked)
    api.hold.set()
    wait_grown(page, target, label)
    settle(page)
    frames(page, 4)
    # The search closed: the grown hit's island stays, and its gap seam stands in the list.
    page.keyboard.press("Escape")
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not close")
    frames(page, 6)
    settle(page)
    standing = [one for one in page.evaluate(ISLAND_SEAMS_JS)["seams"] if one["standing"]]
    check(bool(standing), f"{label}: the grown island has no gap seam standing once the search closed")
    key = str(standing[0]["key"])
    # The reader goes to the seam: with no search standing, reaching it asks its fill (R2, `onScroll`); where that has
    # not happened by the time it stands still in view, the reader taps it. Its read is held while they search again.
    asked = api.count("around")
    api.hold.clear()
    spot = island_seam_in_view(page, key, touch, label, "the search closed", fill_held=True)
    frames(page, 3)
    how = "reached by the reader's scroll"
    if api.count("around") == asked:
        tap_at(page, spot, touch)
        wait_asked(page, api, "around", asked)
        how = "tapped"
    check(api.count("around") == asked + 1, f"{label}: island seam {key} ({how}) asked {api.count('around') - asked} around reads, not one")
    if not page.evaluate("() => { const f = document.getElementById('search-field'); return !!f && f.getClientRects().length > 0; }"):
        page.click("#search-toggle")
    page.fill("#search-field", WORD)
    browser_waits.wait_until(page, f"() => ({STANDING_CARDS_JS})().length > 0", f"{label}: the far cards did not stand again")
    choose_author(page, label, "mine")
    frames(page, 4)
    held_el = page.evaluate_handle("() => { const mark = scrollKeeping.captureScroll(); return mark && mark.anchor; }").as_element()
    check(held_el is not None, f"{label}: the scroll keeper holds nothing before the late fill lands")
    assert held_el is not None
    reading = str(page.evaluate(ANCHOR_NAME_JS, held_el))
    reading_box = held_el.bounding_box()
    before = page.evaluate(HELD_SHOWN_JS)
    # The read answers now, with the words in and Mine chosen.
    api.hold.set()
    browser_waits.wait_until(page, f"() => ({HELD_SHOWN_JS})().held.length > {len(before['held'])}",
                             f"{label}: the fill of island seam {key} never landed")
    settle(page)
    frames(page, 4)
    after = page.evaluate(HELD_SHOWN_JS)
    new = set(after["held"]) - set(before["held"])
    shown_new = new & set(after["shown"])
    wrong = sorted(shown_new - mine, key=lambda one: (len(one), one))
    check(not wrong, f"{label}: a fill landing during the search (Mine chosen) brought {len(new)} rows, and {len(wrong)} that Mine "
          f"hides stand: {wrong[:8]}")
    still_there = bool(page.evaluate("(el) => el.isConnected", held_el))
    now_box = held_el.bounding_box() if still_there else None
    now_y = now_box["y"] if now_box else None
    if not still_there and reading.isdigit():
        # A far card the fill loaded gives way to its message's row: the reader's place is that row now.
        now_y = page.evaluate(HELD_TOP_JS, reading)
    moved = abs(float(now_y) - reading_box["y"]) if now_y is not None and reading_box else float("inf")
    check(rule_370(moved), f"{label}: the fill landing during the search moved the reader's row ({reading}) {moved:.2f} px")
    order = sorted(new, key=lambda one: (len(one), one))
    return (f"late-fill: island seam {key} {how} with the search closed, its read answering once the words and Mine were in: "
            f"{len(new)} rows brought ({order[0]}..{order[-1]}), {len(new) - len(shown_new)} hidden by Mine"
            f"{', shown: ' + ', '.join(sorted(shown_new, key=lambda one: (len(one), one))) if shown_new else ''}, none it hides "
            f"standing; the reader's row ({reading}) moved {moved:.2f} px")


def fill_island_seams(page: Page, api: SearchIslandApi, label: str, touch: bool, where: str, passes: set[str],
                      pairs: int = 1) -> str:
    """`#2551 search-fill-unfiltered`: while the search stands, an island's gap seam stands too, and a tap on it fills the
    stretch it stands for toward the reader. The rows a fill brings pass through the search's filter (`passes`: the ids
    it lets stand) like every other row: none it hides stands. The first standing island seam with a far card just after
    it (a collapsed pair: the card's own seam is merged into it) is tapped until the stretch between the message before it
    and that card is loaded, `pairs` times over (the next pair's seam is the same island's, narrowed). Each tap: one
    around read, rows brought, the reader's row (the scroll keeper's anchor) within rule 370, and the counts invariant.
    Answers a note."""
    said = []
    worst = 0.0
    anchors: list[str] = []
    brought = hidden = taps = 0
    filled: list[str] = []
    spans: list[str] = []
    # `#2584`: taps on a seam another seam was merged into (the pair stands as one, and the one standing is a live tap).
    kept_taps = 0
    for _ in range(pairs):
        state = page.evaluate(ISLAND_SEAMS_JS)
        standing = [one for one in state["seams"] if one["standing"]]
        check(bool(standing), f"{label}: {where}: no island gap seam stands while the search does ({len(state['seams'])} drawn, "
              f"{sum(1 for one in state['seams'] if one['hidden'])} hidden by the search): the stretch between two islands has no "
              "control to fill it")
        pick = next((one for one in standing if one["card"]), None)
        check(pick is not None, f"{label}: {where}: no standing island seam has a far card just after it ({standing})")
        assert pick is not None
        card, before_it = str(pick["card"]), str(pick["prev"])
        key = str(pick["key"])
        for tap in range(1, 4):
            spot = island_seam_in_view(page, key, touch, label, where)
            check_seam_pairs(page, label, f"{where}, before fill tap {tap} on island seam {key}")
            merges = page.evaluate(SEAM_PAIRS_JS)["merged"]
            kept_taps += any(keep == f"island {key}" for keep, _ in merges)
            # The row the scroll keeper holds at the tap (a message, or a seam standing at the list's head): the element
            # itself is measured across the fill.
            held_el = page.evaluate_handle("() => { const mark = scrollKeeping.captureScroll(); return mark && mark.anchor; }").as_element()
            check(held_el is not None, f"{label}: {where}: the scroll keeper holds nothing before the tap on island seam {key}")
            assert held_el is not None
            reading = str(page.evaluate(ANCHOR_NAME_JS, held_el))
            reading_box = held_el.bounding_box()
            ids_before = page.evaluate(HELD_SHOWN_JS)
            counts_before = page.evaluate(COUNTS_JS)
            asked = api.count("around")
            tap_at(page, spot, touch)
            wait_asked(page, api, "around", asked)
            check(api.count("around") == asked + 1, f"{label}: {where}: the tap on island seam {key} asked {api.count('around') - asked} "
                  "around reads, not one")
            browser_waits.wait_until(page, f"() => ({HELD_SHOWN_JS})().held.length > {len(ids_before['held'])}",
                                     f"{label}: {where}: the fill of island seam {key} landed nothing")
            settle(page)
            frames(page, 4)
            ids_after = page.evaluate(HELD_SHOWN_JS)
            new = set(ids_after["held"]) - set(ids_before["held"])
            shown_new = new & set(ids_after["shown"])
            wrong = sorted(shown_new - passes, key=lambda one: (len(one), one))
            check(not wrong, f"{label}: {where}: the fill of island seam {key} brought {len(new)} rows, and {len(wrong)} the search's "
                  f"filter hides stand: {wrong[:8]}")
            still_there = bool(page.evaluate("(el) => el.isConnected", held_el))
            now_box = held_el.bounding_box() if still_there else None
            now_y = now_box["y"] if now_box else None
            if not still_there and reading.isdigit():
                # A far card the fill loaded gives way to its message's row: the reader's place is that row now.
                now_y = page.evaluate(HELD_TOP_JS, reading)
            moved = abs(float(now_y) - reading_box["y"]) if now_y is not None and reading_box else float("inf")
            check(rule_370(moved), f"{label}: {where}: the fill of island seam {key} moved the reader's row ({reading}"
                  f"{'' if still_there else ', its card loaded as a row' if now_y is not None else ', taken out of the list'}) {moved:.2f} px")
            got = check_counts(page, label, f"{where}, after fill tap {tap} on island seam {key}")
            check_seam_pairs(page, label, f"{where}, after fill tap {tap} on island seam {key}")
            taps += 1
            order = sorted(new, key=lambda one: (len(one), one))
            spans.append(f"{order[0]}..{order[-1]}" + (f" (shown: {', '.join(sorted(shown_new, key=lambda one: (len(one), one)))})" if shown_new else ""))
            brought += len(new)
            hidden += len(new) - len(shown_new)
            worst = max(worst, moved)
            anchors.append(reading)
            said.append(f"{counts_before['said']}->{got['said']}")
            state = page.evaluate(ISLAND_SEAMS_JS)
            if not any(one["standing"] and one["card"] == card and one["prev"] == before_it for one in state["seams"]):
                filled.append(f"{before_it}..{card} in {tap} tap{'s' if tap > 1 else ''}")
                break
            # The same island's seam, narrowed: its key names its new edge.
            key = str(next(one for one in state["seams"] if one["standing"] and one["card"] == card)["key"])
        else:
            check(False, f"{label}: {where}: three taps on the island seam did not fill the stretch from {before_it} to far card {card}")
    return (f"filled the stretch between two islands {', '.join(filled)} by tapping its island seam (standing in the search) "
            f"toward the reader: {brought} rows brought in {taps} around reads ({'; '.join(spans)}), {hidden} of them hidden by the filter and said by the "
            f"lines (they said {', '.join(said)}), none it hides standing; the reader's row ({', '.join(dict.fromkeys(anchors))}) "
            f"moved at most {worst:.2f} px; {kept_taps} of the {taps} taps were on a seam a far card's seam was merged into (#2584)")


def bucket_chip(page: Page) -> str:
    """The Main bucket chip's words ("25 in main"), or "" while no chip stands (with no result anywhere the chip
    row stays down, `#1899`, its chips keeping their last words unseen)."""
    return str(page.evaluate("""() => { const chip = document.getElementById('search-bucket-main');
      return chip && !chip.hidden && chip.getClientRects().length > 0 ? chip.textContent || '' : ''; }""")).strip()


def filter_step(page: Page, label: str, button: str, attribute: str, value: str, cards: set[str], chip: str, what: str) -> None:
    """`#2507` (review F9): press a filter control until `attribute` reads `value`; the far cards standing are then
    exactly `cards`, each with its seam, and the Main chip's words start with `chip` ("" for no chip standing)."""
    page.click(button)
    browser_waits.wait_until(page, f"() => document.querySelector('{button}').getAttribute('{attribute}') === '{value}'",
                             f"{label}: {what}: {button} did not turn to {value}")
    if button == "#author-filter":
        browser_waits.wait_until(page, "() => document.getElementById('author-filter-chip').hidden", f"{label}: the author chip did not go")
    settle(page)
    standing = set(page.evaluate(STANDING_CARDS_JS))
    if standing != cards:
        # `#2603`: say whether a missing card is held as a row now (a fill that landed after the walk's snapshot).
        held_now = set(page.evaluate(HELD_IDS_JS))
        check(False, f"{label}: {what}: {len(standing)} far cards stand, not {len(cards)} "
              f"(extra {sorted(standing - cards)[:4]}, missing {sorted(cards - standing)[:4]}; "
              f"of the missing, held as rows now {sorted((cards - standing) & held_now)[:4]})")
    seams = set(page.evaluate(SEAM_IDS_JS))
    check(seams == standing, f"{label}: {what}: the seams stand for {sorted(seams ^ standing)[:4]} wrongly")
    said = bucket_chip(page)
    line = str(page.evaluate("() => document.getElementById('search-count').textContent || ''")).strip()
    check(said.startswith(chip) and (chip != "" or said == ""),
          f"{label}: {what}: the bucket chip says {said!r}, not {chip.strip() or 'nothing (no chip)'} (the count line {line!r})")
    check_counts(page, label, what)
    check_seam_pairs(page, label, what)


# `#2584 search-seam-merge-unwalked`: the seams in list order ("Messages not loaded": a far card's seam or an island's
# gap seam), read as `#2502`'s collapseSeams reads them. Anything loaded between two seams (a held row, shown or
# hidden, or a placed card) keeps them apart. Answers the pairs of standing seams with nothing loaded between them
# (`#2502`: never; they stand as one) and the pairs merged into one: [the one standing, the one merged into it].
SEAM_PAIRS_JS = """() => { const key = (li) => li.getAttribute('data-hit-seam') ? `card ${li.getAttribute('data-hit-seam')}`
    : `island ${li.getAttribute('data-island-gap') || li.getAttribute('data-gap-key') || '?'}`;
  const pairs = []; const merged = []; let last = null;
  for (const li of document.getElementById('discord-log').children) {
    if (li.hasAttribute('data-hit-seam') || li.hasAttribute('data-island-gap')) {
      const standing = !li.hidden && !li.classList.contains('search-hidden');
      if (!standing) continue;
      if (li.hasAttribute('data-seam-merged')) { merged.push([last ? key(last) : null, key(li)]); continue; }
      if (last) pairs.push([key(last), key(li)]);
      last = li; continue; }
    if (li.hasAttribute('data-id') || li.hasAttribute('data-server-hit')) last = null; }
  return { pairs, merged }; }"""

# `#2584`: the merged pairs each profile's walk saw, by state, for its report: a walk that never builds one proves nothing.
SEAM_MERGES: dict[str, list[str]] = {}


def check_seam_pairs(page: Page, label: str, what: str) -> None:
    """`#2584`: no two "Messages not loaded" seams stand with nothing loaded between them (they stand as one), and a
    seam merged into another has a standing seam just before it; the merges seen are kept for the report."""
    state = page.evaluate(SEAM_PAIRS_JS)
    check(not state["pairs"], f"{label}: {what}: seams stand with nothing loaded between them: {state['pairs'][:4]}")
    check(all(keep is not None for keep, _ in state["merged"]),
          f"{label}: {what}: a seam is merged into none standing before it: {state['merged'][:4]}")
    if state["merged"]:
        SEAM_MERGES.setdefault(label, []).append(f"{what}: {', '.join(f'{one} into {keep}' for keep, one in state['merged'][:3])}")


# `#2507`: the far cards' seams standing, by the card each grows.
SEAM_IDS_JS = """() => [...document.querySelectorAll('#discord-log > li[data-hit-seam]')]
  .filter((li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0).map((li) => li.getAttribute('data-hit-seam'))"""

# `#2507`: the far cards standing (drawn, not hidden by the filter), by id.
STANDING_CARDS_JS = """() => [...document.querySelectorAll('#discord-log > li[data-server-hit="card"]')]
  .filter((li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0).map((li) => li.getAttribute('data-id'))"""

# A standing far card whose top is on screen below the search bar, one of `prefer` where one stands, and the move that puts it
# across the list's top edge with its own seam clear of the search bar and its chips floating over the
# list's head (`#search-float` and the bucket chip row under it, `#search-bucket-row`): its bottom 4 px
# below them, or 4 px across the edge if that is lower. Answers [id, dy] or null.
EDGE_PICK_JS = """(prefer) => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  let clear = b.top; for (const one of document.querySelectorAll('#search-float, #search-float *, #search-bucket-row, #search-bucket-row *')) {
    if (one.getClientRects().length === 0) continue; const r = one.getBoundingClientRect();
    if (r.bottom > clear && r.top < b.top + a.clientHeight / 2) clear = r.bottom; }
  const cards = [...document.querySelectorAll('#discord-log > li[data-server-hit="card"]')]
    .filter((li) => !li.classList.contains('search-hidden') && li.getClientRects().length > 0)
    .map((li) => { const r = li.getBoundingClientRect(); return { id: li.getAttribute('data-id'), top: r.top, h: r.bottom - r.top }; })
    .filter((one) => one.top > clear + 8 && one.top < foot - 60);
  const chosen = cards.find((one) => prefer.includes(one.id)) || cards[0];
  if (!chosen) return null; const wanted = Math.min(b.top - 4, clear + 4 - chosen.h);
  return [chosen.id, chosen.top - wanted]; }"""

# The card `id` against the list's top edge: whether it stands across it, its own seam's button wholly on
# screen and uncovered, and the move that would put its bottom 4 px below what floats over the list's head
# now (`#search-float` and the bucket chip row), or 4 px across the edge if that is lower.
EDGE_STATE_JS = """(id) => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect(); const foot = b.top + a.clientHeight;
  const li = document.querySelector(`#discord-log > li[data-id="${id}"][data-server-hit="card"]`); if (!li) return null;
  const r = li.getBoundingClientRect(); const seam = document.querySelector(`#discord-log > li[data-hit-seam="${id}"]`);
  let clear = b.top; for (const one of document.querySelectorAll('#search-float, #search-float *, #search-bucket-row, #search-bucket-row *')) {
    if (one.getClientRects().length === 0) continue; const box = one.getBoundingClientRect();
    if (box.bottom > clear && box.top < b.top + a.clientHeight / 2) clear = box.bottom; }
  const button = seam && seam.querySelector('button'); let tappable = false; let over = null; let at = null;
  if (button) { const c = button.getBoundingClientRect(); const hit = document.elementFromPoint(c.left + c.width / 2, c.top + c.height / 2);
    tappable = !!hit && button.contains(hit) && c.top >= b.top && c.bottom <= foot;
    over = hit ? `${hit.tagName}#${hit.id}` : null; at = [Math.round(c.top), Math.round(c.bottom)]; }
  const wanted = Math.min(b.top - 4, clear + 4 - (r.bottom - r.top));
  return { across: r.top < b.top - 2 && r.bottom > b.top + 2, tappable, dy: r.top - wanted, over, at,
    card: [Math.round(r.top), Math.round(r.bottom)], edge: Math.round(b.top), clear: Math.round(clear) }; }"""

def edge_card(page: Page, prefer: list[str], label: str) -> str:
    """Put a standing far card across the list's top edge (one of `prefer` where one stands) by the scroll
    owner, then hand the list back quiet: answers the card."""
    pick = page.evaluate(EDGE_PICK_JS, prefer)
    check(isinstance(pick, list), f"{label}: no far card stood in the screen's middle to put at the top edge")
    target, dy = str(pick[0]), float(pick[1])
    states = []
    # What floats over the list's head may itself move with the list (its chips settle after a move): the
    # placement is measured again and corrected until the card stands across the edge with its seam clear.
    for _ in range(4):
        page.evaluate(OWNER_MOVE_JS, dy)
        frames(page, 3)
        quiet(page)
        state = page.evaluate(EDGE_STATE_JS, target)
        states.append(state)
        check(isinstance(state, dict), f"{label}: far card {target} is gone while being put at the top edge")
        if state["across"] and state["tappable"]:
            return target
        dy = float(state["dy"])
    check(False, f"{label}: far card {target} could not stand across the list's top edge with its seam clear: {states}")
    return target


# `#2548`: how far the scroll owner moves the list to put the far card `id`'s top two fifths down the list's view.
MIDDLE_MOVE_JS = """(id) => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect();
  const li = document.querySelector(`#discord-log > li[data-id="${id}"][data-server-hit="card"]`); if (!li) return null;
  return li.getBoundingClientRect().top - (b.top + a.clientHeight * 0.4); }"""


def card_to_middle(page: Page, card: str, label: str) -> None:
    """`#2548`: put the far card `card` in the screen's middle by the scroll owner (where edge_card picks from),
    then hand the list back quiet."""
    dy = page.evaluate(MIDDLE_MOVE_JS, card)
    check(isinstance(dy, (int, float)), f"{label}: far card {card} does not stand to put in the screen's middle")
    page.evaluate(OWNER_MOVE_JS, float(dy))
    frames(page, 3)
    quiet(page)


def tappable_card(page: Page, avoid: set[object] | None = None) -> str | None:
    """The lowest far card whose seam stands wholly on screen, other than `avoid`."""
    for mid in page.evaluate(TAPPABLE_JS):
        if not avoid or mid not in avoid:
            return str(mid)
    return None


def tap_still(page: Page, target: str, touch: bool, label: str, api: SearchIslandApi | None = None) -> None:
    """Tap `target`'s seam, checking the tap scrolled nothing (no input stamp from a scroll into view)."""
    page.evaluate(WRITERS_JS)
    written = int(page.evaluate("() => window.__writersTotal || 0"))
    # `#2538`: "before" is read once the list stands still with the seam wholly in view, and the tap goes straight to it.
    spot = seam_spot(page, target, label)
    # `#2867`: the seam in view says its count before the tap (its blank does not change as the
    # measure lands: the chunk and the priced cap are one height).
    browser_waits.wait_until(
        page,
        f"""() => {{ const s = document.querySelector('#discord-log > li[data-hit-seam="{target}"]');
          return !!s && /^\\d+$/.test(s.getAttribute('data-gap-count') || ''); }}""",
        f"{label}: far card {target}'s seam never said its count")
    if api is not None:
        check_far_seams(page, api, label, f"the tap on {target}'s seam")
    spot = seam_spot(page, target, label)
    before = float(page.evaluate("() => document.getElementById('scroll-area').scrollTop"))
    tap_at(page, spot, touch)
    after = float(page.evaluate("() => document.getElementById('scroll-area').scrollTop"))
    check(abs(after - before) <= 1, f"{label}: tapping {target}'s seam scrolled the list {after - before:.1f} px "
          f"(writes since: {page.evaluate('(n) => (window.__writers || []).slice(-Math.max(1, (window.__writersTotal || 0) - n))', written)})")


def all_messages(page: Page) -> None:
    """The Labels drop-down's "All messages": takes the lone label filter away (main.js `clearLabelQuery`)."""
    page.click("#labels-button")
    browser_waits.wait_until(page, "() => !!document.getElementById('labels-option-all')", "the Labels drop-down did not open")
    page.click("#labels-option-all")


def top_row(rows: dict[str, Json], skip: set[str]) -> str | None:
    """The topmost row wholly on screen, other than `skip`: the reader's place, which a landing below holds."""
    whole = sorted((one["top"], mid) for mid, one in rows.items() if one["whole"] and mid not in skip)
    return str(whole[0][1]) if whole else None


def kept_rows(page: Page, before: dict[str, Json]) -> list[str]:
    """The rows on screen before a clear that stand after it as held rows within rule 370 of their top."""
    kept = []
    for mid, one in sorted(before.items(), key=lambda item: float(str(item[1]["mid"]))):
        now = page.evaluate(HELD_TOP_JS, mid)
        if now is not None and rule_370(abs(float(now) - float(str(one["top"])))):
            kept.append(mid)
    return kept


# The view chooser's value, or null where it is not drawn or not enabled (`#2503`: a chat service without threads
# has no view to choose).
THREAD_SELECT_JS = "() => { const s = document.getElementById('thread-select'); return s && !s.hidden && !s.disabled && s.getClientRects().length > 0 ? s.value : null; }"


def open_scene(chromium: BrowserType, args: argparse.Namespace, api: SearchIslandApi, profile: str, label: str,
               width: int, height: int, touch: bool, two: bool, port: int, open_thread: bool,
               timezone: str | None = None) -> tuple[object, Page, list[str], int]:
    context, page, errors, _ = open_page(chromium, args, api, profile, width, height, touch, timezone)
    page.goto(f"http://127.0.0.1:{port}/", wait_until="load")
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 5",
                             f"{label}: the channel did not open")
    if two:
        # Two columns (`#2445`): the thread's reply goes to the right, the list on the left holds the rest.
        page.click("#column-toggle")
        browser_waits.wait_until(page, "() => document.getElementById('screen-main').getAttribute('data-columns') === 'two'"
                                 " && document.querySelectorAll('#side-cards > li').length > 0",
                                 f"{label}: pressing the layout button did not put up two columns")
        if open_thread:
            # The thread opened on the right (review 2c99 T1): its rows are the right column's own, kept
            # by its own place through the left list's clear.
            page.locator(f"#side-cards > li[data-id='{THREAD_ID}'] .side-card-open").click()
            browser_waits.wait_until(page, "() => document.querySelectorAll('#side-log > li[data-id]').length >= 2",
                                     f"{label}: the thread did not open on the right")
            settle(page)
            # The thread is long enough to scroll, and the reader reads mid-thread (review f1ec W3).
            scroller = page.evaluate(SIDE_SCROLL_JS)
            check(isinstance(scroller, dict) and float(scroller["room"]) > 200,
                  f"{label}: the thread on the right cannot scroll ({scroller})")
            x, y = page.evaluate("""() => { const r = document.getElementById('side-column').getBoundingClientRect();
              return [r.left + r.width / 2, r.top + r.height / 2]; }""")
            page.mouse.move(x, y)
            page.mouse.wheel(0, -400)
            frames(page, 3)
            quiet(page)
            moved_to = page.evaluate(SIDE_SCROLL_JS)
            check(isinstance(moved_to, dict) and abs(float(moved_to["top"]) - float(scroller["top"])) >= 100
                  and float(moved_to["top"]) > 0 and float(moved_to["top"]) < float(moved_to["room"]),
                  f"{label}: the reader's wheel did not take the thread on the right mid-thread ({scroller} -> {moved_to})")
            # The reader turns back to the channel list on the left (the search is the left list's).
            x, y = page.evaluate("""() => { const r = document.getElementById('scroll-area').getBoundingClientRect();
              return [r.left + r.width / 2, r.top + r.height / 2]; }""")
            page.mouse.move(x, y)
            page.mouse.wheel(0, -40)
            frames(page, 3)
    elif page.evaluate(THREAD_SELECT_JS) not in (None, "flat"):
        page.select_option("#thread-select", "flat")
    settle(page)
    return context, page, errors, int(page.evaluate(ROWS_JS))


def searched(page: Page, api: SearchIslandApi, label: str, held: int, query: str = WORD,
             expected: int = len(HIT_INDEXES)) -> tuple[int, int]:
    """Search; while it stands: rows held plus `expected` (fifty) cards, a seam below each far card and none hidden,
    and no far card on a held row. Answers (rows, cards)."""
    search(page, api, label, query, expected)
    frames(page, 4)
    during = int(page.evaluate(ROWS_JS))
    cards = int(page.evaluate(CARDS_JS))
    check(during == held and cards == expected,
          f"{label}: while searching the list holds {during} rows and {cards} cards, not {held} and {expected}")
    seams = page.evaluate("() => document.querySelectorAll('#discord-log > li[data-hit-seam]').length")
    # A seam between each two far cards and one below the newest of them; the oldest stands under the
    # list's head, whose "Older messages" control already says what lies below it.
    check(seams == expected, f"{label}: {seams} seams stand among the far cards, not {expected}")
    shown_seams = page.evaluate(SEAMS_JS)
    check(len(shown_seams) == seams, f"{label}: {seams - len(shown_seams)} of the far cards' seams are hidden by the filter")
    # `#2503`: a card that cannot stand as an island has a passive seam, in its own words. `#2867`: a
    # seam whose measure has landed says its count instead (checked against the seeded order below).
    far_words = re.compile(r"^(\d+\+? messages? not loaded|Messages not loaded|Loading( messages…| — \d+\+? messages?))$")
    check(all(far_words.match(one) or one in passive_words(page) or passive_counted(one) for one in shown_seams),
          f"{label}: a far card's seam says {set(shown_seams)}")
    check_far_seams(page, api, label, "the search")
    touching = page.evaluate(NEWEST_CARD_NEXT_JS)
    check(touching is None, f"{label}: the newest far card stands directly on {touching!r}")
    on_rows = page.evaluate(TOUCHING_JS)
    check(not on_rows, f"{label}: far cards stand directly on held rows: {on_rows}")
    check_counts(page, label, "the search")
    return during, cards


def press_escape(page: Page) -> None:
    page.keyboard.press("Escape")


def click_card(page: Page, touch: bool) -> None:
    """At a desk, the reader clicks a far card in the left list, which chooses it (the found message), without
    scrolling the list."""
    spot = page.evaluate("""() => { const a = document.getElementById('scroll-area').getBoundingClientRect();
      const li = [...document.querySelectorAll('#discord-log > li[data-server-hit="card"]')].find((one) => {
        const r = one.getBoundingClientRect(); return r.top > a.top + 200 && r.bottom < a.bottom - 150; });
      if (!li) return null; const b = (li.querySelector('.body') || li).getBoundingClientRect();
      return [b.left + 30, b.top + 8, li.getAttribute('data-id')]; }""")
    check(isinstance(spot, list), "no far card stood clear on screen to click")
    page.mouse.click(float(spot[0]), float(spot[1]))
    frames(page, 3)
    quiet(page)
    check(page.evaluate(SELECTED_JS) == spot[2], f"clicking far card {spot[2]} did not choose it ({page.evaluate(SELECTED_JS)})")



def scroll_left_then_click(page: Page, touch: bool) -> None:
    """`#2506 right-thread-loses-place-on-left-scroll`: with a thread open on the right, the reader scrolls the
    LEFT list among the far cards by their own wheel (`to_middle`), then clicks a far card there. The thread on
    the right must keep its place through the clear: a wheel on the left list is not the reader moving the
    right one (the filter place asks each column about its own list, scrollkeep `userMovedSinceIn`)."""
    to_middle(page, touch)
    click_card(page, touch)

def clear_on_card(page: Page, api: SearchIslandApi, label: str, two: bool, touch: bool,
                  clear: Callable[[Page], None] = press_escape, before_clear: Callable[[], object] | None = None,
                  reach: Callable[[Page, bool], None] = to_middle) -> tuple[str, float, list[str], object]:
    """The reader in the middle of the results clears (Escape by default), every read held: the card the
    page takes as the found message (`#2423`'s choice) is folded whole and keeps its top (rule 370).
    `before_clear` runs just before the clear, with the reader where they read. Answers (the kept card,
    how far it moved, the reads asked after the clear, what `before_clear` answered)."""
    api.hold.set()
    settle(page)
    reach(page, touch)
    # `#2544`: the measure waits for a still list, whatever the reach. A reader's swipe still flinging when the cards
    # are read moves them on before the clear, and the page then holds the reader where the fling left them: a
    # starved host's fling once read as the clear moving the folded message 66 px, with the page's share 0.00 px.
    stand_still(page, f"{label}: the list never stood still for five frames before the clear's measure")
    before = page.evaluate(ON_SCREEN_JS)
    card_tops = {mid: one["top"] for mid, one in before.items() if one["card"]}
    check(bool(card_tops), f"{label}: no far card stood on screen to read")
    held_ids = set(page.evaluate(HELD_IDS_JS))
    columns = page.evaluate("() => document.getElementById('screen-main').getAttribute('data-columns')")
    check((columns == "two") == two, f"{label}: the screen shows {columns!r} columns")
    pre = before_clear() if before_clear else None
    before_reads = len(api.read_log)
    api.hold.clear()
    page.evaluate(WRITERS_JS)
    clear(page)
    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear")
    frames(page, 6)
    # Every read waits on the wire here, so what stands now was drawn with none answered: the hit was
    # folded whole. (The island's own seams may ask to fill once the filter is gone, as any seam the
    # reader stands near does: those reads are R2's growth, counted apart.)
    asked_after = [one for one in api.read_log[before_reads:] if one.startswith(("around", "before", "newest"))]
    folded = [one for one in page.evaluate(HELD_IDS_JS) if one not in held_ids]
    check(len(folded) == 1 and folded[0] in card_tops,
          f"{label}: the clear kept {folded}, not the one card the reader was on (of {sorted(card_tops)})")
    target = folded[0]
    stands = float(page.evaluate(TOP_JS, target))
    moved = abs(stands - float(card_tops[target]))
    check(rule_370(moved), f"{label}: the reader's message {target} moved {moved:.2f} px through the clear "
          f"(from {card_tops[target]:.1f} to {stands:.1f}; writers {page.evaluate('() => (window.__writers || []).slice(-4)')})")
    return target, moved, asked_after, pre


# The screens: phone by touch, a desk, and a desk with two columns up (`#2445`).
PROFILES = {"phone": ("phone-412", 412, 915, True, False), "desk": ("desk-1280", 1280, 800, False, False),
            "desk2": ("desk2-1920", 1920, 1080, False, True)}
SCENES = ("grow", "interrupt-scroll", "interrupt-page", "interrupt-close", "links", "author", "clear", "note", "closed",
          "closed-moved", "label", "label-fill", "panel-taps", "late-fill", "open-thread", "filterwalk", "refine",
          "threads-reply", "no-threads")


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int, touch: bool,
         two: bool = False) -> list[str]:
    notes: list[str] = []
    wanted = getattr(args, "scenes", SCENES)
    # Two columns need threads: a chat service without them shows one (`#2503`'s no-threads scene).
    scenes = [one for one in SCENES if one in wanted and (two or one != "open-thread") and not (two and one == "no-threads")]
    for scene in scenes:
        held_hits = NOTE_HELD_HITS if scene in ("grow", "note") else ()
        linked, mine = scene == "links", scene in ("author", "late-fill", "filterwalk")
        api: SearchIslandApi = (ReplyHitIslandApi() if scene == "threads-reply" else NoThreadsIslandApi(held_hits) if scene == "no-threads"
                                else SearchThreadIslandApi(held_hits, old_thread=scene == "open-thread", linked=linked, mine=mine)
                                if two else SearchIslandApi(held_hits, linked=linked, mine=mine))
        server = ThreadingHTTPServer(("127.0.0.1", 0), island_handler(api))
        server.daemon_threads = True
        thread_ = threading.Thread(target=server.serve_forever, daemon=True)
        thread_.start()
        try:
            with tempfile.TemporaryDirectory(prefix=f"vibe-talk-search-islands-{scene}-") as profile:
                context, page, errors, held = open_scene(chromium, args, api, profile, label, width, height, touch, two,
                                                         server.server_port, scene == "open-thread",
                                                         "UTC" if scene == "refine" else None)
                if scene == "threads-reply" and page.evaluate(THREAD_SELECT_JS) not in (None, "main"):
                    # `#2503`: Main, where a far reply cannot stand as an island (nothing in Main would grow).
                    page.select_option("#thread-select", "main")
                    settle(page)
                    held = int(page.evaluate(ROWS_JS))
                selected = ""
                said_text: object = ""
                newest = str(api.messages[NOTE_SELECTED]["id"])
                newest_top = page.evaluate(ANY_TOP_JS, newest)
                # The long thread on the right as the reader left it, mid-thread, before the search (review f1ec W3).
                side_start = page.evaluate(SIDE_ROWS_JS) if scene == "open-thread" else {}
                if scene == "note":
                    # R5: the reader selects the newest message, which the search then hides.
                    selected = newest
                    select_row(page, selected, touch)
                    check(bool(page.evaluate(NOTE_WATCH_JS, list(SENTENCES))), f"{label}: the page offers no shellNotices.holdStatus")
                # Growth waits on the wire until the walk lets it go: the counts below are of what the page asks.
                api.hold.clear()
                during, cards = searched(page, api, f"{label} {scene}", held, f"label:{LABEL}" if scene in ("label", "label-fill")
                                         else REFINE_FIRST if scene == "refine" else WORD,
                                         # `#2503`: in Main the far reply is the threads bucket's, off until the scene turns it on.
                                         len(HIT_INDEXES) - 1 if scene == "threads-reply" else len(HIT_INDEXES))
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / f"{label}-{scene}-searching.png"))
                if scene == "grow":
                    # Two held messages match, so the newest page shows rows too: no far card may stand on them,
                    # before a growth or after it.
                    api.hold.set()
                    settle(page)
                    api.hold.clear()
                    to_middle(page, touch)
                    target = card_on_screen(page)
                    check(target is not None, f"{label}: no far card stood on screen to grow")
                    assert target is not None
                    top = float(page.evaluate(TOP_JS, target))
                    asked = api.count("around")
                    page.evaluate(ARM_JS, target)
                    tap_seam(page, target, touch, label, api)
                    wait_asked(page, api, "around", asked)
                    check(api.count("around") == asked + 1, f"{label}: the seam tap asked {api.count('around') - asked} around reads, not one")
                    api.hold.set()
                    wait_grown(page, target, label)
                    settle(page)
                    frames(page, 4)
                    moved = worst_move(page.evaluate(DISARM_JS), top)
                    check(moved <= 0.5, f"{label}: growing the hit moved it {moved:.2f} px (rule 370: at most 0.5)")
                    check_counts(page, label, f"after growing {target}")
                    real = page.evaluate(f"""() => {{ const li = document.querySelector('#discord-log > li[data-id="{target}"]');
                        return li ? li.hasAttribute('data-server-hit') : null; }}""")
                    check(real is False, f"{label}: after the growth the hit is still a card ({real})")
                    on_rows = page.evaluate(TOUCHING_JS)
                    check(not on_rows, f"{label}: after the growth far cards stand directly on held rows: {on_rows}")
                    touching = page.evaluate(NEWEST_CARD_NEXT_JS)
                    check(touching is None, f"{label}: after the growth the newest far card stands directly on {touching!r}")
                    notes.append(f"grow: seam tap on {target} -> 1 around read, the hit moved at most {moved:.2f} px, now a real row; "
                                 "no far card stands on held rows (two held rows match), before or after")
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots / f"{label}-grow-grown.png"))
                    # Then a clear with the reader elsewhere in the results, every read held (review 2c99 T2, T3): the
                    # message the page keeps is one the reader had on screen, held where it stood; at a desk the
                    # row the pointer lit is that one; and at most one card was folded, from the screen.
                    to_middle(page, touch)
                    before = page.evaluate(ON_SCREEN_JS)
                    lit = page.evaluate(SELECTED_JS)
                    held_now = set(page.evaluate(HELD_IDS_JS))
                    api.hold.clear()
                    page.keyboard.press("Escape")
                    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear after the growth")
                    frames(page, 6)
                    kept = kept_rows(page, before)
                    check(bool(kept), f"{label}: after a growth the clear kept none of the rows on screen in place (of {sorted(before)})")
                    if lit in before:
                        check(lit in kept, f"{label}: after a growth the clear did not keep the lit row {lit} in place (kept {kept})")
                    folded = [one for one in page.evaluate(HELD_IDS_JS) if one not in held_now]
                    check(len(folded) <= 1 and all(one in before and before[one]["card"] for one in folded),
                          f"{label}: after a growth the clear folded {folded}")
                    api.hold.set()
                    notes.append(f"grow then clear (reads held): kept {kept[0]} in place"
                                 f"{' (the lit row)' if lit in before else ''}; folded {folded or 'nothing (a held row was found)'}")
                elif scene == "interrupt-scroll":
                    # Review 2c99 item 2 (proof: review f1ec W2): a reader who scrolls while a growth's read is out is not
                    # moved back to the card's place when the read lands.
                    api.hold.set()
                    settle(page)
                    api.hold.clear()
                    to_middle(page, touch)
                    target = tappable_card(page)
                    check(target is not None, f"{label}: no far card stood on screen to grow")
                    assert target is not None
                    asked = api.count("around")
                    tap_still(page, target, touch, label, api)
                    wait_asked(page, api, "around", asked)
                    check(api.count("around") == asked + 1, f"{label}: the seam tap asked {api.count('around') - asked} around reads")
                    # Review f1ec W2: the read is still out (the hit is still a card), and the reader's scroll moves the list.
                    tapped_at = float(page.evaluate(ANY_TOP_JS, target))
                    reader_scroll(page, touch, 90)
                    check(bool(page.evaluate(STILL_CARD_JS, target)), f"{label}: the growth's read answered before the reader's scroll was judged")
                    scrolled_by = abs(float(page.evaluate(ANY_TOP_JS, target)) - tapped_at)
                    check(scrolled_by >= 40, f"{label}: the reader's scroll moved the list only {scrolled_by:.1f} px")
                    rows = page.evaluate(ON_SCREEN_JS)
                    reading = top_row(rows, {target})
                    check(reading is not None, f"{label}: no row on screen to read after the scroll")
                    assert reading is not None
                    api.hold.set()
                    wait_grown(page, target, label)
                    settle(page)
                    frames(page, 4)
                    now = page.evaluate(ANY_TOP_JS, reading)
                    moved = abs(float(now) - float(rows[reading]["top"])) if now is not None else float("inf")
                    check(rule_370(moved), f"{label}: the read landing after the reader's scroll moved their row {reading} {moved:.2f} px")
                    notes.append(f"interrupt-scroll: a growth's read landing after the reader's own scroll ({scrolled_by:.0f} px, read "
                                 f"still out) left their row {reading} within {moved:.2f} px")
                elif scene == "interrupt-page":
                    api.hold.set()
                    settle(page)
                    # Review f1ec N2: the PAGE moves the list while a growth's read is out (as a late answer placed under
                    # preservingScroll, or a chip's jump, does: a scroll owner's write, no reader input). The hit is the
                    # reader's place (liaison 1165: it holds when on screen): it takes the card's place as the read lands,
                    # never the place the card had at the tap, so the page's move is not undone.
                    api.hold.clear()
                    to_middle(page, touch)
                    moving = tappable_card(page)
                    check(moving is not None, f"{label}: no far card stood on screen for the page-moved growth")
                    assert moving is not None
                    asked = api.count("around")
                    tap_still(page, moving, touch, label, api)
                    wait_asked(page, api, "around", asked)
                    tapped_at = float(page.evaluate(ANY_TOP_JS, moving))
                    page.evaluate(OWNER_MOVE_JS, 120)
                    frames(page, 3)
                    check(bool(page.evaluate(STILL_CARD_JS, moving)), f"{label}: the growth's read answered before the page's move was judged")
                    card_at = float(page.evaluate(ANY_TOP_JS, moving))
                    page_moved = abs(card_at - tapped_at)
                    check(page_moved >= 40, f"{label}: the page's own write moved the list only {page_moved:.1f} px")
                    # The card still stands on screen after the page's move (the hit is the reader's place only then).
                    rows = page.evaluate(ON_SCREEN_JS)
                    check(moving in rows, f"{label}: the page's move took the card {moving} off the screen ({card_at:.1f})")
                    api.hold.set()
                    wait_grown(page, moving, label)
                    settle(page)
                    frames(page, 4)
                    hit_at = page.evaluate(HELD_TOP_JS, moving)
                    check(hit_at is not None, f"{label}: after the page-moved growth the hit {moving} is not a real row on screen")
                    moved_page = abs(float(hit_at) - card_at)
                    check(rule_370(moved_page), f"{label}: after the page moved the list {page_moved:.0f} px, the read landing put the hit "
                          f"{moving} at {float(hit_at):.1f}, not where its card stood ({card_at:.1f}; tapped at {tapped_at:.1f})")
                    notes.append(f"interrupt-page: after the page's own move ({page_moved:.0f} px) while a growth's read was out, the hit "
                                 f"{moving} took its card's place within {moved_page:.2f} px")
                elif scene == "interrupt-close":
                    api.hold.set()
                    settle(page)
                    # And one closed while the read is out (review f1ec W1: the hit's card is not the card the clear keeps,
                    # so the landing's tap-time place is not the kept card's own: the reader scrolls on after the tap,
                    # then closes the search).
                    api.hold.clear()
                    to_middle(page, touch)
                    second = tappable_card(page)
                    check(second is not None, f"{label}: no far card stood on screen for the second growth")
                    assert second is not None
                    asked = api.count("grow")
                    api.grow_apart = True
                    api.grow_hold.clear()
                    tap_still(page, second, touch, label, api)
                    wait_asked(page, api, "grow", asked)
                    check(api.count("grow") == asked + 1, f"{label}: the seam tap asked {api.count('grow') - asked} growth reads, not one")
                    tapped_at = float(page.evaluate(ANY_TOP_JS, second))
                    reader_scroll(page, touch, -200)
                    check(bool(page.evaluate(STILL_CARD_JS, second)), f"{label}: the growth's read answered before the close")
                    scrolled_on = abs(float(page.evaluate(ANY_TOP_JS, second)) - tapped_at)
                    check(scrolled_on >= 100, f"{label}: the reader's scroll after the tap moved the list only {scrolled_on:.1f} px")
                    if not touch:
                        # At a desk the pointer lights the found message: it rests on a card other than the tapped one.
                        rows = page.evaluate(ON_SCREEN_JS)
                        others = sorted((float(str(one["mid"])), mid) for mid, one in rows.items() if one["card"] and one["whole"] and mid != second)
                        check(bool(others), f"{label}: no other far card stood on screen for the pointer to light")
                        spot = page.evaluate(f"""() => {{ const r = document.querySelector('#discord-log > li[data-id="{others[0][1]}"]').getBoundingClientRect();
                            return [r.left + r.width / 2, r.top + Math.min(20, r.height / 2)]; }}""")
                        page.mouse.move(float(spot[0]), float(spot[1]))
                        frames(page, 3)
                    held_before_close = set(page.evaluate(HELD_IDS_JS))
                    page.keyboard.press("Escape")
                    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear during the read")
                    frames(page, 6)
                    kept_cards = [one for one in page.evaluate(HELD_IDS_JS) if one not in held_before_close]
                    check(second not in kept_cards, f"{label}: the clear kept the very card whose read is out ({second}), so this proves nothing")
                    rows = page.evaluate(ON_SCREEN_JS)
                    # The reader's place after the clear: the message it kept (`#2423`'s hold), else the topmost row.
                    after_clear = next((one for one in kept_cards if one in rows), None) or top_row(rows, set())
                    check(after_clear is not None, f"{label}: no row on screen after the clear")
                    assert after_clear is not None
                    # The growth's own read answers FIRST, with the kept island's fills still held (review b241 W-A), so the
                    # rows it would bring are not drawn yet: it lands nothing, and the reader's message stays.
                    drawn_before = set(page.evaluate(HELD_IDS_JS))
                    answered = api.count("grow-answered")
                    api.grow_hold.set()
                    wait_asked(page, api, "grow-answered", answered)
                    check(api.count("grow-answered") == answered + 1, f"{label}: the growth's read was never answered")
                    settle(page)
                    frames(page, 6)
                    now = page.evaluate(ANY_TOP_JS, after_clear)
                    moved_clear = abs(float(now) - float(rows[after_clear]["top"])) if now is not None else float("inf")
                    check(rule_370(moved_clear), f"{label}: the read answering after the clear moved the reader's row {after_clear} {moved_clear:.2f} px")
                    landed = [one for one in page.evaluate(HELD_IDS_JS) if one not in drawn_before]
                    check(not landed, f"{label}: the growth of {second} landed {landed[:6]} after the reader closed its search")
                    # Then the fills land (R2's, the kept island's own).
                    api.hold.set()
                    settle(page)
                    notes.append(f"interrupt-close: a growth's read answered (before any island fill) after the reader scrolled on "
                                 f"({scrolled_on:.0f} px) and closed the search (its card not the kept one, {kept_cards}): it landed "
                                 f"nothing and left {after_clear} within {moved_clear:.2f} px")
                elif scene in ("links", "author"):
                    # `#2507` (liaison 1206): words with Links on (or the author filter on Mine). The server is asked
                    # for the words alone, but a far card stands only where its row would pass the page's filter once
                    # loaded, so no card can give way to a row the filter hides.
                    wanted_ids = {str(api.messages[i]["id"]) for i in (LINK_HITS if scene == "links" else MINE_HITS)}
                    scene_filter = "Links on" if scene == "links" else "Mine chosen"
                    filtered_out = [str(api.messages[i]["id"]) for i in HIT_INDEXES if str(api.messages[i]["id"]) not in wanted_ids]
                    said_count = ""
                    if scene == "links":
                        page.click("#links-filter")
                        browser_waits.wait_until(page, "() => document.getElementById('links-filter').getAttribute('aria-pressed') === 'true'",
                                                 f"{label}: Links did not turn on")
                        # Its menu floats over the list's head (0796e9a9a7); an
                        # outside press puts it away, Links staying on.
                        page.click("#search-field")
                        browser_waits.wait_until(page, "() => document.getElementById('link-kinds').hidden",
                                                 f"{label}: the Links menu did not go")
                    else:
                        page.click("#author-filter")
                        browser_waits.wait_until(page, "() => document.getElementById('author-filter').getAttribute('data-author') === 'mine'",
                                                 f"{label}: the author filter did not turn to Mine")
                        # The chip naming where the press landed floats over the list's head until it goes.
                        browser_waits.wait_until(page, "() => document.getElementById('author-filter-chip').hidden",
                                                 f"{label}: the author chip did not go")
                    api.hold.set()
                    settle(page)
                    # The chip and the count line read the same fold, at once: the hits the filter passes (review F6:
                    # under Links the line said "0 of 50 loaded" while 25 cards and "25 in main" stood).
                    # Read now, asserted after the growth's rule-370 check (which a negative control should measure first).
                    chip_before = bucket_chip(page)
                    said_count = str(page.evaluate("() => document.getElementById('search-count').textContent || ''")).strip()
                    api.hold.clear()
                    to_middle(page, touch)
                    # The top-edge case (review 7bb8): a far card across the list's top edge, the reader's top row
                    # and the scroll keeper's anchor, grown by its own seam. The card the filter would hide where
                    # one stands (the review's case; none may stand), else one it passes.
                    # `#2548` (liaison 1237, `#2538`): on the phone the bar floats over the list and its
                    # (Links' panel reaches as far since the link filter grew its menu, 0796e9a9a7)
                    # chip panel reaches about 204 px down, so no folded far card (about 125 px) can stand across the list's
                    # top edge with its seam in the reader's view (a seam under the panel is no reader's tap, `#2547`). There
                    # the case takes one of the two tall cards (a table, drawn whole), by the same rule, put in the screen's
                    # middle first.
                    prefer = filtered_out
                    tall_case = touch
                    if tall_case:
                        standing_now = set(page.evaluate(STANDING_CARDS_JS))
                        tall = [str(api.messages[i]["id"]) for i in (TALL_THEIRS, TALL_MINE) if str(api.messages[i]["id"]) in standing_now]
                        check(bool(tall), f"{label}: neither tall far card stands with {scene_filter}")
                        prefer = [next((one for one in tall if one in filtered_out), tall[0])]
                        card_to_middle(page, prefer[0], label)
                    target = edge_card(page, prefer, label)
                    check(not tall_case or target == prefer[0], f"{label}: far card {target} was put at the top edge, not the tall card {prefer[0]}")
                    card_top = float(page.evaluate(TOP_JS, target))
                    # The card is the row the scroll keeper holds at this moment (review F8): no landed jump,
                    # filter hold or search walk outranks it.
                    keeper = page.evaluate(KEEPER_ANCHOR_JS)
                    check(keeper == [target, "card"], f"{label}: the scroll keeper's anchor at the tap is {keeper}, not far card {target}")
                    where = "at the list's top edge"
                    below = page.evaluate(BELOW_JS, target)
                    check(isinstance(below, list), f"{label}: no message row stands below far card {target}")
                    asked = api.count("grow")
                    tap_still(page, target, touch, label, api)
                    wait_asked(page, api, "grow", asked)
                    check(api.count("grow") == asked + 1, f"{label}: the seam tap asked {api.count('grow') - asked} growth reads, not one")
                    api.hold.set()
                    wait_grown(page, target, label)
                    settle(page)
                    frames(page, 4)
                    # The grown hit holds its card's top; were it hidden by the filter, the row that stood below the card
                    # holds ITS top instead (guard (a), review F1): either way no row on screen moves (rule 370).
                    grown_top = page.evaluate(ANY_TOP_JS, target)
                    if grown_top is not None:
                        moved, what = abs(float(grown_top) - card_top), "its hit"
                    else:
                        now_below = page.evaluate(ANY_TOP_JS, below[0])
                        moved = abs(float(now_below) - float(below[1])) if now_below is not None else float("inf")
                        what = f"the row below it ({below[0]})"
                    print(f"{label}: {scene}: the growth of {target} {where} moved {what} {moved:.2f} px "
                          f"(its card {'one the filter hides' if target in filtered_out else 'one the filter passes'})", flush=True)
                    if args.screenshots:
                        # The grown hit where its card stood across the list's top edge, as measured (`#2548`).
                        page.screenshot(path=str(args.screenshots / f"{label}-{scene}-edge-grown.png"))
                    check(rule_370(moved), f"{label}: the growth of {target} {where} moved {what} {moved:.2f} px "
                          f"(its card {'one the filter hides' if target in filtered_out else 'one the filter passes'})")
                    check(chip_before.startswith(f"{len(wanted_ids)} "),
                          f"{label}: with {scene_filter} the bucket chip said {chip_before!r} before the growth, not {len(wanted_ids)}")
                    check(said_count.startswith(f"{len(wanted_ids)} found"),
                          f"{label}: with {scene_filter} the count line said {said_count!r} before the growth, not {len(wanted_ids)} found")
                    check(grown_top is not None, f"{label}: the grown hit {target} is hidden by the filter: its card should not have stood")
                    check_counts(page, label, f"{scene_filter}, after growing {target}")
                    # The cards, their seams and the bucket chip's count are the hits the filter passes, and only those.
                    standing = page.evaluate(STANDING_CARDS_JS)
                    hidden_cards = sorted(set(standing) - wanted_ids)
                    check(not hidden_cards, f"{label}: {len(hidden_cards)} far cards the filter would hide stand: {hidden_cards[:6]}")
                    check(len(standing) == len(wanted_ids) - 1,
                          f"{label}: {len(standing)} far cards stand after the growth, not {len(wanted_ids) - 1}")
                    seams = page.evaluate(SEAM_IDS_JS)
                    check(set(seams) == set(standing), f"{label}: the standing seams belong to {sorted(set(seams) - set(standing))[:6]} "
                          f"(no standing card), and {sorted(set(standing) - set(seams))[:6]} stand with none")
                    chip = bucket_chip(page)
                    check(chip.startswith(f"{len(wanted_ids)} "), f"{label}: the bucket chip says {chip!r}, not {len(wanted_ids)} (the hits the filter passes)")
                    if scene == "author":
                        notes.append(f"{scene}: " + press_seam_line(page, label, touch, f"{scene_filter}, after growing {target}"))
                    # `#2551`: the grown hit's island stands with a gap seam toward the newer cards, and under the filter it
                    # fills: what each fill brings is filtered like every other row (two pairs under Mine, one under Links).
                    notes.append(f"{scene}: " + fill_island_seams(page, api, label, touch, f"{scene_filter}, after growing {target}",
                                                                  wanted_ids, pairs=2 if scene == "author" else 1))
                    # The hits the growth and the fills hold as rows stand as rows under every filter, never as cards.
                    all_hits = {str(api.messages[i]["id"]) for i in HIT_INDEXES}
                    hit_rows = set(page.evaluate(HELD_IDS_JS)) & all_hits
                    cards_now = set(page.evaluate(STANDING_CARDS_JS))
                    older_before = api.count("before")
                    # Every key the filter state joined redraws both ways (review F9): a hidden link kind and back, Theirs,
                    # and the filter off again, the cards and the chip following each, over the filled island
                    # (`#2557 filter-walk-past-far-cards`: no plain older read while far cards stand).
                    if scene == "links":
                        # Kind chips gate only URLs-only since 0796e9a9a7 (whole
                        # messages under Links), so Links itself is the step. On
                        # with its menu put away a press only reopens it.
                        if page.evaluate("() => document.getElementById('link-kinds').hidden"):
                            page.click("#links-filter")
                            settle(page)
                        filter_step(page, label, "#links-filter", "aria-pressed", "false", (cards_now | set(filtered_out)) - hit_rows,
                                    f"{len(HIT_INDEXES)} ", "Links off")
                    else:
                        filter_step(page, label, "#author-filter", "data-author", "theirs", set(filtered_out) - hit_rows,
                                    f"{len(filtered_out)} ", "Theirs")
                        filter_step(page, label, "#author-filter", "data-author", "everyone", (cards_now | set(filtered_out)) - hit_rows,
                                    f"{len(HIT_INDEXES)} ", "Everyone")
                    check(api.count("before") == older_before,
                          f"{label}: {scene}: the filter steps read {api.count('before') - older_before} plain older pages while far cards stood")
                    order = [int(one) for one in page.evaluate(ORDER_JS)]
                    check(order == sorted(order), f"{label}: {scene}: after the filter steps the list is out of time order: {order[:12]}")
                    missing = sorted(all_hits - set(page.evaluate(PRESENT_JS)))
                    check(not missing, f"{label}: {scene}: after the filter steps found messages stand as neither card nor row: {missing[:6]}")
                    grown_where = ("across the list's top edge (the scroll keeper's anchor"
                                   f"{', a tall card: a table, drawn whole' if tall_case else ''})")
                    notes.append(f"{scene}: with {'Links on' if scene == 'links' else 'Mine chosen'}, {len(wanted_ids)} of {len(HIT_INDEXES)} "
                                 f"far hits stand as cards (the others drawn nowhere: no card, no seam; {len(standing)} after the growth, "
                                 f"{len(seams)} seams, all theirs), the chip says {chip!r}"
                                 f"{f', the count line {said_count!r}' if said_count else ''}; the "
                                 f"growth of {target} {grown_where} held its hit within "
                                 f"{moved:.2f} px of its card; the cards and the chip followed the filter both ways")
                elif scene == "late-fill":
                    notes.append(late_fill(page, api, label, touch))
                elif scene == "filterwalk":
                    # `#2557 filter-walk-past-far-cards`: today's failing sequence, as far as the page can
                    # reach it: grow a far hit under Mine, press the island's seam line twice (the fills
                    # `#2551` runs the search pass over), then Theirs, then Everyone. While far cards stand
                    # the filter walk must never read the plain older page (`before:` reads); the list stays
                    # in time order and every found message keeps a card or a row.
                    mine_ids = {str(api.messages[i]["id"]) for i in MINE_HITS}
                    theirs_ids = {str(api.messages[i]["id"]) for i in HIT_INDEXES} - mine_ids
                    page.click("#author-filter")
                    browser_waits.wait_until(page, "() => document.getElementById('author-filter').getAttribute('data-author') === 'mine'",
                                             f"{label}: the author filter did not turn to Mine")
                    browser_waits.wait_until(page, "() => document.getElementById('author-filter-chip').hidden",
                                             f"{label}: the author chip did not go")
                    api.hold.set()
                    settle(page)
                    api.hold.clear()
                    to_middle(page, touch)
                    target = tappable_card(page)
                    check(target is not None and target in mine_ids, f"{label}: no owner far card stood on screen to grow ({target})")
                    assert target is not None
                    asked = api.count("grow")
                    tap_still(page, target, touch, label, api)
                    wait_asked(page, api, "grow", asked)
                    check(api.count("grow") == asked + 1, f"{label}: the seam tap asked {api.count('grow') - asked} growth reads, not one")
                    api.hold.set()
                    wait_grown(page, target, label)
                    settle(page)
                    fills = 0
                    for _ in range(2):
                        seam = page.locator("#discord-log > li.island-gap button").first
                        if seam.count() == 0 or not seam.is_visible():
                            break
                        around_before = api.count("around")
                        seam.click()
                        settle(page)
                        if api.count("around") > around_before:
                            fills += 1
                            # `#2603`: every read the tap asked (a far card's growth, an island's fill) answered and
                            # drawn before the held hits are read: its rows can bring hits that then stand as rows,
                            # and settle() alone (four still frames) does not wait for an answer still on its way
                            # on a hot host.
                            asked = api.count("around")
                            wait_asked(page, api, "around-answered", asked - 1)
                            check(api.count("around-answered") >= asked,
                                  f"{label}: {asked - api.count('around-answered')} around read(s) the seam taps asked never answered")
                            browser_waits.wait_until(page, "() => !document.querySelector('#discord-log > li.island-gap[aria-busy=\"true\"]')",
                                                     f"{label}: an island fill stayed on its way")
                            settle(page)
                    older_before = api.count("before")
                    # Hits the island now holds as rows (the grown hit, and any hit its reads brought) stand as rows
                    # under Theirs and Everyone, not as cards (`#2507`); with island seams standing in the search
                    # (`#2551`) both presses fill, and their reads can bring hits of either author.
                    held_hit_ids = set(page.evaluate(HELD_IDS_JS)) & (mine_ids | theirs_ids)
                    filter_step(page, label, "#author-filter", "data-author", "theirs", theirs_ids - held_hit_ids,
                                f"{len(theirs_ids)} ", "Theirs")
                    theirs_rows = sorted(held_hit_ids & theirs_ids)
                    shown_rows = set(page.evaluate(HELD_SHOWN_JS)["shown"])
                    check(set(theirs_rows) <= shown_rows,
                          f"{label}: under Theirs the hits held as rows {sorted(set(theirs_rows) - shown_rows)[:6]} stand as neither card nor row")
                    filter_step(page, label, "#author-filter", "data-author", "everyone",
                                (mine_ids | theirs_ids) - held_hit_ids, f"{len(HIT_INDEXES)} ", "Everyone")
                    check(api.count("before") == older_before,
                          f"{label}: the filter walk read {api.count('before') - older_before} plain older pages while far cards stood")
                    order = [int(one) for one in page.evaluate(ORDER_JS)]
                    check(order == sorted(order), f"{label}: after Everyone the list is out of time order: {order[:12]}")
                    present = set(page.evaluate(PRESENT_JS))
                    missing = sorted({str(api.messages[i]["id"]) for i in HIT_INDEXES} - present)
                    check(not missing, f"{label}: after Everyone found messages stand as neither card nor row: {missing[:6]}")
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots / f"{label}-filterwalk-everyone.png"))
                        page.emulate_media(color_scheme="light")
                        frames(page, 3)
                        page.screenshot(path=str(args.screenshots / f"{label}-filterwalk-everyone-light.png"))
                        page.emulate_media(color_scheme="dark")
                    notes.append(f"filterwalk: grew {target} under Mine, {fills} island fills, then Theirs (the hits held as rows, "
                                 f"{', '.join(theirs_rows) or 'none'}, standing as rows) and Everyone: "
                                 f"no plain older read, the list in time order, every hit a card or a row")
                elif scene == "label-fill":
                    # `#2551`: the Labels filter (a lone `label:#kestrel`, which every far hit carries and no held row does):
                    # a far card grown into an island, then the island's gap seam tapped until the stretch to the next card
                    # is loaded; what each fill brings is judged by the label like every other row.
                    api.hold.set()
                    settle(page)
                    api.hold.clear()
                    to_middle(page, touch)
                    target = tappable_card(page)
                    check(target is not None, f"{label}: no far card's seam stood wholly on screen to grow")
                    assert target is not None
                    asked = api.count("grow")
                    tap_still(page, target, touch, label, api)
                    wait_asked(page, api, "grow", asked)
                    api.hold.set()
                    wait_grown(page, target, label)
                    settle(page)
                    frames(page, 4)
                    # The grown hit carries the label: loaded, it passes the page's own Labels match as its card did.
                    check(page.evaluate(HELD_TOP_JS, target) is not None and target in page.evaluate(HELD_SHOWN_JS)["shown"],
                          f"{label}: under Labels the grown hit {target} is hidden: its card stood, so its row must pass the filter")
                    labelled = {str(api.messages[i]["id"]) for i in HIT_INDEXES}
                    notes.append("label-fill: " + fill_island_seams(page, api, label, touch, f"Labels ({LABEL}), after growing {target}",
                                                                    labelled))
                elif scene == "panel-taps":
                    # `#2547` (liaison 1237): the bucket chip panel floats over the head of the list, opaque. A tap on its
                    # own background lands on the panel and acts on nothing: never on a row it hides (here, a far card's
                    # seam, whose growth the reader could not see). The chips keep their own taps.
                    api.hold.set()
                    settle(page)
                    api.hold.clear()
                    to_middle(page, touch)
                    panel = page.evaluate(PANEL_JS)
                    check(isinstance(panel, dict) and panel["points"], f"{label}: the chip panel did not stand over the list ({panel})")
                    assert isinstance(panel, dict)
                    covered = ""
                    for _ in range(4):
                        pick = page.evaluate(COVER_PICK_JS, float(panel["mid"]))
                        check(isinstance(pick, list), f"{label}: no far card's seam stood below the chip panel to put under it")
                        covered = str(pick[0])
                        page.evaluate(OWNER_MOVE_JS, float(pick[1]))
                        frames(page, 3)
                        quiet(page)
                        panel = page.evaluate(PANEL_JS)
                        seam_box = page.evaluate(SEAM_BOX_JS, covered)
                        if isinstance(panel, dict) and isinstance(seam_box, list) and seam_box[1] < panel["mid"] < seam_box[3]:
                            break
                    assert isinstance(panel, dict)
                    seam_box = page.evaluate(SEAM_BOX_JS, covered)
                    check(isinstance(seam_box, list) and seam_box[1] < panel["mid"] < seam_box[3],
                          f"{label}: far card {covered}'s seam {seam_box} could not be put under the chip panel {panel['box']}")
                    assert isinstance(seam_box, list)
                    points = [(float(x), float(y)) for x, y in panel["points"]]
                    hits = page.evaluate(PANEL_HITS_JS, [list(one) for one in points])
                    through = [(one, hit) for one, hit in zip(points, hits) if hit != "panel"]
                    check(not through, f"{label}: a tap on the chip panel's background lands below it: "
                          f"{[(f'{x:.0f},{y:.0f}', hit) for (x, y), hit in through]}")
                    over = [one for one in points if seam_box[0] <= one[0] <= seam_box[2] and seam_box[1] <= one[1] <= seam_box[3]]
                    check(bool(over), f"{label}: no point of the panel's background stood over far card {covered}'s seam {seam_box}")
                    # The tap itself, over the hidden seam: no read, no scroll write, no selection, the card still a card.
                    page.evaluate(WRITERS_JS)
                    written = int(page.evaluate("() => window.__writersTotal || 0"))
                    grows, before_top, chosen = api.count("grow"), float(page.evaluate("() => document.getElementById('scroll-area').scrollTop")), page.evaluate(SELECTED_JS)
                    tap_at(page, over[0], touch)
                    frames(page, 8)
                    settle(page)
                    wrote = int(page.evaluate("() => window.__writersTotal || 0")) - written
                    after_top = float(page.evaluate("() => document.getElementById('scroll-area').scrollTop"))
                    check(api.count("grow") == grows, f"{label}: a tap on the chip panel over far card {covered}'s seam asked "
                          f"{api.count('grow') - grows} growth reads (the hidden seam took it)")
                    check(wrote == 0 and abs(after_top - before_top) <= 1,
                          f"{label}: a tap on the chip panel moved the list {after_top - before_top:.1f} px ({wrote} writes)")
                    check(page.evaluate(SELECTED_JS) == chosen, f"{label}: a tap on the chip panel chose {page.evaluate(SELECTED_JS)}, not {chosen}")
                    check(bool(page.evaluate(STILL_CARD_JS, covered)), f"{label}: far card {covered} is no longer a card after a tap on the chip panel")
                    # The chips keep their own taps: the Threads chip turns off and back on.
                    chip_spot = page.evaluate("""() => { const c = document.getElementById('search-bucket-threads'); if (!c || c.hidden) return null;
                        const r = c.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2, c.getAttribute('aria-pressed')]; }""")
                    check(isinstance(chip_spot, list), f"{label}: the Threads chip did not stand to tap")
                    assert isinstance(chip_spot, list)
                    pressed = str(chip_spot[2])
                    for want in ("false" if pressed == "true" else "true", pressed):
                        tap_at(page, (float(chip_spot[0]), float(chip_spot[1])), touch)
                        browser_waits.wait_until(page, f"() => document.getElementById('search-bucket-threads').getAttribute('aria-pressed') === '{want}'",
                                                 f"{label}: a tap on the Threads chip did not turn it {want}")
                    notes.append(f"panel-taps: with far card {covered}'s seam under the chip panel, {len(points)} points of the panel's background "
                                 f"took the tap themselves (none passed below), a tap there over the seam asked nothing, moved nothing and "
                                 f"chose nothing; the Threads chip still turned off and on")
                elif scene == "closed":
                    # Review 2c99 T6: every loaded row hidden, and the reader does not scroll: the clear keeps today's
                    # close (the emptied list's own place, the newest), and nothing is folded.
                    api.hold.set()
                    settle(page)
                    page.keyboard.press("Escape")
                    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear")
                    frames(page, 6)
                    after = int(page.evaluate(ROWS_JS))
                    check(after == held, f"{label}: a clear with no scroll folded something: {after} rows, not {held}")
                    now = page.evaluate(ANY_TOP_JS, newest)
                    check(newest_top is not None and now is not None and rule_370(abs(float(now) - float(newest_top))),
                          f"{label}: a clear with no scroll left the newest message at {now}, not {newest_top}")
                    notes.append(f"closed (no scroll, every loaded row hidden): nothing folded (rows {after}), the newest message back "
                                 f"within {abs(float(now) - float(newest_top)):.2f} px")
                elif scene == "closed-moved":
                    # Review f1ec W5 (item 10's userMovedSince part): every loaded row hidden, and the PAGE (the scroll
                    # owner's write, no reader input) moves the list among the cards: the clear keeps today's close,
                    # nothing folded, the newest message back where it stood.
                    api.hold.set()
                    settle(page)
                    before_top = float(page.evaluate("() => document.getElementById('scroll-area').scrollTop"))
                    page.evaluate(OWNER_MOVE_JS, 600)
                    frames(page, 3)
                    owner_moved = abs(float(page.evaluate("() => document.getElementById('scroll-area').scrollTop")) - before_top)
                    check(owner_moved >= 40, f"{label}: the scroll owner's write moved the list only {owner_moved:.1f} px")
                    check(bool(page.evaluate("() => document.querySelectorAll('#discord-log > li[data-server-hit=\"card\"]').length > 0")),
                          f"{label}: no cards stood when the page moved the list")
                    page.keyboard.press("Escape")
                    browser_waits.wait_until(page, f"() => ({CARDS_JS})() === 0", f"{label}: the search did not clear")
                    frames(page, 6)
                    after = int(page.evaluate(ROWS_JS))
                    check(after == held, f"{label}: a clear after only the page moved the list folded something: {after} rows, not {held}")
                    now = page.evaluate(ANY_TOP_JS, newest)
                    check(newest_top is not None and now is not None and rule_370(abs(float(now) - float(newest_top))),
                          f"{label}: a clear after only the page moved the list left the newest message at {now}, not {newest_top}")
                    notes.append(f"closed-moved (the page moved the list {owner_moved:.0f} px, no reader input): nothing folded "
                                 f"(rows {after}), the newest message back within {abs(float(now) - float(newest_top)):.2f} px")
                elif scene == "label":
                    # Review f1ec N1: the Labels filter (a lone `label:#kestrel`), the reader among its far cards, then
                    # "All messages" in the Labels drop-down: the card the reader is on is folded and kept, no read.
                    target, moved, asked_after, _ = clear_on_card(page, api, label, two, touch, clear=all_messages)
                    after = int(page.evaluate(ROWS_JS))
                    check(after == held + 1, f"{label}: after All messages the list holds {after} rows, not {held} + the reader's island")
                    api.hold.set()
                    notes.append(f"label: Labels -> All messages on {target}: folded whole with every read held, stood within {moved:.2f} px; "
                                 f"rows {held} -> {during}+{cards} cards -> {after}")
                elif scene == "refine":
                    api.hold.set()
                    notes.append(refine(page, api, label))
                elif scene in ("threads-reply", "no-threads"):
                    api.hold.set()
                    notes.append(passive_seams(page, api, label, touch, scene))
                else:
                    if scene == "note":
                        hidden = page.evaluate(f"""() => {{ const li = document.querySelector('#discord-log > li[data-id="{selected}"]');
                            return !li || li.getClientRects().length === 0; }}""")
                        check(bool(hidden), f"{label}: the search did not hide the selected message {selected}")
                        browser_waits.wait_until(page, "() => window.__noteSaid === true",
                                                 f"{label}: the sentence was never said with the selection hidden")
                        said_text = page.evaluate("() => document.getElementById('status').textContent")
                    def before_clear() -> object:
                        if scene == "note":
                            # Review f1ec W4: the sentence is still up just before the clear, so its going is the clear's.
                            check(bool(page.evaluate("() => window.__noteUp()")), f"{label}: the sentence was down before the clear")
                        if scene == "open-thread":
                            # What of the thread on the right the search leaves shown just before the clear.
                            return page.evaluate(SIDE_ROWS_JS)
                        return None

                    target, moved, asked_after, side_pre = clear_on_card(page, api, label, two, touch, before_clear=before_clear,
                                                                         reach=scroll_left_then_click if scene == "open-thread" else to_middle)
                    after = int(page.evaluate(ROWS_JS))
                    check(after == held + 1, f"{label}: after the clear the list holds {after} rows, not {held} + the reader's island")
                    side_note = ""
                    if scene == "open-thread":
                        # The thread open on the right keeps its own place through the left list's search and clear
                        # (liaisons 1152, 1164): each of its rows on screen mid-thread before the search stands where it
                        # stood once the clear brings them back (the search hides them on the right meanwhile).
                        frames(page, 6)
                        side_after = page.evaluate(SIDE_ROWS_JS)
                        check(len(side_start) >= 3 and set(side_start) <= set(side_after),
                              f"{label}: the thread on the right showed {sorted(side_start)} mid-thread and {sorted(side_after)} after the clear")
                        side_moved = max(abs(float(side_after[mid]) - float(top)) for mid, top in side_start.items())
                        check(rule_370(side_moved), f"{label}: the thread on the right moved {side_moved:.2f} px through the search and clear")
                        shown_during = len(side_pre) if isinstance(side_pre, dict) else 0
                        side_note = (f"; the long thread open on the right (root older than the window), read mid-thread, through the "
                                     f"reader's wheel on the left list and the clear, stood within "
                                     f"{side_moved:.2f} px ({len(side_start)} rows on screen; {shown_during} shown just before the clear)")
                    if scene == "note":
                        # R5: the clear shows the selection again (loaded, back in the list), so the sentence saying it
                        # is hidden is gone, with R4's fold kept.
                        frames(page, 10)
                        back = page.evaluate(f"""() => {{ const li = document.querySelector('#discord-log > li[data-id="{selected}"]');
                            return !!li && li.getClientRects().length > 0; }}""")
                        check(bool(back), f"{label}: the clear did not show the selected message {selected} again")
                        still = page.evaluate("() => window.__noteUp()")
                        check(not still, f"{label}: the sentence {said_text!r} still stands after the clear showed the selection")
                    ask_note = ""
                    if scene == "clear":
                        # Review 2c99 item 6: with the kept island below the newest page, the next search asks the
                        # server below the newest page's oldest row (the history in the gap is searched), not below
                        # the island.
                        api.hold.set()
                        settle(page)
                        asked_searches = len(api.searches)
                        page.click("#search-toggle")
                        page.fill("#search-field", WORD)
                        for _ in range(600):
                            if len(api.searches) > asked_searches:
                                break
                            frames(page, 1)
                        check(len(api.searches) > asked_searches, f"{label}: searching again asked the server nothing")
                        below = (api.searches[-1].get("below") or [""])[0]
                        floor = api.ms_of(api.messages[TOTAL - PAGE])
                        check(below == str(floor), f"{label}: searching again with an island kept asked below {below!r}, "
                              f"not the newest page's oldest row ({floor})")
                        ask_note = f"; searching again asked below the newest page ({below}), not the island"
                    api.hold.set()
                    notes.append(("note (R5): " + repr(said_text) + " said with the selection hidden, gone after the clear; " if scene == "note" else "")
                                 + (f"{scene}: " if scene != "note" else "")
                                 + f"clear on {target}: folded whole with every read held (none answered), stood within {moved:.2f} px; "
                                 f"rows {held} -> {during}+{cards} cards -> {after}; its seams then asked {asked_after} (R2 growth){side_note}{ask_note}")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / f"{label}-{scene}-after.png"))
                writes = api.read_writes()
                check(not writes, f"{label}: the search sent read-state writes: {writes}")
                check(not errors, f"{label}: the page threw: {errors}")
                context.close()  # type: ignore[attr-defined]
        finally:
            api.stopping.set()
            api.hold.set()
            api.grow_hold.set()
            api.search_open.set()
            api.grow_apart = False
            server.shutdown()
            server.server_close()
            thread_.join()
    empty = [one for one in EMPTY_LISTS if one.startswith(f"{label}:")]
    notes.append(f"unmatched counts (#2502): lines plus shown rows were the held rows wherever anything stood; nothing stood to "
                 f"carry a line in {len(empty)} state(s){': ' + '; '.join(one.split(': ', 1)[1] for one in empty) if empty else ''}")
    merges = SEAM_MERGES.get(label, [])
    notes.append(f"seams (#2584): no two stood with nothing loaded between them in any state checked; a pair merged into one "
                 f"stood in {len(merges)} of them{': ' + '; '.join(merges[:2]) if merges else ''}")
    notes.append("read-state writes: 0 in every scene" + (" (two columns up)" if two else ""))
    return [f"{label}: {note}" for note in notes]


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    parser.add_argument("--screenshots", type=Path)
    parser.add_argument("--profiles", nargs="+", default=list(PROFILES), choices=list(PROFILES),
                        help="the screens to walk (default: all)")
    parser.add_argument("--scenes", nargs="+", default=list(SCENES), choices=list(SCENES),
                        help="the scenes to walk (default: all; open-thread runs on desk2 only)")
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
        for name in args.profiles:
            label, width, height, touch, two = PROFILES[name]
            report += walk(playwright.chromium, args, label, width, height, touch, two)
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main())
