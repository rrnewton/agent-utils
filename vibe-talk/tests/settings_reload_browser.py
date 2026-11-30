#!/usr/bin/env python3
"""A setting changed just before a reload stands across it (`#2577 settings-reload-loses-change`), in Chromium on
the real server.

The reader turns the cloud voice off and reloads before the next settings pass has pushed the change. Before the
record, the first read after the reload put the server's older value back, and the change was lost. The page now
keeps, per synced key, the server's stamp and a hash of the value it last agreed. A value found at load that differs
from the agreed one, under a stamp the server still holds, is the reader's unpushed change: it stands, and the next
pass pushes it.

One lever, in the page, against a local server only: before the reload the settings pass timer never fires, so the
change cannot be pushed in time, however fast the host. After the reload the pass runs every 100 ms. The walk then
waits for whichever outcome comes first after the reload's first read: the OFF pushed and answered, or the server's
ON kept again. The OFF must stand: the switch, the value kept in the browser and the server's document. Condition
waits only, under the walks' hang backstop.
"""

from __future__ import annotations

import argparse
from pathlib import Path

from playwright.sync_api import Page, sync_playwright

import browser_waits
from discuss_browser import ROOT, check
from settings_echo_browser import (
    CONTEXTS, KEY, forget_key, held_value, new_context, open_page, serving, to_channel_view, wait_note, wait_switch,
)

# Before the reload (no `__reloaded` mark in this tab's session) no settings pass ever fires; after it, every 100 ms.
HELD_UNTIL_RELOAD = 'ms === 1750 ? (sessionStorage.getItem("__reloaded") ? 100 : null) : ms'


def walk(page: Page, base: str, label: str) -> list[str]:
    """One walk: ON agreed, OFF, a reload before any pass; the OFF must stand. Answers the reloaded page's timeline."""
    open_page(page, base, HELD_UNTIL_RELOAD)
    # The cloud voice on and agreed with the server first: the first pass seeds it, or the reader turns it on.
    if page.locator("#audio-source").get_attribute("aria-checked") != "true":
        page.click("#audio-source")
        wait_switch(page, "true")
    wait_note(page, "PUT agent answered")
    check(held_value(base) == "agent", f"{label}: the server does not hold the cloud voice before the reload: "
          f"{held_value(base)!r}")
    page.click("#audio-source")
    wait_switch(page, "false")
    before = [str(entry) for entry in page.evaluate("() => window.__echoLog")]
    check("PUT device answered" not in before, f"{label}: the change was pushed before the reload: {before}")
    page.evaluate("() => sessionStorage.setItem('__reloaded', '1')")
    page.reload(wait_until="load")
    to_channel_view(page)
    # The outcome, whichever comes first after the reloaded page's first read: the OFF pushed, or the ON kept again.
    page.wait_for_function(
        """() => {
          const log = window.__echoLog;
          const read = log.indexOf("GET - answered");
          if (read < 0) return false;
          return log.indexOf("PUT device answered", read) >= 0 || log.indexOf("kept agent", read) >= 0;
        }""", timeout=browser_waits.HANG_BACKSTOP_MS)
    timeline = [str(entry) for entry in page.evaluate("() => window.__echoLog")]
    said = f"{label}: before the reload {before}; after it {timeline}"
    kept = page.evaluate("(key) => localStorage.getItem(key)", KEY)
    check(kept == "device", f"the first read after the reload put {kept!r} back over the reader's change; {said}")
    check(page.locator("#audio-source").get_attribute("aria-checked") == "false",
          f"the switch shows the cloud voice after the reader turned it off and reloaded; {said}")
    check(held_value(base) == "device", f"the server ends at {held_value(base)!r}, not the reader's change; {said}")
    return timeline


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the vibe-talk server to walk (default: this checkout's release build)")
    args = parser.parse_args()
    with serving(args.binary, "settings-reload") as base, sync_playwright() as playwright:
        browser = playwright.chromium.launch()
        for label, width, height, phone in CONTEXTS:
            forget_key(base)
            context = new_context(browser, width, height, phone)
            timeline = walk(context.new_page(), base, label)
            print(f"settings reload: {label}: the change stood across the reload; timeline {timeline}", flush=True)
            context.close()
        browser.close()
    print("settings reload: desk and phone walks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
