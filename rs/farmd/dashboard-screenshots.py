#!/usr/bin/env python3
"""Screenshots of the farmd dashboard against its fixtures (#3105).

Headless Chromium through Playwright, the real binary, the
checked-in fixtures, and no farm anywhere. Each shot asserts the
panels it expects before it saves, because a blank picture
shouldn't pass for a screenshot, and the token never reaches a
filename or a log. The last shots kill the server under a loaded
page: the success path alone can't show whether a dead dashboard
leaves a green page, and that banner is the page's honesty story.

    rs/farmd/dashboard-screenshots.py --farmd rs/target/debug/farmd \
        --out /tmp/farmd-shots

Not part of validation: a browser run is heavy, and the Rust tests
already prove the guards and the model. This is for looking at the
page, which is the one thing tests can't do. Run it when no gate is
running, and then actually open the pictures.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import subprocess
import sys
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from playwright.sync_api import Browser, ConsoleMessage, Page, ViewportSize

FIXTURES = {
    "busy": ["3 running, 5 queued", "GPU caps: unavailable", "attempts"],
    "degraded": ["protected-jobs-waiting", "local-governor-stale", "storage-near-cap"],
    "down": ["backend-unreachable", "CPU cap now", "VM installs: unavailable"],
}
PANELS = [
    "Running and queued",
    "Health probe",
    "This machine: caps",
    "Workers",
    "Storage",
    "Jobs and compute donated",
    "Virtual machines",
    "Fixture, not a live farm",
]
VIEWPORTS: dict[str, ViewportSize] = {"desktop": {"width": 1280, "height": 900},
             "narrow": {"width": 390, "height": 844}}


def serve(farmd: pathlib.Path, fixture: pathlib.Path) -> tuple[subprocess.Popen[str], str]:
    proc = subprocess.Popen(
        [str(farmd), "dashboard", "--fixture", str(fixture),
         "--listen", "127.0.0.1:0"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    assert proc.stdout is not None
    line = proc.stdout.readline()
    if not line:
        err = proc.stderr.read() if proc.stderr else ""
        raise SystemExit(f"farmd dashboard printed nothing for {fixture.name}: {err}")
    doc: object = json.loads(line)
    if not isinstance(doc, dict) or doc.get("source") != "fixture":
        proc.kill()
        raise SystemExit(f"expected a fixture dashboard, got {doc!r}")
    url = doc.get("dashboard")
    if not isinstance(url, str):
        proc.kill()
        raise SystemExit(f"the dashboard printed no URL: {doc!r}")
    return proc, url


def stale_shots(
    browser: Browser, farmd: pathlib.Path, fixture: pathlib.Path, out: pathlib.Path
) -> tuple[list[pathlib.Path], list[str]]:
    """A loaded page whose server then dies, at both widths.

    The poll backs off after a failure, so the banner is awaited
    rather than slept for. Its absence fails the run: a picture of
    a green page with nothing saying it's stale is the bug.
    """
    written: list[pathlib.Path] = []
    failures: list[str] = []
    for label, viewport in VIEWPORTS.items():
        proc, url = serve(farmd, fixture)
        page: Page = browser.new_page(viewport=viewport)
        try:
            page.goto(url, wait_until="networkidle", timeout=15000)
            page.wait_for_selector("header", timeout=10000)
            if not page.is_hidden("#stale"):
                failures.append(f"stale/{label}: the banner showed while connected")
                continue
            proc.kill()
            proc.wait()
            # The next poll is five seconds out and fails at once;
            # a minute of slack covers a loaded machine.
            page.wait_for_selector("#stale:not([hidden])", timeout=60000)
            banner = page.inner_text("#stale")
            text = page.inner_text("main")
            missing = [
                said
                for said in ("Disconnected", "it isn't current", "generated")
                if said not in banner
            ]
            if "3 running, 5 queued" not in text:
                missing.append("the last snapshot, kept rather than blanked")
            measured: object = page.evaluate(
                "() => document.documentElement.scrollWidth"
                " - document.documentElement.clientWidth")
            overflow = measured if isinstance(measured, int) else 999
            if missing or overflow > 1:
                failures.append(
                    f"stale/{label}: missing={missing} overflow={overflow} "
                    f"banner={banner!r}")
                continue
            path = out / f"dashboard-stale-{label}.png"
            page.screenshot(path=str(path), full_page=True)
            written.append(path)
        except Exception as e:  # noqa: BLE001 - a shot that couldn't be taken
            failures.append(f"stale/{label}: {e}")
        finally:
            page.close()
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    return written, failures


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--farmd", type=pathlib.Path, required=True,
                    help="the built farmd binary")
    ap.add_argument("--out", type=pathlib.Path, required=True,
                    help="directory for the PNGs, created if absent")
    ap.add_argument("--fixture", choices=sorted(FIXTURES), action="append",
                    help="only this fixture; repeatable, default is all three")
    args = ap.parse_args()

    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        print("playwright isn't importable here; the screenshots stay unrun",
              file=sys.stderr)
        return 2

    here = pathlib.Path(__file__).resolve().parent
    args.out.mkdir(parents=True, exist_ok=True)
    written: list[pathlib.Path] = []
    failures: list[str] = []
    with sync_playwright() as pw:
        browser = pw.chromium.launch()
        for name in args.fixture or sorted(FIXTURES):
            fixture = here / "tests" / "fixtures" / f"dashboard-{name}.json"
            proc, url = serve(args.farmd, fixture)
            try:
                for label, viewport in VIEWPORTS.items():
                    page = browser.new_page(viewport=viewport)
                    errors: list[str] = []

                    def console(message: ConsoleMessage) -> None:
                        if message.type == "error":
                            errors.append(message.text)

                    page.on("console", console)
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    page.goto(url, wait_until="networkidle", timeout=15000)
                    page.wait_for_selector("header", timeout=10000)
                    text = page.inner_text("main")
                    missing = [s for s in PANELS + FIXTURES[name] if s not in text]
                    # A page that scrolls sideways on a phone is a
                    # layout bug the picture would only hint at.
                    measured: object = page.evaluate(
                        "() => document.documentElement.scrollWidth"
                        " - document.documentElement.clientWidth")
                    overflow = measured if isinstance(measured, int) else 999
                    # The document can fit while a card still clips its
                    # own table, which is exactly what the first run
                    # showed: name every element wider than its box.
                    clipped: object = page.evaluate(
                        "() => [...document.querySelectorAll('main *')]"
                        ".filter(e => e.scrollWidth > e.clientWidth + 1)"
                        ".map(e => e.tagName + '.' + e.className + ' '"
                        " + e.scrollWidth + '>' + e.clientWidth).slice(0, 6)")
                    if missing or errors or overflow > 1 or clipped:
                        failures.append(
                            f"{name}/{label}: missing={missing} "
                            f"console={errors} overflow={overflow} "
                            f"clipped={clipped}")
                        page.close()
                        continue
                    path = args.out / f"dashboard-{name}-{label}.png"
                    page.screenshot(path=str(path), full_page=True)
                    written.append(path)
                    page.close()
            finally:
                proc.kill()
                proc.wait()
        if not args.fixture or "busy" in args.fixture:
            shots, problems = stale_shots(
                browser, args.farmd,
                here / "tests" / "fixtures" / "dashboard-busy.json", args.out)
            written.extend(shots)
            failures.extend(problems)
        browser.close()

    for path in written:
        print(f"{path} {path.stat().st_size} bytes")
    for failure in failures:
        print(f"FAILED {failure}", file=sys.stderr)
    if failures or not written:
        return 1
    print("Open the pictures. A green run here says the panels rendered, "
          "not that the page is good.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
