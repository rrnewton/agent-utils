#!/usr/bin/env python3
"""A !who tree keeps every level in the page (`#3223 vibe-talk-who-nested-bullets`).

The real server renders bodies, so this walk serves it (fake chat upstream),
posts the bridge's !who in the shape the cache holds it — four levels, four
spaces a level, the third level's bullet wearing U+FE0E — and measures the
drawn indents on a phone and a desk in both schemes. Names are neutralised,
as the client-name check wants; the shape is exact.
"""

from __future__ import annotations

import argparse
import json
import socket
import subprocess
import tempfile
import urllib.request
from pathlib import Path

from playwright.sync_api import Page, sync_playwright

import browser_waits

ROOT = Path(__file__).resolve().parent.parent
CHANNEL = "100000000000000001"
READ_TOKEN = "who-check-read-token-not-a-real-credential"
WRITE_TOKEN = "who-check-write-token-not-a-real-credential"
WHO = (
    "[chat bridge] NOTICE: _Sub-agents of coord-a (host-a) — 44 agent(s)_\n"
    "• _coord-a (41 reports) — claude/unknown — unverified · pinned_\n"
    "    ◦ _lead-a (14 reports) — claude/unknown — unverified · pinned_\n"
    "        ▪︎ _caching — claude/unknown — idle_\n"
    "        ▪︎ repos (8 reports) — muse/preview — idle · pinned\n"
    "            • debs — muse/preview — idle\n"
    "            • kernel — muse/preview — idle\n"
    "    ◦ _seats (8 reports) — claude/unknown — unverified · pinned_\n"
    "        ▪︎ fold2 — muse/preview — idle")
SIZES = (("phone-412-dark", 412, 915, "dark", True), ("phone-412-light", 412, 915, "light", True),
         ("desk-1280-dark", 1280, 800, "dark", False), ("desk-1280-light", 1280, 800, "light", False))


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def call(base: str, method: str, path: str, token: str, body: dict[str, object] | None = None) -> object:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method)
    req.add_header("Authorization", f"Bearer {token}")
    if data:
        req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=15) as res:
        return json.loads(res.read() or b"null")


def walk(page: Page, base: str, label: str, shots: Path | None) -> None:
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)});"
        " localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    page.goto(base + "/", wait_until="load")
    page.wait_for_function(
        "() => document.getElementById('discord-log')?.textContent.includes('coord-a')",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.evaluate("""() => { const row = [...document.querySelectorAll('#discord-log > li')]
      .find((r) => r.textContent.includes('coord-a'));
      row.querySelector('.body, .msg-body, p')?.click(); }""")
    page.wait_for_timeout(400)
    found = page.evaluate("""() => {
      const row = [...document.querySelectorAll('#discord-log > li')]
        .find((r) => r.textContent.includes('coord-a'));
      const items = [...row.querySelectorAll('li')].map((li) => {
        let depth = 0, node = li;
        while (node && node !== row) { if (node.tagName === 'UL') depth += 1; node = node.parentElement; }
        return {text: li.childNodes[0]?.textContent?.trim().slice(0, 24), depth,
                left: Math.round(li.getBoundingClientRect().left)};
      });
      return {items, words: row.textContent};
    }""")
    items = found["items"]
    check(len(items) == 8, f"{label}: {len(items)} items, not eight agents: {items}")
    depths = [one["depth"] for one in items]
    check(depths == [1, 2, 3, 3, 4, 4, 2, 3], f"{label}: depths {depths}: {items}")
    lefts: dict[int, int] = {}
    for one in items:
        lefts.setdefault(one["depth"], one["left"])
    check(lefts[1] < lefts[2] < lefts[3] < lefts[4],
          f"{label}: the drawn indents don't step in: {lefts}")
    check("▪" not in found["words"], f"{label}: a typed bullet survived into the words")
    if shots:
        page.screenshot(path=str(shots / f"{label}-who-tree.png"))
    print(f"who bullets ({label}): eight agents at depths {depths}, indents "
          f"{[lefts[d] for d in (1, 2, 3, 4)]}px")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="who-bullets-check-") as tmp:
        work = Path(tmp)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "who-check-bot-token-never-sent"\n'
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
            browser_waits.wait_for_server(
                server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN, {"text": WHO})
            with sync_playwright() as pw:
                browser = pw.chromium.launch()
                for label, width, height, scheme, touch in SIZES:
                    context = browser.new_context(
                        viewport={"width": width, "height": height}, has_touch=touch,
                        is_mobile=touch, color_scheme="light" if scheme == "light" else "dark")
                    browser_waits.hot_host_timeouts(context)
                    walk(context.new_page(), base, label, args.screenshots)
                    context.close()
                browser.close()
            return 0
        finally:
            server.terminate()


if __name__ == "__main__":
    raise SystemExit(main())
