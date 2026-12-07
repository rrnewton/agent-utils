#!/usr/bin/env python3
"""A pinned archived row looks archived, in real Chromium (`#2613`).

`#2613 vibe-talk-pinned-archived-style`. The owner, 2026-11-30: "pinned
archived vibe talk messages seem just as visible / light colored as
unarchived messages." A channel of seven messages over one day: a pinned
archived row under the day seam, a pinned archived plain row, an unpinned
archived row, a pinned unarchived row, an unpinned unarchived row, and two
replies (pinned archived, pinned unarchived). At 1280x800 in the dark
scheme and 412x915 in the light one, by computed style only:

  in Main with read shown, each plain row computes its state's depth
  (pinned archived 0.68, unpinned archived 0.42, unarchived 1) with the
  archived rows greyed; the seam and reply rows, which draw their fade as
  a veil over the box, compute a veil of (1 - depth) in the page colour
  with the pin's gold edge inset in it, where an unarchived pinned row's
  veil is clear; a selected pinned archived row is back at full strength;
  under Fold read the revealed pinned archived row keeps its depth; and
  the pinned-only list draws the same dress.

Pass --web-root DIR to run it against another copy of the page (main
before the change computes the seam and reply rows at full strength,
their veils taken by the gold edge), and --screenshots DIR to keep a PNG
per stage.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import offline_cache_browser as fixture
from offline_cache_browser import TOKEN, FakeApi, Json, check, handler_for, message
import browser_waits
import page_sources

if TYPE_CHECKING:
    from playwright.sync_api import Page

# 200 seam (first of the day), pinned, archived. 201 pinned archived,
# 202 unpinned archived, 203 pinned, 204 plain, 205 reply pinned archived,
# 206 reply pinned. 207 a thread root, pinned and archived, with 208 an
# unread reply in its thread: unread-replies in Main, a thread strip in All.
ARCHIVED = ["200", "201", "202", "205", "207"]
PINNED = ["200", "201", "203", "205", "206", "207"]
THREAD_ID = "spaces/A/threads/pinarch"


class PinnedArchivedApi(FakeApi):
    """Seven messages on one day, pinned and archived as the walk says."""

    def __init__(self) -> None:
        super().__init__()
        self.messages = [message(i, f"pinned archive {i}") for i in range(9)]
        self.messages[5]["reply_to"] = "204"
        self.messages[6]["reply_to"] = "204"
        root = {"id": THREAD_ID, "root_message_id": "207", "is_root": True,
                "reply_count": 1, "reply_count_exact": True}
        self.messages[7]["thread"] = root
        self.messages[8]["thread"] = {**root, "is_root": False}
        self.threads = [{
            "id": THREAD_ID, "root": self.messages[7], "title": "pinned archive thread",
            "reply_count": 1, "reply_count_exact": True,
            "updated_at": self.messages[8]["timestamp"],
        }]
        self.serve_pins_revision = True
        self.pins = {}
        for pid in PINNED:
            held = self.messages[int(pid) - 200]
            self.pins[pid] = {
                "message_id": pid, "author": held["author"], "author_id": held["author_id"],
                "author_is_bot": held["author_is_bot"], "content": held["content"],
                "timestamp": held["timestamp"], "thread_id": None, "thread_root": False,
                "truncated": False, "pinned_at_ms": 1_790_000_000_000,
            }
        self.pins_revision = 1

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "discuss_available": True}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        return {**answer, "dismissed": list(ARCHIVED)}


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    parser.add_argument("--screenshots", type=Path)
    return parser.parse_args()


ROW_JS = """(listId) => [...document.querySelectorAll(`#${listId} > li[data-id]`)].map((li) => {
  const cs = getComputedStyle(li);
  const after = getComputedStyle(li, '::after');
  const body = li.querySelector('.body');
  return {id: li.getAttribute('data-id'), pinned: li.getAttribute('data-pinned'),
    archived: li.getAttribute('data-archived'), seam: li.getAttribute('data-seam'),
    reply: li.getAttribute('data-is-reply'), selected: li.getAttribute('data-selected'),
    unread: li.getAttribute('data-unread-replies'), strip: li.hasAttribute('data-thread-strip'),
    stack: li.getAttribute('data-stack-under'), marker: li.getAttribute('data-reply-marker'),
    bookmark: li.getAttribute('data-bookmark'),
    opacity: Number(cs.opacity), filter: cs.filter,
    bodyFilter: body ? getComputedStyle(body).filter : null,
    afterWidth: after.width, afterBackground: after.backgroundColor,
    afterShadow: after.boxShadow, afterBorderRight: after.borderRightWidth + ' ' + after.borderRightColor,
    hidden: li.hidden, rects: li.getClientRects().length};
})"""


def veil_alpha(background: str) -> float | None:
    """The alpha of a computed `backgroundColor`: `rgba()`'s fourth part,
    `color(srgb ... / a)`'s part after the slash, 1 for an opaque colour."""
    if "/" in background:
        tail = background.rsplit("/", 1)[1].removesuffix(")").strip()
        return float(tail)
    parts = [p.strip() for p in background.removeprefix("rgba(").removesuffix(")").split(",")]
    if len(parts) == 4:
        return float(parts[3])
    if background.startswith(("rgb(", "color(")):
        return 1.0
    return None


class Walk:
    def __init__(self, page: Page, label: str, shots: Path | None) -> None:
        self.page = page
        self.label = label
        self.shots = shots

    def check(self, condition: bool, why: str) -> None:
        check(condition, f"{self.label}: {why}")

    def shot(self, name: str) -> None:
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"{self.label}-{name}.png"))

    def until(self, script: str, why: str, seconds: float = 20) -> None:
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline and not self.page.evaluate(script):
            self.page.wait_for_timeout(25)
        self.check(bool(self.page.evaluate(script)), why)

    def rows(self, list_id: str = "discord-log") -> dict[str, Json]:
        return {cast(str, row["id"]): row for row in cast(list[Json], self.page.evaluate(ROW_JS, list_id))}

    def depth(self, row: Json, want_opacity: float, want_grey: bool, why: str) -> None:
        """A plain row: its own opacity and grey, as its state says."""
        self.check(abs(cast(float, row["opacity"]) - want_opacity) < 0.01,
                   f"{why}: opacity is {row['opacity']}, not {want_opacity}")
        self.check((row["filter"] == "grayscale(1)") == want_grey,
                   f"{why}: filter is {row['filter']}")

    def veiled(self, row: Json, want_alpha: float, why: str) -> None:
        """A box-drawn row: a veil of (1 - depth) over it, gold edge inside."""
        alpha = veil_alpha(cast(str, row["afterBackground"]))
        self.check(alpha is not None and abs(alpha - want_alpha) < 0.03,
                   f"{why}: veil is {row['afterBackground']}, not alpha {want_alpha}")
        self.check(cast(str, row["afterBorderRight"]).startswith("4px")
                   and "rgba(0, 0, 0, 0)" not in cast(str, row["afterBorderRight"]),
                   f"{why}: the gold edge is not the veil's right border: {row['afterBorderRight']}")
        want_filter = "grayscale(1)" if want_alpha > 0 else "none"
        self.check(row["bodyFilter"] == want_filter,
                   f"{why}: body filter is {row['bodyFilter']}, not {want_filter}")


def walk_through(walk: Walk) -> None:
    page = walk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector("#search-toggle", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    walk.until("() => document.querySelectorAll('#discord-log > li[data-id]').length === 9",
               "the channel did not open with its nine messages")
    # The pins arrive on a read of their own, after the rows: a row read before its pin is drawn
    # computes an unpinned depth (0.42, not 0.68), which is a hot host's timing, not the page's
    # answer. So every pinned message is drawn pinned first (`#2885`, found in its package runs).
    walk.until("() => [" + ", ".join(f"'{pid}'" for pid in PINNED) + "].every((id) => "
               "document.querySelector(`#discord-log > li[data-id=\"${id}\"]`)?.getAttribute('data-pinned') === 'true')",
               "the pinned messages were never drawn pinned")
    # No fixed settle (owner rule 346): wait until no row has a running animation or
    # transition, so a hot host never reads a row mid-fade.
    walk.until("() => [...document.querySelectorAll('#discord-log > li[data-id]')]"
               ".every((li) => li.getAnimations().length === 0)",
               "the rows never came to rest")
    rows = walk.rows()
    walk.check(rows["200"]["seam"] == "day", "the first row carries no day seam")
    # The veil-drawn rows FIRST, so a page without the fix fails here, on the owner's
    # symptom (a veil row at full strength, its veil taken by the gold edge).
    walk.veiled(rows["200"], 0.32, "seam pinned archived")
    walk.veiled(rows["205"], 0.32, "reply pinned archived")
    walk.veiled(rows["206"], 0.0, "reply pinned unarchived")
    # The thread root carries its thread strip in this flat list, over its veil.
    walk.check(cast(bool, rows["207"]["strip"]), f"the thread root carries no strip: {rows['207']}")
    walk.veiled(rows["207"], 0.32, "thread-strip pinned archived")
    # Then the four plain states, at their depths.
    walk.depth(rows["201"], 0.68, True, "pinned archived")
    walk.depth(rows["202"], 0.42, True, "unpinned archived")
    walk.depth(rows["203"], 1, False, "pinned unarchived")
    walk.depth(rows["204"], 1, False, "unpinned unarchived")
    walk.shot("1-main")
    # Selected, a pinned archived row comes all the way back.
    page.locator('#discord-log > li[data-id="201"] .body').click()
    walk.until("() => document.querySelector('#discord-log > li[data-id=\"201\"]')"
               ".getAttribute('data-selected') === 'true'", "the click did not select the row")
    rows = walk.rows()
    walk.depth(rows["201"], 1, False, "selected pinned archived")
    walk.shot("2-selected")
    # Fold read: the revealed pinned archived row keeps its depth.
    page.evaluate("() => document.getElementById('action-menu-open').click()")
    walk.until("() => { const b = document.getElementById('todo-filter');"
               " const r = b.getBoundingClientRect(); return r.width > 0 && r.height > 0; }",
               "the read-mode button did not appear in the menu")
    page.evaluate("() => document.getElementById('todo-filter').click()")
    walk.until("() => document.getElementById('todo-filter').dataset.readMode === 'fold'",
               "Fold read did not turn on")
    page.evaluate("() => document.querySelector('#discord-log .read-run-pins')?.click()")
    walk.until("() => { const li = document.querySelector('#discord-log > li[data-id=\"201\"]');"
               " return li && li.getClientRects().length && !li.hidden; }",
               "the pinned archived row was not revealed")
    rows = walk.rows()
    walk.depth(rows["201"], 0.68, True, "revealed pinned archived")
    walk.shot("3-fold-revealed")
    # The pinned-only list draws the same dress.
    page.locator("#search-toggle").click()
    walk.until("() => !document.getElementById('labels-button').hidden", "the Labels filter did not appear")
    page.locator("#labels-button").click()
    walk.until("() => !document.getElementById('labels-panel').hidden", "the Labels panel did not open")
    page.locator("#labels-option-pinned").click()
    walk.until("() => document.getElementById('pane-discord').hasAttribute('data-pinned-only')",
               "choosing Pinned did not turn it on")
    walk.until("() => document.querySelectorAll('#pinned-log > li[data-id]').length === 6",
               "the Pinned list does not show the six pins")
    page.wait_for_timeout(400)
    # Move the selection off the archived row (it follows the message into this list).
    page.locator('#pinned-log > li[data-id="203"] .body').click()
    walk.until("() => document.querySelector('#pinned-log > li[data-id=\"203\"]')"
               ".getAttribute('data-selected') === 'true'", "the click did not move the selection")
    rows = walk.rows("pinned-log")
    walk.depth(rows["201"], 0.68, True, "pinned-only pinned archived")
    walk.depth(rows["203"], 1, False, "pinned-only pinned unarchived")
    walk.veiled(rows["200"], 0.32, "pinned-only seam pinned archived")
    # No box rule draws a pinned list reply's fade: as a plain row, at 0.68.
    walk.depth(rows["205"], 0.68, True, "pinned-only reply pinned archived")
    walk.shot("4-pinned-only")
    # All (flat): the same rows, the strip still over the veil.
    page.keyboard.press("Escape")
    page.wait_for_timeout(400)
    page.keyboard.press("Control+2")
    page.wait_for_timeout(800)
    rows = walk.rows()
    walk.check(cast(bool, rows.get("207", {}).get("strip", False)),
               f"the thread root carries no strip in All: {rows.get('207')}")
    walk.veiled(rows["207"], 0.32, "thread-strip pinned archived in All")
    walk.shot("5-all")
    errors = page.evaluate("() => document.getElementById('status')?.textContent || ''")
    walk.check("not served" not in str(errors) and "404" not in str(errors),
               f"the page reports a serving failure: {errors}")


def main() -> None:
    args = arguments()
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        raise SystemExit("playwright is not installed: python3 -m playwright install chromium")
    sizes: tuple[tuple[str, int, int, bool, Literal["dark", "light"]], ...] = (
        ("desk-dark", 1280, 800, False, "dark"), ("phone-light", 412, 915, True, "light"))
    with sync_playwright() as playwright:
        for label, width, height, touch, theme in sizes:
            api = PinnedArchivedApi()
            server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
            threading.Thread(target=server.serve_forever, daemon=True).start()
            origin = f"http://127.0.0.1:{server.server_port}"
            try:
                with tempfile.TemporaryDirectory() as profile:
                    context = playwright.chromium.launch_persistent_context(
                        profile, headless=True, executable_path=args.browser_executable,
                        viewport={"width": width, "height": height},
                        device_scale_factor=2.6 if touch else 1,
                        has_touch=touch, is_mobile=touch, color_scheme=theme)
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0] if context.pages else context.new_page()
                    page.goto(origin)
                    walk_through(Walk(page, label, args.screenshots))
                    context.close()
                    print(f"{label}: pinned-archived walk passed")
            finally:
                server.shutdown()
    print("pinned-archived browser: all walks passed")


if __name__ == "__main__":
    main()
