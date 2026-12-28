#!/usr/bin/env python3
"""Pause a read, reply to the message by the phone's box, send it, and resume the read, in real Chromium.

`#554 read-pause-reply-resume`. The owner, 2026-10-26, in a car with the device voice: "When reading a
long message I hear something I want to reply to in the middle ... I press pause on the audio and then I
press the tiny little reply button. And then I press the microphone button and then I speak my reply and
press send ... when I dictated my message and pressed resume on the reading control it did nothing. No
sound came out."

Chrome on Android has no pause for speech: its `speechSynthesis.pause()` stops the voice, and `resume()`
does nothing (Chromium's `TtsPlatformImplAndroid::Pause` calls `StopSpeaking`, and its `Resume` is empty).
The stopped utterance is never ended, so the engine still counts it as current: a Resume that asks the
engine to resume is silence, until the page's watchdog gives up on the read a minute later.

It serves the checked-out page and the fake API of tests/read_aloud_views_browser.py (the agent's voice
streamed at speaking pace from its speech routes) on a phone's screen with touch, and puts in, before the
page loads, a device voice that behaves as Chrome's on Android does: each utterance starts, and ends
`MS_PER_CHAR` per character later; `pause()` silences the utterance under way and ends nothing;
`resume()` does nothing; `cancel()` empties the engine. Every utterance is recorded with its text and
when it started and ended.

For each voice: Read on, a tap on the replica's long first message, and once the read is into its second
sentence (the device's) or second block (the agent's), a tap on Read, which says Pause; Reply on the same
message, the reply typed into the box as dictation leaves it, and Send; then a tap on Read, which says
Resume. The read must go on from where it was held — the device voice from the start of the sentence it was
paused in, every later sentence after it in order; the agent's voice with its audio clock moving and its steer
count carrying on from the block it was paused in to its last, never back to an earlier one — with no error
shown, and the reply posted to the message being read. That behaviour is the gating verdict, and nothing else:
how soon the read is heard again after Resume is measured and printed for each voice but decides nothing, so a
hot host cannot fail it and a silent or restarted read cannot pass it; `--benchmark` enforces
`--resume-within-s` (default 4 s) as an opt-in speed measurement run outside the gate.

`#819 voice-page-quoted-reply-and-draft-chip`. The owner lost a dictated reply: in Reading mode with the
reader paused, the Quoted reply chip under selected words "cannot be pressed", as if something floating
covered it. So, with the agent's voice paused in its second block, on a phone's screen by touch and at a
desk by the mouse: words are selected near the top, the middle and the foot of the list, and at each the
chip is the topmost thing at its centre and around it, as is its twin, Quote reply in the read's
strip; a press of the chip opens the quick reply focused, which takes typed words and words committed as
dictation does, and sends them quoted; and a press of the twin opens it too.

`#821 voice-page-read-aloud-react`. With the agent's voice reading the long first message, at 360x780, 375x812
and 412x915 by touch and 1280x800 by mouse: the sentence being said is lit; Pause holds it, the same range
still lit across the checks that follow and quoted by React, and React stands at the far right of the arrows'
row, the arrows and the count between the row's edge and React, every arrow and React at least 48px tall on a
phone (52px drawn), the row one line.
React opens the quick reply quoting exactly the lit sentence, focused; a stand-in recognition (the browser's
`webkitSpeechRecognition`, which a phone's Chrome has) is started by the press, says it listens, and its words,
unsure then settled, land in the box, which the Draft chip then counts. And with no recognition at all, React
still opens the box focused and says to use the keyboard's microphone. The device voice, whose pause empties
its engine and lights no sentence, holds the block being read instead, and React quotes that.

`#2864 vibe-talk-react-keeps-reading`. The owner, 2026-11-22: "React button is dying for me without any explicit
error message. It just does nothing and exits reading". At a read's natural end the strip went at once and the list
grew into its room, so a React pressed a moment late landed on whatever stood there now: at 360x780 a row's Thread
button, which left reading with nothing opened; at 412x915 and 1280x800 a row, which read another message; with
Autoplay on, the next read's React, which quoted that read. So, on a phone by touch with Autoplay off, a phone with
it on, and a desk by mouse: the device voice reads the long first message to its end (page time moved by the walk a
step at a time under Playwright's clock, so React's moment after the read cannot pass while the host is slow to
tap), React is still the topmost thing where it stood while the read played, and a tap there opens the quick reply
quoting the message's last words, reading mode on, nothing else read (with Autoplay, the next read held behind the
box), and Send posts to the message heard.

Pass --web-root DIR to run against another copy of the page (the one before #554 fails at the device
voice's resume), --screenshots DIR to keep PNGs, and --benchmark to also fail when a resume is not heard
within --resume-within-s seconds (default 4).

`#1967 vibe-talk-reader-pause-on-any-composer`. The owner, in the car: a quote reply dialogue, docked,
"was still reading out loud and transcribing its own words into the quoted reply". So, for both voices
on a phone (and the agent's on a desk), with the read PLAYING — where the walks above always paused
by hand first — every enumerated path into a reply composer (the row's Reply, the selection chip, its
strip twin, the dock icon, React, the Draft chip, a tap into the docked box, and a focus put in it)
must hold the read with that composer focused, before any dictation can hear it; React's dictation
starts over that held read; Cancel and close leave it held; and a Send from such a composer-held
pause carries the read on from the sentence or block it was held in. Tap-to-pause times are printed.

`#3210 vt-reader-mic-toggle`. React's listening indicator is the toggle itself: icon and words, at
least 44px, pressed on open. A press aborts the recognition at once, keeps the words and the box's
focus, hears no late result, and stays up saying "Mic off"; typing and a second press resume after
what is there, by the keyboard too (Tab to it, Enter); focus leaving the pop-up stops it, and so
does closing it.
(The Draft chip is the one path a phone cannot even offer mid-play: the playing strip hides the
scroll-tools chips by design, so it is pressed from the held read and must open its composer held.)
"""

from __future__ import annotations

import argparse
import json
import os
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import offline_cache_browser as fixture
from inline_reply_browser import PHONE, press_reply, sign_in
from offline_cache_browser import Json, check
import read_aloud_views_browser
from read_aloud_views_browser import AUDIO_PROBE, STATE_S, VoicesApi, handler, paragraphs_of
from two_column_browser import Desk

from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Browser, BrowserContext, Page, Position

MESSAGE = "209"
LIST = "discord-log"
MS_PER_CHAR = 25
# How long the read may take to be heard again after Resume, under --benchmark only. The gating
# waits below poll for the resumed state itself to STATE_S (read_aloud_views_browser's bound, whose
# deadline only bounds a failure) and print this time; no gating verdict is taken in seconds.
RESUME_WITHIN_S = 4.0
# The agent voice's block length in the Quote and React walks, whose while-playing checks run
# before the Pause tap: the shared fake's one-second blocks can end under a saturated host before
# that tap lands (two 20-run proof series each lost run 17 there). Two-second blocks plus waits
# that accept the second block or a later one (`SECOND_BLOCK_JS`: an exact "2 of 3" poll can be
# missed whole between two starved evaluates) close that race without the eight-second blocks
# whose streamed-at-speaking-pace wall blew the step's 60 s CPU budget in a loaded gate (217 s
# wall); set on the fake API's module per run (its handler reads BLOCK_SECONDS when each ticket
# is asked for) and restored after.
STEADY_BLOCK_S = 2.0
# The strip shown with the read in its second of three blocks or its last: "into its second
# block", as the walks arrange, judged from the count the page draws, never from a stopwatch.
SECOND_BLOCK_JS = ("() => !document.getElementById('read-steer').hidden"
                   " && /^[23] of 3$/.test(document.getElementById('read-steer-count').textContent)")
# How often the state waits below poll the page: at Desk's 25 ms the CDP round-trips themselves
# are a measurable share of this step's CPU under gate contention, and no verdict here needs a
# state fresher than this — every wait still polls for the state itself to STATE_S.
POLL_MS = 100

# Chrome's device voice on Android: pause stops the voice and ends nothing; resume does nothing.
ANDROID_VOICE = """(() => {
  const spoken = [];
  window.deviceSpeech = spoken;
  const voice = {name: 'Check voice', lang: 'en-US', localService: true, default: true, voiceURI: 'check'};
  let current = null;
  const queue = [];
  const engine = {
    paused: false, pending: false,
    get speaking() { return current !== null; },
    getVoices: () => [voice], addEventListener() {}, removeEventListener() {},
    speak(utterance) {
      const entry = {text: String(utterance.text), started: null, ended: null, silenced: null, utterance};
      spoken.push(entry);
      queue.push(entry);
      if (current === null && !this.paused) next();
    },
    cancel() {
      for (const entry of [current, ...queue]) if (entry && entry.ended === null) entry.silenced = performance.now();
      current = null;
      queue.length = 0;
      this.paused = false;
    },
    pause() {
      this.paused = true;
      if (current !== null && current.silenced === null) current.silenced = performance.now();
    },
    resume() { this.paused = false; },
  };
  const next = () => {
    current = queue.shift() || null;
    if (current === null) return;
    const entry = current;
    setTimeout(() => {
      if (entry.silenced !== null) return;
      entry.started = performance.now();
      if (entry.utterance.onstart) entry.utterance.onstart({});
      setTimeout(() => {
        if (entry.silenced !== null) return;
        entry.ended = performance.now();
        current = null;
        if (entry.utterance.onend) entry.utterance.onend({});
        if (!engine.paused) next();
      }, %d * entry.text.length);
    }, 30);
  };
  Object.defineProperty(window, 'speechSynthesis', {value: engine, configurable: true});
  window.SpeechSynthesisUtterance = function (text) { this.text = text; };
})();""" % MS_PER_CHAR

SPOKEN_JS = "() => window.deviceSpeech.map(({text, started, ended, silenced}) => ({text, started, ended, silenced}))"



# `#2526 read-pause-tap-before-start-follow`. A press of Read starts a read at once, from the first
# message on screen (`#2003`), and when that read's first block starts, its row is brought into the
# band (`#1588`), moving the list. Under load that start came after a walk had centred its own row,
# waited two frames and measured it, so the walk tapped where the row had been and its read never
# began ("the read never reached its second block"; a 25 % CPU quota showed the row 1,670 px off
# screen at the tap). So every walk that taps a row: centres it; waits for the list and the row to
# stand still (consecutive equal samples, `#1512`, never two frames a loaded host can outrun); taps
# the row's body through Playwright, which measures at the tap and checks the point hits it; and
# requires that row's read to have started (or been asked for), naming a missed tap as one. The
# press's own read is left as it is, still being fetched or already playing: the tap takes over
# from either, as it did before.
def stand_still(desk: Desk, who: str, row: str | None = None) -> None:
    """The list (and `row`, if named) reads the same over consecutive frame-separated samples."""
    page = desk.page
    snap = ("(selector) => { const a = document.getElementById('scroll-area'); "
            "const r = selector ? document.querySelector(selector) : null; "
            "return JSON.stringify([a.scrollTop, a.scrollHeight, a.clientHeight, "
            "r ? Math.round(r.getBoundingClientRect().top) : null]); }")
    deadline = time.monotonic() + max(STATE_S, browser_waits.HANG_BACKSTOP_MS / 1000)
    last, stable = None, 0
    while True:
        page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
        now = str(page.evaluate(snap, row))
        stable = stable + 1 if now == last else 0
        last = now
        if stable >= 2:
            return
        check(time.monotonic() < deadline, f"{who}: the list never stood still; last {now}")
        page.wait_for_timeout(POLL_MS)


def tap_row_body(desk: Desk, row: str, touch: bool, who: str) -> None:
    """Centre `row`, let the list stand still, tap its body near its top-left, and see its read start."""
    page = desk.page
    body = page.locator(f"{row} .body").first
    box = None
    # `#3224`: centre it again until it stands on screen. A scripted scroll isn't a reader's
    # touch, so the page still follows the foot, and a summary landing during the settle took
    # the list back there — the row measured a thousand pixels off screen and the tap went
    # nowhere. A reader's own scroll registers and holds; this setup only has to arrive.
    for _attempt in range(10):
        page.evaluate("(selector) => document.querySelector(selector).scrollIntoView({block: 'center'})", row)
        stand_still(desk, who, row)
        box = body.bounding_box()
        if box is not None and 0 <= box["y"] and box["y"] + box["height"] <= float(page.evaluate("() => innerHeight")):
            break
    check(box is not None and 0 <= box["y"], f"{who}: the row's body never stood on screen to tap: {box}")
    assert box is not None
    # Clear of the thread strip's hit box, which stands over the row's first pixels since `#3221`.
    position: Position = {"x": 24.0, "y": min(10.0, box["height"] / 2)}
    if touch:
        body.tap(position=position)
    else:
        body.click(position=position)
    desk.wait_for(
        f"() => {{ const r = document.querySelector({json.dumps(row)}); return Boolean(r) "
        "&& (r.getAttribute('data-reading') === 'true' || r.getAttribute('data-pending') === 'true'); }",
        f"{who}: the tap on the row did not start its read", STATE_S)


class PauseDesk(Desk):
    """A Desk whose state waits use the hang backstop unless a longer bound is named.

    Desk's own default is 10s, which a CPU-quota-saturated proof scope can outrun while the page
    behaves (run 17 of the first 20-run pause proof died in a React pause wait); STATE_S (30s)
    proved no safer on a hot host (#2077: a re-gate died reaching the second block). Every wait
    in this file polls a page state and judges no elapsed time, so widening only bounds
    failures. The poll itself runs at POLL_MS, not Desk's 25 ms (see POLL_MS).
    """

    def wait_for(self, condition: str, why: str, seconds: float = STATE_S) -> None:
        deadline = time.monotonic() + max(seconds, browser_waits.HANG_BACKSTOP_MS / 1000)
        while time.monotonic() < deadline and not self.page.evaluate(condition):
            self.page.wait_for_timeout(POLL_MS)
        check(bool(self.page.evaluate(condition)), f"{self.label}: {why}")


def wait_until(page: Page, condition: str, why: str,
               seconds: float = browser_waits.HANG_BACKSTOP_MS / 1000) -> None:
    deadline = time.monotonic() + max(seconds, browser_waits.HANG_BACKSTOP_MS / 1000)
    while time.monotonic() < deadline and not page.evaluate(condition):
        page.wait_for_timeout(POLL_MS)
    check(bool(page.evaluate(condition)), why)


def block_of(count: str) -> tuple[int, int] | None:
    """(block, blocks) of a steer count "k of n"; None for anything else (the "" a hidden strip records)."""
    parts = count.split(" of ")
    if len(parts) != 2:
        return None
    try:
        return int(parts[0]), int(parts[1])
    except ValueError:
        return None


def tap(page: Page, selector: str) -> None:
    box = page.locator(selector).first.bounding_box()
    check(box is not None, f"{selector} is not drawn to tap")
    assert box is not None
    page.touchscreen.tap(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)


def label(page: Page) -> str:
    return str(page.evaluate("() => document.getElementById('read-aloud-label').textContent"))


def open_page(browser: Browser, width: int, height: int, touch: bool) -> tuple[BrowserContext, Page, str]:
    """One walk's page: a fresh context of the run's one browser, at its own size and touch.

    The eleven walks once launched eleven persistent browsers; one launch with a fresh
    storage-isolated context per walk keeps every walk's sign-in and state its own for a
    fraction of the step's CPU (a browser launch costs seconds of it, a context does not).
    """
    context = browser.new_context(viewport={"width": width, "height": height}, color_scheme="dark",
                                    has_touch=touch, is_mobile=touch)
    browser_waits.hot_host_timeouts(context)
    return context, context.new_page(), browser.version


def walk(desk: Desk, api: VoicesApi, voice: str, args: argparse.Namespace) -> None:
    page = desk.page
    sign_in(desk)
    if voice == "device":
        page.click("#audio-source")
        desk.wait_for("() => document.getElementById('audio-source').getAttribute('aria-checked') === 'false'",
                      "the audio switch did not choose the device voice", STATE_S)
    tap(page, "#read-aloud")
    desk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') === 'true'",
                  f"{voice}: Read did not turn on", STATE_S)
    row = f"#{LIST} > li[data-id='{MESSAGE}']"
    tap_row_body(desk, row, True, voice)

    # Into the message: its second sentence being said, or its second block heard. The waits themselves
    # pin that position (started utterances for the device, the steer count for the agent), and
    # paused_in below is derived from the started entries, so no dwell is needed to settle into them.
    if voice == "device":
        wait_until(page, "() => window.deviceSpeech.filter((one) => one.started !== null).length >= 2",
                   "device: the read never reached its second sentence")
    else:
        # `#2534 read-pause-held-sentence-moves`. Paused in the third block, the one of this message
        # whose two sentences draw a light (its first two are one sentence each and draw none), so the
        # held light's checks below run on every run. They ran only when a slow run happened to pause
        # there, which is how a held light lost to the row's redraw passed for months.
        desk.wait_for("() => !document.getElementById('read-steer').hidden"
                      " && document.getElementById('read-steer-count').textContent === '3 of 3'"
                      f" && ({LIT_JS})() !== null",
                      "agent: the read never lit a sentence in its third block", STATE_S)
    desk.check(label(page) == "Pause", f"{voice}: Read says {label(page)!r} while the read plays")
    tap(page, "#read-aloud")
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Resume'",
                  f"{voice}: Pause did not hold the read", STATE_S)
    desk.check(label(page) == "Resume", f"{voice}: Pause left Read saying {label(page)!r}")
    # The held identity, captured once the read is held: everything Resume will be judged against.
    # The setup arranges the pause in the second block, but under load the read may reach its last
    # block before the Pause tap lands, so correctness after Resume is defined from the CAPTURED
    # block, not from an assumed "2 of 3": the read must carry on from the captured block to its
    # last and never show an earlier one. Captured at block 1 would make a restart from the top
    # invisible to that sequence, and the setup waits for block 2, so the capture is checked to be
    # in block 2 or later — an arranged-state check, not a timing one.
    held = page.evaluate(SPOKEN_JS) if voice == "device" else []
    paused_in = next((one["text"] for one in reversed(held) if one["started"] is not None), "")
    held_started = sum(1 for one in held if one["started"] is not None)
    sources_at_pause = page.evaluate("() => window.audioProbe.sources.length")
    held_count = str(page.evaluate("() => document.getElementById('read-steer-count').textContent")) if voice == "agent" else ""
    held_block = block_of(held_count) if voice == "agent" else None
    held_k, held_n = held_block if held_block is not None else (0, 0)
    steps_at_pause = int(page.evaluate("() => window.steerSteps.length")) if voice == "agent" else 0
    held_lit = page.evaluate(LIT_JS) if voice == "agent" else None
    if voice == "agent":
        desk.check(held_lit is not None, "agent: the pause held no lit sentence, so the held light would go unchecked")
    if voice == "agent":
        desk.check(held_block is not None and 2 <= held_k <= held_n,
                   f"agent: the read was paused at {held_count!r}, not in its second or a later block")
    desk.shot("1-paused")

    # Reply to the message being read, as the phone's box takes dictation, and Send.
    sent = len(api.posted())
    press_reply(desk, LIST, MESSAGE, touch=True)
    page.fill("#reply-text", "Yes, the migration finished overnight")
    desk.shot("2-reply")
    tap(page, "#reply-send")
    desk.wait_for("() => document.getElementById('column-reply').hidden",
                  f"{voice}: Send did not put the box away", STATE_S)
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while time.monotonic() < deadline and len(api.posted()) <= sent:
        page.wait_for_timeout(POLL_MS)
    posted = api.posted()[sent:]
    desk.check(len(posted) == 1 and posted[0].get("reply_to") == MESSAGE, f"{voice}: what was posted was {posted}")
    desk.settled()
    # Still held, proven by the snapshot, not by dwelling: a read that carried on by itself while the
    # reply was made and sent would have started an utterance (device), moved the steer count
    # or the lit sentence (agent), or stopped saying Resume. The agent's source count
    # is not such a sign: later blocks are fetched and buffered ahead while the read is held.
    desk.check(label(page) == "Resume", f"{voice}: after the reply was sent Read says {label(page)!r}, not Resume")
    if voice == "device":
        held_now = page.evaluate(SPOKEN_JS)
        started_now = [one["text"] for one in held_now if one["started"] is not None]
        desk.check(len(started_now) == held_started,
                   f"device: utterances started while the read was held: {started_now[held_started:]!r}")
    else:
        count_now = str(page.evaluate("() => document.getElementById('read-steer-count').textContent"))
        desk.check(count_now == held_count,
                   f"agent: the read moved while held: count {held_count!r} -> {count_now!r}")
        if held_lit is not None:
            # The highlight can read empty for a frame while the send settles (#2077); wait for
            # the held sentence itself, as settled()'s own contract requires. Movement through
            # the hold is still proven by the steer count and hold steps checked either side.
            desk.wait_for(f"() => ({LIT_JS})() === {json.dumps(held_lit)}",
                          f"agent: the lit sentence moved while held (held {held_lit!r})", STATE_S)
        hold_steps = page.evaluate(f"() => window.steerSteps.slice({steps_at_pause})")
        desk.check(all(str(one["count"]) in (held_count, "") for one in hold_steps),
                   f"agent: the steer count moved while held: {hold_steps}")
    steps_at_resume = int(page.evaluate("() => window.steerSteps.length")) if voice == "agent" else 0
    desk.shot("3-sent")

    # Resume: the read is heard again, from where it was held. Every wait here polls for the resumed
    # state itself to STATE_S; how long it took is printed (and, under --benchmark, judged) after.
    resumed_at = page.evaluate("() => performance.now()")
    resumed_wall = time.monotonic()
    tap(page, "#read-aloud")
    if voice == "device":
        wait_until(page, f"() => window.deviceSpeech.some((one) => one.started !== null && one.started > {resumed_at})",
                   "device: Resume was silent: no utterance started after it", STATE_S)
        after = [one for one in page.evaluate(SPOKEN_JS) if one["started"] is not None and one["started"] > resumed_at]
        # On the page's own clock: Resume's tap to the first utterance heard again.
        resume_s = (min(one["started"] for one in after) - resumed_at) / 1000
        print(f"device: resume latency {resume_s:.3f}s "
              f"(budget {args.resume_within_s:.1f}s, benchmark only)", flush=True)
        desk.check(after[0]["text"] == paused_in,
                   f"device: Resume began with {after[0]['text']!r}, not the sentence paused in, {paused_in!r}")
        if args.benchmark:
            desk.check(resume_s <= args.resume_within_s,
                       f"device: Resume took {resume_s:.3f}s, over --resume-within-s {args.resume_within_s}")
        words = " ".join(" ".join(paragraphs_of(MESSAGE)).split())
        tail = words[words.index(paused_in):]
        wait_until(page, f"() => window.deviceSpeech.filter((one) => one.ended !== null).map((one) => one.text)"
                   f".join(' ').endsWith({tail[-40:]!r})", "device: the resumed read did not reach the message's end",
                   max(STATE_S, MS_PER_CHAR * len(tail) / 1000 + STATE_S))
        heard = [one["text"] for one in page.evaluate(SPOKEN_JS)
                 if one["started"] is not None and one["started"] > resumed_at and one["ended"] is not None]
        desk.check(" ".join(heard) == tail, f"device: after Resume the voice said {heard}, not the rest from the "
                   f"sentence paused in: {tail!r}")
        desk.notes.append(f"resumed in {resume_s:.2f}s, {len(heard)} sentence(s) from {paused_in[:40]!r}")
    else:
        desk.wait_for(f"() => window.audioProbe.sources.length > {sources_at_pause}"
                      " || (window.audioProbe.contexts.slice(-1)[0] || {}).state === 'running'",
                      "agent: Resume was silent", STATE_S)
        # The clock must run: 0.15 s of audio played. A loaded host can starve the audio thread, so
        # this waits for the clock to move to STATE_S, not a fixed window (read_aloud_views' shape).
        clock = page.evaluate("() => window.audioProbe.contexts.slice(-1)[0].currentTime")
        started = time.monotonic()
        moved = 0.0
        while moved <= 0.15 and time.monotonic() - started < STATE_S:
            page.wait_for_timeout(POLL_MS)
            moved = page.evaluate("() => window.audioProbe.contexts.slice(-1)[0].currentTime") - clock
        desk.check(moved > 0.15, f"agent: after Resume the audio clock stood still "
                                 f"({moved:.3f}s in {time.monotonic() - started:.1f}s)")
        resume_s = time.monotonic() - resumed_wall
        print(f"agent: resume latency {resume_s:.3f}s to a moving clock "
              f"(budget {args.resume_within_s:.1f}s, benchmark only)", flush=True)
        # Identity, from the steer steps the probe recorded after the Resume tap: the read leaves the
        # captured block for its last (or, captured in its last, plays out until the strip goes). Any
        # step back below the captured block — "1 of 3" after a "2 of 3" pause — is a restart from
        # the top, which a clock and a final count alone would pass.
        desk.wait_for(f"() => window.steerSteps.slice({steps_at_resume})"
                      f".some((step) => step.count === '{held_n} of {held_n}')"
                      " || document.getElementById('read-steer').hidden",
                      "agent: the resumed read never reached its last block", STATE_S)
        steps_after = page.evaluate(f"() => window.steerSteps.slice({steps_at_resume})")
        counts_after = [str(one["count"]) for one in steps_after]
        blocks_after = [pair for pair in (block_of(count) for count in counts_after) if pair is not None]
        desk.check(all(blocks == held_n for _block, blocks in blocks_after),
                   f"agent: after Resume the steer counted {counts_after}, not blocks of {held_n}")
        forward = [block for block, _blocks in blocks_after]
        desk.check(all(block >= held_k for block in forward) and forward == sorted(forward),
                   f"agent: Resume went back from the held {held_count!r}: steer steps after it were "
                   f"{counts_after} (a restart from block 1 would say so here)")
        desk.check(held_k == held_n or held_n in forward,
                   f"agent: the resumed read never reached '{held_n} of {held_n}': steer steps after "
                   f"Resume were {counts_after}")
        if args.benchmark:
            desk.check(resume_s <= args.resume_within_s,
                       f"agent: Resume took {resume_s:.3f}s, over --resume-within-s {args.resume_within_s}")
        desk.notes.append(f"resumed in {resume_s:.2f}s from {held_count!r}, the clock moved and the steer "
                          f"steps went {counts_after} to the last block")
    error = page.evaluate("() => document.getElementById('error').textContent")
    desk.check(error == "", f"{voice}: an error was shown: {error!r}")
    desk.shot("4-resumed")


# `#1967 vibe-talk-reader-pause-on-any-composer`. Every element that can put the cursor into a reply
# composer, enumerated from the page: a row's Reply button (`.reply-button`, also its Quote reply
# form), the selection chip (`#selection-chip`) and its strip twin (`#read-steer-quote`), React
# (`#read-react`), the floating box's dock icon (`#quick-reply-dock`), the Draft chip
# (`#draft-chip`), and the two composers themselves (`#reply-text`, `#quick-reply-text`) by tap or
# by focus. New paths are caught because every one of them ends in a focus on one of the two
# composers, which the page's one `focusin` choke point holds the read for.
COMPOSER_OPENERS = ["selection-chip", "read-steer-quote", "read-react", "quick-reply-dock", "draft-chip",
                    "reply-text", "quick-reply-text"]


def start_reading(desk: Desk, voice: str, touch: bool) -> None:
    """Sign in and get the long first message reading into its second sentence or block."""
    page = desk.page
    sign_in(desk)
    if voice == "device":
        page.click("#audio-source")
        desk.wait_for("() => document.getElementById('audio-source').getAttribute('aria-checked') === 'false'",
                      "composer-pause: the audio switch did not choose the device voice", STATE_S)
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') === 'true'",
                  "composer-pause: Read did not turn on", STATE_S)
    row = f"#{LIST} > li[data-id='{MESSAGE}']"
    tap_row_body(desk, row, touch, "composer-pause")
    if voice == "device":
        wait_until(page, "() => window.deviceSpeech.filter((one) => one.started !== null).length >= 2",
                   "composer-pause, device: the read never reached its second sentence")
    else:
        desk.wait_for(SECOND_BLOCK_JS, "composer-pause, agent: the read never reached its second block", STATE_S)
    desk.check(label(page) == "Pause", f"composer-pause: Read says {label(page)!r} while the read plays")


def held_snapshot(desk: Desk, voice: str) -> Json:
    page = desk.page
    if voice == "device":
        return {"started": sum(1 for one in page.evaluate(SPOKEN_JS) if one["started"] is not None)}
    # `#2020`: events, not the audio clock. AudioContext.currentTime is a
    # free-running wall clock (it advances while the context runs, held
    # read or not, and its suspension lands async), so exact equality
    # across a settle window fails on a hot host while the read stands
    # still (gate sample: count "2 of 3" unmoved, clock +0.45s). The
    # strip count, the lit sentence and the steer-step count are the
    # read's own events: a chunk started during the hold moves one.
    return {"count": str(page.evaluate("() => document.getElementById('read-steer-count').textContent")),
            "lit": page.evaluate(LIT_JS),
            "steps": int(page.evaluate("() => window.steerSteps.length"))}


def check_held_still(desk: Desk, voice: str, where: str, held: Json) -> None:
    desk.settled()
    now = held_snapshot(desk, voice)
    desk.check(now == held, f"{where}: the read moved while its composer held it: {held} -> {now}")


def expect_paused_focused(desk: Desk, voice: str, where: str, box_id: str, began: float) -> Json:
    """The choke point's verdict: Read says Resume, the named composer has the focus, and the read
    has not moved. How long the pause took is printed (timing decides nothing, #1250)."""
    page = desk.page
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Resume'",
                  f"{where}: the read was not paused by the composer path", STATE_S)
    desk.wait_for(f"() => document.activeElement && document.activeElement.id === {box_id!r}",
                  f"{where}: the focus never landed in #{box_id}", STATE_S)
    print(f"{voice}/{where}: tap-to-pause {(time.monotonic() - began) * 1000:.0f}ms (printed only)", flush=True)
    desk.check(page.evaluate("() => document.activeElement && document.activeElement.id") == box_id,
               f"{where}: the focus is not in #{box_id}")
    return held_snapshot(desk, voice)


def press_any(page: Page, selector: str, touch: bool) -> None:
    """Press as `press` does, by the element itself where it is not drawn (a one-block read's strip)."""
    if page.locator(selector).first.bounding_box() is None:
        page.evaluate("(selector) => document.querySelector(selector).click()", selector)
    else:
        press(page, selector, touch)


def resume_reading(desk: Desk, voice: str, touch: bool) -> None:
    page = desk.page
    marker = page.evaluate("() => performance.now()")
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Pause'",
                  "composer-pause: Resume did not carry the read on", STATE_S)
    if voice == "device":
        wait_until(page, f"() => window.deviceSpeech.some((one) => one.started !== null && one.started > {marker})",
                   "composer-pause, device: the resumed read was silent")
    else:
        desk.wait_for(SECOND_BLOCK_JS, "composer-pause, agent: the resumed read left its held blocks", STATE_S)


def composer_pause_walk(desk: Desk, api: VoicesApi, voice: str, touch: bool) -> None:
    """`#1967`: while reading, EVERY enumerated path into a reply composer pauses first; a Send from
    a composer-held pause resumes from where it was held; Cancel and close leave it paused."""
    page = desk.page
    for opener in COMPOSER_OPENERS:
        desk.check(page.evaluate(f"() => document.getElementById({opener!r}) !== null"),
                   f"composer-pause: #{opener} is not in the page; the enumeration is stale")
    start_reading(desk, voice, touch)

    # 1. The row's Reply button, while playing: the docked composer, focused, the read held.
    began = time.monotonic()
    press_reply(desk, LIST, MESSAGE, touch=touch)
    held = expect_paused_focused(desk, voice, "reply-while-playing", "reply-text", began)
    check_held_still(desk, voice, "reply-while-playing", held)
    desk.shot("composer-reply-paused")
    # Cancel with nothing written closes at once and leaves the read paused (existing behaviour).
    press(page, "#reply-cancel", touch)
    desk.wait_for("() => document.getElementById('column-reply').hidden",
                  "composer-pause: Cancel did not put the docked reply away", STATE_S)
    desk.check(label(page) == "Resume", "composer-pause: Cancel resumed a read it should leave paused")
    resume_reading(desk, voice, touch)

    # 2. The selection chip, while playing: the floating composer, focused, the read held.
    page.evaluate(SELECT_JS, [LIST, MESSAGE, 2, 22])
    desk.wait_for("() => !document.getElementById('selection-chip').hidden",
                  "composer-pause: no selection chip while the read plays", STATE_S)
    began = time.monotonic()
    press(page, "#selection-chip", touch)
    held = expect_paused_focused(desk, voice, "chip-while-playing", "quick-reply-text", began)
    check_held_still(desk, voice, "chip-while-playing", held)
    desk.shot("composer-chip-paused")
    # Its strip twin, from the same held words, while the read stays held by the chip's pause.
    page.keyboard.press("Escape")
    desk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "composer-pause: Esc did not close the floating reply", STATE_S)
    desk.check(label(page) == "Resume", "composer-pause: closing the floating reply resumed the read")
    page.evaluate(SELECT_JS, [LIST, MESSAGE, 30, 50])
    desk.wait_for("() => !document.getElementById('read-steer-quote').hidden"
                  " && document.getElementById('read-steer-quote').getClientRects().length > 0",
                  "composer-pause: no Quote reply in the strip to press", STATE_S)
    began = time.monotonic()
    press(page, "#read-steer-quote", touch)
    expect_paused_focused(desk, voice, "strip-quote-while-held", "quick-reply-text", began)
    desk.shot("composer-strip-paused")
    # 3. The dock icon: the floating draft docks into the stream composer, still held, focused there.
    began = time.monotonic()
    press(page, "#quick-reply-dock", touch)
    expect_paused_focused(desk, voice, "dock-while-held", "reply-text", began)
    desk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "composer-pause: docking left the floating reply up", STATE_S)
    desk.shot("composer-docked-paused")
    # The docked box holds the quote, so Cancel asks "Discard this draft?" first (as it does for any
    # words); answering Yes is what puts it away.
    press(page, "#reply-cancel", touch)
    desk.wait_for("() => !document.getElementById('reply-discard').hidden",
                  "composer-pause: Cancel on the docked quote asked no discard question", STATE_S)
    press(page, "#reply-discard-yes", touch)
    desk.wait_for("() => document.getElementById('column-reply').hidden",
                  "composer-pause: Cancel did not put the docked reply away after docking", STATE_S)
    desk.check(label(page) == "Resume", "composer-pause: Cancel after docking resumed the read")
    resume_reading(desk, voice, touch)

    # 4. React, while playing: pauses first, dictation starts, and its words are the typist's own
    # stand-in's — with the read held throughout, so none of the reader's speech can land in the box.
    began = time.monotonic()
    press_any(page, "#read-react", touch)
    held = expect_paused_focused(desk, voice, "react-while-playing", "quick-reply-text", began)
    desk.wait_for("() => window.recognitionStarts >= 1", "composer-pause: React started no dictation", STATE_S)
    desk.check(label(page) == "Resume", "composer-pause: dictation is listening over a read that is not paused")
    # The dictated words themselves, settled in the box: the Draft chip below counts those, and
    # closing before they land would keep no draft at all.
    desk.wait_for("() => document.getElementById('quick-reply-text').value.endsWith('please check the replica')",
                  "composer-pause: React's dictated words did not land in the box", STATE_S)
    check_held_still(desk, voice, "react-while-playing", held)
    desk.shot("composer-react-paused")
    page.keyboard.press("Escape")
    desk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "composer-pause: Esc left the React reply up", STATE_S)
    desk.check(label(page) == "Resume", "composer-pause: closing the React reply resumed the read")
    # 5. The Draft chip those words left behind. While a phone's read PLAYS, the strip layout hides
    # the scroll-tools chips by design (15-dock: only the jump-back-to-reading chip stays), so the
    # chip cannot be tapped mid-play at all; its earliest press is from a held read, and it must
    # open its composer with the read still held.
    desk.wait_for("() => !document.getElementById('draft-chip').hidden",
                  "composer-pause: the Draft chip does not count the React draft", STATE_S)
    desk.check(page.evaluate("() => document.getElementById('draft-chip').getClientRects().length") > 0,
               "composer-pause: the Draft chip is counted but not drawn over a held read")
    began = time.monotonic()
    press(page, "#draft-chip", touch)
    expect_paused_focused(desk, voice, "draft-chip-from-held", "quick-reply-text", began)
    page.keyboard.press("Escape")
    desk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "composer-pause: Esc left the Draft chip's reply up", STATE_S)
    desk.check(label(page) == "Resume", "composer-pause: closing the Draft chip's reply resumed the read")
    resume_reading(desk, voice, touch)

    # 6. The composers themselves: with the docked reply open under a resumed read, a tap into its
    # box, and then a programmatic (keyboard-shortcut) focus, each hold the read again.
    press_reply(desk, LIST, MESSAGE, touch=touch)
    desk.check(label(page) == "Resume", "composer-pause: Reply did not hold the read for the tap path")
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Pause'",
                  "composer-pause: the read did not resume under its open reply", STATE_S)
    began = time.monotonic()
    page.locator("#reply-text").scroll_into_view_if_needed()
    press(page, "#reply-text", touch)
    held = expect_paused_focused(desk, voice, "tap-into-docked-while-playing", "reply-text", began)
    check_held_still(desk, voice, "tap-into-docked-while-playing", held)
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Pause'",
                  "composer-pause: the read did not resume for the focus path", STATE_S)
    began = time.monotonic()
    page.evaluate("() => document.getElementById('reply-text').focus()")
    expect_paused_focused(desk, voice, "focus-into-docked-while-playing", "reply-text", began)

    # 7. Send from this composer-held pause: the read carries on from where it was held.
    held = held_snapshot(desk, voice)
    paused_in = ""
    started_before = 0
    if voice == "device":
        spoken = [one for one in page.evaluate(SPOKEN_JS) if one["started"] is not None]
        paused_in = spoken[-1]["text"] if spoken else ""
        started_before = len(spoken)
    sent = len(api.posted())
    page.fill("#reply-text", "Yes, send resumes the read")
    began = time.monotonic()
    page.locator("#reply-send").scroll_into_view_if_needed()
    press(page, "#reply-send", touch)
    desk.wait_for("() => document.getElementById('column-reply').hidden",
                  "composer-pause: Send did not put the docked reply away", STATE_S)
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while time.monotonic() < deadline and len(api.posted()) <= sent:
        page.wait_for_timeout(POLL_MS)
    posted = api.posted()[sent:]
    desk.check(len(posted) == 1 and posted[0].get("reply_to") == MESSAGE,
               f"composer-pause: what was posted was {posted}")
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Pause'",
                  "composer-pause: Send from a composer-held pause did not resume the read", STATE_S)
    print(f"{voice}/send-resume: send-to-resume {(time.monotonic() - began) * 1000:.0f}ms (printed only)", flush=True)
    if voice == "device":
        wait_until(page, "() => window.deviceSpeech.filter((one) => one.started !== null).length > "
                   + str(started_before), "composer-pause, device: no utterance after Send", STATE_S)
        after = [one for one in page.evaluate(SPOKEN_JS) if one["started"] is not None]
        desk.check(after[started_before]["text"] == paused_in,
                   f"composer-pause, device: after Send the voice said {after[started_before]['text']!r}, "
                   f"not the sentence paused in, {paused_in!r}")
    else:
        clock = page.evaluate("() => readAloudOwner().readAloudContext.currentTime")
        started = time.monotonic()
        moved = 0.0
        while moved <= 0.15 and time.monotonic() - started < STATE_S:
            page.wait_for_timeout(POLL_MS)
            moved = page.evaluate("() => readAloudOwner().readAloudContext.currentTime") - clock
        desk.check(moved > 0.15, "composer-pause, agent: after Send the audio clock stood still")
        count_now = str(page.evaluate("() => document.getElementById('read-steer-count').textContent"))
        held_block = block_of(str(held["count"]))
        now_block = block_of(count_now)
        desk.check(held_block is None or now_block is None or now_block[0] >= held_block[0],
                   f"composer-pause, agent: Send resumed at {count_now!r}, back from the held {held['count']!r}")
    error = page.evaluate("() => document.getElementById('error').textContent")
    desk.check(error == "", f"composer-pause: an error was shown: {error!r}")
    desk.shot("composer-sent-resumed")
    desk.notes.append("every enumerated composer path paused while playing; Send resumed from the held place")


def run_composer_pause(browser: Browser, args: argparse.Namespace, voice: str, touch: bool) -> str:
    previous_block_s = read_aloud_views_browser.BLOCK_SECONDS
    if voice == "agent":
        read_aloud_views_browser.BLOCK_SECONDS = STEADY_BLOCK_S
    api = VoicesApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    width, height = PHONE if touch else (1280, 800)
    try:
        context, page, version = open_page(browser, width, height, touch)
        errors: list[str] = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.add_init_script(AUDIO_PROBE)
        page.add_init_script(ANDROID_VOICE)
        page.add_init_script(FAKE_RECOGNITION)
        desk = PauseDesk(page, args.screenshots, f"composer-pause-{voice}-{width}", width, height)
        page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
        composer_pause_walk(desk, api, voice, touch)
        check(not errors, f"composer-pause {voice} {width}x{height}: the page threw: {errors}")
        context.close()
        return f"{version}, composer-pause at {width}x{height}, the {voice} voice: " + "; ".join(desk.notes)
    finally:
        read_aloud_views_browser.BLOCK_SECONDS = previous_block_s
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


# `#819`: the words of the message being read, from offset `start` of its longest run of text to `end`,
# selected, and their box.
SELECT_JS = """([list, id, start, end]) => {
  const row = document.querySelector(`#${list} > li[data-id='${id}']`);
  const walker = document.createTreeWalker(row.querySelector('.body'), NodeFilter.SHOW_TEXT);
  let text = null;
  for (let node = walker.nextNode(); node; node = walker.nextNode()) if (!text || node.data.length > text.data.length) text = node;
  const range = document.createRange();
  range.setStart(text, Math.min(start, text.data.length - 1));
  range.setEnd(text, Math.min(end, text.data.length));
  getSelection().removeAllRanges();
  getSelection().addRange(range);
  const r = range.getBoundingClientRect();
  return {top: r.top, bottom: r.bottom};
}"""

# `#819`: whether `id`'s element is what a finger meets at its centre, at its top and foot in the middle, and at
# the middle of each rounded end (half its height in: a pill's corners are not its own), and if not, what is.
TOPMOST_JS = """(id) => {
  const node = document.getElementById(id);
  if (!node || node.hidden || !node.getClientRects().length) return {shown: false};
  const r = node.getBoundingClientRect();
  const [x, y] = [r.left + r.width / 2, r.top + r.height / 2];
  const points = [[x, y], [x, r.top + 2], [x, r.bottom - 2], [r.left + r.height / 2, y], [r.right - r.height / 2, y]];
  const over = points.map(([x, y]) => document.elementFromPoint(x, y)).filter((at) => !node.contains(at))
    .map((at) => (at && (at.id || String(at.className) || at.tagName)) || 'nothing');
  return {shown: true, over, box: {top: r.top, bottom: r.bottom, left: r.left, right: r.right}};
}"""


def press(page: Page, selector: str, touch: bool) -> None:
    box = page.locator(selector).first.bounding_box()
    check(box is not None, f"{selector} is not drawn to press")
    assert box is not None
    x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
    if touch:
        page.touchscreen.tap(x, y)
    else:
        page.mouse.click(x, y)


def quote_walk(desk: Desk, api: VoicesApi, touch: bool) -> None:
    """`#819`: the chip, and its twin in the strip, pressed in a paused read; the quick reply typed and dictated into."""
    page = desk.page
    sign_in(desk)
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') === 'true'",
                  "quote: Read did not turn on", STATE_S)
    row = f"#{LIST} > li[data-id='{MESSAGE}']"
    tap_row_body(desk, row, touch, "quote")
    desk.wait_for(SECOND_BLOCK_JS, "quote: the read never reached its second block", STATE_S)
    # Playing, the strip steers only: Quote reply waits for the read to be held.
    page.evaluate(SELECT_JS, [LIST, MESSAGE, 2, 22])
    desk.wait_for("() => !document.getElementById('selection-chip').hidden",
                  "quote: no chip while the read plays", STATE_S)
    desk.check(page.evaluate("() => document.getElementById('read-steer-quote').getClientRects().length") == 0,
               "quote: the strip offered Quote reply while the read played")
    page.evaluate("() => getSelection().removeAllRanges()")
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Resume' "
                  "&& document.documentElement.getAttribute('data-read-strip') === 'paused'",
                  "quote: Pause did not hold the read")
    desk.check(label(page) == "Resume", f"quote: Pause left Read saying {label(page)!r}")
    desk.check(page.evaluate("() => document.documentElement.getAttribute('data-read-strip')") == "paused",
               "quote: the strip does not say the read is paused")
    area = page.locator("#scroll-area").bounding_box()
    assert area is not None
    places = []
    for share in (0.15, 0.5, 0.8):
        words = page.evaluate(SELECT_JS, [LIST, MESSAGE, 2, 22])
        page.evaluate("(dy) => { document.getElementById('scroll-area').scrollTop += dy; }",
                      words["top"] - (area["y"] + area["height"] * share))
        desk.settled()
        words = page.evaluate(SELECT_JS, [LIST, MESSAGE, 2, 22])
        desk.wait_for("() => !document.getElementById('selection-chip').hidden", f"quote at {share}: no chip under the words")
        desk.settled()
        for twin, other in (("selection-chip", "read-steer-quote"), ("read-steer-quote", "selection-chip")):
            found = page.evaluate(TOPMOST_JS, twin)
            desk.check(found["shown"] is True, f"quote at {share}: #{twin} is not shown")
            # Each may stand over the other near the foot: a press of either is the same press.
            over = [one for one in found["over"] if one != other]
            desk.check(over == [], f"quote at {share}: #{twin} is covered by {over} at {found['box']}")
        places.append(f"{words['top']:.0f}")
        if share == 0.5:
            desk.shot("quote-paused")
    # The chip pressed: the quick reply, focused, typed into and dictated into, and sent quoted.
    words = page.evaluate(SELECT_JS, [LIST, MESSAGE, 2, 22])
    desk.wait_for("() => !document.getElementById('selection-chip').hidden", "quote: no chip to press")
    desk.settled()
    sent = len(api.posted())
    press(page, "#selection-chip", touch)
    desk.wait_for("() => !document.getElementById('quick-reply').hidden", "quote: the chip opened no quick reply")
    desk.wait_for("() => document.activeElement === document.getElementById('quick-reply-text')",
                  "quote: the quick reply did not take the focus")
    page.keyboard.type("typed, ")
    # What a phone's dictation leaves: text committed whole, as an input method commits it.
    page.keyboard.insert_text("and dictated")
    value = page.evaluate("() => document.getElementById('quick-reply-text').value")
    desk.check(value.endswith("typed, and dictated"), f"quote: the quick reply holds {value!r}")
    desk.shot("quote-typed")
    press(page, "#quick-reply-send", touch)
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline and len(api.posted()) <= sent:
        page.wait_for_timeout(POLL_MS)
    posted = api.posted()[sent:]
    text = str(posted[0].get("text", "")) if posted else ""
    desk.check(len(posted) == 1 and posted[0].get("reply_to") == MESSAGE and text.startswith("> ")
               and text.endswith("\n\ntyped, and dictated"), f"quote: what was posted was {posted}")
    # The twin in the strip, pressed: the quick reply too.
    # Once the reply has landed and its message's row is drawn again with it.
    page.wait_for_timeout(800)
    desk.settled()
    page.evaluate(SELECT_JS, [LIST, MESSAGE, 30, 50])
    desk.wait_for("() => !document.getElementById('read-steer-quote').hidden"
                  " && document.getElementById('read-steer-quote').getClientRects().length > 0",
                  "quote: no Quote reply in the strip")
    desk.settled()
    # `#3224`: pressed at an exposed end, not its centre. Shorter rows put the selected words
    # lower on a desk, and the selection chip's row now stands over the strip button's middle;
    # a reader presses the part they can see, and the walk checks that part is the button's.
    at = page.evaluate("""() => { const q = document.getElementById('read-steer-quote');
        const r = q.getBoundingClientRect();
        for (const share of [0.5, 0.1, 0.9, 0.25, 0.75]) {
          const x = r.left + r.width * share, y = r.top + r.height / 2;
          const e = document.elementFromPoint(x, y);
          if (e && q.contains(e)) return [x, y];
        }
        return null; }""")
    desk.check(at is not None, "quote: no part of the strip's Quote reply is exposed to press")
    if touch:
        page.touchscreen.tap(at[0], at[1])
    else:
        page.mouse.click(at[0], at[1])
    desk.wait_for("() => !document.getElementById('quick-reply').hidden", "quote: the strip's Quote reply opened no quick reply")
    quoted = page.evaluate("() => document.getElementById('quick-reply-quote').textContent")
    desk.check(bool(quoted.strip()), "quote: the strip's Quote reply quoted nothing")
    press(page, "#quick-reply-cancel", touch)
    desk.wait_for("() => document.getElementById('quick-reply').hidden", "quote: Cancel left the quick reply up")
    desk.check(label(page) == "Resume", f"quote: the read was not left paused: Read says {label(page)!r}")
    error = page.evaluate("() => document.getElementById('error').textContent")
    desk.check(error == "", f"quote: an error was shown: {error!r}")
    desk.notes.append(f"the chip and the strip's Quote reply topmost with words at {', '.join(places)}px; the chip's "
                      "quick reply typed into, dictated into and sent quoted; the strip's opened it too")


def run_quote(browser: Browser, args: argparse.Namespace, touch: bool) -> str:
    previous_block_s = read_aloud_views_browser.BLOCK_SECONDS
    read_aloud_views_browser.BLOCK_SECONDS = STEADY_BLOCK_S
    api = VoicesApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    width, height = PHONE if touch else (1280, 800)
    try:
        context, page, version = open_page(browser, width, height, touch)
        errors: list[str] = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.add_init_script(AUDIO_PROBE)
        desk = PauseDesk(page, args.screenshots, f"pause-quote-{width}", width, height)
        page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
        quote_walk(desk, api, touch)
        check(not errors, f"quote {width}x{height}: the page threw: {errors}")
        context.close()
        return f"{version}, a paused read at {width}x{height} by {'touch' if touch else 'mouse'}: " + "; ".join(desk.notes)
    finally:
        read_aloud_views_browser.BLOCK_SECONDS = previous_block_s
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


# `#821`: a stand-in for the browser's speech recognition, which says "please check" unsure and then settles on
# "please check the replica", and records that it was started.
FAKE_RECOGNITION = """(() => {
  window.recognitionStarts = 0;
  window.recognitions = [];
  // `#829`: the box's inputmode each time it takes the focus, to show the keyboard was down before it did.
  window.focusModes = [];
  document.addEventListener('focusin', (event) => {
    if (event.target && event.target.id === 'quick-reply-text') window.focusModes.push(event.target.getAttribute('inputmode'));
  }, true);
  class FakeRecognition {
    constructor() { this.lang = ''; this.continuous = true; this.interimResults = false; this.onresult = null; this.onerror = null; this.onend = null; window.recognitions.push(this); }
    // `#3210`: words from this session, on the walk's say-so (a late result included).
    say(words, isFinal) { this.onresult && this.onresult({resultIndex: 0, results: [Object.assign([{transcript: words}], {isFinal})]}); }
    start() {
      window.recognitionStarts += 1;
      // `#1503 react-dictation-keeps-listening`: only the first session speaks and ends; the session the
      // page restarts after it stays open and silent, as a live microphone would, until it is stopped.
      if (window.recognitionStarts > 1) return;
      const say = (words, isFinal) => this.onresult && this.onresult({resultIndex: 0, results: [Object.assign([{transcript: words}], {isFinal})]});
      setTimeout(() => say('please check', false), 150);
      setTimeout(() => say('please check the replica', true), 450);
      setTimeout(() => this.onend && this.onend(), window.recognitionLasts || 1500);
    }
    abort() { window.recognitionAborts = (window.recognitionAborts || 0) + 1; }
  }
  window.SpeechRecognition = FakeRecognition;
  window.webkitSpeechRecognition = FakeRecognition;
})();"""

# `#821`: a browser with no speech recognition at all.
NO_RECOGNITION = """(() => {
  for (const name of ['SpeechRecognition', 'webkitSpeechRecognition']) {
    try { Object.defineProperty(window, name, {value: undefined, configurable: true, writable: true}); } catch (_error) {}
  }
})();"""

# `#821`: the lit sentence's words, and the strip's controls' boxes.
LIT_JS = """() => {
  const lit = CSS.highlights && CSS.highlights.get('read-aloud-sentence');
  const range = lit ? [...lit][0] : null;
  return range ? range.toString().replace(/\\s+/g, ' ').trim() : null;
}"""
STRIP_JS = """() => {
  const box = (id) => { const n = document.getElementById(id); if (!n || n.hidden || !n.getClientRects().length) return null;
    const r = n.getBoundingClientRect(); return {left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height}; };
  return {strip: box('read-steer'), row: box('read-steer-row'), balance: box('read-steer-balance'),
          react: box('read-react'), count: box('read-steer-count'), autoplay: box('read-autoplay'),
          arrows: ['read-section-prev', 'read-section-next', 'read-prev', 'read-next'].map(box), timeline: box('read-timeline'),
          width: document.documentElement.clientWidth};
}"""


# `#3210 vt-reader-mic-toggle`: the microphone toggle as drawn in the quick reply, and the box's keyboard.
MIC_JS = """() => {
  const box = document.getElementById('quick-reply').getBoundingClientRect();
  const mic = document.getElementById('quick-reply-mic');
  const m = mic.getBoundingClientRect();
  const text = document.getElementById('quick-reply-text');
  const at = document.elementFromPoint((m.left + m.right) / 2, (m.top + m.bottom) / 2);
  return {shown: !mic.hidden && mic.getClientRects().length > 0, inside: m.left >= box.left && m.right <= box.right
            && m.top >= box.top && m.bottom <= box.bottom, onScreen: m.left >= 0 && m.top >= 0
            && m.right <= innerWidth && m.bottom <= innerHeight,
          topmost: at === mic || mic.contains(at), inputmode: text.getAttribute('inputmode'),
          width: m.width, height: m.height, pressed: mic.getAttribute('aria-pressed'),
          label: mic.textContent.trim(), icon: !!mic.querySelector('svg'), button: mic.tagName === 'BUTTON',
          listening: document.getElementById('quick-reply').hasAttribute('data-listening'),
          value: text.value, starts: window.recognitionStarts || 0, aborts: window.recognitionAborts || 0,
          focused: document.activeElement === text, focusModes: window.focusModes || []};
}"""


def check_listening(desk: Desk, where: str) -> None:
    """`#829 voice-page-dictation-polish`: listening, the box keeps the focus with the keyboard down.
    `#3210`: the toggle is in the box, on screen and on top, a thumb's target, pressed and saying so."""
    mic = desk.page.evaluate(MIC_JS)
    desk.check(mic["inputmode"] == "none" and mic["focused"], f"{where}: the keyboard is not kept down in a focused box: {mic}")
    desk.check(bool(mic["focusModes"]) and mic["focusModes"][-1] == "none",
               f"{where}: the box took the focus before the keyboard was kept down: {mic}")
    desk.check(mic["shown"] and mic["inside"] and mic["onScreen"] and mic["topmost"] and mic["button"] and mic["icon"]
               and mic["width"] >= 44 and mic["height"] >= 44 and mic["pressed"] == "true"
               and mic["label"] == "Listening" and mic["listening"],
               f"{where}: the listening toggle is not a pressed 44px button in the box: {mic}")


# `#837`: the chip back to the message being read, drawn and on top; and where that message stands in its list.
JUMP_JS = """() => {
  const chip = document.getElementById('jump-reading');
  const r = chip.getBoundingClientRect();
  const drawn = !chip.hidden && chip.getClientRects().length > 0;
  const at = drawn ? document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2) : null;
  return {shown: drawn, topmost: !!at && (at === chip || chip.contains(at))};
}"""
ROW_PLACE_JS = """(selector) => {
  const row = document.querySelector(selector);
  const area = document.getElementById('scroll-area');
  const r = row.getBoundingClientRect();
  const a = area.getBoundingClientRect();
  const bottom = a.top + area.clientHeight;
  return {off: (r.top + r.bottom) / 2 - (a.top + bottom) / 2, inside: r.top >= a.top - 1 && r.bottom <= bottom + 1,
          height: r.height, view: area.clientHeight, top: area.scrollTop};
}"""


def check_jump_to_reading(desk: Desk, where: str, touch: bool, row: str, step: bool = False) -> None:
    """`#837 voice-page-jump-to-reading`: the chip is down while the message being read is on screen, up once the
    list scrolls it away, on top of what is there; a tap brings the message back centred, and the chip goes."""
    page = desk.page
    desk.check(not page.evaluate(JUMP_JS)["shown"], f"{where}: the chip is up with the message being read on screen")
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    desk.wait_for(f"() => ({JUMP_JS})().shown", f"{where}: no chip once the message being read left the screen")
    desk.check(page.evaluate(JUMP_JS)["topmost"], f"{where}: something covers the chip")
    if step:
        # A step to another block of the read, with the message still away: the chip stays up through the wait.
        was = page.evaluate("() => document.getElementById('read-steer-count').textContent")
        page.evaluate("() => { const chip = document.getElementById('jump-reading'); window.jumpReadingDrops = 0;"
                      " window.jumpReadingWatch = new MutationObserver(() => { if (chip.hidden) window.jumpReadingDrops += 1; });"
                      " window.jumpReadingWatch.observe(chip, {attributes: true, attributeFilter: ['hidden']}); }")
        press(page, "#read-prev", touch)
        desk.wait_for(f"() => document.getElementById('read-steer-count').textContent !== {was!r}",
                      f"{where}: the step back never landed")
        page.wait_for_timeout(300)
        drops = page.evaluate("() => { window.jumpReadingWatch.disconnect(); return window.jumpReadingDrops; }")
        desk.check(drops == 0, f"{where}: the chip dropped {drops} time(s) through a step's wait")
        wait_until(page, f"() => ({LIT_JS})() !== null", f"{where}: no sentence is lit after the step")
    desk.shot(f"jump-reading-{where.split(', ')[-1]}")
    press(page, "#jump-reading", touch)
    desk.wait_for(f"() => !({JUMP_JS})().shown", f"{where}: the chip stayed up once it brought the message back")
    place = page.evaluate(ROW_PLACE_JS, row)
    desk.check(place["inside"] and abs(place["off"]) <= 2, f"{where}: the message read is not centred in its list: {place}")


def check_nav_row(desk: Desk, where: str, touch: bool) -> None:
    """`#828 voice-page-read-nav-center`: the arrows' row is one line, "k of n" at its exact centre, two arrows a
    side of it, React at the right and its balance, as wide, at the left; on a phone every target a thumb's."""
    layout = desk.page.evaluate(STRIP_JS)
    react, count, row, balance = layout["react"], layout["count"], layout["row"], layout["balance"]
    arrows = [one for one in layout["arrows"] if one]
    desk.check(isinstance(react, dict) and isinstance(count, dict) and isinstance(row, dict) and isinstance(balance, dict)
               and len(arrows) == 4, f"{where}: the row lacks React, the count, the balance or an arrow: {layout}")
    middles = [(one["top"] + one["bottom"]) / 2 for one in [*arrows, react, count]]
    desk.check(max(middles) - min(middles) <= 4, f"{where}: the arrows' row is more than one line: {layout}")
    off = (count["left"] + count["right"]) / 2 - (row["left"] + row["right"]) / 2
    desk.check(abs(off) <= 2, f"{where}: the count stands {off:.1f}px off the row's centre: {layout}")
    desk.check(abs(balance["width"] - react["width"]) <= 1, f"{where}: the balance is not as wide as React: {layout}")
    lean = (count["left"] - arrows[0]["left"]) - (arrows[3]["right"] - count["right"])
    desk.check(abs(lean) <= 2, f"{where}: the arrows lean {lean:.1f}px to one side of the count: {layout}")
    desk.check(all(react["left"] >= one["right"] - 0.5 for one in arrows) and react["left"] >= count["right"] - 0.5,
               f"{where}: React is not at the right of the arrows and the count: {layout}")
    desk.check(arrows[0]["left"] - layout["strip"]["left"] >= react["width"],
               f"{where}: the first arrow stands too near the row's left edge: {layout}")
    # `#886 voice-page-autoplay`: React at the row's RIGHT EDGE, right-justified, and the balance at its left edge
    # holding Autoplay, both apart from the arrows and the count in the middle.
    desk.check(row["right"] - react["right"] <= 1, f"{where}: React is not at the row's right edge: {layout}")
    desk.check(balance["left"] - row["left"] <= 1, f"{where}: the balance is not at the row's left edge: {layout}")
    # ...the room left over shared between its two sides: none on a narrow phone, the same on each side on a desk.
    sides = (arrows[0]["left"] - balance["right"], react["left"] - arrows[3]["right"])
    desk.check(abs(sides[0] - sides[1]) <= 2, f"{where}: the room beside the arrows is not shared {sides}: {layout}")
    auto = layout["autoplay"]
    desk.check(isinstance(auto, dict) and auto["left"] >= balance["left"] - 0.5 and auto["right"] <= balance["right"] + 0.5,
               f"{where}: Autoplay is not drawn in the balance at the row's left: {layout}")
    desk.check(layout["strip"]["right"] <= layout["width"] + 0.5, f"{where}: the strip runs past the screen: {layout}")
    if touch:
        small = [one for one in [*arrows, react, auto] if one["height"] < 48 or (one in arrows and one["width"] < 44)]
        desk.check(not small, f"{where}: a phone's arrow or React is under its size: {small}")


def react_walk(desk: Desk, api: VoicesApi, voice: str, touch: bool, recognition: bool) -> None:
    """`#821`: a paused read's React, its held sentence, its layout, and the box it opens."""
    page = desk.page
    sign_in(desk)
    if voice == "device":
        page.click("#audio-source")
        desk.wait_for("() => document.getElementById('audio-source').getAttribute('aria-checked') === 'false'",
                      "react: the audio switch did not choose the device voice")
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') === 'true'",
                  "react: Read did not turn on")
    row = f"#{LIST} > li[data-id='{MESSAGE}']"
    tap_row_body(desk, row, touch, "react")
    if voice == "device":
        wait_until(page, "() => window.deviceSpeech.filter((one) => one.started !== null).length >= 2",
                   "react, device: the read never reached its second sentence")
    else:
        desk.wait_for(SECOND_BLOCK_JS, "react: the read never reached its second block", STATE_S)
        wait_until(page, f"() => ({LIT_JS})() !== null", "react: no sentence is lit while the read plays")
    # `#828`: React is there while the read plays, and the row is centred with it.
    desk.check(page.evaluate("() => { const n = document.getElementById('read-react'); return !n.hidden && !n.disabled"
                             " && n.getClientRects().length > 0; }") is True, "react: React is not offered while the read plays: " + str(page.evaluate("() => { const s = document.getElementById('read-steer'); const n = document.getElementById('read-react'); return [s.hidden, s.getAttribute('data-react-only'), n.hidden, n.disabled, n.getClientRects().length, getComputedStyle(s).display]; }")))
    if voice == "agent":
        check_nav_row(desk, "react, playing", touch)
        check_jump_to_reading(desk, "jump, playing", touch, row, step=True)
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Resume'",
                  "react: Pause did not hold the read")
    desk.check(label(page) == "Resume", f"react: Pause left Read saying {label(page)!r}")
    held = page.evaluate(LIT_JS) if voice == "agent" else None
    page.wait_for_timeout(1000)
    if voice == "agent":
        desk.check(held is not None and page.evaluate(LIT_JS) == held,
                   f"react: the light did not hold on {held!r} through the pause: {page.evaluate(LIT_JS)!r}")
    layout = page.evaluate(STRIP_JS)
    react = layout["react"]
    desk.check(isinstance(react, dict), f"react: React is not offered while the read is paused: {layout}")
    arrows = [one for one in layout["arrows"] if one]
    if voice == "device":
        # `#3325`: one block keeps Back and Next between messages.
        desk.check(len(arrows) == 2, f"react, device: a one-block read lost Back or Next: {layout}")
        # `#886 voice-page-autoplay`: Autoplay stays at its left, React at its right edge.
        desk.check(isinstance(layout["autoplay"], dict) and isinstance(layout["row"], dict)
                   and layout["row"]["right"] - react["right"] <= 1 and layout["autoplay"]["left"] - layout["row"]["left"] <= 1,
                   f"react, device: a one-block read's strip lost Autoplay at its left or React at its right edge: {layout}")
    if voice == "agent":
        check_nav_row(desk, "react, paused", touch)
        check_jump_to_reading(desk, "jump, paused", touch, row)
        # A long read's count, "12 of 12", still leaves the row one line, centred, with React in it.
        held_count = str(page.evaluate("() => document.getElementById('read-steer-count').textContent"))
        page.evaluate("() => { document.getElementById('read-steer-count').textContent = '12 of 12'; }")
        check_nav_row(desk, "react, a two-digit count", touch)
        page.evaluate(f"() => {{ document.getElementById('read-steer-count').textContent = {held_count!r}; }}")
    found = page.evaluate("() => { const n = document.getElementById('read-react'); const r = n.getBoundingClientRect();"
                          " const at = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);"
                          " return at === n || n.contains(at); }")
    desk.check(found is True, "react: something covers React")
    desk.shot("react-paused")
    sent_drafts = page.evaluate("() => document.getElementById('draft-chip').hidden")
    press(page, "#read-react", touch)
    desk.wait_for("() => !document.getElementById('quick-reply').hidden", "react: React opened no quick reply")
    desk.wait_for("() => document.activeElement === document.getElementById('quick-reply-text')",
                  "react: the quick reply did not take the focus")
    quote = page.evaluate("() => document.getElementById('quick-reply-quote').textContent.replace(/\\s+/g, ' ').trim()")
    if voice == "agent":
        desk.check(quote == held, f"react: the quick reply quotes {quote!r}, not the lit sentence {held!r}")
    else:
        words = " ".join(" ".join(paragraphs_of(MESSAGE)).split())
        desk.check(bool(quote) and quote in words, f"react, device: the quick reply quotes {quote!r}, not words of the message")
    if recognition:
        desk.wait_for("() => window.recognitionStarts === 1", "react: React started no recognition")
        check_listening(desk, "react, listening")
        desk.wait_for("() => document.getElementById('quick-reply').hasAttribute('data-listening')"
                      " || document.getElementById('quick-reply-text').value.includes('please')",
                      "react: the box shows no listening state")
        desk.wait_for("() => document.getElementById('quick-reply-text').value.endsWith('please check the replica')",
                      "react: the settled words did not land in the box", 5)
        # `#1503 react-dictation-keeps-listening`: that session ending restarts listening instead of
        # ending it: a fresh recognition, the badge and kept-down keyboard still up, the words kept once.
        desk.wait_for("() => window.recognitionStarts >= 2", "react: the ended session was not restarted", 5)
        desk.check(page.evaluate("() => document.getElementById('quick-reply').hasAttribute('data-listening')") is True,
                   "react: the box stopped listening when its first session ended")
        check_listening(desk, "react, listening after a restart")
        desk.check(page.evaluate("() => document.getElementById('quick-reply-text').value"
                                 ".split('please check the replica').length - 1") == 1,
                   "react: the settled words were duplicated across the restart")
        desk.shot("react-dictated")
        page.keyboard.press("Escape")
        desk.wait_for("() => document.getElementById('quick-reply').hidden", "react: Esc left the quick reply up")
        desk.wait_for("() => !document.getElementById('draft-chip').hidden", "react: the Draft chip does not count the reply")
        desk.check(sent_drafts is True, "react: a draft chip was up before React")
    else:
        state = page.evaluate("() => document.getElementById('quick-reply-state').textContent")
        desk.check("microphone on your keyboard" in str(state), f"react, no recognition: the box says {state!r}")
        # `#829`: nothing listens, so the keyboard, the way to speak here, is not kept down, and no toggle shows.
        unheard = page.evaluate(MIC_JS)
        desk.check(unheard["inputmode"] != "none" and not unheard["shown"],
                   f"react, no recognition: the keyboard is kept down or the toggle shows: {unheard}")
        page.keyboard.press("Escape")
    desk.check(label(page) == "Resume", f"react: the read did not stay paused: Read says {label(page)!r}")
    if voice == "agent":
        # `#828`: React pressed while the read plays pauses it on the sentence being heard and quotes that.
        press(page, "#read-aloud", touch)
        desk.wait_for("() => document.getElementById('read-aloud-label').textContent === 'Pause'",
                      "react: Resume did not carry the read on")
        wait_until(page, f"() => ({LIT_JS})() !== null", "react: no sentence is lit once the read carries on")
        page.evaluate("() => { window.recognitionLasts = 60000; }")
        press(page, "#read-react", touch)
        desk.wait_for("() => !document.getElementById('quick-reply').hidden", "react, playing: React opened no quick reply")
        desk.check(label(page) == "Resume", f"react, playing: React did not pause the read: Read says {label(page)!r}")
        lit = page.evaluate(LIT_JS)
        again = page.evaluate("() => document.getElementById('quick-reply-quote').textContent.replace(/\\s+/g, ' ').trim()")
        desk.check(lit is not None and again == lit, f"react, playing: the quick reply quotes {again!r}, not the lit sentence {lit!r}")
        desk.shot("react-playing")
        closing = None
        if recognition:
            # `#829`: a tap in the box brings the keyboard back and listens on.
            # (`#1503`: the first React's restarted session already took the count to 2.)
            desk.wait_for("() => window.recognitionStarts >= 3", "react, playing: React started no recognition")
            check_listening(desk, "react, playing, listening")
            press(page, "#quick-reply-text", touch)
            tapped = page.evaluate(MIC_JS)
            desk.check(tapped["inputmode"] != "none" and tapped["shown"] and tapped["pressed"] == "true",
                       f"react: a tap in the box did not bring the keyboard back while listening on: {tapped}")
            # `#3210 vt-reader-mic-toggle`: a press of the toggle aborts the recognition at once, keeps
            # what it heard and the box's focus, and stays up saying the microphone is off.
            page.evaluate("() => window.recognitions.at(-1).say(' dictated', true)")
            heard = page.evaluate(MIC_JS)
            desk.check(str(heard["value"]).endswith("dictated"), f"react: the live session was not heard: {heard}")
            press(page, "#quick-reply-mic", touch)
            stopped = page.evaluate(MIC_JS)
            desk.check(stopped["aborts"] == heard["aborts"] + 1 and stopped["shown"] and stopped["pressed"] == "false"
                       and stopped["label"] == "Mic off" and stopped["icon"] and not stopped["listening"]
                       and stopped["focused"] and stopped["inputmode"] != "none" and stopped["value"] == heard["value"]
                       and stopped["height"] >= 44 and stopped["onScreen"],
                       f"react: the toggle did not stop only the listening, the box focused: {stopped}")
            desk.check("Stopped listening" in str(page.evaluate("() => document.getElementById('quick-reply-state').textContent")),
                       "react: the toggle left no stopped state on the open box")
            page.evaluate("() => window.recognitions.at(-1).say(' late words', true)")
            desk.check(page.evaluate(MIC_JS)["value"] == heard["value"],
                       "react: a result from the stopped session was appended")
            desk.shot("react-mic-off")
            # Typing carries on while off, and a second press resumes after everything in the box.
            page.evaluate("() => { const t = document.getElementById('quick-reply-text');"
                          " t.setSelectionRange(t.value.length, t.value.length); }")
            page.keyboard.type(" typed")
            press(page, "#quick-reply-mic", touch)
            resumed = page.evaluate(MIC_JS)
            desk.check(resumed["starts"] == stopped["starts"] + 1 and resumed["pressed"] == "true"
                       and resumed["label"] == "Listening" and resumed["listening"] and resumed["focused"],
                       f"react: a second press did not resume listening: {resumed}")
            page.evaluate("() => window.recognitions.at(-1).say(' resumed', true)")
            desk.check(str(page.evaluate(MIC_JS)["value"]).endswith("dictated typed resumed"),
                       f"react: the resumed session did not hear after what was there: {page.evaluate(MIC_JS)}")
            # By the keyboard: Tab from the box reaches the toggle, Enter stops it and Enter resumes it,
            # focus inside the pop-up stopping nothing on the way.
            page.keyboard.press("Tab")
            desk.check(page.evaluate("() => document.activeElement.id") == "quick-reply-mic",
                       "react: Tab from the box did not reach the microphone toggle")
            page.keyboard.press("Enter")
            keyed_off = page.evaluate(MIC_JS)
            desk.check(keyed_off["pressed"] == "false" and keyed_off["aborts"] == resumed["aborts"] + 1,
                       f"react: Enter on the toggle did not stop listening: {keyed_off}")
            page.keyboard.press("Enter")
            keyed_on = page.evaluate(MIC_JS)
            desk.check(keyed_on["pressed"] == "true" and keyed_on["starts"] == keyed_off["starts"] + 1,
                       f"react: Enter on the toggle did not resume listening: {keyed_on}")
            # Focus leaving the pop-up for another control stops the microphone, the box left open.
            page.evaluate("() => document.getElementById('read-aloud').focus()")
            left = page.evaluate(MIC_JS)
            desk.check(left["pressed"] == "false" and left["label"] == "Mic off" and not left["listening"]
                       and left["aborts"] == keyed_on["aborts"] + 1 and left["shown"],
                       f"react: focus leaving the pop-up did not stop listening: {left}")
            page.evaluate("() => window.recognitions.at(-1).say(' after leaving', true)")
            desk.check(page.evaluate(MIC_JS)["value"] == left["value"],
                       "react: a session focus had stopped was still heard")
            # Listening again, so the Escape below has a live microphone to stop by closing.
            press(page, "#quick-reply-text", touch)
            press(page, "#quick-reply-mic", touch)
            closing = page.evaluate(MIC_JS)
            desk.check(closing["pressed"] == "true" and closing["focused"],
                       f"react: listening did not resume before the close: {closing}")
            desk.notes.append("the microphone toggle stopped, typed, resumed, and stopped on focus leaving")
        page.keyboard.press("Escape")
        if closing is not None:
            closed = page.evaluate("() => ({open: !document.getElementById('quick-reply').hidden,"
                                   " mic: !document.getElementById('quick-reply-mic').hidden,"
                                   " listening: document.getElementById('quick-reply').hasAttribute('data-listening'),"
                                   " aborts: window.recognitionAborts || 0})")
            desk.check(not closed["open"] and not closed["mic"] and not closed["listening"]
                       and closed["aborts"] == closing["aborts"] + 1,
                       f"react: closing the pop-up did not stop its microphone: {closed}")
        desk.notes.append(f"React while playing paused and quoted {str(lit)[:30]!r}")
    desk.notes.append(f"React {'quoted the held sentence ' + repr(held[:30]) if held else 'quoted the held block'}, "
                      + ("dictation landed in the box and the Draft chip counted it" if recognition else
                         "with no recognition the box focused and pointed at the keyboard's microphone"))


def run_react(browser: Browser, args: argparse.Namespace, voice: str, size: tuple[int, int], touch: bool,
              recognition: bool) -> str:
    previous_block_s = read_aloud_views_browser.BLOCK_SECONDS
    if voice == "agent":
        read_aloud_views_browser.BLOCK_SECONDS = STEADY_BLOCK_S
    api = VoicesApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    width, height = size
    try:
        context, page, version = open_page(browser, width, height, touch)
        errors: list[str] = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.add_init_script(AUDIO_PROBE)
        if voice == "device":
            page.add_init_script(ANDROID_VOICE)
        page.add_init_script(FAKE_RECOGNITION if recognition else NO_RECOGNITION)
        desk = PauseDesk(page, args.screenshots, f"react-{voice}-{width}", width, height)
        page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
        react_walk(desk, api, voice, touch, recognition)
        check(not errors, f"react {width}x{height}: the page threw: {errors}")
        context.close()
        return f"{version}, React at {width}x{height}, the {voice} voice: " + "; ".join(desk.notes)
    finally:
        read_aloud_views_browser.BLOCK_SECONDS = previous_block_s
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


# `#2864 vibe-talk-react-keeps-reading`. React's centre while the read plays, and whether React is the
# topmost thing at a point (the walk taps where the thumb was already going).
REACT_CENTRE_JS = ("() => { const r = document.getElementById('read-react').getBoundingClientRect();"
                   " return [r.left + r.width / 2, r.top + r.height / 2]; }")
REACT_AT_JS = ("([x, y]) => { const at = document.elementFromPoint(x, y); const n = document.getElementById('read-react');"
               " return at !== null && (at === n || n.contains(at)); }")
WHAT_AT_JS = ("([x, y]) => { const at = document.elementFromPoint(x, y); if (!at) return null;"
              " return [at.tagName, at.id || (at.closest('[id]') || {}).id || '', (at.textContent || '').trim().slice(0, 30)]; }")
READING_JS = "() => readAloudOwner().nowPlaying ? readAloudOwner().nowPlaying.id : null"
# The page time the walk moves the read on by between two looks at it: a few of the device voice's
# words, so the read's end is seen within a step of it, far inside React's moment after it.
END_STEP_MS = 200
# The most steps the walk moves the read by before it calls the read stuck: page time, not a clock.
END_STEPS = 2000
NEXT_MESSAGE = "210"


def pause_clock(page: Page) -> None:
    """Stop the page's clock just ahead of where it stands.

    The clock runs on between reading it and stopping it, and it cannot be stopped at a time already
    past. A loaded host may need longer than the first margin, so each further try leaves twice as much.
    """
    from playwright.sync_api import Error as PlaywrightError

    margin = 25
    while True:
        # As a date, which Playwright reads exactly; a bare number is taken in its own unit, not the page's ms.
        at = str(page.evaluate("(ms) => new Date(Date.now() + ms).toISOString()", margin))
        try:
            page.clock.pause_at(at)
            return
        except PlaywrightError as error:
            if "Cannot fast-forward to the past" not in str(error) or margin > 5000:
                raise
            margin *= 2


def react_end_walk(desk: Desk, api: VoicesApi, touch: bool, autoplay: bool) -> None:
    """`#2864`: a React pressed just as a read ends answers that message, and never lands on the list."""
    page = desk.page
    sign_in(desk)
    page.click("#audio-source")
    desk.wait_for("() => document.getElementById('audio-source').getAttribute('aria-checked') === 'false'",
                  "react end: the audio switch did not choose the device voice")
    press(page, "#read-aloud", touch)
    desk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') === 'true'",
                  "react end: Read did not turn on")
    # From here page time is the walk's to move. The read is moved to its end a step at a time, and React's
    # moment after it cannot pass while a loaded host is slow to reach the tap: no verdict rests on a clock.
    page.clock.install()
    row = f"#{LIST} > li[data-id='{MESSAGE}']"
    tap_row_body(desk, row, touch, "react end")
    wait_until(page, f"() => ({READING_JS})() === {MESSAGE!r}", "react end: the read of the message did not start")
    centre = page.evaluate(REACT_CENTRE_JS)
    desk.check(page.evaluate(REACT_AT_JS, centre) is True, "react end: React is not the topmost thing while the read plays")
    pause_clock(page)
    for _ in range(END_STEPS):
        if page.evaluate(READING_JS) != MESSAGE:
            break
        page.clock.run_for(END_STEP_MS)
    check(page.evaluate(READING_JS) != MESSAGE, "react end: the read never ended")
    playing = page.evaluate(READING_JS)
    desk.check(playing == (NEXT_MESSAGE if autoplay else None),
               f"react end: after the read {'Autoplay went on to' if autoplay else 'what plays is'} {playing!r}")
    # Before: the strip went at once and the list grew into its room, so this point was a row, or a row's
    # Thread button (360x780), and the tap read another message or left reading with nothing opened.
    desk.check(page.evaluate(REACT_AT_JS, centre) is True,
               f"react end: React left from under the thumb as the read ended; there now: {page.evaluate(WHAT_AT_JS, centre)}")
    desk.shot("1-read-ended")
    sent = len(api.posted())
    if touch:
        page.touchscreen.tap(centre[0], centre[1])
    else:
        page.mouse.click(centre[0], centre[1])
    page.clock.run_for(50)
    wait_until(page, "() => !document.getElementById('quick-reply').hidden",
               f"react end: React opened no reply; there now: {page.evaluate(WHAT_AT_JS, centre)}")
    content = next(str(one.get("content", "")) for one in api.messages if str(one.get("id")) == MESSAGE)
    quote = " ".join(str(page.evaluate("() => document.getElementById('quick-reply-quote').textContent")).split())
    words = " ".join(content.split())
    desk.check(quote != "" and words.endswith(quote), f"react end: the reply quotes {quote!r}, not the message's last words")
    desk.check(page.evaluate("() => readAloudOwner().readingMode") is True, "react end: React left reading mode")
    if autoplay:
        desk.check(page.evaluate(READING_JS) == NEXT_MESSAGE and label(page) == "Resume",
                   f"react end: the next read is not held behind the reply: {page.evaluate(READING_JS)!r}, {label(page)!r}")
    else:
        desk.check(page.evaluate(READING_JS) is None, f"react end: React started a read of {page.evaluate(READING_JS)!r}")
    desk.shot("2-reply-on-the-message-heard")
    # The moment is spent once the reply is open: page time may run on as it likes.
    page.clock.resume()
    page.fill("#quick-reply-text", "About that last line")
    press(page, "#quick-reply-send", touch)
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while time.monotonic() < deadline and len(api.posted()) <= sent:
        page.wait_for_timeout(POLL_MS)
    posted = api.posted()[sent:]
    desk.check(len(posted) == 1 and posted[0].get("reply_to") == MESSAGE, f"react end: what was posted was {posted}")
    desk.notes.append(f"React {'with Autoplay on ' if autoplay else ''}just after the read's end stayed under the thumb, "
              f"quoted {quote[-30:]!r} and posted to the message heard")


def run_react_end(browser: Browser, args: argparse.Namespace, size: tuple[int, int], touch: bool, autoplay: bool) -> str:
    api = VoicesApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    width, height = size
    try:
        context, page, version = open_page(browser, width, height, touch)
        errors: list[str] = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.add_init_script(AUDIO_PROBE)
        page.add_init_script(ANDROID_VOICE)
        page.add_init_script(NO_RECOGNITION)
        page.add_init_script(f"try {{ localStorage.setItem('vibe-talk.voice.autoplay', '{1 if autoplay else 0}'); }} catch (e) {{}}")
        desk = PauseDesk(page, args.screenshots, f"react-end-{'autoplay-' if autoplay else ''}{width}", width, height)
        page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
        react_end_walk(desk, api, touch, autoplay)
        check(not errors, f"react end {width}x{height}: the page threw: {errors}")
        context.close()
        return f"{version}, React at the read's end at {width}x{height}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def run(browser: Browser, args: argparse.Namespace, voice: str) -> str:
    api = VoicesApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        context, page, version = open_page(browser, PHONE[0], PHONE[1], True)
        errors: list[str] = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.add_init_script(AUDIO_PROBE)
        page.add_init_script(ANDROID_VOICE)
        desk = PauseDesk(page, args.screenshots, f"pause-reply-{voice}", PHONE[0], PHONE[1])
        page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
        # `#2534`: the agent's walk pauses in its last block, so its blocks are the steady length the
        # quote and React walks use: time for the Pause tap to land inside that block on a loaded host.
        previous_block_s = read_aloud_views_browser.BLOCK_SECONDS
        if voice == "agent":
            read_aloud_views_browser.BLOCK_SECONDS = STEADY_BLOCK_S
        try:
            walk(desk, api, voice, args)
        finally:
            read_aloud_views_browser.BLOCK_SECONDS = previous_block_s
        check(not errors, f"{voice}: the page threw: {errors}")
        context.close()
        return f"{version}, the {voice} voice: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write the walk's PNGs into (default: none)")
    parser.add_argument("--voice", choices=("agent", "device", "both"), default="both",
                        help="which voice to pause, reply and resume with (default: both, one context each)")
    parser.add_argument("--benchmark", action="store_true",
                        help="also fail when a resume is not heard within --resume-within-s seconds: an "
                             "opt-in speed measurement, never part of the gating verdict (default: "
                             "behaviour only, resume latencies printed)")
    parser.add_argument("--resume-within-s", type=float, default=RESUME_WITHIN_S,
                        help=f"seconds a resume may take to be heard, under --benchmark only (default: {RESUME_WITHIN_S:g})")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required: python3 -m pip install --user playwright && "
                         "python3 -m playwright install chromium") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report = []
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(headless=True, executable_path=args.browser_executable,
                                             args=CHROMIUM_AUDIO_ARGS)
        try:
            for voice in (("agent", "device") if args.voice == "both" else (args.voice,)):
                report.append(run(browser, args, voice))
            if args.voice == "both":
                for touch in (True, False):
                    report.append(run_quote(browser, args, touch))
                # `#821 voice-page-read-aloud-react`.
                # `#828 voice-page-read-nav-center`: and a narrow window with a mouse.
                for size, touch in (((360, 780), True), ((375, 812), True), ((412, 915), True), ((1280, 800), False),
                                    ((400, 800), False)):
                    report.append(run_react(browser, args, "agent", size, touch, True))
                report.append(run_react(browser, args, "agent", (412, 915), True, False))
                report.append(run_react(browser, args, "device", (412, 915), True, True))
                # `#2864 vibe-talk-react-keeps-reading`: React just after a read's end, where the owner pressed it.
                for size, touch, autoplay in (((360, 780), True, False), ((412, 915), True, True), ((1280, 800), False, False)):
                    report.append(run_react_end(browser, args, size, touch, autoplay))
                # `#1967 vibe-talk-reader-pause-on-any-composer`: every path into a composer, while playing.
                for voice in ("agent", "device"):
                    report.append(run_composer_pause(browser, args, voice, True))
                report.append(run_composer_pause(browser, args, "agent", False))
        finally:
            browser.close()
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
