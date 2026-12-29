#!/usr/bin/env python3
"""The sentence light against the audio it claims to follow, measured in Chromium.

Owner P0 (`reader-highlight-sync`): "the tracking between which sentence is highlighted inside
the text block and what it's actually reading has gotten worse and it can be quite off. In
fact, sometimes it seems to even fail to move monotonically forward within a larger paragraph".

There is no TTS boundary event on this wire: the page knows the audio clock, what has arrived,
how many characters the server says, and the pauses inside the audio it scheduled, and lights
a sentence from where the reader is in that audio. So this walk measures the one ground truth
there is — every Web Audio source the page schedules, with the loud stretch inside it (the
speech) — against the lit sentence (`CSS.highlights`) sampled through the read, in four scenes
whose true sentence times are known by construction:

- silence: a block delivered whole behind 0.8 s of head silence (#191 measured 0.55-0.8 s in
  every real read) and 0.2 s of tail, on a cold start's 0.3 s pre-roll (#1800). Eight equal
  sentences at one second each. Counting the silence as text lights Sentence 02 almost a
  second before it is said.
- citation: Discuss timestamp citations, dropped from speech (#1823) but drawn. Weighted as
  text, the light spends a fifth of the block on words nobody says.
- burst: a voice slower than the page's estimate, arriving at speaking pace and then in one
  burst past the estimate. `through = said / max(arrived, estimate)` falls at the burst, so
  the light moves BACKWARD inside the paragraph — the owner's "not sure if I saw that".
- pauses: the #3509 elevenlabs-marker-drift read at 120%, four sentences of one length said at
  nothing like one rate, with the voice's own pause between each pair. Character share alone
  lights the second sentence most of a second before it is said and then stands behind the
  fourth; the audio's own pauses are where the boundaries are.

Each scene prints its transitions (when each sentence first lit, against when it was said),
the worst drift, and any backward step; the assertions hold transitions to the speech and
the light monotonic. A hot host may light late (the page looks every 150 ms); nothing may
light early, which is the direction every defect here takes.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import struct
import tempfile
import threading
import time
from dataclasses import dataclass, field
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import parse_qs, unquote, urlsplit

import autoscroll_follow_browser as follow
from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

ID = "800"
RATE = follow.RATE
SENTENCES = [f"Sentence {n:02d} says the same number here." for n in range(1, 9)]
BURST = [f"S{n:02d} aaaaaaaaaa." for n in range(1, 11)]
CLOSING = "Closing block here."


@dataclass
class Scene:
    name: str
    text: str
    chars: int
    head: float
    speech: float
    tail: float
    watch: float
    burst: bool = False
    # `#3509`: the speech as the voice actually divided it, and the pause
    # it left between each pair. Empty is one continuous stretch.
    parts: tuple[float, ...] = ()
    pause_s: float = 0.0
    pace: int | None = None

    def starts(self) -> list[float]:
        """When each sentence's speech begins, in seconds of the loud stretch."""
        if not self.parts:
            count = 10 if self.burst else 8
            return [i * self.speech / count for i in range(count)]
        starts, at = [], 0.0
        for part in self.parts:
            starts.append(at)
            at += part + self.pause_s
        return starts


SCENES = [
    Scene("silence", " ".join(SENTENCES), len(" ".join(SENTENCES)), 0.8, 8.0, 0.2, 7.7),
    Scene("citation", " ".join(f"{s} (20:31 ↩)." for s in SENTENCES),
          len(" ".join(SENTENCES)), 0.0, 8.0, 0.0, 7.7),
    # 159 spoken characters estimate 10.8 s at the page's 0.068; the voice takes 20 s.
    Scene("burst", " ".join(BURST), len(" ".join(BURST)), 0.0, 20.0, 0.0, 6.4, burst=True),
    # 5.6 s of loud stretch: shares at 1.4, 2.8 and 4.2 s, the voice's
    # own boundaries at 2.0, 3.0 and 4.0.
    Scene("pauses", " ".join(SENTENCES[:4]), len(" ".join(SENTENCES[:4])), 0.2, 5.6, 0.2, 5.2,
          parts=(1.6, 0.6, 0.6, 1.6), pause_s=0.4, pace=120),
]


@dataclass
class SyncApi(follow.FakeApi):
    scene: Scene = field(default_factory=lambda: SCENES[0])
    speeds: list[object] = field(default_factory=list)

    def client_config(self) -> follow.Json:
        config = super().client_config()
        # The voice the owner read with: its own pace stops at 120%.
        config["read_aloud"] = {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 120},
                                "backend": "elevenlabs", "label": "ElevenLabs",
                                "playback": "audio", "local_only": False}
        return config

    def prepared(self, ids: list[str]) -> follow.Json:
        return {"prepared": [
            {"message_id": i, "url": f"/api/v1/speech/ticket-{i}",
             "blocks": [{"kind": "paragraph", "spoken": True, "chars": self.scene.chars},
                        {"kind": "paragraph", "spoken": True, "chars": len(CLOSING)}]}
            for i in ids if i == ID], "expires_in_seconds": 600}


def pcm(seconds: float, loud: bool, start: int = 0) -> bytes:
    samples = int(seconds * RATE)
    if not loud:
        return b"\0" * (samples * 2)
    return struct.pack(f"<{samples}h", *(
        int(6000 * math.sin(2 * math.pi * 330 * (start + i) / RATE)) for i in range(samples)))


def sync_handler(api: SyncApi, web_root: Path) -> type:
    base = follow.handler_for(api, web_root)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802
            parts = urlsplit(self.path)
            if not re.fullmatch(r"/api/v1/speech/ticket-([0-9]+)", unquote(parts.path)):
                super().do_GET()
                return
            block = int(parse_qs(parts.query).get("block", ["0"])[0])
            scene = api.scene
            spoken = (pcm(scene.pause_s, False).join(pcm(part, True) for part in scene.parts)
                      if scene.parts else pcm(scene.speech, True))
            audio = (pcm(3.0, True) if block else
                     pcm(scene.head, False) + spoken + pcm(scene.tail, False))
            self.send_response(200)
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            def chunk(data: bytes) -> None:
                self.wfile.write(b"%x\r\n%s\r\n" % (len(data), data))
                self.wfile.flush()

            try:
                chunk(b"RIFF" + struct.pack("<I", 0xFFFFFFFF) + b"WAVEfmt "
                      + struct.pack("<IHHIIHH", 16, 1, 1, RATE, RATE * 2, 2, 16)
                      + b"data" + struct.pack("<I", 0xFFFFFFFF))
                if scene.burst and not block:
                    # Two seconds at once, speaking pace for four, then the rest in one burst
                    # past the page's estimate: a vendor chunk, or a network that let go.
                    per = RATE * 2
                    chunk(audio[:2 * per])
                    sent = 2 * per
                    for _ in range(8):
                        time.sleep(0.5)
                        chunk(audio[sent:sent + per // 2])
                        sent += per // 2
                    chunk(audio[sent:])
                else:
                    chunk(audio)
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
            except OSError:
                self.close_connection = True

        def do_POST(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            if path.endswith("/speech/prepare"):
                import json as _json
                body = _json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
                api.speeds.append(body.get("speed"))
                self.json(200, api.prepared([str(i) for i in body.get("ids", [])]))
                return
            super().do_POST()

    return Handler


TRACKER_JS = """(() => {
  window.__syncSources = [];
  window.__syncTrace = [];
  window.__syncCtx = null;
  const start = AudioBufferSourceNode.prototype.start;
  AudioBufferSourceNode.prototype.start = function (when, ...rest) {
    try {
      window.__syncCtx = this.context;
      const buffer = this.buffer;
      if (buffer) {
        let loudFrom = -1, loudTo = -1;
        const data = buffer.getChannelData(0);
        for (let i = 0; i < data.length; i += 24) {
          if (Math.abs(data[i]) >= 0.02) { if (loudFrom < 0) loudFrom = i; loudTo = i; }
        }
        const at = when || this.context.currentTime;
        window.__syncSources.push({ at, duration: buffer.duration,
          loudFrom: loudFrom < 0 ? null : at + loudFrom / buffer.sampleRate,
          loudTo: loudTo < 0 ? null : at + loudTo / buffer.sampleRate });
      }
    } catch (_error) { /* the page's own scheduling stands */ }
    return start.call(this, when, ...rest);
  };
  setInterval(() => {
    if (!window.__syncCtx) return;
    let lit = "";
    try {
      const highlight = CSS.highlights.get('read-aloud-sentence');
      if (highlight) { for (const range of highlight) { lit = range.toString(); break; } }
    } catch (_error) { lit = ""; }
    window.__syncTrace.push({ t: window.__syncCtx.currentTime, lit });
  }, 20);
})();"""


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def index_of(lit: str) -> int | None:
    found = re.search(r"(?:Sentence |S)(\d\d)\b", lit)
    return int(found.group(1)) - 1 if found else None


def walk(page: "Page", url: str, api: SyncApi, scene: Scene, screenshots: Path | None) -> None:
    api.scene = scene
    follow.MESSAGES = {ID: f"{scene.text}\n\n{CLOSING}"}
    follow.IDS = [ID]
    api.speeds.clear()
    page.add_init_script(TRACKER_JS)
    if scene.pace is not None:
        page.add_init_script(
            f"localStorage.setItem('vibe-talk.voice.read-speed', '{scene.pace}')")
    print(f"step {scene.name}: goto", flush=True)
    page.goto(url, wait_until="load")
    browser_waits.sign_in(page, follow.TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector(f'#discord-log > li[data-id="{ID}"]', state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    print(f"step {scene.name}: reader-on", flush=True)
    page.click("#read-aloud")
    browser_waits.wait_until(
        page, "() => (window.__syncSources || []).some((s) => s.loudFrom !== null)",
        f"{scene.name}: speech to be scheduled")
    speech_start = page.evaluate(
        "() => Math.min(...window.__syncSources.filter((s) => s.loudFrom !== null).map((s) => s.loudFrom))")
    print(f"step {scene.name}: watch to {scene.watch}s of speech", flush=True)
    browser_waits.wait_until(
        page, f"() => window.__syncCtx && window.__syncCtx.currentTime >= {speech_start + scene.watch}",
        f"{scene.name}: the speech to be heard")
    if screenshots:
        page.screenshot(path=str(screenshots / f"sync-{scene.name}.png"))
    trace = page.evaluate("() => window.__syncTrace")
    samples = [(round(s["t"] - speech_start, 3), s["lit"]) for s in trace if s["lit"]]
    check(bool(samples), f"{scene.name}: nothing ever lit")
    transitions: dict[int, float] = {}
    order: list[int] = []
    citations = 0
    for at, lit in samples:
        if at > scene.watch:
            break
        if "↩" in lit and index_of(lit) is None:
            citations += 1
        index = index_of(lit)
        if index is None:
            continue
        if not order or order[-1] != index:
            order.append(index)
        transitions.setdefault(index, at)
    starts = scene.starts()
    drift = {i: round(at - starts[i], 3) for i, at in sorted(transitions.items()) if i}
    backward = [(a, b) for a, b in zip(order, order[1:]) if b < a]
    print(f"sync {scene.name}: transitions(speech s)={ {i: transitions[i] for i in sorted(transitions)} } "
          f"drift={drift} order={order} backward={backward} citation_samples={citations}", flush=True)
    # `#3238`: a burst may correct the light back inside its segment;
    # steady speech may not move it backward at all.
    check(scene.burst or not backward, f"{scene.name}: the light moved backward inside the paragraph: {order}")
    check(all(a - b <= 2 for a, b in backward), f"{scene.name}: a correction crossed its segment: {order}")
    if scene.burst:
        check(len(transitions) >= 3, f"{scene.name}: too few sentences lit to judge: {transitions}")
        return
    check(citations == 0,
          f"{scene.name}: the light spent {citations} samples on a timestamp citation nobody says")
    if scene.pace is not None:
        check(1.2 in api.speeds, f"{scene.name}: the read wasn't asked for at 120%: {api.speeds}")
    for index in range(1, len(starts)):
        check(index in transitions, f"{scene.name}: sentence {index + 1} never lit: {transitions}")
        early = starts[index] - transitions[index]
        late = transitions[index] - starts[index]
        check(early <= 0.35,
              f"{scene.name}: sentence {index + 1} lit {early:.2f}s before it was said "
              f"(transitions {transitions})")
        check(late <= 0.65,
              f"{scene.name}: sentence {index + 1} lit {late:.2f}s after it was said "
              f"(transitions {transitions})")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None)
    parser.add_argument("--web-root", type=Path, default=page_sources.served_root())
    parser.add_argument("--scene", default=None, help="one scene by name (measurement)")
    # `#3509`: the same scenes at a desk and in either theme, for stills
    # of the lit sentence. The gate keeps the phone it always walked.
    parser.add_argument("--size", choices=("phone", "desk"), default="phone")
    parser.add_argument("--scheme", choices=("light", "dark", "no-preference"), default=None)
    args = parser.parse_args()
    from playwright.sync_api import sync_playwright
    api = SyncApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), sync_handler(api, page_sources.served(args.web_root)))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}/"
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    scenes = [s for s in SCENES if args.scene is None or s.name == args.scene]
    try:
        with sync_playwright() as pw:
            for scene in scenes:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-sync-") as profile:
                    context = pw.chromium.launch_persistent_context(
                        profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                        executable_path=os.environ.get("VIBE_TALK_CHROMIUM"),
                        viewport=({"width": 390, "height": 844} if args.size == "phone"
                                  else {"width": 1440, "height": 900}),
                        is_mobile=args.size == "phone", has_touch=args.size == "phone",
                        **({"color_scheme": args.scheme} if args.scheme else {}))
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    walk(page, url, api, scene, args.screenshots)
                    check(not errors, f"page errors during {scene.name}: {errors}")
                    context.close()
    finally:
        server.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
