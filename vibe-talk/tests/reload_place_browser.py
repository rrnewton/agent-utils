#!/usr/bin/env python3
"""A reload keeps the view and the scroll place (`#1849
vibe-talk-reload-keeps-view-and-place`), against the REAL server.

The owner (thread 187): a refresh after reading mid-channel — most
recently after a search — put them back at the bottom of the Main view.
On this threadless channel (the fake Discord upstream has no threads,
so Main is the whole channel) the test seeds a tall channel through the
real reply route, reads mid-channel, filters by a search, scrolls, and
reloads: the view stays Main on the same channel and the top-visible
message (the session scroll anchor, never in the URL) is where it was.
A second reload holds client-config at the fetch edge while the reader
taps Newest, then releases it: the answer's banner and the reopen's
read must leave the reader on the newest line they chose, never put
the saved place back over them (`#2373`).
No wall-clock waits: every step waits on a selector or a page condition.
"""

import json
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import cast

from playwright.sync_api import Page, sync_playwright
import browser_waits

ROOT = Path(__file__).resolve().parent.parent
CHANNEL = "100000000000000001"
READ_TOKEN = "reload-place-read-token-not-a-real-credential"
WRITE_TOKEN = "reload-place-write-token-not-a-real-credential"
COUNT = 40

TOP_VISIBLE = """() => {
  const area = document.getElementById('scroll-area');
  // The reader's first row is the first below the floating search bar, as
  // the page's own place measures it: a row under the bar is covered, not
  // read. On the combined bar (`#1852` + `#1853`) that foot is one row
  // lower on a phone, and the anchor follows it.
  const bar = document.getElementById('search-float');
  const edge = Math.max(area.getBoundingClientRect().top,
    bar ? bar.getBoundingClientRect().bottom : -Infinity);
  for (const li of document.getElementById('discord-log').children) {
    if (li.getBoundingClientRect().bottom > edge) {
      return { id: li.getAttribute('data-id'), top: li.getBoundingClientRect().top,
               url: location.search, view: document.getElementById('thread-select').value,
               channel: document.getElementById('discord-channel').value };
    }
  }
  return null;
}"""

# Hold client-config before it reaches the wire, and release it from the
# Newest tap itself: the document hears the tap after the chip's own
# handler, so the jump has landed (and is recorded) before the answer is
# let through, with no test-side dwell racing the read's own timeout.
HOLD_CONFIG = """(() => {
  if (window.__heldConfig) return;
  const held = {asked: 0, released: false, answered: false, aborted: false, landing: null};
  window.__heldConfig = held;
  let open;
  const gate = new Promise((resolve) => { open = resolve; });
  const send = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    const url = String((input && input.url) || input);
    if (!url.includes('/api/v1/client-config')) return send(input, init);
    held.asked += 1;
    const signal = init && init.signal;
    if (signal) signal.addEventListener('abort', () => { held.aborted = true; });
    await gate;
    const response = await send(input, init);
    held.answered = true;
    return response;
  };
  document.addEventListener('click', (event) => {
    if (!event.target || !event.target.closest || !event.target.closest('#jump-newest')) return;
    const area = document.getElementById('scroll-area');
    held.landing = {gap: area.scrollHeight - area.clientHeight - area.scrollTop,
                    asked: held.asked, aborted: held.aborted};
    held.released = true;
    open();
  });
})();"""

FOOT_STATE = """() => {
  const area = document.getElementById('scroll-area');
  return {gap: area.scrollHeight - area.clientHeight - area.scrollTop,
          chipHidden: document.getElementById('jump-newest').hidden,
          bannerHidden: document.getElementById('summarizer-health-banner').hidden,
          held: window.__heldConfig || null};
}"""


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = int(sock.getsockname()[1])
    sock.close()
    return port


def call(base: str, method: str, path: str, token: str,
         body: dict[str, object] | None = None) -> dict[str, object]:
    req = urllib.request.Request(
        base + path, method=method,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as resp:
        return cast(dict[str, object], json.loads(resp.read().decode() or "{}"))


def walk(page: Page, base: str, label: str) -> None:
    page.goto(base + "/", wait_until="load")
    browser_waits.enter_main(page, browser_waits.SetupWatch(page))
    page.click("#view-switch")
    page.click("#view-switch")
    page.wait_for_selector("#pane-voice:not([hidden])", timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#view-switch")
    page.wait_for_selector("#pane-discord:not([hidden])", timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_function(
        "() => document.getElementById('discord-log').children.length >= 10",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    # Read mid-channel, then filter with a search, as the owner did.
    page.evaluate("""() => {
      const area = document.getElementById('scroll-area');
      // `#2545`: the reader's hand first, so this scroll is the reader's own, not a page write.
      area.dispatchEvent(new WheelEvent('wheel', {deltaY: 0, bubbles: true}));
      area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) * 0.5);
      area.dispatchEvent(new Event('scroll'));
    }""")
    page.wait_for_function(
        "() => document.getElementById('scroll-area').scrollTop > 0", timeout=20_000)
    page.click("#search-toggle")
    page.wait_for_selector("#search-field:not([hidden])", timeout=20_000)
    search = page.locator("#search-field")
    search.fill("message 2")
    page.wait_for_function(
        "() => [...document.getElementById('discord-log').children]"
        ".some((li) => li.className.includes('search-hidden'))", timeout=20_000)
    search.fill("")
    page.wait_for_function(
        "() => ![...document.getElementById('discord-log').children]"
        ".some((li) => li.className.includes('search-hidden'))", timeout=20_000)
    page.evaluate("() => document.getElementById('scroll-area').dispatchEvent(new Event('scroll'))")
    before = page.evaluate(TOP_VISIBLE)
    check(before and before["id"], f"{label}: no top-visible message before reload")
    # A beat for the throttled scroll-place note, waited on by condition:
    # the session record must hold this anchor before the reload.
    page.wait_for_function(
        """(id) => {
          document.getElementById('scroll-area').dispatchEvent(new Event('scroll'));
          try {
            const raw = sessionStorage.getItem('vibe-talk.voice.ui-state');
            return raw !== null && raw.includes(id);
          } catch (e) { return false; }
        }""", arg=before["id"], timeout=20_000)
    page.reload(wait_until="load")
    page.wait_for_selector("#pane-discord:not([hidden])", timeout=20_000)
    page.wait_for_function(
        "() => document.getElementById('discord-log').children.length >= 10",
        timeout=20_000)
    after = page.evaluate(TOP_VISIBLE)
    check(after["channel"] == before["channel"],
          f"{label}: the reload changed channel: {before} -> {after}")
    check(after["view"] == before["view"],
          f"{label}: the reload changed view: {before} -> {after}")
    # The anchor row itself, at the place the reload kept: measured from the
    # list's own top on both sides, since the bar over it is closed again
    # after the reload and its foot is not the edge either measure wants.
    # Restoring the anchor follows the rows' own mounting, which on a hot host can still be
    # settling when the tenth row lands (#2077): poll for the kept place itself, then let the
    # checks below judge the sampled state as before.
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    after_top = page.evaluate(
        "(id) => { const row = document.querySelector(`#discord-log > li[data-id=\"${id}\"]`);"
        " return row ? row.getBoundingClientRect().top : null; }", before["id"])
    while (after_top is None or abs(after_top - before["top"]) > 2) and time.monotonic() < deadline:
        page.wait_for_timeout(50)
        after_top = page.evaluate(
            "(id) => { const row = document.querySelector(`#discord-log > li[data-id=\"${id}\"]`);"
            " return row ? row.getBoundingClientRect().top : null; }", before["id"])
    check(after_top is not None,
          f"{label}: the reload lost the scroll anchor {before['id']}: {before} -> {after}")
    check(abs(after_top - before["top"]) <= 2,
          f"{label}: the anchor moved: {before} -> top {after_top}")
    check("scroll" not in after["url"],
          f"{label}: the scroll place leaked into the URL: {after['url']}")
    newest_during_slow_config(page, label)


def newest_during_slow_config(page: Page, label: str) -> None:
    """`#2373`: Newest tapped while client-config is out keeps the newest line.

    The saved shell reopens in scrollback and owes its place one more
    application against the list the answer leaves. The chip is a sibling
    of the list, so no hand listener sees the tap; without the jump
    stamping the reader's input itself, the answer puts the saved place
    back over the reader who just chose the newest line.
    """
    # Mid-channel again, with the session record holding that place.
    page.evaluate("""() => {
      const area = document.getElementById('scroll-area');
      area.dispatchEvent(new WheelEvent('wheel', {deltaY: 0, bubbles: true}));
      area.scrollTop = Math.round((area.scrollHeight - area.clientHeight) * 0.5);
      area.dispatchEvent(new Event('scroll'));
    }""")
    # The page's own anchor needn't be this walk's top-visible row (the
    # floating bar decides one and the list's top the other), so the
    # record itself is what's waited on and read back.
    page.wait_for_function(
        """() => {
          const area = document.getElementById('scroll-area');
          area.dispatchEvent(new Event('scroll'));
          try {
            const record = JSON.parse(sessionStorage.getItem('vibe-talk.voice.ui-state') || 'null');
            return area.scrollHeight - area.clientHeight - area.scrollTop > 200
              && record && record.place && record.place.atNewest === false
              && record.place.anchor;
          } catch (e) { return false; }
        }""", timeout=browser_waits.HANG_BACKSTOP_MS)
    saved = page.evaluate(
        "() => JSON.parse(sessionStorage.getItem('vibe-talk.voice.ui-state')).place.anchor")
    page.add_init_script(browser_waits.CHANNEL_READS_JS)
    page.add_init_script(HOLD_CONFIG)
    page.reload(wait_until="load")
    # The saved shell is up in scrollback, chip and all, and client-config
    # is still held: that window is the case, so it is waited on whole.
    page.wait_for_function(
        "() => window.__heldConfig && window.__heldConfig.asked > 0"
        " && !window.__heldConfig.released"
        " && !document.getElementById('pane-discord').hidden"
        " && document.getElementById('discord-log').children.length >= 10"
        " && !document.getElementById('jump-newest').hidden",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    scrollback = page.evaluate(FOOT_STATE)
    check(scrollback["gap"] > 200,
          f"{label}: the held reload didn't reopen in scrollback: {scrollback}")
    browser_waits.click_when_clear(page, "#jump-newest")
    # The answer lands (its banner stands above the list) and the reopen's
    # read settles; only then is where the reader rests judged.
    page.wait_for_function(
        "() => window.__heldConfig.answered"
        " && !document.getElementById('summarizer-health-banner').hidden",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    browser_waits.wait_channel_reads_settled(page, "the reopen's read after the held answer")
    state = page.evaluate(FOOT_STATE)
    landing = state["held"]["landing"]
    check(landing and landing["asked"] > 0 and not landing["aborted"]
          and not state["held"]["aborted"],
          f"{label}: client-config wasn't still held, unaborted, at the tap: {state}")
    check(state["gap"] <= max(landing["gap"], 2) + 8 and state["chipHidden"],
          f"{label}: the slow answer yanked the reader off the newest line"
          f" back toward {saved}: {scrollback} -> {state}")


def main() -> int:
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="reload-place-") as tmp:
        work = Path(tmp)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "reload-place-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n')
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            for n in range(1, COUNT + 1):
                call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                     {"text": f"reload place message {n} with enough words to take a line or two on a phone screen"})
            with sync_playwright() as pw:
                browser = pw.chromium.launch(args=["--autoplay-policy=no-user-gesture-required"])
                for (width, height, touch, label) in [
                        (412, 915, True, "phone"), (1280, 800, False, "desktop")]:
                    ctx = browser.new_context(
                        viewport={"width": width, "height": height},
                        has_touch=touch, is_mobile=touch)
                    browser_waits.hot_host_timeouts(ctx)
                    page = ctx.new_page()
                    browser_waits.hot_host_timeouts(page)
                    page.add_init_script(
                        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }}"
                        " catch (e) {}")
                    walk(page, base, label)
                    ctx.close()
                browser.close()
        finally:
            server.terminate()
    print("reload place check: view, channel and scroll anchor survive a reload, "
          "and Newest tapped during a slow answer keeps the newest line")
    return 0


if __name__ == "__main__":
    sys.exit(main())
