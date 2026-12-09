#!/usr/bin/env python3
"""The reader on a huge message starts at its top and follows the part being read, in Chromium.

Owner P0 (`reader-huge-msg-scroll`): "when I turn on the reader and I click on a huge message,
the scroll jumps to the middle of the huge message rather than moving up to the top and
following the part that's actually being read."

The walk seeds a message far taller than the port (24 paragraphs), puts its middle on screen
— where the owner was looking when he clicked — turns the reader on, and clicks the huge
row. Per frame it records `#scroll-area`'s scrollTop, the row's top against the port's top,
and the lit sentence's box (`CSS.highlights` `read-aloud-sentence`).

- start: once the read has started and the list settles, the row's TOP stands at the port's
  top (within a small tolerance), not its middle centred in the band.
- follow: as the reading advances through the paragraphs, every settled sample has the lit
  sentence inside the port, and scrollTop never moves back up (monotonic following).
"""

from __future__ import annotations

import argparse
import os
import re
import tempfile
import threading
from dataclasses import dataclass
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import unquote, urlsplit

import autoscroll_follow_browser as follow
from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

HUGE_ID = "700"
# Enough rows before the huge one that scrolling to the list's top takes it wholly
# off screen: with one short row there the huge row intersected the port at every
# scroll position, so the jump-to-reading chip correctly never showed.
BEFORE_IDS = [str(680 + n) for n in range(16)]
AFTER_ID = "701"
PARAGRAPHS = 24


PARAGRAPH_TEXTS = [
    f"Paragraph {n:02d} opens here. Paragraph {n:02d} continues with a second sentence "
    f"that keeps the row tall. Paragraph {n:02d} closes with a third sentence."
    for n in range(1, PARAGRAPHS + 1)
]


def huge_text() -> str:
    return "\n\n".join(PARAGRAPH_TEXTS)


follow.MESSAGES = {
    **{mid: f"A short message before the huge one, number {n + 1}."
       for n, mid in enumerate(BEFORE_IDS)},
    HUGE_ID: huge_text(),
    AFTER_ID: "A short message after the huge one.",
}
follow.IDS = [*BEFORE_IDS, HUGE_ID, AFTER_ID]


@dataclass
class HugeApi(follow.FakeApi):
    def prepared(self, ids: list[str]) -> follow.Json:
        out: list[follow.Json] = []
        for i in ids:
            if i == HUGE_ID:
                out.append({"message_id": i, "url": f"/api/v1/speech/ticket-{i}",
                            "blocks": [{"kind": "paragraph", "spoken": True, "chars": len(text)}
                                       for text in PARAGRAPH_TEXTS]})
            elif i in follow.MESSAGES:
                out.append({"message_id": i, "url": f"/api/v1/speech/ticket-{i}"})
        return {"prepared": out, "expires_in_seconds": 600}


def huge_handler(api: HugeApi, web_root: Path) -> type:
    base = follow.handler_for(api, web_root)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802
            parts = urlsplit(self.path)
            ticket = re.fullmatch(r"/api/v1/speech/ticket-([0-9]+)", unquote(parts.path))
            if ticket:
                with api.lock:
                    api.reads.append(ticket.group(1))
                if ticket.group(1) == HUGE_ID:
                    from urllib.parse import parse_qs
                    block = parse_qs(parts.query).get("block", [None])[0]
                    at = int(block) if block is not None else 0
                    # Each block's audio lasts what its words take at the page's assumed pace,
                    # so the sentence light walks the paragraphs with the voice.
                    seconds = max(2.5, len(PARAGRAPH_TEXTS[at]) * 0.068)
                    self.send_bytes(200, "audio/wav", follow.tone_wav(seconds))
                else:
                    self.send_bytes(200, "audio/wav", follow.tone_wav())
                return
            super().do_GET()

        def do_POST(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            if path.endswith("/speech/prepare"):
                import json as _json
                body = _json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
                self.json(200, api.prepared([str(i) for i in body.get("ids", [])]))
                return
            super().do_POST()

    return Handler


SAMPLER_JS = """(id) => {
  window.__hugeTrace = [];
  window.__hugeRests = [];
  window.__hugeLastTop = null;
  window.__hugeStableTop = null;
  window.__hugeStable = 0;
  window.__hugeRestTop = null;
  const area = document.getElementById('scroll-area');
  const portEdges = () => {
    const outer = area.getBoundingClientRect();
    const top = outer.top + (area.clientTop || 0);
    let bottom = top + area.clientHeight;
    for (const coverId of ['read-steer', 'status-line']) {
      const cover = document.getElementById(coverId);
      if (!cover || cover.hidden) continue;
      const box = cover.getBoundingClientRect();
      if (box.height > 0 && box.top < bottom && box.bottom > top) bottom = Math.min(bottom, box.top);
    }
    // The head of the visible area, as the page's floatingClearance measures it.
    let head = outer.top;
    for (const id of ['channel-freshness', 'search-float', 'connection-banner', 'summarizer-health-banner']) {
      const node = document.getElementById(id);
      if (!node || node.hidden) continue;
      const box = node.getBoundingClientRect();
      if (box.height > 0) head = Math.max(head, box.bottom);
    }
    return { top, bottom, head: Math.max(top, head) };
  };
  const step = () => {
    const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
    const port = portEdges();
    const box = row ? row.getBoundingClientRect() : null;
    let lit = null;
    try {
      const highlight = CSS.highlights.get('read-aloud-sentence');
      let range = null;
      if (highlight) { for (const one of highlight) { range = one; break; } }
      if (range) {
        const rect = range.getBoundingClientRect();
        lit = { top: Math.round(rect.top), bottom: Math.round(rect.bottom), text: range.toString() };
      }
    } catch (_error) { lit = null; }
    const sample = {
      top: Math.round(area.scrollTop),
      rowTop: box ? Math.round(box.top - port.top) : null,
      rowHeight: box ? Math.round(box.bottom - box.top) : null,
      portHeight: Math.round(port.bottom - port.top),
      head: Math.round(port.head - port.top),
      litTop: lit ? Math.round(lit.top - port.top) : null,
      litBottom: lit ? Math.round(lit.bottom - port.top) : null,
      litText: lit ? lit.text.slice(0, 32) : "",
      reading: !!row && row.getAttribute('data-reading') === 'true',
    };
    window.__hugeTrace.push(sample);
    window.__hugeLastSample = sample;
    if (sample.reading && sample.litText !== '' && sample.top === window.__hugeStableTop) {
      window.__hugeStable += 1;
      if (window.__hugeStable === 3 && sample.top !== window.__hugeRestTop) {
        window.__hugeRestTop = sample.top;
        window.__hugeRests.push(sample);
      }
    } else {
      window.__hugeStableTop = sample.top;
      window.__hugeStable = 0;
    }
    requestAnimationFrame(step);
  };
  document.addEventListener('scrollend', (event) => {
    if (event.target === area && window.__hugeLastSample && window.__hugeLastSample.reading) {
      window.__hugeRests.push(window.__hugeLastSample);
    }
  }, true);
  requestAnimationFrame(step);
}"""


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def viewport_is_mobile(page: "Page") -> bool:
    viewport = page.viewport_size
    return viewport is not None and viewport["width"] < 600


def settled(samples: list[dict]) -> list[dict]:
    """Samples where the list had come to rest (same scrollTop as the frame before)."""
    out = []
    for before, sample in zip(samples, samples[1:]):
        if sample["top"] == before["top"] and sample["reading"]:
            out.append(sample)
    return out


def walk(page: "Page", url: str, screenshots: Path | None, name: str) -> None:
    print(f"step {name}: goto", flush=True)
    page.goto(url, wait_until="load")
    print(f"step {name}: sign-in", flush=True)
    browser_waits.sign_in(page, follow.TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector(f'#discord-log > li[data-id="{HUGE_ID}"]', state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    # Turn the reader on at the list's top: it starts on the short first message
    # (`#2003`) and ends, leaving the mode on with nothing playing.
    print(f"step {name}: scroll-top", flush=True)
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    print(f"step {name}: reader-on", flush=True)
    page.click("#read-aloud")
    print(f"step {name}: wait-read-start", flush=True)
    browser_waits.wait_until(
        page, "() => !!document.querySelector('#discord-log > li[data-reading=\"true\"]')",
        f"{name}: the reader-on read to start")
    print(f"step {name}: wait-read-end", flush=True)
    browser_waits.wait_until(
        page, "() => !document.querySelector('#discord-log > li[data-reading=\"true\"]')",
        f"{name}: the short first read to end")
    # Open the huge row with its fold button (a button tap never starts a read), as
    # the owner's Discuss summary stood open, and put its middle on screen.
    print(f"step {name}: fold-click", flush=True)
    page.evaluate(
        f"""() => document.querySelector('#discord-log > li[data-id="{HUGE_ID}"] .fold').click()""")
    print(f"step {name}: wait-tall", flush=True)
    try:
        browser_waits.wait_until(
            page,
            f"""() => {{
              const area = document.getElementById('scroll-area');
              const row = document.querySelector('#discord-log > li[data-id="{HUGE_ID}"]');
              return row && row.getBoundingClientRect().height > area.clientHeight;
            }}""",
            f"{name}: the huge row to open taller than the port")
    except AssertionError:
        diag = page.evaluate(f"""() => {{
          const row = document.querySelector('#discord-log > li[data-id="{HUGE_ID}"]');
          const fold = row.querySelector('.fold');
          return {{ height: Math.round(row.getBoundingClientRect().height),
                    fold: fold ? fold.getAttribute('aria-expanded') : null,
                    foldText: fold ? fold.textContent : null }};
        }}""")
        raise AssertionError(f"{name}: row never opened; diag={diag}") from None
    print(f"step {name}: centre-middle", flush=True)
    centred = page.evaluate("""(id) => {
      const area = document.getElementById('scroll-area');
      const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
      const port = area.getBoundingClientRect();
      const box = row.getBoundingClientRect();
      area.scrollTop += (box.top + box.bottom) / 2 - (port.top + port.bottom) / 2;
      const after = row.getBoundingClientRect();
      return { rowTop: Math.round(after.top - port.top), rowHeight: Math.round(after.bottom - after.top),
               portHeight: Math.round(port.bottom - port.top) };
    }""", HUGE_ID)
    check(centred["rowTop"] < -100,
          f"{name}: the row's middle was not on screen before the click: {centred}")
    if screenshots:
        page.screenshot(path=str(screenshots / f"huge-{name}-before.png"))
    print(f"step {name}: sampler", flush=True)
    page.evaluate(SAMPLER_JS, HUGE_ID)
    print(f"step {name}: find-middle", flush=True)
    middle = page.evaluate("""(id) => {
      const area = document.getElementById('scroll-area');
      const port = area.getBoundingClientRect();
      const middle = (port.top + port.bottom) / 2;
      const paragraphs = [...document.querySelectorAll(`#discord-log > li[data-id="${id}"] p`)];
      const at = paragraphs.findIndex((p) => {
        const box = p.getBoundingClientRect();
        return box.top <= middle && box.bottom >= middle;
      });
      return at;
    }""", HUGE_ID)
    check(middle >= 0, f"{name}: no paragraph stands at the port's middle")
    if viewport_is_mobile(page):
        page.tap(f'#discord-log > li[data-id="{HUGE_ID}"] p >> nth={middle}')
    else:
        page.click(f'#discord-log > li[data-id="{HUGE_ID}"] p >> nth={middle}')
    print(f"step {name}: wait-fresh-read", flush=True)
    try:
        page.wait_for_selector(f'#discord-log > li[data-id="{HUGE_ID}"][data-reading="true"]',
                               timeout=browser_waits.HANG_BACKSTOP_MS)
    except Exception:
        diag = page.evaluate("""() => ({
          traceTail: (window.__hugeTrace || []).slice(-3),
          readAloudPressed: document.getElementById('read-aloud')?.getAttribute('aria-pressed'),
          readingRows: [...document.querySelectorAll('#discord-log > li[data-reading]')].map((li) => li.getAttribute('data-id') + ':' + li.getAttribute('data-reading')),
          readState: document.getElementById('read-aloud')?.dataset?.state,
          bodyClasses: document.body.className,
        })""")
        raise AssertionError(f"{name}: read never started; diag={diag}") from None
    # Start: the read begins and the list settles with the row's top at the port's top.
    try:
        browser_waits.wait_until(
            page, "() => (window.__hugeTrace || []).some((s) => s.reading && s.litText !== '')",
            f"{name}: the huge read to light its first sentence")
    except AssertionError:
        diag = page.evaluate("""() => ({
          traceTail: (window.__hugeTrace || []).slice(-3),
          highlights: [...CSS.highlights.keys()],
          reading: document.querySelector('#discord-log > li[data-reading="true"]')?.getAttribute('data-id'),
          blocks: document.querySelectorAll('#discord-log > li[data-id="700"] [data-read-block], #discord-log > li[data-id="700"] p').length,
        })""")
        raise AssertionError(f"{name}: no lit sentence; diag={diag}") from None
    browser_waits.wait_until(
        page, "() => (window.__hugeRests || []).length >= 1",
        f"{name}: the start-follow to come to rest")
    rests = page.evaluate("() => window.__hugeRests")
    start = rests[0]
    check(start["rowHeight"] > start["portHeight"],
          f"{name}: the read did not open the huge row taller than the port: {start}")
    check(-2 <= start["litTop"] and start["litBottom"] <= start["portHeight"] + 2,
          f"{name}: the read's first rest left the lit sentence outside the port: {start}")
    check(-8 <= start["rowTop"] <= 72,
          f"{name}: the read started with the row's top {start['rowTop']}px from the port's top "
          f"(row {start['rowHeight']}px tall, port {start['portHeight']}px) — the middle, not the top; "
          f"start sample: {start}")
    if screenshots:
        page.screenshot(path=str(screenshots / f"huge-{name}-start.png"))
    # Follow: the reading advances into later paragraphs; the lit sentence stays in the port
    # and the list only ever moves down.
    browser_waits.wait_until(
        page,
        """() => (window.__hugeRests || []).length >= 3
          && (window.__hugeTrace || []).some((s) => /Paragraph (1[0-9]|2[0-4])/.test(s.litText))""",
        f"{name}: the reading to advance into the later paragraphs")
    rest = page.evaluate("() => window.__hugeRests")
    print(f"step {name}: rests {rest}", flush=True)
    if screenshots:
        page.screenshot(path=str(screenshots / f"huge-{name}-follow.png"))
    check(len(rest) >= 3, f"{name}: too few settled samples to judge the follow: {rest}")
    # Every rest while Paragraphs 01-05 are lit stands at the top, not only the
    # first: those sentences all stand in the first screenful, so nothing may move
    # yet. A top-aligned landing a centring sentence-follow then overrides (the
    # bug: on main the row's top is 54px above the port by Paragraph 04) can win
    # the first rest and lose the next.
    early = [s for s in rest if re.match(r"Paragraph 0[1-5]\b", s["litText"])]
    check(early and all(-8 <= s["rowTop"] <= 72 for s in early),
          f"{name}: a rest with Paragraphs 01-05 lit left the row's top: {early}")
    tops = [sample["top"] for sample in rest]
    # The landing itself may settle a few pixels as the row redraws (still
    # top-aligned); from the settled landing on, the follow never moves back up.
    landed = rest[0]
    for sample in rest[1:]:
        if abs(sample["top"] - rest[0]["top"]) > 24:
            break
        landed = sample
    check(-8 <= landed["rowTop"] <= 72,
          f"{name}: the settled landing is not top-aligned: {landed}")
    follow_tops = tops[rest.index(landed):]
    check(all(later >= earlier - 2 for earlier, later in zip(follow_tops, follow_tops[1:])),
          f"{name}: the follow moved the list back up; settled scrollTops: {tops}; rests: {rest}")
    lit = [sample for sample in rest if sample["litText"] != ""]
    check(lit and all(-2 <= s["litTop"] and s["litBottom"] <= s["portHeight"] + 2 for s in lit),
          f"{name}: a settled sample left the lit sentence outside the port; samples: {lit}")
    # The jump-to-reading chip, on a held read (the chip stands while paused,
    # `#837`, and a pause keeps the lit sentence from advancing under the walk):
    # scroll away to the list's top, then jump back — the landing shows the lit
    # sentence, not the huge row's middle, and a pause never makes it a no-op.
    print(f"step {name}: jump-chip", flush=True)
    page.click("#read-aloud")
    browser_waits.wait_until(
        page, "() => document.getElementById('read-aloud').getAttribute('data-paused') === 'true'",
        f"{name}: the read to hold")
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    browser_waits.wait_until(
        page, "() => !document.getElementById('jump-reading').hidden",
        f"{name}: the jump-to-reading chip to show")
    page.click("#jump-reading")
    # The jump glides: the lit sentence crossing the port's foot mid-glide is not
    # the landing. Wait for the list to come to rest (one scrollTop over the last
    # twenty frames) with the sentence in the port.
    browser_waits.wait_until(
        page,
        """() => {
          const trace = window.__hugeTrace || [];
          const last = trace[trace.length - 1];
          if (!last || trace.length < 20) return false;
          const rested = trace.slice(-20).every((s) => s.top === last.top);
          return rested && last.reading && last.litText !== ''
            && last.litTop >= -2 && last.litBottom <= last.portHeight + 2
            && last.top > 200;
        }""",
        f"{name}: the jump to land on the lit sentence")
    landed = page.evaluate("() => window.__hugeTrace[window.__hugeTrace.length - 1]")
    check(landed["rowTop"] < -100,
          f"{name}: the jump landed on the huge row's top instead of its lit sentence: {landed}")
    # From above, the tall rule lands the sentence a quarter of the visible area
    # down. Centring the row would put this sentence wherever the row's middle
    # leaves it (tens of pixels from there at both sizes), so the quarter is the
    # assertion that tells the two landings apart.
    quarter = landed["head"] + (landed["portHeight"] - landed["head"]) // 4
    check(abs(landed["litTop"] - quarter) <= 32,
          f"{name}: the jump left the lit sentence at {landed['litTop']}px, not a quarter "
          f"down the visible area ({quarter}px) — the row centred, not the sentence followed: {landed}")
    if screenshots:
        page.screenshot(path=str(screenshots / f"huge-{name}-jump.png"))
    print(f"read huge follow ({name}): start rowTop {start['rowTop']}px, "
          f"followed to scrollTop {tops[-1]} over {len(rest)} settled samples, "
          f"last lit: {lit[-1]['litText']!r}, jump landed at scrollTop {landed['top']} "
          f"on {landed['litText']!r}; landed={landed}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None)
    parser.add_argument("--web-root", type=Path, default=page_sources.served_root())
    args = parser.parse_args()
    from playwright.sync_api import sync_playwright
    api = HugeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), huge_handler(api, page_sources.served(args.web_root)))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}/"
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    try:
        with sync_playwright() as pw:
            for name, width, height, mobile in [("phone", 390, 844, True), ("desktop", 1280, 800, False)]:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-huge-") as profile:
                    context = pw.chromium.launch_persistent_context(
                        profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                        executable_path=os.environ.get("VIBE_TALK_CHROMIUM"),
                        viewport={"width": width, "height": height}, is_mobile=mobile, has_touch=mobile)
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    walk(page, url, args.screenshots, name)
                    check(not errors, f"page errors during the {name} walk: {errors}")
                    context.close()
    finally:
        server.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
