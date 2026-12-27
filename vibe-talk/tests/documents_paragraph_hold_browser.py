#!/usr/bin/env python3
"""The lit paragraph holds its pixel in a huge document (`#3398`), against the REAL server.

The owner: in huge documents "the highlighted paragraph seems to get very far off from what
it's reading." This walk covers the layout and scroll half of that (R12: never move the row
being read). It seeds two documents of 180 paragraphs each, well past 16 KiB and with one
paragraph taller than the port, then reads each on the slow fake device voice from
`documents_read_browser`, which it imports as its harness, and pauses the read as soon as its
block is lit. The pause is what keeps a clock out of the verdict: that voice says 400 ms a
character, so the target's first chunk alone would run past the page's 60-second
`BROWSER_SPEECH_FINISH_MS` watchdog, and seven layout legs on a hot host could stretch far
enough for the watchdog to kill the read under whichever leg was running. Pausing a device read
stops it at the sentence and stops the watchdog with it. The hold doesn't care whether the
voice is held, and navigator jumps and the strip's Next cue their target held and still paint
it at once, so every move here stays one the walk asked for and the walk checks that no new
utterance ever starts.

While a paragraph deep in the document is lit, the walk lands the things that used to move it.
On a desk, the fetching notice over a held copy goes when the server finds the copy current,
the window crosses the 900px reading-measure breakpoint both ways, and the root font grows to
150%; theme and the messages' text size are no-move controls, since neither reflows a document
today, and they're named as controls rather than dressed up as arrivals. On a phone, a changed
copy replaces the whole body with taller paragraphs above the lit one. Jumps then land the light
far below and far above the fold and on the tall paragraph, a real wheel and a real touch drag
break the hold, and neither a Next press nor a later reflow drags the reader back. A Next press
isn't a natural block boundary, and the walk doesn't call it one: it's the reader's own act,
which reaches the reader through the same block report a boundary would, and what it pins is
the deliberate policy that a strip arrow pressed after scrolling away lights its block where it
stands rather than pulling the reader back.

Two more choices are worth naming. The refresh fetch is held in the page, before it reaches the
server, rather than by blocking the paste command: the server bounds that command at 15
seconds, so a blocked command would make a hot farm host decide the outcome, while a held
request lets the real server still run the refresh, compare versions and land its own event
whenever the walk is ready. And the trace samples the paragraph from a ResizeObserver and a
MutationObserver registered after the page's own, never from requestAnimationFrame, because an
animation frame runs before the size observers and would catch layout no paint ever showed.

The changed copy keeps its block count, taller above the lit paragraph rather than longer. A
block inserted above shifts the whole read's index space, texts included, which is a limit of
the read itself and not something this walk claims the hold repairs.

Exact pixels throughout: at most 1.0px, since a scroll write lands on a whole pixel (R11), and
every wait is on a condition. `--report-only` prints what each leg measured without judging it,
which is how a baseline gets taken on a page without the hold.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
import threading
from collections.abc import Callable
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import cast

from playwright.sync_api import BrowserContext, ElementHandle, Page, sync_playwright

from browser_audio import CHROMIUM_AUDIO_ARGS
import browser_waits
import documents_read_browser as harness

ROOT = harness.ROOT
CHANNEL = harness.CHANNEL
READ_TOKEN = harness.READ_TOKEN
WRITE_TOKEN = harness.WRITE_TOKEN
check = harness.check
call = harness.call

PARAGRAPHS = 180
TARGET = 41
TALL = 121
"""The paragraph the layout legs hold, and the one that's taller than either port, both
1-based as their markers name them; a block index is one less, since the document is
paragraphs alone."""


def marker(label: str, number: int) -> str:
    return f"PARAHOLD-{label}-{number:03d}"


def document(label: str, *, revised: bool = False) -> str:
    """One huge document: 180 paragraphs with their own markers, one of them huge.

    The revised copy keeps every marker and the count, and makes the paragraphs above the
    target taller, which is the refreshed copy a reader actually meets.
    """
    paragraphs = []
    for number in range(1, PARAGRAPHS + 1):
        if number == TALL:
            paragraphs.append(
                f"{marker(label, number)} " + "This one paragraph runs on far past the height "
                "of the port, with enough plain words that no landing can show all of it at "
                "once and the reader is somewhere inside it for a long while. " * 46)
            continue
        words = (
            f"{marker(label, number)} The field team wrote down what the harbour looked like "
            f"at step {number}, with enough plain words that the paragraph wraps over a few "
            "lines at any width the walk uses. The boats came home in the evening light and "
            "the notes kept their order, one paragraph after another, all the way down.")
        if revised and number < TARGET:
            words += (
                f" REVISED-{label} The refresh added a good deal more to this early paragraph, "
                "so everything under it stands lower in the changed copy than it did in the "
                "held one, while the paragraph being read says exactly what it said before.")
        paragraphs.append(words)
    return "\n\n".join(paragraphs) + "\n"


# The refresh request, held in the page when the walk arms it. Only the reader's own
# behind-the-paint refresh matches: a list refetch sends `"refresh":true` as well, but with
# `"wait":true` beside it, and the list's other fetches name `wait` or a limit instead, so they
# all go through untouched. Installed before the page loads, as the channel-read counter in
# `browser_waits` is, because the page resolves `fetch` at each call.
FETCH_HOLD_JS = """(() => {
  const real = window.fetch.bind(window);
  const hold = { armed: false, held: [] };
  window.__paraFetchHold = hold;
  window.fetch = (input, init) => {
    const url = String((input && input.url) || input);
    const body = String((init && init.body) || '');
    if (hold.armed && url.includes('/api/v1/documents/fetch')
        && body.includes('"refresh":true') && !body.includes('"wait":true')) {
      hold.armed = false;
      return new Promise((resolve, reject) => {
        hold.held.push(() => real(input, init).then(resolve, reject));
      });
    }
    return real(input, init);
  };
})();"""

GEOMETRY_JS = """(marker) => {
  const el = [...document.querySelectorAll('#doc-body > p')]
    .find((one) => one.textContent.trim().startsWith(marker));
  const area = document.getElementById('scroll-area');
  if (!el || !area) return null;
  const box = el.getBoundingClientRect();
  const view = area.getBoundingClientRect();
  const room = Number.parseFloat(getComputedStyle(area).scrollPaddingBottom) || 0;
  return { top: box.top, bottom: box.bottom, height: box.bottom - box.top,
           viewTop: view.top, foot: view.bottom - room, scrollTop: area.scrollTop,
           lit: el.getAttribute('data-reading-block') === 'current' };
}"""

# The paragraph's painted top on every condition that can move it, found by its marker each
# time because a changed copy replaces its node. Both observers register after the page's own
# hold, so each sample reads what a paint would show rather than layout the hold hasn't
# corrected yet (`bookmark_jumpstay_browser`'s grow probe, for the same reason).
PROBE_ARM_JS = """(marker) => {
  const probe = { tops: [] };
  window.__paraProbe = probe;
  const sample = () => {
    const el = [...document.querySelectorAll('#doc-body > p')]
      .find((one) => one.textContent.trim().startsWith(marker));
    probe.tops.push(el ? el.getBoundingClientRect().top : null);
  };
  probe.sample = sample;
  sample();
  probe.resize = new ResizeObserver(sample);
  probe.resize.observe(document.getElementById('doc-body'));
  probe.resize.observe(document.getElementById('scroll-area'));
  probe.mutation = new MutationObserver(sample);
  probe.mutation.observe(document.getElementById('doc-body'), { childList: true, subtree: true });
}"""

PROBE_DISARM_JS = """() => {
  const probe = window.__paraProbe;
  probe.sample();
  probe.resize.disconnect();
  probe.mutation.disconnect();
  return probe.tops;
}"""


class Walk:
    """One reader's walk, by mouse or by touch, keeping what each leg measured."""

    def __init__(self, context: BrowserContext, page: Page, label: str, touch: bool,
                 report_only: bool) -> None:
        self.context = context
        self.page = page
        self.label = label
        self.touch = touch
        self.report_only = report_only
        self.notes: list[str] = []
        self.errors: list[str] = []
        # How many utterances the fake voice had been handed when the walk
        # paused the read; a jump or a Next that started another would put
        # the 60-second watchdog back over the legs that follow.
        self.utterances: int | None = None
        page.on("pageerror", lambda error: self.errors.append(str(error)))

    def act(self, selector: str) -> None:
        if self.touch:
            self.page.tap(selector)
        else:
            self.page.click(selector)

    def judge(self, condition: bool, message: str) -> None:
        """A claim about the hold: judged normally, only noted for a baseline."""
        if self.report_only:
            if not condition:
                self.notes.append(f"{self.label}: would fail: {message}")
            return
        check(condition, f"{self.label}: {message}")

    def geometry(self, number: int) -> dict[str, object]:
        found = self.page.evaluate(GEOMETRY_JS, marker(self.label, number))
        check(isinstance(found, dict), f"{self.label}: paragraph {number} isn't drawn")
        return cast(dict[str, object], found)

    def top(self, number: int) -> float:
        return float(cast(float, self.geometry(number)["top"]))

    def wait_lit(self, number: int) -> None:
        """The one lit block is `number`, under the hang backstop rather than a budget."""
        wanted = marker(self.label, number)
        browser_waits.wait_until(
            self.page,
            "() => { const lit = [...document.querySelectorAll("
            "'#doc-body [data-reading-block=\"current\"]')];"
            f" return lit.length === 1 && lit[0].textContent.trim().startsWith({json.dumps(wanted)}); }}",
            f"{self.label}: paragraph {number} never took the light alone")

    def scroll_top(self) -> float:
        return float(self.page.evaluate("() => document.getElementById('scroll-area').scrollTop"))

    def body_size(self) -> tuple[float, float]:
        size = cast(dict[str, float], self.page.evaluate(
            "() => { const box = document.getElementById('doc-body').getBoundingClientRect();"
            " return { width: box.width, height: box.height }; }"))
        return float(size["width"]), float(size["height"])

    def check_reflow(self, name: str, before: tuple[float, float]) -> None:
        """A reflow leg's premise: the body's own box really changed.

        Judging only that the paragraph didn't move would let a leg pass
        over a layout that never moved either — the 90ch measure at 1100px
        and the full width at 800px aren't far apart, so a stylesheet
        change could quietly take the reflow out of that crossing. A
        premise, so it stands in `--report-only` too.
        """
        after = self.body_size()
        moved = max(abs(after[0] - before[0]), abs(after[1] - before[1]))
        self.notes.append(
            f"{self.label}: {name}: the body went {before[0]:.1f}x{before[1]:.1f} "
            f"to {after[0]:.1f}x{after[1]:.1f}")
        check(moved > 1.0,
              f"{self.label}: the premise: {name} left the body "
              f"{before[0]:.1f}x{before[1]:.1f} -> {after[0]:.1f}x{after[1]:.1f}, "
              "so nothing reflowed for the hold to hold through")

    def leg(self, name: str, number: int, act: Callable[[], None],
            landed: Callable[[], None] | None = None, *, reflow: bool = False) -> None:
        """Land one layout condition under the trace, and judge the paragraph's pixel.

        The worst sample matters as much as where it ended: a correction that arrived a
        paint late still showed the reader their paragraph somewhere else. A leg that
        claims a reflow also owes the premise that the body changed size.
        """
        baseline = self.top(number)
        before = self.body_size() if reflow else None
        self.page.evaluate(PROBE_ARM_JS, marker(self.label, number))
        act()
        if landed is not None:
            landed()
        harness.settle_reader(self.page)
        if before is not None:
            self.check_reflow(name, before)
        tops = cast(list[float | None], self.page.evaluate(PROBE_DISARM_JS))
        present = [top for top in tops if top is not None]
        worst = max((abs(top - baseline) for top in present), default=0.0)
        total = present[-1] - baseline if present else 0.0
        self.notes.append(
            f"{self.label}: {name}: worst {worst:.2f}px over {len(tops)} condition samples, "
            f"{total:+.2f}px in all (baseline {baseline:.1f})")
        self.judge(len(present) == len(tops) and bool(present),
                   f"{name} took paragraph {number} out of the document")
        self.judge(worst <= 1.0,
                   f"{name} moved the lit paragraph {worst:.2f}px on a painted frame "
                   f"(baseline {baseline:.1f}, tops {tops})")
        self.judge(abs(total) <= 1.0,
                   f"{name} left the lit paragraph {total:+.2f}px from its pixel")

    def open_card(self, name: str) -> None:
        card = self.page.locator("#documents-list .doc-card", has_text=name).locator(".doc-title")
        if self.touch:
            card.tap()
        else:
            card.click()

    def wait_body(self, what: str) -> None:
        last = marker(self.label, PARAGRAPHS)
        browser_waits.wait_until(
            self.page,
            f"() => (document.getElementById('doc-body')?.textContent || '').includes({json.dumps(last)})",
            f"{self.label}: {what}")

    def held_copy(self, name: str) -> None:
        """Open the document, leave it, then reopen it with its refresh held.

        The second open is the one a reader meets: the held copy painted at once, the
        fetching notice standing over it, and one refresh in flight behind the paint.
        """
        self.open_card(name)
        self.wait_body("the first fetch never landed the whole document")
        browser_waits.wait_until(
            self.page, "() => !document.querySelector('#doc-body .doc-fetching')",
            f"{self.label}: the first open kept its fetching notice")
        self.act("#doc-back")
        self.page.wait_for_selector("#documents-list .doc-card",
                                    timeout=browser_waits.HANG_BACKSTOP_MS)
        self.page.evaluate("() => { window.__paraFetchHold.armed = true; }")
        self.open_card(name)
        self.wait_body("the held copy never painted")
        browser_waits.wait_until(
            self.page,
            "() => !!document.querySelector('#doc-body .doc-fetching')"
            " && window.__paraFetchHold.held.length === 1",
            f"{self.label}: the reopen didn't paint the held copy under one held refresh")
        notice = self.page.evaluate(
            "() => document.querySelector('#doc-body .doc-fetching').getBoundingClientRect().height")
        check(float(notice) > 8,
              f"{self.label}: the premise: the fetching notice stands {notice}px tall, "
              "so its going couldn't move anything")
        self.notes.append(f"{self.label}: the fetching notice stands {float(notice):.1f}px "
                          "over the held copy")

    def release_refresh(self) -> None:
        held = self.page.evaluate(
            "() => { const held = window.__paraFetchHold.held.splice(0);"
            " for (const send of held) send(); return held.length; }")
        check(held == 1, f"{self.label}: {held} refresh requests were held, not one")

    def device_voice(self) -> None:
        # The picked source is decided asynchronously (`#1549`), so wait for the decision
        # to land on the toggle before flipping it, as the read walk does.
        browser_waits.wait_until(
            self.page,
            "() => { const toggle = document.getElementById('audio-source');"
            " return !!toggle && !toggle.hidden && toggle.getAttribute('aria-checked') === 'true'; }",
            f"{self.label}: the server voice was never picked as the source")
        self.act("#audio-source")
        browser_waits.wait_until(
            self.page,
            "() => document.getElementById('audio-source').getAttribute('aria-checked') === 'false'",
            f"{self.label}: the device voice wasn't picked")

    def pause_read(self) -> None:
        """Hold the read, so the page's 60-second speech watchdog can't decide a leg.

        The utterance has to have started first, and that's a condition
        rather than a hope about how fast a hot host clicks: a pause before
        `onstart` leaves the read pending, and a navigator seek would then
        supersede it with a fresh speaking read instead of cueing its target
        held, which would put the watchdog straight back over the jump legs.
        """
        browser_waits.wait_until(
            self.page,
            "() => { const owner = readAloudOwner();"
            " return owner.pendingRead === null && !!owner.nowPlaying"
            " && owner.nowPlaying.paused === false"
            " && window.deviceSpeech.some((one) => one.started !== null)"
            " && document.getElementById('read-aloud-label')?.textContent.trim() === 'Pause'; }",
            f"{self.label}: the device read never started speaking with Pause on offer")
        self.act("#read-aloud")
        browser_waits.wait_until(
            self.page,
            "() => { const owner = readAloudOwner();"
            " return !!owner.nowPlaying && owner.nowPlaying.paused === true"
            " && document.getElementById('read-steer')?.getAttribute('data-paused') === 'true'; }",
            f"{self.label}: Pause didn't hold the document read")
        self.utterances = int(self.page.evaluate("() => window.deviceSpeech.length"))
        self.notes.append(
            f"{self.label}: the read stands held after {self.utterances} utterance(s), "
            "with no speech watchdog over it")

    def check_held(self, what: str) -> None:
        """A jump or a Next cued its target held: still paused, and nothing said since."""
        state = cast(dict[str, object], self.page.evaluate(
            "() => { const owner = readAloudOwner();"
            " return { paused: !!owner.nowPlaying && owner.nowPlaying.paused === true,"
            " utterances: window.deviceSpeech.length }; }"))
        check(state["paused"] is True and state["utterances"] == self.utterances,
              f"{self.label}: {what} didn't cue its target held ({state}, "
              f"{self.utterances} utterance(s) at the pause), so a speech "
              "watchdog stands over the legs that follow")

    def start_read_at(self, number: int) -> None:
        """Scroll to a paragraph, tap it to mark the start, press Read, then hold it.

        The scroll and the tap come before any read stands, so nothing here is the hold
        being fought; the light then lands where the reader already is. The pause comes
        before anything settles, since a held read is the point and the watchdog is
        standing over the utterance until it lands; the chrome a pause brings back on a
        phone is then part of the settled layout every baseline is taken from.
        """
        wanted = marker(self.label, number)
        found = self.page.evaluate(
            """(marker) => {
              const el = [...document.querySelectorAll('#doc-body > p')]
                .find((one) => one.textContent.trim().startsWith(marker));
              if (!el) return false;
              el.scrollIntoView({ block: 'center' });
              return true;
            }""", wanted)
        check(found is True, f"{self.label}: paragraph {number} isn't drawn to start from")
        harness.settle_reader(self.page)
        paragraph = self.page.locator("#doc-body > p", has_text=wanted).first
        if self.touch:
            paragraph.tap()
        else:
            paragraph.click()
        browser_waits.wait_until(
            self.page,
            "() => (document.querySelector('[data-read-start=\"true\"]')?.textContent || '')"
            f".trim().startsWith({json.dumps(wanted)})",
            f"{self.label}: the tap didn't mark paragraph {number} as the start")
        self.act("#read-aloud")
        self.wait_lit(number)
        self.pause_read()
        harness.settle_reader(self.page)
        self.wait_lit(number)

    def jump(self, number: int, name: str) -> dict[str, object]:
        """A navigator chunk jump, then where the lit paragraph stands.

        The chunk is clicked in place rather than by coordinates: 180 ticks share one
        scrolling row, and aiming at one through its neighbours is the scrubber walk's
        subject (`#1541`, `#2266`), not this one's. The seek runs inside the standing
        document, so the owner paints the target in the same frame — light, follow scroll
        and all — and rebuilds the read cued held behind it; `check_held` says the voice
        never took it up.
        """
        found = self.page.evaluate(
            """(index) => {
              const cell = document.querySelector(`#doc-nav .doc-nav-chunk[data-start="${index}"]`);
              if (!cell) return false;
              cell.click();
              return true;
            }""", number - 1)
        check(found is True, f"{self.label}: the navigator holds no chunk for paragraph {number}")
        self.wait_lit(number)
        self.check_held(name)
        harness.settle_reader(self.page)
        stood = self.geometry(number)
        self.notes.append(
            f"{self.label}: {name}: paragraph {number} stands {float(cast(float, stood['top'])):.1f}"
            f"..{float(cast(float, stood['bottom'])):.1f} in a band of "
            f"{float(cast(float, stood['viewTop'])):.1f}..{float(cast(float, stood['foot'])):.1f}")
        return stood

    def in_view(self, stood: dict[str, object], name: str) -> None:
        self.judge(float(cast(float, stood["top"])) >= float(cast(float, stood["viewTop"])) - 1
                   and float(cast(float, stood["bottom"])) <= float(cast(float, stood["foot"])) + 1,
                   f"{name} left the lit paragraph outside the band the reader sees: {stood}")

    def scroll_away(self, until: int) -> None:
        """The reader's own hand, until `until` stands wholly above the band.

        A wheel at a desk and a touch drag on a phone, repeated on the condition rather
        than priced in pixels: momentum differs by host, and what the leg needs is a
        reader who has plainly left, next paragraph included. The read standing held
        takes nothing away from it, because the reader arms its hold on the block report
        and never asks the voice whether it's speaking, so the hand meets the same hold
        and breaks it by the same shape.
        """
        for _ in range(8):
            stood = self.geometry(until)
            if float(cast(float, stood["bottom"])) <= float(cast(float, stood["viewTop"])):
                return
            box = self.page.locator("#scroll-area").bounding_box()
            check(box is not None, f"{self.label}: the scroller has no box to scroll")
            assert box is not None
            x = box["x"] + box["width"] / 2
            if self.touch:
                y = box["y"] + box["height"] * 0.75
                cdp = self.context.new_cdp_session(self.page)
                cdp.send("Input.dispatchTouchEvent",
                         {"type": "touchStart", "touchPoints": [{"x": x, "y": y}]})
                steps = 12
                for step in range(1, steps + 1):
                    cdp.send("Input.dispatchTouchEvent",
                             {"type": "touchMove",
                              "touchPoints": [{"x": x,
                                               "y": y - (box["height"] * 0.6) * step / steps}]})
                cdp.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                cdp.detach()
            else:
                self.page.mouse.move(x, box["y"] + box["height"] / 2)
                self.page.mouse.wheel(0, 900)
            harness.settle_reader(self.page)
        stood = self.geometry(until)
        check(float(cast(float, stood["bottom"])) <= float(cast(float, stood["viewTop"])),
              f"{self.label}: the reader's own scroll never left paragraph {until}: {stood}")

    def without_drag(self, name: str, act: Callable[[], None],
                     landed: Callable[[], None] | None = None, *, reflow: bool = False) -> None:
        """One act after the reader left: the scroller stays where they put it."""
        before = self.scroll_top()
        body = self.body_size() if reflow else None
        act()
        if landed is not None:
            landed()
        harness.settle_reader(self.page)
        if body is not None:
            self.check_reflow(name, body)
        moved = self.scroll_top() - before
        self.notes.append(f"{self.label}: {name}: the scroller moved {moved:+.2f}px")
        self.judge(abs(moved) <= 1.0,
                   f"{name} dragged the reader {moved:+.1f}px from where they scrolled to")

    def next(self, number: int) -> None:
        """The strip's Next, pressed by hand — not a boundary the voice reached.

        The owner paints the target at once and cues the rebuilt read held, exactly as a
        jump does, so the reader gets the same block report a boundary would bring and
        this walk can judge what following does with it. What a press after scrolling
        away pins is the deliberate policy in that report: an arrow doesn't pull the
        reader back to a read they left, it lights the block where it stands. Whether the
        voice reaches boundaries on time is the audio clock's own tests, not this walk's.
        """
        self.act("#read-next")
        self.wait_lit(number)
        self.check_held(f"Next to paragraph {number}")


def larger_root(walk: Walk) -> ElementHandle:
    """A reader's larger system font, as the other walks stand it in: every rem follows."""
    return walk.page.add_style_tag(content="html { font-size: 150% !important; }")


def walk_desk(walk: Walk, shots: Path | None) -> None:
    page = walk.page
    walk.held_copy("parahold-desk")
    walk.device_voice()
    walk.start_read_at(TARGET)

    # The server finds the held copy current, so the only thing that lands is the notice
    # going: no redraw hides the shift, and the hold owes exactly the notice's height.
    walk.leg("the fetching notice going", TARGET, walk.release_refresh,
             lambda: browser_waits.wait_until(
                 page, "() => !document.querySelector('#doc-body .doc-fetching')",
                 "desk: the current copy never took its fetching notice away"))
    check(walk.geometry(TARGET)["lit"] is True, "desk: the paragraph lost its light")

    # Across the reading measure both ways. At 900px and a fine pointer the document takes
    # its 90ch measure and the whole desk regime comes with it, strip and clearances
    # included, so this is a reflow and a chrome change in one act.
    for width, name in ((800, "a resize under the 900px measure"),
                        (1100, "a resize back over the 900px measure")):
        def resize(width: int = width) -> None:
            page.set_viewport_size({"width": width, "height": 800})

        def resized(width: int = width) -> None:
            browser_waits.wait_until(page, f"() => window.innerWidth === {width}",
                                     f"desk: the window never became {width}px wide")

        walk.leg(name, TARGET, resize, resized, reflow=True)

    font: list[ElementHandle] = []
    walk.leg("the root font at 150%", TARGET, lambda: font.append(larger_root(walk)),
             lambda: browser_waits.wait_until(
                 page,
                 "() => Number.parseFloat(getComputedStyle(document.documentElement).fontSize) > 20",
                 "desk: the root font never grew"), reflow=True)

    # Controls, named as controls: colours and the messages' text size don't reflow a
    # document today, so these raise no size or mutation condition and the trace judges the
    # settled pixel. Both go through their real Settings controls and handlers, driven in
    # place because leaving the reader for Settings is another walk's subject.
    theme = page.evaluate("() => document.documentElement.getAttribute('data-theme')")
    wanted = "light" if theme == "dark" else "dark"
    walk.leg(f"the theme turned {wanted} (no-move control)", TARGET,
             lambda: page.evaluate(
                 """(wanted) => {
                   const select = document.getElementById('appearance');
                   select.value = wanted;
                   select.dispatchEvent(new Event('change', { bubbles: true }));
                 }""", wanted),
             lambda: browser_waits.wait_until(
                 page, f"() => document.documentElement.getAttribute('data-theme') === {json.dumps(wanted)}",
                 "desk: the theme never turned"))
    walk.leg("the messages' text size at 150% (no-move control)", TARGET,
             lambda: page.evaluate(
                 """() => {
                   const slider = document.getElementById('msg-scale');
                   slider.value = '150';
                   slider.dispatchEvent(new Event('input', { bubbles: true }));
                 }"""),
             lambda: browser_waits.wait_until(
                 page,
                 "() => document.documentElement.style.getPropertyValue('--msg-scale').trim() === '1.5'",
                 "desk: the text size never changed"))
    walk.leg("the root font back to its own size", TARGET,
             lambda: font[0].evaluate("el => el.remove()"), reflow=True)
    if shots is not None:
        page.screenshot(path=str(shots / "desk-held.png"))

    # The light far below the fold, then far above it, then inside a paragraph no landing
    # can show whole. Each jump is a read the reader asked for, so each follows.
    stood = walk.jump(161, "a jump far below the fold")
    walk.in_view(stood, "a jump far below the fold")
    stood = walk.jump(11, "a jump far above the fold")
    walk.in_view(stood, "a jump far above the fold")
    stood = walk.jump(TALL, "a jump to the tall paragraph")
    check(float(cast(float, stood["height"]))
          > float(cast(float, stood["foot"])) - float(cast(float, stood["viewTop"])),
          f"desk: the premise: paragraph {TALL} fits the port after all: {stood}")
    walk.judge(float(cast(float, stood["top"])) < float(cast(float, stood["foot"]))
               and float(cast(float, stood["bottom"])) > float(cast(float, stood["viewTop"])),
               f"the tall paragraph isn't in view at all: {stood}")
    # And it's held inside itself, where the landing left the reader.
    walk.leg("the root font at 150% inside the tall paragraph", TALL,
             lambda: font.append(larger_root(walk)), reflow=True)
    walk.leg("the root font back inside the tall paragraph", TALL,
             lambda: font[1].evaluate("el => el.remove()"), reflow=True)

    # The reader leaves by wheel. Nothing after that may take them back: not a Next
    # press, whose arrow lights its block off screen by policy (`next`), and not a reflow.
    walk.jump(61, "a jump to the middle")
    walk.scroll_away(63)
    walk.without_drag("Next after a wheel away", lambda: walk.next(62))
    check(walk.geometry(62)["lit"] is True,
          "desk: following pausing stopped the reports lighting blocks")
    walk.without_drag("a reflow after a wheel away", lambda: font.append(larger_root(walk)),
                      reflow=True)

    # Back to the read again, and following resumes once a reported block stands in view
    # — here the report a Next press brings, since no voice is running to bring one. The
    # return is scripted and named as such; the hand that left was real.
    page.evaluate(
        """(marker) => {
          const el = [...document.querySelectorAll('#doc-body > p')]
            .find((one) => one.textContent.trim().startsWith(marker));
          el.scrollIntoView({ block: 'center' });
        }""", marker(walk.label, 62))
    harness.settle_reader(page)
    walk.next(63)
    harness.settle_reader(page)
    walk.leg("a reflow once the read stands in view again", 63,
             lambda: font[2].evaluate("el => el.remove()"), reflow=True)
    if shots is not None:
        page.screenshot(path=str(shots / "desk-resumed.png"))
    check(not walk.errors, f"desk: the page threw: {walk.errors}")


def walk_phone(walk: Walk, fixture: Path, shots: Path | None) -> None:
    page = walk.page
    walk.held_copy("parahold-phone")
    walk.device_voice()
    walk.start_read_at(TARGET)
    drawn = page.evaluate("() => document.querySelectorAll('#doc-body > p').length")
    check(drawn == PARAGRAPHS, f"phone: the held copy drew {drawn} paragraphs")

    # A changed copy behind the held one: the file the paste command reads is revised
    # between the paint and the refresh, so the server's own version comparison is what
    # says it changed and its event is what lands it. The body is replaced whole, the light
    # goes with the detached node, and the hold has to find the paragraph by index.
    fixture.write_text(document(walk.label, revised=True))
    walk.leg("a changed copy replacing the body", TARGET, walk.release_refresh,
             lambda: browser_waits.wait_until(
                 page,
                 f"() => (document.getElementById('doc-body')?.textContent || '')"
                 f".includes({json.dumps(f'REVISED-{walk.label}')})"
                 " && !document.querySelector('#doc-body .doc-fetching')",
                 "phone: the changed copy never landed"))
    drawn = page.evaluate("() => document.querySelectorAll('#doc-body > p').length")
    check(drawn == PARAGRAPHS, f"phone: the changed copy drew {drawn} paragraphs")
    walk.judge(walk.geometry(TARGET)["lit"] is True,
               "the changed copy left the read's paragraph unlit until a later report")
    if shots is not None:
        page.screenshot(path=str(shots / "phone-changed.png"))

    # The reader's finger leaves, and the same two things must not take them back.
    walk.scroll_away(TARGET + 2)
    walk.without_drag("Next after a touch drag away",
                      lambda: walk.next(TARGET + 1))
    check(walk.geometry(TARGET + 1)["lit"] is True,
          "phone: following pausing stopped the reports lighting blocks")
    font: list[ElementHandle] = []
    walk.without_drag("a reflow after a touch drag away",
                      lambda: font.append(larger_root(walk)), reflow=True)
    if shots is not None:
        page.screenshot(path=str(shots / "phone-left.png"))
    check(not walk.errors, f"phone: the page threw: {walk.errors}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report-only", action="store_true",
                        help="print what each leg measured without judging the hold, "
                             "for a baseline on a page without it")
    parser.add_argument("--screenshots", type=Path, default=None,
                        help="also write the held reader's shots under this directory")
    args = parser.parse_args()
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    port = harness.free_port()
    base = f"http://127.0.0.1:{port}"
    sidecar = ThreadingHTTPServer(("127.0.0.1", 0), harness.SidecarHandler)
    threading.Thread(target=sidecar.serve_forever, daemon=True).start()
    sidecar_base = f"http://127.0.0.1:{sidecar.server_address[1]}"
    notes: list[str] = []
    with tempfile.TemporaryDirectory(prefix="documents-paragraph-hold-") as tmp:
        work = Path(tmp)
        for label in ("desk", "phone"):
            text = document(label)
            check(len(text.encode()) > 16 * 1024,
                  f"the {label} document is {len(text.encode())} bytes, not a huge one")
            (work / f"parahold-{label}").write_text(text)
            notes.append(f"{label}: {len(text.encode())} bytes, {PARAGRAPHS} paragraphs")
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "documents-paragraph-hold-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            '[documents]\n'
            'paste_url_prefixes = ["https://paste.example/"]\n'
            'paste_command = ["/bin/cat", "--", "{}"]\n'
            '[read_aloud]\nbackend = "local"\n'
            f'[local_tts]\nendpoint = "{sidecar_base}"\nvoice = "check-voice"\n'
        )
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(
                server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                 {"text": "Docs: https://paste.example/parahold-desk"
                          " and https://paste.example/parahold-phone"})
            docs: list[dict[str, object]] = []

            def registered() -> bool:
                nonlocal docs
                call(base, "GET", f"/api/v1/channels/{CHANNEL}/page?limit=10&render=html",
                     WRITE_TOKEN)
                answer = call(base, "GET", "/api/v1/documents?limit=10", READ_TOKEN)
                docs = cast(list[dict[str, object]], answer["documents"])
                return len(docs) == 2

            browser_waits.wait_for_fixture(server, server_log, registered,
                                           "the fold to register 2 document(s)",
                                           detail=lambda: docs)
            with sync_playwright() as pw:
                browser = pw.chromium.launch(args=CHROMIUM_AUDIO_ARGS)

                def fresh(label: str, width: int, height: int, touch: bool) -> Walk:
                    harness.forget_synced_source(base)
                    context = browser.new_context(
                        viewport={"width": width, "height": height},
                        has_touch=touch, is_mobile=touch)
                    browser_waits.hot_host_timeouts(context)
                    page = context.new_page()
                    browser_waits.hot_host_timeouts(page)
                    page.add_init_script(
                        "try { localStorage.setItem('vibe-talk.token', "
                        f"{json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
                    page.add_init_script(harness.DEVICE_VOICE)
                    page.add_init_script(harness.MEDIA_PROBE)
                    page.add_init_script(FETCH_HOLD_JS)
                    page.goto(base + "/?v=docs", wait_until="load")
                    page.wait_for_selector("#documents-list .doc-card",
                                           timeout=browser_waits.HANG_BACKSTOP_MS)
                    return Walk(context, page, label, touch, args.report_only)

                desk = fresh("desk", 1100, 800, False)
                walk_desk(desk, args.screenshots)
                notes += desk.notes
                desk.context.close()
                phone = fresh("phone", 393, 852, True)
                walk_phone(phone, work / "parahold-phone", args.screenshots)
                notes += phone.notes
                phone.context.close()
                browser.close()
            for line in notes:
                print(line)
            print("documents paragraph hold browser check: "
                  + ("baseline reported, nothing judged" if args.report_only else
                     "the lit paragraph kept its pixel through the notice going, a changed "
                     "copy, the 900px measure both ways and a 150% root font, stood still "
                     "for theme and text size, landed in view from either fold and inside a "
                     "paragraph taller than the port, and a wheel and a touch drag both "
                     "left the reader where they went"))
            return 0
        finally:
            server.terminate()
            server.wait(timeout=10)
            sidecar.shutdown()


if __name__ == "__main__":
    sys.exit(main())
