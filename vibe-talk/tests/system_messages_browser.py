#!/usr/bin/env python3
"""The system-messages toggle shows infrastructure where it stands (`#3469`).

`#3469 system-messages-page`, against the REAL server (the release binary,
`--fake-discord` as its only fake, a throwaway store and message cache in
`browser_scratch`). The walk seeds a genuine weekly definition thread through
the test-only fake-seed route — its root's whole text is the fixed weekly
title, with a request and an answer under it, between ordinary messages and
beside an ordinary thread that really owes the reader a reply. Nobody here
stamps anything: the server classes the thread from its title, and the walk
checks the server's own answers before a browser opens, hidden without the
flag and stamped with it, so a page claim can't pass on a fixture that handed
the rows over either way.

Then the page. The thread is absent by default and no read asked for it; the
synced switch in Settings' Messages section refetches with
`include_system=true`, and the thread stands in Main between the messages it
was seeded between, marked System, at full strength beside a Done row that
really dims, with no Done button and no unread of its own while the ordinary
thread keeps its one. All shows the whole exchange where it stands and the
thread list cards it the same way. Hiding removes it whole and showing it
again is another flagged read, because the page never held it in between.
Row counts follow the rows, as the server's do; unread never includes the
thread in either state, which is the count claim that matters.

An older server gets its own context: route interception fetches the real
client-config and drops `system_messages_supported`, so every other byte
is the server's. A live page gets one too, since the rest of the walk says
delivery is off and a stream's replay would move the unread it judges;
ingest gives that page a real stream, and hiding there is judged by route
beside its reset read, because the pins and the replacement stream go out
synchronously and only then does the reset queue behind them. The kept choice is on by then, and the switch still
stands disabled and unticked, saying why beside it, sending no flagged read
and leaving the choice on the server for a server that can act on it. The
rows aren't judged there, because this server still filters what an older
one couldn't class at all.

`--screenshots DIR` is the ungated evidence instead of the walk: phone and
desktop, light and dark, each with the switch on in Messages and the shown
thread in All — eight stills, every state asserted, and the chip checked
inside the viewport, before its shutter. The keyboard and Discuss halves of
R16 aren't taken: the switch is a checkbox in Settings and the thread is a
channel row, so neither a keyboard nor the Discuss half-pane changes the
surface being judged. Discuss is a named residual rather than a claim:
it excludes system traffic always, but its covers line now counts what
it left out, and no still here shows that line. BUILD.txt names the
assets the live shell served and refuses to name a
commit for a `--binary` from elsewhere (`reader_bar_browser.py`).

Condition waits only, with `browser_waits.hot_host_timeouts` on every
context; the hang backstop reports a hang and budgets nothing.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import time
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import browser_scratch
import browser_waits
from documents_browser import HANG_BACKSTOP_MS, READ_TOKEN, ROOT, WRITE_TOKEN, call, check, free_port

if TYPE_CHECKING:
    from playwright.sync_api import Browser, Page, Request, Route

CHANNEL = "100000000000000301"
WEEKLY = "weekly-3469"
REAL = "real-3469"
TITLE = "vibe-talk glossary definitions, week of 2026-12-21"
BEFORE = "The deploy notes are ready for a look."
REQUEST = "What does kvm mean in this channel? A short definition is enough."
ANSWER = "kvm is the kernel virtual machine, the hypervisor these hosts run their guests on."
AFTER = "The deploy finished cleanly, and the queue is moving again."
QUESTION = "A real question about the gate queue and its oldest waiting lane."
REPLY = "The oldest lane is waiting on a review, not on capacity."
WEEKLY_WORDS = (TITLE, REQUEST, ANSWER)
KEY = "vibe-talk.voice.show-system-messages"
WHY = ("Unavailable: this server doesn't understand system messages yet, "
       "so its own threads stay in the feed.")

Json = dict[str, object]
Row = dict[str, object]


class Server:
    """One throwaway real server with `--fake-discord`, the weekly thread seeded."""

    def __init__(self, work: Path, binary: Path) -> None:
        port = free_port()
        self.base = f"http://127.0.0.1:{port}"
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "system-messages-bot-token-never-sent"\n'
            # Live delivery on, through ingest rather than a poller (`#3469`
            # review). Without it the page attaches no stream at all, so the
            # walk couldn't judge the replacement a toggle starts, and a
            # poller's own reads move the unread state this walk judges.
            '[ingest]\ntoken = "system-messages-ingest-token-0000"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n')
        self.log = work / "server.log"
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log.open("wb"), stderr=subprocess.STDOUT)
        browser_waits.wait_for_server(
            self.process, lambda: call(self.base, "GET", "/healthz", READ_TOKEN), self.log)
        now = int(time.time() * 1000)
        # Minutes apart and recent, so nothing combines, the serving cache holds
        # the lot, and the page opens with the seeded stretch at its foot. No
        # owner account is configured and nobody here is the owner, since an
        # owner reply would surface the weekly thread for good.
        self.ids: dict[str, str] = {}
        self.ids["before"] = self.seed({"author": "ada", "text": BEFORE,
                                        "at_ms": now - 50 * 60_000})
        self.ids["weekly"] = self.seed(
            {"author": "vibe-talk", "text": TITLE, "at_ms": now - 40 * 60_000,
             "thread_id": WEEKLY, "thread_root": True, "reply_count": 0})
        self.ids["request"] = self.seed(
            {"author": "vibe-talk", "text": REQUEST, "at_ms": now - 39 * 60_000,
             "thread_id": WEEKLY, "thread_root": False,
             "root_message_id": self.ids["weekly"]})
        self.ids["answer"] = self.seed(
            {"author": "glossary-bot", "text": ANSWER, "at_ms": now - 38 * 60_000,
             "thread_id": WEEKLY, "thread_root": False,
             "root_message_id": self.ids["weekly"]})
        self.ids["after"] = self.seed({"author": "ada", "text": AFTER,
                                       "at_ms": now - 30 * 60_000})
        self.ids["question"] = self.seed(
            {"author": "ben", "text": QUESTION, "at_ms": now - 20 * 60_000,
             "thread_id": REAL, "thread_root": True, "reply_count": 0})
        self.ids["reply"] = self.seed(
            {"author": "ada", "text": REPLY, "at_ms": now - 19 * 60_000,
             "thread_id": REAL, "thread_root": False,
             "root_message_id": self.ids["question"]})
        # Untagged write-token reads bring the channel into the server's copy
        # behind their dated or pending answers (`timeline` re-issues those),
        # thread replies included, before a page's cache-first read asks.
        for query in ("view=main&limit=50", "view=flat&limit=50", "view=threads&limit=50",
                      f"view=thread&thread_id={WEEKLY}&limit=50&include_system=true",
                      f"view=thread&thread_id={REAL}&limit=50"):
            self.timeline(query)

    def seed(self, body: Json) -> str:
        answer = call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/fake-seed",
                      WRITE_TOKEN, body)
        return str(answer["id"])

    def timeline(self, query: str) -> Json:
        """One untagged timeline read, consumed as the page consumes it.

        Copied from `open_thread_browser.py`: the server answers the copy or
        pending at once and reads upstream behind it, so the same read is
        re-issued while it's `older_pending` or answers empty and dated. The
        hang backstop only ends the wait, on the last answer read.
        """
        deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
        while True:
            page = call(self.base, "GET",
                        f"/api/v1/channels/{CHANNEL}/timeline?{query}", WRITE_TOKEN)
            pending = bool(page.get("older_pending")) or (
                bool(page.get("refresh_failed"))
                and not page.get("messages") and not page.get("threads"))
            if not pending or time.monotonic() >= deadline:
                return page
            time.sleep(0.05)

    def setting(self) -> object:
        """The synced choice as the server holds it, or None where it holds none."""
        document = call(self.base, "GET", "/api/v1/client-settings", WRITE_TOKEN)
        entries = cast(list[Json], document.get("settings") or [])
        held = [entry.get("value") for entry in entries if entry.get("key") == KEY]
        return held[0] if held else None

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)


def messages_of(page: Json) -> list[Json]:
    return cast(list[Json], page.get("messages") or [])


def texts_of(page: Json) -> list[str]:
    return [str(message.get("content", "")) for message in messages_of(page)]


def summary_of(page: Json) -> Json:
    summary = page.get("channel_summary")
    check(isinstance(summary, dict), f"the answer carries no channel summary: {page}")
    return cast(Json, summary)


def served_until(holds: Callable[[], bool], why: str) -> None:
    """Poll a served condition; the backstop only reports a hang."""
    deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
    while not holds():
        check(time.monotonic() < deadline, f"waiting for {why}: still false at the hang backstop")
        time.sleep(0.05)


def check_server(server: Server) -> None:
    """The server's own answers first, before any browser judges the page."""
    config = call(server.base, "GET", "/api/v1/client-config", WRITE_TOKEN)
    check(config.get("system_messages_supported") is True,
          f"client-config doesn't claim system messages: {config.get('system_messages_supported')!r}")
    # The seeded thread may still stand behind a dated copy the setup's reads
    # left; re-reading is what lands it. Only its arrival is waited for, since
    # everything asserted below would mean nothing if the wait proved it.
    served_until(
        lambda: TITLE in texts_of(server.timeline("view=main&limit=50&include_system=true"))
        and ANSWER in texts_of(server.timeline("view=flat&limit=50&include_system=true"))
        and len(cast(list[Json],
                     server.timeline("view=threads&limit=50&include_system=true")
                     .get("threads") or [])) >= 2,
        "the seeded weekly thread to be served when asked for")

    for view in ("main", "flat"):
        hidden = server.timeline(f"view={view}&limit=50")
        leaked = [text for text in texts_of(hidden) if text in WEEKLY_WORDS]
        check(not leaked, f"{view} leaked the weekly thread unasked: {leaked}")
        check(BEFORE in texts_of(hidden) and QUESTION in texts_of(hidden),
              f"{view} hid ordinary work beside the thread: {texts_of(hidden)}")
        shown = server.timeline(f"view={view}&limit=50&include_system=true")
        stamped = [message for message in messages_of(shown)
                   if str(message.get("content", "")) in WEEKLY_WORDS]
        expected = 1 if view == "main" else 3
        check(len(stamped) == expected,
              f"{view} shows {len(stamped)} weekly rows, not {expected}: {texts_of(shown)}")
        for message in stamped:
            check(message.get("system") == {"kind": "glossary_definitions", "source": "title"},
                  f"{view} didn't stamp {message.get('content')!r} from its title: {message}")
            thread = cast(Json, message.get("thread") or {})
            check(thread.get("system") == message.get("system"),
                  f"{view}'s thread record carries another stamp: {thread}")
            check("unread_count" not in thread and "root_done" not in thread,
                  f"{view} gave infrastructure a read fact: {thread}")
            check("noise" not in message, f"{view} called infrastructure noise: {message}")
        # Where it stands, in the server's own order.
        ours = [text for text in texts_of(shown)
                if text in (*WEEKLY_WORDS, BEFORE, AFTER, QUESTION)]
        wanted = ([BEFORE, TITLE, AFTER, QUESTION] if view == "main"
                  else [BEFORE, TITLE, REQUEST, ANSWER, AFTER, QUESTION])
        check(ours == wanted, f"{view} doesn't stand the thread where it was seeded: {ours}")

    hidden = server.timeline("view=threads&limit=50")
    shown = server.timeline("view=threads&limit=50&include_system=true")
    hidden_ids = [str(thread.get("id")) for thread in cast(list[Json], hidden.get("threads") or [])]
    shown_threads = cast(list[Json], shown.get("threads") or [])
    check(WEEKLY not in hidden_ids and REAL in hidden_ids,
          f"the hidden thread list is {hidden_ids}")
    weekly = [thread for thread in shown_threads if thread.get("id") == WEEKLY]
    check(len(weekly) == 1 and isinstance(weekly[0].get("system"), dict),
          f"the shown list doesn't card the weekly thread once, stamped: {shown_threads}")
    check("unread_count" not in weekly[0] and "root_done" not in weekly[0],
          f"the weekly card carries a read fact: {weekly[0]}")
    check(summary_of(hidden).get("unread_reply_count") == 1
          and summary_of(shown).get("unread_reply_count") == 1,
          "showing infrastructure changed the unread sum: "
          f"{summary_of(hidden)} {summary_of(shown)}")
    check(cast(int, summary_of(shown)["thread_count"])
          == cast(int, summary_of(hidden)["thread_count"]) + 1,
          f"the thread count didn't follow its rows: {summary_of(hidden)} {summary_of(shown)}")
    print("server: the weekly thread hidden unasked in Main, All and the list, stamped "
          "glossary_definitions by title when asked for, standing where it was seeded, "
          "with no read fact and the unread sum at one either way")


def until(page: Page, script: str, why: str) -> None:
    browser_waits.wait_until(page, script, why)


def new_page(browser: Browser, width: int, height: int, touch: bool,
             scheme: Literal["light", "dark", "no-preference"] = "no-preference",
             older: bool = False, live: bool = False) -> tuple[Page, list[str], list[str]]:
    ctx = browser.new_context(viewport={"width": width, "height": height},
                              has_touch=touch, is_mobile=touch, color_scheme=scheme,
                              device_scale_factor=2.625 if touch else 1)
    browser_waits.hot_host_timeouts(ctx)
    page = ctx.new_page()
    browser_waits.hot_host_timeouts(page)
    requests: list[str] = []
    errors: list[str] = []

    def record(request: Request) -> None:
        requests.append(f"{request.method} {request.url}")

    page.on("request", record)
    page.on("pageerror", lambda error: errors.append(str(error)))
    if older or not live:
        def adjusted_config(route: Route) -> None:
            """The real config with fields dropped or quieted, every other byte the server's.

            An older server doesn't name the capability. The rest of the walk
            says live delivery is off, as this server said before ingest gave
            the stream page one to attach: a stream's replay folds the seeded
            reply in and moves the unread state the walk judges, so the
            replacement gets a page of its own rather than a weaker walk.
            """
            response = route.fetch()
            try:
                body: object = response.json()
            except ValueError:
                route.fulfill(response=response)
                return
            if isinstance(body, dict):
                if older:
                    body.pop("system_messages_supported", None)
                if not live:
                    body["live_delivery"] = "off"
                    for provider in body.get("providers") or []:
                        if isinstance(provider, dict):
                            provider["live_delivery"] = "off"
                route.fulfill(response=response, json=body)
            else:
                route.fulfill(response=response)

        page.route("**/api/v1/client-config", adjusted_config)
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)});"
        " localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    return page, requests, errors


# Every row of one list as the reader meets it: identity, the marks, the chip,
# how far it recedes, its controls and its words. `--row-opacity` is read
# beside the drawn opacity, because some rows draw their depth as a veil
# rather than on the row itself.
ROWS_JS = """(list) => [...document.getElementById(list).children].map((li) => {
  const chip = li.querySelector('.system-chip');
  const done = li.querySelector('.done-button');
  const style = getComputedStyle(li);
  const rect = chip ? chip.getBoundingClientRect() : null;
  return {id: li.getAttribute('data-id'), system: li.getAttribute('data-system'),
    archived: li.getAttribute('data-archived'), noise: li.getAttribute('data-noise'),
    unreadReplies: li.getAttribute('data-unread-replies'),
    unread: li.hasAttribute('data-unread'), threadRead: li.hasAttribute('data-thread-read'),
    visible: li.checkVisibility(), opacity: style.opacity, filter: style.filter,
    rowOpacity: style.getPropertyValue('--row-opacity').trim(),
    rowGrey: style.getPropertyValue('--row-grey').trim(),
    chip: chip ? {words: chip.textContent, hidden: chip.hidden, visible: chip.checkVisibility(),
                  title: chip.getAttribute('title'),
                  top: rect.top, bottom: rect.bottom, left: rect.left, right: rect.right} : null,
    done: done ? done.checkVisibility() : null, text: li.innerText};
})"""


def rows(page: Page, list_id: str = "discord-log") -> list[Row]:
    return cast(list[Row], page.evaluate(ROWS_JS, list_id))


def row_of(page: Page, row_id: str, list_id: str = "discord-log") -> Row:
    found = [row for row in rows(page, list_id) if row.get("id") == row_id]
    check(len(found) == 1, f"{list_id} holds {len(found)} rows for {row_id}, not one")
    return found[0]


def summary_count(page: Page) -> int:
    words = str(page.evaluate("() => document.getElementById('channel-summary').innerText"))
    found = re.search(r"(\d+)\s+MESSAGES", words)
    check(found is not None, f"the channel summary counts nothing: {words!r}")
    return int(cast(re.Match[str], found).group(1))


def check_system_row(row: Row, where: str) -> None:
    """Marked in words, at full strength, and nobody's to do."""
    check(row["system"] == "true" and row["visible"] is True,
          f"{where}: the row isn't standing as system: {row}")
    chip = cast(Json, row["chip"] or {})
    check(chip.get("words") == "System" and chip.get("visible") is True
          and "glossary_definitions" in str(chip.get("title")),
          f"{where}: the chip doesn't say System, with its kind: {chip}")
    check(row["archived"] != "true" and row["noise"] != "true"
          and row["unreadReplies"] is None and row["unread"] is False,
          f"{where}: infrastructure carries a read state: {row}")
    check(row["opacity"] == "1" and row["filter"] == "none"
          and row["rowOpacity"] in ("", "1") and row["rowGrey"] in ("", "0"),
          f"{where}: infrastructure is dimmed, which already means read: {row}")
    check("unread" not in str(row["text"]),
          f"{where}: the row counts infrastructure as unread: {row['text']!r}")


def check_clean(page: Page, errors: list[str], where: str) -> None:
    check(bool(page.evaluate("() => document.getElementById('error-wrap').hidden")),
          f"{where}: the error banner stands: {page.text_content('#error-wrap')!r}")
    check(not errors, f"{where}: the page threw: {errors}")


def open_view(page: Page, server: Server, view: str, standing: str, what: str) -> None:
    page.goto(f"{server.base}/?c={CHANNEL}&v={view}", wait_until="load")
    until(page, standing, what)


def main_standing(server: Server, weekly: bool) -> str:
    """Main drawn whole: the seeded ordinary rows, and the weekly root as asked."""
    ids = [server.ids[name] for name in ("before", "after", "question")]
    held = " && ".join(
        f"document.querySelector('#discord-log > li[data-id={json.dumps(i)}]')" for i in ids)
    root = f"document.querySelector('#discord-log > li[data-id={json.dumps(server.ids['weekly'])}]')"
    return (f"() => document.getElementById('thread-select').value === 'main' && {held}"
            f" && {'!!' if weekly else '!'}({root})"
            " && /\\d+ MESSAGES/.test(document.getElementById('channel-summary').innerText)")


def open_messages(page: Page) -> Json:
    """Settings' Messages section, with the switch scrolled into what the reader sees."""
    page.click("#open-settings")
    until(page, "() => !document.getElementById('screen-settings').hidden",
          "Settings did not open")
    if page.get_attribute("#fold-settings-messages", "aria-expanded") != "true":
        page.click("#fold-settings-messages")
    page.wait_for_selector("#show-system-messages", state="visible")
    page.locator("#show-system-messages").scroll_into_view_if_needed()
    page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
    return cast(Json, page.evaluate(
        """() => { const t = document.getElementById('show-system-messages');
          const why = document.getElementById('system-messages-unavailable');
          const r = t.getBoundingClientRect();
          return {checked: t.checked, disabled: t.disabled,
            label: t.closest('label') ? t.closest('label').innerText.trim() : '',
            section: t.closest('.settings-section') ? t.closest('.settings-section').id : '',
            describedBy: t.getAttribute('aria-describedby'),
            whyHidden: why.hidden, whyWords: why.textContent, whyVisible: why.checkVisibility(),
            top: r.top, bottom: r.bottom, height: window.innerHeight,
            kept: localStorage.getItem('vibe-talk.voice.show-system-messages')}; }"""))


def move_switch(page: Page, on: bool) -> None:
    """Move the switch the way a finger does, and close Settings behind it."""
    page.set_checked("#show-system-messages", on)
    said = ("system messages are shown where they stand." if on
            else "system messages are hidden.")
    until(page, f"() => document.getElementById('show-system-messages').checked === {json.dumps(on)}"
                f" && localStorage.getItem({json.dumps(KEY)}) === {json.dumps('1' if on else '0')}"
                f" && document.getElementById('status').textContent === {json.dumps(said)}",
          f"the switch didn't take {on} and say so")
    page.click("#close-settings")
    until(page, "() => document.getElementById('screen-settings').hidden",
          "Settings did not close")


def timeline_reads(requests: list[str]) -> list[str]:
    return [request for request in requests if "/timeline?" in request]


def check_hiding_asked_nothing(sent: list[str], *, stream: bool) -> None:
    """Nothing the toggle sent asked for system traffic, in either half of it.

    Judged around the hiding's own reset read, not from a snapshot taken
    before the switch moved (`#3469` review). The channel polls every 45
    seconds, a hot host's walk crosses that easily, and a poll that fired
    while the switch still stood on asked flagged quite rightly; a
    stream-reset read carries the same reason, but this walk creates no
    replay gap for one. The toggle's own requests don't all stand behind
    the reset, though, which is what an earlier version of this check
    claimed. The page reads the pins and starts the replacement stream
    synchronously, and only then queues the reset behind any poll already
    out, so two of the requests most worth checking stand before it.
    They're judged by route instead. Playwright records requests as they
    go out and the client applies the flag when it issues a read, so
    anything flagged rightly before the toggle stands earlier, and the
    last of each before the reset is the toggle's own, or a reconnect
    carrying the flag it captured at start. Naming the channel keeps the
    watch-all stream out, and the trailing group is what separates the
    pins from the thread pins and the pinned threads. Only the live page
    has a stream to judge; the rest of the walk says delivery is off.
    """
    reset = next((at for at, r in enumerate(sent)
                  if "/timeline?" in r and "reason=reset" in r), None)
    check(reset is not None, f"hiding sent no reset read: {sent}")
    before = sent[:cast(int, reset)]
    if stream:
        streams = [r for r in before if f"/api/v1/channels/{CHANNEL}/stream" in r]
        check(bool(streams) and "include_system" not in streams[-1],
              f"hiding started no unflagged replacement stream: {sent}")
    pins = [r for r in before if re.search(rf"/api/v1/channels/{CHANNEL}/pins(\?|$)", r)]
    check(bool(pins) and "include_system" not in pins[-1],
          f"hiding read no unflagged pins: {sent}")
    check(not [r for r in sent[cast(int, reset):] if "include_system" in r],
          f"hiding still asked for system traffic: {sent[cast(int, reset):]}")


def walk(browser: Browser, server: Server) -> None:
    page, requests, errors = new_page(browser, 412, 915, touch=True)
    ids = server.ids

    # Hidden by default, and hidden by the server rather than by this page:
    # nothing here asked for the thread, so there's nothing to unhide.
    open_view(page, server, "main", main_standing(server, weekly=False),
              "Main did not open on the ordinary rows alone")
    check(not [r for r in requests if "include_system" in r],
          f"a read asked for system traffic while the switch was off: {requests}")
    check(not [row for row in rows(page) if row["system"] == "true"],
          "a system row stands by default")
    options = cast(list[list[str]], page.evaluate(
        "() => [...document.getElementById('thread-select').options]"
        ".map((o) => [o.value, o.textContent])"))
    check(f"thread:{WEEKLY}" not in [value for value, _ in options]
          and f"thread:{REAL}" in [value for value, _ in options],
          f"the picker offers {options}")
    hidden_count = summary_count(page)
    # The stream attaches beside the first read, so the thread's unread
    # can land a moment after its rows; wait on the condition itself.
    until(page, f"() => document.querySelector('#discord-log > li[data-id={json.dumps(ids['question'])}]')"
                "?.getAttribute('data-unread-replies') === '1'",
          "fixture: the ordinary thread doesn't owe its reply")

    # A Done row first, so undimmed is judged against a row that really dims
    # in this browser rather than against a stylesheet nobody applied. The
    # selection moves off it afterwards, since a selected read row comes all
    # the way back by design.
    page.locator(f"#discord-log > li[data-id={json.dumps(ids['before'])}] .done-button").first.click()
    until(page, f"() => document.querySelector('#discord-log > li[data-id={json.dumps(ids['before'])}]')"
                ".getAttribute('data-archived') === 'true'",
          "Done didn't archive the ordinary row")
    page.locator(f"#discord-log > li[data-id={json.dumps(ids['question'])}]").click()
    until(page, f"() => !document.querySelector('#discord-log > li[data-id={json.dumps(ids['before'])}]')"
                ".hasAttribute('data-selected')",
          "the selection didn't leave the Done row")
    dimmed = row_of(page, ids["before"])
    check(dimmed["archived"] == "true"
          and (dimmed["opacity"] != "1" or dimmed["rowOpacity"] not in ("", "1")),
          f"fixture: a Done row doesn't dim here, so undimmed proves nothing: {dimmed}")

    # The switch, in Messages, live on a server that understands it.
    switch = open_messages(page)
    check(switch["label"] == "Show system messages"
          and switch["section"] == "settings-messages"
          and switch["checked"] is False and switch["disabled"] is False
          and switch["whyHidden"] is True,
          f"the switch doesn't stand live and off in Messages: {switch}")
    reads = len(timeline_reads(requests))
    move_switch(page, True)
    until(page, main_standing(server, weekly=True),
          "the weekly thread did not come back in Main")
    sent = timeline_reads(requests)[reads:]
    check(any("reason=reset&include_system=true" in read for read in sent),
          f"showing wasn't a flagged reset read: {sent}")
    served_until(lambda: server.setting() == "1", "the choice to reach the server")

    # Where it stands, marked, undimmed, and counted as a row but never as work.
    ours = [str(row["id"]) for row in rows(page) if row["id"] in ids.values()]
    check(ours == [ids[name] for name in ("before", "weekly", "after", "question")],
          f"Main doesn't stand the thread where it was seeded: {ours}")
    weekly = row_of(page, ids["weekly"])
    check_system_row(weekly, "Main")
    check(weekly["done"] is not True, f"Main still offers Done on infrastructure: {weekly}")
    check(TITLE in str(weekly["text"]) and "2 replies" in str(weekly["text"]),
          f"the replies themselves went uncounted: {weekly['text']!r}")
    check(row_of(page, ids["before"])["archived"] == "true",
          "the refetch lost the reader's Done")
    real = row_of(page, ids["question"])
    check(real["unreadReplies"] == "1" and "1 unread" in str(real["text"]),
          f"the ordinary thread lost its unread beside the weekly one: {real}")
    check(summary_count(page) == hidden_count + 1,
          f"Main's row count didn't follow its rows: {hidden_count} then {summary_count(page)}")
    options = cast(list[list[str]], page.evaluate(
        "() => [...document.getElementById('thread-select').options]"
        ".map((o) => [o.value, o.textContent])"))
    offered = [words for value, words in options if value == f"thread:{WEEKLY}"]
    check(len(offered) == 1 and "System" in offered[0] and "unread" not in offered[0],
          f"the picker doesn't offer the weekly thread once, as system: {options}")
    check_clean(page, errors, "Main shown")

    # All, on a fresh load: the synced choice is already in force, and the
    # whole exchange stands in order, every row marked.
    open_view(page, server, "flat",
              f"() => document.getElementById('thread-select').value === 'flat'"
              f" && !!document.querySelector('#discord-log > li[data-id={json.dumps(ids['answer'])}]')",
              "All did not open on the whole exchange")
    ours = [str(row["id"]) for row in rows(page) if row["id"] in ids.values()]
    check(ours == [ids[name] for name in
                   ("before", "weekly", "request", "answer", "after", "question", "reply")],
          f"All doesn't stand the exchange where it happened: {ours}")
    for name in ("weekly", "request", "answer"):
        check_system_row(row_of(page, ids[name]), f"All ({name})")

    # The thread list cards it the same way, beside the thread that owes one.
    open_view(page, server, "threads",
              f"() => [...document.querySelectorAll('#side-cards > li')]"
              f".some((li) => li.getAttribute('data-id') === {json.dumps(WEEKLY)}"
              " && li.checkVisibility())",
              "the thread list did not card the weekly thread")
    card = row_of(page, WEEKLY, "side-cards")
    check_system_row(card, "the thread list")
    check(card["threadRead"] is False and "2 replies" in str(card["text"]),
          f"the weekly card was drawn read, or lost its replies: {card}")
    real_card = row_of(page, REAL, "side-cards")
    check("1 unread" in str(real_card["text"]),
          f"the ordinary card lost its unread: {real_card}")
    check_clean(page, errors, "the thread list")

    # Hiding removes it whole, on reads that don't ask again.
    open_view(page, server, "main", main_standing(server, weekly=True),
              "Main did not come back with the thread")
    switch = open_messages(page)
    check(switch["checked"] is True and switch["disabled"] is False,
          f"the switch didn't keep the choice across loads: {switch}")
    reads = len(requests)
    move_switch(page, False)
    until(page, main_standing(server, weekly=False)
          + f" && document.getElementById('channel-summary').innerText"
            f".includes({json.dumps(f'{hidden_count} MESSAGES')})",
          "hiding left the thread standing, or its count behind")
    check_hiding_asked_nothing(requests[reads:], stream=False)
    check(not [row for row in rows(page) if row["system"] == "true"],
          "hiding left a system row in Main")
    served_until(lambda: server.setting() == "0", "the hiding to reach the server")

    # Showing it again is a real refetch by construction, and it also leaves
    # the kept choice on for the older server below.
    open_messages(page)
    reads = len(timeline_reads(requests))
    move_switch(page, True)
    until(page, main_standing(server, weekly=True), "the thread did not come back again")
    check(any("include_system=true" in read for read in timeline_reads(requests)[reads:]),
          f"showing it again wasn't a flagged read: {timeline_reads(requests)[reads:]}")
    check_system_row(row_of(page, ids["weekly"]), "Main shown again")
    served_until(lambda: server.setting() == "1", "the choice to reach the server again")
    check_clean(page, errors, "the walk")
    page.context.close()

    # An older server: the choice is on and heard, and the switch still can't
    # be used, isn't ticked, and says why where it stands.
    older, older_requests, older_errors = new_page(browser, 412, 915, touch=True, older=True)
    open_view(older, server, "main",
              f"() => !!document.querySelector('#discord-log > li[data-id={json.dumps(ids['question'])}]')"
              f" && localStorage.getItem({json.dumps(KEY)}) === '1'",
              "the older server's page never heard the kept choice")
    switch = open_messages(older)
    check(switch["disabled"] is True and switch["checked"] is False
          and switch["kept"] == "1",
          f"an older server left a live or ticked switch: {switch}")
    check(switch["whyHidden"] is False and switch["whyVisible"] is True
          and switch["whyWords"] == WHY
          and switch["describedBy"] == "system-messages-unavailable",
          f"the disabled switch doesn't say why, read with it: {switch}")
    check(not [r for r in older_requests if "include_system" in r],
          f"the page asked an older server for system traffic: {older_requests}")
    check_clean(older, older_errors, "the older server")
    older.context.close()
    check(server.setting() == "1",
          f"the older server's page overwrote the kept choice: {server.setting()!r}")

    # The replacement stream, on a page of its own (`#3469` review). This
    # server had no live delivery at all, so the walk above couldn't check
    # a stream it never attached, and a regression that flagged the
    # replacement would have passed it whole. Ingest gives this page a real
    # one. Its unread state isn't judged here, because the replay folds the
    # seeded reply in; the rows and the requests are the point.
    live, live_requests, live_errors = new_page(browser, 412, 915, touch=True, live=True)
    open_view(live, server, "main", main_standing(server, weekly=True),
              "the live page did not open on the shown thread")
    streams = [r for r in live_requests if f"/api/v1/channels/{CHANNEL}/stream" in r]
    check(bool(streams) and "include_system=true" in streams[-1],
          f"the live page attached no flagged stream: {live_requests}")
    switch = open_messages(live)
    check(switch["checked"] is True, f"the live page didn't hear the kept choice: {switch}")
    reads = len(live_requests)
    move_switch(live, False)
    until(live, main_standing(server, weekly=False), "hiding left the thread on the live page")
    check_hiding_asked_nothing(live_requests[reads:], stream=True)
    served_until(lambda: server.setting() == "0", "the live hiding to reach the server")
    open_messages(live)
    reads = len(live_requests)
    move_switch(live, True)
    until(live, main_standing(server, weekly=True), "the live page didn't show the thread again")
    streams = [r for r in live_requests[reads:]
               if f"/api/v1/channels/{CHANNEL}/stream" in r]
    check(bool(streams) and "include_system=true" in streams[-1],
          f"showing started no flagged replacement stream: {live_requests[reads:]}")
    served_until(lambda: server.setting() == "1", "the live showing to reach the server")
    check_clean(live, live_errors, "the live page")
    live.context.close()
    print("page: the thread hidden by default with no flagged read, shown from Messages "
          "where it stands in Main, All and the list — System, undimmed, no Done and no "
          "unread beside a thread owing one — hidden whole, refetched, and an older "
          "server's switch disabled, unticked and saying why, the choice kept")


def stills(browser: Browser, server: Server, folder: Path, binary: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    names: list[str] = []
    ids = server.ids
    combos: list[tuple[str, int, int, bool]] = [("phone", 412, 915, True),
                                                ("desktop", 1280, 800, False)]
    for regime, width, height, touch in combos:
        for scheme in ("light", "dark"):
            label = f"{regime}-{scheme}"
            page, _requests, errors = new_page(browser, width, height, touch, scheme)
            open_view(page, server, "main",
                      f"() => !!document.querySelector('#discord-log > li[data-id={json.dumps(ids['question'])}]')"
                      f" && document.documentElement.getAttribute('data-theme') === {json.dumps(scheme)}",
                      f"{label}: Main did not open in {scheme}")
            # The choice is synced, so a later corner may already hold it on.
            # Each corner turns it on for itself all the same — off first where
            # it stands on — so no still shows a state only posed for the camera.
            switch = open_messages(page)
            if switch["checked"] is True:
                move_switch(page, False)
                until(page, main_standing(server, weekly=False),
                      f"{label}: the thread didn't hide before this corner's own turn")
                switch = open_messages(page)
            check(switch["checked"] is False and switch["disabled"] is False
                  and switch["section"] == "settings-messages",
                  f"{label}: the switch doesn't stand live and off in Messages: {switch}")
            page.set_checked("#show-system-messages", True)
            until(page, "() => document.getElementById('show-system-messages').checked"
                        " && document.getElementById('status').textContent"
                        " === 'system messages are shown where they stand.'",
                  f"{label}: the switch didn't take and say so")
            # Centred, not merely in view: the smallest scroll that satisfies
            # the check below leaves the switch as the last line in a desktop
            # frame, clipped by the footer, which isn't the work a still is for.
            page.evaluate("() => document.getElementById('show-system-messages')"
                          ".scrollIntoView({block: 'center'})")
            page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
            shown = cast(Json, page.evaluate(
                """() => { const t = document.getElementById('show-system-messages');
                  const label = t.closest('label'); const r = label.getBoundingClientRect();
                  return {checked: t.checked, disabled: t.disabled, words: label.innerText.trim(),
                    top: r.top, bottom: r.bottom, left: r.left, right: r.right,
                    width: window.innerWidth, height: window.innerHeight}; }"""))
            check(shown["checked"] is True and shown["disabled"] is False
                  and shown["words"] == "Show system messages"
                  and cast(float, shown["top"]) >= 60
                  and cast(float, shown["bottom"]) <= cast(float, shown["height"]) - 60
                  and cast(float, shown["left"]) >= 0
                  and cast(float, shown["right"]) <= cast(float, shown["width"]),
                  f"{label}: the ticked switch isn't whole in the frame: {shown}")
            check_clean(page, errors, f"{label} settings")
            name = f"system-messages-{label}-settings.png"
            page.screenshot(path=str(folder / name))
            names.append(name)
            served_until(lambda: server.setting() == "1",
                         f"{label}'s choice to reach the server")

            # The shown thread in All, scrolled so the whole exchange and the
            # ordinary message under it stand in the frame together.
            open_view(page, server, "flat",
                      f"() => document.getElementById('thread-select').value === 'flat'"
                      f" && !!document.querySelector('#discord-log > li[data-id={json.dumps(ids['answer'])}]')"
                      f" && document.documentElement.getAttribute('data-theme') === {json.dumps(scheme)}",
                      f"{label}: All did not open on the exchange")
            page.evaluate(
                f"() => document.querySelector('#discord-log > li[data-id={json.dumps(ids['weekly'])}]')"
                ".scrollIntoView({block: 'start'})")
            page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
            for row_name in ("weekly", "request", "answer"):
                row = row_of(page, ids[row_name])
                check_system_row(row, f"{label} All ({row_name})")
                chip = cast(Json, row["chip"])
                viewport = cast(Json, page.evaluate(
                    "() => ({width: window.innerWidth, height: window.innerHeight})"))
                check(cast(float, chip["top"]) >= 0
                      and cast(float, chip["bottom"]) <= cast(float, viewport["height"])
                      and cast(float, chip["left"]) >= 0
                      and cast(float, chip["right"]) <= cast(float, viewport["width"]),
                      f"{label}: the {row_name} chip isn't in the frame: {chip} in {viewport}")
            check(AFTER in str(row_of(page, ids["after"])["text"]),
                  f"{label}: the ordinary neighbour isn't standing under the exchange")
            check_clean(page, errors, f"{label} thread")
            name = f"system-messages-{label}-thread.png"
            page.screenshot(path=str(folder / name))
            names.append(name)
            page.context.close()
    write_build_stamp(folder, server, binary)
    check(len(names) == 8, f"{len(names)} stills, not eight")
    print(f"system_messages_browser: {len(names)} stills in {folder}")
    for name in names:
        print(f"  {name}")


def write_build_stamp(folder: Path, server: Server, binary: Path) -> None:
    """BUILD.txt in the reader-bar walk's format, assets from the served shell."""
    with urllib.request.urlopen(f"{server.base}/",
                                timeout=browser_waits.HANG_BACKSTOP_MS / 1000) as answer:
        shell = answer.read().decode("utf-8", "replace")
    assets = sorted(set(re.findall(r"/assets/voice\.[0-9a-f]+\.(?:js|css)", shell)))
    script = [asset for asset in assets if asset.endswith(".js")]
    check(len(script) == 1 and len(assets) == 2,
          f"the served shell names {assets}, not one voice js and css")

    def git(*argv: str) -> str:
        done = subprocess.run(["git", "-C", str(ROOT.parent), *argv],
                              capture_output=True, text=True, check=False)
        return done.stdout.strip() if done.returncode == 0 else "unknown"

    dirty = git("status", "--porcelain")
    own = binary == ROOT / "target/release/vibe-talk"
    (folder / "BUILD.txt").write_text(
        f"commit {(git('rev-parse', 'HEAD') or 'unknown') if own else 'unknown'}\n"
        f"commit-date {(git('log', '-1', '--format=%cI', 'HEAD') or 'unknown') if own else 'unknown'}\n"
        f"page-build {script[0].split('.')[1]}\n"
        + "".join(f"asset {asset}\n" for asset in assets)
        + f"working-tree {'unknown' if dirty == 'unknown' else 'dirty' if dirty else 'clean'}\n",
        encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--screenshots", type=Path, default=None,
                        help="write the eight-still evidence and BUILD.txt here, "
                             "instead of running the walk")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    args = parser.parse_args()
    args.binary = args.binary.absolute()  # the server runs in its scratch directory
    if not args.binary.exists():
        raise SystemExit(f"no server binary at {args.binary}: cargo build --release first")
    from playwright.sync_api import sync_playwright
    with browser_scratch.run_scratch("system-messages-") as work:
        server = Server(work, args.binary)
        try:
            check_server(server)
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                if args.screenshots is not None:
                    stills(browser, server, args.screenshots, args.binary)
                else:
                    walk(browser, server)
                browser.close()
        finally:
            server.close()
    print("system_messages_browser: PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
