#!/usr/bin/env python3
"""The reader bar belongs to the view on screen (`#3448 reader-bar-view-buttons`).

The owner found the open document's Mention and Discussion jumps beside
Pace in Channel and couldn't tell what either did there, because neither
belongs there. Against the real server (one channel of long messages and
one mentioned paste document), this walk opens the document and switches
to Channel, Voice and Transcripts and back at 375x667 (touch) and
1280x800, in light and dark, holding each view to its own buttons in both
directions. A jump that lands in Channel leaves Channel plain too.

Geometry is measured, never read off the stylesheet. Pace must be clearly
smaller than Read in the plain channel row, with a document open, and
with Stop shown while a read stands; every control keeps its word inside
its own box, whole in the viewport, overlapping nothing beside it. The
hamburger must keep Expand all, Collapse all and Fold read together: in
the phone menu the reader sees, in the menu's own order after promotion
has demoted its candidates, and together on the desk's bar where
promotion puts them. A discussion root that doesn't stand explains
itself in the error panel and offers the jump that exists. A deep link, a
reload onto the reader and a channel link on a first visit all open the
document before its list row exists, and its jumps stand live in each.

Run where a browser works (headless shell is enough):
`python3 tests/reader_bar_browser.py [--screenshots DIR]`
The shots are the channel's menu, the reader, and Channel after the
reader, at both sizes and in both schemes, every state asserted before
its shutter. BUILD.txt follows the documents-channel-filter stamp, with
the page build from the shell this binary served.
"""

from __future__ import annotations

import argparse
import json
import re
import socket
import subprocess
import sys
import urllib.parse
import urllib.request
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import browser_scratch
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Browser, Page

ROOT = Path(__file__).resolve().parent.parent
CHANNEL = "100000000000000001"
READ_TOKEN = "reader-bar-read-token-not-a-real-credential"
WRITE_TOKEN = "reader-bar-write-token-not-a-real-credential"
CANONICAL_MENU = ["expand-all", "collapse-all", "todo-filter", "summarise",
                  "discuss-menu-open", "reader-box", "docs-show-hidden",
                  "action-menu-empty"]
FOLDING = ["expand-all", "collapse-all", "todo-filter"]
DOC_BODY = ("# Reader bar report\n\nThe nightly run finished green.\n\n"
            "## Details\n\nThe detail under the second heading.\n\n"
            "## Later\n\nThe words under the third heading.\n")

Json = dict[str, object]


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


def call(base: str, method: str, path: str, token: str,
         body: Json | None = None) -> Json:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method)
    req.add_header("Authorization", f"Bearer {token}")
    if data:
        req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=15) as res:
        parsed: object = json.loads(res.read() or b"null")
    assert isinstance(parsed, dict)
    return cast(Json, parsed)


class Server:
    """One throwaway real server: long channel messages, one mentioned document."""

    def __init__(self, work: Path, binary: Path) -> None:
        port = free_port()
        self.base = f"http://127.0.0.1:{port}"
        (work / "reader-doc").write_text(DOC_BODY)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "reader-bar-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            "[documents]\n"
            'paste_url_prefixes = ["https://paste.example/"]\n'
            'paste_command = ["/bin/cat", "--", "{}"]\n')
        self.log = work / "server.log"
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log.open("wb"), stderr=subprocess.STDOUT)
        browser_waits.wait_for_server(
            self.process, lambda: call(self.base, "GET", "/healthz", READ_TOKEN), self.log)
        long = "\n\n".join(
            f"Paragraph {n} of a long channel message with enough words to fold "
            "under the collapsed line limit and keep going for a while."
            for n in range(30))
        for n in range(4):
            call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                 {"text": f"Long {n}\n\n{long}"})
        call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
             {"text": "Report: https://paste.example/reader-doc"})
        seen: list[object] = []

        def registered() -> bool:
            call(self.base, "GET", f"/api/v1/channels/{CHANNEL}/page?limit=20&render=html",
                 WRITE_TOKEN)
            answer = call(self.base, "GET", "/api/v1/documents?limit=10", READ_TOKEN)
            seen[:] = cast(list[object], answer["documents"])
            return len(seen) == 1

        browser_waits.wait_for_fixture(
            self.process, self.log, registered, "the fold to register one document",
            detail=lambda: seen)
        row = cast(Json, seen[0])
        mentions = cast(list[Json], row.get("mentions") or [])
        check(len(mentions) == 1, f"the document is not mentioned once: {row}")
        self.mention_id = str(mentions[0]["message_id"])
        self.doc_key = str(row["key"])

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)


STATE_JS = """() => {
  const box = (el) => {
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return {left: r.left, right: r.right, top: r.top, bottom: r.bottom,
            width: r.width, height: r.height, hidden: el.hidden,
            display: getComputedStyle(el).display,
            visible: el.checkVisibility({checkVisibilityCSS: true}),
            parent: el.parentElement ? el.parentElement.id : null,
            text: (el.innerText || '').trim(),
            aria: el.getAttribute('aria-label'), title: el.title || '',
            ariaDisabled: el.getAttribute('aria-disabled'),
            scrollWidth: el.scrollWidth, clientWidth: el.clientWidth};
  };
  const byId = (id) => box(document.getElementById(id));
  const menu = document.getElementById('action-menu');
  const pack = document.getElementById('bar-pack');
  return {
    innerWidth, innerHeight,
    pane: document.documentElement.getAttribute('data-pane'),
    docs: document.documentElement.getAttribute('data-docs'),
    theme: document.documentElement.getAttribute('data-theme'),
    mode: document.getElementById('view-switch')?.getAttribute('data-mode'),
    jumps: byId('doc-jumps'), mention: byId('doc-jump-mention'),
    discussion: byId('doc-jump-discussion'), pace: byId('read-speed'),
    read: byId('read-aloud'), stop: byId('read-aloud-stop'),
    audio: byId('audio-source'), paneBox: byId('control-pane'),
    talk: byId('talk'), error: byId('error-wrap'),
    errorText: document.getElementById('error')?.textContent || '',
    errorAction: byId('error-action'),
    statusText: document.getElementById('status')?.textContent || '',
    menuOrder: [...menu.children].map((el) => el.id),
    menuVisible: [...menu.querySelectorAll('button')]
      .filter((el) => el.checkVisibility({checkVisibilityCSS: true}))
      .map((el) => el.id),
    pack: [...pack.children].map((el) => el.id),
    packVisible: [...pack.children]
      .filter((el) => el.checkVisibility({checkVisibilityCSS: true}))
      .map((el) => el.id),
    words: {
      pace: document.getElementById('read-speed-label')?.innerText.trim(),
      read: document.getElementById('read-aloud-label')?.innerText.trim(),
      mention: document.querySelector('#doc-jump-mention .doc-jump-word')?.innerText.trim(),
      discussion: document.querySelector('#doc-jump-discussion .doc-jump-word')?.innerText.trim(),
    },
    wordBoxes: {
      mention: box(document.querySelector('#doc-jump-mention .doc-jump-word')),
      discussion: box(document.querySelector('#doc-jump-discussion .doc-jump-word')),
      pace: box(document.getElementById('read-speed-label')),
    },
  };
}"""


def state(page: Page) -> Json:
    return cast(Json, page.evaluate(STATE_JS))


def box(now: Json, name: str) -> Json:
    found = now[name]
    assert isinstance(found, dict), f"{name} isn't drawn: {now}"
    return cast(Json, found)


def num(found: Json, key: str) -> float:
    return float(cast(float, found[key]))


def settled(page: Page) -> None:
    """Two frames, so a measure reads the layout a reader sees."""
    page.evaluate(
        "() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")


def until(page: Page, script: str, why: str) -> None:
    browser_waits.wait_until(page, script, why)


def press(page: Page, selector: str, touch: bool) -> None:
    if touch:
        browser_waits.tap_when_clear(page, selector)
    else:
        browser_waits.click_when_clear(page, selector)


def check_jumps(now: Json, shown: bool, label: str) -> None:
    jumps = box(now, "jumps")
    if shown:
        check(not jumps["hidden"] and bool(jumps["visible"]),
              f"{label}: the open document's jumps aren't standing: {now}")
        for name in ("mention", "discussion"):
            check(bool(box(now, name)["visible"]), f"{label}: {name} isn't visible: {now}")
    else:
        check(bool(jumps["hidden"]) and not jumps["visible"],
              f"{label}: the document jumps leaked into this view: {now}")


def check_whole(now: Json, names: tuple[str, ...], label: str) -> None:
    width = float(cast(int, now["innerWidth"]))
    height = float(cast(int, now["innerHeight"]))
    for name in names:
        found = box(now, name)
        check(bool(found["visible"]) and not found["hidden"],
              f"{label}: {name} isn't standing: {now}")
        check(num(found, "left") >= -0.5 and num(found, "right") <= width + 0.5
              and num(found, "top") >= -0.5 and num(found, "bottom") <= height + 0.5,
              f"{label}: {name} isn't whole in the viewport: {now}")


def check_pace_smaller(now: Json, regime: str, label: str,
                       *, stop: bool = False) -> None:
    """Pace is a popover a reader adjusts rarely; Read is why the row exists."""
    pace, read = box(now, "pace"), box(now, "read")
    check_whole(now, ("pace", "read"), label)
    words = cast(Json, now["words"])
    check(words["pace"] == "Pace" and str(words["read"]) in ("Read", "Pause", "Stop", "Resume"),
          f"{label}: Pace or Read lost its word: {words}")
    word_boxes = cast(Json, now["wordBoxes"])
    pace_word = cast(Json, word_boxes["pace"])
    check(num(pace_word, "left") >= num(pace, "left") - 0.5
          and num(pace_word, "right") <= num(pace, "right") + 0.5,
          f"{label}: Pace's word spills out of its own box: {pace} {pace_word}")
    if regime == "phone":
        # The narrow column itself, whatever else stands in the tile: with
        # Stop shown, Read shares the rest, so a ratio alone would call a
        # 56px Pace too big for a 69px Read.
        check(num(pace, "width") <= 60 and num(pace, "width") < num(read, "width"),
              f"{label}: Pace ({num(pace, 'width'):.1f}px) isn't the narrow column "
              f"beside Read ({num(read, 'width'):.1f}px): {now}")
        if not stop:
            check(num(pace, "width") <= num(read, "width") * 0.65,
                  f"{label}: Pace is still Read's equal on a phone: {now}")
        for name in ("pace", "read", *(("stop",) if stop else ())):
            check(num(box(now, name), "width") >= 48 and num(box(now, name), "height") >= 48,
                  f"{label}: {name} is under a 48px touch target: {box(now, name)}")
    else:
        check(num(pace, "width") <= num(read, "width") - 12,
              f"{label}: Pace ({num(pace, 'width'):.1f}px) isn't clearly smaller "
              f"than Read ({num(read, 'width'):.1f}px) on a desk: {now}")
        check(num(pace, "height") >= 32 and num(read, "height") >= 32,
              f"{label}: a desk control lost its row height: {now}")
    check(num(pace, "right") <= num(read, "left") + 0.5,
          f"{label}: Pace overlaps what stands beside it: {now}")
    if stop:
        stop_box = box(now, "stop")
        check(bool(stop_box["visible"]), f"{label}: Stop isn't standing: {now}")
        check(num(stop_box, "right") <= num(read, "left") + 0.5
              and num(pace, "right") <= num(stop_box, "left") + 0.5,
              f"{label}: Pace, Stop and Read don't stand in that order clear "
              f"of each other: {now}")


def check_menu_order(now: Json, label: str) -> None:
    """The menu's own order is canonical, whatever promotion borrowed.

    The folding actions promote as one slot, so a desk holds all three
    on the bar or all three in the menu; a phone's visible menu mustn't
    let Summaries split them either.
    """
    order = cast(list[str], now["menuOrder"])
    check(order == [name for name in CANONICAL_MENU if name in order],
          f"{label}: the hamburger's order isn't canonical: {order}")
    pack = cast(list[str], now["pack"])
    borrowed = [name for name in pack if name in FOLDING]
    check(len(borrowed) in (0, len(FOLDING)),
          f"{label}: promotion split the folding actions between bar and menu: "
          f"pack {pack}, menu {order}")
    if len(borrowed) > 1:
        places = sorted(pack.index(name) for name in borrowed)
        check(places == list(range(places[0], places[0] + len(places))),
              f"{label}: the promoted folding actions aren't together: {pack}")
    visible = cast(list[str], now["menuVisible"])
    folding = [name for name in visible if name in FOLDING]
    if len(folding) > 1:
        places = sorted(visible.index(name) for name in folding)
        check(places == list(range(places[0], places[0] + len(places))),
              f"{label}: the visible menu splits the folding actions: {visible}")


# A device voice that starts and never ends, as the control-bar walk uses:
# the browser's speech engine is the only thing stubbed.
ENDLESS_VOICE = """() => {
  const voice = {name: 'Check voice', lang: 'en-US', localService: true, default: true, voiceURI: 'check'};
  const engine = {
    paused: false, speaking: false, pending: false,
    getVoices: () => [voice], addEventListener() {}, removeEventListener() {},
    speak(utterance) { this.speaking = true; setTimeout(() => { if (utterance.onstart) utterance.onstart({}); }, 30); },
    cancel() { this.speaking = false; }, pause() { this.paused = true; }, resume() { this.paused = false; },
  };
  Object.defineProperty(window, 'speechSynthesis', {value: engine, configurable: true});
  window.SpeechSynthesisUtterance = function (text) { this.text = text; };
}"""

LANDED_JS = """(id) => {
  const pane = document.getElementById('pane-discord');
  const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
  const area = document.getElementById('scroll-area');
  if (!pane || pane.hidden || !row || !area) return false;
  const r = row.getBoundingClientRect(), a = area.getBoundingClientRect();
  return r.height > 0 && r.bottom > a.top && r.top < a.bottom;
}"""


def open_reader(page: Page, touch: bool) -> None:
    card = page.locator("#documents-list .doc-card", has_text="reader-doc")
    card.wait_for(state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    if touch:
        found = card.bounding_box()
        assert found is not None
        page.touchscreen.tap(found["x"] + found["width"] / 2,
                             found["y"] + found["height"] / 2)
    else:
        card.click()
    page.wait_for_selector("#doc-body h1", timeout=20_000)
    until(page, "() => !document.getElementById('read-aloud').hidden",
          "the reader's controls to stand")
    settled(page)


def choose(page: Page, view: str, touch: bool, label: str) -> Json:
    browser_waits.choose_mode(page, view, touch=touch)
    until(page,
          "() => document.getElementById('view-switch')"
          f"?.getAttribute('data-mode') === {json.dumps(view)}",
          f"{label}: {view} to be the mode standing")
    settled(page)
    return state(page)


def check_menu_walk(page: Page, regime: str, touch: bool, label: str) -> None:
    """The hamburger in Channel, with folded messages and then open ones."""
    press(page, "#action-menu-open", touch)
    until(page, "() => document.getElementById('action-menu').checkVisibility()",
          f"{label}: the hamburger to open its menu")
    settled(page)
    now = state(page)
    check_menu_order(now, f"{label} menu folded")
    if regime == "phone":
        visible = cast(list[str], now["menuVisible"])
        check("expand-all" in visible and "todo-filter" in visible,
              f"{label}: the phone menu doesn't offer Expand and Fold: {visible}")
        press(page, "#expand-all", touch)
        until(page, "() => document.getElementById('action-menu').hidden",
              f"{label}: Expand all to close the menu")
        press(page, "#action-menu-open", touch)
        until(page, "() => document.getElementById('action-menu').checkVisibility()",
              f"{label}: the menu again")
        settled(page)
        now = state(page)
        check_menu_order(now, f"{label} menu open")
        visible = cast(list[str], now["menuVisible"])
        check("collapse-all" in visible and "todo-filter" in visible,
              f"{label}: with everything open the menu doesn't offer Collapse "
              f"and Fold together: {visible}")
        press(page, "#collapse-all", touch)
        until(page, "() => document.getElementById('action-menu').hidden",
              f"{label}: Collapse all to close the menu")
        press(page, "#action-menu-open", touch)
        until(page, "() => document.getElementById('action-menu').checkVisibility()",
              f"{label}: the menu restored")
        settled(page)
        check_menu_order(state(page), f"{label} menu restored")


def walk(page: Page, server: Server, regime: str, touch: bool, label: str,
         shots: Path | None, names: list[str], scheme: str,
         *, with_stop: bool) -> None:
    def shot(name: str) -> None:
        if shots is not None:
            filename = f"{label}-{name}.png"
            page.screenshot(path=str(shots / filename))
            names.append(filename)

    page.goto(server.base + "/", wait_until="load")
    until(page,
          "() => (document.getElementById('discord-log')?.textContent || '')"
          ".includes('Long 0') && !document.getElementById('read-aloud').hidden",
          f"{label}: Channel with its long messages and reader row")
    settled(page)
    now = state(page)
    check(now["theme"] == scheme, f"{label}: the page isn't in the {scheme} scheme")
    check(now["pane"] == "discord", f"{label}: Channel isn't up first: {now}")
    check_jumps(now, False, f"{label} channel first")
    check_pace_smaller(now, regime, f"{label} channel first")
    check_menu_walk(page, regime, touch, label)
    shot("1-channel-menu")
    page.keyboard.press("Escape")
    until(page, "() => document.getElementById('action-menu').hidden",
          f"{label}: Escape to put the menu away")

    browser_waits.choose_mode(page, "docs", touch=touch)
    page.wait_for_selector("#documents-list .doc-card",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    settled(page)
    check_jumps(state(page), False, f"{label} documents list")
    open_reader(page, touch)
    now = state(page)
    check(now["pane"] == "docs" and now["docs"] == "reader",
          f"{label}: the reader isn't up: {now}")
    check_jumps(now, True, f"{label} reader")
    words = cast(Json, now["words"])
    check(str(words["mention"]).lower() == "last mention"
          and str(words["discussion"]).lower() == "discussion",
          f"{label}: the visible jump words don't say what they do: {words}")
    check(box(now, "mention")["aria"] == "Jump to last mention"
          and box(now, "discussion")["aria"] == "Jump to discussion",
          f"{label}: a jump lost its screen-reader name: {now}")
    word_boxes = cast(Json, now["wordBoxes"])
    for name in ("mention", "discussion"):
        word = cast(Json, word_boxes[name])
        button = box(now, name)
        if bool(word["visible"]):
            check(num(word, "left") >= num(button, "left") - 0.5
                  and num(word, "right") <= num(button, "right") + 0.5,
                  f"{label}: {name}'s word spills out of its button: {button} {word}")
        if regime == "phone":
            check(num(button, "width") >= 48 and num(button, "height") >= 44,
                  f"{label}: {name} is under a usable phone target: {button}")
    check_pace_smaller(now, regime, f"{label} reader")
    shot("2-reader")

    if with_stop:
        page.evaluate(ENDLESS_VOICE)
        until(page,
              "() => { const t = document.getElementById('audio-source');"
              " return !!t && !t.hidden && t.getAttribute('aria-checked') !== null; }",
              f"{label}: the audio source to be decided")
        if page.evaluate("() => document.getElementById('audio-source')"
                         ".getAttribute('aria-checked')") == "true":
            press(page, "#audio-source", touch)
            until(page, "() => document.getElementById('audio-source')"
                        ".getAttribute('aria-checked') === 'false'",
                  f"{label}: the device voice to be picked")
        press(page, "#read-aloud", touch)
        until(page, "() => !document.getElementById('read-aloud-stop').hidden",
              f"{label}: Stop to stand while the document reads")
        settled(page)
        now = state(page)
        check_jumps(now, True, f"{label} reader playing")
        check_pace_smaller(now, regime, f"{label} reader playing", stop=True)
        press(page, "#read-aloud-stop", touch)
        until(page, "() => document.getElementById('read-aloud-stop').hidden",
              f"{label}: the read to stop")

    # Every switch away and back, the document open behind them all.
    now = choose(page, "discord", touch, label)
    check_jumps(now, False, f"{label} channel after reader")
    check_pace_smaller(now, regime, f"{label} channel after reader")
    shot("3-channel-after-reader")
    for view in ("voice", "transcripts", "discord"):
        now = choose(page, "docs", touch, label)
        check_jumps(now, True, f"{label} reader again before {view}")
        now = choose(page, view, touch, label)
        check_jumps(now, False, f"{label} {view} after reader")
    now = choose(page, "docs", touch, label)
    check_jumps(now, True, f"{label} reader at the end")
    # Promotion had its chance to scramble the menu through those switches.
    check_menu_order(now, f"{label} menu after switches")

    # The target that exists jumps and lands, and Channel stays plain.
    press(page, "#doc-jump-mention", touch)
    browser_waits.wait_until(
        page, f"() => ({LANDED_JS})({json.dumps(server.mention_id)})",
        f"{label}: Last mention to land on the mentioning message")
    settled(page)
    now = state(page)
    check(now["pane"] == "discord", f"{label}: the jump didn't reach Channel: {now}")
    check_jumps(now, False, f"{label} channel after the jump")
    check_menu_order(now, f"{label} menu after the jump")


def check_live_jumps(page: Page, server: Server, label: str) -> None:
    """A mentioned document's jumps stand live and its jump lands."""
    page.wait_for_selector("#doc-body h1", timeout=20_000)
    until(page, "() => !document.getElementById('read-aloud').hidden",
          f"{label}: the reader's controls")
    settled(page)
    now = state(page)
    check_jumps(now, True, label)
    for name in ("mention", "discussion"):
        check(box(now, name)["ariaDisabled"] != "true",
              f"{label}: {name} stands unavailable over a mentioned document: {now}")
    press(page, "#doc-jump-mention", touch=True)
    browser_waits.wait_until(
        page, f"() => ({LANDED_JS})({json.dumps(server.mention_id)})",
        f"{label}: Last mention to land")
    settled(page)
    check_jumps(state(page), False, f"{label} channel after the jump")


def walk_reload_and_link(page: Page, server: Server, link_page: Page) -> None:
    """Mu-shadow's blocker: a row the list hasn't loaded isn't no mention.

    A deep link (and a reload onto it) opens the document with the list
    still empty, and a document link tapped in Channel on a first visit
    beats the list refresh the switch started. Both jumps must stand
    live in each, because the document answer carries its row.
    """
    address = server.base + "/?v=docs&d=" + urllib.parse.quote(server.doc_key, safe="")
    page.goto(address, wait_until="load")
    check_live_jumps(page, server, "deep-link")
    page.goto(address, wait_until="load")
    page.wait_for_selector("#doc-body h1", timeout=20_000)
    page.reload(wait_until="load")
    check_live_jumps(page, server, "reload")

    link_page.goto(server.base + "/", wait_until="load")
    until(link_page,
          "() => [...document.querySelectorAll('#discord-log a')]"
          ".some((a) => a.href.includes('reader-doc'))",
          "channel-link: the document link in Channel")
    link_page.evaluate(
        "() => [...document.querySelectorAll('#discord-log a')]"
        ".find((a) => a.href.includes('reader-doc')).click()")
    check_live_jumps(link_page, server, "channel-link first visit")


def walk_no_discussion(page: Page, server: Server) -> None:
    """No discussion root: the panel says so and offers the last mention."""
    page.goto(server.base + "/?v=docs", wait_until="load")
    page.wait_for_selector("#documents-list .doc-card",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    open_reader(page, touch=True)
    page.evaluate("() => document.getElementById('open-settings').click()")
    page.wait_for_selector("#documents-react-policy", state="attached", timeout=20_000)
    page.evaluate("""(id) => {
      const node = document.getElementById(id); const bodies = [];
      for (let n = node; n; n = n.parentElement) {
        if (n.classList && n.classList.contains('fold-body')) bodies.unshift(n);
      }
      for (const body of bodies) {
        const toggle = document.querySelector(`[aria-controls="${body.id}"]`);
        if (toggle && toggle.getAttribute('aria-expanded') !== 'true') toggle.click();
      }
    }""", "documents-react-policy")
    page.select_option("#documents-react-policy", "discussion")
    until(page, "() => document.getElementById('documents-react-policy').value === 'discussion'",
          "the discussion policy to stand")
    page.evaluate("() => document.getElementById('close-settings').click()")
    settled(page)
    now = state(page)
    check_jumps(now, True, "no-discussion reader")
    press(page, "#doc-jump-discussion", touch=True)
    until(page,
          "() => !document.getElementById('error-wrap').hidden"
          " && (document.getElementById('error')?.textContent || '')"
          ".includes('No discussion of this document yet')",
          "the error panel to explain the missing discussion")
    settled(page)
    now = state(page)
    check(bool(box(now, "error")["visible"]),
          f"no-discussion: the panel isn't visible: {now}")
    action = box(now, "errorAction")
    check(bool(action["visible"]) and action["text"] == "Jump to last mention",
          f"no-discussion: the panel doesn't offer the jump that exists: {now}")
    check("No discussion" not in str(now["statusText"]),
          f"no-discussion: the refusal also went to the status line: {now}")
    press(page, "#error-action", touch=True)
    browser_waits.wait_until(
        page, f"() => ({LANDED_JS})({json.dumps(server.mention_id)})",
        "the panel's action to land on the last mention")
    settled(page)
    check_jumps(state(page), False, "no-discussion channel after the action")


def write_build_stamp(folder: Path, server: Server, binary: Path) -> None:
    """BUILD.txt in the documents-channel-filter walk's format."""
    with urllib.request.urlopen(f"{server.base}/",
                                timeout=browser_waits.HANG_BACKSTOP_MS / 1000) as answer:
        shell = answer.read().decode("utf-8", "replace")
    assets = sorted(set(re.findall(r"/assets/voice\.[0-9a-f]+\.(?:js|css)", shell)))
    script = [asset for asset in assets if asset.endswith(".js")]
    check(len(script) == 1 and len(assets) == 2,
          f"the served shell names {assets}, not one voice js and css")

    def git(*argv: str) -> str:
        done = subprocess.run(["git", "-C", str(ROOT.parent), *argv],
                              capture_output=True, text=True, check=False)
        return done.stdout.strip() if done.returncode == 0 else "unknown"

    dirty = git("status", "--porcelain")
    own = binary == ROOT / "target/release/vibe-talk"
    (folder / "BUILD.txt").write_text(
        f"commit {(git('rev-parse', 'HEAD') or 'unknown') if own else 'unknown'}\n"
        f"commit-date {(git('log', '-1', '--format=%cI', 'HEAD') or 'unknown') if own else 'unknown'}\n"
        f"page-build {script[0].split('.')[1]}\n"
        + "".join(f"asset {asset}\n" for asset in assets)
        + f"working-tree {'unknown' if dirty == 'unknown' else 'dirty' if dirty else 'clean'}\n",
        encoding="utf-8")


def new_page(browser: Browser, width: int, height: int, touch: bool,
             scheme: Literal["light", "dark"]) -> tuple[Page, list[str]]:
    ctx = browser.new_context(viewport={"width": width, "height": height},
                              has_touch=touch, is_mobile=touch, color_scheme=scheme)
    browser_waits.hot_host_timeouts(ctx)
    page = ctx.new_page()
    browser_waits.hot_host_timeouts(page)
    errors: list[str] = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.add_init_script(
        "try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    return page, errors


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--screenshots", type=Path,
                        help="directory to write the twelve stills and BUILD.txt into")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    args = parser.parse_args()
    args.binary = args.binary.absolute()
    if not args.binary.exists():
        raise SystemExit(f"no server binary at {args.binary}: cargo build --release first")
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    from playwright.sync_api import sync_playwright

    names: list[str] = []
    with browser_scratch.run_scratch("reader-bar-") as work:
        server = Server(work, args.binary)
        try:
            if args.screenshots is not None:
                write_build_stamp(args.screenshots, server, args.binary)
            combos: list[tuple[str, Literal["light", "dark"], int, int, bool]] = [
                ("phone", "light", 375, 667, True),
                ("phone", "dark", 375, 667, True),
                ("desktop", "light", 1280, 800, False),
                ("desktop", "dark", 1280, 800, False),
            ]
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                for regime, scheme, width, height, touch in combos:
                    page, errors = new_page(browser, width, height, touch, scheme)
                    label = f"{regime}-{scheme}"
                    walk(page, server, regime, touch, label, args.screenshots, names,
                         scheme, with_stop=scheme == "light")
                    check(not errors, f"{label}: the page threw: {errors}")
                    page.context.close()
                page, errors = new_page(browser, 375, 667, True, "light")
                link_page, link_errors = new_page(browser, 375, 667, True, "light")
                walk_reload_and_link(page, server, link_page)
                check(not link_errors, f"channel-link: the page threw: {link_errors}")
                link_page.context.close()
                walk_no_discussion(page, server)
                check(not errors, f"no-discussion: the page threw: {errors}")
                page.context.close()
                browser.close()
        finally:
            server.close()
    if args.screenshots is not None:
        check(len(names) == 12, f"{len(names)} stills, not twelve: {names}")
        print(f"reader bar: 12 stills in {args.screenshots}")
        for name in names:
            print(f"  {name}")
    print("reader bar: the document jumps stand only with the open document through "
          "Channel, Voice, Transcripts and back, Pace clearly smaller than Read in the "
          "plain row, the reader and with Stop shown, the hamburger's folding actions "
          "together on a phone and canonical after promotion, and a missing discussion "
          "explained in the panel with the last mention offered, a deep link, a reload "
          "and a first-visit channel link all standing live, at 375x667 and "
          "1280x800 in light and dark")
    return 0


if __name__ == "__main__":
    sys.exit(main())
