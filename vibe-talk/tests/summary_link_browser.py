#!/usr/bin/env python3
"""Summary links stay in the current view; every link lands or says why (`#2080`).

`#2080 vibe-talk-summary-link-stays-in-view` (OWNER 305 + 306, 2026-11-21).
In All with Discuss open, a summary citation to a thread reply used to switch
to the Thread view, leaving the reader's index; and some deep links silently
did nothing at all — no "Linked message" bubble, no reason.

This serves the real server (fake chat upstream) seeded with 120 messages.
Thread membership for one root and two replies is injected at the network
edge into the flat timeline (the fake upstream seeds no threads), and a
thread-view read is answered from those same rows; the catchup routes are
answered at the edge with a contract-shaped summary whose citations name
(a) a main-channel message, (b) a thread reply, (c) a message outside the
loaded window, plus footer times, a not-found citation and a stale
(newer-than-this-page) citation. Everything else — sign-in, All, Discuss,
the jump, Back — is the shipped page and router. Condition waits only.

At phone 412 and desktop 1280, light and dark, the walk asserts: the view
stays All and Discuss stays open with its scroll kept, the target is on
screen with the "Linked message" bubble; Back after the stay-jump returns
to the previous position in All; an explicit thread open (the root's badge,
with Discuss docked beside the list where its overlay covers it) drills in
and Back returns; a not-found link shows the persistent
reason; a stale link shows the Reload offer. A message-body link and a
thread short-ref injected into one row also land with the bubble or drill
explicitly, never silently.

Pass --screenshots DIR to keep PNGs of the summary open and of the
thread-reply landing, per profile and scheme, and each walk's per-frame
Back trace as `<label>-back-trace.json`.

`#2261 vibe-talk-summary-link-back-race`: Back after the reply-citation
jump is traced frame by frame (the main row's top against its pre-jump
top, the list's scroll position, the landed and linked rows, every write
to the list's place with the code that made it, the popstate). The row
must stand within 0.5 px of its pre-jump top on the first frame drawn
with the place put back and on each of the next 45 frames (past the
landing's 30-frame re-assert, which once undid Back one frame after it).
Should it not, the step's log carries that trace with the row's current
and expected top, the list's state, `history.state` and the walk label,
and a screenshot is kept beside it.

`#2270 vibe-talk-linked-bubble-follows-back`: the "Linked message" bubble
comes back with Back. Before the reply tap the main row carries it (the
main citation put it there); after Back the main row carries it again and
the reply row does not, the row still within 0.5 px of its pre-jump top on
every watched frame (the bubble's height is below the row's top).

`#2147 vibe-talk-linked-jump-centers-target`: every landing above also
asserts the target stands centred in the visible list area (above the
phone Discuss sheet, inside the shrunk viewport), or top-aligned when
taller than that area, or visible at a clamped list end; with
--screenshots each landing writes a `<label>-centered-sidecar.json`
with the target rect and the visible area's middle.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import time
import urllib.request
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import Locator, Page, Route, sync_playwright

import browser_scratch
import browser_waits

ROOT = Path(__file__).resolve().parent.parent
CHANNEL = "100000000000000001"
THREAD = "100000000000000099"
READ_TOKEN = "summary-link-check-read-token-not-a-real-credential"
WRITE_TOKEN = "summary-link-check-write-token-not-a-real-credential"
STAMP = {"context_ms": 1, "model_ms": 1, "first_token_ms": None, "total_ms": 2,
         "input_tokens": None, "output_tokens": None, "input_chars": 10, "output_chars": 10}
WINDOW = {"count": 120, "unread_count": 2, "read_count": 118,
          "from_id": "x", "through_id": "y", "truncated": False, "noise_hidden": 0}
SEEDED = 120
# `#2261`: how near its pre-jump top Back must put the reader's row, and for how
# many drawn frames after that first frame it must stay there: past the
# landing's per-frame re-assert window (30 frames) with room to spare.
BACK_TOLERANCE_PX = 0.5
BACK_WATCH_FRAMES = 45


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    import socket
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


def call(base: str, method: str, path: str, token: str,
         body: dict[str, object] | None = None) -> dict[str, object]:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method)
    req.add_header("Authorization", f"Bearer {token}")
    if data:
        req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=15) as res:
        parsed: object = json.loads(res.read() or b"null")
    assert isinstance(parsed, dict)
    return parsed


# `#2261`: the per-frame Back trace. Started on the row the reader is on, it
# records on every animation frame the row's top, the list's scroll position
# and height, the landed and linked rows, the Discuss panel's top and the
# visual viewport's height; every write to the list's place (and every
# `scrollIntoView`) with the first frames of the code that made it; and
# marks (the tap, the Back, the popstate) with the row's top at that moment.
# The prototype wrappers are installed once per page and only observe.
BACK_TRACE_START = """(rowId) => {
  const prior = window.__backTrace;
  if (prior) prior.on = false;
  const t = {on: true, start: performance.now(), frames: [], writes: [], marks: [], row: rowId, n: 0};
  window.__backTrace = t;
  const r2 = (v) => (v === null || v === undefined ? null : Math.round(v * 100) / 100);
  const rowOf = () => [...document.querySelectorAll('#discord-log li')]
    .find(r => (r.getAttribute('data-ids') || '').split(' ').includes(rowId));
  t.top = () => { const r = rowOf(); return r ? r2(r.getBoundingClientRect().top) : null; };
  t.ms = () => Math.round(performance.now() - t.start);
  t.mark = (what, extra) => { if (t.on) t.marks.push([t.n, t.ms(), what, t.top(), extra === undefined ? null : extra]); };
  const snap = () => {
    const a = document.getElementById('scroll-area');
    const landed = document.querySelector('#discord-log [data-landed="true"]');
    const linked = [...document.querySelectorAll('#discord-log li[data-linked="true"]')]
      .map(r => r.getAttribute('data-id')).join(' ');
    const panel = document.getElementById('discuss-panel');
    return [t.n, t.ms(), t.top(), a ? r2(a.scrollTop) : null, a ? a.scrollHeight : null,
      landed ? landed.getAttribute('data-id') : null, linked,
      panel && !panel.hidden ? r2(panel.getBoundingClientRect().top) : null,
      window.visualViewport ? r2(window.visualViewport.height) : null];
  };
  const step = () => {
    if (!t.on) return;
    t.frames.push(snap());
    t.n += 1;
    if (t.frames.length < 4000) requestAnimationFrame(step);
  };
  t.frames.push(snap());
  requestAnimationFrame(step);
  if (window.__backTraceWrapped) return t.top();
  window.__backTraceWrapped = true;
  const stack = () => (new Error().stack || '').split('\\n').slice(3, 10)
    .map(s => s.trim().replace(/^at /, '').replace(/\\(?(?:https?:)?\\/\\/[^)]*\\/([^/)]+)\\)?/, '@$1')).join(' < ');
  const log = (kind, node, from, to) => {
    const tr = window.__backTrace;
    if (tr && tr.on) tr.writes.push([tr.n, tr.ms(), kind, node.id || node.tagName, from, to, stack()]);
  };
  const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
  Object.defineProperty(Element.prototype, 'scrollTop', {
    configurable: true, enumerable: desc.enumerable,
    get() { return desc.get.call(this); },
    set(v) {
      if (this.id === 'scroll-area') log('scrollTop', this, r2(desc.get.call(this)), r2(Number(v)));
      desc.set.call(this, v);
    },
  });
  for (const name of ['scrollTo', 'scrollBy']) {
    const orig = Element.prototype[name];
    Element.prototype[name] = function (...args) {
      if (this.id === 'scroll-area') log(name, this, r2(this.scrollTop), JSON.stringify(args).slice(0, 80));
      return orig.apply(this, args);
    };
  }
  const into = Element.prototype.scrollIntoView;
  Element.prototype.scrollIntoView = function (...args) {
    log('scrollIntoView', this, null, JSON.stringify(args).slice(0, 60));
    return into.apply(this, args);
  };
  window.addEventListener('popstate', (e) => {
    const tr = window.__backTrace;
    let state = null;
    try { state = JSON.stringify(e.state).slice(0, 240); } catch (err) { state = String(err); }
    if (tr) tr.mark('popstate', state);
  }, true);
  return t.top();
}"""

# `#2261`: the page's state when a Back wait times out, beside the trace above.
BACK_DUMP = """([rowId, expected]) => {
  const t = window.__backTrace;
  const r2 = (v) => (v === null || v === undefined ? null : Math.round(v * 100) / 100);
  const row = [...document.querySelectorAll('#discord-log li')]
    .find(r => (r.getAttribute('data-ids') || '').split(' ').includes(rowId));
  const rect = row ? row.getBoundingClientRect() : null;
  const area = document.getElementById('scroll-area');
  const list = document.getElementById('discord-log');
  const panel = document.getElementById('discuss-panel');
  const answer = document.getElementById('discuss-answer');
  const box = (id) => { const n = document.getElementById(id); if (!n || n.hidden) return null;
    const b = n.getBoundingClientRect(); return b.height > 0 ? [r2(b.top), r2(b.bottom)] : null; };
  let hist = null;
  try { hist = JSON.stringify(history.state); } catch (err) { hist = String(err); }
  const frames = t ? t.frames.filter((f, i, a) => i === 0 || i === a.length - 1
    || JSON.stringify(f.slice(2)) !== JSON.stringify(a[i - 1].slice(2))) : [];
  return {
    row: rowId, row_top: rect ? r2(rect.top) : null, expected_top: r2(expected),
    delta: rect ? r2(rect.top - expected) : null, row_height: rect ? r2(rect.height) : null,
    row_attrs: row ? {linked: row.getAttribute('data-linked'), landed: row.getAttribute('data-landed'),
      selected: row.getAttribute('aria-selected') || row.getAttribute('data-selected')} : null,
    list: area ? {scrollTop: r2(area.scrollTop), scrollHeight: area.scrollHeight, clientHeight: area.clientHeight,
      top: r2(area.getBoundingClientRect().top), footPadding: list ? list.style.paddingBottom : null} : null,
    landed: [...document.querySelectorAll('#discord-log [data-landed="true"]')].map(r => r.getAttribute('data-id')),
    linked: [...document.querySelectorAll('#discord-log [data-linked="true"]')].map(r => r.getAttribute('data-id')),
    floating: {freshness: box('channel-freshness'), search: box('search-float'), error: box('error-wrap')},
    status: (document.getElementById('status') || {}).textContent || '',
    view: (document.getElementById('thread-select') || {}).value,
    panel: panel ? {hidden: panel.hidden, top: r2(panel.getBoundingClientRect().top),
      mode: panel.getAttribute('data-mode'), sheet: panel.getAttribute('data-sheet'),
      scrollTop: r2(panel.scrollTop), answerScrollTop: answer ? r2(answer.scrollTop) : null} : null,
    history_state: hist, history_length: history.length, href: location.href,
    viewport: {inner: innerHeight, visual: window.visualViewport ? r2(window.visualViewport.height) : null},
    trace_columns: ['frame', 'ms', 'rowTop', 'scrollTop', 'scrollHeight', 'landed', 'linked', 'panelTop', 'vvHeight'],
    trace_frames_total: t ? t.frames.length : 0,
    trace_frames_changed: frames.slice(-160),
    trace_writes: t ? t.writes.slice(-80) : [],
    trace_marks: t ? t.marks : [],
  };
}"""


def cite(target: str, label: str, thread: str | None = None, extra: str = "") -> str:
    m = f"discord:{CHANNEL}:{target}" + (f":{thread}" if thread else "") + extra
    return (f"<a href=\"?c={CHANNEL}&v=all&m={m}\" "
            f"target=\"_blank\" rel=\"noopener noreferrer nofollow\">({label} ↩)</a>")


def walk(page: Page, base: str, label: str, shots: Path | None) -> None:
    ids: dict[str, str] = {}

    def summary_answer() -> dict[str, object]:
        filler = "".join(
            f"<li>Filler point {n} with enough words to make the summary long</li>"
            for n in range(8))
        more_filler = "".join(
            f"<li>Later filler point {n} with enough words to make the summary long</li>"
            for n in range(16))
        html = (
            "<h2>Progress</h2><ul>"
            f"{filler}"
            f"<li>Main point {cite(ids['main_msg'], '09:10')}</li>"
            f"<li>Reply point {cite(ids['reply_msg'], '09:11', THREAD)}</li>"
            f"<li>Older point {cite(ids['old_msg'], '09:12')}</li>"
            f"<li>Missing point {cite('999999999999999999', '09:13')}</li>"
            f"<li>Future point {cite(ids['main_msg'], '09:14', THREAD, ':extra')}</li>"
            f"{more_filler}</ul>"
        )
        return {
            "backend": "fake", "model": "fake-model", "view": "flat", "since_ms": None,
            "created_ms": 1760000099999, "window": WINDOW,
            "covered_ids": [ids["main_msg"], ids["reply_msg"], ids["old_msg"]],
            "markable_ids": [ids["main_msg"], ids["reply_msg"], ids["old_msg"]],
            "cited_ids": [], "fresh_ids": [],
            "footer_links": [
                {"id": ids["reply_msg"], "thread_id": THREAD, "label": "09:11 · Ben", "at_ms": 1760000060000},
                {"id": ids["main_msg"], "thread_id": None, "label": "09:10 · Ada", "at_ms": 1760000000000},
            ],
            "text": "Summary.", "text_html": html, "unknown_terms": [], "stamp": STAMP,
        }

    def record(route: Route) -> None:
        route.fulfill(status=200, content_type="application/json", body=json.dumps({
            "exists": True, "thread_id": None,
            "current_summary": summary_answer(), "timeline": [], "staleness": None,
        }))

    def preview(route: Route) -> None:
        route.fulfill(status=200, content_type="application/json", body=json.dumps({
            "channel": {"id": CHANNEL, "label": "lead team"},
            "thread_id": None, "view": "flat", "window": WINDOW,
            "unread": [{"id": ids.get("main_msg", "100000000000000101"),
                        "at_ms": 1760000000000, "label": "09:51 · Ada"}],
        }))

    def client_config(route: Route) -> None:
        body = call(base, "GET", "/api/v1/client-config", WRITE_TOKEN)
        body["discuss_available"] = True
        # The fake upstream seeds no threads; the threaded channel this walk
        # stands in is the edge's, so the provider must advertise threading
        # for All (and the thread select) to be offered at all.
        body["threading_supported"] = True
        providers = body.get("providers")
        if isinstance(providers, list):
            for provider in providers:
                if isinstance(provider, dict):
                    provider["threading_supported"] = True
        route.fulfill(status=200, content_type="application/json", body=json.dumps(body))

    members: dict[str, dict[str, object]] = {}

    def with_thread(message: dict[str, object]) -> dict[str, object]:
        mid = str(message.get("id"))
        if mid == ids.get("root_msg"):
            message = {**message, "thread": {"id": THREAD, "root_message_id": ids["root_msg"],
                                             "is_root": True, "reply_count": 2, "reply_count_exact": True}}
        elif mid in (ids.get("reply_msg"), ids.get("reply2_msg")):
            message = {**message, "thread": {"id": THREAD, "root_message_id": ids.get("root_msg", ""),
                                             "is_root": False, "reply_count": 2, "reply_count_exact": True}}
        if str(message.get("id")) in (ids.get("root_msg"), ids.get("reply_msg"), ids.get("reply2_msg")):
            members[str(message["id"])] = message
        return message

    def timeline(route: Route) -> None:
        query = parse_qs(urlsplit(route.request.url).query)
        view = (query.get("view") or [""])[0]
        if view == "thread":
            rows = [members[key] for key in (ids["root_msg"], ids["reply_msg"], ids["reply2_msg"]) if key in members]
            check(len(rows) == 3, f"{label}: thread fixture incomplete: {sorted(members)}")
            route.fulfill(status=200, content_type="application/json", body=json.dumps({
                "channel": {"id": CHANNEL, "label": "lead team"}, "view": "thread",
                "thread": {"id": THREAD, "root": rows[0], "title": "Seed thread",
                           "reply_count": 2, "reply_count_exact": True,
                           "updated_at": rows[0].get("timestamp")},
                "messages": rows, "threads": [], "has_threads": True,
                "has_more": False, "next_before": None,
            }))
            return
        response = route.fetch()
        payload: dict[str, object] = json.loads(response.text())
        messages = payload.get("messages")
        if isinstance(messages, list):
            payload["messages"] = [with_thread(m) if isinstance(m, dict) else m for m in messages]
            payload["has_threads"] = True
            if ids.get("root_msg") and ids["root_msg"] in members:
                threads = payload.get("threads")
                root_row = members[ids["root_msg"]]
                entry = {"id": THREAD, "root": root_row,
                         "reply_count": 2, "reply_count_exact": True,
                         "title": "Seed thread", "display_name": "Seed thread",
                         "updated_at": root_row.get("timestamp")}
                payload["threads"] = [entry] + ([t for t in threads if isinstance(t, dict) and str(t.get("id")) != THREAD]
                                                if isinstance(threads, list) else [])
        route.fulfill(response=response, body=json.dumps(payload))

    failed_reads: list[str] = []
    page.on("response", lambda res: failed_reads.append(f"{res.status} {res.url}")
            if res.status >= 400 and ("/page" in res.url or "/timeline" in res.url) else None)
    page.on("requestfailed", lambda req: failed_reads.append(f"failed {req.url} {req.failure}"))
    page.on("pageerror", lambda err: failed_reads.append(f"pageerror {err}"))
    page.context.route("**/api/v1/client-config", client_config)
    page.context.route(f"**/api/v1/channels/{CHANNEL}/catchup/preview*", preview)
    page.context.route(f"**/api/v1/channels/{CHANNEL}/catchup/record*", record)
    page.context.route(f"**/api/v1/channels/{CHANNEL}/timeline*", timeline)
    page.context.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.context.add_init_script(
        "try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    page.goto(base + "/", wait_until="load")
    page.wait_for_selector("#view-switch", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    for _ in range(3):
        if not page.locator("#discord-channel").is_hidden():
            break
        browser_waits.cycle_view(page)
        try:
            page.wait_for_selector("#discord-channel", state="visible", timeout=5_000)
            break
        except Exception:
            continue
    page.wait_for_selector("#discord-log > li[data-id]", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    loaded = page.evaluate(
        "() => [...document.querySelectorAll('#discord-log > li[data-id]')]"
        ".map(r => r.getAttribute('data-id'))")
    check(len(loaded) >= 10, f"{label}: loaded window too small: {len(loaded)}")
    # All opens by default on a threaded channel; the seeded ids are contiguous.
    ids["main_msg"] = loaded[len(loaded) // 2]
    ids["root_msg"] = loaded[2]
    ids["reply_msg"] = loaded[3]
    ids["reply2_msg"] = loaded[4]
    ids["old_msg"] = str(int(loaded[0]) - 10)
    check(ids["old_msg"] not in loaded, f"{label}: old target already loaded")

    # The channel opens in All (threading advertised at the edge). Reload now
    # the member ids are known, so the flat read the edge threads draws the
    # rows with their membership (badges included) from the start.
    page.reload(wait_until="load")
    page.wait_for_selector("#discord-log li[data-id]", state="visible", timeout=20_000)
    check(page.evaluate("() => document.getElementById('thread-select')?.value") == "flat",
          f"{label}: channel did not open in All")

    if page.locator("#discuss-open").is_visible():
        page.click("#discuss-open")
    else:
        page.click("#action-menu-open")
        page.wait_for_selector("#discuss-menu-open", state="visible", timeout=20_000)
        page.click("#discuss-menu-open")
    page.wait_for_selector("#discuss-panel", state="visible", timeout=20_000)
    page.wait_for_selector("#discuss-answer a", state="attached", timeout=20_000)
    page.evaluate("() => { for (const d of document.querySelectorAll('#discuss-answer details')) d.open = true; }")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-summary-open.png"))

    def panel_scroll() -> int:
        value: object = page.evaluate("""() => {
          const panel = document.getElementById('discuss-panel');
          const answer = document.getElementById('discuss-answer');
          return Math.round((answer && answer.scrollHeight > answer.clientHeight ? answer.scrollTop : panel.scrollTop) || 0);
        }""")
        return int(value) if isinstance(value, (int, float)) else 0

    def assert_stayed(what: str) -> None:
        state = page.evaluate("""() => ({
          view: document.getElementById('thread-select')?.value,
          threadHidden: document.getElementById('thread-heading')?.hidden,
          panelVisible: !document.getElementById('discuss-panel')?.hidden,
        })""")
        check(state["view"] == "flat" and state["threadHidden"] and state["panelVisible"],
              f"{label}: {what} left All or closed Discuss: {state}")

    def assert_landed(target: str, what: str) -> None:
        # A row holds a message by its `data-ids` (rows combine a run of one
        # author's messages); the page's own `rowHolding` reads it the same way.
        holds = ("(r.getAttribute('data-ids') || '').split(' ').includes('%s')" % target)
        try:
            page.wait_for_function(
                f"() => [...document.querySelectorAll('#discord-log li')]"
                f".some(r => {holds} && r.getAttribute('data-linked') === 'true')", timeout=20_000)
        except Exception:
            diag = page.evaluate(f"""() => ({{
              row: [...document.querySelectorAll('#discord-log li')]
                .some(r => (r.getAttribute('data-ids') || '').split(' ').includes("{target}")),
              status: document.getElementById('status')?.textContent || '',
              error: document.getElementById('error')?.textContent || '',
              view: document.getElementById('thread-select')?.value,
              linked: [...document.querySelectorAll('[data-linked]')].map(r => ({{
                id: r.getAttribute('data-id'), ctx: r.getAttribute('data-context-id'),
                tag: r.tagName, cls: String(r.className).slice(0, 60),
                text: r.textContent.slice(0, 80)}})),
              holdingTarget: [...document.querySelectorAll('#discord-log li')].filter(r =>
                r.getAttribute('data-context-id') === "{target}").length,
              first: [...document.querySelectorAll('#discord-log li[data-id]')].slice(0, 3).map(r => r.getAttribute('data-id')),
              count: document.querySelectorAll('#discord-log li[data-id]').length,
            }})""")
            hrefs = page.evaluate("() => [...document.querySelectorAll('#discuss-answer a')].map(a => a.getAttribute('href'))")
            raise AssertionError(f"{label}: {what} (target {target}) did not land: {diag} citations: {hrefs} failed reads: {failed_reads[-4:]}")
        landed = page.evaluate(f"""() => {{
          const row = [...document.querySelectorAll('#discord-log li')]
            .find(r => (r.getAttribute('data-ids') || '').split(' ').includes("{target}")
              && r.getAttribute('data-linked') === 'true');
          const r = row.getBoundingClientRect();
          return {{top: r.top, bottom: r.bottom, vh: innerHeight,
                   note: row.textContent.includes('Linked message')}};
        }}""")
        check(landed["note"] and landed["top"] < landed["vh"] and landed["bottom"] > 0,
              f"{label}: {what} did not land visible with the bubble: {landed}")
        assert_stayed(what)
        assert_centered(target, what)

    # `#2147 vibe-talk-linked-jump-centers-target`: the landed row's middle
    # stands at the visible list area's middle — the area above a phone
    # Discuss sheet, inside the shrunk viewport — unless the row is taller
    # than that area (then its top stands under the floating line) or the
    # list is clamped at an end. Condition wait, no wall-clock budget.
    def centered_probe(target: str) -> str:
        return f"""() => {{
          const row = [...document.querySelectorAll('#discord-log li')]
            .find(r => (r.getAttribute('data-ids') || '').split(' ').includes("{target}")
              && r.getAttribute('data-linked') === 'true');
          if (!row) return null;
          const area = document.getElementById('scroll-area');
          const r = row.getBoundingClientRect();
          const a = area.getBoundingClientRect();
          let head = a.top;
          for (const id of ['channel-freshness', 'search-float']) {{
            const n = document.getElementById(id);
            if (n && !n.hidden) {{ const b = n.getBoundingClientRect(); if (b.height > 0) head = Math.max(head, b.bottom); }}
          }}
          head += 8;
          let foot = a.bottom;
          if (window.visualViewport) foot = Math.min(foot, window.visualViewport.height);
          const panel = document.getElementById('discuss-panel');
          if (panel && !panel.hidden) {{
            const p = panel.getBoundingClientRect();
            if (p.height > 0 && p.left <= a.left + 1 && p.right >= a.right - 1 && p.top > head && p.top < foot) foot = p.top;
          }}
          const height = r.bottom - r.top;
          const max = area.scrollHeight - area.clientHeight;
          const clamped = area.scrollTop <= 1 || area.scrollTop >= max - 1;
          const middle = (head + foot) / 2;
          const center = (r.top + r.bottom) / 2;
          const ok = height >= foot - head ? r.top <= head + 12
            : clamped ? (r.bottom > head && r.top < foot)
            : Math.abs(center - middle) <= 48;
          return {{top: r.top, bottom: r.bottom, height, head, foot, middle, center,
                   scrollTop: area.scrollTop, maxScroll: max, clamped, ok}};
        }}"""

    def assert_centered(target: str, what: str) -> None:
        try:
            page.wait_for_function(
                f"() => {{ const p = ({centered_probe(target)})(); return p !== null && p.ok; }}",
                timeout=20_000)
        except Exception:
            probe = page.evaluate(centered_probe(target))
            raise AssertionError(f"{label}: {what} did not land centred in the visible list area: {probe}")
        if shots is not None:
            probe = page.evaluate(centered_probe(target))
            (shots / f"{label}-centered-sidecar.json").write_text(
                json.dumps({"label": label, "what": what, "target": target, **probe}, indent=2) + "\n")

    citations = page.locator("#discuss-answer a")
    check(citations.count() == 5, f"{label}: summary citations missing: {citations.count()}")

    # `#2080` stability probe (owner 311): the summary panel must not
    # re-render across a link click — same bullets list, same first bullet,
    # same Collapse/Expand toggle node, same toggle words, same scroll.
    def stash_stable() -> None:
        page.evaluate("""() => {
          const answer = document.getElementById('discuss-answer');
          const panel = document.getElementById('discuss-panel');
          const toggle = document.querySelector('.discuss-toggle--current');
          window.__stableProbe = {
            list: answer.querySelector('ul'),
            firstBullet: answer.querySelector('li'),
            toggle,
            toggleText: toggle ? toggle.textContent : null,
            scroll: Math.round((answer.scrollHeight > answer.clientHeight ? answer.scrollTop : panel.scrollTop) || 0),
          };
          window.__scrollLog = [];
          let frames = 0;
          const step = () => {
            window.__scrollLog.push([panel.scrollTop, panel.clientHeight, panel.scrollHeight,
              document.activeElement ? (document.activeElement.id || document.activeElement.className || document.activeElement.tagName) : '',
              answer.querySelectorAll('[class*=struck]').length]);
            if (++frames < 900) requestAnimationFrame(step);
          };
          requestAnimationFrame(step);
        }""")

    # A big summary, read part-way down (owner 311's shape): park the
    # panel's own scroll mid-summary before any click is probed.
    page.evaluate("""() => {
      const answer = document.getElementById('discuss-answer');
      const panel = document.getElementById('discuss-panel');
      const scroller = answer.scrollHeight > answer.clientHeight ? answer : panel;
      scroller.scrollTop = 240;
    }""")
    stash_stable()

    def check_stable(what: str) -> None:
        stable = page.evaluate("""() => {
          const probe = window.__stableProbe;
          const answer = document.getElementById('discuss-answer');
          const panel = document.getElementById('discuss-panel');
          const toggle = document.querySelector('.discuss-toggle--current');
          return {
            listSame: probe.list === answer.querySelector('ul'),
            bulletSame: probe.firstBullet === answer.querySelector('li'),
            toggleSame: probe.toggle === toggle,
            toggleText: toggle ? toggle.textContent : null,
            scroll: Math.round((answer.scrollHeight > answer.clientHeight ? answer.scrollTop : panel.scrollTop) || 0),
            wantScroll: probe.scroll,
            wantText: probe.toggleText,
          };
        }""")
        if not (stable["listSame"] and stable["bulletSame"] and stable["toggleSame"]
                and stable["toggleText"] == stable["wantText"] and stable["scroll"] == stable["wantScroll"]):
            log = page.evaluate("() => (window.__scrollLog || []).filter((v, i, a) => i === 0 || JSON.stringify(v) !== JSON.stringify(a[i-1]))")
            log.append(page.evaluate("""() => [...document.querySelectorAll('#discuss-answer a')].map(a => a.offsetTop)"""))
            raise AssertionError(f"{label}: the summary re-rendered on {what}: {stable} scroll log: {log}")

    def tap_visible(locator: Locator, what: str) -> None:
        # A tap on the anchor itself, with no scroll-into-view: whatever the
        # panel's scroll does next is the app's doing, not the driver's. A
        # running Back trace (`#2261`) marks the tap, in the tap's own task.
        check(locator.count() > 0, f"{label}: {what} is not drawn to tap")
        locator.evaluate("(el, what) => { const t = window.__backTrace; if (t && t.on) t.mark('tap ' + what); el.click(); }", what)

    def back_trace_stop() -> dict[str, object]:
        """Stop the Back trace; its frames, writes and marks."""
        trace: object = page.evaluate("""() => {
          const t = window.__backTrace;
          if (!t) return {};
          t.on = false;
          return {row: t.row, frames: t.frames, writes: t.writes, marks: t.marks};
        }""")
        return trace if isinstance(trace, dict) else {}

    def back_failure(what: str, row_id: str, expected: float, error: object) -> AssertionError:
        """`#2261`: what a failed Back check leaves in the step's log, and a screenshot."""
        dump: object = page.evaluate(BACK_DUMP, [row_id, expected])
        back_trace_stop()
        # `#2382`: never the host temp dir; without --screenshots the picture stays in the
        # build area's scratch, outside the run's own directory, which the run removes.
        folder = shots if shots is not None else browser_scratch.SCRATCH_ROOT
        folder.mkdir(parents=True, exist_ok=True)
        shot = folder / f"summary-link-back-{label}-{os.getpid()}.png"
        try:
            page.screenshot(path=str(shot))
        except Exception as shot_error:  # the dump stands without its picture
            shot = Path(f"(no screenshot: {shot_error})")
        print(f"summary link ({label}): {what} BACK DUMP {json.dumps(dump)}", flush=True)
        delta = dump.get("delta") if isinstance(dump, dict) else None
        return AssertionError(f"{label}: {what}: the main row did not come back to its pre-jump top"
                              f" {expected} and stay there to {BACK_TOLERANCE_PX} px (now off by {delta} px;"
                              f" {error}); screenshot {shot}; the BACK DUMP line above has the trace and the"
                              " page's state")

    # (a) a main-channel message, in place. Tapped at its on-screen point,
    # as a finger taps: no scroll-into-view may move the summary for it.
    scroll_before = panel_scroll()
    tap_visible(citations.nth(0), "main citation")
    assert_landed(ids["main_msg"], "main citation")
    if panel_scroll() != scroll_before:
        both = page.evaluate("""() => ({
          answer: document.getElementById('discuss-answer').scrollTop,
          panel: document.getElementById('discuss-panel').scrollTop,
          body: document.getElementById('discuss-body')?.scrollTop,
        })""")
        raise AssertionError(f"{label}: the summary scroll moved on a jump: {scroll_before} -> {panel_scroll()} {both}")
    check_stable("main citation")

    # (b) a thread reply, in place in All — never the Thread view. The Back
    # trace (`#2261`) starts on the main row here, so the frames before the
    # tap show whether the row still moved after its pre-jump top was taken.
    page.evaluate(BACK_TRACE_START, ids["main_msg"])
    anchor_top = page.evaluate(
        "() => [...document.querySelectorAll('#discord-log li')]"
        f".find(r => (r.getAttribute('data-ids') || '').split(' ').includes('{ids['main_msg']}'))"
        ".getBoundingClientRect().top")
    page.evaluate("(top) => { window.__scrollLog = []; window.__backTrace.mark('anchor top', top); }", anchor_top)
    row_probe = ("() => { const r = [...document.querySelectorAll('#discord-log li')]"
                 f".find(r => (r.getAttribute('data-ids') || '').split(' ').includes('{ids['main_msg']}'));"
                 " return {top: r.getBoundingClientRect().top, text: r.textContent.trim().slice(0, 80)}; }")
    # `#2270`: the rows standing with the "Linked message" bubble, by message id.
    linked_probe = ("() => [...document.querySelectorAll('#discord-log li[data-linked=\"true\"]')]"
                    ".flatMap(r => (r.getAttribute('data-ids') || '').split(' ').filter(Boolean))")
    before_linked: object = page.evaluate(linked_probe)
    check(isinstance(before_linked, list) and ids["main_msg"] in before_linked,
          f"{label}: fixture: the main citation left no bubble on its row before the reply tap: {before_linked}")
    if shots is not None:
        # The before frame of the Back pair (`#2261`): the reader's row the
        # moment before the tap, as Back must put it back.
        page.screenshot(path=str(shots / f"{label}-before-reply-tap.png"))
        before_row: object = page.evaluate(row_probe)
    # `#2365 vibe-talk-jump-toast-covers-landed-row`: what the status line is the moment the jump
    # says its landing, recorded by an observer as the words land (no clock): an idle word,
    # announced and drawn nowhere, so no toast stands over the landed row (its bubble marks it).
    page.evaluate("""() => {
      window.__landSaid = null;
      const said = document.getElementById('status');
      const line = document.getElementById('status-line');
      const look = () => {
        if (window.__landSaid !== null || said.textContent !== 'Here is the linked message.' || line.hidden) return;
        const style = getComputedStyle(line);
        const box = line.getBoundingClientRect();
        window.__landSaid = {idle: line.hasAttribute('data-idle'), visibility: style.visibility,
          saidVisibility: getComputedStyle(said).visibility, clip: style.clipPath,
          width: box.width, height: box.height, live: said.getAttribute('aria-live')};
      };
      window.__landSaidWatch = new MutationObserver(look);
      window.__landSaidWatch.observe(line, {subtree: true, childList: true, characterData: true, attributes: true});
    }""")
    tap_visible(citations.nth(1), "reply citation")
    assert_landed(ids["reply_msg"], "reply citation")
    check_stable("reply citation")
    land_said: object = page.evaluate("() => { window.__landSaidWatch.disconnect(); return window.__landSaid; }")
    check(isinstance(land_said, dict) and land_said["idle"] and land_said["live"] == "polite"
          and land_said["visibility"] != "hidden" and land_said["saidVisibility"] != "hidden",
          f"{label}: the jump's landing was not said as an idle word in the polite live region: {land_said}")
    assert isinstance(land_said, dict)
    check(land_said["clip"] == "inset(50%)" and land_said["width"] <= 1 and land_said["height"] <= 1,
          f"{label}: the jump's landing is drawn as a toast over the landed row: {land_said}")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-reply-landed.png"))
        # The before/after pair's sidecar (`#2147`): the reply landing the
        # shot above shows, measured the moment it stands centred.
        probe = page.evaluate(centered_probe(ids["reply_msg"]))
        (shots / f"{label}-reply-centered-sidecar.json").write_text(
            json.dumps({"label": label, "what": "reply citation", "target": ids["reply_msg"],
                        "before": f"{label}-summary-open.png", "after": f"{label}-reply-landed.png",
                        **probe}, indent=2) + "\n")
    # Back returns to the previous position in the same view: the row the
    # reader was on, at the height it stood (`#2261`): within half a pixel
    # on the first frame drawn with the place put back, and on every frame
    # after it through the landing's re-assert window. Frames, not time:
    # the wait is for that many frames to be drawn, however slowly.
    # `#2350 vibe-talk-back-toast-covers-returned-row`: what the status line is the moment Back
    # says its return, recorded by an observer as the words land (no clock): an idle word,
    # announced (the polite live region holds it, not hidden from the tree) and drawn nowhere,
    # so no toast stands over the row it returned to.
    page.evaluate("""() => {
      window.__backSaid = null;
      const said = document.getElementById('status');
      const line = document.getElementById('status-line');
      const look = () => {
        if (window.__backSaid !== null || said.textContent !== 'Back where you were.' || line.hidden) return;
        const style = getComputedStyle(line);
        const box = line.getBoundingClientRect();
        window.__backSaid = {idle: line.hasAttribute('data-idle'), visibility: style.visibility,
          saidVisibility: getComputedStyle(said).visibility, clip: style.clipPath,
          width: box.width, height: box.height, live: said.getAttribute('aria-live')};
      };
      window.__backSaidWatch = new MutationObserver(look);
      window.__backSaidWatch.observe(line, {subtree: true, childList: true, characterData: true, attributes: true});
    }""")
    page.evaluate("() => { const t = window.__backTrace; t.mark('go_back'); t.backAt = t.frames.length; }")
    page.go_back()
    expected = float(anchor_top)
    settled_probe = f"""() => {{
      const t = window.__backTrace;
      const after = t.frames.slice(t.backAt);
      const first = after.findIndex(f => f[2] !== null && Math.abs(f[2] - {expected}) <= {BACK_TOLERANCE_PX});
      if (first < 0) return null;
      const watched = after.slice(first);
      const drift = Math.max(...watched.map(f => (f[2] === null ? Infinity : Math.abs(f[2] - {expected}))));
      return {{first: t.backAt + first, frames: watched.length, drift,
               moved: watched.filter(f => f[2] === null || Math.abs(f[2] - {expected}) > {BACK_TOLERANCE_PX}).slice(0, 8)}};
    }}"""
    try:
        page.wait_for_function(
            f"() => {{ const p = ({settled_probe})(); return p !== null && (p.frames >= {BACK_WATCH_FRAMES} || p.moved.length > 0); }}",
            timeout=20_000)
    except Exception as error:
        raise back_failure("Back after stay-jump", ids["main_msg"], expected, error) from error
    settled: object = page.evaluate(settled_probe)
    check(isinstance(settled, dict), f"{label}: the Back trace lost its settled reading: {settled}")
    assert isinstance(settled, dict)
    if settled["moved"]:
        raise back_failure("Back after stay-jump", ids["main_msg"], expected,
                           f"put back at frame {settled['first']}, then moved: {settled['moved']}")
    page.evaluate("() => window.__backTrace.mark('back settled')")
    trace = back_trace_stop()
    back_said: object = page.evaluate("() => { window.__backSaidWatch.disconnect(); return window.__backSaid; }")
    check(isinstance(back_said, dict) and back_said["idle"] and back_said["live"] == "polite"
          and back_said["visibility"] != "hidden" and back_said["saidVisibility"] != "hidden",
          f"{label}: Back's return was not said as an idle word in the polite live region: {back_said}")
    assert isinstance(back_said, dict)
    check(back_said["clip"] == "inset(50%)" and back_said["width"] <= 1 and back_said["height"] <= 1,
          f"{label}: Back's return is drawn as a toast over the row it returned to: {back_said}")
    # `#2270`: the bubble came back with the view: on the row returned to, off the reply.
    after_linked: object = page.evaluate(linked_probe)
    check(isinstance(after_linked, list) and ids["main_msg"] in after_linked and ids["reply_msg"] not in after_linked,
          f"{label}: after Back the Linked bubble is not on the row returned to (main {ids['main_msg']},"
          f" reply {ids['reply_msg']}): {after_linked}")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-back-returned.png"))
        (shots / f"{label}-back-sidecar.json").write_text(json.dumps({
            "label": label, "row": ids["main_msg"], "expected_top": anchor_top,
            "before": f"{label}-before-reply-tap.png", "before_row": before_row,
            "after": f"{label}-back-returned.png", "after_row": page.evaluate(row_probe),
            "before_linked": before_linked, "after_linked": after_linked,
            "max_drift_px": settled["drift"], "watched_frames": settled["frames"]}, indent=2) + "\n")
        (shots / f"{label}-back-trace.json").write_text(json.dumps({
            "label": label, "row": ids["main_msg"], "expected_top": anchor_top,
            "tolerance_px": BACK_TOLERANCE_PX, "first_restored_frame": settled["first"],
            "watched_frames": settled["frames"], "max_drift_px": settled["drift"],
            "columns": ["frame", "ms", "rowTop", "scrollTop", "scrollHeight", "landed", "linked",
                        "panelTop", "vvHeight"],
            **trace}, indent=1) + "\n")
    assert_stayed("Back after stay-jump")

    # `#2350 vibe-talk-back-toast-covers-returned-row`: Back from a row with NO Linked bubble still
    # reads as having worked. The reader puts the mark out, jumps from the main row again (the
    # reply citation) and goes Back. With no toast and no bubble, the confirmation is the screen
    # itself: the row returned to is put back within 0.5 px on the first frame drawn with the
    # place restored and on every frame watched after it, every row in view stands where it stood
    # before the tap (0.5 px), and no Linked bubble is left anywhere (Back takes the jump's away).
    page.locator('#discord-log li[data-linked="true"] .linked-marker-clear').first.click()
    page.wait_for_function("() => !document.querySelector('#discord-log li[data-linked=\"true\"]')",
                           timeout=20_000)
    check_stable("putting the Linked mark out")
    view_probe = """() => {
      const area = document.getElementById('scroll-area').getBoundingClientRect();
      return [...document.querySelectorAll('#discord-log li')]
        .filter(r => { const b = r.getBoundingClientRect(); return b.height > 0 && b.bottom > area.top && b.top < area.bottom; })
        .map(r => [r.getAttribute('data-id'), Math.round(r.getBoundingClientRect().top * 100) / 100]);
    }"""
    page.evaluate(BACK_TRACE_START, ids["main_msg"])
    plain_top = float(page.evaluate(
        "() => [...document.querySelectorAll('#discord-log li')]"
        f".find(r => (r.getAttribute('data-ids') || '').split(' ').includes('{ids['main_msg']}'))"
        ".getBoundingClientRect().top"))
    plain_view: object = page.evaluate(view_probe)
    check(isinstance(plain_view, list) and len(plain_view) > 0, f"{label}: fixture: no rows in view before the plain jump")
    check(page.evaluate(linked_probe) == [], f"{label}: fixture: a Linked bubble stood before the plain jump")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-plain-before-tap.png"))
    tap_visible(citations.nth(1), "reply citation from a plain row")
    assert_landed(ids["reply_msg"], "reply citation from a plain row")
    check_stable("reply citation from a plain row")
    page.evaluate("() => { const t = window.__backTrace; t.mark('go_back plain'); t.backAt = t.frames.length; }")
    page.go_back()
    plain_probe = f"""() => {{
      const t = window.__backTrace;
      const after = t.frames.slice(t.backAt);
      const first = after.findIndex(f => f[2] !== null && Math.abs(f[2] - {plain_top}) <= {BACK_TOLERANCE_PX});
      if (first < 0) return null;
      const watched = after.slice(first);
      const drift = Math.max(...watched.map(f => (f[2] === null ? Infinity : Math.abs(f[2] - {plain_top}))));
      return {{first: t.backAt + first, frames: watched.length, drift,
               moved: watched.filter(f => f[2] === null || Math.abs(f[2] - {plain_top}) > {BACK_TOLERANCE_PX}).slice(0, 8)}};
    }}"""
    try:
        page.wait_for_function(
            f"() => {{ const p = ({plain_probe})(); return p !== null && (p.frames >= {BACK_WATCH_FRAMES} || p.moved.length > 0); }}",
            timeout=20_000)
    except Exception as error:
        raise back_failure("Back from a plain row", ids["main_msg"], plain_top, error) from error
    plain_settled: object = page.evaluate(plain_probe)
    check(isinstance(plain_settled, dict) and not plain_settled["moved"],
          f"{label}: Back from a plain row did not hold the row it returned to: {plain_settled}")
    assert isinstance(plain_settled, dict)
    back_trace_stop()
    plain_after: object = page.evaluate(view_probe)
    assert isinstance(plain_view, list) and isinstance(plain_after, list)
    before_rows = {row_id: top for row_id, top in plain_view}
    after_rows = {row_id: top for row_id, top in plain_after}
    shifted = {row_id: (before_rows[row_id], after_rows.get(row_id)) for row_id in before_rows
               if row_id not in after_rows or abs(after_rows[row_id] - before_rows[row_id]) > BACK_TOLERANCE_PX}
    check(not shifted and set(after_rows) == set(before_rows),
          f"{label}: after Back from a plain row the screen is not the one the reader left: shifted {shifted},"
          f" before {plain_view}, after {plain_after}")
    left_linked: object = page.evaluate(linked_probe)
    check(left_linked == [], f"{label}: Back from a plain row left a Linked bubble standing: {left_linked}")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-plain-back-returned.png"))
        (shots / f"{label}-plain-back-sidecar.json").write_text(json.dumps({
            "label": label, "row": ids["main_msg"], "expected_top": plain_top,
            "before": f"{label}-plain-before-tap.png", "after": f"{label}-plain-back-returned.png",
            "rows_in_view_before": plain_view, "rows_in_view_after": plain_after,
            "linked_after": left_linked, "max_drift_px": plain_settled["drift"],
            "watched_frames": plain_settled["frames"]}, indent=2) + "\n")
    assert_stayed("Back from a plain row")

    # (c) a message not yet loaded, loaded in place.
    citations.nth(2).click()
    assert_landed(ids["old_msg"], "not-yet-loaded citation")

    # Footer time link (the reply), also in place.
    page.locator("#discuss-processed summary").click()
    page.wait_for_function("() => document.getElementById('discuss-processed').open", timeout=20_000)
    footer_link = page.locator("#discuss-links .discuss-link").first
    footer_link.scroll_into_view_if_needed()
    footer_link.click()
    assert_landed(ids["reply_msg"], "footer time")

    # Owner 311, full-screen Discuss: stand the panel full, then a footer
    # jump must still leave the summary's nodes and scroll untouched (the
    # mode may drop so the message can land; the summary may not redraw).
    page.click("#discuss-full-toggle")
    page.wait_for_function(
        "() => document.getElementById('discuss-panel').getAttribute('data-mode') === 'maximized'"
        " || document.getElementById('discuss-panel').getAttribute('data-sheet') === 'full'",
        timeout=20_000)
    stash_stable()
    footer_link = page.locator("#discuss-links .discuss-link").first
    footer_link.scroll_into_view_if_needed()
    footer_link.click()
    assert_landed(ids["reply_msg"], "footer time from full Discuss")
    check_stable("footer time from full Discuss")

    # Not found: a persistent reason, no silent no-op.
    citations.nth(3).click()
    page.wait_for_selector("#error-wrap", state="visible", timeout=20_000)
    reason = page.evaluate("() => document.getElementById('error')?.textContent || ''")
    # `#3235`: an unproven stretch offers Load older rather than claiming
    # absence; either is the persistent reason, never a silent no-op.
    check("couldn't be found" in reason or "further back" in reason,
          f"{label}: not-found link gave no persistent reason: {reason!r}")
    page.click("#dismiss-error")

    # Explicit thread open (the root's badge) drills in; Back returns to All.
    # The edge threads the rows, so reload before looking for its badge:
    # a live refresh from the real server carries no membership.
    #
    # The reload also restores Discuss open, and on a desk it restores it as
    # the floating overlay: a long summary stands it at its height cap over
    # the right of the list, where the rows keep their controls, so the
    # badge is under the panel at every scroll position and no amount of
    # scrolling into view uncovers it (on a phone the half sheet is a row
    # of the grid and the list ends at its top edge, which is why the phone
    # walk never saw this). A reader docks the panel beside the list
    # (`#1354`) or closes it; the walk docks it, because Discuss staying
    # open across the drill-in and Back is part of what this step asserts.
    # Which of those stands is read off the page rather than off the
    # viewport: the badge's own centre is hit-tested, the panel is docked
    # only where it is what covers that centre, and the click itself is
    # retried in short trials (`click_when_clear`'s pattern), because a
    # read landing late can move the row between the probe and the press.
    # The hang backstop is the only clock, and failing it names the state.
    page.reload(wait_until="load")
    page.wait_for_selector("#discord-log li[data-id]", state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_selector("#discuss-panel", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    # The summary drawn whole before the badge is priced: an empty panel is
    # shorter than the one a reader faces, and it takes its standing height
    # only when the answer lands in it.
    page.wait_for_function("() => document.querySelectorAll('#discuss-answer a').length === 5",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    page.wait_for_selector("#discord-log li .thread-badge", timeout=browser_waits.HANG_BACKSTOP_MS)
    badge = page.locator("#discord-log li .thread-badge")
    check(badge.count() > 0, f"{label}: root row has no thread badge to open explicitly")
    from playwright.sync_api import TimeoutError as PlaywrightTimeoutError

    badge_probe = f"""() => {{
      const row = [...document.querySelectorAll('#discord-log li')]
        .find(r => (r.getAttribute('data-ids') || '').split(' ').includes("{ids['root_msg']}"));
      const badge = document.querySelector('#discord-log li .thread-badge');
      const panel = document.getElementById('discuss-panel');
      const dock = document.getElementById('discuss-dock-toggle');
      if (!row || !badge || !panel) return {{clear: false, underPanel: false, dockDrawn: false,
        mode: panel ? panel.getAttribute('data-mode') : null, missing: {{row: !row, badge: !badge}}}};
      row.scrollIntoView({{block: 'center'}});
      const r = badge.getBoundingClientRect();
      const a = document.getElementById('scroll-area').getBoundingClientRect();
      const p = panel.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return {{
        clear: r.width > 0 && r.height > 0 && r.top >= a.top && r.bottom <= a.bottom
          && (hit === badge || badge.contains(hit)),
        underPanel: Boolean(hit && panel.contains(hit)),
        dockDrawn: Boolean(dock && dock.getClientRects().length > 0),
        mode: panel.getAttribute('data-mode'),
        badge: [r.left, r.top, r.width, r.height], panel: [p.left, p.top, p.width, p.height],
        list: [a.left, a.top, a.width, a.height],
        hit: hit ? (hit.id ? '#' + hit.id : hit.tagName + '.' + String(hit.className).slice(0, 40)) : null,
      }};
    }}"""
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while True:
        standing = page.evaluate(badge_probe)
        if standing["clear"]:
            try:
                badge.first.click(timeout=2_000)
                break
            except PlaywrightTimeoutError:
                pass  # the row moved under the press; place it and price it again
        elif standing["underPanel"] and standing["dockDrawn"] and standing["mode"] != "docked":
            page.click("#discuss-dock-toggle")
            page.wait_for_function(
                "() => document.getElementById('screen-main').dataset.discuss === 'docked'",
                timeout=browser_waits.HANG_BACKSTOP_MS)
            continue
        if time.monotonic() >= deadline:
            raise AssertionError(f"{label}: the thread badge never stood clear to press"
                                 f" with Discuss open: {standing}")
        page.wait_for_timeout(50)
    page.wait_for_selector("#thread-heading", state="visible", timeout=20_000)
    page.go_back()
    page.wait_for_function(
        "() => document.getElementById('thread-heading')?.hidden"
        " && document.getElementById('thread-select')?.value === 'flat'", timeout=20_000)
    assert_stayed("Back after explicit thread open")

    # Stale link (newer shape than this page): this page cannot route it, so
    # the browser follows its address into a fresh window — and THAT window
    # must fail visibly with the Reload offer, never land silently nowhere.
    with page.expect_popup(timeout=20_000) as popup_info:
        citations.nth(4).click()
    stale_page = popup_info.value
    stale_page.wait_for_selector("#error-wrap", state="visible", timeout=20_000)
    stale = stale_page.evaluate("""() => ({
      text: document.getElementById('error')?.textContent || '',
      action: document.getElementById('error-action')?.textContent || '',
      actionHidden: document.getElementById('error-action')?.hidden,
    })""")
    check("newer than this page" in stale["text"] and stale["action"] == "Reload" and not stale["actionHidden"],
          f"{label}: stale link did not offer Reload: {stale}")
    print(f"summary link ({label}): stayed in All, landed or said why, Back returned")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None)
    args = parser.parse_args()
    shots: Path | None = args.screenshots
    if shots is not None:
        shots.mkdir(parents=True, exist_ok=True)
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    # `#2382 summary-link-test-host-tmp`: the server's files, Chromium's profile and
    # Playwright's artifacts stay in this run's own directory in the build area, removed
    # when the run ends, passed or failed, after the server has exited.
    with browser_scratch.run_scratch("summary-link-check-") as work:
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "summary-link-check-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
        )
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT,
        )
        try:
            browser_waits.wait_for_server(server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            for i in range(SEEDED):
                call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                     {"text": f"seed message {i} with enough words to take a row in the list"})
            with sync_playwright() as pw:
                browser = pw.chromium.launch()
                for scheme in ("light", "dark"):
                    phone = browser.new_context(
                        viewport={"width": 412, "height": 915}, has_touch=True, is_mobile=True,
                        color_scheme=scheme)
                    browser_waits.hot_host_timeouts(phone)
                    walk(phone.new_page(), base, f"phone-412-{scheme}", shots)
                    desk = browser.new_context(viewport={"width": 1280, "height": 800},
                                                color_scheme=scheme)
                    browser_waits.hot_host_timeouts(desk)
                    walk(desk.new_page(), base, f"desk-1280-{scheme}", shots)
                browser.close()
            print("summary link browser: phone and desk, light and dark walks passed")
            return 0
        finally:
            server.terminate()
            try:
                server.wait(timeout=30)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


if __name__ == "__main__":
    raise SystemExit(main())
