#!/usr/bin/env python3
"""A setting moved back while its push is on the wire stands (`#2576 settings-sync-stale-echo`), in Chromium on the
real server.

The Discuss walk failed 5 times on 2026-11-29 with "the cloud read prepared []" (`#2175`). It turned the cloud voice
off and on again within one settings pass. The pass pushed the OFF, and the answer to that push (or its stream
frame), taken after the ON click, put the device voice back over the reader's newer choice. This walk makes that
order certain with two levers in the page, against a local server only:

- the settings pass timer (1750 ms) runs every 100 ms, so the OFF is pushed at once;
- the PUT carrying the OFF is held in the page until the reader's choice moves on, so the server takes the OFF
  and answers it only after the ON click.

It then waits for whichever outcome comes first: the ON pushed and answered, or the OFF written back. The ON must
stand: the switch, the value kept in the browser and the server's document. Condition waits only, under the walks'
hang backstop.

This walk drives the answer's path through the real page and server. No live-stream frame reaches the page in it,
so the frame orders (a frame before the answer, a lost echo, two tabs) are the unit table's, in
`tests/js/core/settings.test.mjs`.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import tempfile
import time
from pathlib import Path

from playwright.sync_api import Page, sync_playwright

import browser_waits
from discuss_browser import CHANNEL, READ_TOKEN, ROOT, WRITE_TOKEN, call, check, free_port

KEY = "vibe-talk.voice.read-audio-source"

# The two levers, and a timeline of what the page did with the key: each client-settings request (the key's value
# sent, held, answered) and each value kept for the key.
LEVERS = """(() => {
  const KEY = %s;
  const log = [];
  window.__echoLog = log;
  const note = (what) => log.push(what);
  const realSetTimeout = window.setTimeout;
  window.setTimeout = function (run, ms, ...rest) {
    return realSetTimeout.call(this, run, ms === 1750 ? 100 : ms, ...rest);
  };
  window.__holdOff = false;
  const realFetch = window.fetch;
  window.fetch = async function (input, init) {
    const url = typeof input === "string" ? input : (input && input.url) || "";
    if (!url.includes("/api/v1/client-settings")) return realFetch.apply(this, arguments);
    const method = (init && init.method) || "GET";
    let sent = "-";
    if (method === "PUT") {
      try {
        const body = JSON.parse(String(init.body));
        const entry = [...(body.set || []), ...(body.seed || [])].find((one) => one.key === KEY);
        if (entry) sent = String(entry.value);
      } catch (error) {}
    }
    if (method === "PUT" && sent === "device" && window.__holdOff) {
      window.__holdOff = false;
      note("PUT device held");
      while (localStorage.getItem(KEY) === "device") await new Promise((done) => realSetTimeout(done, 5));
      note("PUT device sent");
    }
    const answer = await realFetch.apply(this, arguments);
    note(method + " " + sent + " answered");
    return answer;
  };
  const realSetItem = Storage.prototype.setItem;
  Storage.prototype.setItem = function (key, value) {
    if (key === KEY) note("kept " + value);
    return realSetItem.call(this, key, value);
  };
})();""" % json.dumps(KEY)


def held_value(base: str) -> object:
    """The key's value in the server's document, or None where it holds none."""
    settings = call(base, "GET", "/api/v1/client-settings", WRITE_TOKEN)["settings"]
    assert isinstance(settings, list)
    return next((entry["value"] for entry in settings if entry["key"] == KEY), None)


def wait_note(page: Page, note: str, after: int = 0) -> None:
    page.wait_for_function("([note, after]) => window.__echoLog.indexOf(note, after) >= 0", arg=[note, after],
                           timeout=browser_waits.HANG_BACKSTOP_MS)


def wait_switch(page: Page, checked: str) -> None:
    page.wait_for_function("(want) => document.getElementById('audio-source').getAttribute('aria-checked') === want",
                           arg=checked, timeout=browser_waits.HANG_BACKSTOP_MS)


def walk(page: Page, base: str, label: str) -> list[str]:
    """One walk: OFF pushed and held, ON, the held push let go; the ON must stand. Answers the page's timeline."""
    page.add_init_script(LEVERS)
    page.add_init_script(f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    page.goto(base + "/", wait_until="load")
    page.wait_for_selector("#view-switch", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    # To the channel view, which carries the switch: the view switch rotates through the views.
    for _ in range(3):
        if page.locator("#discord-channel").is_visible():
            break
        page.click("#view-switch")
        try:
            page.wait_for_selector("#discord-channel", state="visible", timeout=5_000)
        except Exception:  # noqa: BLE001 - not this view yet: press again
            continue
    page.wait_for_selector("#audio-source", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    wait_note(page, "GET - answered")
    # The cloud voice on, agreed with the server, before the race. The server holds no value for the key (each walk
    # forgets it first), so it is agreed only once a push or the first pass's seed carrying it is answered: wait for
    # that either way. A switch already on is the sign-in's default, not yet on the server.
    if page.locator("#audio-source").get_attribute("aria-checked") != "true":
        page.click("#audio-source")
        wait_switch(page, "true")
    wait_note(page, "PUT agent answered")
    check(held_value(base) == "agent", f"{label}: the server does not hold the cloud voice before the race: "
          f"{held_value(base)!r}")
    page.evaluate("() => { window.__holdOff = true; }")
    start = page.evaluate("() => window.__echoLog.length")
    page.click("#audio-source")
    wait_switch(page, "false")
    wait_note(page, "PUT device held", start)
    page.click("#audio-source")
    wait_switch(page, "true")
    # The outcome, whichever comes first after the held push goes: the ON pushed and answered, or the OFF kept again.
    page.wait_for_function(
        """(start) => {
          const log = window.__echoLog;
          const sent = log.indexOf("PUT device sent", start);
          if (sent < 0) return false;
          return log.indexOf("PUT agent answered", sent) >= 0 || log.indexOf("kept device", sent) >= 0;
        }""", arg=start, timeout=browser_waits.HANG_BACKSTOP_MS)
    timeline = [str(entry) for entry in page.evaluate("(start) => window.__echoLog.slice(start)", start)]
    said = f"{label}: the page's timeline from the OFF click: {timeline}"
    kept = page.evaluate("(key) => localStorage.getItem(key)", KEY)
    check(kept == "agent", f"the answer to the older push put {kept!r} back over the newer choice; {said}")
    check(page.locator("#audio-source").get_attribute("aria-checked") == "true",
          f"the switch shows the device voice after the reader turned the cloud voice back on; {said}")
    check(held_value(base) == "agent", f"the server ends at {held_value(base)!r}, not the newer choice; {said}")
    return timeline


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the vibe-talk server to walk (default: this checkout's release build)")
    args = parser.parse_args()
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="settings-echo-check-") as tmp:
        work = Path(tmp)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "settings-echo-check-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
        )
        server = subprocess.Popen(
            [str(args.binary.resolve()), "--config", str(work / "vibe-talk.toml"), "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.time() + browser_waits.HANG_BACKSTOP_MS / 1000
            while True:
                try:
                    call(base, "GET", "/healthz", READ_TOKEN)
                    break
                except Exception:  # noqa: BLE001 - not up yet
                    check(server.poll() is None, f"the server exited with {server.returncode}")
                    check(time.time() < deadline, "the server did not come up")
                    time.sleep(0.25)
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN, {"text": "Ada shipped the fix."})
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                for label, options in (
                    ("desk 1280x800", {"viewport": {"width": 1280, "height": 800}}),
                    ("phone 393x852", {"viewport": {"width": 393, "height": 852}, "has_touch": True, "is_mobile": True}),
                ):
                    # A fresh server document per walk: forget the key the last walk left behind.
                    call(base, "PUT", "/api/v1/client-settings", WRITE_TOKEN, {"set": [{"key": KEY, "value": None, "updated_ms": 0}], "seed": []})
                    context = browser.new_context(**options)
                    browser_waits.hot_host_timeouts(context)
                    timeline = walk(context.new_page(), base, label)
                    print(f"settings echo: {label}: the newer choice stood; timeline {timeline}", flush=True)
                    context.close()
                browser.close()
            print("settings echo: desk and phone walks passed")
            return 0
        finally:
            server.terminate()
            server.wait()


if __name__ == "__main__":
    raise SystemExit(main())
