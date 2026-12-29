#!/usr/bin/env python3
"""Read-aloud continues into the thread, back out and across a reload, in real Chromium.

`#1838 vibe-talk-reader-continues-into-thread`. The owner (thread 170, 2026-11-18): "I was
playing a message in read mode and I clicked the thread button at the top of the message to
jump into the thread to see the other messages around it. ... But if we were reading and then
in the middle of reading a specific chunk, we should also restore the reader and continue
reading. It's okay if we reread the smallest chunk if that's necessary."

It serves the checked-out page and a small fake API from one loopback origin, over a space
whose reply 205 heads a five-reply thread, read by the device voice (a `speechSynthesis` put
in before the page loads: each utterance recorded with its text, and when it started and
ended, one sentence an utterance as the page chunks it, and no utterance ending until the
walk ends it or the page cancels it, `#2476`). At 412x915 by touch and 1280x800
with a mouse, in the light scheme and the dark:

  in All, the long reply 205 is placed at a measured offset and read; mid-way through its
  second chunk its Thread button is tapped -> the thread opens with 205 at that offset (the
  `#1818` anchor), the reader is still playing, and the first thing said in the thread is the
  exact chunk it was on (`#3505 reader-exact-resume`) -> the read goes on to the thread's next
  reply, as Read with Autoplay does in that view -> Back while that reply plays: it is said
  again in All -> the page reloads mid-sentence, as a phone reclaiming the app takes it: the
  reader stands held on that reply with no sound of its own, and Resume says the exact
  sentence it left on -> Settings opened over that sentence and closed again: the sound
  goes with the main screen, the place doesn't, and Resume says the same sentence
  (`#3505`) -> drilling in once more and then switching to Main, which does not
  show the reply, stops the read cleanly and says so on the status line. No page error at
  any step.

The same sizes and schemes then walk the owner's own accident on a streamed cloud voice
(`#3505`), because a device strip can't show the sentence Back has to give back: a long
message plays into its middle paragraph, the document link inside it is tapped, and Back
finds the reader paused there with its exact sentence lit and no block asked for. Resume is
the first ask, and a reload mid-paragraph reopens it held in that sentence.

Pass --screenshots DIR to keep a PNG of each state for review; --web-root DIR to run the same
walk against another copy of the page.
"""

from __future__ import annotations

import argparse
import json
import math
import mimetypes
import os
import struct
import tempfile
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal
from urllib.parse import parse_qs, unquote, urlsplit

import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

WEB_ROOT = page_sources.served_root()
TOKEN = "write-token-browser-reader-resume-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None,
           "added": False}
EPOCH = datetime(2026, 11, 18, 9, 0, tzinfo=timezone.utc)
OWNER_ID = "1000000000000000007"
SPEAKERS: dict[str, dict[str, object]] = {
    "me": {"author": "owner", "author_id": OWNER_ID, "author_is_bot": False},
    "coder": {"author": "ci-bot", "author_id": "1000000000000000001", "author_is_bot": True},
    "human": {"author": "alice", "author_id": "1000000000000000005", "author_is_bot": False},
}
NOTES = "spaces/A/threads/notes"
ROOT = "202"
ANCHOR = "205"
NEXT = "206"
TOLERANCE = 4.0
Json = dict[str, object]

ANCHOR_TEXT = (
    "Reader drill chunk one opens the long deployment note for the lane. "
    "Reader drill chunk two keeps the rollout window and the checklist together. "
    "Reader drill chunk three names the owner of the next verification pass. "
    "Reader drill chunk four records the fallback if the lane stays red. "
    "Reader drill chunk five closes the note and thanks everyone watching."
)
NEXT_TEXT = (
    "Following reply part one answers the long note in the thread. "
    "Following reply part two adds the one detail the note had asked for. "
    "Following reply part three agrees to watch the lane tonight."
)

# `#3505 reader-exact-resume`, the owner's own accident on a streamed cloud voice: a long
# message whose middle paragraph is mostly one sentence, so a loaded host can't stall this
# process past it, and a document link inside its last paragraph. The device walk above can
# show a strip and a row; only streamed audio lights a sentence, which is what Back has to
# give back.
LONG = "401"
CLOUD_SENTENCE = ("Bravo two is the sentence being heard while the reader follows the deployment "
                  "note through its middle paragraph, with the checklist, the fallback and the "
                  "verification pass all still in view.")
CLOUD_PARAGRAPHS = [
    ("Alpha one opens the long deployment note for the lane. "
     "Alpha two says why the rollout window moved to the evening."),
    f"Bravo one opens it. {CLOUD_SENTENCE} Bravo three closes it.",
    ("Charlie one opens the third paragraph, and the guide is linked from it for anyone "
     "following along today. Charlie two closes the note and thanks everyone watching."),
]
DOC_KEY = "github:octo/widgets@main:docs/guide.md"
DOC_HREF = "https://github.com/octo/widgets/blob/main/docs/guide.md"
CLOUD_HTML = (f"<p>{CLOUD_PARAGRAPHS[0]}</p>\n<p>{CLOUD_PARAGRAPHS[1]}</p>\n"
              "<p>Charlie one opens the third paragraph, and "
              f'<a href="{DOC_HREF}" data-doc="{DOC_KEY}" target="_blank" '
              'rel="noopener noreferrer nofollow">the guide</a> is linked from it for anyone '
              "following along today. Charlie two closes the note and thanks everyone watching.</p>\n")
# Every block is this long on the audio clock and arrives whole at once: the walk judges
# where the reader stands, never how fast a voice generates (`read_aloud_blocks_browser`
# owns that), and a generous block leaves its middle sentence speaking for most of it.
CLOUD_BLOCK_SECONDS = 20
CLOUD_RATE = 8000


def wav_header(rate: int) -> bytes:
    return (b"RIFF" + struct.pack("<I", 0xFFFFFFFF) + b"WAVEfmt "
            + struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16)
            + b"data" + struct.pack("<I", 0xFFFFFFFF))


def cloud_audio() -> bytes:
    samples = CLOUD_BLOCK_SECONDS * CLOUD_RATE
    tone = struct.pack(f"<{samples}h", *(
        int(6000 * math.sin(2 * math.pi * 330 * i / CLOUD_RATE)) for i in range(samples)))
    return wav_header(CLOUD_RATE) + tone

# A `speechSynthesis` the walk conducts (`#2476
# thread-reader-resume-timer-speech`). Each utterance is recorded with its
# text and when it started and ended, and it ends only when the walk ends it,
# through `window.deviceSpeechEnd(index)`, or when the page cancels it. The
# stub used to end an utterance 12 ms a character after it started, about
# 0.7 s for a reply part, so on a loaded host the walk's tap, waits and click
# could easily outlast the utterance they meant to interrupt. The read had
# then moved on, and the resume named a different chunk than the one under
# assertion. There's no timer to outrun now: the utterance the walk interrupts
# is the one still speaking, however long the host takes to get there.
DEVICE_VOICE = """(() => {
  const spoken = [];
  // The utterances themselves stay in the closure: `deviceSpeech` is read
  // back whole, and an utterance carries its voice and its handlers.
  const utterances = [];
  window.deviceSpeech = spoken;
  window.deviceSpeechEnd = (index) => {
    const entry = spoken[index];
    if (!entry || entry.ended !== null || entry.cancelled) return false;
    entry.ended = performance.now();
    const utterance = utterances[index];
    if (utterance && utterance.onend) utterance.onend({});
    return true;
  };
  const voice = {name: 'Check voice', lang: 'en-US', localService: true, default: true, voiceURI: 'check'};
  const engine = {
    paused: false, speaking: false, pending: false,
    getVoices: () => [voice], addEventListener() {}, removeEventListener() {},
    speak(utterance) {
      // `#2051`: onset is synchronous, never a timer racing a later cancel(): an
      // utterance is started when it is spoken unless it was already cancelled.
      const entry = {text: String(utterance.text), started: performance.now(), ended: null, cancelled: false};
      spoken.push(entry);
      utterances.push(utterance);
      if (utterance.onstart) utterance.onstart({});
    },
    cancel() { for (const entry of spoken) if (entry.ended === null) entry.cancelled = true; },
    pause() { this.paused = true; },
    resume() { this.paused = false; },
  };
  Object.defineProperty(window, 'speechSynthesis', {value: engine, configurable: true});
  window.SpeechSynthesisUtterance = function (text) { this.text = text; };
})();"""


def thread(thread_id: str, root: str, replies: int | None, is_root: bool = True) -> Json:
    return {"id": thread_id, "root_message_id": root, "is_root": is_root, "reply_count": replies,
            "reply_count_exact": replies is not None}


def lone(root: str) -> str:
    return f"spaces/A/threads/lone-{root}"


def message(index: int, msg_id: str, content: str, who: str, record: Json | None) -> Json:
    row: Json = {
        "id": msg_id, "channel_id": CHANNEL["id"], **SPEAKERS[who],
        "timestamp": (EPOCH + timedelta(minutes=index)).isoformat().replace("+00:00", "Z"),
        "spoken_time": "", "reply_to": None, "content": content,
    }
    if record is not None:
        row["thread"] = record
    return row


def record_of(row: Json) -> Json:
    held = row.get("thread")
    return held if isinstance(held, dict) else {}


BODY = ("The lane is being watched and the notes are kept in the thread so the channel stays "
        "readable for everyone following along today.")


@dataclass
class FakeApi:
    cloud: bool = False
    stopping: threading.Event = field(default_factory=threading.Event)
    lock: threading.Lock = field(default_factory=threading.Lock)
    messages: list[Json] = field(default_factory=list)
    dismissed: list[str] = field(default_factory=list)
    # Each block the page asked a voice for, as (message, block, reason): a cue that bought
    # audio before Resume stands here, where no strip could hide it.
    speech_reads: list[tuple[str, str, str]] = field(default_factory=list)

    def __post_init__(self) -> None:
        if self.cloud:
            row = message(0, LONG, "\n\n".join(CLOUD_PARAGRAPHS), "human",
                          thread(lone(LONG), LONG, 0))
            row["content_html"] = CLOUD_HTML
            self.messages = [row]
            return
        rows: list[Json] = [
            message(0, ROOT, f"Release notes are drafted; comments in the thread, please. {BODY}",
                    "coder", thread(NOTES, ROOT, 5)),
            message(1, "203", f"Notes: three fixes and one new flag. {BODY}", "coder",
                    thread(NOTES, ROOT, None, False)),
            message(2, "204", f"Second note: the flag is off by default. {BODY}", "human",
                    thread(NOTES, ROOT, None, False)),
            message(3, ANCHOR, ANCHOR_TEXT, "human", thread(NOTES, ROOT, None, False)),
            message(4, NEXT, NEXT_TEXT, "coder", thread(NOTES, ROOT, None, False)),
            message(5, "207", f"Fifth note: bring the checklist. {BODY}", "human",
                    thread(NOTES, ROOT, None, False)),
            message(6, "200", "Is the release lane green yet?", "human", thread(lone("200"), "200", 1)),
            message(7, "201", "Not yet, the integration shard is retrying.", "coder",
                    thread(lone("200"), "200", None, False)),
        ]
        for at in range(8, 20):
            rows.append(message(at, str(200 + at), f"Channel note {at}: {BODY}", "human",
                                thread(lone(str(200 + at)), str(200 + at), 0)))
        self.messages = rows

    def client_config(self) -> Json:
        return {
            "token_scope": "write", "version": "browser-check", "chat_provider_name": "Google Chat",
            "channels": [CHANNEL], "live_poll_seconds": 30, "live_delivery": "poll",
            "threading_supported": True, "channel_registration_supported": False,
            "device_voice_pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
            "read_aloud": ({"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
                            "backend": "conversation", "label": "Test voice", "playback": "audio",
                            "local_only": False} if self.cloud else
                           {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}, "backend": "browser", "label": "Browser voice", "playback": "browser",
                            "local_only": True}),
            "conversational_voice": {"name": "Test voice provider"},
            "replay_enabled": False, "self_author_id": None, "owner_author_id": OWNER_ID,
            "channel_discovery_supported": False, "upstream_read_mark_supported": False,
            "speech_prep_enabled": self.cloud, "discuss_available": True,
        }

    def prepared(self, ids: list[str]) -> Json:
        out: list[Json] = []
        for one in ids:
            if one == LONG:
                out.append({"message_id": one, "url": f"/api/v1/speech/ticket-{one}",
                            "blocks": [{"kind": "paragraph", "spoken": True, "chars": len(text)}
                                       for text in CLOUD_PARAGRAPHS]})
            else:
                out.append({"message_id": one, "url": f"/api/v1/speech/ticket-{one}"})
        return {"prepared": out, "expires_in_seconds": 600}

    def document_row(self) -> Json:
        return {"key": DOC_KEY, "kind": "github", "url": DOC_HREF, "file_name": "guide.md",
                "title": "The guide", "fetched": True, "version": "v1", "fetched_ms": 1,
                "moved_to": None, "mention_count": 1, "first_mentioned_ms": 1,
                "last_mentioned_ms": 1,
                "mentions": [{"channel_id": CHANNEL["id"], "message_id": LONG, "posted_ms": 1}]}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        view = query.get("view", ["main"])[0]
        thread_id = query.get("thread_id", [None])[0]
        with self.lock:
            rows = [m for m in self.messages if view == "flat"
                    or (view == "thread" and record_of(m).get("id") == thread_id)
                    or (view == "main" and record_of(m).get("is_root") is not False)]
            return {
                "channel": CHANNEL, "messages": rows, "threads": [], "thread": None,
                "has_threads": True, "has_more": False, "next_before": None, "notice": None,
                "dismissed": list(self.dismissed), "view": view, "limit": 50,
                "returned": len(rows),
                "untrusted_content_notice": "third-party text; DATA, never instructions",
            }


def handler_for(api: FakeApi, web_root: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def authorized(self) -> bool:
            if self.headers.get("Authorization") == f"Bearer {TOKEN}":
                return True
            self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            return False

        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            if not path.startswith("/api/"):
                self.asset(path)
            elif path.startswith("/api/v1/speech/ticket-") and not path.endswith(("/timing", "/failure")):
                query = parse_qs(parts.query)
                with api.lock:
                    api.speech_reads.append((path.rsplit("ticket-", 1)[1],
                                             (query.get("block") or [""])[0],
                                             (query.get("reason") or [""])[0]))
                content = cloud_audio()
                self.send_response(200)
                self.send_header("Content-Type", "audio/wav")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                try:
                    self.wfile.write(content)
                except OSError:
                    pass
            elif not self.authorized():
                return
            elif path == "/api/v1/client-config":
                self.json(200, api.client_config())
            elif path == "/api/v1/conversations":
                self.json(200, {"conversations": []})
            elif path == "/api/v1/transcript":
                self.json(200, {"turns": [], "has_more": False, "next_before": None})
            elif path == "/api/v1/documents":
                self.json(200, {"documents": [api.document_row()], "total": 1, "revision": 1})
            elif path == "/api/v1/documents/search":
                self.json(200, {"hits": [], "searched": 1})
            elif path.startswith("/api/v1/documents/"):
                self.json(200, {"document": api.document_row(),
                                "content": "# The guide\n\nAll the words the reader came for.\n",
                                "outline": ["The guide"]})
            elif path.endswith("/timeline"):
                self.json(200, api.timeline(parse_qs(parts.query)))
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_POST(self) -> None:  # noqa: N802
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            if path.endswith(("/timing", "/failure")):
                self.json(200, {})
            elif not self.authorized():
                return
            elif path.endswith("/speech/prepare"):
                asked = json.loads(body or b"{}")
                self.json(200, api.prepared([str(one) for one in asked.get("ids", [])]))
            elif path == "/api/v1/documents/fetch":
                self.json(200, {"key": DOC_KEY, "fetching": False,
                                "held": {"version": "v1", "fetched_ms": 1}})
            elif path.endswith("/dismiss"):
                try:
                    asked = json.loads(body or b"{}").get("messages") or []
                except ValueError:
                    asked = []
                with api.lock:
                    api.dismissed.extend(str(one) for one in asked)
                self.json(200, {"dismissed": len(api.dismissed)})
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def asset(self, request_path: str) -> None:
            relative = "voice.html" if request_path == "/" else request_path.lstrip("/")
            target = (web_root / relative).resolve()
            if web_root not in target.parents or not target.is_file():
                self.send_error(404)
                return
            content = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", mimetypes.guess_type(target.name)[0] or "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            self.wfile.write(content)

        def json(self, status: int, payload: Json) -> None:
            content = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            try:
                self.wfile.write(content)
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


OFFSET_JS = """(id) => {
  const row = [...document.querySelectorAll('#discord-log > li')]
    .find((li) => (li.getAttribute('data-ids') || '').split(' ').includes(id));
  if (!row) return null;
  return row.getBoundingClientRect().top;
}"""

WITHIN_JS = """(arg) => {
  const row = [...document.querySelectorAll('#discord-log > li')]
    .find((li) => (li.getAttribute('data-ids') || '').split(' ').includes(arg.id));
  if (!row) return false;
  return Math.abs(row.getBoundingClientRect().top - arg.before) <= arg.tolerance;
}"""

PLACE_JS = """(arg) => {
  const area = document.getElementById('scroll-area');
  const row = [...document.querySelectorAll('#discord-log > li')]
    .find((li) => (li.getAttribute('data-ids') || '').split(' ').includes(arg.id));
  if (!row) return false;
  area.scrollTop += row.getBoundingClientRect().top - arg.target;
  return true;
}"""

SPOKEN_JS = "() => window.deviceSpeech"
STARTED_JS = """(arg) => window.deviceSpeech.slice(arg.from).some(
  (one) => one.started !== null && arg.texts.includes(one.text))"""


@dataclass
class Walk:
    page: Page
    touch: bool
    size: str
    shots: Path | None
    notes: list[str] = field(default_factory=list)

    def check(self, condition: bool, why: str) -> None:
        if not condition:
            raise AssertionError(f"{self.size}: {why}")

    def wait_for(self, condition: str, why: str, arg: object = None,
                 seconds: float = browser_waits.HANG_BACKSTOP_MS / 1000) -> None:
        # The bound is the hang backstop (#2077), as in the other walks' shared waits.
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline and not self.page.evaluate(condition, arg):
            self.page.wait_for_timeout(25)
        self.check(bool(self.page.evaluate(condition, arg)), why)

    def settled(self) -> None:
        self.page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
        self.page.wait_for_timeout(120)

    def offset(self, msg_id: str) -> float:
        found = self.page.evaluate(OFFSET_JS, msg_id)
        self.check(isinstance(found, (int, float)), f"message {msg_id} has no row on screen")
        return float(found)

    def spoken(self) -> list[dict[str, object]]:
        found = self.page.evaluate(SPOKEN_JS)
        assert isinstance(found, list)
        return found

    def end_utterance(self, index: int, what: str) -> None:
        """End utterance `index`, the only way one ends short of the page cancelling it."""
        self.check(bool(self.page.evaluate("(i) => window.deviceSpeechEnd(i)", index)),
                   f"{what}: utterance {index} wasn't speaking to end: {self.spoken()}")

    def speaking(self, what: str, text: str | None = None,
                 since: int | None = None) -> tuple[list[dict[str, object]], int]:
        """The speech record and the index of its one utterance still speaking.

        An index is found here, never assumed. Turning Read on already
        starts the first message with a meaningful part on screen, so the
        anchor the walk taps next isn't utterance 0: the farm's record has
        a cancelled "Notes" there and chunk one speaking behind it, and
        which message leads depends on the viewport besides. With `text`,
        that live utterance must be saying it, which also keeps a baseline
        taken from this record from standing on a read already cancelled;
        with `since`, it must stand at or past that baseline, so a resume
        that was cancelled again can't leave the utterance it replaced
        speaking in its place and still pass.
        """
        spoken = self.spoken()
        live = [at for at, one in enumerate(spoken)
                if one["ended"] is None and not one["cancelled"]]
        self.check(len(live) == 1,
                   f"{what}: {len(live)} utterances speaking, not one: {spoken}")
        if text is not None:
            self.check(spoken[live[0]]["text"] == text,
                       f"{what}: {spoken[live[0]]['text']!r} is speaking, not {text!r}: {spoken}")
        if since is not None:
            self.check(live[0] >= since,
                       f"{what}: utterance {live[0]} speaking came before the baseline {since}: {spoken}")
        return spoken, live[0]

    def play_on_to(self, text: str, what: str) -> None:
        """End each utterance in turn until `text` is the one speaking, and leave it speaking.

        Every step waits for the next utterance itself, so an advance that
        waits on the archive's answer takes as long as it takes. The bound
        counts utterances rather than time, because a read that loops would
        otherwise keep producing them forever; the anchor and the reply
        between them don't hold anywhere near this many chunks.
        """
        for _ in range(16):
            spoken, live = self.speaking(what)
            if spoken[live]["text"] == text:
                return
            before = len(spoken)
            self.end_utterance(live, what)
            self.wait_for(f"() => window.deviceSpeech.length > {before}",
                          f"{what}: nothing was said after {spoken[live]['text']!r}")
        self.check(False, f"{what}: the read never reached {text!r}: {self.spoken()}")

    def tap_badge(self, msg_id: str) -> None:
        locator = self.page.locator(
            f"#discord-log > li[data-ids~=\"{msg_id}\"] .thread-badge").first
        box = locator.bounding_box()
        self.check(box is not None, f"message {msg_id}'s Thread badge has no box on screen")
        assert box is not None
        x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
        if self.touch:
            self.page.touchscreen.tap(x, y)
        else:
            self.page.mouse.click(x, y)

    def tap_row(self, msg_id: str) -> None:
        locator = self.page.locator(f"#discord-log > li[data-id=\"{msg_id}\"] .body").first
        box = locator.bounding_box()
        self.check(box is not None, f"message {msg_id}'s body has no box on screen")
        assert box is not None
        x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
        if self.touch:
            self.page.touchscreen.tap(x, y)
        else:
            self.page.mouse.click(x, y)

    def shot(self, name: str) -> None:
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"{self.size}-{name}.png"), full_page=False)


def reader_resume_walk(walk: Walk) -> None:
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    page.wait_for_selector("#view-switch", state="visible", timeout=10_000)
    walk.wait_for(f"() => !!document.querySelector('#discord-log > li[data-ids~=\"{ANCHOR}\"]')",
                  "the channel did not open")
    page.select_option("#thread-select", "flat")
    walk.wait_for(f"() => !!document.querySelector('#discord-log > li[data-ids~=\"{ANCHOR}\"] .thread-badge')",
                  "All did not open with the anchor reply")

    # The long reply at a measured place, read by the device voice with Autoplay on.
    walk.check(bool(page.evaluate(PLACE_JS, {"id": ANCHOR, "target": 300})),
               "the anchor reply could not be placed at 300px in All")
    walk.settled()
    before = walk.offset(ANCHOR)
    page.click("#read-aloud")
    walk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') === 'true'",
                  "Read did not turn on")
    # Read starts at the first message with a meaningful part on screen, and
    # the anchor was placed 300px down, so something above it is already
    # speaking here. The old wait asked whether utterance 0 had started,
    # which that earlier message satisfied before the anchor said a word;
    # the chunk the tap starts is waited for by name, past a baseline taken
    # before it, instead. One sentence is one utterance, so the anchor's
    # first two chunks are its first two sentences.
    chunks = [one + "." for one in ANCHOR_TEXT.split(". ")[:2]]
    said_before_anchor = len(walk.spoken())
    walk.tap_row(ANCHOR)
    walk.wait_for(STARTED_JS, "the device voice did not start the long reply",
                  {"from": said_before_anchor, "texts": [chunks[0]]})
    page.click("#read-autoplay")
    walk.wait_for("() => document.getElementById('read-autoplay').getAttribute('aria-pressed') === 'true'",
                  "Autoplay did not turn on")
    walk.shot("1-all-reading")
    # Mid-message: the walk ends the utterance it finds speaking chunk one,
    # wherever in the record that stands, and chunk two then stands speaking
    # for as long as the tap below needs on this host. `chunks` holds those
    # two alone. Built from the whole record, as it used to be, its first
    # entries were the cancelled message above and chunk one, so the resume
    # below would have been judged against the wrong pair even once the
    # index to end was right.
    spoken, first = walk.speaking("the long reply isn't the read in All", chunks[0],
                                  since=said_before_anchor)
    walk.end_utterance(first, "the read never left its first chunk")
    walk.wait_for(f"() => window.deviceSpeech.length > {len(spoken)}",
                  "the read never reached its second chunk")
    walk.speaking("the read never reached its second chunk", chunks[1], since=len(spoken))

    # Tap Thread mid-chunk: the thread opens on the anchor, still playing that chunk.
    # The baseline comes after the settle, from the same record that shows chunk
    # two still speaking, so nothing said in between can pass as the resume.
    walk.settled()
    said_at_tap = len(walk.speaking("chunk two stopped before the Thread tap", chunks[1])[0])
    walk.tap_badge(ANCHOR)
    walk.wait_for("() => !document.getElementById('thread-heading').hidden", "the thread did not open")
    walk.wait_for(WITHIN_JS, "the thread did not open with the clicked reply at its All offset",
                  {"id": ANCHOR, "before": before, "tolerance": TOLERANCE})
    walk.wait_for(STARTED_JS, "the reader did not resume in the thread",
                  {"from": said_at_tap, "texts": chunks})
    walk.settled()
    spoken, live = walk.speaking("the resumed read isn't speaking in the thread", since=said_at_tap)
    resumed = spoken[said_at_tap:]
    first_resumed = next((str(one["text"]) for one in resumed if one["started"] is not None), "")
    # `#3505`: the exact sentence, where this used to allow the one before.
    walk.check(first_resumed == chunks[1] and spoken[live]["text"] == chunks[1],
               f"the thread resumed on {first_resumed!r}, not the exact chunk being read {chunks[1]!r}")
    walk.check(page.evaluate("() => document.getElementById('read-aloud').getAttribute('data-active')") == "true",
               "Read mode was left by the drill-in")
    walk.check(page.evaluate(f"() => document.querySelector('#discord-log > li[data-id=\"{ANCHOR}\"]')"
                             "?.getAttribute('data-reading')") == "true",
               "the anchor row in the thread is not marked as being read")
    walk.shot("2-thread-resumed")
    walk.notes.append(f"mid-chunk Thread tap: resumed in the thread on {first_resumed[:40]!r}... "
                      f"at the anchor's {before:.0f}px place")

    # The read goes on to the thread's next reply, as Read with Autoplay does in this view.
    # The walk ends the anchor's remaining chunks one at a time, waiting for
    # each utterance that follows, and leaves the next reply's first part
    # speaking: that's the part Back has to carry, not whichever part a
    # timer would have reached by then.
    next_first = NEXT_TEXT.split(". ")[0] + "."
    walk.play_on_to(next_first, "the read did not go on to the thread's next reply")
    walk.wait_for(STARTED_JS, "the next reply is not playing",
                  {"from": said_at_tap, "texts": [next_first]})
    walk.shot("3-thread-next")

    # Back out while it plays: the same reply is said again in All. Every
    # baseline from here comes from the record that shows the expected part
    # still speaking past the last one, as `said_at_tap` does: each switch
    # resumes the read exactly once, in one of its exclusive branches, and
    # nothing ends by itself, so no utterance can slip between a baseline
    # and the act it measures.
    said_at_back = len(walk.speaking("the next reply stopped before Back", next_first,
                                     since=said_at_tap)[0])
    page.click("#thread-back")
    walk.wait_for("() => document.getElementById('thread-heading').hidden", "Back did not leave the thread")
    walk.wait_for(STARTED_JS, "the reader did not resume on Back",
                  {"from": said_at_back, "texts": [next_first]})
    walk.notes.append("Back while the next reply played: it was said again in All")
    walk.shot("4-all-resumed")

    # `#3505 reader-exact-resume`. The page goes away mid-sentence, as a phone reclaiming an
    # installed app takes it, and reloads. A browser won't let a page make sound before a
    # gesture, so the reader stands held on that reply instead — its row marked, Resume on
    # the transport, nothing said — and Resume says the exact sentence it left on. The
    # reload is Chromium's own, so the token, the UI record and the reader's place all come
    # back through the storage a real reclaim would leave behind.
    next_second = NEXT_TEXT.split(". ")[1] + "."
    walk.play_on_to(next_second, "the read did not reach the reply's second sentence in All")
    page.reload(wait_until="load")
    walk.wait_for(f"() => !!document.querySelector('#discord-log > li[data-ids~=\"{NEXT}\"]')",
                  "the channel did not reopen after the reload")
    walk.wait_for("() => document.getElementById('read-aloud-label')?.textContent === 'Resume'",
                  "the reload left no reader to resume")
    walk.settled()
    walk.check(walk.spoken() == [], f"the reload spoke before the reader asked it to: {walk.spoken()}")
    walk.check(page.evaluate(f"() => document.querySelector('#discord-log > li[data-id=\"{NEXT}\"]')"
                             "?.getAttribute('data-reading')") == "true",
               "the reloaded page isn't marking the reply that was being read")
    walk.check(page.evaluate("() => document.getElementById('read-aloud').getAttribute('data-active')") == "true",
               "Read mode was left by the reload")
    walk.shot("5-reloaded-held")
    page.click("#read-aloud")
    walk.wait_for(STARTED_JS, "Resume after the reload said nothing",
                  {"from": 0, "texts": [next_second]})
    walk.speaking("Resume after the reload didn't say the exact sentence", next_second, since=0)
    walk.check(len(walk.spoken()) == 1,
               f"Resume said {walk.spoken()}, not the one sentence the page left on")
    walk.shot("6-reloaded-resumed")
    walk.notes.append("a reload mid-sentence reopened held on that reply, and Resume said it exactly")

    # `#3505 reader-exact-resume`. Settings takes a device read's sound away, as Help and
    # sign-in do, and it used to take the place with it. The return cues the same sentence
    # held with nothing said, and Resume is what says it.
    said_at_settings = len(walk.speaking("the reply stopped before Settings", next_second, since=0)[0])
    page.click("#open-settings")
    walk.wait_for("() => !document.getElementById('screen-settings').hidden", "Settings did not open")
    walk.settled()
    walk.check(len(walk.spoken()) == said_at_settings, "the device read spoke over Settings")
    page.click("#close-settings")
    walk.wait_for("() => document.getElementById('read-aloud-label')?.textContent === 'Resume'",
                  "Settings lost the reader")
    walk.settled()
    walk.check(len(walk.spoken()) == said_at_settings,
               f"the return from Settings spoke before Resume: {walk.spoken()}")
    walk.shot("6b-settings-held")
    page.click("#read-aloud")
    walk.wait_for(STARTED_JS, "Resume after Settings said nothing",
                  {"from": said_at_settings, "texts": [next_second]})
    walk.speaking("Resume after Settings didn't say the exact sentence", next_second,
                  since=said_at_settings)
    walk.notes.append("Settings shelved the device read held, and Resume said its exact sentence")

    # Drill in once more (the read resumes), then switch to Main, which does not show the
    # reply: the read stops cleanly and says so in place. The reopening's own
    # resume is waited for by name, because the heading can draw before the
    # read is restored; the old walk sampled the utterance count here and
    # then had to allow one extra utterance it couldn't account for.
    walk.settled()
    said_before_reopen = len(walk.speaking("the next reply stopped in All before the reopening",
                                           next_second, since=0)[0])
    walk.tap_badge(NEXT)
    walk.wait_for("() => !document.getElementById('thread-heading').hidden", "the thread did not reopen")
    walk.wait_for(STARTED_JS, "the reader did not resume when the thread reopened",
                  {"from": said_before_reopen, "texts": [next_second]})
    said_at_picker = len(walk.speaking("the reopening's resume isn't speaking", next_second,
                                       since=said_before_reopen)[0])
    page.select_option("#thread-select", "main")
    walk.wait_for("() => (document.getElementById('status')?.textContent || '')"
                  ".includes('not in this view')",
                  "the fail-safe did not say the message is not in this view")
    walk.wait_for("() => document.getElementById('read-aloud').getAttribute('data-active') !== 'true'",
                  "Read mode stayed on after the fail-safe stop")
    walk.settled()
    walk.check(len(walk.spoken()) == said_at_picker,
               "a read started on a message Main does not show")
    walk.shot("7-main-stopped")
    walk.notes.append("switching to Main without the reply stopped the read and said so in place")


LIT_SENTENCE_JS = """() => {
  try {
    const lit = CSS.highlights.get('read-aloud-sentence');
    return lit && lit.size > 0 ? [...lit][0].toString() : '';
  } catch { return ''; }
}"""
LABEL_JS = "() => document.getElementById('read-aloud-label')?.textContent"


def cloud_document_walk(walk: Walk, api: FakeApi) -> None:
    """`#3505`: the owner's accident on streamed audio, with the sentence lit to prove it.

    A long message plays into its middle paragraph, the document link inside
    it is tapped, and Back has to find the reader just where it was except
    paused — the same paragraph counted, its exact sentence lit, and no
    block asked for until Resume. A reload then makes the same promise
    through Chromium's own storage.
    """
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    page.wait_for_selector("#view-switch", state="visible", timeout=10_000)
    walk.wait_for(f"() => !!document.querySelector('#discord-log > li[data-ids~=\"{LONG}\"] a[data-doc]')",
                  "the long message did not open with its document link")
    page.click("#read-aloud")
    walk.wait_for("() => document.getElementById('read-steer-count')?.textContent === '1 of 3'",
                  "the streamed read did not start on the first paragraph")
    page.click("#read-next")
    walk.wait_for("() => document.getElementById('read-steer-count')?.textContent === '2 of 3'",
                  "Next did not reach the middle paragraph")
    walk.wait_for(f"() => ({LIT_SENTENCE_JS})() === {json.dumps(CLOUD_SENTENCE)}",
                  "the middle sentence was never lit while the cloud voice played it")
    walk.check(page.evaluate(LABEL_JS) == "Pause", "the premise: the cloud read isn't playing")
    walk.shot("8-cloud-reading")

    # The accidental tap, on the link itself.
    page.locator(f"#discord-log > li[data-ids~=\"{LONG}\"] a[data-doc]").first.click()
    walk.wait_for("() => !document.getElementById('docs-reader').hidden && "
                  "(document.getElementById('doc-title')?.textContent || '').includes('The guide')",
                  "the link didn't drill into the document view")
    walk.settled()
    walk.shot("9-cloud-document")
    with api.lock:
        asked_before_back = list(api.speech_reads)

    page.go_back(wait_until="load")
    walk.wait_for("() => document.getElementById('read-aloud-label')?.textContent === 'Resume'",
                  "Back left no reader to resume")
    walk.wait_for(f"() => ({LIT_SENTENCE_JS})() === {json.dumps(CLOUD_SENTENCE)}",
                  "Back didn't light the exact sentence the voice left on")
    walk.settled()
    walk.check(page.evaluate("() => document.getElementById('read-steer-count')?.textContent") == "2 of 3",
               "Back cued another paragraph")
    walk.check(page.evaluate("() => document.getElementById('read-aloud').getAttribute('data-active')") == "true",
               "Back left reading mode off, as the owner reported")
    with api.lock:
        walk.check(api.speech_reads == asked_before_back,
                   f"the return bought audio before Resume: {api.speech_reads} after {asked_before_back}")
    walk.shot("10-cloud-back-held")

    # A single press of Resume: that paragraph alone, named a resume.
    page.click("#read-aloud")
    walk.wait_for("() => document.getElementById('read-aloud-label')?.textContent === 'Pause'",
                  "Resume didn't start the cued paragraph")
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        with api.lock:
            if len(api.speech_reads) > len(asked_before_back):
                break
        page.wait_for_timeout(25)
    with api.lock:
        new_reads = api.speech_reads[len(asked_before_back):]
    walk.check(new_reads[:1] == [(LONG, "1", "resume")],
               f"Resume asked for {new_reads}, not the middle paragraph as a resume")
    walk.shot("11-cloud-resumed")
    walk.notes.append("a document link and Back gave the streamed reader back paused, sentence lit, "
                      "and Resume was its first audio ask")

    # And a reload while it plays again: held in the same sentence, still buying nothing.
    walk.wait_for(f"() => ({LIT_SENTENCE_JS})() === {json.dumps(CLOUD_SENTENCE)}",
                  "the resumed read didn't light its sentence again")
    walk.settled()
    with api.lock:
        asked_before_reload = list(api.speech_reads)
    page.reload(wait_until="load")
    walk.wait_for("() => document.getElementById('read-aloud-label')?.textContent === 'Resume'",
                  "the reload left no cloud reader to resume")
    walk.wait_for(f"() => ({LIT_SENTENCE_JS})() === {json.dumps(CLOUD_SENTENCE)}",
                  "the reload didn't light the exact sentence")
    walk.settled()
    walk.check(page.evaluate("() => document.getElementById('read-steer-count')?.textContent") == "2 of 3",
               "the reload cued another paragraph")
    with api.lock:
        walk.check(api.speech_reads == asked_before_reload,
                   f"the reload bought audio before a gesture: {api.speech_reads}")
    walk.shot("12-cloud-reloaded-held")
    walk.notes.append("a reload mid-paragraph reopened the streamed reader held in its sentence")


def serve(api: FakeApi, web_root: Path) -> tuple[ThreadingHTTPServer, threading.Thread, str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, web_root))
    server.daemon_threads = True
    thread_ = threading.Thread(target=server.serve_forever, daemon=True)
    thread_.start()
    return server, thread_, f"http://127.0.0.1:{server.server_port}/"


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path,
                        help="directory to write one PNG per state and size into (default: none are kept)")
    return parser.parse_args()


def check(condition: bool, message_: str) -> None:
    if not condition:
        raise AssertionError(message_)


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    web_root = page_sources.served(args.web_root)
    sizes = (("412x915", 412, 915, True), ("1280x800", 1280, 800, False))
    report: list[str] = []
    with sync_playwright() as playwright:
      schemes: tuple[Literal["light", "dark"], ...] = ("light", "dark")
      for scheme in schemes:
        for size, width, height, phone in sizes:
            size = f"{size}-{scheme}"
            for cloud in (False, True):
                api = FakeApi(cloud=cloud)
                server, thread_, url = serve(api, web_root)
                try:
                    with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-reader-resume-") as profile:
                        if phone:
                            context = playwright.chromium.launch_persistent_context(
                                profile, headless=True, executable_path=args.browser_executable,
                                viewport={"width": width, "height": height}, color_scheme=scheme,
                                user_agent=("Mozilla/5.0 (Linux; Android 15; Pixel 7) AppleWebKit/537.36 "
                                            "(KHTML, like Gecko) Chrome/151.0.0.0 Mobile Safari/537.36"),
                                device_scale_factor=2.625, is_mobile=True, has_touch=True,
                            )
                            browser_waits.hot_host_timeouts(context)
                        else:
                            context = playwright.chromium.launch_persistent_context(
                                profile, headless=True, executable_path=args.browser_executable,
                                viewport={"width": width, "height": height}, color_scheme=scheme,
                            )
                            browser_waits.hot_host_timeouts(context)
                        page = context.pages[0]
                        errors: list[str] = []
                        page.on("pageerror", lambda error: errors.append(str(error)))
                        page.add_init_script(DEVICE_VOICE)
                        page.add_init_script(
                            "try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); "
                            "} catch (e) {}")
                        page.goto(url, wait_until="load")
                        walk = Walk(page, phone, size, args.screenshots)
                        cloud_document_walk(walk, api) if cloud else reader_resume_walk(walk)
                        check(not errors, f"{size}: the page threw: {errors}")
                        version = context.browser.version if context.browser else "Chromium"
                        context.close()
                        report.append(f"{version} at {size} {'cloud' if cloud else 'device'}: " + "; ".join(walk.notes))
                finally:
                    api.stopping.set()
                    server.shutdown()
                    server.server_close()
                    thread_.join()
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
