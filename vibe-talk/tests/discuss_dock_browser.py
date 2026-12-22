#!/usr/bin/env python3
"""Discuss docked on a phone (`#1526 discuss-docked-pane-mobile`).

The half-height Discuss sheet used to overlay the message list: the list
kept its full height underneath, so a citation jump centred its row in a
scrollport whose lower half lay behind the sheet and the row landed hidden
at the sheet's top edge (owner UI request 055). Docked, the sheet takes a
grid row under the list and #scroll-area ends at its top edge.

The walk, at a 390x844 phone and a 1280x800 desk against the real server
(fake chat upstream, contract-shaped catchup answer at the network edge):
seed a long channel, open Discuss at half height, and on the phone assert
the scroller's bottom is the panel's top, the list scrolls to its last row
inside the visible upper area, a citation tap on the oldest message lands
that row fully inside the visible list area with the panel still open, the
full-height sheet and the closed state still work, and the scroller takes
its full height back on close. On the desk the overlay is unchanged: the
scroller does not move. Condition waits only — no fixed sleeps.

`#1556 discuss-drag-grip-mark`: the walk also asserts the grip mark shows
on the draggable half-height bar at 390px (and still clears the title and
buttons at 320px), that a drag starting on the grip resizes the pane, and
that no grip shows on the full-height sheet or the desk overlay.

`#1584 discuss-grip-left`: the grip stands at the left end of the bar —
its left edge on the bar's content padding, clear of and left of the
title, vertically centred in the bar — at 390px and at 320px.

`#1586 discuss-full-drops-to-half-on-link`: from the full-height sheet
(phone) and from maximized (desk), a citation tap drops Discuss back to
partial at the kept height/mode with the target row landed in the
visible list, and the maximize button stands it full again.
"""

import json
import socket
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path

from playwright.sync_api import Page, Route, sync_playwright
import browser_waits

ROOT = Path(__file__).resolve().parent.parent
CHANNEL = "100000000000000001"
READ_TOKEN = "discuss-dock-check-read-token-not-a-real-credential"
WRITE_TOKEN = "discuss-dock-check-write-token-not-a-real-credential"
SEEDED = 40


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


def call(base: str, method: str, path: str, token: str,
         body: dict[str, object] | None = None) -> dict[str, object]:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method)
    req.add_header("Authorization", f"Bearer {token}")
    if data:
        req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=15) as res:
        parsed: object = json.loads(res.read() or b"null")
    assert isinstance(parsed, dict)
    return parsed


def install_routes(page: Page, base: str, target: dict[str, str]) -> None:
    """The catchup contract at the network edge; `target` names the oldest
    seeded message once the list has drawn it."""

    def answer() -> dict[str, object]:
        cited = target.get("id", "")
        return {
            "thread_id": None,
            "view": "flat",
            "window": {"count": SEEDED, "unread_count": 2, "read_count": SEEDED - 2,
                       "from_id": cited, "through_id": cited,
                       "truncated": False, "noise_hidden": 0},
            "unread_ids": [cited],
            "markable_ids": [cited],
            "cited_ids": [cited],
            "footer_links": [{"id": cited, "label": "07:10 · First", "thread_id": None}],
            "text": "## Dock check\nThe first message is cited.",
            "text_html": "<h2>Dock check</h2><ul><li>The first message is cited "
                         f"<a href=\"?c={CHANNEL}&v=all&m=discord:{CHANNEL}:{cited}\">"
                         "(07:10 ↩)</a></li></ul>",
            "fresh_ids": [],
            "backend": "fake",
            "model": "fake-model",
            "stamp": {"context_ms": 10, "model_ms": 10, "first_token_ms": None,
                      "total_ms": 20, "input_tokens": None, "output_tokens": None,
                      "input_chars": 100, "output_chars": 10},
            "turns": [],
        }

    def catchup(route: Route) -> None:
        route.fulfill(status=200, content_type="application/json",
                      body=json.dumps(answer()))

    def preview(route: Route) -> None:
        route.fulfill(status=200, content_type="application/json", body=json.dumps({
            "channel": {"id": CHANNEL, "label": "lead team"},
            "thread_id": None, "view": "flat",
            "window": {"count": SEEDED, "unread_count": 1, "read_count": SEEDED - 1,
                       "from_id": target.get("id", ""), "through_id": target.get("id", ""),
                       "truncated": False, "noise_hidden": 0},
            "unread": [{"id": target.get("id", ""), "at_ms": 1760000000000,
                        "label": "07:10 · First"}],
        }))

    def saved_record(route: Route) -> None:
        route.fulfill(status=200, content_type="application/json", body=json.dumps({
            "exists": False, "thread_id": None, "current_summary": None,
            "timeline": [], "staleness": None,
        }))

    def client_config(route: Route) -> None:
        body = call(base, "GET", "/api/v1/client-config", WRITE_TOKEN)
        body["discuss_available"] = True
        route.fulfill(status=200, content_type="application/json",
                      body=json.dumps(body))

    page.route("**/api/v1/client-config", client_config)
    page.route(f"**/api/v1/channels/{CHANNEL}/catchup/preview*", preview)
    page.route(f"**/api/v1/channels/{CHANNEL}/catchup/record*", saved_record)
    page.route(f"**/api/v1/channels/{CHANNEL}/catchup", catchup)


def to_channel(page: Page) -> None:
    page.wait_for_selector("#view-switch", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    for _ in range(3):
        if not page.locator("#discord-channel").is_hidden():
            break
        browser_waits.cycle_view(page)
        try:
            page.wait_for_selector("#discord-channel", state="visible", timeout=5_000)
            break
        except Exception:
            continue
    page.wait_for_selector("#discord-channel", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)


def open_discuss(page: Page) -> None:
    if page.locator("#discuss-open").is_visible():
        page.click("#discuss-open")
    else:
        page.click("#action-menu-open")
        page.wait_for_selector("#discuss-menu-open", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
        page.click("#discuss-menu-open")
    page.wait_for_selector("#discuss-panel", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)


def seeded_id(base: str, label: str) -> str:
    """The id of the seeded message whose text is `label`, from the API."""
    body = call(base, "GET", f"/api/v1/channels/{CHANNEL}/messages?limit=100",
                READ_TOKEN)
    found: list[str] = []

    def visit(node: object) -> None:
        if isinstance(node, dict):
            texts = [v for v in node.values() if isinstance(v, str)]
            if any(label in t for t in texts) and isinstance(node.get("id"), str):
                found.append(str(node["id"]))
            for v in node.values():
                visit(v)
        elif isinstance(node, list):
            for v in node:
                visit(v)

    visit(body)
    check(bool(found), f"the seeded message {label!r} is not in the channel")
    return found[0]


def start(page: Page, base: str, target: dict[str, str]) -> None:
    install_routes(page, base, target)
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.goto(base + "/", wait_until="load")
    # `#1781`: a token-seeded first run meets the Welcome; dismiss it onto the Channel.
    browser_waits.enter_main(page, browser_waits.SetupWatch(page))
    to_channel(page)
    page.wait_for_function(
        "() => document.querySelectorAll('#scroll-area [data-ids]').length >= 20",
        timeout=browser_waits.HANG_BACKSTOP_MS)


def walk_phone(page: Page, base: str, width: int, height: int) -> None:
    target: dict[str, str] = {"id": seeded_id(base, "Dock check message 05.")}
    start(page, base, target)
    before = page.evaluate(
        "() => document.getElementById('scroll-area').getBoundingClientRect().height")
    open_discuss(page)
    page.wait_for_function(
        "() => document.getElementById('discuss-summarize').textContent === 'Summarize'",
        timeout=browser_waits.HANG_BACKSTOP_MS)

    # Docked: the panel is in the layout, and the scroller ends at its top.
    geo = page.evaluate("""() => {
      const area = document.getElementById('scroll-area').getBoundingClientRect();
      const panel = document.getElementById('discuss-panel');
      const box = panel.getBoundingClientRect();
      return {areaBottom: area.bottom, areaHeight: area.height, panelTop: box.top,
              panelHeight: box.height, position: getComputedStyle(panel).position};
    }""")
    check(geo["position"] == "relative",
          f"the half-height phone panel is not docked in the layout: {geo}")
    check(abs(geo["areaBottom"] - geo["panelTop"]) <= 2,
          f"the scroller does not end at the panel's top edge: {geo}")
    check(height * 0.4 <= geo["panelHeight"] <= height * 0.6,
          f"the docked panel is not at half height: {geo} in {width}x{height}")
    check(geo["areaHeight"] < before,
          f"opening Discuss did not give the list its own upper area: {before} -> {geo}")

    # `#1556 discuss-drag-grip-mark`: the grip shows where the bar drags and
    # crowds neither the title nor the buttons. `#1584 discuss-grip-left`:
    # it stands at the bar's left end, on the content padding, left of the
    # title, vertically centred in the bar.
    grip = page.evaluate("""() => {
      const g = document.querySelector('.discuss-grip');
      const head = document.getElementById('discuss-head');
      const t = document.querySelector('.discuss-title').getBoundingClientRect();
      const a = document.getElementById('discuss-actions').getBoundingClientRect();
      const r = g.getBoundingClientRect();
      const hb = head.getBoundingClientRect();
      const padLeft = parseFloat(getComputedStyle(head).paddingLeft);
      const over = (b) => Math.max(0, Math.min(r.right, b.right) - Math.max(r.left, b.left)) *
        Math.max(0, Math.min(r.bottom, b.bottom) - Math.max(r.top, b.top));
      return {display: getComputedStyle(g).display, w: r.width, h: r.height,
              overTitle: over(t), overActions: over(a),
              leftGap: r.left - (hb.left + padLeft),
              titleGap: t.left - r.right,
              centreOff: Math.abs((r.top + r.bottom) / 2 - (hb.top + hb.bottom) / 2)};
    }""")
    check(grip["display"] != "none" and grip["w"] >= 18 and grip["h"] > 0,
          f"the grip is not visible on the draggable docked bar: {grip}")
    check(grip["overTitle"] == 0 and grip["overActions"] == 0,
          f"the grip overlaps the title or the buttons: {grip}")
    check(abs(grip["leftGap"]) <= 2 and grip["titleGap"] >= 4,
          f"the grip is not at the bar's left end, clear of the title: {grip}")
    check(grip["centreOff"] <= 2,
          f"the grip is not vertically centred in the bar: {grip}")

    # `#1552`: drag the "Discuss agent" title bar up: the pane grows, the
    # list shrinks, the choice is kept on the device, and a tap on a bar
    # button is not a drag (the full toggle below still works).
    title = page.locator(".discuss-title").bounding_box()
    if title is None:
        raise AssertionError("the Discuss title bar has no box to drag")
    cx, cy = title["x"] + title["width"] / 2, title["y"] + title["height"] / 2
    page.mouse.move(cx, cy)
    page.mouse.down()
    page.mouse.move(cx, cy - 70, steps=12)
    page.mouse.up()
    page.wait_for_function(
        "() => document.getElementById('discuss-panel')"
        ".getBoundingClientRect().height >= innerHeight * 0.55",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    dragged = page.evaluate("""() => ({
      now: document.getElementById('discuss-head').getAttribute('aria-valuenow'),
      kept: localStorage.getItem('vibe-talk.voice.discuss-docked-height'),
      areaBottom: document.getElementById('scroll-area').getBoundingClientRect().bottom,
      panelTop: document.getElementById('discuss-panel').getBoundingClientRect().top,
    })""")
    check(dragged["now"] is not None and int(dragged["now"]) >= 56,
          f"the title-bar drag did not resize the docked pane: {dragged}")
    check(dragged["kept"] == dragged["now"],
          f"the dragged height was not kept per device: {dragged}")
    check(abs(dragged["areaBottom"] - dragged["panelTop"]) <= 2,
          f"the scroller no longer ends at the dragged pane's top: {dragged}")
    # `#1556`: a drag that starts on the grip itself resizes too — the grip
    # is part of the bar's drag target, not a separate tiny hit area.
    grip_box = page.locator(".discuss-grip").bounding_box()
    if grip_box is None:
        raise AssertionError("the grip has no box to drag")
    gx, gy = grip_box["x"] + grip_box["width"] / 2, grip_box["y"] + grip_box["height"] / 2
    grip_before = page.evaluate(
        "() => Number(document.getElementById('discuss-head')"
        ".getAttribute('aria-valuenow'))")
    page.mouse.move(gx, gy)
    page.mouse.down()
    page.mouse.move(gx, gy + 50, steps=10)
    page.mouse.up()
    page.wait_for_function(
        f"() => Number(document.getElementById('discuss-head')"
        f".getAttribute('aria-valuenow')) <= {grip_before} - 4",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    # Keyboard: the focused bar resizes with the arrows.
    page.locator("#discuss-head").focus()
    page.keyboard.press("ArrowDown")
    page.wait_for_function(
        "() => Number(document.getElementById('discuss-head')"
        ".getAttribute('aria-valuenow')) < 56 + 3",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    # Close/reopen keeps the dragged height.
    kept_now = page.evaluate(
        "() => document.getElementById('discuss-head').getAttribute('aria-valuenow')")
    page.click("#discuss-close")
    page.wait_for_selector("#discuss-panel", state="hidden", timeout=browser_waits.HANG_BACKSTOP_MS)
    open_discuss(page)
    page.wait_for_function(
        f"() => document.getElementById('discuss-head')"
        f".getAttribute('aria-valuenow') === '{kept_now}'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    # `#1556` at 320px: the grip still shows and still clears the ends.
    page.set_viewport_size({"width": 320, "height": 700})
    page.wait_for_function(
        "() => getComputedStyle(document.querySelector('.discuss-grip'))"
        ".display !== 'none'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    grip320 = page.evaluate("""() => {
      const g = document.querySelector('.discuss-grip').getBoundingClientRect();
      const t = document.querySelector('.discuss-title').getBoundingClientRect();
      const a = document.getElementById('discuss-actions').getBoundingClientRect();
      const head = document.getElementById('discuss-head');
      const hb = head.getBoundingClientRect();
      const padLeft = parseFloat(getComputedStyle(head).paddingLeft);
      const over = (b) => Math.max(0, Math.min(g.right, b.right) - Math.max(g.left, b.left)) *
        Math.max(0, Math.min(g.bottom, b.bottom) - Math.max(g.top, b.top));
      return {w: g.width, overTitle: over(t), overActions: over(a),
              leftGap: g.left - (hb.left + padLeft),
              titleGap: t.left - g.right,
              centreOff: Math.abs((g.top + g.bottom) / 2 - (hb.top + hb.bottom) / 2)};
    }""")
    check(grip320["w"] >= 18 and grip320["overTitle"] == 0
          and grip320["overActions"] == 0,
          f"the grip crowds the bar at 320px: {grip320}")
    check(abs(grip320["leftGap"]) <= 2 and grip320["titleGap"] >= 4
          and grip320["centreOff"] <= 2,
          f"the grip is not at the left end, centred, at 320px: {grip320}")
    page.set_viewport_size({"width": width, "height": height})
    import os
    if os.environ.get("DISCUSS_SHOT_DIR"):
        page.screenshot(path=f"{os.environ['DISCUSS_SHOT_DIR']}/discuss-drag-phone.png")

    page.click("#discuss-summarize")
    page.wait_for_selector("#discuss-answer a", state="attached", timeout=browser_waits.HANG_BACKSTOP_MS)
    # `#1960`: one toggle in the Current summary header; Expand.
    page.locator("#discuss-current-head .discuss-toggle").click()
    page.wait_for_function(
        "() => [...document.querySelectorAll('#discuss-answer details')]"
        ".every((d) => d.open)",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_selector("#discuss-answer a", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)

    # (b, at the dragged height) A citation tap far up lands its row fully
    # in the visible list area above the taller pane.
    page.click("#discuss-answer a")
    page.wait_for_function("""() => {
      const area = document.getElementById('scroll-area');
      const row = area.querySelector('[data-linked]');
      if (!row) return false;
      const r = row.getBoundingClientRect();
      const box = area.getBoundingClientRect();
      return r.top >= box.top - 1.5 && r.bottom <= box.bottom + 1.5
        && r.height > 0;
    }""", timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_selector("#discuss-panel", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)

    # A double-click on the bar restores half height for the checks below.
    page.dblclick(".discuss-title")
    page.wait_for_function(
        "() => document.getElementById('discuss-head')"
        ".getAttribute('aria-valuenow') === '50'",
        timeout=browser_waits.HANG_BACKSTOP_MS)

    # (a) The list scrolls to its true bottom inside the visible upper area:
    # at the end the list's foot (the channel composer) ends above the panel
    # with its Send fully in the upper area, and the last message row can be
    # stood fully there too — neither is under the panel.
    #
    # The whole composer need not fit at once. A summaries-health notice, or
    # the marker its dismissal leaves, takes an in-flow row above the list,
    # so at half height the composer can stand taller than the room left;
    # asking for its top as well made this wait unsatisfiable however far
    # the list scrolled. The reachable foot and a wholly visible Send are
    # the contract here.
    #
    # Go there as the reader does, with End on the focused list, rather than
    # one programmatic scrollTop write. The citation above armed the scroll
    # owner's stay-put hold, and the owner can put a bare write back while
    # it yields to a reader's own key; a passive wait after that one write
    # then has nothing left to change. Focus first, since End on the Discuss
    # title bar the double-click left focused would resize the pane instead.
    page.locator("#scroll-area").focus()
    page.keyboard.press("End")
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while True:
        foot_geo = page.evaluate("""() => {
          const area = document.getElementById('scroll-area');
          const box = area.getBoundingClientRect();
          const foot = document.getElementById('channel-composer')
            .getBoundingClientRect();
          const send = document.getElementById('channel-send')
            .getBoundingClientRect();
          const panel = document.getElementById('discuss-panel')
            .getBoundingClientRect();
          return {scrollTop: area.scrollTop, clientHeight: area.clientHeight,
                  scrollHeight: area.scrollHeight,
                  areaTop: box.top, areaBottom: box.bottom,
                  footTop: foot.top, footBottom: foot.bottom,
                  footHeight: foot.height,
                  sendTop: send.top, sendBottom: send.bottom,
                  sendHeight: send.height, panelTop: panel.top};
        }""")
        if (foot_geo["scrollHeight"] - foot_geo["scrollTop"]
                - foot_geo["clientHeight"] <= 2
                and abs(foot_geo["areaBottom"] - foot_geo["panelTop"]) <= 2
                and foot_geo["footBottom"] <= foot_geo["areaBottom"] + 1.5
                and foot_geo["footBottom"] > foot_geo["areaTop"]
                and foot_geo["sendHeight"] > 0
                and foot_geo["sendTop"] >= foot_geo["areaTop"] - 1.5
                and foot_geo["sendBottom"] <= foot_geo["areaBottom"] + 1.5):
            break
        if time.monotonic() >= deadline:
            raise AssertionError(
                "the list never stood at its true bottom above the docked "
                f"panel with Send wholly visible: {foot_geo}")
        page.wait_for_timeout(50)
    page.wait_for_function("""() => {
      const area = document.getElementById('scroll-area');
      const rows = [...area.querySelectorAll('[data-ids]')]
        .filter((r) => !r.hidden && r.offsetParent !== null);
      const last = rows.reduce((a, b) => (a.offsetTop > b.offsetTop ? a : b));
      last.scrollIntoView({block: 'end'});
      const r = last.getBoundingClientRect();
      const box = area.getBoundingClientRect();
      return r.top >= box.top - 1.5 && r.bottom <= box.bottom + 1.5 && r.height > 0;
    }""", timeout=browser_waits.HANG_BACKSTOP_MS)

    # Full height still covers; back to half docks again; close frees the list.
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('discuss-panel')"
        ".getBoundingClientRect().height >= innerHeight * 0.75",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    # `#1556`: no grip where the bar does not drag (the full-height sheet).
    page.wait_for_function(
        "() => getComputedStyle(document.querySelector('.discuss-grip'))"
        ".display === 'none'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('discuss-panel')"
        ".getBoundingClientRect().height <= innerHeight * 0.6",
        timeout=browser_waits.HANG_BACKSTOP_MS)

    # `#1586 discuss-full-drops-to-half-on-link`: from full screen, a
    # citation tap drops Discuss back to half at the kept height (50 after
    # the double-click above) so the row lands in the visible list, and
    # the maximize button stands it full again.
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('discuss-panel')"
        ".dataset.sheet === 'full'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-answer a")
    page.wait_for_function("""() => {
      const panel = document.getElementById('discuss-panel');
      if (panel.dataset.sheet !== 'half') return false;
      const area = document.getElementById('scroll-area');
      const row = area.querySelector('[data-linked]');
      if (!row) return false;
      const r = row.getBoundingClientRect();
      const box = area.getBoundingClientRect();
      return r.top >= box.top - 1.5 && r.bottom <= box.bottom + 1.5
        && r.height > 0;
    }""", timeout=browser_waits.HANG_BACKSTOP_MS)
    kept_after_drop = page.evaluate("""() => ({
      now: document.getElementById('discuss-head').getAttribute('aria-valuenow'),
      kept: localStorage.getItem('vibe-talk.voice.discuss-docked-height'),
    })""")
    check(kept_after_drop == {"now": "50", "kept": "50"},
          f"the drop did not stand at the kept height: {kept_after_drop}")
    import os
    if os.environ.get("DISCUSS_SHOT_DIR"):
        page.screenshot(path=f"{os.environ['DISCUSS_SHOT_DIR']}/discuss-drop-phone.png")
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('discuss-panel')"
        ".getBoundingClientRect().height >= innerHeight * 0.75",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('discuss-panel')"
        ".getBoundingClientRect().height <= innerHeight * 0.6",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-close")
    page.wait_for_selector("#discuss-panel", state="hidden", timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_function(
        f"() => Math.abs(document.getElementById('scroll-area')"
        f".getBoundingClientRect().height - {before}) <= 2",
        timeout=browser_waits.HANG_BACKSTOP_MS)


def walk_desk(page: Page, base: str, width: int, height: int) -> None:
    target: dict[str, str] = {"id": seeded_id(base, "Dock check message 05.")}
    start(page, base, target)
    before = page.evaluate("""() => {
      const r = document.getElementById('scroll-area').getBoundingClientRect();
      return {top: r.top, height: r.height};
    }""")
    open_discuss(page)
    page.wait_for_function(
        "() => document.getElementById('discuss-summarize').textContent === 'Summarize'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    after = page.evaluate("""() => {
      const r = document.getElementById('scroll-area').getBoundingClientRect();
      const panel = document.getElementById('discuss-panel');
      return {top: r.top, height: r.height, position: getComputedStyle(panel).position};
    }""")
    check(after == {**before, "position": "absolute"},
          f"the desk overlay changed: {before} -> {after}")
    # `#1556`: no grip on the desk overlay, where the bar never resizes.
    grip_desk = page.evaluate(
        "() => getComputedStyle(document.querySelector('.discuss-grip')).display")
    check(grip_desk == "none", f"the grip shows on the desk overlay: {grip_desk}")
    page.click("#discuss-summarize")
    page.wait_for_selector("#discuss-answer a", state="attached", timeout=browser_waits.HANG_BACKSTOP_MS)
    # `#1960`: one toggle in the Current summary header; Expand.
    page.locator("#discuss-current-head .discuss-toggle").click()
    page.wait_for_function(
        "() => [...document.querySelectorAll('#discuss-answer details')]"
        ".every((d) => d.open)",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-answer a")
    page.wait_for_selector("#scroll-area [data-linked]", state="attached", timeout=browser_waits.HANG_BACKSTOP_MS)
    overlap = page.evaluate("""() => {
      const row = document.querySelector('#scroll-area [data-linked]')
        .getBoundingClientRect();
      const panel = document.getElementById('discuss-panel').getBoundingClientRect();
      const x = Math.max(0, Math.min(row.right, panel.right) - Math.max(row.left, panel.left));
      const y = Math.max(0, Math.min(row.bottom, panel.bottom) - Math.max(row.top, panel.top));
      return {row: {top: row.top, bottom: row.bottom},
              panel: {top: panel.top, bottom: panel.bottom}, overlapPx: x * y};
    }""")
    print(f"discuss dock desk note: jumped row vs overlay panel: {overlap}")
    import os
    if os.environ.get("DISCUSS_SHOT_DIR"):
        page.screenshot(path=f"{os.environ['DISCUSS_SHOT_DIR']}/discuss-drag-desktop.png")

    # `#1586` on the desk: maximized covers the list, so a citation tap
    # drops back to the mode it was maximized from (overlay here) with
    # the panel open and the row landed; full screen maximizes again.
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('screen-main')"
        ".getAttribute('data-discuss') === 'maximized'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-answer a")
    page.wait_for_function(
        "() => document.getElementById('screen-main')"
        ".getAttribute('data-discuss') === null"
        " && document.getElementById('discuss-panel')"
        ".getAttribute('data-mode') === 'overlay'"
        " && document.querySelector('#scroll-area [data-linked]') !== null",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_selector("#discuss-panel", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    if os.environ.get("DISCUSS_SHOT_DIR"):
        page.screenshot(path=f"{os.environ['DISCUSS_SHOT_DIR']}/discuss-drop-desktop.png")
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('screen-main')"
        ".getAttribute('data-discuss') === 'maximized'",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('screen-main')"
        ".getAttribute('data-discuss') === null",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#discuss-close")
    page.wait_for_selector("#discuss-panel", state="hidden", timeout=browser_waits.HANG_BACKSTOP_MS)


def main() -> int:
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="discuss-dock-check-") as tmp:
        work = Path(tmp)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "discuss-dock-check-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
        )
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT,
        )
        try:
            browser_waits.wait_for_server(server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            for n in range(1, SEEDED + 1):
                call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                     {"text": f"Dock check message {n:02d}."})

            with sync_playwright() as pw:
                browser = pw.chromium.launch()
                phone = browser.new_context(
                    viewport={"width": 390, "height": 844}, has_touch=True, is_mobile=True)
                browser_waits.hot_host_timeouts(phone)
                walk_phone(phone.new_page(), base, 390, 844)
                desk = browser.new_context(viewport={"width": 1280, "height": 800})
                browser_waits.hot_host_timeouts(desk)
                walk_desk(desk.new_page(), base, 1280, 800)
                browser.close()
            print("discuss dock browser: phone docked and desk overlay walks passed")
            return 0
        finally:
            server.terminate()


if __name__ == "__main__":
    raise SystemExit(main())
