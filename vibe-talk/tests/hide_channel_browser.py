#!/usr/bin/env python3
"""Hiding a channel from the picker, in real Chromium on two devices at once.

`#3418 hide-channel`. The owner: "if I simply hide it, it will stop polluting my channel
picker in the app but will still be available to search. In order to find the previously
hidden channels, I suggest that if there are a non-zero number of hidden channels that we
[have a] hidden option in the channel picker and if you pick that it goes into a sub menu
to actually pick which hidden channel".

The fake-DOM suite pins what the page draws, but its <select> is a plain property: nothing
there can say a real picker chooses the submenu entry, keeps a hidden option as its closed
value, or comes back from a reload on the hidden channel being read. Nor can it run two
pages against one server, which is what the sync claim needs. So this opens a desk and a
phone against one fake API — channel_box_browser's two channels and removed fold, plus
settings_sync_browser's one settings document and its live frames — and walks it:

  the desk hides the second channel in Settings, Hide standing beside Remove -> the phone,
  still open, takes it from the stream with no reload: its picker gains "Hidden (1) ›" and
  loses the channel, while its removed fold doesn't move -> the phone picks Hidden, which
  chooses no channel, then picks the hidden channel out of the submenu and reads it -> a
  reload comes back reading that channel, at the submenu's level -> ‹ Channels returns
  without losing it -> the phone shows it in the picker again, and the desk follows.

Search and the CLI are the server's half, proved over a real cache in
tests/message_cache_serve.rs. An open native picker's list is drawn by the system, outside
the page, so no screenshot can show it; --screenshots DIR keeps the Settings box instead,
and the picker's levels are asserted from its options.
"""

from __future__ import annotations

import json
import queue
import tempfile
import threading
from dataclasses import dataclass, field
from http.server import ThreadingHTTPServer
from typing import TYPE_CHECKING
from urllib.parse import unquote, urlsplit

import browser_waits
import channel_box_browser as box
import keyboard_browser as kb
import page_sources
from keyboard_browser import CHANNEL, SECOND, TOKEN, Json, check

if TYPE_CHECKING:
    from pathlib import Path

    from playwright.sync_api import BrowserContext, Page, Playwright

HIDDEN_KEY = "vibe-talk.voice.picker-hidden-channels"


@dataclass
class HideApi(box.BoxApi):
    """Channel_box's channels, plus one settings document and the streams that carry it."""

    settings: dict[str, tuple[str, int]] = field(default_factory=dict)
    clock: int = 1_700_000_000_000
    streams: list[queue.Queue[str]] = field(default_factory=list)

    def client_config(self) -> Json:
        return {**super().client_config(), "client_settings_supported": True}

    def document(self) -> Json:
        with self.lock:
            return self.held()

    def held(self) -> Json:
        return {"settings": [
            {"key": key, "value": value, "updated_ms": stamp}
            for key, (value, stamp) in sorted(self.settings.items())
        ]}

    def apply(self, body: Json) -> Json:
        """The real server's rules (settings_sync_browser's): seed fills gaps only, set
        overwrites, this clock stamps, and what changed goes out on every open stream."""
        changed: list[Json] = []
        with self.lock:
            self.clock += 1000
            stamp = self.clock
            for name in ("seed", "set"):
                held = body.get(name)
                for entry in held if isinstance(held, list) else []:
                    if not isinstance(entry, dict):
                        continue
                    key, value = str(entry["key"]), entry.get("value")
                    if name == "seed" and (key in self.settings or not isinstance(value, str)):
                        continue
                    if value is None:
                        if key in self.settings:
                            del self.settings[key]
                            changed.append({"key": key, "value": None, "updated_ms": stamp})
                    elif self.settings.get(key, (None, 0))[0] != value:
                        self.settings[key] = (str(value), stamp)
                        changed.append({"key": key, "value": value, "updated_ms": stamp})
            document = self.held()
            streams = list(self.streams)
        if changed:
            frame = "event: settings\ndata: " + json.dumps({"settings": changed}) + "\n\n"
            for stream in streams:
                stream.put(frame)
        return document


def handler_for(api: HideApi, web_root: Path) -> type:
    base = box.handler_for(api, web_root)

    class Handler(base):  # type: ignore[valid-type,misc]
        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            path = unquote(urlsplit(self.path).path)
            if path == "/api/v1/client-settings" and self.headers.get("Authorization") == f"Bearer {TOKEN}":
                self.json(200, api.document())
            elif path.endswith("/stream") and self.headers.get("Authorization") == f"Bearer {TOKEN}":
                self.stream()
            else:
                super().do_GET()

        def do_PUT(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            raw: object = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
            if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path == "/api/v1/client-settings" and isinstance(raw, dict):
                self.json(200, api.apply(raw))
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def stream(self) -> None:
            frames: queue.Queue[str] = queue.Queue()
            with api.lock:
                api.streams.append(frames)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while not api.stopping.is_set():
                    try:
                        frame = frames.get(timeout=1)
                    except queue.Empty:
                        frame = ": keep-alive\n\n"
                    self.wfile.write(frame.encode())
                    self.wfile.flush()
            except OSError:
                pass
            finally:
                with api.lock:
                    if frames in api.streams:
                        api.streams.remove(frames)
                self.close_connection = True

    return Handler


# The bar's picker as the browser holds it: its value, and every option with the group it
# sits in and whether the open list would leave it out.
PICKER_JS = """() => {
  const select = document.getElementById('discord-channel');
  return {
    value: select.value,
    label: select.getAttribute('aria-label'),
    options: [...select.options].map((option) => ({
      value: option.value, words: option.textContent, hidden: option.hidden,
      group: option.parentElement.tagName === 'OPTGROUP' ? option.parentElement.label : null,
    })),
    fold: document.getElementById('fold-hidden-channels').textContent,
  };
}"""


def picker(page: Page) -> Json:
    found = page.evaluate(PICKER_JS)
    assert isinstance(found, dict)
    return found


def options_of(found: Json) -> list[Json]:
    held = found["options"]
    assert isinstance(held, list)
    return [one for one in held if isinstance(one, dict)]


def values(found: Json) -> list[str]:
    return [str(one["value"]) for one in options_of(found)]


def wait_picker(page: Page, wanted: list[str], where: str) -> Json:
    """Wait on the condition itself — the picker's options — never on a clock. The
    settings pass and the stream are what this absorbs."""
    try:
        page.wait_for_function(
            "(wanted) => JSON.stringify([...document.getElementById('discord-channel').options]"
            ".map((option) => option.value)) === JSON.stringify(wanted)",
            arg=wanted, timeout=20_000)
    except Exception as error:  # noqa: BLE001 - say what the picker held, not a bare timeout
        held = picker(page)
        raise AssertionError(
            f"{where}: the picker holds {values(held)} on {held['value']!r}, "
            f"not {wanted} ({error})") from error
    found = picker(page)
    check(values(found) == wanted, f"{where}: the picker holds {values(found)}, not {wanted}")
    return found


def shot(page: Page, shots: Path | None, name: str) -> None:
    if shots is not None:
        page.screenshot(path=str(shots / f"hide-channel-{name}.png"))


def channel_box(page: Page, channel: Json) -> None:
    box.open_channels(page)
    page.select_option("#settings-channel", str(channel["id"]))
    page.wait_for_selector("#hide-channel", state="visible", timeout=10_000)
    box.show_section(page)


def main() -> int:
    args = kb.arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    kb.CHANNELS.update({str(one["id"]): one for one in box.HIDDEN})
    api = HideApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, page_sources.served(args.web_root).resolve()))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_port}/"
    first, second = str(CHANNEL["id"]), str(SECOND["id"])
    notes: dict[str, str] = {}

    def device(playwright: Playwright, profile: str, width: int, height: int,
               mobile: bool) -> tuple[BrowserContext, Page, list[str]]:
        context = playwright.chromium.launch_persistent_context(
            profile, headless=True, executable_path=args.browser_executable,
            viewport={"width": width, "height": height}, is_mobile=mobile, has_touch=mobile,
            device_scale_factor=3 if mobile else 1)
        browser_waits.hot_host_timeouts(context)
        page = context.pages[0]
        errors: list[str] = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        box.sign_in(page, url)
        return context, page, errors

    try:
        with sync_playwright() as playwright, \
                tempfile.TemporaryDirectory(prefix="vibe-talk-hide-desk-") as desk_profile, \
                tempfile.TemporaryDirectory(prefix="vibe-talk-hide-phone-") as phone_profile:
            desk_context, desk, desk_errors = device(playwright, desk_profile, 1280, 800, False)
            phone_context, phone, phone_errors = device(playwright, phone_profile, 393, 852, True)
            for page, where in ((desk, "the desk"), (phone, "the phone")):
                found = picker(page)
                check(values(found) == [first, second] or values(found) == sorted([first, second]),
                      f"{where} starts on {values(found)}")
                check("*hidden" not in values(found), f"{where}: a Hidden entry with nothing hidden")

            # The desk hides the second channel. Hide stands beside Remove in the same
            # actions row, and Settings doesn't scroll sideways for it.
            channel_box(desk, SECOND)
            placed = desk.evaluate("""() => {
              const rect = (id) => { const r = document.getElementById(id).getBoundingClientRect();
                return {left: r.left, right: r.right, top: r.top, height: r.height}; };
              return {hide: rect('hide-channel'), remove: rect('remove-channel'),
                sameRow: document.getElementById('hide-channel').parentElement
                  === document.getElementById('remove-channel').parentElement,
                before: document.getElementById('hide-channel').compareDocumentPosition(
                  document.getElementById('remove-channel')) & Node.DOCUMENT_POSITION_FOLLOWING,
                sideways: document.getElementById('screen-settings').scrollWidth
                  - document.getElementById('screen-settings').clientWidth,
                words: document.getElementById('hide-channel').textContent};
            }""")
            assert isinstance(placed, dict)
            check(placed["sameRow"] is True and bool(placed["before"]) and placed["words"] == "Hide",
                  f"Hide doesn't stand beside Remove: {placed}")
            check(float(str(placed["sideways"])) <= 0, f"Settings scrolls sideways: {placed}")
            shot(desk, args.screenshots, "desk-settings")
            desk.click("#hide-channel")
            found = wait_picker(desk, [first, "*hidden"], "the desk, after hiding")
            options = options_of(found)
            check(options[1]["words"] == "Hidden (1) ›", f"the entry says {options[1]}")
            check(found["fold"] == "Removed channels (3)",
                  f"hiding joined the removed fold: {found['fold']!r}")
            check(desk.evaluate("() => document.getElementById('hide-channel').textContent") == "Show in picker",
                  "the button didn't turn round")

            # The phone was open the whole time: the stream carries the choice to it.
            found = wait_picker(phone, [first, "*hidden"], "the phone, from the stream")
            check(found["value"] == first, f"the phone moved off its channel: {found}")
            check(found["fold"] == "Removed channels (3)", f"the phone's fold moved: {found['fold']!r}")
            check(api.settings.get(HIDDEN_KEY, (None, 0))[0] == json.dumps([second]),
                  f"the server doesn't hold the choice: {api.document()}")

            # Real keys on the closed picker, which select_option can't reach: an arrow
            # and type-ahead step its value onto the Hidden entry and fire change from
            # the key's own task, and the entry must not pop a menu under a keystroke.
            # Here, before the phone has opened any list, because afterwards there may
            # not be a closed picker to press them on: choosing a level reopens the
            # native list, Playwright's evaluates carry a user gesture so the reopen
            # succeeds, and an open list takes every real key for itself. Pressed
            # there, these keys reached neither the page nor a change, and a check
            # that only read the options afterwards passed on the picker nobody had
            # touched -- the farm found that out a section later, where the walk
            # expected the channel an arrow hadn't chosen. So the walk also records
            # what the picker heard, in the capture phase, before the page redraws
            # the refusal away: a key the list swallowed can't pass here.
            phone.evaluate("""() => {
              window.__hideClosedKeys = [];
              for (const kind of ['keydown', 'change']) {
                document.addEventListener(kind, (event) => {
                  if (event.target.id === 'discord-channel') {
                    window.__hideClosedKeys.push(
                      kind === 'keydown' ? `keydown ${event.key}` : `change ${event.target.value}`);
                  }
                }, {capture: true});
              }
            }""")
            frames = "() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))"
            phone.focus("#discord-channel")
            phone.keyboard.press("ArrowDown")
            phone.evaluate(frames)
            phone.keyboard.press("h")
            phone.evaluate(frames)
            heard = phone.evaluate("() => window.__hideClosedKeys")
            check(heard == ["keydown ArrowDown", "change *hidden", "keydown h", "change *hidden"],
                  f"the closed keys didn't each reach the picker and its Hidden entry: {heard}")
            found = picker(phone)
            check(values(found) == [first, "*hidden"] and found["value"] == first,
                  f"closed keys opened the submenu or chose its entry: {found}")

            # The phone picks Hidden, which chooses no channel, then the hidden channel.
            phone.select_option("#discord-channel", "*hidden")
            found = wait_picker(phone, [first, "*channels", second], "the phone, in the submenu")
            options = options_of(found)
            check(found["value"] == first, f"the Hidden entry chose a channel: {found}")
            check(options[0]["hidden"] is True,
                  "the channel being read isn't the closed picker's hidden option")
            check(options[1]["words"] == "‹ Channels" and found["label"] == "channel",
                  f"the submenu says {options[1]} under {found['label']!r}")
            phone.select_option("#discord-channel", second)
            phone.wait_for_function(
                "(name) => [...document.querySelectorAll('#discord-log li')]"
                ".some((li) => li.textContent.includes(name))",
                arg=f"in {SECOND['label']}.", timeout=15_000)
            check(picker(phone)["value"] == second, "the submenu didn't pick its channel")

            # A reload comes back reading the hidden channel, at the submenu's level.
            phone.reload(wait_until="load")
            phone.wait_for_selector(box.FIRST_ROW, state="visible",
                                    timeout=browser_waits.HANG_BACKSTOP_MS)
            found = wait_picker(phone, ["*channels", second], "the phone, reloaded")
            check(found["value"] == second, f"the reload lost the hidden channel: {found}")
            # ‹ Channels returns without losing it: the closed picker still names it.
            phone.select_option("#discord-channel", "*channels")
            found = wait_picker(phone, [second, first, "*hidden"], "the phone, back at the main level")
            options = options_of(found)
            check(found["value"] == second and options[0]["hidden"] is True,
                  f"leaving the submenu lost the channel being read: {found}")
            shot(phone, args.screenshots, "phone-hidden-channel")

            # Back to the visible channel, by choosing it. The reopened native list is
            # standing open over this level -- Playwright's evaluates carry a user
            # gesture, so showPicker() succeeded -- and it takes every real key for
            # itself, which is why the closed keys ran above, before any list had
            # opened. A scripted choice still reaches the page, as the submenu picks
            # did, and the openings below need a channel in the picker: leaving a
            # submenu the reader is reading from settles nowhere, because that level
            # is already the channel's own.
            phone.select_option("#discord-channel", first)
            phone.wait_for_function(
                "(name) => [...document.querySelectorAll('#discord-log li')]"
                ".some((li) => li.textContent.includes(name))",
                arg=f"in {CHANNEL['label']}.", timeout=15_000)
            check(picker(phone)["value"] == first, "the main level didn't pick its channel")
            # Then a real Escape puts that list away, whichever world the walk is in.
            # An open list takes the key for itself and closes without choosing
            # anything; where the reopen was refused the page hears it instead, and
            # settling is a no-op now that the level is the reading channel's own.
            # This is insurance rather than a proven rescue in this exact sequence:
            # a control that left it out settled both openings cleanly, while a
            # swallowed arrow that had moved the popup's highlight first did commit
            # that entry on the blur (change *channels, then a spared blur). Which
            # entry stands highlighted after several redraws is Chromium's business,
            # not a fact the walk should rest on.
            phone.focus("#discord-channel")
            phone.keyboard.press("Escape")
            phone.evaluate(frames)

            # A key that OPENS the picker must not refuse the entry picked from its list.
            # Space opens a focused picker, and Ctrl+K with the picker already focused
            # lets the select hear "k" first; a guard that outlived the key's own task
            # quietly redrew the main level for both. Playwright can't drive the system
            # list itself, so the keydown goes to the select as the browser delivers it,
            # its task ends, and select_option makes the open list's choice. Leaving
            # after that settles the level with no dismissal blur in between, as where
            # Escape or a click outside an open desktop list keeps focus on the select.
            #
            # The walk has to leave the way the reader leaves, though. A bare blur()
            # looks exactly like the dismissal's own blur, which the page deliberately
            # spares whenever showPicker() was refused, so a pointer elsewhere and Tab
            # away each spend the grace before the blur. Which world the walk is in
            # isn't Chromium's to decide by accident, either. Playwright sends every
            # evaluate with a user gesture, so each reopen ordinarily succeeds and its
            # grace is already gone when the departure arrives -- a departure wired to
            # nothing would pass just as well, and only a starved renderer would ever
            # show the other world, as a timeout nobody could read. So the reopen is
            # refused deterministically for these two openings, by an own-property
            # showPicker that throws the NotAllowedError a platform throws, and each
            # departure is then the thing that has to spend a grace that really
            # stands. The successful reopen isn't lost: every level choice above ran
            # with the real showPicker, and the open list it left up is what moved the
            # closed keys to the top of the walk. Both departures are dispatched,
            # like the opening keys, because a native popup may swallow a real Tab.
            phone.evaluate("""() => {
              document.getElementById('discord-channel').showPicker = () => {
                throw new DOMException('the walk refuses the reopen', 'NotAllowedError');
              };
            }""")
            pointer_elsewhere = (
                "() => document.getElementById('scroll-area').dispatchEvent("
                "new PointerEvent('pointerdown', {bubbles: true, pointerType: 'mouse'}))")
            tab_away = (
                "() => document.getElementById('discord-channel')"
                ".dispatchEvent(new KeyboardEvent('keydown', {key: 'Tab'}))")
            for opening, departure, leave in (
                    (" ", "a pointer elsewhere", pointer_elsewhere),
                    ("k", "Tab away", tab_away)):
                phone.focus("#discord-channel")
                phone.evaluate(
                    "(key) => document.getElementById('discord-channel')"
                    ".dispatchEvent(new KeyboardEvent('keydown', {key, ctrlKey: key === 'k'}))",
                    arg=opening)
                phone.evaluate(frames)
                phone.select_option("#discord-channel", "*hidden")
                wait_picker(phone, [first, "*channels", second],
                            f"the phone, Hidden after {opening!r} opened it")
                # The frames let the reopen run first; what follows mustn't need it to
                # have succeeded.
                phone.evaluate(frames)
                phone.evaluate(leave)
                phone.evaluate("() => document.getElementById('discord-channel').blur()")
                wait_picker(phone, [first, "*hidden"],
                            f"the phone, left by {departure} after {opening!r}")

            phone.evaluate(
                "() => { delete document.getElementById('discord-channel').showPicker; }")
            check(phone.evaluate(
                "() => typeof document.getElementById('discord-channel').showPicker") == "function",
                "deleting the walk's showPicker didn't give the picker its own back")

            # The phone shows it again; the desk follows, and the Hidden entry goes.
            channel_box(phone, SECOND)
            shot(phone, args.screenshots, "phone-settings")
            phone.click("#hide-channel")
            wait_picker(phone, [first, second], "the phone, shown again")
            found = wait_picker(desk, [first, second], "the desk, from the stream")
            check(found["value"] == first, f"the desk moved: {found}")
            check(HIDDEN_KEY not in api.settings,
                  f"nothing hidden kept a value on the server: {api.document()}")

            check(not desk_errors and not phone_errors,
                  f"a page threw: desk {desk_errors} phone {phone_errors}")
            notes["browser"] = desk_context.browser.version if desk_context.browser else "Chromium"
            notes["walk"] = (
                "the desk hid the second channel beside Remove, the open phone took it from the "
                "stream, picked it out of the Hidden submenu, reloaded onto it there, came back "
                "without losing it, and showed it again for both; the removed fold never moved")
            desk_context.close()
            phone_context.close()
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()
    print(json.dumps(notes, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
