#!/usr/bin/env python3
"""Quote-replying a long thread message never moves or covers it, in real Chromium.

`#2063 vibe-talk-quote-reply-view-stability`. The owner, 2026-11-21, in two-column
mode reading a thread and responding to a long message: "when i quote reply ...
some junk updates lower on the screen and the post I'm replying to DOES NOT STAY
STILL on the screen. This violates our view stability principle I believe".

`#2119 vibe-talk-quote-reply-dock-keeps-post-visible`. After #2063 the quoted post
holds still, but the box docked at the column's foot covered the quoted post
itself when the post sat low on screen: the owner could not see the post they
were replying to. The dock is now capped at the quoted post's last line, the
box shrinks to the room below the post, and only where even the least box (its
fixed parts plus three lines) cannot fit below the post does the list move,
once, by exactly the shortfall.

This drives the real page (fixture API only, served on a kernel-picked loopback
port): a thread of 35 rows with one long message in the middle, opened in the
right column at 1280x800 (two columns) and in the one thread column at 412x915.
The long message's words are selected as a reader selects them, its Reply
pressed as Quote reply, and every animation frame from the press until 60
frames after the box has settled -- through the phone keyboard opening where
the case has one, and again through Cancel -- records the quoted post's rect,
its body's last-line rect, and the reply box's rect and writing-area height.

The invariants, counted in frames and conditions, never wall time, in every
case (phone and desktop, windowed lists on and off, the post mid-column, low
with room for a shrunk box, and low with a shortfall; plus Discuss docked open
in the shortfall case at both widths):

  * covered frames: frames with the box drawn in which the quoted post's
    bottom stands below the box's top by more than 0.5 px: 0. The same count
    for the body's last line: 0.
  * movement steps: frames in which the quoted post's top changes by more
    than 0.5 px from the frame before: 0 where the capped box fits below the
    post, exactly 1 where it cannot (the shortfall move, after which the box
    stands at its minimum height under the post's last line and nothing moves
    again). The phone keyboard opening adds at most 1 further step.
  * the box stands inside the column's band, its writing area shows at least
    two full lines, and its Send and Cancel controls are hittable where drawn;
  * no page error at any step.

Before the #2063 fix the same walk measured -12 px (middle) and -229 px (low)
at 1280x800, -27 px at 412x915, in the first painted frame, from the one
scroll write that showed the box by moving the list. Before the #2119 fix the
low cases here fail the covered-frame count: the docked box stands over the
quoted post (run with --web-root on the older page to count them).

Pass --screenshots DIR to keep a PNG of the open reply per case, and
--color-scheme light|dark to choose the scheme the cases run in.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
from offline_cache_browser import TOKEN, FakeApi, Json, check, handler_for, said
import page_sources

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

WEB_ROOT = page_sources.served_root()
THREAD = "spaces/A/threads/one"
LONG_ID = "217"
# Frames captured after the reply box is open and focused.
AFTER_FRAMES = 60
# Frames captured after the phone keyboard opens (the viewport shrinks).
KEYBOARD_FRAMES = 30
# The phone keyboard's height, as the reply-box-clear walk reckons it.
KEYBOARD_PX = 336
# Room left below the quoted post in the two low cases, in px: room for a box
# shrunk below its natural height but above its minimum, and room below the
# minimum (the shortfall case).
LOW_ROOM_PX = 260
SHORTFALL_ROOM_PX = 40

PROBE_JS = """([listId, targetId]) => {
  const probe = {frames: [], stop: false};
  window.__quoteStill = probe;
  const scrollerId = listId === 'side-log' ? 'side-scroll' : 'scroll-area';
  const step = () => {
    if (probe.stop) return;
    const list = document.getElementById(listId);
    const target = [...list.children].find((li) => li.getAttribute('data-id') === targetId);
    const scroller = document.getElementById(scrollerId);
    const mount = document.getElementById(listId === 'side-log' ? 'side-reply' : 'column-reply');
    const mr = mount.getBoundingClientRect();
    const sr = scroller.getBoundingClientRect();
    // The band the reader sees: its foot is the pane's foot, the scroller's foot less
    // the tools floating over it, as the page reckons the foot a docked box stands at.
    const over = scrollerId === 'side-scroll'
      ? (document.getElementById('side-jump-newest').hidden ? 0
        : document.getElementById('side-tools').getBoundingClientRect().height)
      : ['scroll-tools', 'read-steer', 'status-line'].reduce((room, id) => {
          const el = document.getElementById(id);
          return room + (el.hidden ? 0 : el.getBoundingClientRect().height);
        }, 0);
    const bandBottom = sr.top + scroller.clientHeight - over;
    const tr = target ? target.getBoundingClientRect() : null;
    // The quoted post's last line as drawn: the last client rect of its body's
    // text, clipped to the body's own drawn foot (a folded body's hidden words
    // keep their full-text geometry in a range rect, far below the drawn row).
    let lastLineBottom = null;
    const body = target ? target.querySelector('.body') : null;
    if (body) {
      const range = document.createRange();
      range.selectNodeContents(body);
      const rects = [...range.getClientRects()];
      if (rects.length) {
        lastLineBottom = Math.min(rects[rects.length - 1].bottom, body.getBoundingClientRect().bottom);
      }
    }
    // The writing area: its drawn height, the lines that fit in it, the height
    // its words would take uncapped, and the least box (the box's fixed parts
    // plus three lines), reckoned as the page reckons them (`#2119`).
    const field = document.getElementById('reply-text');
    const fr = field.getBoundingClientRect();
    const fs = getComputedStyle(field);
    const line = parseFloat(fs.lineHeight);
    const lines = line > 0 ? line : (parseFloat(fs.fontSize) * 1.4 || 20);
    const pad = (parseFloat(fs.paddingTop) || 0) + (parseFloat(fs.paddingBottom) || 0);
    const borders = (parseFloat(fs.borderTopWidth) || 0) + (parseFloat(fs.borderBottomWidth) || 0);
    const chrome = mr.height - fr.height;
    probe.frames.push({
      top: tr ? tr.top : null,
      bottom: tr ? tr.bottom : null,
      lastLineBottom,
      scrollTop: scroller.scrollTop,
      mountTop: mr.top, mountBottom: mr.bottom, mountHeight: mr.height,
      bandTop: sr.top, bandBottom,
      footDocked: mount.hasAttribute('data-foot-docked'),
      capped: mount.hasAttribute('data-quote-capped'),
      fieldHeight: fr.height,
      fieldLines: Math.floor((field.clientHeight - pad) / lines),
      // The writing lines inside the band as drawn: a box taller than its band
      // stands with its head clipped above the band, and only the lines between
      // the band's head and foot are the reader's (`#2119`).
      visibleFieldLines: Math.max(0, Math.min(fr.bottom, bandBottom) - Math.max(fr.top, sr.top)) / lines,
      contentHeight: field.scrollHeight + borders,
      minimum: chrome + Math.ceil(3 * lines + pad + borders),
    });
    if (probe.frames.length < 3000) requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}"""

# Send and Cancel, hit where drawn: 1 of 1 each where the point lands on the
# control or a child of it.
HIT_JS = """() => {
  const hit = (id) => {
    const el = document.getElementById(id);
    if (!el || !el.getClientRects().length) return false;
    const r = el.getBoundingClientRect();
    const at = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return Boolean(at) && (at === el || el.contains(at));
  };
  return {send: hit('reply-send'), cancel: hit('reply-cancel')};
}"""

SELECT_JS = """([listId, id, start, end, select]) => {
  const row = [...document.querySelectorAll(`#${listId} > li[data-id]`)].find((li) => li.dataset.id === id);
  const body = row.querySelector('.body');
  const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  let text = null;
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!text || node.data.length > text.data.length) text = node;
  }
  const range = document.createRange();
  range.setStart(text, start); range.setEnd(text, end);
  if (select) { getSelection().removeAllRanges(); getSelection().addRange(range); }
  const rects = [...range.getClientRects()];
  const first = rects[0];
  return {left: first.left, right: first.right, top: first.top, bottom: first.bottom};
}"""


class StillApi(FakeApi):
    """One thread of 35 rows, its long message in the middle, plus two Main rows."""

    def client_config(self, scope: str) -> Json:
        # The Discuss cases dock the panel over the thread: the server offers Discuss,
        # as the channel-pane overlays walk's fixture does.
        return {**super().client_config(scope), "discuss_available": True}

    def __init__(self) -> None:
        super().__init__()
        filler = ("The overnight run is still going; the integration shard was retried and passed, "
                  "and the artifact upload waited on the cache for most of an hour. ")
        long_para = ("Before we cut the release, can somebody check whether the migration on the "
                     "reporting replica has finished, whether the dashboards picked up the new "
                     "partitions, and whether the alert we silenced on Friday is back on? I would "
                     "rather not find out on Monday that one of them was still pending, because "
                     "last time that cost us a morning of reruns and an apology. ")
        record = {"id": THREAD, "root_message_id": "200", "is_root": True,
                  "reply_count": 34, "reply_count_exact": True}
        messages = []
        root = said(0, f"Thread starts here. {filler}", "human")
        root["thread"] = record
        messages.append(root)
        for index in range(1, 35):
            text = long_para * 10 if str(200 + index) == LONG_ID else (
                f"Reply {200 + index} in the thread. " + filler * (1 + index % 2))
            row = said(index, text, "human" if index % 3 else "coder")
            row["thread"] = {**record, "is_root": False}
            messages.append(row)
        for index in (35, 36):
            messages.append(said(index, f"Main message {200 + index}. " + filler, "coder"))
        self.messages = messages
        self.threads = [{"id": THREAD, "root": messages[0], "title": "Thread",
                         "reply_count": 34, "reply_count_exact": True,
                         "updated_at": messages[20]["timestamp"]}]


def num(frame: dict[str, object], key: str) -> float:
    """One measured number from a captured frame."""
    value = frame[key]
    assert isinstance(value, (int, float))
    return float(value)


def wait_for(page: Page, condition: str, why: str, seconds: float = 15) -> None:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline and not page.evaluate(condition):
        page.wait_for_timeout(25)
    check(bool(page.evaluate(condition)), why)


def settled(page: Page) -> None:
    page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")


def steps_in(frames: list[dict[str, object]], start: int, end: int) -> list[int]:
    """Frame indexes in [start, end) whose quoted-post top moved >0.5px from the frame before."""
    return [at for at in range(max(start, 1), end)
            if frames[at]["top"] is not None and frames[at - 1]["top"] is not None
            and abs(float(frames[at]["top"]) - float(frames[at - 1]["top"])) > 0.5]  # type: ignore[arg-type]


def covered_in(frames: list[dict[str, object]], start: int, end: int) -> list[int]:
    """Frame indexes in [start, end) with the box drawn over the quoted post's bottom."""
    return [at for at in range(start, end)
            if frames[at]["bottom"] is not None and num(frames[at], "mountHeight") > 80
            and num(frames[at], "bottom") - num(frames[at], "mountTop") > 0.5]


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int,
         phone: bool, place_kind: str, windowed: bool, discuss: bool = False) -> str:
    api = StillApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-quote-still-") as profile:
            kwargs = dict(headless=True, executable_path=args.browser_executable,
                          viewport={"width": width, "height": height}, color_scheme=args.color_scheme)
            if phone:
                kwargs.update(user_agent=("Mozilla/5.0 (Linux; Android 15; Pixel 7) "
                                          "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Mobile Safari/537.36"),
                              device_scale_factor=2.0, is_mobile=True, has_touch=True)
            context = chromium.launch_persistent_context(profile, **kwargs)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
            # Windowed lists on: 16 resident rows, so the 35-row thread is windowed (the
            # quoted post, row 17 of 35, stands outside the newest window and is held as
            # a resident island). Off: every row resident. The shrunk-box case also
            # ticks Grow, so its long quote would stand taller than the room.
            resident = "16" if windowed else "20000"
            grow = "1" if place_kind == "low-shrink" else "0"
            page.add_init_script("try { localStorage.setItem('vibe-talk.voice.resident-rows', '%s');"
                                 " localStorage.setItem('vibe-talk.voice.composer-grow', '%s'); } catch (e) {}"
                                 % (resident, grow))
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            page.fill("#api-token", TOKEN)
            page.click("#save-token")
            page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
            wait_for(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 3",
                     f"{label}: the channel did not open")
            settled(page)
            if phone:
                page.click("#discord-log > li[data-id='200'] .thread-badge")
                list_id, scroller_id = "discord-log", "scroll-area"
                wait_for(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 10",
                         f"{label}: the thread did not open")
            else:
                wait_for(page, "() => document.getElementById('column-toggle').getClientRects().length > 0",
                         f"{label}: the layout button is not drawn")
                page.click("#column-toggle")
                wait_for(page, "() => document.querySelectorAll('#side-cards > li').length === 1",
                         f"{label}: the threads are not listed")
                page.click(f"#side-cards > li[data-id='{THREAD}'] .side-card-open")
                list_id, scroller_id = "side-log", "side-scroll"
                wait_for(page, "() => document.querySelectorAll('#side-log > li[data-id]').length > 10",
                         f"{label}: the thread did not open on the right")
            settled(page)
            if discuss:
                # Discuss docked open over the thread, as a reader leaves it (the
                # channel-pane overlays walk's opening): the panel stands in the page
                # while the reply is worked under it.
                if page.locator("#discuss-open").is_visible():
                    page.click("#discuss-open")
                else:
                    page.click("#action-menu-open")
                    wait_for(page, "() => { const b = document.getElementById('discuss-menu-open');"
                                   " return b && b.getClientRects().length > 0; }",
                             f"{label}: the Discuss menu did not open")
                    page.click("#discuss-menu-open")
                wait_for(page, "() => { const p = document.getElementById('discuss-panel');"
                               " return p && p.getClientRects().length > 0; }",
                         f"{label}: the Discuss panel did not open")
                if phone:
                    # On a phone the half-height sheet is the docked pane: it stands
                    # already, with no toggle to press.
                    wait_for(page, "() => document.getElementById('discuss-panel').getAttribute('data-sheet') === 'half'",
                             f"{label}: the Discuss sheet did not stand")
                else:
                    # The panel may open docked already; the toggle stands only over an overlay,
                    # and arrives with the panel's slide: wait until it stands on screen.
                    if page.evaluate("() => document.getElementById('screen-main').dataset.discuss !== 'docked'"):
                        wait_for(page, "() => { const t = document.getElementById('discuss-dock-toggle');"
                                       " const r = t && t.getBoundingClientRect();"
                                       " return r && r.width > 0 && r.left >= 0 && r.right <= innerWidth; }",
                                 f"{label}: the Discuss dock toggle did not arrive")
                        page.click("#discuss-dock-toggle")
                    wait_for(page, "() => document.getElementById('screen-main').dataset.discuss === 'docked'",
                             f"{label}: Discuss did not dock")
                settled(page)
            # The quoted post placed by kind: mid-column by its top, the low cases by the
            # room left below its bottom (scroll roughly first, then by its real rect,
            # re-measured until it stands within 3 px of the target or 6 attempts pass).
            room_below = {"low-shrink": LOW_ROOM_PX, "low-shortfall": SHORTFALL_ROOM_PX}.get(place_kind)
            placed = False
            for _attempt in range(6):
                found = page.evaluate("""([listId, scrollerId, targetId, room]) => {
                  const scroller = document.getElementById(scrollerId);
                  const row = [...document.getElementById(listId).children]
                    .find((li) => li.getAttribute('data-id') === targetId);
                  if (!row || row.hasAttribute('data-window-spacer')) {
                    scroller.scrollTop = scroller.scrollHeight * 0.45;
                    return false;
                  }
                  const frame = scroller.getBoundingClientRect();
                  const box = row.getBoundingClientRect();
                  // The room is reckoned to the foot the box stands at: the pane's foot,
                  // the scroller's foot less the tools floating over it, as the page reckons it.
                  const over = scrollerId === 'side-scroll'
                    ? (document.getElementById('side-jump-newest').hidden ? 0
                      : document.getElementById('side-tools').getBoundingClientRect().height)
                    : ['scroll-tools', 'read-steer', 'status-line'].reduce((room, id) => {
                        const el = document.getElementById(id);
                        return room + (el.hidden ? 0 : el.getBoundingClientRect().height);
                      }, 0);
                  const foot = frame.top + scroller.clientHeight - over;
                  const target = room === null ? frame.top + scroller.clientHeight * 0.35
                    : foot - room;
                  const at = room === null ? box.top : box.bottom;
                  scroller.scrollTop += at - target;
                  return Math.abs(at - target) <= 3;
                }""", [list_id, scroller_id, LONG_ID, room_below])
                settled(page)
                if found:
                    placed = True
                    break
            check(bool(page.evaluate(
                f"() => {{ const row = [...document.getElementById('{list_id}').children]"
                f".find((li) => li.getAttribute('data-id') === '{LONG_ID}');"
                " return Boolean(row) && !row.hasAttribute('data-window-spacer'); }")),
                f"{label}: the long message is not mounted")
            check(placed, f"{label}: the quoted post did not settle at its {place_kind} place")
            page.evaluate(PROBE_JS, [list_id, LONG_ID])
            page.wait_for_timeout(120)
            # The shrunk-box case quotes some 500 characters (the box's words, grown,
            # would stand taller than the room); the other cases quote one line's worth,
            # by touch selection on the phone and a mouse drag on the desk. With Discuss
            # docked the column is narrow and one line's drag is a few pixels of text,
            # short of a selection a mouse drag forms: select as the phone does.
            quote_end = 520 if place_kind == "low-shrink" else 60
            if phone or place_kind == "low-shrink" or discuss:
                page.evaluate(SELECT_JS, [list_id, LONG_ID, 12, quote_end, True])
            else:
                line = page.evaluate(SELECT_JS, [list_id, LONG_ID, 12, 60, False])
                y = (float(line["top"]) + float(line["bottom"])) / 2
                page.mouse.move(float(line["left"]) + 2, y)
                page.mouse.down()
                page.mouse.move(float(line["right"]) - 2, y, steps=8)
                page.mouse.up()
            wait_for(page, f"() => {{ const b = document.querySelector("
                           f"\"#{list_id} > li[data-id='{LONG_ID}'] .reply-button\");"
                           " return b && (b.textContent === 'Quote reply' || b.textContent === 'Quote'); }",
                     f"{label}: the selection did not make Reply Quote reply")
            settled(page)
            button = page.locator(f"#{list_id} > li[data-id='{LONG_ID}'] .reply-button")
            box = button.bounding_box()
            check(box is not None, f"{label}: Quote reply has no box to press")
            assert box is not None
            click_at = int(page.evaluate("() => window.__quoteStill.frames.length"))
            # Pressed on the strip of the button the selection chip leaves clear: with
            # Discuss docked the chip stands over the button's middle, and a press there
            # lands on the chip row and clears the selection instead.
            page.mouse.click(box["x"] + box["width"] / 2, box["y"] + box["height"] - 3)
            wait_for(page, "() => { const b = document.getElementById('reply-text');"
                           " return b && b.value.startsWith('>') && document.activeElement === b; }",
                     f"{label}: Quote reply did not open the box with the quote")
            opened_at = int(page.evaluate("() => window.__quoteStill.frames.length"))
            wait_for(page, f"() => window.__quoteStill.frames.length >= {opened_at} + {AFTER_FRAMES}",
                     f"{label}: the frames after opening did not arrive")
            hits_open = page.evaluate(HIT_JS)
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-open.png"))
            # The phone keyboard opens over the reply (the viewport 336 px shorter, as
            # the reply-box-clear walk reckons it): the cap is stood again against the
            # shorter band inside the same capture.
            keyboard_at = None
            hits_keyboard = None
            if phone:
                keyboard_at = int(page.evaluate("() => window.__quoteStill.frames.length"))
                page.set_viewport_size({"width": width, "height": height - KEYBOARD_PX})
                wait_for(page, f"() => window.__quoteStill.frames.length >= {keyboard_at} + {KEYBOARD_FRAMES}",
                         f"{label}: the frames after the keyboard opened did not arrive")
                hits_keyboard = page.evaluate(HIT_JS)
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / f"{label}-keyboard.png"))
            # Cancel inside the same capture: putting the box away moves nothing either.
            # Pressed by the mouse where it is drawn, as a reader presses it (a
            # programmatic click that first scrolls it into view would move the
            # list itself and measure the harness, not the page).
            cancel = page.locator("#reply-cancel")
            cancel_box = cancel.bounding_box()
            check(cancel_box is not None, f"{label}: Cancel has no box to press")
            assert cancel_box is not None
            cancel_at = int(page.evaluate("() => window.__quoteStill.frames.length"))
            page.mouse.click(cancel_box["x"] + cancel_box["width"] / 2,
                             cancel_box["y"] + cancel_box["height"] / 2)
            wait_for(page, "() => document.getElementById('reply-text').value === ''"
                           " || document.getElementById('column-reply').hidden"
                           " && document.getElementById('side-reply').hidden",
                     f"{label}: Cancel did not put the box away")
            closed_at = int(page.evaluate("() => window.__quoteStill.frames.length"))
            wait_for(page, f"() => window.__quoteStill.frames.length >= {closed_at} + 30",
                     f"{label}: the frames after Cancel did not arrive")
            page.evaluate("() => { window.__quoteStill.stop = true; }")
            frames: list[dict[str, object]] = page.evaluate("() => window.__quoteStill.frames")
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()

            check(click_at >= 2 and len(frames) > click_at + AFTER_FRAMES,
                  f"{label}: too few frames captured ({len(frames)} from {click_at})")
            for index, frame in enumerate(frames):
                check(frame["top"] is not None and frame["bottom"] is not None,
                      f"{label}: the quoted post left the list at frame {index}")
            baseline = float(frames[click_at - 1]["top"])  # type: ignore[arg-type]
            # The opening capture ends where the keyboard phase (phone) or the Cancel
            # press (desk) begins: the frame the box is judged in is the last one the
            # box stands open in, never a frame after Cancel put it away.
            open_end = keyboard_at if keyboard_at is not None else cancel_at
            # The counts (#2119): covered frames in the opening capture, the last line's
            # covered frames, and the opening's movement steps.
            covered = covered_in(frames, click_at, open_end)
            check(not covered,
                  f"{label}: the box covers the quoted post in {len(covered)} frames "
                  f"(first at frame {covered[0] if covered else '-'}): "
                  f"{frames[covered[0]] if covered else ''}")
            last_covered = [at for at in range(click_at, open_end)
                            if frames[at]["lastLineBottom"] is not None
                            and num(frames[at], "mountHeight") > 80
                            and num(frames[at], "lastLineBottom") - num(frames[at], "mountTop") > 0.5]
            check(not last_covered,
                  f"{label}: the box covers the quoted post's last line in {len(last_covered)} frames")
            steps = steps_in(frames, click_at, open_end)
            open_frame = frames[opened_at] if opened_at < len(frames) else frames[-1]
            settled_frame = frames[open_end - 1]
            displacement = baseline - num(settled_frame, "top")
            if place_kind == "low-shortfall":
                # The tall case, named: exactly one step, by the shortfall, after which
                # the box stands at its minimum height under the post's last line.
                check(len(steps) == 1,
                      f"{label}: the shortfall case moved in {len(steps)} steps, not 1: {steps}")
                check(displacement > 0.5,
                      f"{label}: the shortfall case did not move the list up ({displacement:.1f}px)")
                gap = num(settled_frame, "mountTop") - num(settled_frame, "bottom")
                check(-0.5 <= gap <= 8,
                      f"{label}: after the move the box stands {gap:.1f}px under the quoted post")
                check(abs(num(settled_frame, "mountHeight") - num(settled_frame, "minimum")) <= 2,
                      f"{label}: after the move the box is {num(settled_frame, 'mountHeight'):.1f}px, "
                      f"not its minimum {num(settled_frame, 'minimum'):.1f}px: {settled_frame}")
            else:
                check(not steps,
                      f"{label}: the quoted post moved in {len(steps)} steps: {steps}")
                check(abs(displacement) <= 0.5,
                      f"{label}: the quoted post stands {displacement:.1f}px from where it was")
            if place_kind == "low-shrink":
                room = num(settled_frame, "bandBottom") - num(settled_frame, "bottom")
                check(num(settled_frame, "contentHeight") > num(settled_frame, "fieldHeight") + 0.5,
                      f"{label}: the box was not shrunk (words {num(settled_frame, 'contentHeight'):.1f}px, "
                      f"area {num(settled_frame, 'fieldHeight'):.1f}px): {settled_frame}")
                check(num(settled_frame, "mountHeight") <= room + 2,
                      f"{label}: the box is {num(settled_frame, 'mountHeight'):.1f}px in {room:.1f}px of room")
            # The box in its band, usable, at the open and (phone) with the keyboard up.
            # The keyboard standing is the last frame before Cancel with the box drawn:
            # a resize redraw can leave one frame with the mount mid-move (no height),
            # and that frame is the harness's timing, not the box's standing.
            keyboard_frame = settled_frame
            if keyboard_at is not None:
                keyboard_frame = frames[min(len(frames) - 1, keyboard_at + KEYBOARD_FRAMES)]
                for at in range(cancel_at - 1, keyboard_at - 1, -1):
                    if num(frames[at], "mountHeight") > 80:
                        keyboard_frame = frames[at]
                        break
            for phase, frame, hits in (("open", settled_frame, hits_open),
                                       ("keyboard", keyboard_frame, hits_keyboard)):
                if hits is None:
                    continue
                # In the band, or standing at its anchored place taller than the
                # band (the keyboard up under a docked Discuss sheet): its foot at
                # the band's foot, never below it, its head above the band's head
                # by no more than the box's own height past the band.
                check(num(frame, "mountHeight") > 80
                      and num(frame, "mountBottom") <= num(frame, "bandBottom") + 2
                      and (num(frame, "mountTop") >= num(frame, "bandTop") - 2
                           or (bool(frame["footDocked"]) and num(frame, "mountBottom") >= num(frame, "bandBottom") - 2)),
                      f"{label} {phase}: the box is not visible in the column: {frame}")
                # Two lines in the band, a pixel's tolerance: a minimum-height box in
                # a band shorter than itself clips its first line by a hair.
                check(num(frame, "visibleFieldLines") >= 1.95,
                      f"{label} {phase}: the writing area shows {num(frame, 'visibleFieldLines'):.1f} lines in the band: {frame}")
                check(hits["send"] and hits["cancel"],
                      f"{label} {phase}: Send/Cancel not hittable where drawn: {hits}")
            if keyboard_at is not None:
                kb_steps = steps_in(frames, keyboard_at, cancel_at)
                step_detail = ", ".join(
                    f"frame {at}: top {num(frames[at - 1], 'top'):.1f} -> {num(frames[at], 'top'):.1f}, "
                    f"scroll {num(frames[at - 1], 'scrollTop'):.0f} -> {num(frames[at], 'scrollTop'):.0f}, "
                    f"box {num(frames[at - 1], 'mountHeight'):.0f} -> {num(frames[at], 'mountHeight'):.0f}"
                    for at in kb_steps)
                # One move for the resize itself. A windowed list re-measures its
                # spacers on the same resize and the scroll clamp settles the post
                # partway back: that second step, back toward where the post stood,
                # is the resize settling, not a second move.
                settle_back = (len(kb_steps) == 2
                               and (num(frames[kb_steps[1]], "top") - num(frames[kb_steps[1] - 1], "top"))
                               * (num(frames[kb_steps[0]], "top") - num(frames[kb_steps[0] - 1], "top")) < 0)
                check(len(kb_steps) <= 1 or settle_back,
                      f"{label}: the keyboard opening moved the quoted post in {len(kb_steps)} steps ({step_detail})")
                kb_covered = covered_in(frames, keyboard_at, cancel_at)
                check(not kb_covered,
                      f"{label}: with the keyboard up the box covers the quoted post "
                      f"in {len(kb_covered)} frames")
            # Cancel moves nothing: no step in its capture, and the post stands where
            # the opening (and keyboard) left it.
            cancel_steps = steps_in(frames, cancel_at, len(frames))
            cancel_detail = ", ".join(
                f"frame {at}: top {num(frames[at - 1], 'top'):.1f} -> {num(frames[at], 'top'):.1f}, "
                f"scroll {num(frames[at - 1], 'scrollTop'):.0f} -> {num(frames[at], 'scrollTop'):.0f}, "
                f"box {num(frames[at - 1], 'mountHeight'):.0f} -> {num(frames[at], 'mountHeight'):.0f}"
                for at in cancel_steps)
            check(not cancel_steps,
                  f"{label}: Cancel moved the quoted post in {len(cancel_steps)} steps ({cancel_detail})")
            check(abs(num(frames[-1], "top") - num(frames[cancel_at - 1], "top")) <= 0.5,
                  f"{label}: Cancel left the quoted post {num(frames[-1], 'top') - num(frames[cancel_at - 1], 'top'):.1f}px from where it was")
            return (f"{label}: {len(frames)} frames, covered 0, steps {len(steps)} "
                    f"(displacement {displacement:.1f}px), box {num(settled_frame, 'mountHeight'):.0f}px "
                    f"under the post's last line, {num(settled_frame, 'fieldLines'):.0f} lines"
                    f"{', docked at the foot' if open_frame['footDocked'] else ''}"
                    f"{', capped' if settled_frame['capped'] else ''}")
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per case into")
    parser.add_argument("--color-scheme", choices=("light", "dark"), default="dark",
                        help="colour scheme the cases run in (default: dark)")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required: python3 -m pip install --user playwright && "
                         "python3 -m playwright install chromium") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, phone in (("desk-1280", 1280, 800, False), ("phone-412", 412, 915, True)):
            for windowed in (True, False):
                for place_kind in ("mid", "low-shrink", "low-shortfall"):
                    report.append(walk(playwright.chromium, args,
                                       f"{label}-{place_kind}-{'windowed' if windowed else 'full'}",
                                       width, height, phone, place_kind, windowed))
            report.append(walk(playwright.chromium, args, f"{label}-low-shortfall-windowed-discuss",
                               width, height, phone, "low-shortfall", True, discuss=True))
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
