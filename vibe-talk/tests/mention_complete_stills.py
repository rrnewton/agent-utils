#!/usr/bin/env python3
"""Evidence stills for mention completion (`#2859 vibe-talk-composer-at-autocomplete`).

The screenshot matrix the owner-UI fast track asks for: phone and desk, light and dark,
keyboard open and closed on the phone, Discuss open beside the composer — each shot a
state the browser walk asserts (popup open with its rows, a pick written, the sent
mention drawn as its named link), never a state only posed for the camera. BUILD.txt
names the commit and the page-build assets the shots show. Condition waits only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import CHANNEL, TOKEN, Json, check, handler_for
import browser_waits
from mention_complete_browser import POPUP_OPEN, POPUP_SHUT, MentionCompleteApi, until

if TYPE_CHECKING:
    from playwright.sync_api import Page

ROOT = Path(__file__).resolve().parent.parent

WINDOW = {"count": 3, "unread_count": 1, "read_count": 2,
          "from_id": "200", "through_id": "202", "truncated": False, "noise_hidden": 0}
STAMP = {"context_ms": 120, "model_ms": 900, "first_token_ms": None,
         "total_ms": 1050, "input_tokens": None, "output_tokens": None,
         "input_chars": 4200, "output_chars": 48}
SUMMARY = {
    "backend": "fake", "model": "fake-model", "view": "flat",
    "since_ms": None, "created_ms": 1760000000000,
    "window": WINDOW, "covered_ids": ["200", "201"], "markable_ids": ["200", "201"],
    "cited_ids": [], "fresh_ids": [],
    "footer_links": [
        {"id": "200", "label": "09:51 · Ada Lovelace", "thread_id": None},
        {"id": "201", "label": "09:52 · Bo", "thread_id": None},
    ],
    "text": "## Progress\nAda asked Cy about the rollout; Bo reported it green.",
    "text_html": "<h2>Progress</h2><p>Ada asked Cy about the rollout; Bo reported it green.</p>",
    "unknown_terms": [], "stamp": STAMP,
}


class StillsApi(MentionCompleteApi):
    """The scene's fake, with Discuss available and its reads answered."""

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "discuss_available": True}

    def extra_get(self, path: str, query: dict[str, list[str]]) -> tuple[int, Json] | None:
        if path.endswith("/catchup/record"):
            return 200, {"exists": True, "thread_id": None, "current_summary": SUMMARY,
                         "timeline": [{"kind": "summary", "summary": SUMMARY}],
                         "staleness": None}
        if path.endswith("/catchup/preview"):
            return 200, {"channel": {"id": CHANNEL, "label": "lead team"},
                         "thread_id": None, "view": "flat", "window": WINDOW,
                         "unread": [{"id": "200", "at_ms": 1760000000000,
                                     "label": "09:51 · Ada Lovelace"}]}
        return super().extra_get(path, query)

    def post(self, path: str, body: Json) -> tuple[int, Json]:
        if path.endswith("/catchup") or path.endswith("/catchup/update"):
            return 200, {
                "thread_id": None, "view": "flat", "window": WINDOW,
                "unread_ids": ["200"], "markable_ids": ["200", "201"],
                "footer_links": SUMMARY["footer_links"],
                "text": SUMMARY["text"], "text_html": SUMMARY["text_html"],
                "fresh_ids": [], "backend": "fake", "model": "fake-model",
                "stamp": STAMP, "turns": [],
            }
        return super().post(path, body)


def write_build_stamp(folder: Path) -> None:
    """BUILD.txt: the commit, and the page-build assets the shots show, by name and hash."""
    def git(*argv: str) -> str:
        return subprocess.run(["git", "-C", str(ROOT.parent), *argv],
                              capture_output=True, text=True).stdout.strip() or "unknown"

    web_root = Path(fixture.WEB_ROOT)
    manifest = web_root / "assets.json"
    assets = json.loads(manifest.read_text(encoding="utf-8")) if manifest.is_file() else {}
    names = sorted(
        name for name in assets.get("files", assets)
        if isinstance(name, str) and (name.endswith(".js") or name.endswith(".css"))
    ) if isinstance(assets, dict) else []
    if not names:
        names = sorted(p.name for p in web_root.glob("voice.*.js")) + \
            sorted(p.name for p in web_root.glob("voice.*.css"))
    digest = hashlib.sha256(manifest.read_bytes()).hexdigest() if manifest.is_file() else "unknown"
    page_build = str(assets.get("page_build", "unknown")) if isinstance(assets, dict) else "unknown"
    (folder / "BUILD.txt").write_text(
        f"commit {git('rev-parse', 'HEAD')}\n"
        f"commit-date {git('log', '-1', '--format=%cI', 'HEAD')}\n"
        f"page-build {page_build}\n"
        f"assets {' '.join(names) if names else 'unknown'}\n"
        f"assets.json sha256 {digest}\n",
        encoding="utf-8",
    )


def shot(page: Page, folder: Path, name: str) -> None:
    page.screenshot(path=str(folder / f"{name}.png"))


def shrink_keyboard(page: Page) -> None:
    """Stand the visual viewport shrunk, as a keyboard standing up leaves it."""
    shrunk = page.evaluate("""() => {
      const fake = new EventTarget();
      fake.height = 460; fake.offsetTop = 0; fake.pageTop = 0; fake.scale = 1;
      fake.width = window.innerWidth;
      try {
        Object.defineProperty(window, 'visualViewport', { value: fake, configurable: true });
      } catch (_error) { return false; }
      return window.visualViewport === fake;
    }""")
    check(bool(shrunk), "the simulated visual viewport could not be stood in")
    page.evaluate("""() => {
      document.getElementById('reply-text').focus({ preventScroll: true });
      document.getElementById('channel-compose-text').focus({ preventScroll: true });
    }""")


def open_discuss(page: Page) -> None:
    if page.locator("#discuss-panel").is_visible():
        return
    if page.locator("#discuss-open").is_visible():
        page.click("#discuss-open")
    else:
        page.click("#action-menu-open")
        page.wait_for_selector("#discuss-menu-open", state="visible",
                               timeout=browser_waits.HANG_BACKSTOP_MS)
        page.click("#discuss-menu-open")
    page.wait_for_selector("#discuss-panel", state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)


def capture(page: Page, folder: Path, regime: str, scheme: str, touch: bool) -> None:
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 3",
          "the channel did not open with its three messages")
    box = page.locator("#channel-compose-text")
    base = f"{regime}-{scheme}"
    box.click()
    page.keyboard.type("hi @")
    until(page, POPUP_OPEN, "the popup did not open on @")
    shot(page, folder, f"{base}-popup-open")
    if touch:
        shrink_keyboard(page)
        until(page, POPUP_OPEN, "the popup did not stand with the keyboard up")
        placed = page.evaluate("""() => {
          const popup = document.getElementById('mention-popup').getBoundingClientRect();
          return { bottom: popup.bottom, left: popup.left, right: popup.right };
        }""")
        check(placed["bottom"] <= 461,
              f"the popup stands under the simulated keyboard's top: {placed}")
        shot(page, folder, f"{base}-popup-keyboard")
        page.reload(wait_until="load")
        browser_waits.sign_in_if_asked(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
        until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 3",
              "the channel did not reopen after the keyboard shot")
        box.click()
        page.keyboard.press("End")
        until(page, POPUP_OPEN, "the popup did not reopen in the restored draft")
    page.keyboard.type("a")
    until(page, "() => document.getElementById('mention-popup').children.length === 1",
          "the rows did not narrow to one match")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value.endsWith('@Ada Lovelace ')",
          "the pick did not write @Name")
    until(page, POPUP_SHUT, "the popup stayed open after the pick")
    shot(page, folder, f"{base}-picked")
    page.keyboard.press("Enter")
    until(page, "() => document.querySelectorAll('#discord-log a.mention').length >= 1",
          "the sent mention did not draw as a link")
    shot(page, folder, f"{base}-sent")
    open_discuss(page)
    box.click()
    page.keyboard.type("@b")
    until(page, POPUP_OPEN, "the popup did not open beside Discuss")
    shot(page, folder, f"{base}-discuss-popup")


def run(chromium: object, args: argparse.Namespace, folder: Path,
        regime: str, scheme: str, width: int, height: int, touch: bool) -> None:
    api = StillsApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-mention-stills-") as profile:
            context = chromium.launch_persistent_context(  # type: ignore[attr-defined]
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme=scheme,
                device_scale_factor=2.625 if touch else 1, is_mobile=touch, has_touch=touch)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            capture(page, folder, regime, scheme, touch)
            check(not errors, f"{regime} {scheme}: the page threw: {errors}")
            context.close()
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--screenshots", type=Path, required=True,
                        help="folder the stills and BUILD.txt are written to")
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    args = parser.parse_args()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    folder = args.screenshots
    folder.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as playwright:
        for scheme in ("dark", "light"):
            run(playwright.chromium, args, folder, "phone", scheme, 412, 915, True)
            run(playwright.chromium, args, folder, "desk", scheme, 1280, 800, False)
    write_build_stamp(folder)
    shots = sorted(p.name for p in folder.glob("*.png"))
    print(f"mention_complete_stills: {len(shots)} shots in {folder}")
    for name in shots:
        print(f"  {name}")
    print("mention_complete_stills: PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
