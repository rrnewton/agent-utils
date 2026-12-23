"""Hot-host waiting shared by the browser walks (`#2077 vibe-talk-browser-checks-hot-host`).

Owner rule 346: every gating check passes on a host above 75% CPU, and no wall-clock budget
decides a verdict. A Chromium boxed beside builders on a loaded host can take seconds to paint a
frame, so Playwright's 30 s defaults turned ordinary starvation into rotating click/wait
timeouts in unrelated gates. The walks therefore wait on conditions; the only clocks left are
hang backstops, sized far beyond any plausible scheduling delay and well inside each step's own
dagrun wall timeout, whose expiry means the page is wedged, not merely slow.

Every walk applies `hot_host_timeouts` to each context (or standalone page) it creates. New
walks: do the same, and prefer `wait_until` / `click_when_clear` over a fixed dwell followed by
a one-shot read — a dwell races layout settling exactly as the pre-#2012 walk did.
"""

from __future__ import annotations

import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import subprocess
    from collections.abc import Callable
    from pathlib import Path

    from playwright.sync_api import BrowserContext, ConsoleMessage, Error, Page, Request, Response

HANG_BACKSTOP_MS = 120_000
"""The outer bound on any one wait or action: a hang detector, never a budget. Matches the
backstop `documents_browser` and `github_helper_browser` already used before this module."""

_POLL_S = 0.05


def hot_host_timeouts(target: BrowserContext | Page) -> None:
    """Give a fresh context (or a page with no context of its own) the hang backstop as its
    default action and navigation timeout, replacing Playwright's 30 s defaults."""
    target.set_default_timeout(HANG_BACKSTOP_MS)
    target.set_default_navigation_timeout(HANG_BACKSTOP_MS)
    # Fixture servers configure no model, and that standing now draws a
    # health banner the layout walks never asked about. Dismiss only that
    # identity before load, as a configured deployment wouldn't show it.
    target.add_init_script(
        "try { localStorage.setItem('vibe-talk.voice.summarizer-banner-dismissed', 'summaries-off'); } catch (e) {}"
    )


def wait_until(page: Page, expression: str, what: str, *, seconds: float = HANG_BACKSTOP_MS / 1000) -> None:
    """Poll a page-side condition until it holds; the failure names the condition (`what`),
    never a bare timeout. `seconds` is the hang backstop, as above."""
    deadline = time.monotonic() + seconds
    while True:
        if page.evaluate(expression):
            return
        if time.monotonic() >= deadline:
            raise AssertionError(f"waiting for {what}: still false after the hang backstop ({seconds:g}s)")
        page.wait_for_timeout(int(_POLL_S * 1000))


def click_when_clear(page: Page, selector: str, *, seconds: float = HANG_BACKSTOP_MS / 1000) -> None:
    """Click as soon as the target can actually be clicked, retrying the click itself.

    Under load a folding bar or a still-settling scroll area can cover a control for far
    longer than a fixed dwell allows, and a home-grown hit test can disagree with the one the
    click will use. Retrying the action in short trials (the #2012 pattern) waits on the real
    condition — the click landing — and the failure names the selector at the backstop."""
    _press_when_clear(page, selector, tap=False, seconds=seconds)


def tap_when_clear(page: Page, selector: str, *, seconds: float = HANG_BACKSTOP_MS / 1000) -> None:
    """The touch form of `click_when_clear`: a real touchscreen tap, for a context with touch.

    Playwright judges the tap's own actionability — the target stable across frames and
    receiving events at the point it will touch — where a coordinate tap taken early can land
    where a still-settling list has already moved away from."""
    _press_when_clear(page, selector, tap=True, seconds=seconds)


def _press_when_clear(page: Page, selector: str, *, tap: bool, seconds: float) -> None:
    from playwright.sync_api import TimeoutError as PlaywrightTimeoutError

    deadline = time.monotonic() + seconds
    while True:
        try:
            if tap:
                page.tap(selector, timeout=2_000)
            else:
                page.click(selector, timeout=2_000)
            return
        except PlaywrightTimeoutError:
            if time.monotonic() >= deadline:
                # Name what covers the target, so a backstop failure reads as state, not luck.
                try:
                    state = str(page.evaluate(
                        """(sel) => { const el = document.querySelector(sel); if (!el) return 'missing';
                        const r = el.getBoundingClientRect();
                        const stack = document.elementsFromPoint(r.left + r.width / 2, r.top + r.height / 2)
                          .slice(0, 5).map((e) => e.id ? '#' + e.id : e.tagName);
                        return JSON.stringify({rect: [r.left, r.top, r.width, r.height], stack}); }""",
                        selector))
                except Exception:
                    state = "state unavailable"
                raise AssertionError(
                    f"{selector} still not {'tappable' if tap else 'clickable'} after the hang backstop "
                    f"({seconds:g}s): {state}") from None
            page.wait_for_timeout(int(_POLL_S * 1000))


def choose_mode(page: Page, view: str, *, touch: bool = False) -> None:
    """Choose a mode through the popup (`#3359 vibe-talk-mode-popup`): press the lower-right
    button where the list isn't up, then press the mode's row. The press itself changes
    nothing, which the popup's own walk holds; this is the reader's whole choice."""
    if page.evaluate("() => document.getElementById('mode-popup').hidden"):
        if touch:
            page.tap("#view-switch")
        else:
            click_when_clear(page, "#view-switch")
    page.wait_for_selector("#mode-popup", state="visible", timeout=HANG_BACKSTOP_MS)
    row = f"#mode-popup [data-view='{view}']"
    if touch:
        page.tap(row)
    else:
        click_when_clear(page, row)


# The popup's choosable rows, top to bottom (`MODE_ORDER` in `selector.ts`); the disabled
# Shell row stands after them and the arrows wrap past it, so it isn't one of these.
_POPUP_MODES = ("voice", "discord", "docs", "transcripts")


def choose_mode_from_keyboard(page: Page, view: str) -> None:
    """Choose a mode through the popup from the keyboard alone (`#3359 vibe-talk-mode-popup`),
    for a walk that can't aim a click at the button: at 150% root the Documents view lays out
    518px wide on a 360px screen, so the switch stands past the visual viewport's edge and a
    coordinate click would only land by racing the frame, while a hand can pan to it.

    Enter on the focused button opens the list standing on the current row, which is why this
    isn't the old cycle's press — the press itself changes nothing. Home puts the choice on
    ground that doesn't depend on where the list opened, the arrows walk down to the mode's
    row, and Enter chooses it. Each step waits on its own condition — the list standing with
    the focus inside it, each row the focus lands on, then the button's `data-mode` with the
    list put away — never a dwell, and never the title, which now names the mode for a reader
    rather than carrying the fact a walk should read."""
    if view not in _POPUP_MODES:
        raise ValueError(f"{view!r} isn't a mode the popup offers: {', '.join(_POPUP_MODES)}")
    if page.evaluate("() => document.getElementById('mode-popup').hidden"):
        page.focus("#view-switch")
        page.keyboard.press("Enter")
    elif not page.evaluate(
            "() => document.getElementById('mode-popup').contains(document.activeElement)"):
        # The list is up but the focus isn't in it, and a key landing outside dismisses it,
        # so stand on a row first as opening it would have.
        page.focus(f"#mode-popup [data-view='{_POPUP_MODES[0]}']")
    wait_until(page,
               "() => { const popup = document.getElementById('mode-popup');"
               " return !popup.hidden && popup.contains(document.activeElement); }",
               "the mode popup standing with the focus inside it")
    page.keyboard.press("Home")
    for row in _POPUP_MODES[:_POPUP_MODES.index(view) + 1]:
        if row != _POPUP_MODES[0]:
            page.keyboard.press("ArrowDown")
        wait_until(page,
                   "() => document.activeElement"
                   f" && document.activeElement.getAttribute('data-view') === '{row}'",
                   f"the popup's keys landing on {row}")
    page.keyboard.press("Enter")
    wait_until(page,
               "() => document.getElementById('mode-popup').hidden"
               f" && document.getElementById('view-switch').getAttribute('data-mode') === '{view}'",
               f"Enter on the {view} row showing that mode")


def cycle_view(page: Page, *, touch: bool = False) -> None:
    """One step of the rotation the switch used to make on a press — Voice, Channel,
    Documents, Voice — chosen through the popup instead. Walks written against the cycle
    kept their presses' intent exactly when `#3359` landed, entry reads and polling
    included, rather than each being rewritten to name a destination it didn't care about.
    Transcripts stands in the channel pane, so a step from there goes to Documents, as the
    cycle did."""
    pane = page.evaluate(
        "() => !document.getElementById('pane-docs').hidden ? 'docs'"
        " : document.getElementById('pane-discord').hidden ? 'voice' : 'discord'")
    choose_mode(page, {"voice": "discord", "discord": "docs", "docs": "voice"}[str(pane)], touch=touch)

# --- the channel reads a page has out (`#2540 screenshots-label-longpress-detached`) ----------------------------------

CHANNEL_READS_JS = r"""(() => {
  if (window.__channelReadsOpen) return;
  const reads = {open: 0, log: [], waiters: []};
  Object.defineProperty(window, '__channelReadsOpen', {value: reads});
  const watched = /^\/api\/v1\/channels\/[^/]+\/([a-z-]+)$/;
  const send = window.fetch.bind(window);
  window.fetch = (input, init) => {
    const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
    let url = null;
    try { url = new URL(String((input && input.url) || input), location.href); } catch (error) { url = null; }
    const found = url && method === 'GET' && watched.exec(url.pathname);
    if (!found || found[1] === 'stream') return send(input, init);
    reads.open += 1;
    reads.log.push(found[1]);
    if (reads.log.length > 32) reads.log.shift();
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      reads.open -= 1;
      for (const wake of reads.waiters.splice(0)) wake();
    };
    return send(input, init).then((response) => {
      response.clone().arrayBuffer().then(finish, finish);
      return response;
    }, (error) => { finish(); throw error; });
  };
})();"""
"""An init script (add it to the page or context BEFORE the page loads; installing it twice is harmless) that counts
the channel reads the page has out: every GET of `/api/v1/channels/<id>/<route>` except the live stream, the timeline
and the labels list (`message-labels`) included. A read counts as open until its BODY has arrived, not just its
headers: the page draws a read's rows only after the body, and only then starts the reads that draw follows, such as
the labels list a moved `labels_revision` asks for. `window.__channelReadsOpen` is `{open, log}`."""

CHANNEL_READS_SETTLED_JS = """(backstopMs) => new Promise((resolve, reject) => {
  const reads = window.__channelReadsOpen;
  if (!reads) { reject(new Error('the channel-read counter is not installed (CHANNEL_READS_JS)')); return; }
  const backstop = setTimeout(() => reject(new Error(
    'channel reads still out after the hang backstop: ' + reads.open + ' open; last routes '
    + reads.log.slice(-6).join(', '))), backstopMs);
  const channel = new MessageChannel();
  let quiet = 0;
  const step = () => {
    if (reads.open > 0) { quiet = 0; reads.waiters.push(step); return; }
    quiet += 1;
    if (quiet >= 2) { clearTimeout(backstop); resolve(true); return; }
    channel.port2.postMessage(0);
  };
  channel.port1.onmessage = step;
  step();
})"""
"""Resolves once no counted read is out at two task boundaries in a row (MessageChannel tasks, never a timer), so a
read that leads the page straight on to another is seen; while reads are out it sleeps until one finishes instead of
spinning. The only clock is the hang backstop, passed in milliseconds."""


def wait_channel_reads_settled(page: Page, what: str, *, seconds: float = HANG_BACKSTOP_MS / 1000) -> None:
    """Wait until the page has no channel read out (`CHANNEL_READS_JS` must be installed before the page loaded). A walk
    that acts on a row while a read is still landing acts on a node the read may replace (`#2540`: the labels list,
    read after the first timeline read, redrew the row the long press held). Failing, it names `what` and the reads
    still out, at the hang backstop."""
    try:
        page.evaluate(CHANNEL_READS_SETTLED_JS, int(seconds * 1000))
    except Exception as error:  # noqa: BLE001 - name the wait, whatever stopped it
        raise AssertionError(f"waiting for {what}: {str(error).splitlines()[0]}") from None


# --- a walk's setup: open, sign in, first rows (`#2569 walk-boot-signin-stall`) ---------------------------------------

SCREEN_STATE_JS = """() => ({ ready: document.readyState,
  screens: [...document.querySelectorAll('.screen')].filter((s) => !s.hidden).map((s) => s.id),
  scripts: document.scripts.length })"""
WELCOME_OR_MAIN_JS = ("() => !document.getElementById('screen-welcome').hidden"
                      " || !document.getElementById('screen-main').hidden")
WELCOME_SHOWN_JS = "() => !document.getElementById('screen-welcome').hidden"
MAIN_SHOWN_JS = "() => !document.getElementById('screen-main').hidden"


class SetupWatch:
    """What a page did while a walk set it up: its page errors, console errors, failed requests, the answers to its
    document, script and stylesheet requests (and any answer of 400 or more), and a crash. Made BEFORE the page is
    opened, so its first requests are seen. A setup wait that never comes then fails naming the page's state and what
    it did, not with a bare timeout: in an owner gate a walk sat 120 s on a page whose sign-in never rendered, its page
    errors collected but checked only after the walk, and no failed request noted (`#2569`)."""

    def __init__(self, page: Page) -> None:
        self._page = page
        self._started = time.monotonic()
        self._lines: list[str] = []
        page.on("pageerror", self._page_error)
        page.on("console", self._console)
        page.on("requestfailed", self._request_failed)
        page.on("response", self._response)
        page.on("crash", self._crashed)

    def _note(self, text: str) -> None:
        self._lines.append(f"+{time.monotonic() - self._started:.1f}s {text}")

    def _page_error(self, error: Error) -> None:
        self._note(f"page error: {error}")

    def _console(self, message: ConsoleMessage) -> None:
        if message.type == "error":
            self._note(f"console error: {message.text}")

    def _request_failed(self, request: Request) -> None:
        self._note(f"request failed: {request.method} {_path(request.url)} ({request.failure})")

    def _response(self, response: Response) -> None:
        if response.request.resource_type in ("document", "script", "stylesheet") or response.status >= 400:
            self._note(f"{response.status} for {response.request.resource_type} {_path(response.url)}")

    def _crashed(self, _page: Page) -> None:
        self._note("the page crashed")

    def report(self) -> str:
        """The page's state now, and what it did while it was set up."""
        try:
            state = str(self._page.evaluate(SCREEN_STATE_JS))
        except Exception as error:  # noqa: BLE001 - a page that cannot answer is itself the news
            state = f"unreadable ({error})"
        seen = "; ".join(self._lines[-24:]) if self._lines else "nothing"
        return f"page state {state}; what the page did: {seen}"

    def wait(self, expression: str, what: str, *, seconds: float | None = None) -> None:
        """Wait for a page-side condition under the hang backstop; failing, name it and what the page did."""
        from playwright.sync_api import TimeoutError as PlaywrightTimeoutError

        limit = HANG_BACKSTOP_MS / 1000 if seconds is None else seconds
        try:
            self._page.wait_for_function(expression, timeout=limit * 1000)
        except PlaywrightTimeoutError:
            raise AssertionError(f"waiting for {what}: still not there after the hang backstop ({limit:g}s); "
                                 f"{self.report()}") from None

    def wait_for(self, selector: str, what: str, *, seconds: float | None = None) -> None:
        """Wait for `selector` to be visible under the hang backstop; failing, name it and what the page did."""
        from playwright.sync_api import TimeoutError as PlaywrightTimeoutError

        limit = HANG_BACKSTOP_MS / 1000 if seconds is None else seconds
        try:
            self._page.wait_for_selector(selector, state="visible", timeout=limit * 1000)
        except PlaywrightTimeoutError:
            raise AssertionError(f"waiting for {what} ({selector}): still not visible after the hang backstop "
                                 f"({limit:g}s); {self.report()}") from None


def _path(url: str) -> str:
    """A request's path and query, without the walk's host and port."""
    from urllib.parse import urlsplit

    parts = urlsplit(url)
    return parts.path + (f"?{parts.query}" if parts.query else "")


def sign_in(page: Page, token: str, watch: SetupWatch, *, ready: str | None = None, ready_what: str = "") -> None:
    """The walks' common sign-in, on a page already opened: the sign-in field, the token saved, the first-run Welcome
    passed where it shows, the main screen, then `ready` (a selector) when given. Each step waits on its condition
    under the hang backstop and, failing, names the page's state and what it did (`watch`). It replaces a sign-in
    whose Welcome check was a 3 s clock swallowed on a timeout, which under load could skip a Welcome that came late."""
    watch.wait_for("#api-token", "the sign-in field")
    page.fill("#api-token", token)
    page.click("#save-token")
    pass_welcome(page, watch, "the Welcome or main screen after signing in")
    if ready:
        watch.wait_for(ready, ready_what or ready)


def pass_welcome(page: Page, watch: SetupWatch, what: str = "the Welcome or main screen") -> None:
    """The first-run Welcome, which shows on some loads and not on others (`#2569`): race the two real outcomes, the
    Welcome or the main screen, whichever shows first, under the hang backstop, then press Start on the Welcome and
    wait for the main screen. Not a probe with a clock: a load with no Welcome meets the main screen at once and never
    sits, and a Welcome that comes late is still met. It replaces a 3 s "is the Welcome shown?" probe swallowed on a
    timeout, which under load skipped a late Welcome and left the walk stuck behind it."""
    watch.wait(WELCOME_OR_MAIN_JS, what)
    if page.evaluate(WELCOME_SHOWN_JS):
        page.click("#welcome-start")
    watch.wait(MAIN_SHOWN_JS, "the main screen")


SIGNIN_WELCOME_OR_MAIN_JS = ("() => !document.getElementById('screen-signin').hidden"
                             " || !document.getElementById('screen-welcome').hidden"
                             " || !document.getElementById('screen-main').hidden")


def enter_main(page: Page, watch: SetupWatch, *, ready: str | None = None, ready_what: str = "") -> None:
    """A load with the token already kept (`#2569`): the first-run Welcome passed where it shows, the main screen,
    then `ready` (a selector) when given. Each step waits on its condition under the hang backstop, as `sign_in`'s do.
    It replaces a Welcome check that was a short clock swallowed on a timeout."""
    pass_welcome(page, watch)
    if ready:
        watch.wait_for(ready, ready_what or ready)


def sign_in_if_asked(page: Page, token: str, watch: SetupWatch, *, ready: str | None = None, ready_what: str = "") -> None:
    """A load that may or may not ask for the token (`#2569`): wait for the sign-in, Welcome or main screen under the
    hang backstop, then sign in if it asked, or pass the Welcome if not. It replaces an `is_visible()` check of the
    sign-in field right after the load, which a slow boot answers "no" before the field is drawn."""
    watch.wait(SIGNIN_WELCOME_OR_MAIN_JS, "the sign-in, Welcome or main screen")
    if page.evaluate("() => !document.getElementById('screen-signin').hidden"):
        sign_in(page, token, watch, ready=ready, ready_what=ready_what)
    else:
        enter_main(page, watch, ready=ready, ready_what=ready_what)


def _log_tail(log: Path, lines: int = 20) -> str:
    """The last `lines` lines of a server's log, for a failure to quote; what it says when the log cannot be read."""
    try:
        text = log.read_text(errors="replace")
    except OSError as error:
        return f"(its log {log} could not be read: {error})"
    tail = text.strip().splitlines()[-lines:]
    return "\n".join(tail) if tail else "(its log is empty)"


def wait_for_server(server: subprocess.Popen[bytes], probe: Callable[[], object], log: Path,
                    what: str = "the server") -> None:
    """A server this walk started (`#2569`): wait for `probe` to answer, under the hang backstop. If the process exits
    first, fail at once naming its exit code. Either way a failure quotes the tail of its log (the server's stdout and
    stderr, kept in the walk's temp dir rather than sent to /dev/null), so "did not come up" says why. It replaces a
    fixed 30 s loop that never looked at the process: a server that died at once was waited out and left unexplained."""
    deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
    while True:
        code = server.poll()
        if code is not None:
            raise AssertionError(f"{what} exited with {code} before it answered; its log ends:\n{_log_tail(log)}")
        try:
            probe()
            return
        except Exception:  # noqa: BLE001 - not answering yet: poll the process again
            if time.monotonic() >= deadline:
                raise AssertionError(f"{what} did not answer within the hang backstop ({HANG_BACKSTOP_MS // 1000} s); "
                                     f"its log ends:\n{_log_tail(log)}") from None
            time.sleep(0.25)


def wait_for_fixture(server: subprocess.Popen[bytes], log: Path, ready: Callable[[], bool], what: str, *,
                     detail: Callable[[], object] | None = None) -> None:
    """The server this walk started reaching a state the walk seeded (`#2569`), such as documents registered from a
    posted message: poll `ready` every half second under the hang backstop. If the process exits first, fail at once,
    quoting its log. If the backstop passes, name `what`, the walk's `detail` (what it last saw) and the log's tail.
    It replaces a fixed 30 s loop over the same condition, which at load could run out before the server caught up."""
    deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
    while True:
        code = server.poll()
        if code is not None:
            raise AssertionError(f"the server exited with {code} while waiting for {what}; its log ends:\n"
                                 f"{_log_tail(log)}")
        if ready():
            return
        if time.monotonic() >= deadline:
            seen = f"; it last saw {detail()}" if detail is not None else ""
            raise AssertionError(f"waiting for {what}: not there after the hang backstop ({HANG_BACKSTOP_MS // 1000} s)"
                                 f"{seen}; the server's log ends:\n{_log_tail(log)}")
        time.sleep(0.5)
