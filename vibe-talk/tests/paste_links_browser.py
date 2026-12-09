#!/usr/bin/env python3
"""A paste link in a message opens in the in-app reader (`#2820`).

The owner, on mobile: paste links posted through the chat bridge left the app
for the phone's browser, where the internal address does not load, though the
same pastes opened from the Documents list. The renderer recognised documents
with an empty paste-prefix list, so no paste anchor ever carried `data-doc`.

Against the REAL server (fake chat upstream only): a bridge-shaped bullet
message with Markdown paste links under the configured prefix (a made-up host;
the real prefixes live in deployment configuration), the fold registering them,
then a tap at 393x852 with real touch and a click at 1280x800. The assertions
prove what screenshots cannot: the anchor carries `data-doc="paste:…"` with
its href untouched, no request ever leaves for the paste host, the reader
shows the fetched content, and Back returns to the channel with the linking
message in place. Screenshots show the surface those facts stand on.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import tempfile
import time
from pathlib import Path
from typing import cast

import browser_waits
from documents_browser import CHANNEL, HANG_BACKSTOP_MS, READ_TOKEN, ROOT, WRITE_TOKEN, call, check, free_port

PASTE = "https://paste.example/intern/paste/P123456/"
OTHER = "https://paste.example/intern/paste/P234567/"
BODY = "# Paste report\n\nThe fetched paste content, in the app at last.\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None)
    args = parser.parse_args()
    from playwright.sync_api import sync_playwright
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="paste-links-") as tmp:
        work = Path(tmp)
        (work / "P123456").write_text(BODY)
        (work / "P234567").write_text(BODY)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "paste-links-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            '[documents]\n'
            'paste_url_prefixes = ["https://paste.example/intern/paste/"]\n'
            'paste_command = ["/bin/cat", "--", "{}"]\n')
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(
                server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                 {"text": f"Reports:\n• [{PASTE}]({PASTE})\n• [{OTHER}]({OTHER})"})
            deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
            while True:
                call(base, "GET", f"/api/v1/channels/{CHANNEL}/page?limit=10&render=html", WRITE_TOKEN)
                docs = cast(list[dict[str, object]],
                            call(base, "GET", "/api/v1/documents?limit=10", READ_TOKEN)["documents"])
                if any(d.get("key") == "paste:P123456" for d in docs):
                    break
                check(time.monotonic() < deadline, f"the fold never registered the paste: {docs}")
                time.sleep(0.5)
            with sync_playwright() as pw:
                browser = pw.chromium.launch()
                for name, width, height, touch in (("phone", 393, 852, True),
                                                   ("desktop", 1280, 800, False)):
                    ctx = browser.new_context(viewport={"width": width, "height": height},
                                              has_touch=touch, is_mobile=touch)
                    browser_waits.hot_host_timeouts(ctx)
                    page = ctx.new_page()
                    external: list[str] = []
                    page.on("request", lambda r: external.append(r.url)
                            if "paste.example" in r.url else None)
                    errors: list[str] = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    page.add_init_script(
                        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
                    page.goto(f"{base}/?c={CHANNEL}&v=all", wait_until="load")
                    link = page.locator(f'#discord-log a[href="{PASTE}"]')
                    link.wait_for(state="visible", timeout=HANG_BACKSTOP_MS)
                    check(link.get_attribute("data-doc") == "paste:P123456",
                          f"{name}: the paste anchor carries {link.get_attribute('data-doc')!r}, "
                          "not the reader mark")
                    link.scroll_into_view_if_needed()
                    if args.screenshots:
                        args.screenshots.mkdir(parents=True, exist_ok=True)
                        page.screenshot(path=str(args.screenshots / f"paste-{name}-message.png"))
                    if touch:
                        link.tap()
                    else:
                        link.click()
                    page.wait_for_function(
                        "() => !document.getElementById('docs-reader').hidden",
                        timeout=HANG_BACKSTOP_MS)
                    page.wait_for_selector("#doc-body h1", timeout=HANG_BACKSTOP_MS)
                    check("Paste report" in (page.text_content("#doc-body") or ""),
                          f"{name}: the reader did not render the fetched paste")
                    check(not external, f"{name}: a request left for the paste host: {external}")
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots / f"paste-{name}-reader.png"))
                    page.go_back()
                    page.wait_for_function(
                        "() => !document.getElementById('pane-discord').hidden",
                        timeout=HANG_BACKSTOP_MS)
                    page.wait_for_function(
                        """() => {
                          const link = document.querySelector('#discord-log a[data-doc="paste:P123456"]');
                          const root = document.getElementById('scroll-area');
                          if (!link || !root) return false;
                          const at = link.getBoundingClientRect();
                          const within = root.getBoundingClientRect();
                          return at.bottom > within.top && at.top < within.bottom;
                        }""", timeout=HANG_BACKSTOP_MS)
                    check(not errors, f"page errors at {name}: {errors}")
                    print(f"paste links ({name}): marked, reader in-app, no external request, Back in place")
                    ctx.close()
        finally:
            server.terminate()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
