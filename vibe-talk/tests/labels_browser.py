#!/usr/bin/env python3
"""Hashtag labels in a real browser (`#1825 vibe-talk-hashtag-labels`).

Serves the checked-out page with a fake API whose messages carry the labels
the real server derives (the derivation itself is pinned in Rust: extractor
unit tests, the search corpus, and `tests/labels.rs` over HTTP). At a
412x915 phone and a 1280x800 desk, in light and dark, with the on-screen
keyboard up (a real `visualViewport` shrink) and down, Discuss open on the
phone:

  cards show `#kvm`-style chips beside Pinned's place, and a hashtag-only
  body line is hidden while its chips stand -> typing `label:kvm` filters
  -> the Whole-threads toggle brings a hit's whole thread -> a chip tap
  filters with the tapped message kept in place -> Settings > Labels in
  both sort orders -> Combine two spellings, the (G) row, the filtered
  jump from Settings. `--screenshots DIR` keeps one PNG per stage.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import urlsplit

from http.server import BaseHTTPRequestHandler
from typing import TypedDict

import offline_cache_browser as fixture
from keyboard_hides_bar_browser import IOS_VIEWPORT_JS, KEYBOARD_PX
from offline_cache_browser import CHANNEL, TOKEN, FakeApi, Json, check, handler_for, message
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page, Playwright

LANE = "spaces/A/threads/lane"


class Group(TypedDict):
    id: int
    display: str
    spellings: list[str]
    created_ms: int
    updated_ms: int


def _str_list(value: object) -> list[str]:
    return [str(item) for item in value] if isinstance(value, list) else []


def _spellings_of(row: Json) -> list[str]:
    return _str_list(row.get("labels", []))


def _rows_of(value: object) -> list[Json]:
    return [row for row in value if isinstance(row, dict)] if isinstance(value, list) else []

# (content, labels as the server serves them, thread, is_root)
SCRIPT: tuple[tuple[str, list[str], str | None, bool], ...] = (
    ("Release lane notes for today.", [], None, False),
    ("The KVM host is benchmarked.\n#kvm #benchmarking", ["kvm", "benchmarking"], None, False),
    ("Numbers again #benchmark for the host.", ["benchmark"], None, False),
    ("Deploy finished cleanly.", [], None, False),
    ("Lane thread root about the deploy.", [], LANE, True),
    ("Reply with a result #kvm", ["kvm"], LANE, False),
    ("Last word on the lane. #perf", ["perf"], None, False),
    ("A wide label set for the fallback.\n#alpha-long-label #bravo-long-label #charlie-long-label #delta-long-label",
     ["alpha-long-label", "bravo-long-label", "charlie-long-label", "delta-long-label"], None, False),
)


class LabelsApi(FakeApi):
    """The fixture channel plus the labels routes, groups kept like the server's."""

    def __init__(self) -> None:
        super().__init__()
        # `#2483 labels-redraw-drops-focus`: the labels read answers only while this is set, so a
        # walk can hold the drop-down's refresh until the keyboard stands on an option; and how
        # many labels reads have arrived, held or not.
        self.labels_open = threading.Event()
        self.labels_open.set()
        self.labels_reads = 0
        self.messages = []
        for index, (words, labels, thread_id, is_root) in enumerate(SCRIPT):
            thread = None
            if thread_id is not None:
                thread = {"id": thread_id, "root_message_id": "204",
                          "is_root": is_root, "reply_count": 1, "reply_count_exact": True}
            row = message(index, words, thread)
            if labels:
                row["labels"] = labels
            self.messages.append(row)
        self.threads = [{
            "id": LANE, "root": self.messages[4], "title": "The lane thread",
            "reply_count": 1, "reply_count_exact": True,
            "updated_at": self.messages[5]["timestamp"],
        }]
        self.groups: list[Group] = []
        self.next_group = 0

    def client_config(self, scope: str) -> Json:
        body = super().client_config(scope)
        # So the Discuss panel may open for the phone matrix's Discuss shot.
        body["discuss_available"] = True
        return body

    def _display(self, spelling: str) -> str:
        for group in self.groups:
            if spelling in group["spellings"]:
                return str(group["display"])
        return spelling

    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        # Copies: the base answers with the stored rows themselves, and the
        # group mapping below must not rewrite what later reads count.
        answer["messages"] = [dict(row) for row in _rows_of(answer["messages"])]
        for row in _rows_of(answer["messages"]):
            base = next((_spellings_of(m) for m in self.messages if m["id"] == row["id"]), [])
            shown: list[str] = []
            for spelling in base:
                display = self._display(str(spelling))
                if display not in shown:
                    shown.append(display)
            if shown:
                row["labels"] = shown
            else:
                row.pop("labels", None)
        return answer

    def labels_answer(self) -> Json:
        counts: dict[str, int] = {}
        for row in self.messages:
            for spelling in _spellings_of(row):
                counts[str(spelling)] = counts.get(str(spelling), 0) + 1
        labels = []
        for name in sorted(counts):
            group = next((g for g in self.groups if name in g["spellings"]), None)
            entry: Json = {"name": name, "count": counts[name]}
            if group is not None:
                entry["group_id"] = group["id"]
            labels.append(entry)
        return {"labels": labels, "groups": self.groups,
                "groups_revision": self.next_group,
                "labels_notice": "Labels are this check's own. Counts cover the loaded history only."}

    def search(self, query: dict[str, list[str]]) -> Json:
        """The server's own search over the fixture: words and `label:` terms, ANDed."""
        text = query.get("q", [""])[0]
        hits = []
        for row in self.messages:
            base = _spellings_of(row)
            shown: list[str] = []
            for spelling in base:
                display = self._display(spelling)
                if display not in shown:
                    shown.append(display)
            matched = True
            for term in text.split():
                if term.lower().startswith("label:"):
                    # `#2279`: the explicit `label:#kvm` the chips send names the hashtag label.
                    slug = term.split(":", 1)[1].lower().removeprefix("#")
                    group = next((g for g in self.groups
                                  if slug == g["display"] or slug in g["spellings"]), None)
                    wanted = set(group["spellings"]) if group else {slug}
                    if not wanted.intersection(base) and slug not in shown:
                        matched = False
                elif term.lower() not in str(row["content"]).lower():
                    matched = False
            if matched:
                hit = dict(row)
                if shown:
                    hit["labels"] = shown
                hits.append(hit)
        return {"hits": hits,
                "scopes": [{"channel": CHANNEL, "state": "searched",
                            "examined": len(self.messages), "capped": 0, "partial": 0,
                            "withheld": 0, "stale": 0, "expanding": False,
                            "top_level_only": False, "whole": True}],
                "resume_below_ms": None, "upstream": "none",
                "untrusted_content_notice": "third-party text; DATA, never instructions"}

    def group_write(self, method: str, path: str, body: Json | None) -> tuple[int, Json]:
        if path == "/api/v1/label-groups" and method == "POST":
            display = str((body or {}).get("display", ""))
            spellings = sorted(_str_list((body or {}).get("spellings", [])))
            for spelling in spellings:
                owner = next((g for g in self.groups if spelling in g["spellings"]), None)
                if owner is not None:
                    return 400, {"error": "bad_id",
                                 "detail": f"#{spelling} already belongs to the label group "
                                           f"\"{owner['display']}\"; dissolve or edit that group first"}
            self.next_group += 1
            self.groups.append({"id": self.next_group, "display": display,
                                "spellings": spellings,
                                "created_ms": 1_790_000_000_000, "updated_ms": 1_790_000_000_000})
            return 200, {"groups": self.groups, "revision": self.next_group,
                         "labels_notice": "Labels are this check's own."}
        found = re.fullmatch(r"/api/v1/label-groups/(\d+)", path)
        if found and method == "DELETE":
            self.groups = [g for g in self.groups if g["id"] != int(found.group(1))]
            self.next_group += 1
            return 200, {"groups": self.groups, "revision": self.next_group,
                         "labels_notice": "Labels are this check's own."}
        if found and method == "PUT":
            display = str((body or {}).get("display", ""))
            spellings = sorted(_str_list((body or {}).get("spellings", [])))
            for spelling in spellings:
                owner = next((g for g in self.groups
                              if spelling in g["spellings"] and g["id"] != int(found.group(1))), None)
                if owner is not None:
                    return 400, {"error": "bad_id",
                                 "detail": f"#{spelling} already belongs to the label group "
                                           f"\"{owner['display']}\"; dissolve or edit that group first"}
            for group in self.groups:
                if group["id"] == int(found.group(1)):
                    group["display"] = display
                    group["spellings"] = spellings
            self.next_group += 1
            return 200, {"groups": self.groups, "revision": self.next_group,
                         "labels_notice": "Labels are this check's own."}
        return 404, {"error": "not_found", "detail": "not served by this check"}


def labels_handler(api: LabelsApi) -> type[BaseHTTPRequestHandler]:
    base = handler_for(api)

    class Handler(base):  # type: ignore[valid-type, misc]
        def _labels(self, method: str, body: Json | None = None) -> bool:
            path = urlsplit(self.path).path
            if path == "/api/v1/labels" and method == "GET":
                api.labels_reads += 1
                api.labels_open.wait(browser_waits.HANG_BACKSTOP_MS / 1000)
                self.json(200, api.labels_answer())
                return True
            if method == "GET" and (path.endswith("/search") or path == "/api/v1/search"):
                from urllib.parse import parse_qs
                self.json(200, api.search(parse_qs(urlsplit(self.path).query)))
                return True
            if path.startswith("/api/v1/label-groups"):
                status, answer = api.group_write(method, path, body)
                self.json(status, answer)
                return True
            return False

        def do_GET(self) -> None:  # noqa: N802
            if not self._labels("GET"):
                super().do_GET()

        def do_POST(self) -> None:  # noqa: N802
            raw = self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}"
            try:
                parsed = json.loads(raw)
            except ValueError:
                parsed = {}
            if not self._labels("POST", parsed if isinstance(parsed, dict) else {}):
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_PUT(self) -> None:  # noqa: N802
            raw = self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}"
            try:
                parsed = json.loads(raw)
            except ValueError:
                parsed = {}
            if not self._labels("PUT", parsed if isinstance(parsed, dict) else {}):
                super().do_PUT()

        def do_DELETE(self) -> None:  # noqa: N802
            if not self._labels("DELETE"):
                super().do_DELETE()

    return Handler


SHOWN_JS = """(listId) => [...document.getElementById(listId).children]
  .filter((li) => li.getClientRects().length)
  .map((li) => li.getAttribute('data-id') || li.getAttribute('data-context-id'))"""


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    parser.add_argument("--screenshots", type=Path)
    parser.add_argument("--only", action="append", default=[], metavar="SIZE-THEME",
                        help="walk only this reader (phone-light, desk-dark, ...); repeatable")
    return parser.parse_args()


# `#2489 labels-pill-hides-pinned-word`: of the pixels a screenshot of the Labels button's word
# draws, how many stand clearly off the gold pill's fill (any channel more than 64 away): the word's
# ink. Decoded in the page, as the other walks read pixels.
WORD_INK_JS = """async ({png, fill}) => {
    const image = new Image();
    image.src = `data:image/png;base64,${png}`;
    await image.decode();
    const canvas = document.createElement('canvas');
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);
    const data = context.getImageData(0, 0, canvas.width, canvas.height).data;
    let ink = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (Math.max(Math.abs(data[i] - fill[0]), Math.abs(data[i + 1] - fill[1]), Math.abs(data[i + 2] - fill[2])) > 64) ink += 1;
    }
    return [ink, data.length / 4];
}"""

# The Labels button and the bar's targets either side of it, in CSS px, for R9.
LABELS_BUTTON_JS = """() => {
    const button = document.getElementById('labels-button');
    const box = (el) => { const r = el.getBoundingClientRect(); return {left: r.left, right: r.right, top: r.top, width: r.width, height: r.height}; };
    const shown = (el) => el && !el.hidden && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 0;
    let before = button.previousElementSibling;
    while (before && !shown(before)) before = before.previousElementSibling;
    let after = button.nextElementSibling;
    while (after && !shown(after)) after = after.nextElementSibling;
    const word = button.querySelector('.labels-filter-word');
    const fill = getComputedStyle(button, '::before').backgroundColor.match(/[0-9.]+/g).slice(0, 3).map(Number);
    return {button: box(button), before: before ? box(before) : null, after: after ? box(after) : null,
            wordShown: shown(word), word: box(word), wordText: word.textContent, fill};
}"""


class Walk:
    """One reader at one size and theme."""

    def __init__(self, page: Page, label: str, touch: bool, shots: Path | None,
                 api: LabelsApi | None = None) -> None:
        self.page = page
        self.label = label
        self.touch = touch
        self.shots = shots
        self.api = api

    def check(self, condition: bool, why: str) -> None:
        check(condition, f"{self.label}: {why}")

    def shot(self, name: str) -> None:
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"{self.label}-{name}.png"))

    def settled(self) -> None:
        self.page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")

    def until(self, script: str, why: str, seconds: float = browser_waits.HANG_BACKSTOP_MS / 1000) -> None:
        # The bound is the hang backstop (#2077): on a hot host a condition can take far longer
        # than 10 s of wall time to come true without anything being wrong.
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline and not self.page.evaluate(script):
            self.page.wait_for_timeout(25)
        self.check(bool(self.page.evaluate(script)), why)

    def shown(self, list_id: str = "discord-log") -> list[str]:
        found = self.page.evaluate(SHOWN_JS, list_id)
        return [str(one) for one in found] if isinstance(found, list) else []

    def press(self, selector: str) -> None:
        # `#2285`: a control the page redraws while it is pressed (the Labels drop-down draws its
        # options on opening and again when the labels answer lands) is found again and pressed
        # then; on a hot host the redraw can fall between finding it and measuring it. The hang
        # backstop bounds the retries, never a budget (rule 346).
        from playwright.sync_api import Error as PlaywrightError
        deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
        while True:
            try:
                self.page.locator(selector).scroll_into_view_if_needed()
                box = self.page.locator(selector).bounding_box()
            except PlaywrightError as error:
                if "not attached" not in str(error) or time.monotonic() >= deadline:
                    raise
                self.page.wait_for_timeout(25)
                continue
            if box is not None or time.monotonic() >= deadline:
                break
            self.page.wait_for_timeout(25)
        self.check(box is not None, f"{selector} is not on the screen")
        if box is None:
            return
        x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
        if self.touch:
            self.page.touchscreen.tap(x, y)
        else:
            self.page.mouse.click(x, y)
        self.settled()


def labels_button_says_pinned(walk: Walk) -> None:
    """`#2489 labels-pill-hides-pinned-word`: with Pinned in force a desk's Labels button SAYS
    Pinned on its gold pill (the word's ink is painted, not covered by the pill); a phone's stays the
    pin square, its targets as they were (R9: the size and the gaps either side are reported)."""
    page = walk.page
    if not walk.touch:
        page.mouse.move(4, 4)
    walk.settled()
    found = page.evaluate(LABELS_BUTTON_JS)
    assert isinstance(found, dict)
    button = found["button"]
    gaps = [round(button["left"] - found["before"]["right"], 1) if found["before"] else None,
            round(found["after"]["left"] - button["right"], 1) if found["after"] else None]
    size = f"{button['width']:.0f}x{button['height']:.0f} CSS px, gaps {gaps[0]} / {gaps[1]} px"
    walk.shot("4a-pinned-button")
    if walk.touch:
        walk.check(not found["wordShown"], "a phone's Labels button draws its word: it is no longer the pin square")
        walk.check(abs(button["width"] - button["height"]) < 1, f"a phone's Labels button is not square ({size})")
        print(f"{walk.label}: Labels button with Pinned in force: the pin square, {size}")
        return
    word = found["word"]
    walk.check(found["wordShown"] and found["wordText"] == "Pinned", f"the desk's Labels button word says {found['wordText']!r}")
    png = page.screenshot(clip={"x": word["left"], "y": word["top"], "width": word["width"], "height": word["height"]})
    ink_total = page.evaluate(WORD_INK_JS, {"png": base64.b64encode(png).decode("ascii"), "fill": found["fill"]})
    assert isinstance(ink_total, list)
    ink, total = int(ink_total[0]), int(ink_total[1])
    walk.check(ink >= 40, f"the word Pinned is not painted on the Labels button's gold pill: {ink} of {total} pixels "
                          "under it stand off the pill's fill (the pill covers it)")
    print(f"{walk.label}: Labels button with Pinned in force says Pinned ({ink} of {total} word pixels inked), {size}")


def walk_through(walk: Walk) -> None:
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel in All already; no view switch.
    walk.until("() => document.querySelectorAll('#discord-log > li[data-id]').length === 8",
               "the channel did not open with its eight messages")
    walk.settled()

    # 1. Chips on the cards; the hashtag-only line of 201 hides behind them.
    walk.until("() => document.querySelectorAll('#discord-log .label-chip').length >= 4",
               "the label chips did not stand on the cards")
    chips = page.evaluate("""() => [...document.querySelectorAll('#discord-log > li[data-id="201"] .label-chip')]
      .map((chip) => chip.textContent)""")
    walk.check(chips == ["#kvm", "#benchmarking"], f"201's chips say {chips}")
    hidden_line = page.evaluate("""() => {
      const row = document.querySelector('#discord-log > li[data-id="201"]');
      return [...row.querySelectorAll('.hashtag-line')].some((kid) => kid.hidden && kid.textContent.includes('#kvm'));
    }""")
    walk.check(hidden_line, "201's hashtag-only line still stands under its chips")
    walk.shot("1-cards")

    # 1b. `#1836`: the wide label set falls back inline where it wraps, and
    # comes back to the header when the width returns (desk fits at once).
    inline_state = page.evaluate("""() => {
      const row = document.querySelector('#discord-log > li[data-id="207"]');
      const cluster = row.querySelector('.label-chips');
      const line = row.querySelector('.hashtag-line');
      return {clusterHidden: cluster ? cluster.hidden : null, lineHidden: line ? line.hidden : null};
    }""")
    if walk.touch:
        walk.check(inline_state == {"clusterHidden": True, "lineHidden": False},
                   f"phone wide labels should stand inline, not wrapped in the header: {inline_state}")
    else:
        walk.check(inline_state == {"clusterHidden": False, "lineHidden": True},
                   f"desk wide labels should stand in the header: {inline_state}")
    walk.shot("1b-inline-fallback")
    if walk.touch:
        page.set_viewport_size({"width": 1280, "height": 915})
        walk.until("() => { const c = document.querySelector('#discord-log > li[data-id=\"207\"] .label-chips'); return c && !c.hidden; }",
                   "widening did not bring the wide labels back to the header")
        page.set_viewport_size({"width": 412, "height": 915})
        walk.until("() => { const c = document.querySelector('#discord-log > li[data-id=\"207\"] .label-chips'); return c && c.hidden; }",
                   "narrowing did not put the wide labels back inline")

    # 2. Typing label:kvm filters to the two KVM messages.
    walk.press("#search-toggle")
    page.fill("#search-field", "label:kvm")
    walk.until("() => document.getElementById('search-count').textContent.includes('2 of')",
               "label:kvm was not counted")
    walk.check(walk.shown() == ["201", "205"], f"label:kvm shows {walk.shown()}")
    walk.shot("2-label-search")

    # 3. Whole threads (the search-bar toggle, #1852): the lane thread of the 205 hit stands whole.
    walk.press("#search-entire-threads")
    walk.until("() => document.querySelectorAll('#discord-log > li[data-id=\"204\"]').length === 1 && "
               "document.querySelector('#discord-log > li[data-id=\"204\"]').getClientRects().length > 0",
               "Whole threads did not show the hit's thread root")
    walk.check(walk.shown() == ["201", "204", "205"], f"entire threads shows {walk.shown()}")
    walk.shot("3-entire-threads")
    walk.press("#search-entire-threads")

    # 4. A chip tap filters, and the tapped message keeps its screen place.
    page.fill("#search-field", "")
    walk.until("() => document.querySelectorAll('#discord-log > li[data-id]').length === 8",
               "clearing the search did not bring the channel back")
    row = page.locator('#discord-log > li[data-id="201"]')
    row.scroll_into_view_if_needed()
    walk.settled()
    before = row.bounding_box()
    walk.press('#discord-log > li[data-id="201"] .label-chip >> nth=0')
    # `#2279`: chips search the explicit form.
    walk.until("() => document.getElementById('search-field').value === 'label:#kvm'",
               "the chip did not open the label search")
    walk.until("() => document.getElementById('search-count').textContent.includes('2 of')",
               "the chip's search was not counted")
    after = page.locator('#discord-log > li[data-id="201"]').bounding_box()
    # The search bar is already open here (step 2), so nothing above the list
    # changes: the tapped row keeps its top exactly (`#243`'s promise, owner
    # thread 168, rule 370). `#2285`: the two results fit the screen, so the
    # place is held by room above the rows (desk) or past their foot (phone);
    # positions are fractional, so the bound is half a pixel. The old window
    # (up to 240 px down) let a 110 px move on the phone through.
    walk.check(before is not None and after is not None and abs(after["y"] - before["y"]) <= 0.5,
               f"the tapped message jumped: {before and before['y']} -> {after and after['y']}")
    walk.shot("4-chip-filter")

    # 4b. `#1853`: the Labels drop-down — Pinned built in first, labels most
    # used first, the filter box, single-select through the real routes.
    page.fill("#search-field", "")
    walk.until("() => document.querySelectorAll('#discord-log > li[data-id]').length === 8",
               "clearing the search did not bring the channel back")
    walk.press("#labels-button")
    walk.until("() => !document.getElementById('labels-panel').hidden", "the Labels panel did not open")
    walk.check(page.evaluate("() => document.getElementById('labels-button').getAttribute('aria-expanded')") == "true",
               "the Labels button does not say it is open")
    # The options beyond All/Pinned are drawn from the labels fold, which lands after the
    # panel opens (`#2283` C3's gate caught the read winning that race under load): wait
    # for the fold's options, as the filter step below already waits for its narrowing.
    walk.until("() => document.getElementById('labels-option-kvm') !== null",
               "the drop-down never drew the labels fold's options")
    option_ids = page.evaluate("() => [...document.querySelectorAll('#labels-listbox .labels-option')].map((li) => li.id)")
    walk.check(option_ids[:3] == ["labels-option-all", "labels-option-pinned", "labels-option-kvm"],
               f"the drop-down order says {option_ids}")
    pinned_count = page.evaluate("() => document.querySelector('#labels-option-pinned .labels-option-count').textContent")
    walk.check("in this channel" in pinned_count, f"Pinned's count says {pinned_count!r}")
    kvm_count = page.evaluate("() => document.querySelector('#labels-option-kvm .labels-option-count').textContent")
    walk.check(kvm_count == "2 in loaded history", f"#kvm's count says {kvm_count!r}")
    page.fill("#labels-filter-input", "kv")
    walk.until("() => document.querySelectorAll('#labels-listbox .labels-option').length === 3",
               "the filter box did not narrow the drop-down")
    page.fill("#labels-filter-input", "")
    walk.shot("4b-dropdown")
    walk.press("#labels-option-perf")
    walk.until("() => document.getElementById('search-field').value === 'label:#perf'",
               "picking #perf did not filter to it")
    walk.check(walk.shown() == ["206"], f"label:perf shows {walk.shown()}")
    walk.check(page.evaluate("() => document.getElementById('labels-button').getAttribute('data-active-label')") == "#perf",
               "the Labels button does not name #perf")
    # Pinned from the drop-down, then All messages back out of it.
    walk.press("#labels-button")
    walk.press("#labels-option-pinned")
    walk.until("() => document.getElementById('pane-discord').hasAttribute('data-pinned-only')",
               "picking Pinned did not show the pinned list")
    labels_button_says_pinned(walk)
    walk.press("#labels-button")
    walk.press("#labels-option-all")
    walk.until("() => !document.getElementById('pane-discord').hasAttribute('data-pinned-only')",
               "All messages did not clear the pinned list")
    # Keyboard alone: Down from the filter box to All, Down again to Pinned,
    # Enter picks it, Escape closes the panel another time.
    # `#2483 labels-redraw-drops-focus`: the labels read the drop-down sends as it opens is held
    # until the keyboard stands on Pinned, so its answer redraws the options under the keyboard (on
    # a hot host it landed there on its own, and the redraw took the keyboard to the page); Enter
    # after that redraw still picks Pinned.
    api = walk.api
    assert api is not None, "the labels walk holds its own fixture's labels read"
    api.labels_open.clear()
    reads = api.labels_reads
    walk.press("#labels-button")
    walk.until("() => document.activeElement && document.activeElement.id === 'labels-filter-input'",
               "opening the drop-down did not put the keyboard in its filter box")
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while api.labels_reads == reads and time.monotonic() < deadline:
        page.wait_for_timeout(25)
    walk.check(api.labels_reads > reads, "opening the drop-down sent no labels read")
    page.keyboard.press("ArrowDown")
    walk.until("() => document.activeElement && document.activeElement.id === 'labels-option-all'",
               "Down from the filter box did not stand the keyboard on All")
    page.keyboard.press("ArrowDown")
    walk.until("() => document.activeElement && document.activeElement.id === 'labels-option-pinned'",
               "Down from All did not stand the keyboard on Pinned")
    page.evaluate("() => { document.getElementById('labels-listbox').firstElementChild.dataset.walkDrawn = 'before'; }")
    api.labels_open.set()
    walk.until("() => { const first = document.getElementById('labels-listbox').firstElementChild; "
               "return first !== null && first.dataset.walkDrawn !== 'before'; }",
               "the held labels read's answer did not redraw the options")
    walk.settled()
    # The drop-down as the keyboard holds it once the refresh has redrawn it: Pinned keeps its ring.
    walk.shot("4c-dropdown-keyboard-after-refresh")
    focused = page.evaluate("() => document.activeElement ? document.activeElement.id || document.activeElement.tagName : null")
    page.keyboard.press("Enter")
    if focused == "labels-option-pinned":
        walk.until("() => document.getElementById('pane-discord').hasAttribute('data-pinned-only')",
                   "Enter on Pinned after the redraw did not pick it")
    walk.settled()
    # What the reader sees after that Enter: Pinned picked and the drop-down shut. (Before `#2483` the
    # keyboard was on the page by then: nothing picked, the drop-down still open, Pinned still ringed.)
    walk.shot("4d-dropdown-keyboard-enter")
    walk.check(focused == "labels-option-pinned",
               f"the refresh's redraw took the keyboard off Pinned (to {focused}): the Enter after it picked nothing")
    walk.press("#labels-button")
    page.keyboard.press("Escape")
    walk.until("() => document.getElementById('labels-panel').hidden", "Escape did not close the drop-down")
    walk.press("#labels-button")
    walk.press("#labels-option-all")
    page.fill("#search-field", "")

    # 5. Settings > Labels: both sort orders, then Combine into a group.
    page.evaluate("() => document.getElementById('open-settings')?.click()")
    # The settings opener's own id varies by build of the walk; fall back to the key.
    if page.evaluate("() => document.getElementById('screen-settings').hidden"):
        page.keyboard.press(",")
    walk.until("() => !document.getElementById('screen-settings').hidden", "Settings did not open")
    for toggle, body in (("#fold-settings-messages", "fold-settings-messages-body"),
                         ("#fold-labels", "fold-labels-body")):
        if page.evaluate(f"() => document.getElementById('{body}').hidden"):
            page.click(toggle)
    walk.until("() => !document.getElementById('fold-labels-body').hidden", "the Labels fold did not open")
    walk.until("() => document.querySelectorAll('#labels-list .label-row').length === 8",
               "Settings did not list the eight labels")
    names = page.evaluate("() => [...document.querySelectorAll('#labels-list .label-name')].map((n) => n.textContent)")
    walk.check(names == ["#kvm", "#alpha-long-label", "#benchmark", "#benchmarking", "#bravo-long-label", "#charlie-long-label", "#delta-long-label", "#perf"],
               f"count order says {names}")
    page.locator("#labels-list").scroll_into_view_if_needed()
    walk.settled()
    walk.shot("5-settings-count")
    page.click("#labels-sort")
    names = page.evaluate("() => [...document.querySelectorAll('#labels-list .label-name')].map((n) => n.textContent)")
    walk.check(names == ["#alpha-long-label", "#benchmark", "#benchmarking", "#bravo-long-label", "#charlie-long-label", "#delta-long-label", "#kvm", "#perf"], f"A-Z order says {names}")
    page.locator("#labels-list").scroll_into_view_if_needed()
    walk.settled()
    walk.shot("6-settings-alpha")
    page.click("#labels-sort")

    def check_row(name: str) -> None:
        page.evaluate(f"""() => {{
          const row = [...document.querySelectorAll('#labels-list .label-row')]
            .find((r) => r.querySelector('.label-name').textContent === '#{name}');
          row.querySelector('input[type=checkbox]').click();
        }}""")

    # Check #benchmarking and #benchmark (selection survives the filter between).
    page.fill("#labels-filter", "benchmarking")
    check_row("benchmarking")
    page.fill("#labels-filter", "benchmark")
    check_row("benchmark")
    page.fill("#labels-filter", "")
    walk.until("() => document.getElementById('labels-combine').textContent.includes('(2)')",
               "the two checks did not survive filtering")
    page.locator("#labels-list").scroll_into_view_if_needed()
    walk.settled()
    walk.press("#labels-combine")
    walk.until("() => !document.getElementById('label-group-dialog').hidden", "the Combine dialog did not open")
    prefilled = page.evaluate("() => document.getElementById('label-group-name').value")
    walk.check(prefilled in ("benchmarking", "benchmark"), f"the group name starts as {prefilled!r}")
    page.fill("#label-group-name", "benchmarking")
    walk.shot("7-combine-dialog")
    page.click("#label-group-save")
    walk.until("() => document.getElementById('label-group-dialog').hidden",
               "the Combine dialog did not close after Save")
    walk.until("() => document.querySelectorAll('#labels-list .label-group-marker').length === 1",
               "not exactly one (G) row after combining")
    grouped = page.evaluate("""() => [...document.querySelectorAll('#labels-list .label-name')]
      .map((n) => n.textContent)""")
    walk.check(grouped == ["#benchmarking", "#kvm", "#alpha-long-label", "#bravo-long-label", "#charlie-long-label", "#delta-long-label", "#perf"],
               f"after combining the list says {grouped}")
    walk.shot("8-grouped")

    # 6. From a grouped row, (G) edits; from the name, the filtered view.
    page.locator("#labels-list .label-group-marker").first.click()
    walk.until("() => !document.getElementById('label-group-dialog').hidden && "
               "!document.getElementById('label-group-dissolve').hidden",
               "the (G) dialog did not open for editing")
    page.click("#label-group-close")

    # 7. Back on the channel with Discuss open (the phone matrix asks for it).
    page.evaluate("() => document.getElementById('close-settings').click()")
    walk.until("() => document.getElementById('screen-settings').hidden", "Settings did not close")
    # The search from the chip step is still open; Discuss stands beside it closed.
    if not page.evaluate("() => document.getElementById('search-field').hidden"):
        page.evaluate("() => document.getElementById('search-toggle').click()")
    page.evaluate("() => document.getElementById('discuss-open').click()")
    walk.until("() => !document.getElementById('discuss-panel').hidden", "Discuss did not open")
    walk.shot("10-discuss")


def main() -> None:
    args = arguments()
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        raise SystemExit("playwright is not installed: python3 -m playwright install chromium")
    sizes = (("phone", 412, 915, True), ("desk", 1280, 800, False))
    with sync_playwright() as playwright:
        for label, width, height, touch in sizes:
            for theme in ("light", "dark"):
                if args.only and f"{label}-{theme}" not in args.only:
                    continue
                # A fresh fixture per walk: groups made by one walk must not
                # leak into the next (they did, and shot 8 lied about it).
                api = LabelsApi()
                server = ThreadingHTTPServer(("127.0.0.1", 0), labels_handler(api))
                threading.Thread(target=server.serve_forever, daemon=True).start()
                origin = f"http://127.0.0.1:{server.server_port}"
                try:
                    with tempfile.TemporaryDirectory() as profile:
                        context = playwright.chromium.launch_persistent_context(
                            profile, headless=True, executable_path=args.browser_executable,
                            viewport={"width": width, "height": height},
                            device_scale_factor=2.6 if touch else 1,
                            has_touch=touch, is_mobile=touch,
                            color_scheme=theme,
                        )
                        browser_waits.hot_host_timeouts(context)
                        page = context.pages[0] if context.pages else context.new_page()
                        page.add_init_script(IOS_VIEWPORT_JS)
                        page.goto(origin)
                        walk = Walk(page, f"{label}-{theme}", touch, args.screenshots, api)
                        if touch:
                            walk.page.evaluate(f"() => window.__iosKeyboard({KEYBOARD_PX})")
                        walk_through(walk)
                        if touch:
                            walk.shot("9-keyboard")
                            walk.page.evaluate("() => window.__iosClose()")
                        context.close()
                        print(f"{label}-{theme}: labels walk passed")
                finally:
                    server.shutdown()
    print("labels browser: all walks passed")


if __name__ == "__main__":
    main()

