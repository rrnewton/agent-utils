#!/usr/bin/env python3
"""A table flattened into a code block draws as a table (`#3227`).

The real server renders bodies, so this walk serves it (fake chat upstream)
and posts the owner's block with its column starts exact — the second column
at character 540, the header 665 long — then measures the drawn table on a
phone and a desk in both schemes. A folded code block wraps, so before this
the padding alone was screens of blank lines. Names are scrubbed; the shape
is exact. The walk posts three of the five rows, because the fake Discord
splits a post at 2,000 characters and the whole block is 3,300; the Rust
test holds all five, and the drawn table is the same either way.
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
STARTS = [0, 540, 566, 592, 608, 626, 649]
ROWS = [['Repo', 'Commit', 'Pipeline files', 'Step fragments', '.steps manifests', 'Other YAML', 'Hosted workflows'], ['widgets', '74d3feb5 (PR 48551 head)', '17', '168', '23', '1', 'not counted'], ['image', 'e941f817', '3', '30', '3', '0', '0'], ['browser-image', 'bc859d6c', '0', '0', '0', '1', '0'], ['stage0', '2186e0bf', '0', '0', '0', '6', '0']]
TABLE = "```\n" + "\n".join(
    "".join(cell.ljust((STARTS[i + 1] - STARTS[i]) if i + 1 < len(STARTS) else len(cell))
            for i, cell in enumerate(row)) for row in ROWS[:3]) + "\n```"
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
        "() => document.getElementById('discord-log')?.textContent.includes('widgets')",
        timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_timeout(400)
    found = page.evaluate("""() => {
      const row = [...document.querySelectorAll('#discord-log > li')]
        .find((r) => r.textContent.includes('widgets'));
      const table = row.querySelector('table');
      return {
        pre: row.querySelectorAll('pre').length,
        cells: table ? [...table.rows].map((r) => [...r.cells].map((c) => c.textContent)) : [],
        rowHeight: Math.round(row.getBoundingClientRect().height),
        tableHeight: table ? Math.round(table.getBoundingClientRect().height) : 0,
        scrolls: table ? table.scrollWidth > table.clientWidth : false,
        pastScreen: table ? table.getBoundingClientRect().right > innerWidth + 1 : true,
        folded: row.getAttribute('data-collapsed'),
      };
    }""")
    check(found["pre"] == 0, f"{label}: the code block survived: {found}")
    check(found["cells"] == ROWS[:3], f"{label}: cells {found['cells']}")
    check(not found["pastScreen"], f"{label}: the table widened the row past the screen: {found}")
    # Six drawn rows, not the screens of wrapped padding the fold used to make.
    check(found["rowHeight"] < 420, f"{label}: the row is {found['rowHeight']}px tall: {found}")
    if "phone" in label:
        check(found["scrolls"], f"{label}: the table doesn't scroll inside its row: {found}")
    if shots:
        page.screenshot(path=str(shots / f"{label}-code-table.png"))
    print(f"code table ({label}): 7x3 table, row {found['rowHeight']}px, "
          f"table {found['tableHeight']}px, folded={found['folded']}, scrolls={found['scrolls']}")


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
    with tempfile.TemporaryDirectory(prefix="code-table-check-") as tmp:
        work = Path(tmp)
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "table-check-bot-token-never-sent"\n'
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
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN, {"text": TABLE})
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
