#!/usr/bin/env python3
"""Emoji, bare and full Discord links where the number is known (`#3230`, `#3510`).

The real server renders bodies, and the snapshot reaches it the way a
bridge's does: pushed through `/api/v1/live/short-refs` into the received
directory, after the first page is already open on the whole external
address. A message posted then brings the next read, and the open page turns
the whole address short with no reload. Whether that read is a delta
or a newest page carrying the rows again is the server's cache state
to decide, so this walk doesn't claim the catch-up; the page suite
pins the delta, saved and older-than-window shapes, where the fixture
can say exactly what a read carried. The walk posts the owner's literal tag beside the emoji a
client may send and the bare forms, and measures the links on a phone and
a desk in both schemes. An unknown number stays dotted or ordinary words.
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
INGEST_TOKEN = "table-check-ingest-token-not-a-real-credential"
THREAD = "1581805555037638708"
MESSAGE = "1581807588520099933"
FULL = f"https://discord.com/channels/1538907155300745000/{THREAD}/{MESSAGE}"
TEXT = ("Testing if it renders in my reply -- :thread:060 and 🧵060 and ✉️942. "
        "Bare too: my 060, thread 060, reply 942. Unknown: :thread:216 and my 216. "
        "Not references: my 0.9.5 and `🧵060`.")
# Owner 178 (#3510): the emoji, with its space, beside Discord's full
# thread link, whose channel segment is the thread itself.
DISCORD_TEXT = f"Discord citation ✉️ 942 and the full link {FULL} and [✉️942]({FULL})."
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


def push_snapshot(base: str) -> None:
    """One bridge snapshot, in the record shape agentctl's publisher queues."""
    answer = call(base, "POST", "/api/v1/live/short-refs", INGEST_TOKEN, {
        "schema": "agentctl.chat-event.v1",
        "event_id": "short_refs.snapshot:123e4567-e89b-42d3-a456-426614174000",
        "kind": "short_refs.snapshot", "at": "2026-12-29T10:00:00.000Z",
        "bridge": "lane-a", "channel_id": CHANNEL,
        "revision": "sha256:" + "a" * 64,
        "document": {"schema": "agentctl-short-refs/v1",
                     "threads": [{"n": 60, "channel": CHANNEL, "root_ts": THREAD,
                                  "root_message": THREAD}],
                     "messages": [{"n": 942, "channel": CHANNEL, "message": MESSAGE,
                                   "thread_root_ts": THREAD}]}})
    check(answer == {"accepted": True, "changed": True}, f"the snapshot push: {answer}")


def walk(page: Page, base: str, label: str, shots: Path | None, first: bool = False) -> None:
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)});"
        " localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    bodies_asks: list[str] = []
    page.on("request", lambda req: bodies_asks.append(req.url)
            if req.method == "POST" and "/rendered-bodies" in req.url else None)
    page.goto(base + "/", wait_until="load")
    page.wait_for_function(
        "() => document.getElementById('discord-log')?.textContent.includes('Testing if it renders')",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_timeout(400)
    if first:
        # No snapshot yet, and no thread this server has read: the whole
        # Discord address stands, external, exactly as the owner saw it.
        before = page.evaluate("""() => {
          const row = [...document.querySelectorAll('#discord-log > li')]
            .find((r) => r.textContent.includes('Discord citation'));
          return {words: row.textContent,
                  inApp: [...row.querySelectorAll('a[data-msg]')].filter((a) => a.hasAttribute('data-in-app')).length};
        }""")
        check(FULL in before["words"] and before["inApp"] == 0,
              f"{label}: the premise isn't the external address: {before}")
        if shots:
            page.screenshot(path=str(shots / f"{label}-before-snapshot.png"))
        push_snapshot(base)
        # Somebody posts, which brings the next read. Only its render
        # stamp says the rows above the new message are old.
        call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
             {"text": "posted after the snapshot landed"})
        page.wait_for_function(
            """() => {
              const row = [...document.querySelectorAll('#discord-log > li')]
                .find((r) => r.textContent.includes('Discord citation'));
              return row && row.textContent.includes('✉️942')
                && !row.textContent.includes('discord.com/channels');
            }""", timeout=browser_waits.HANG_BACKSTOP_MS)
        # Not asserted: whether that read is a delta or a newest page
        # carrying these rows again is the server's cache state to
        # decide, and the page suite pins the delta and older-than-window
        # shapes where the fixture can say what a read carried.
        print(f"short refs ({label}): rendered-bodies asks {len(bodies_asks)}")
    found = page.evaluate("""() => {
      const row = [...document.querySelectorAll('#discord-log > li')]
        .find((r) => r.textContent.includes('Testing if it renders'));
      return {links: [...row.querySelectorAll('[data-shortref]')].map((a) => a.textContent),
              dotted: [...row.querySelectorAll('.shortref-unknown')].map((a) => a.textContent),
              words: row.textContent};
    }""")
    check(found["links"] == ["🧵060", "🧵060", "✉️942", "my 060", "thread 060", "reply 942"],
          f"{label}: {found}")
    check(found["dotted"] == ["🧵216"], f"{label}: {found}")
    check("my 216" in found["words"] and "my 0.9.5" in found["words"], f"{label}: {found}")
    discord = page.evaluate("""() => {
      const row = [...document.querySelectorAll('#discord-log > li')]
        .find((r) => r.textContent.includes('Discord citation'));
      return {links: [...row.querySelectorAll('a[data-msg]')].map((a) => ({
                text: a.textContent, mark: a.getAttribute('data-msg'),
                short: a.getAttribute('data-shortref'), inApp: a.hasAttribute('data-in-app'),
                href: a.getAttribute('href')})),
              words: row.textContent};
    }""")
    mark = f"discord:{CHANNEL}:{MESSAGE}:{THREAD}"
    check([link["text"] for link in discord["links"]] == ["✉️ 942", "✉️942", "✉️942"],
          f"{label}: {discord}")
    check(all(link["mark"] == mark and link["short"] == "email" and link["inApp"]
              for link in discord["links"]), f"{label}: {discord}")
    check(discord["links"][1]["href"] == FULL, f"{label}: {discord}")
    check(FULL not in discord["words"], f"{label}: {discord}")
    if shots:
        page.screenshot(path=str(shots / f"{label}-short-refs.png"))
    print(f"short refs ({label}): six links, one dotted unknown, bare unknown plain, "
          "and the full Discord thread link as ✉️942 in the app")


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
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "short-check-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            f'[ingest]\ntoken = "{INGEST_TOKEN}"\n'
            f'[render]\nshort_refs_received_dir = "{work}/received"\n')
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(
                server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN, {"text": TEXT})
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                 {"text": DISCORD_TEXT})
            with sync_playwright() as pw:
                browser = pw.chromium.launch()
                for at, (label, width, height, scheme, touch) in enumerate(SIZES):
                    context = browser.new_context(
                        viewport={"width": width, "height": height}, has_touch=touch,
                        is_mobile=touch, color_scheme="light" if scheme == "light" else "dark")
                    browser_waits.hot_host_timeouts(context)
                    walk(context.new_page(), base, label, args.screenshots, first=at == 0)
                    context.close()
                browser.close()
            return 0
        finally:
            server.terminate()


if __name__ == "__main__":
    raise SystemExit(main())
