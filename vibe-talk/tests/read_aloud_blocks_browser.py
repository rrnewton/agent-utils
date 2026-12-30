#!/usr/bin/env python3
"""Walk a long message block by block in real Chromium, against a voice that speaks at speaking pace.

`#376 read-aloud-blocks`. A message of several blocks (paragraphs, list items, a quote, a code block)
is read one block at a time: the block being read is lit, and inside it the sentence being said
(`#379 read-aloud-sentences`); the row says "reading k of n", a tap on
another block of it jumps there, Previous and Next and the Media Session's previoustrack, nexttrack,
pause and play move through it, and the boundaries between blocks are walked in order.

`#433 read-strip-low` and `#434 read-aloud-pause`: the strip sits directly on the chips row with
no gap (measured, at 412x915, 393x852 and on a desk), and the Read button and the media keys are one
state — pausing by either holds the position, resuming by the other carries on from the held block.

`#442 read-strip-order` and `#537 scrub-bar-no-play-pause`: the strip reads its arrows and k of n,
and no Pause or Stop of its own, in one line, in the same order on screen as in the markup and for
Tab, at 393x852, 375x812 and on a desk (where the grip that moves it comes first). While a read plays
the bar's Read is its Pause with Stop on its left, also in the keyboard-up slim row (`#429`). The
bar's Stop ends the read and leaves reading mode. On a desk the strip is dragged by its grip and a
double-click on the grip docks it.

`#627 scrubber-thumb-arrows`: the arrows read fat Previous and Next section, k of n, thin Previous and
Next block, each a 44px target; on a phone they stand together at the strip's right edge, under the
right thumb. The fat arrows jump between the message's sections: with no headings, its paragraphs,
its list whole, its quote and its code block.

`#451 read-strip-followups`: on a desk a one-block read started with s outside reading mode — which
draws no strip — is paused and stopped from the bar, the mode never entered. (The moved strip held in
the window as the chips row grows, and the grip's keys in Help's list, are pinned in the fake-DOM
suite, which can grow a row and read the list.)

`scrubber-full-width`: on a phone (a coarse pointer) the strip of a read playing is a full-width row
standing on the bottom row of the dock, the bar's second row and the chips gone and the list ending
at the strip's top edge; held, the chips come back on the strip and the second row stays away; stopped,
everything is back. Measured at 393x852 and 412x915, dark and light, with a screenshot of each state
(`12-<width>-<scheme>-<state>.png`), and at 375x812. Through a jump the layout never drops. A desk's
strip still stands on its chips row (`#433`).

It serves the checked-out assets and a small fake API from one loopback origin. The fake voice
behaves like the deployed one in the two ways the boundaries depend on: ONE session, so a block's
audio cannot begin until the block before it has been generated, and audio at SPEAKING PACE, so
nothing can be generated far ahead. Each block's first audio comes `FIRST_AUDIO_SECONDS` after its
turn begins.

The gap at a boundary is measured on the page's own audio clock: every Web Audio source the page
starts is recorded with when it was due and how long it lasts, and a boundary's gap is how long the
clock runs with nothing due. Those numbers are printed on every run.

The gating verdict is behaviour only (`#1250 vibe-talk-timing-robust`, the pattern of `#1248
fold-latency-behaviour-verdict`): the blocks asked for in order and lit in order, the sentences in
order, tap-to-jump, the timeline, Previous, Next, sections, the media keys, pause holding and
resume carrying on, the message archived when heard to its end, and the strip's drawn geometry. No
audio-clock gap decides it, so a hot host cannot fail it while the read behaves. The gap budgets —
each boundary against the voice's own wait, no gap with an ahead voice, no gap inside a block that
the page could have avoided — and the controls whose proof is a measured gap (the slow voice, the
voice held up until the page runs dry, the page shim that schedules late with audio in hand) run
only under `--benchmark`, an opt-in measurement outside the gate. A page that never schedules the
next block still fails in gating: the walk waits for its drawn "k of n" and times out. Waits take a
30 s state bound (`STATE_S`): a pass takes as long as the page does, and the bound only limits a
failure.

Pass --screenshots DIR to keep a PNG of each step, and --web-root DIR to run the same walk against
another copy of the page.
"""

from __future__ import annotations

import argparse
import json
import math
import mimetypes
import os
import re
import struct
import tempfile
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, TypedDict, TypeVar
from urllib.parse import parse_qs, unquote, urlsplit

from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, Page


TOKEN = "write-token-browser-read-aloud-blocks-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None,
           "added": False}
EPOCH = datetime(2026, 1, 5, 9, 0, tzinfo=timezone.utc)
RATE = 24_000
CHUNK_MS = 50
Json = dict[str, object]
T = TypeVar("T")

LONG = "401"
SHORT = "402"
# The long message, as written and as the server renders and sanitizes it, and the blocks the
# server prepares it as and the elements the page finds them in. src/render.rs's tests hold the
# fixture to what the server really renders.
FIXTURE: dict[str, object] = json.loads(
    (Path(__file__).resolve().parent / "fixtures" / "read_aloud_blocks.json").read_text())
LONG_CONTENT = str(FIXTURE["content"])
LONG_HTML = str(FIXTURE["html"])
_KINDS = FIXTURE["blocks"]
LONG_BLOCKS = [str(kind) for kind in _KINDS] if isinstance(_KINDS, list) else []
_TEXTS = FIXTURE["texts"]
LONG_TEXTS = [str(text) for text in _TEXTS] if isinstance(_TEXTS, list) else []
# `#379 read-aloud-sentences`. Each block's audio is as long as what it says at this rate, the rate
# the page assumes until it has measured the voice, so the sentence it lights can be checked.
SECONDS_PER_CHAR = 0.068
# But no block's audio is shorter than this (#998): the walk waits to see each position the strip shows,
# and a loaded host has stalled this process past a 1.6 s block, so it saw the read already on the next.
# Block 1, the one with sentences to light, is longer anyway; the others say one sentence each.
BLOCK_AT_LEAST_S = 2.5
FIRST_SENTENCES = ["Where the overnight run got to.", "Three things finished.", "One is still going."]
SHORT_SECONDS = 1.2

# Each block's first audio after its turn begins: about what a warm deployed read shows. The control's
# is four times as long.
FIRST_AUDIO_SECONDS = 0.3
CONTROL_FIRST_AUDIO_SECONDS = 1.2
# How much faster than it speaks the voice generates: 1.0 is the deployed provider's speaking pace;
# the second walk's voice runs ahead, as a provider that generates faster than real time does.
SPEAKING_PACE = 1.0
AHEAD_PACE = 2.0
# Slack on every measured boundary, for scheduling and a loaded machine. A --benchmark budget part:
# in gating no gap is judged, only printed.
SLACK_MS = 60
# The most a walk waits for a state it expects the page to reach (the precedent of
# read_aloud_views_browser.py's STATE_S, #998): each wait polls for the state, so a pass takes as
# long as the page does and the deadline only bounds a failure.
STATE_S = 30.0
# The underrun control's stall (#998): halfway through one block the voice holds its audio back until the
# page has played everything it was given and run dry for CONTROL_DRY_S, however much it had in hand (a
# loaded host can leave it seconds ahead), so it runs out with nothing to play and is not blamed. The
# voice gives up holding after CONTROL_HOLD_LIMIT_S, and the control then fails for seeing no underrun.
CONTROL_DRY_S = 0.2
CONTROL_HOLD_LIMIT_S = 30.0
# At speaking pace a block cannot be generated before its turn, so a boundary is the next block's own
# first-audio wait (`voice_wait_ms`) and no longer: the page spends none of its cushion on it, and adds
# nothing.
# A voice that runs ahead has the next block waiting before the current one ends: no gap.
GAP_AHEAD_MOST_MS = SLACK_MS
# The control's boundaries must show its slow first audio, or the harness cannot see a gap.
CONTROL_GAP_AT_LEAST_MS = round(CONTROL_FIRST_AUDIO_SECONDS * 1000) - 300

# Records every Web Audio source the page starts: when it was due, how long it lasts, the audio clock
# when it was started (when its piece had arrived and been decoded), and its sample rate, which says
# which block it is from (`rate_of`).
# Each source as scheduled: when it is due and runs until on the audio clock, when it was scheduled, and
# when its buffer was made (the page makes one as each piece's bytes arrive), so an underrun can tell a
# page that had the next piece and scheduled it late from one whose piece had not come yet (#998).
SOURCE_PROBE = """(() => {
  const proto = window.AudioBufferSourceNode && AudioBufferSourceNode.prototype;
  if (!proto) return;
  const sources = [];
  const made = new WeakMap();
  window.readAloudProbe = { sources, context: null };
  const context = window.BaseAudioContext && BaseAudioContext.prototype;
  if (context) {
    const create = context.createBuffer;
    context.createBuffer = function (...args) {
      const buffer = create.apply(this, args);
      made.set(buffer, this.currentTime);
      return buffer;
    };
  }
  const start = proto.start;
  proto.start = function (when = 0, ...rest) {
    const madeAt = this.buffer && made.has(this.buffer) ? made.get(this.buffer) : null;
    sources.push({ due: when, until: when + (this.buffer ? this.buffer.duration : 0), stopped: false,
                   at: this.context.currentTime, made: madeAt, rate: this.buffer ? this.buffer.sampleRate : 0 });
    const probe = sources[sources.length - 1];
    window.readAloudProbe.context = this.context;
    const stop = this.stop;
    this.stop = function (...args) { probe.stopped = true; return stop.apply(this, args); };
    return start.call(this, when, ...rest);
  };
})();"""

# The late-page control (#998), installed after SOURCE_PROBE: a page that, with block 2's fourth piece
# and those after it in hand, schedules none of them for LATE_PAGE_MS and then all of them back to back
# from that moment. `%d` is block 2's sample rate.
LATE_PAGE_MS = 700
LATE_PAGE_SHIM = """(() => {
  const proto = window.AudioBufferSourceNode && AudioBufferSourceNode.prototype;
  if (!proto) return;
  const start = proto.start;
  let seen = 0, held = null, released = false;
  const release = () => {
    released = true;
    let at = 0;
    for (const [node, rest] of held) {
      at = Math.max(at, node.context.currentTime);
      start.call(node, at, ...rest);
      at += node.buffer.duration;
    }
  };
  proto.start = function (when = 0, ...rest) {
    if (!released && this.buffer && this.buffer.sampleRate === %d) {
      seen += 1;
      if (seen >= 4) {
        if (held === null) { held = []; setTimeout(release, """ + str(LATE_PAGE_MS) + """); }
        held.push([this, rest]);
        return;
      }
    }
    return start.call(this, when, ...rest);
  };
})();"""

# Records every audio-context state change, page-side as it happens. A Resume is judged by the
# recorded sequence (a running after the last suspended), never by sampling the current state from
# this process: under gate load this process can stall past the whole resumed interval — the read
# ends and the context is quieted back to suspended before the next sample — and a level sampled
# then says Resume never ran when it did (the 393x852 gate failure at #1250).
CONTEXT_STATE_PROBE = """(() => {
  const states = [];
  window.contextStates = states;
  let hooked = null;
  const hook = () => {
    const context = window.readAloudProbe && window.readAloudProbe.context;
    if (context && hooked !== context) {
      hooked = context;
      states.push(context.state);
      context.addEventListener('statechange', () => states.push(context.state));
    }
    requestAnimationFrame(hook);
  };
  requestAnimationFrame(hook);
})();"""

# Records the sentences lit, page-side at frame rate, in order: the walk reads the record instead of
# sampling the highlight from this process, which a loaded host can stall past a whole sentence.
SENTENCE_PROBE = """(() => {
  const seen = [];
  window.sentencesLit = seen;
  const sample = () => {
    try {
      const lit = CSS.highlights.get('read-aloud-sentence');
      if (lit && lit.size > 0) {
        const text = [...lit][0].toString();
        if (text && seen[seen.length - 1] !== text) seen.push(text);
      }
    } catch {}
    requestAnimationFrame(sample);
  };
  requestAnimationFrame(sample);
})();"""

# Records the Media Session handlers the page installs and the states it reports, keeping the real
# session working.
MEDIA_PROBE = """(() => {
  const session = navigator.mediaSession;
  if (!session) return;
  const handlers = {};
  const states = [];
  window.mediaProbe = { handlers, states };
  const set = session.setActionHandler.bind(session);
  session.setActionHandler = (action, fn) => { handlers[action] = fn; return set(action, fn); };
  const proto = Object.getPrototypeOf(session);
  const descriptor = Object.getOwnPropertyDescriptor(proto, "playbackState");
  Object.defineProperty(session, "playbackState", {
    get() { return descriptor.get.call(session); },
    set(value) { states.push(value); descriptor.set.call(session, value); },
  });
})();"""

# `#442 read-strip-order`. The strip's drawn controls (not its timeline line), in markup order and
# in the order they stand left to right, and how far their middles stray from one line. `#828
# voice-page-read-nav-center`: the arrows' row is a box of its own, its balance holding the desk's grip.
STRIP_LAYOUT = """() => {
  const row = document.getElementById('read-steer-row');
  const drawn = [...row.querySelectorAll('button, #read-steer-count')].filter((e) => e.getClientRects().length > 0);
  const boxes = drawn.map((e) => [e.id, e.getBoundingClientRect()]);
  const mids = boxes.map(([, b]) => (b.top + b.bottom) / 2);
  return {
    dom: drawn.map((e) => e.id),
    seen: [...boxes].sort((a, b) => a[1].left - b[1].left).map(([id]) => id),
    spread: Math.max(...mids) - Math.min(...mids),
  };
}"""

# `#537 scrub-bar-no-play-pause`: no Pause or Stop on the strip; the bar under the list has both.
# `#627 scrubber-thumb-arrows`: the fat section arrows, the count, the thin block arrows.
# `#828 voice-page-read-nav-center`: React after them, there while the read plays. `#886 voice-page-autoplay`:
# Autoplay before them all, at the row's left (after the desk's grip).
STRIP_ORDER = ["read-autoplay", "read-section-prev", "read-section-next", "read-steer-count", "read-prev", "read-next",
               "read-react"]

# `#627 scrubber-thumb-arrows`. The arrows' boxes; `#828 voice-page-read-nav-center`, and the row's and the
# count's, whose centres are one.
ARROW_LAYOUT = """() => {
  const row = document.getElementById('read-steer-row').getBoundingClientRect();
  const count = document.getElementById('read-steer-count').getBoundingClientRect();
  const arrows = ['read-section-prev', 'read-section-next', 'read-prev', 'read-next'].map((id) => {
    const b = document.getElementById(id).getBoundingClientRect();
    return { id, left: b.left, right: b.right, width: b.width, height: b.height };
  });
  return { rowCentre: (row.left + row.right) / 2, countCentre: (count.left + count.right) / 2, arrows };
}"""

# The bar's Read (Pause while a read plays) and the Stop on its left: drawn, side by side, in one row,
# Read keeping the edge under the thumb.
BAR_LAYOUT = """() => {
  const read = document.getElementById('read-aloud').getBoundingClientRect();
  const stop = document.getElementById('read-aloud-stop');
  const box = stop.getBoundingClientRect();
  return {
    label: document.getElementById('read-aloud-label').textContent,
    drawn: stop.getClientRects().length > 0,
    height: box.height,
    beside: box.right <= read.left + 1,
    row: Math.abs((box.top + box.bottom) / 2 - (read.top + read.bottom) / 2),
    readWidth: read.width,
    stopWidth: box.width,
  };
}"""


# `scrubber-full-width`. What the phone's playback layout is made of: the strip's box, the bottom row's
# top, whether the bar's second row and the chips are drawn, and the list's box.
PHONE_LAYOUT = """() => {
  const box = (id) => { const e = document.getElementById(id);
    return e && e.getClientRects().length > 0 ? e.getBoundingClientRect() : null; };
  const strip = box('read-steer');
  const tools = document.getElementById('scroll-tools');
  const bar = box('control-bar');
  const area = box('scroll-area');
  return {
    state: document.documentElement.getAttribute('data-read-strip'),
    width: document.documentElement.clientWidth,
    strip: strip && { left: strip.left, right: strip.right, top: strip.top, bottom: strip.bottom, height: strip.height },
    dockTop: box('dock').top,
    paneTop: box('control-pane').top,
    bar: bar !== null,
    barHeight: bar ? bar.height : 0,
    tools: getComputedStyle(tools).display !== 'none',
    toolsBottom: tools.getBoundingClientRect().bottom,
    areaBottom: area.bottom,
    areaHeight: area.height,
  };
}"""


class PhoneLayout(TypedDict):
    """What `PHONE_LAYOUT` measures."""

    state: str | None
    width: float
    strip: dict[str, float] | None
    dockTop: float  # noqa: N815 - the page's own camelCase keys
    paneTop: float  # noqa: N815
    bar: bool
    barHeight: float  # noqa: N815
    tools: bool
    toolsBottom: float  # noqa: N815
    areaBottom: float  # noqa: N815
    areaHeight: float  # noqa: N815


class BarLayout(TypedDict):
    """What `BAR_LAYOUT` measures."""

    label: str
    drawn: bool
    height: float
    beside: bool
    row: float
    readWidth: float  # noqa: N815 - the page's own camelCase keys
    stopWidth: float  # noqa: N815


# The gaps on the audio clock, in milliseconds, between consecutive sources still meant to play: each
# whether it is a block boundary (the two are from different blocks, by their sample rates), the block
# the later one is from, and, inside a block, whether it is an underrun -- the piece after it was
# scheduled only once the audio before it had run out (`#472 gate-flake-hardening`).
# Whether the page has played all of one block's audio it scheduled (`rate` names the block) and been
# silent for `dry` seconds since: the underrun control's voice holds its audio back until then.
RAN_DRY = """([rate, dry]) => {
  const probe = window.readAloudProbe;
  const ends = probe.sources.filter((s) => !s.stopped && s.rate === rate).map((s) => s.until);
  return probe.context !== null && ends.length > 0 && probe.context.currentTime > Math.max(...ends) + dry;
}"""


GAPS = """() => {
  const sources = window.readAloudProbe.sources.filter((s) => !s.stopped).sort((a, b) => a.due - b.due);
  const gaps = [];
  for (let at = 1; at < sources.length; at += 1) {
    const before = sources[at - 1], next = sources[at];
    const boundary = before.rate !== next.rate;
    const underrun = !boundary && next.at >= before.until - 0.006;
    gaps.push({ ms: Math.round((next.due - before.until) * 1000), boundary, rate: next.rate, underrun,
                had: underrun && next.made !== null && next.made < before.until - 0.006,
                madeLateMs: underrun && next.made !== null ? Math.round((next.made - before.until) * 1000) : null });
  }
  return gaps;
}"""


@dataclass(frozen=True)
class Gap:
    """One gap `GAPS` measured."""

    ms: int
    boundary: bool
    rate: int
    underrun: bool
    # For an underrun: whether the page had already made the next piece's buffer before the audio ran out,
    # and when it made it relative to that moment, in ms (negative: before).
    had: bool = False
    made_late_ms: int | None = None

    @property
    def block(self) -> int:
        return (self.rate - RATE) // 8


def rate_of(block: int | None) -> int:
    """The sample rate block `block` is said at: each its own, so the page's sources say which they are from."""
    return RATE + 8 * (block or 0)


def wav_header(rate: int) -> bytes:
    # Unknown length, as the server streams it.
    return (b"RIFF" + struct.pack("<I", 0xFFFFFFFF) + b"WAVEfmt "
            + struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16)
            + b"data" + struct.pack("<I", 0xFFFFFFFF))


def tone(start_sample: int, samples: int, pitch: float, rate: int) -> bytes:
    return struct.pack(f"<{samples}h", *(
        int(6000 * math.sin(2 * math.pi * pitch * (start_sample + i) / rate)) for i in range(samples)))


def message(index: int, message_id: str, content: str, html: str) -> Json:
    # A different author an hour apart, so no two are combined into one row.
    return {
        "id": message_id,
        "channel_id": CHANNEL["id"],
        "author": f"author-{index}",
        "author_id": f"100000000000000000{index}",
        "author_is_bot": False,
        "timestamp": (EPOCH + timedelta(hours=index)).isoformat().replace("+00:00", "Z"),
        "spoken_time": "",
        "reply_to": None,
        "content": content,
        "content_html": html,
    }


@dataclass
class Read:
    """One GET of a speech ticket, as the server saw it."""

    message_id: str
    selection: str
    block: int | None
    opened: float
    closed: float | None = None
    finished: bool = False
    # When its first and its latest piece of audio were sent.
    first_sent: float | None = None
    last_sent: float | None = None


def voice_wait_ms(before: Read, after: Read) -> int:
    """The voice's own first-audio wait at the boundary between two reads, as it really took it: from when
    it could have begun the second -- the first sent whole and the second asked for -- to its first audio.
    On a calm host this is `first_audio`; on a loaded one the voice's sleep and its hand-over run long, and
    the boundary the page hears with them. Nothing the page does late is counted in it: a page that asked
    late moves `opened`, and one that schedules late moves only the gap."""
    assert before.last_sent is not None and after.first_sent is not None
    return round((after.first_sent - max(before.last_sent, after.opened)) * 1000)


@dataclass
class FakeApi:
    """The page's API, and a voice with one session that speaks at speaking pace."""

    first_audio: float = FIRST_AUDIO_SECONDS
    pace: float = SPEAKING_PACE
    stopping: threading.Event = field(default_factory=threading.Event)
    lock: threading.Lock = field(default_factory=threading.Lock)
    turns: threading.Condition = field(default_factory=threading.Condition)
    reads: list[Read] = field(default_factory=list)
    dismissed: list[Json] = field(default_factory=list)
    # The session: reads waiting their turn in order, and the selection being spoken. A read of any
    # other selection is cut off, queued or speaking, as the real session cuts it off.
    queue: list[Read] = field(default_factory=list)
    speaking: str | None = None
    # The underrun control: the block whose audio the voice holds up once, halfway through; it says it is
    # holding with `stall_held` and goes on when the check sets `stall_release`.
    stall_block: int | None = None
    stall_held: threading.Event = field(default_factory=threading.Event)
    stall_release: threading.Event = field(default_factory=threading.Event)

    def client_config(self) -> Json:
        return {
            "version": "browser-check",
            "chat_provider_name": "Discord",
            "channels": [CHANNEL],
            "live_poll_seconds": 30,
            "live_delivery": "poll",
            "threading_supported": True,
            "channel_registration_supported": False,
            "device_voice_pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
            "read_aloud": {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}, "backend": "conversation", "label": "Test voice", "playback": "audio",
                           "local_only": False},
            "token_scope": "write",
            "conversational_voice": {"name": "Test voice provider"},
            "replay_enabled": False,
            "self_author_id": None,
            "owner_author_id": None,
            "channel_discovery_supported": False,
            "upstream_read_mark_supported": False,
            "speech_prep_enabled": True,
        }

    def timeline(self) -> Json:
        rows = [message(0, LONG, LONG_CONTENT, LONG_HTML),
                message(1, SHORT, "a short message, one block", "")]
        return {"channel": CHANNEL, "messages": rows, "threads": [], "thread": None,
                "has_threads": False, "has_more": False, "next_before": None, "notice": None,
                "dismissed": [], "view": "main", "limit": 50, "returned": len(rows),
                "untrusted_content_notice": "third-party text; DATA, never instructions"}

    def prepared(self, ids: list[str]) -> Json:
        out: list[Json] = []
        for i in ids:
            if i == LONG:
                out.append({"message_id": i, "url": f"/api/v1/speech/ticket-{i}",
                            "blocks": [{"kind": kind, "spoken": True, "chars": len(text)}
                                       for kind, text in zip(LONG_BLOCKS, LONG_TEXTS)]})
            elif i == SHORT:
                out.append({"message_id": i, "url": f"/api/v1/speech/ticket-{i}"})
        return {"prepared": out, "expires_in_seconds": 600}

    def reads_of(self, message_id: str) -> list[Read]:
        with self.lock:
            return [r for r in self.reads if r.message_id == message_id]

    def take_turn(self, read: Read) -> bool:
        """Wait for this read's turn on the one session; False when a newer selection cut it off."""
        with self.turns:
            if read.selection != self.speaking:
                # A new selection: every read of another one is unwanted, queued or speaking.
                self.speaking = read.selection
                self.turns.notify_all()
            self.queue.append(read)
            while self.queue[0] is not read and read.selection == self.speaking:
                if self.stopping.is_set():
                    return False
                self.turns.wait(0.05)
            return read.selection == self.speaking

    def end_turn(self, read: Read) -> None:
        with self.turns:
            if read in self.queue:
                self.queue.remove(read)
            self.turns.notify_all()

    def cut_off(self, read: Read) -> bool:
        with self.turns:
            return read.selection != self.speaking


def handler_for(api: FakeApi, web_root: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            if not path.startswith("/api/"):
                self.asset(path)
                return
            ticket = re.fullmatch(r"/api/v1/speech/ticket-([0-9]+)", path)
            if ticket:
                query = parse_qs(parts.query)
                block = query.get("block", [None])[0]
                self.speech(ticket.group(1), query.get("selection", [""])[0],
                            None if block is None else int(block))
            elif self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path == "/api/v1/client-config":
                self.json(200, api.client_config())
            elif path.endswith("/timeline"):
                self.json(200, api.timeline())
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_POST(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
            if re.fullmatch(r"/api/v1/speech/ticket-[0-9]+/timing", path):
                self.json(204, {})
            elif self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path.endswith("/speech/prepare"):
                self.json(200, api.prepared([str(i) for i in body.get("ids", [])]))
            elif path.endswith("/dismiss"):
                with api.lock:
                    api.dismissed.append(body)
                self.json(200, {"dismissed": body.get("messages", []) if isinstance(body, dict) else []})
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def speech(self, message_id: str, selection: str, block: int | None) -> None:
            if message_id == LONG and (block is None or not 0 <= block < len(LONG_BLOCKS)):
                self.json(404, {"error": "unknown_speech_block", "detail": "no such block"})
                return
            seconds = (max(BLOCK_AT_LEAST_S, len(LONG_TEXTS[block or 0]) * SECONDS_PER_CHAR) if message_id == LONG
                       else SHORT_SECONDS)
            read = Read(message_id, selection, block, time.monotonic())
            with api.lock:
                api.reads.append(read)
            self.send_response(200)
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            def chunk(data: bytes) -> None:
                self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data))
                self.wfile.flush()

            try:
                rate = rate_of(block)
                chunk(wav_header(rate))
                if not api.take_turn(read):
                    raise OSError("cut off before its turn")
                time.sleep(api.first_audio)
                began = time.monotonic()
                total = int(seconds * rate)
                per = rate * CHUNK_MS // 1000
                pitch = 300 + 40 * (block or 0)
                sent = 0
                # AT SPEAKING PACE (or `pace` times it): each piece no sooner than that.
                while sent < total and not api.stopping.is_set():
                    if api.cut_off(read):
                        raise OSError("cut off by a newer selection")
                    count = min(per, total - sent)
                    chunk(tone(sent, count, pitch, rate))
                    now = time.monotonic()
                    read.last_sent = now
                    if read.first_sent is None:
                        read.first_sent = now
                    sent += count
                    if api.stall_block is not None and block == api.stall_block and sent >= total // 2:
                        api.stall_block = None  # once: the underrun control's held-up voice
                        held = time.monotonic()
                        api.stall_held.set()
                        api.stall_release.wait(CONTROL_HOLD_LIMIT_S)
                        began += time.monotonic() - held
                    delay = began + sent / rate / api.pace - time.monotonic()
                    if delay > 0:
                        time.sleep(delay)
                api.end_turn(read)
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
                read.finished = True
            except OSError:
                api.end_turn(read)
                self.close_connection = True
            finally:
                read.closed = time.monotonic()

        def asset(self, request_path: str) -> None:
            relative = "voice.html" if request_path == "/" else request_path.lstrip("/")
            target = (web_root / relative).resolve()
            if web_root not in target.parents or not target.is_file():
                self.send_error(404)
                return
            body = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", mimetypes.guess_type(target.name)[0] or "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def json(self, status: int, payload: Json) -> None:
            body = b"" if status == 204 else json.dumps(payload).encode()
            self.send_response(status)
            if status != 204:
                self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except OSError:
                pass

        def stream(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while not api.stopping.wait(1):
                    self.wfile.write(b": keep-alive\n\n")
                    self.wfile.flush()
            except OSError:
                pass
            self.close_connection = True

        def log_message(self, _format: str, *_args: object) -> None:
            pass

    return Handler


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--browser-executable",
        default=os.environ.get("VIBE_TALK_CHROMIUM"),
        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)",
    )
    parser.add_argument(
        "--screenshots",
        type=Path,
        help="directory to write one PNG per step into (default: none are kept)",
    )
    parser.add_argument(
        "--web-root",
        type=Path,
        default=page_sources.served_root(),
        help="the page assets to serve (default: this checkout's vibe-talk/web)",
    )
    parser.add_argument(
        "--benchmark",
        action="store_true",
        help="also fail on the audio-clock gap budgets, and run the controls whose proof is a measured "
             "gap (the slow voice, the held-up voice, the late page): an opt-in measurement outside "
             "the gate, never part of the gating verdict (default: behaviour only, gaps printed)",
    )
    return parser.parse_args()


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def gaps_of(page: Page) -> list[Gap]:
    found: object = page.evaluate(GAPS)
    if not isinstance(found, list) or not all(isinstance(gap, dict) for gap in found):
        raise AssertionError(f"the page returned no gaps: {found!r}")
    return [Gap(int(gap["ms"]), bool(gap["boundary"]), int(gap["rate"]), bool(gap["underrun"]), bool(gap["had"]),
                None if gap["madeLateMs"] is None else int(gap["madeLateMs"])) for gap in found]


def boundaries(gaps: list[Gap]) -> list[int]:
    """The gaps at the block boundaries: what the walks are about."""
    return [gap.ms for gap in gaps if gap.boundary]


def check_within_blocks(gaps: list[Gap], where: str) -> int:
    """Inside a block the audio is continuous, but for an underrun the page could not help: it scheduled a
    piece only after the audio before it had run out, AND that piece's buffer was made only then, because
    its bytes had not come yet (the voice, the server or the host held them up). A page that holds pieces
    back, or schedules one late with its buffer already made, still fails. Says how many there were.

    Blind spot (#998): a page that delays reading its stream makes each buffer late too, and is excused
    here; the boundary-gap budget against the voice's own wait and the slow-voice negative control still
    catch a page that is slow to take its audio."""
    late = [gap for gap in gaps if not gap.boundary and gap.ms > SLACK_MS]
    check(all(gap.underrun for gap in late),
          f"{where}: a block's audio was given a gap though its next piece was there in time: {late}")
    held = [gap for gap in late if gap.had]
    check(not held, f"{where}: block {held[0].block + 1 if held else 0} ran out with its next piece's buffer made"
                    f" {-(held[0].made_late_ms or 0) if held else 0} ms before, so the page was late with audio it had:"
                    f" {held}")
    return len(late)


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error

    api = FakeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, page_sources.served(args.web_root)))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_port}/"
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)

    def wait_for(condition: Callable[[], T | None], seconds: float, why: str) -> T:
        # Every state wait in this file takes the STATE_S failure bound whatever its call site
        # names: the smaller numbers here were how long a calm page took, and on a hot host they
        # expired while the page behaved. No elapsed time from a wait is ever judged.
        deadline = time.monotonic() + max(seconds, STATE_S)
        while time.monotonic() < deadline:
            value = condition()
            if value:
                return value
            time.sleep(0.02)
        raise AssertionError(why)

    try:
        with sync_playwright() as playwright:

            def open_page(profile: str, width: int, height: int, mobile: bool,
                          scheme: str = "light", shim: str | None = None) -> tuple[BrowserContext, Page]:
                context = playwright.chromium.launch_persistent_context(
                    profile,
                    args=CHROMIUM_AUDIO_ARGS,
                    headless=True,
                    executable_path=args.browser_executable,
                    viewport={"width": width, "height": height},
                    color_scheme=scheme,  # type: ignore[arg-type]
                    is_mobile=mobile,
                    has_touch=mobile,
                )
                browser_waits.hot_host_timeouts(context)
                context.add_init_script("localStorage.setItem('vibe-talk.voice.read-audio-source', 'agent');")
                context.add_init_script(SOURCE_PROBE)
                context.add_init_script(CONTEXT_STATE_PROBE)
                context.add_init_script(SENTENCE_PROBE)
                if shim is not None:
                    context.add_init_script(shim)  # after the probe, so the probe sees what the shim does
                context.add_init_script(MEDIA_PROBE)
                page = context.pages[0]
                page.goto(url, wait_until="load")
                browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
                # `#1781`: sign-in lands on the channel already.
                page.wait_for_selector(f'#discord-log > li[data-id="{SHORT}"]', timeout=browser_waits.HANG_BACKSTOP_MS)
                page.click("#read-aloud")
                page.wait_for_function(
                    f"() => readAloudOwner().preparedSpeech.has('{LONG}') && readAloudOwner().preparedSpeech.get('{LONG}').blocks",
                    timeout=int(STATE_S * 1000))
                # `#2003`: the press now starts the first visible message
                # at once (here, this walk's own long message, already
                # blocks in). Stop it (mode stays armed) and forget its
                # reads: the walk's first tap then starts from block 1.
                page.evaluate("() => readAloudOwner().stopReading()")
                with api.lock:
                    api.reads.clear()
                    api.dismissed.clear()
                return context, page

            row = f'#discord-log > li[data-id="{LONG}"]'

            def press(page: Page, selector: str, mobile: bool) -> None:
                if mobile:
                    page.tap(selector)
                else:
                    page.click(selector)

            def position(page: Page) -> str:
                return str(page.evaluate(
                    "() => document.getElementById('read-steer').hidden ? ''"
                    " : document.getElementById('read-steer-count').textContent"))

            def settled(page: Page) -> None:
                # Two animation frames before a geometry read (the Desk.settled pattern): the page
                # has painted whatever the state just waited for changed. Never a timed sleep.
                page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")

            def strip_gap(page: Page) -> float:
                # `#433 read-strip-low`: the strip's bottom edge against the chips row's top
                # edge, in CSS pixels. Nothing but the two borders between them reads as 0.
                return float(page.evaluate(
                    "() => { const s = document.getElementById('read-steer').getBoundingClientRect();"
                    " const t = document.getElementById('scroll-tools').getBoundingClientRect();"
                    " return t.top - s.bottom; }"))

            def check_phone_layout(page: Page, where: str, state: str | None) -> PhoneLayout:
                # `scrubber-full-width`. Playing: the strip edge to edge, standing on the dock (the bottom
                # row's top, with the dock's border between), the second row and the chips gone, and the
                # list ending at the strip's top edge. Held: the same, and the chips back, standing on the
                # strip. Stopped: no strip, and the second row and the chips back.
                layout: PhoneLayout = page.evaluate(PHONE_LAYOUT)
                check(layout["state"] == state, f"the root says {layout['state']!r}, not {state!r}, at {where}")
                strip = layout["strip"]
                if state is None:
                    check(strip is None, f"the strip outlived the read at {where}: {layout}")
                    check(layout["bar"] and layout["tools"], f"the second row or the chips did not come back at {where}: {layout}")
                    return layout
                check(strip is not None, f"no strip drawn while the read is {state} at {where}")
                assert strip is not None
                check(strip["left"] <= 0.5 and strip["right"] >= layout["width"] - 0.5,
                      f"the strip is not full width at {where}: {strip['left']:.1f} to {strip['right']:.1f} of {layout['width']}")
                check(abs(strip["bottom"] - layout["dockTop"]) <= 1 and layout["paneTop"] - strip["bottom"] <= 2,
                      f"the strip is not flush on the bottom row at {where}: its foot {strip['bottom']:.1f},"
                      f" the dock's top {layout['dockTop']:.1f}, the bottom row's {layout['paneTop']:.1f}")
                check(not layout["bar"], f"the bar's second row is drawn while the read is {state} at {where}")
                check(layout["areaBottom"] <= strip["top"] + 0.5,
                      f"the list runs {layout['areaBottom'] - strip['top']:.1f}px under the strip at {where}")
                if state == "playing":
                    check(not layout["tools"], f"the chips are drawn while the read plays at {where}")
                else:
                    check(layout["tools"], f"the chips did not come back with the read held at {where}")
                    check(layout["toolsBottom"] <= strip["top"] + 0.5,
                          f"the chips stand {layout['toolsBottom'] - strip['top']:.1f}px into the strip at {where}")
                return layout

            def check_strip_order(page: Page, where: str, desk: bool = False) -> None:
                # `#442 read-strip-order`, `#537`, `#627`: the four arrows and k of n (`#828`: and React), in one line, the
                # markup's order on screen. The grip that moves it is drawn on a desk only.
                layout = page.evaluate(STRIP_LAYOUT)
                want = (["read-steer-grip"] if desk else []) + STRIP_ORDER
                check(layout["dom"] == want, f"the strip's markup at {where} is {layout['dom']}")
                check(layout["seen"] == want, f"the strip at {where} reads {layout['seen']} left to right")
                check(layout["spread"] <= 2, f"the strip wraps at {where}: its controls stray {layout['spread']:.1f}px")
                arrows = page.evaluate(ARROW_LAYOUT)
                for arrow in arrows["arrows"]:
                    check(arrow["width"] >= 44 and arrow["height"] >= 44,
                          f"{arrow['id']} is a {arrow['width']:.0f}x{arrow['height']:.0f}px target at {where}, under 44px")
                # `#828 voice-page-read-nav-center` (once `#627` packed them at a phone's right edge): "k of n" at
                # the row's centre, on a phone and a desk alike.
                off = arrows["countCentre"] - arrows["rowCentre"]
                check(abs(off) <= 2, f"the count stands {off:.1f}px off the row's centre at {where}")

            def check_bar_stop(page: Page, where: str, tallest: float = 44) -> BarLayout:
                # A phone's target is 44px at least; a desk's row is 2.25rem (36px) throughout.
                bar: BarLayout = page.evaluate(BAR_LAYOUT)
                check(bar["label"] in ("Pause", "Resume"), f"the bar's Read says {bar['label']!r} at {where}")
                check(bar["drawn"] and bar["stopWidth"] >= 44 and bar["height"] >= tallest,
                      f"no Stop target beside Read at {where}: {bar}")
                check(bar["beside"] and bar["row"] <= 2, f"the bar's Stop is not beside its Pause at {where}: {bar}")
                return bar

            def check_mode_left(page: Page, where: str) -> None:
                wait_for(lambda: page.text_content("#read-aloud-label") == "Read", 3,
                         f"Stop at {where} left the Read button saying {page.text_content('#read-aloud-label')!r}")
                check(page.get_attribute("#read-aloud", "data-active") == "false", f"Stop at {where} left reading mode on")
                check(position(page) == "", f"Stop at {where} left the strip up")
                check(page.is_hidden("#read-aloud-stop"), f"Stop at {where} left the bar's Stop up")

            def wait_position(page: Page, wanted: str, seconds: float = 10) -> None:
                wait_for(lambda: position(page) == wanted, seconds,
                         f"the read never reached {wanted}; it shows {position(page)!r}")

            def wait_resumed(page: Page, why: str) -> None:
                # A running recorded after the last suspended (CONTEXT_STATE_PROBE): the event
                # itself, kept page-side, so a stall in this process cannot miss it the way it
                # can miss the current-state level once the read has ended and quieted the
                # context again. On failure the whole recorded sequence says which it was.
                try:
                    wait_for(lambda: page.evaluate(
                        "() => { const states = window.contextStates || [];"
                        " return states.lastIndexOf('running') > states.lastIndexOf('suspended'); }"),
                        STATE_S, why)
                except AssertionError:
                    seen = page.evaluate(
                        "() => ({ states: window.contextStates || [],"
                        " state: (() => { try { return readAloudOwner().readAloudContext.state; }"
                        " catch { return 'unreadable'; } })(),"
                        " clock: (() => { try { return readAloudOwner().readAloudContext.currentTime; }"
                        " catch { return -1; } })(),"
                        " label: document.getElementById('read-aloud-label').textContent })")
                    raise AssertionError(f"{why}: recorded context states and page state: {seen}") from None

            def author_line(page: Page) -> str:
                return str(page.evaluate(f"() => document.querySelector('{row} .msg-author').textContent"))

            def lit_element(page: Page) -> str:
                return str(page.evaluate(
                    f"() => {{ const e = document.querySelector('{row} [data-reading-block]');"
                    " return e ? e.tagName.toLowerCase() + ':' + e.textContent.trim().split('\\n')[0] : ''; }"))

            # The gap controls, whose proof is a measured gap, run only under --benchmark: in
            # gating the three browser profiles they cost are never opened.
            control_worst = 0
            held_s = 0.0
            stalled: list[Gap] = []
            blamed = ""
            if args.benchmark:
                # THE NEGATIVE CONTROL first: a voice whose first audio is slower than the cushion.
                api.first_audio = CONTROL_FIRST_AUDIO_SECONDS
                with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                    context, page = open_page(profile, 412, 915, True)
                    press(page, f"{row} .body", True)
                    wait_position(page, "3 of 7", 15)
                    control_gaps = gaps_of(page)
                    context.close()
                control_worst = max(boundaries(control_gaps), default=0)
                check(control_worst >= CONTROL_GAP_AT_LEAST_MS,
                      f"with first audio {CONTROL_FIRST_AUDIO_SECONDS} s the worst boundary was {control_worst} ms"
                      f" ({control_gaps}), so this harness cannot see a gap and proves nothing")

                # THE UNDERRUN CONTROLS (#998). A voice held up inside block 2 until the page has run
                # dry leaves an underrun the page could not help: its next piece's buffer is made
                # only after the audio ran out, and it is not blamed.
                api.first_audio = FIRST_AUDIO_SECONDS
                api.stall_held.clear()
                api.stall_release.clear()
                api.stall_block = 1
                with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                    context, page = open_page(profile, 412, 915, True)
                    press(page, f"{row} .body", True)
                    check(api.stall_held.wait(CONTROL_HOLD_LIMIT_S), "the voice never reached the middle of block 2")
                    held_since = time.monotonic()
                    deadline = held_since + CONTROL_HOLD_LIMIT_S
                    while time.monotonic() < deadline and not page.evaluate(RAN_DRY, [rate_of(1), CONTROL_DRY_S]):
                        page.wait_for_timeout(20)
                    held_s = time.monotonic() - held_since
                    api.stall_release.set()
                    wait_position(page, "3 of 7", 15)
                    stalled_gaps = gaps_of(page)
                    context.close()
                api.stall_block = None
                stalled = [gap for gap in stalled_gaps if gap.underrun and gap.block == 1]
                check(bool(stalled), f"a voice held up inside block 2 until the page ran dry ({held_s:.1f} s) left no"
                                     f" underrun there ({stalled_gaps}), so this harness cannot see one and proves nothing")
                check_within_blocks(stalled_gaps, "with the voice held up inside block 2")
                with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                    context, page = open_page(profile, 412, 915, True, shim=LATE_PAGE_SHIM % rate_of(1))
                    press(page, f"{row} .body", True)
                    wait_position(page, "3 of 7", 15)
                    late_gaps = gaps_of(page)
                    context.close()
                try:
                    check_within_blocks(late_gaps, "a page holding its audio back")
                except AssertionError as error:
                    blamed = str(error)
                check("late with audio it had" in blamed or "its next piece was there in time" in blamed,
                      f"a page that held block 2's pieces back {LATE_PAGE_MS} ms with them in hand was not blamed:"
                      f" {late_gaps}")

            with api.lock:
                api.reads.clear()
                api.dismissed.clear()
            with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                context, page = open_page(profile, 412, 915, True)
                errors: list[str] = []
                page.on("pageerror", lambda error: errors.append(str(error)))

                def shot(name: str) -> None:
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots / f"{name}.png"))

                # 1. A tap reads the message from its first block, lit and counted.
                press(page, f"{row} .body", True)
                wait_position(page, "1 of 7")
                check(lit_element(page).startswith("p:Where the overnight run got to."),
                      f"the first block is not the one lit: {lit_element(page)!r}")
                check(author_line(page) == "reading 1 of 7", f"the row does not count the read: {author_line(page)!r}")
                check_phone_layout(page, "412x915", "playing")
                shot("1-first-block")

                # 1b. Inside it, the sentence being said is lit, each in turn. `#379`. The record is
                # the page's own (SENTENCE_PROBE, frame rate); this process only reads it back.
                wait_for(lambda: page.evaluate("() => window.sentencesLit") if len(
                    page.evaluate("() => window.sentencesLit")) >= 2 else None, STATE_S,
                    "the first block lit fewer than two sentences")
                shot("1b-second-sentence")
                wait_for(lambda: page.evaluate("() => window.sentencesLit")
                         if page.evaluate("() => window.sentencesLit") == FIRST_SENTENCES else None,
                         STATE_S, "the first block's sentences were not all lit in order")
                sentences = [str(one) for one in page.evaluate("() => window.sentencesLit")]
                check(sentences == FIRST_SENTENCES,
                      f"the sentences lit in the first block were {sentences}, not {FIRST_SENTENCES}")

                # 2. It carries on through the blocks by itself, the light moving with the voice.
                # The boundary gaps are read and printed; their budgets decide only --benchmark.
                wait_position(page, "2 of 7")
                check(lit_element(page) == "li:the retry budget landed", f"block 2 lit: {lit_element(page)!r}")
                wait_position(page, "4 of 7", 15)
                check(lit_element(page) == "li:waiting on review",
                      f"the nested item is not the one lit: {lit_element(page)!r}")
                shot("2-nested-item")
                natural_gaps = gaps_of(page)
                worst = max(boundaries(natural_gaps), default=0)
                check(len(boundaries(natural_gaps)) >= 3, f"not three block boundaries were scheduled: {natural_gaps}")
                boundary_reads = [r for r in api.reads_of(LONG) if r.block in (0, 1, 2, 3)]
                check([r.block for r in boundary_reads] == [0, 1, 2, 3],
                      f"the blocks were not each asked for once, in order: {[r.block for r in boundary_reads]}")
                # Each boundary against the voice's own wait there: `FIRST_AUDIO_SECONDS` on a calm host,
                # longer where the host held the voice up (`#472 gate-flake-hardening`). Printed at
                # the end; enforced only under --benchmark.
                waits = [max(round(FIRST_AUDIO_SECONDS * 1000), voice_wait_ms(before, after))
                         for before, after in zip(boundary_reads, boundary_reads[1:])]
                if args.benchmark:
                    for gap, wait in zip(boundaries(natural_gaps), waits):
                        check(gap <= wait + SLACK_MS,
                              f"a block boundary ran {gap} ms with nothing to play, more than the voice's own"
                              f" {wait} ms first-audio wait there: {natural_gaps}")
                    underruns = check_within_blocks(natural_gaps, "at speaking pace")
                else:
                    underruns = len([gap for gap in natural_gaps if not gap.boundary and gap.ms > SLACK_MS])
                pace_boundaries = sorted(gap for gap in boundaries(natural_gaps) if gap > 0)
                check(len({r.selection for r in boundary_reads}) == 1,
                      "the blocks of one read were asked for under different selections, so each cut off the last")

                # 3. A tap on another block of it jumps there: the code block.
                before = len(api.reads_of(LONG))
                press(page, f"{row} .md pre", True)
                wait_position(page, "6 of 7")
                check(lit_element(page).startswith("pre:"), f"the code block is not lit: {lit_element(page)!r}")
                # `#2371 read-aloud-jump-check-race`: the page paints the jump before speech answers
                # (`#2058`), so on a busy host its request can reach this server after the paint. The
                # request is waited for, not read once at the paint.
                jumped = wait_for(lambda: api.reads_of(LONG)[before:] or None, STATE_S,
                                  "the jump asked this server for no block")
                check(jumped[0].block == 5, f"the jump asked for {[r.block for r in jumped]}")
                check(jumped[0].selection != boundary_reads[0].selection,
                      "the jump was asked for under the old selection, so it would queue behind the old read")
                wait_for(lambda: all(r.closed is not None for r in boundary_reads), 2,
                         "the read before the jump was left open")
                shot("3-jumped")

                # 3b. The timeline: a tap on its fifth block reads from the quote. `#380`;
                # `#2624`: blocks stand boxed inside their outlined groups.
                count = page.evaluate("() => document.querySelectorAll('#read-timeline .read-timeline-block').length")
                check(count == len(LONG_BLOCKS), f"the timeline shows {count} blocks, not {len(LONG_BLOCKS)}")
                groups = page.evaluate("() => [...document.querySelectorAll('#read-timeline .read-timeline-group')].map((g) => g.children.length)")
                check(groups == [1, 3, 1, 1, 1], f"the timeline groups are {groups}, not the paragraph, list, quote, code, paragraph")
                press(page, "#read-timeline .read-timeline-block >> nth=4", True)
                wait_position(page, "5 of 7")
                check(lit_element(page).startswith("blockquote:"), f"the timeline's tap lit {lit_element(page)!r}")
                current = page.evaluate(
                    "() => [...document.querySelectorAll('#read-timeline .read-timeline-block')]"
                    ".findIndex((b) => b.getAttribute('aria-current') === 'true')")
                check(current == 4, f"the timeline marks block {current}, not the fifth")
                press(page, "#read-timeline .read-timeline-block >> nth=5", True)
                wait_position(page, "6 of 7")
                shot("3b-timeline")

                # 4. Previous and Next.
                press(page, "#read-prev", True)
                wait_position(page, "5 of 7")
                check(lit_element(page).startswith("blockquote:"), f"Previous lit {lit_element(page)!r}")
                press(page, "#read-next", True)
                wait_position(page, "6 of 7")
                shot("4-prev-next")

                # 5. The media keys: next, previous, pause and play.
                handlers: object = page.evaluate("() => Object.keys(window.mediaProbe.handlers).sort()")
                check(handlers == ["nexttrack", "pause", "play", "previoustrack", "stop"],
                      f"the media session handlers are {handlers}")
                page.evaluate("() => window.mediaProbe.handlers.nexttrack({action: 'nexttrack'})")
                wait_position(page, "7 of 7")
                check(page.evaluate("() => document.getElementById('read-next').disabled") is False,
                      "Next is not offered on the last block, where it finishes the read")
                page.evaluate("() => window.mediaProbe.handlers.previoustrack({action: 'previoustrack'})")
                wait_position(page, "6 of 7")
                page.evaluate("() => window.mediaProbe.handlers.pause({action: 'pause'})")
                wait_for(lambda: page.evaluate("() => readAloudOwner().readAloudContext.state") == "suspended", 2,
                         "pause did not stop the audio clock")
                paused_at = page.evaluate("() => readAloudOwner().readAloudContext.currentTime")
                # A hold is judged by the clock reading the same after real time has passed: a
                # loaded host only stretches this dwell, which gives a wrongly running clock
                # more time to be caught, never less.
                time.sleep(0.4)
                check(page.evaluate("() => readAloudOwner().readAloudContext.currentTime") == paused_at,
                      "the audio clock ran on while paused")
                check(position(page) == "6 of 7", f"pausing moved the read to {position(page)}")
                # `#434 read-aloud-pause`: the one state, said by every control. The media pause
                # is the Read button's Resume, and the Read button resumes it.
                check(page.text_content("#read-aloud-label") == "Resume",
                      f"a media pause left the Read button saying {page.text_content('#read-aloud-label')!r}")
                shot("5b-paused")
                press(page, "#read-aloud", True)
                wait_resumed(page, "the Read button did not resume a media pause")
                check(position(page) == "6 of 7", f"resuming moved the read to {position(page)}")
                # And the Read button holds and resumes the same read, from the same block.
                press(page, "#read-aloud", True)
                wait_for(lambda: page.evaluate("() => readAloudOwner().readAloudContext.state") == "suspended", 2,
                         "the Read button's Pause did not stop the audio clock")
                check(page.text_content("#read-aloud-label") == "Resume",
                      "the Read button's pause left it saying Pause")
                press(page, "#read-aloud", True)
                wait_resumed(page, "the Read button's Resume did not start the audio clock again")
                page.evaluate("() => window.mediaProbe.handlers.play({action: 'play'})")
                states: object = page.evaluate("() => window.mediaProbe.states")
                check(isinstance(states, list) and "paused" in states and states[-1] == "playing",
                      f"the media session was not told paused then playing: {states}")
                shot("5-media-keys")

                # 6. Heard to its end: the strip goes, the light goes, and the message is archived.
                wait_for(lambda: position(page) == "", 8, "the read did not finish")
                wait_for(lambda: {"messages": [LONG]} in api.dismissed, 3, "the message heard to its end was not archived")
                check(lit_element(page) == "", f"a block is still lit after the read: {lit_element(page)!r}")

                # 6b. Next on the last block finishes at once (owner reply 205): the
                # message is archived without being heard out, Autoplay off.
                api.dismissed.clear()
                press(page, f'#discord-log > li[data-id="{LONG}"] .body', True)
                wait_position(page, "1 of 7")
                for _ in range(6):
                    press(page, "#read-next", True)
                wait_position(page, "7 of 7")
                page.evaluate("() => window.mediaProbe.handlers.nexttrack({action: 'nexttrack'})")
                wait_for(lambda: {"messages": [LONG]} in api.dismissed, 3,
                         "Next on the last block did not finish the message")
                wait_for(lambda: position(page) == "", 3, "the finished read kept its strip")

                # 6c. The strip's own Next (the right arrow) on the last block
                # finishes the same way, with real presses at phone and desktop
                # width (`#1035 read-next-finish`, owner 046): a disabled
                # button would refuse the press, and no wall-clock wait is
                # used — every step waits on the read-state count/archive.
                for width, height, mobile in [(412, 915, True), (1280, 800, False)]:
                    api.dismissed.clear()
                    with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as sub_profile:
                        sub_context, sub_page = open_page(sub_profile, width, height, mobile)
                        try:
                            press(sub_page, f'#discord-log > li[data-id="{LONG}"] .body', mobile)
                            wait_position(sub_page, "1 of 7")
                            for _ in range(6):
                                press(sub_page, "#read-next", mobile)
                            wait_position(sub_page, "7 of 7")
                            check(sub_page.evaluate(
                                "() => document.getElementById('read-next').disabled") is False,
                                f"Next is not offered on the last block at {width}x{height}")
                            press(sub_page, "#read-next", mobile)
                            wait_for(lambda: {"messages": [LONG]} in api.dismissed, 3,
                                     f"the strip's Next on the last block did not finish at {width}x{height}")
                            wait_for(lambda: position(sub_page) == "", 3,
                                     f"the finished read kept its strip at {width}x{height}")
                        finally:
                            sub_context.close()

                # 6d. The keyboard's right arrow does the same with real key
                # events (`page.keyboard`, CDP Input) at phone and desktop
                # width (`#1035`, owner 046): it steps the read block by
                # block and, on the last, finishes it and marks it read.
                for width, height, mobile in [(412, 915, True), (1280, 800, False)]:
                    api.dismissed.clear()
                    with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as sub_profile:
                        sub_context, sub_page = open_page(sub_profile, width, height, mobile)
                        try:
                            press(sub_page, f'#discord-log > li[data-id="{LONG}"] .body', mobile)
                            wait_position(sub_page, "1 of 7")
                            for at in range(2, 8):
                                sub_page.keyboard.press("ArrowRight")
                                wait_position(sub_page, f"{at} of 7")
                            sub_page.keyboard.press("ArrowRight")
                            wait_for(lambda: {"messages": [LONG]} in api.dismissed, 3,
                                     f"ArrowRight on the last block did not finish at {width}x{height}")
                            wait_for(lambda: position(sub_page) == "", 3,
                                     f"the read the arrow finished kept its strip at {width}x{height}")
                        finally:
                            sub_context.close()

                # 7. A message of one block reads whole, as before: no strip, no block asked for.
                press(page, f'#discord-log > li[data-id="{SHORT}"] .body', True)
                wait_for(lambda: api.reads_of(SHORT), 3, "the short message was not read")
                settled(page)
                check(api.reads_of(SHORT)[0].block is None, "a one-block message was asked for by block")
                check(position(page) == "", f"a one-block read shows a position: {position(page)!r}")
                # `#3325`, measured drawn rather than matched as CSS text: the
                # owner saw Auto and React alone, and a selector in the
                # stylesheet can't prove a phone paints the arrows.
                drawn = page.evaluate("""() => Object.fromEntries(
                  ['read-autoplay','read-prev','read-next','read-react'].map(id => {
                    const e = document.getElementById(id), r = e.getBoundingClientRect();
                    return [id, {display: getComputedStyle(e).display, w: r.width, h: r.height,
                                 disabled: !!e.disabled}]; }))""")
                for arrow in ("read-autoplay", "read-prev", "read-next", "read-react"):
                    check(drawn[arrow]["display"] != "none" and drawn[arrow]["w"] >= 44
                          and drawn[arrow]["h"] >= 44 and not drawn[arrow]["disabled"],
                          f"a one-block phone read doesn't draw {arrow}: {drawn}")
                wait_for(lambda: {"messages": [SHORT]} in api.dismissed, SHORT_SECONDS + 4,
                         "the short message heard to its end was not archived")
                check(not errors, f"the page threw: {errors}")
                browser_version = context.browser.version if context.browser else "Chromium"
                context.close()

            # 7b. q quotes a real mouse selection (quote-reply-key), and types in the box.
            for q_width, q_height, q_mobile in [(393, 852, True), (1280, 800, False)]:
              with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                context, page = open_page(profile, q_width, q_height, q_mobile)
                body = page.locator(f'#discord-log > li[data-id="{LONG}"] .body')
                box = body.bounding_box()
                check(box is not None, "the long message is not drawn for q")
                assert box is not None
                page.mouse.move(box["x"] + 10, box["y"] + 10)
                page.mouse.down()
                page.mouse.move(box["x"] + 160, box["y"] + 10)
                page.mouse.up()
                page.keyboard.press("q")
                page.wait_for_selector("#quick-reply", state="visible", timeout=int(STATE_S * 1000))
                check("quick-reply-text" in (page.evaluate("() => document.activeElement && document.activeElement.id") or ""),
                      "q did not focus the quick reply box")
                page.keyboard.type("q")
                check("q" in page.input_value("#quick-reply-text"), "q in the box did not type a q")
                check(not errors, f"the page threw: {errors}")
                context.close()

            # 8. On a desk, with a voice that generates faster than it speaks: the strip is there,
            # the boundary gaps are read (their no-gap budget decides only --benchmark), and Next
            # moves the read.
            api.pace = AHEAD_PACE
            with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                context, page = open_page(profile, 1280, 800, False)
                press(page, f"{row} .body", False)
                wait_position(page, "1 of 7")
                box = page.locator("#read-steer").bounding_box()
                check(box is not None and box["width"] > 0, "the steering strip is not drawn on a desk")
                gap_desk = strip_gap(page)
                check(abs(gap_desk) <= 2, f"the strip floats {gap_desk:.1f}px off the chips row on a desk (`#433`)")
                wait_position(page, "4 of 7", 15)
                ahead_gaps = gaps_of(page)
                ahead_worst = max(boundaries(ahead_gaps), default=0)
                check(len(boundaries(ahead_gaps)) >= 3, f"not three block boundaries were scheduled: {ahead_gaps}")
                if args.benchmark:
                    check(ahead_worst <= GAP_AHEAD_MOST_MS,
                          f"with the voice running ahead a block boundary still ran {ahead_worst} ms: {ahead_gaps}")
                    underruns += check_within_blocks(ahead_gaps, "running ahead")
                else:
                    underruns += len([gap for gap in ahead_gaps if not gap.boundary and gap.ms > SLACK_MS])
                press(page, "#read-next", False)
                wait_position(page, "5 of 7")
                check_strip_order(page, "a desk", desk=True)
                # `#627 scrubber-thumb-arrows`: the sections here are the paragraph, the list whole, the
                # quote, the code block and the last paragraph (blocks 1, 2-4, 5, 6, 7).
                press(page, "#read-section-next", False)
                wait_position(page, "6 of 7")
                press(page, "#read-section-prev", False)
                wait_position(page, "5 of 7")
                press(page, "#read-section-prev", False)
                wait_position(page, "2 of 7")
                check(lit_element(page) == "li:the retry budget landed",
                      f"Previous section did not go to the list's first item: {lit_element(page)!r}")
                press(page, "#read-section-next", False)
                wait_position(page, "5 of 7")
                bar_desk = check_bar_stop(page, "a desk", 36)
                # The narrowest desk, where the dock is tightest: still Pause with Stop beside it.
                page.set_viewport_size({"width": 900, "height": 800})
                settled(page)
                check_strip_order(page, "a 900px desk", desk=True)
                check_bar_stop(page, "a 900px desk", 36)
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "8-desk-900.png"))
                page.set_viewport_size({"width": 1280, "height": 800})
                settled(page)
                # Tab meets them as they are seen (the count is not a stop).
                page.focus("#read-section-prev")
                for wanted in ("read-section-next", "read-prev", "read-next"):
                    page.keyboard.press("Tab")
                    focused = page.evaluate("() => document.activeElement.id")
                    check(focused == wanted, f"Tab from the strip reached {focused!r}, not {wanted!r}")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "8-desk.png"))
                # Dragged by its grip, it goes where it is put and is remembered; a double-click
                # on the grip docks it on the chips row again.
                strip_before = page.locator("#read-steer").bounding_box()
                grip_box = page.locator("#read-steer-grip").bounding_box()
                check(strip_before is not None and grip_box is not None, "the strip or its grip is not drawn on a desk")
                assert strip_before is not None and grip_box is not None
                page.mouse.move(grip_box["x"] + grip_box["width"] / 2, grip_box["y"] + grip_box["height"] / 2)
                page.mouse.down()
                page.mouse.move(grip_box["x"] + grip_box["width"] / 2 - 300, grip_box["y"] + grip_box["height"] / 2 - 250, steps=6)
                page.mouse.up()
                strip_after = page.locator("#read-steer").bounding_box()
                assert strip_after is not None
                moved = (strip_after["x"] - strip_before["x"], strip_after["y"] - strip_before["y"])
                check(abs(moved[0] + 300) <= 2 and abs(moved[1] + 250) <= 2, f"the dragged strip moved {moved}")
                stored = page.evaluate("() => localStorage.getItem('vibe-talk.voice.read-steer-offset')")
                check(bool(stored), "the dragged strip's place is not remembered")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "8-desk-moved.png"))
                page.mouse.move(grip_box["x"] - 300 + grip_box["width"] / 2, grip_box["y"] - 250 + grip_box["height"] / 2)
                page.dblclick("#read-steer-grip")
                gap_docked = strip_gap(page)
                check(abs(gap_docked) <= 2, f"a double-click left the strip {gap_docked:.1f}px off the chips row")
                # Stop, in the bar: the read ends and reading mode is left, in one click.
                press(page, "#read-aloud-stop", False)
                check_mode_left(page, "the desk's bar")
                context.close()

            # 9. At 393x852: the strip stands on the bottom row (`scrubber-full-width`), and the bar's
            # Read holds and resumes the read where it was held (`#434`), the strip having no Pause (`#537`).
            with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                context, page = open_page(profile, 393, 852, True)
                press(page, f"{row} .body", True)
                wait_position(page, "1 of 7")
                check_phone_layout(page, "393x852", "playing")
                check_strip_order(page, "393x852")
                bar393 = check_bar_stop(page, "393x852")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "9-phone-393.png"))
                # `#2624` (was `#627`): by thumb, the big Next to the list, the small Next a
                # chunk on, the big Previous to the first chunk of the previous group (the
                # paragraph), never the current group's start.
                press(page, "#read-section-next", True)
                wait_position(page, "2 of 7")
                press(page, "#read-next", True)
                wait_position(page, "3 of 7")
                press(page, "#read-section-prev", True)
                wait_position(page, "1 of 7")
                press(page, "#read-next", True)
                wait_position(page, "2 of 7")
                press(page, "#read-aloud", True)
                wait_for(lambda: page.evaluate("() => readAloudOwner().readAloudContext.state") == "suspended", 2,
                         "the Read button's Pause did not stop the audio clock at 393x852")
                check(position(page) == "2 of 7", f"the pause moved the read to {position(page)}")
                check(page.text_content("#read-aloud-label") == "Resume", "the held read does not offer Resume")
                check_phone_layout(page, "393x852 held", "paused")
                # The status pill stacks over the strip rather than under its top edge (`#433`).
                page.evaluate("() => setStatus('held at the second block')")
                pill_gap = float(page.evaluate(
                    "() => { const p = document.getElementById('status-line').getBoundingClientRect();"
                    " const s = document.getElementById('read-steer').getBoundingClientRect();"
                    " return s.top - p.bottom; }"))
                check(pill_gap >= 4, f"the status pill stands {pill_gap:.1f}px into the strip at 393x852")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "9-phone-393-paused.png"))
                press(page, "#read-aloud", True)
                wait_resumed(page, "the Read button's Resume did not resume the read at 393x852")
                check(position(page) == "2 of 7", f"the resume moved the read to {position(page)}")
                # At the foot of the list the last message scrolls clear of the strip: the room
                # the composer keeps above itself grew by the strip's height (`#433`).
                page.evaluate("() => { const a = document.getElementById('scroll-area'); a.scrollTop = a.scrollHeight; }")
                settled(page)
                cover = float(page.evaluate(
                    f"() => {{ const last = document.querySelector('#discord-log > li[data-id=\"{SHORT}\"]').getBoundingClientRect();"
                    " const s = document.getElementById('read-steer').getBoundingClientRect();"
                    " return last.bottom - s.top; }"))
                check(cover <= 2, f"at the foot the strip covers {cover:.1f}px of the last message")
                # The bar's Stop: the read ends and reading mode is left, in one tap (`#442`).
                press(page, "#read-aloud-stop", True)
                check_mode_left(page, "393x852's bar")
                context.close()

            # 10. At 375x812, the narrow phone: the strip's targets still stand in one line, on the
            # bottom row (`scrubber-full-width`), the bar has Pause and Stop side by side, the keyboard-up
            # slim row keeps both (`#429`), and the bar's Stop leaves reading mode (`#442`).
            with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                context, page = open_page(profile, 375, 812, True)
                press(page, f"{row} .body", True)
                wait_position(page, "1 of 7")
                check_phone_layout(page, "375x812", "playing")
                check_strip_order(page, "375x812")
                # A long message's count is two digits a side; the line still holds it.
                wide = float(page.evaluate(
                    "() => { const c = document.getElementById('read-steer-count'); const was = c.textContent;"
                    " c.textContent = '12 of 12'; const f = (" + STRIP_LAYOUT + ")(); c.textContent = was;"
                    " return f.spread; }"))
                check(wide <= 2, f"a two-digit count wraps the strip at 375x812: its controls stray {wide:.1f}px")
                bar375 = check_bar_stop(page, "375x812")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "10-phone-375.png"))
                page.evaluate("() => { document.documentElement.dataset.keyboard = 'open'; }")
                slim = check_bar_stop(page, "375x812 with the keyboard up")
                check(page.is_hidden("#read-speed"), "the slim row kept Pace beside Pause and Stop")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "10-phone-375-keyboard-row.png"))
                page.evaluate("() => { delete document.documentElement.dataset.keyboard; }")
                press(page, "#read-aloud-stop", True)
                check_mode_left(page, "375x812's bar")
                check_phone_layout(page, "375x812 stopped", None)
                context.close()

            # 11. `#451`: on a desk, a one-block read started with s outside reading mode. It draws
            # no strip, so the bar is its only transport: Read pauses it and the Stop beside Read
            # ends it, with the mode never entered (aria-pressed, the mode's own say, stays off).
            with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                context, page = open_page(profile, 1280, 800, False)
                press(page, "#read-aloud", False)
                wait_for(lambda: page.text_content("#read-aloud-label") == "Read", 3,
                         "the premise: leaving the mode the walk opened in")
                check(page.get_attribute("#read-aloud", "aria-pressed") == "false",
                      "the premise: reading mode is on")
                check(page.is_hidden("#read-aloud-stop"), "the premise: a Stop stands before anything plays")
                short_row = f'#discord-log > li[data-id="{SHORT}"]'
                page.locator(short_row).hover()
                page.wait_for_selector(f"{short_row}[data-selected='true']", timeout=int(STATE_S * 1000))
                page.keyboard.press("s")
                wait_for(lambda: page.text_content("#read-aloud-label") == "Pause" and page.is_visible("#read-aloud-stop"),
                         5, "the read started with s has no Pause and Stop in the bar")
                check(position(page) == "", "the premise: a one-block read drew a strip")
                check(page.get_attribute("#read-aloud", "aria-pressed") == "false",
                      "the read started with s entered reading mode")
                press(page, "#read-aloud", False)
                wait_for(lambda: page.evaluate("() => readAloudOwner().readAloudContext.state") == "suspended", 2,
                         "Read did not hold the read started with s")
                check(page.text_content("#read-aloud-label") == "Resume",
                      "the held one-off read does not offer Resume")
                check(page.is_visible("#read-aloud-stop"), "the held one-off read lost the bar's Stop")
                if args.screenshots:
                    page.screenshot(path=str(args.screenshots / "11-desk-s-held.png"))
                press(page, "#read-aloud-stop", False)
                check_mode_left(page, "the desk's bar on a read started with s")
                check(page.get_attribute("#read-aloud", "aria-pressed") == "false",
                      "stopping the one-off read left reading mode on")
                context.close()

            # 12. `scrubber-full-width`, at the owner's phone sizes in both schemes: playing, held and
            # stopped, each measured and photographed. The list gets the second row's room: what it
            # loses to the strip it gains from the row, and nothing runs under the strip. Through Next
            # the layout never drops (`renderReadSteer` holds the strip through the jump).
            grown: list[str] = []
            for width, height in ((393, 852), (412, 915)):
                for scheme in ("dark", "light"):
                    where = f"{width}x{height} {scheme}"
                    with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
                        context, page = open_page(profile, width, height, True, scheme)
                        stopped_before = check_phone_layout(page, f"{where} before the read", None)
                        page.evaluate(
                            "() => { window.readStripStates = [];"
                            " new MutationObserver(() => window.readStripStates.push("
                            "document.documentElement.getAttribute('data-read-strip')))"
                            ".observe(document.documentElement, { attributes: true, attributeFilter: ['data-read-strip'] }); }")
                        press(page, f"{row} .body", True)
                        wait_position(page, "1 of 7")
                        settled(page)
                        playing = check_phone_layout(page, where, "playing")
                        assert playing["strip"] is not None
                        check(playing["areaHeight"] + playing["strip"]["height"]
                              >= stopped_before["areaHeight"] + stopped_before["barHeight"] - 2,
                              f"the second row's room did not go to the list at {where}: {stopped_before} then {playing}")
                        grown.append(f"{where}: list {stopped_before['areaHeight']:.0f}px under a"
                                     f" {stopped_before['barHeight']:.0f}px second row, {playing['areaHeight']:.0f}px"
                                     f" over a {playing['strip']['height']:.0f}px strip")
                        shot_name = f"12-{width}-{scheme}"
                        if args.screenshots:
                            page.screenshot(path=str(args.screenshots / f"{shot_name}-playing.png"))
                        press(page, "#read-next", True)
                        wait_position(page, "2 of 7")
                        press(page, "#read-aloud", True)
                        wait_for(lambda: page.evaluate("() => readAloudOwner().readAloudContext.state") == "suspended", 2,
                                 f"the Read button's Pause did not hold the read at {where}")
                        settled(page)
                        check_phone_layout(page, f"{where} held", "paused")
                        if args.screenshots:
                            page.screenshot(path=str(args.screenshots / f"{shot_name}-paused.png"))
                        press(page, "#read-aloud", True)
                        wait_resumed(page, f"the Read button's Resume did not resume the read at {where}")
                        check_phone_layout(page, f"{where} resumed", "playing")
                        press(page, "#read-aloud-stop", True)
                        check_mode_left(page, f"{where}'s bar")
                        settled(page)
                        check_phone_layout(page, f"{where} stopped", None)
                        if args.screenshots:
                            page.screenshot(path=str(args.screenshots / f"{shot_name}-stopped.png"))
                        states = page.evaluate("() => window.readStripStates")
                        check(isinstance(states, list) and None not in states[:-1] and states[-1] is None,
                              f"the layout dropped before the read stopped at {where}: {states}")
                        context.close()

        controls_text = (
            f" control with first audio {round(CONTROL_FIRST_AUDIO_SECONDS * 1000)} ms, worst {control_worst} ms;"
            f" {underruns} underrun(s) inside a block, judged under --benchmark;"
            f" a voice held up inside block 2 until the page ran dry ({held_s:.1f} s) left {len(stalled)} underrun(s)"
            f" there, not blamed;"
            f" a page holding block 2 back {LATE_PAGE_MS} ms with it in hand blamed"
            f" ({'its buffer made before the underrun' if 'audio it had' in blamed else 'a gap with no underrun'})."
            if args.benchmark else
            f" {underruns} gap(s) over {SLACK_MS} ms inside a block, printed and not judged;"
            " the gap controls and budgets are the opt-in --benchmark's and were not run.")
        print(f"{browser_version}: 7 blocks walked at 412x915, 393x852, 375x812 and on a desk. Block boundaries, voice"
              f" first audio {round(FIRST_AUDIO_SECONDS * 1000)} ms: at speaking pace {pace_boundaries} ms"
              f" (worst {worst}, the voice's waits {waits} ms); generating {AHEAD_PACE:g}x faster than it speaks, worst {ahead_worst} ms;"
              f"{controls_text}"
              f" On a phone the strip stands full width on the bottom row, playing, held and stopped at 393x852 and"
              f" 412x915 in both schemes ({'; '.join(grown)}); on a desk it stands on the chips row, {gap_desk:.1f}px"
              " off it. Strip order fat Previous and Next section, k of n, thin Previous and Next block (44px targets, at the"
              " right edge on a phone; section jumps walked on a desk and at 393), no"
              f" Pause or Stop, in one line at 393, 375 and on a desk; the bar's Pause and Stop {bar375['readWidth']:.0f}px and"
              f" {bar375['stopWidth']:.0f}px wide at 375 ({slim['readWidth']:.0f}/{slim['stopWidth']:.0f}px in the"
              f" keyboard-up row), {bar393['readWidth']:.0f}/{bar393['stopWidth']:.0f}px at 393,"
              f" {bar_desk['readWidth']:.0f}/{bar_desk['stopWidth']:.0f}px on a desk; dragged 300,250px and docked"
              " again on a desk; a one-block read started"
              " with s paused and stopped from a desk's bar. The first block's three sentences were lit in turn; highlight,"
              " k of n, tap-to-jump, the timeline, Previous/Next, the media keys and Pause/Resume by the"
              " Read button and the media keys all move or hold the one read.")
        return 0
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == "__main__":
    raise SystemExit(main())
