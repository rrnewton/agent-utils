#!/usr/bin/env python3
"""Emoji and bare shorthand links where the number is known (`#3230`).

The real server renders bodies and reads the bridge file, so this walk serves
it with one configured, posts the owner's literal tag beside the emoji a
client may send and the bare forms, and measures the links on a phone and a
desk in both schemes. An unknown number stays dotted or ordinary words.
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
READ_TOKEN = "table-check-read-token-not-a-real-credential"
WRITE_TOKEN = "table-check-write-token-not-a-real-credential"
TEXT = ("Testing if it renders in my reply -- :thread:060 and 🧵060 and ✉️1847. "
        "Bare too: my 060, thread 060, reply 1847. Unknown: :thread:216 and my 216. "
        "Not references: my 0.9.5 and `🧵060`.")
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
        "() => document.getElementById('discord-log')?.textContent.includes('Testing if it renders')",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_timeout(400)
    found = page.evaluate("""() => {
      const row = [...document.querySelectorAll('#discord-log > li')]
        .find((r) => r.textContent.includes('Testing if it renders'));
      return {links: [...row.querySelectorAll('[data-shortref]')].map((a) => a.textContent),
              dotted: [...row.querySelectorAll('.shortref-unknown')].map((a) => a.textContent),
              words: row.textContent};
    }""")
    check(found["links"] == ["🧵060", "🧵060", "✉️1847", "my 060", "thread 060", "reply 1847"],
          f"{label}: {found}")
    check(found["dotted"] == ["🧵216"], f"{label}: {found}")
    check("my 216" in found["words"] and "my 0.9.5" in found["words"], f"{label}: {found}")
    if shots:
        page.screenshot(path=str(shots / f"{label}-short-refs.png"))
    print(f"short refs ({label}): six links, one dotted unknown, bare unknown plain")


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
    with tempfile.TemporaryDirectory(prefix="short-refs-check-") as tmp:
        work = Path(tmp)
        (work / "short-refs.json").write_text(json.dumps({
            "schema": "agentctl-short-refs/v1",
            "threads": [{"n": 60, "channel": CHANNEL, "root_ts": "1700000000.000100",
                         "root_message": "1700000000.000100"}],
            "messages": [{"n": 1847, "channel": CHANNEL, "message": "1700000050.000300",
                          "thread_root_ts": "1700000000.000100"}]}))
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "short-check-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            f'[render]\nshort_refs_files = ["{work}/short-refs.json"]\n')
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(
                server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN, {"text": TEXT})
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
