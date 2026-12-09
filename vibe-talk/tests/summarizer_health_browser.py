#!/usr/bin/env python3
"""Summariser health banner in real Chromium. `#1564 summarizer-loud-failure-and-fallback-chain`.

The fake API answers client-config with a degraded `summarizer_warning` naming the fallback
model in use. At phone (390x844) and desktop (1280x800): sign in, and the one persistent
health banner is visible and names the model; a healthy config shows no banner. The banner
is one line tall while collapsed, its Details disclosure opens inline, and its dismiss
button hides it for the session; a different trouble after dismissal shows it again. No page
error at any step. Pass --screenshots DIR to keep a PNG of each state.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import offline_cache_browser as fixture
from offline_cache_browser import TOKEN, FakeApi, Json, handler_for
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType

WARNING = (
    "using muse-spark-1.4-internal for message: "
    "small-elk-internal failed: the AI gateway could not be reached"
)
BLOCKED_WARNING = (
    "summaries blocked: the AI gateway requires an agent identity for this request "
    "(HTTP 403: blocked by AI Gateway agentic identity enforcement, rule "
    "prod_user_devserver_storm, calling product: vibe-talk)"
)
ONE_LINE_MAX_PX = 60
SIZES = (
    ("phone-390", 390, 844, True),
    ("desk-1280", 1280, 800, False),
)


class HealthApi(FakeApi):
    """Client-config degraded, naming the fallback model."""

    warning: str = WARNING

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "summarizer_warning": self.warning}


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--browser-executable",
        default=os.environ.get("VIBE_TALK_CHROMIUM"),
        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)",
    )
    parser.add_argument(
        "--web-root",
        type=Path,
        default=fixture.WEB_ROOT,
        help="directory holding the page to serve",
    )
    parser.add_argument("--screenshots", type=Path, help="directory to write PNGs into")
    parser.add_argument("--theme", choices=("dark", "light"), default="dark",
                        help="colour scheme to walk in (default: dark)")
    return parser.parse_args()


def check(condition: bool, why: str) -> None:
    if not condition:
        raise AssertionError(why)


def walk(chromium: "BrowserType", args: argparse.Namespace, label: str,
         width: int, height: int, mobile: bool, api: FakeApi, degraded: bool = True) -> str:
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}/"
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-health-") as profile:
            context = chromium.launch_persistent_context(
                profile,
                headless=True,
                executable_path=args.browser_executable,
                viewport={"width": width, "height": height},
                is_mobile=mobile,
                has_touch=mobile,
                color_scheme=args.theme,
            )
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0] if context.pages else context.new_page()
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(url, wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
            if not degraded:
                # `#2873 vibe-talk-summarizer-health-walk-stale`: the healthy half the
                # docstring always claimed. Rows on screen prove client-config was read.
                page.wait_for_selector("#discord-log > li[data-id]", timeout=30_000)
                check(bool(page.evaluate(
                    "() => document.getElementById('summarizer-health-banner').hidden")),
                    f"{label}: a healthy server showed the health banner")
                check(not errors, f"{label}: page errors: {errors}")
                context.close()
                return f"{label}: no health banner on a healthy server"
            # Wait on the condition (banner state follows client-config), never a budget.
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                shown = page.evaluate(
                    "() => { const b = document.getElementById('summarizer-health-banner');"
                    " return b && !b.hidden; }"
                )
                if shown:
                    break
                page.wait_for_timeout(50)
            text = page.evaluate(
                "() => document.getElementById('summarizer-health-detail').textContent"
            )
            check(str(text) == "Summaries may be incomplete",
                  f"{label}: banner detail is not the short warning: {text!r}")
            full = page.evaluate(
                "() => document.getElementById('summarizer-health-full-text').textContent"
            )
            check("muse-spark-1.4-internal" in str(full),
                  f"{label}: banner does not name the model in use: {full!r}")
            # One line tall while collapsed: the banner box holds a single
            # row, and the short text itself does not wrap to a second line.
            geometry = page.evaluate(
                "() => { const b = document.getElementById('summarizer-health-banner');"
                " const d = document.getElementById('summarizer-health-detail');"
                " const x = document.getElementById('summarizer-health-dismiss');"
                " const br = b.getBoundingClientRect();"
                " const xr = x ? x.getBoundingClientRect() : null;"
                " return {banner_h: br.height, banner_right: br.right,"
                " detail_h: d.getBoundingClientRect().height,"
                " dismiss_right: xr ? xr.right : null,"
                " dismiss_label: x ? x.getAttribute('aria-label') : null}; }"
            )
            check(float(geometry["banner_h"]) <= ONE_LINE_MAX_PX,
                  f"{label}: collapsed banner is {geometry['banner_h']}px tall, not one line")
            check(float(geometry["detail_h"]) <= 26,
                  f"{label}: banner short text wraps past one line: {geometry['detail_h']}px")
            check(geometry["dismiss_right"] is not None
                  and float(geometry["banner_right"]) - float(geometry["dismiss_right"]) <= 12,
                  f"{label}: dismiss button is not at the banner's right edge: {geometry}")
            check(bool(geometry["dismiss_label"]),
                  f"{label}: dismiss button has no aria-label")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-{args.theme}-health-banner.png"))
                page.screenshot(path=str(args.screenshots / f"{label}-{args.theme}-banner-collapsed.png"))
            # Details opens inline below the one-line header; the reader
            # holds its place across the open (#2831 holdingReader).
            page.wait_for_selector("#discord-log > li[data-id]", timeout=30_000)
            row_top = "() => document.querySelector('#discord-log > li[data-id]')" \
                      ".getBoundingClientRect().top"
            before = float(page.evaluate(row_top))
            page.click("#summarizer-health-full > summary")
            page.wait_for_timeout(100)
            after = float(page.evaluate(row_top))
            check(abs(after - before) <= 0.5,
                  f"{label}: opening Details moved the first row {before} -> {after}")
            if args.screenshots:
                page.screenshot(
                    path=str(args.screenshots / f"{label}-{args.theme}-health-details.png"))
            expanded = page.evaluate(
                "() => { const t = document.getElementById('summarizer-health-full-text');"
                " const r = t.getBoundingClientRect();"
                " return r.height > 0 && getComputedStyle(t).visibility !== 'hidden'; }"
            )
            check(bool(expanded), f"{label}: Details did not open the full reason")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-{args.theme}-banner-expanded.png"))
            # The X dismisses for this session and this trouble.
            page.click("#summarizer-health-dismiss")
            page.wait_for_timeout(100)
            hidden = page.evaluate(
                "() => document.getElementById('summarizer-health-banner').hidden"
            )
            check(bool(hidden), f"{label}: dismiss button did not hide the banner")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-{args.theme}-banner-dismissed.png"))
            # A reload keeps the stored token, so the page returns signed
            # in; wait for the banner's own rendered state instead: the
            # dismissal stands when the banner is hidden and its marker
            # (#2720) stands in its place.
            page.reload(wait_until="load")
            deadline = time.monotonic() + 30
            still_hidden = False
            while time.monotonic() < deadline:
                state = page.evaluate(
                    "() => { const b = document.getElementById('summarizer-health-banner');"
                    " const m = document.getElementById('summarizer-health-marker');"
                    " return {hidden: b.hidden, marker: !m.hidden}; }"
                )
                if state["hidden"] and state["marker"]:
                    still_hidden = True
                    break
                page.wait_for_timeout(50)
            check(still_hidden,
                  f"{label}: dismissed banner came back on reload in the same session")
            # A different trouble is a new banner: dismissal is per-reason.
            assert isinstance(api, HealthApi)
            api.warning = BLOCKED_WARNING
            page.reload(wait_until="load")
            deadline = time.monotonic() + 30
            back = False
            while time.monotonic() < deadline:
                back = bool(page.evaluate(
                    "() => !document.getElementById('summarizer-health-banner').hidden"
                ))
                if back:
                    break
                page.wait_for_timeout(50)
            check(back, f"{label}: a new trouble did not re-show the dismissed banner")
            blocked_text = page.evaluate(
                "() => document.getElementById('summarizer-health-detail').textContent"
            )
            check(str(blocked_text) == "Summaries blocked",
                  f"{label}: re-shown banner is not the blocked wording: {blocked_text!r}")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-{args.theme}-banner-blocked.png"))
            check(not errors, f"{label}: page errors: {errors}")
            context.close()
    finally:
        server.shutdown()
    return f"{label}: health banner names the model in use"


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, mobile in SIZES:
            report.append(
                walk(playwright.chromium, args, label, width, height, mobile, HealthApi())
            )
            report.append(
                walk(playwright.chromium, args, label, width, height, mobile, FakeApi(),
                     degraded=False)
            )
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
