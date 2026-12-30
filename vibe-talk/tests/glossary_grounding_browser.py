#!/usr/bin/env python3
"""The glossary popover says whether a definition's dependencies hold (`#3462`).

`#3462 wtf-grounding-page`, against the REAL server (the release binary,
`--fake-discord` as its only fake beside a loopback model stub nothing
here needs to call, a throwaway store and message cache in
`browser_scratch`). The walk writes dated definition events (`#3456`)
into the store before the server starts — a term that closes, a term
leaning on one nobody defined, a closure wider than the bound, a row
whose source moved, and a term redefined after its dependency arrived
— because a fake API handing the page its own verdicts would let the
page pass on a mark nobody serves. The server's own answers are
checked first, press, term list and dated check together, so a page
claim can't pass on a closure the server never computed. The dated
cases are words-only, a learned term and a reviewed one alike:
neither carries an explicit edge to the zephyr cache, since no
reviewed or model-learned definition ever does, and an explicit edge
in this fixture is exactly what once hid a server that called the
January closure grounded.

Then the page. Tapped terms draw the definition from the term list at
once and fill the dated verdict in behind it: grounded where the terms
it leans on hold, not grounded where one doesn't — with the missing
term named, since it isn't in the term list for the page to find — and
not fully checked where the bound stopped, the remainder counted
rather than dropped. A dependency opens in place with its definition
and source, the link in the message and the glossary panel read the
same standing verdict, and a moved source isn't listed as known.

`--screenshots DIR` is the ungated evidence instead of the walk: phone
and desktop, light and dark, each with the grounded, dangling and
unattempted popovers — twelve stills, every state asserted and the
popover checked whole inside the frame before its shutter. The
dangling still stands with a dependency opened, since that's the row a
reader acts on. BUILD.txt names the assets the live shell served and
refuses to name a commit for a `--binary` from elsewhere
(`reader_bar_browser.py`).

Condition waits only, with `browser_waits.hot_host_timeouts` on every
context; the hang backstop reports a hang and budgets nothing.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import threading
import time
import urllib.request
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import browser_scratch
import browser_waits
from documents_browser import READ_TOKEN, ROOT, WRITE_TOKEN, call, check, free_port

if TYPE_CHECKING:
    from playwright.sync_api import Browser, Page, Request

CHANNEL = "100000000000000302"
DAY = 24 * 60 * 60_000
SWEEPS = [f"sweep{at:02d}" for at in range(1, 15)]

Json = dict[str, object]


def iso(ms: int) -> str:
    return datetime.fromtimestamp(ms / 1000, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def event(term: str, definition: str, at_ms: int, *, dependencies: list[str] | None = None,
          moved: bool = False, supersedes: str | None = None) -> Json:
    """One `#3456` definition event, as the store holds it."""
    source: Json = (
        {"kind": "message", "channel": CHANNEL, "message": "999999999",
         "href": f"?c={CHANNEL}&v=main&m=discord:{CHANNEL}:999999999",
         "label": "message, long ago"}
        if moved else
        {"kind": "link", "href": f"https://example.test/{term.replace(' ', '-')}",
         "label": f"{term} site"})
    held: Json = {
        "v": 2, "event": "definition",
        "id": f"def-{term.replace(' ', '-')}-{at_ms}",
        "term": term, "norm": term.lower(), "channel": CHANNEL,
        "definition": definition, "site": source, "author": "coding-agent",
        "origin": "learned", "recorded": iso(at_ms + 60_000),
        "effective_ms": at_ms, "start_known": True,
        "dependencies": dependencies or [], "case_sensitive": False,
    }
    if supersedes is not None:
        held["supersedes"] = supersedes
    return held


class ModelStub(BaseHTTPRequestHandler):
    """Glossary lookups need a summarizer configured; nothing here calls it."""

    calls = 0

    def do_POST(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
        ModelStub.calls += 1
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        json.loads(raw or b"{}")
        body = json.dumps({
            "content": [{"type": "text", "text": "{\"term\": null}"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 30, "output_tokens": 5},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args: object) -> None:
        pass


class Server:
    """One throwaway real server, dated glossary events seeded before it starts."""

    def __init__(self, work: Path, binary: Path) -> None:
        self.model = ThreadingHTTPServer(("127.0.0.1", free_port()), ModelStub)
        threading.Thread(target=self.model.serve_forever, daemon=True).start()
        port = free_port()
        self.base = f"http://127.0.0.1:{port}"
        self.now = int(time.time() * 1000)
        now = self.now
        (work / "model-key").write_text("glossary-grounding-stub-key\n")
        (work / "glossary.md").write_text(
            "# Synthetic glossary\n\n- **gate**: the validation run a change passes\n"
            "- **harbor light**: the lamp the zephyr cache switches on\n")
        glossary = work / "glossary"
        glossary.mkdir()
        # No explicit edge. The words are the whole statement, as they
        # are for a definition a model filed, so the dated check below
        # proves discovery reads the all-time register.
        moonbase_first = event(
            "moonbase", "the nightly sweep the zephyr cache feeds", now - 30 * DAY)
        events = [
            event("beta sweep", "the nightly cleanup of old files", now - 40 * DAY),
            moonbase_first,
            event("zephyr cache", "a cache for runner results", now - 10 * DAY),
            # Redefined once its dependency had arrived, so the standing
            # meaning closes and the January one didn't.
            event("moonbase", "the crew that runs the beta sweep through the gate",
                  now - 5 * DAY, supersedes=str(moonbase_first["id"])),
            event("alpha lane", "the crew that runs the beta sweep through the gate",
                  now - 4 * DAY, dependencies=["wave three"]),
            *[event(name, "a nightly cleanup of old files", now - 40 * DAY) for name in SWEEPS],
            event("wide lane", "the crew that runs every sweep in the fleet",
                  now - 3 * DAY, dependencies=SWEEPS),
            event("splice", "the assembly output", now - 3 * DAY, moved=True),
        ]
        (glossary / "definition-events.jsonl").write_text(
            "".join(json.dumps(held) + "\n" for held in events))
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "glossary-grounding-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            '[summaries]\n'
            f'catchup_warmup_files = ["{work}/glossary.md"]\n'
            '[summaries.llm]\ndialect = "anthropic"\n'
            f'base_url = "http://127.0.0.1:{self.model.server_address[1]}"\n'
            f'api_key_file = "{work}/model-key"\n')
        self.log = work / "server.log"
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log.open("wb"), stderr=subprocess.STDOUT)
        browser_waits.wait_for_server(
            self.process, lambda: call(self.base, "GET", "/healthz", READ_TOKEN), self.log)
        # Recent and minutes apart, so nothing combines and the serving
        # cache holds the lot. Each message names one term.
        self.ids: dict[str, str] = {}
        for at, (name, text) in enumerate([
                ("moonbase", "The moonbase finished cleanly and filed its note."),
                ("alpha", "The alpha lane is waiting on a review this morning."),
                ("wide", "The wide lane took the whole fleet last night."),
                ("splice", "The splice landed without anyone watching it.")]):
            answer = call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/fake-seed",
                          WRITE_TOKEN,
                          {"author": "ada", "text": text,
                           "at_ms": now - (40 - at * 10) * 60_000})
            self.ids[name] = str(answer["id"])
        for query in ("view=main&limit=50", "view=flat&limit=50"):
            self.timeline(query)

    def timeline(self, query: str) -> Json:
        """One untagged timeline read, re-issued while the server says pending."""
        deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
        while True:
            page = call(self.base, "GET",
                        f"/api/v1/channels/{CHANNEL}/timeline?{query}", WRITE_TOKEN)
            pending = bool(page.get("older_pending")) or (
                bool(page.get("refresh_failed")) and not page.get("messages"))
            if not pending or time.monotonic() >= deadline:
                return page
            time.sleep(0.05)

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)
        self.model.shutdown()


def grounding_of(document: Json) -> Json:
    held = document.get("grounding")
    check(isinstance(held, dict), f"no grounding verdict in {document}")
    return cast(Json, held)


def dependencies_of(grounding: Json) -> list[Json]:
    return cast(list[Json], grounding.get("dependencies") or [])


def check_server(server: Server) -> None:
    """The server's own verdicts first, before any browser judges the page."""
    config = call(server.base, "GET", "/api/v1/client-config", WRITE_TOKEN)
    check(config.get("glossary_available") is True,
          f"the glossary isn't available on the walk server: {config.get('glossary_available')!r}")
    press = call(server.base, "POST", f"/api/v1/channels/{CHANNEL}/glossary/lookup",
                 WRITE_TOKEN, {"selected": "alpha lane"})
    check(press.get("state") == "found" and press.get("cached") is True,
          f"the press didn't answer from the glossary: {press}")
    held = grounding_of(press)
    check(held["status"] == "dangling" and held["reason"] == "missing_dependency",
          f"the press called pidgin understood: {held}")
    named = {str(one["term"]): one for one in dependencies_of(held)}
    check(named["beta sweep"]["status"] == "grounded"
          and named["gate"]["origin"] == "reviewed"
          and named["wave three"]["reason"] == "no_definition",
          f"the press's dependencies aren't the closure: {named}")
    check(ModelStub.calls == 0,
          f"checking dependencies spent {ModelStub.calls} model calls")

    terms = cast(list[Json], call(
        server.base, "GET", f"/api/v1/glossary/terms?channel={CHANNEL}",
        READ_TOKEN).get("terms") or [])
    by_term = {str(one["term"]): one for one in terms}
    check("wave three" not in by_term, "the missing term is in the list after all")
    check(grounding_of(by_term["splice"])["reason"] == "inaccessible_source",
          f"a moved source serves as known: {by_term['splice']}")
    check(grounding_of(by_term["moonbase"])["status"] == "grounded",
          f"the standing moonbase doesn't close: {by_term['moonbase']}")
    check(grounding_of(by_term["harbor light"])["status"] == "grounded",
          f"a reviewed term whose dependency arrived doesn't close: {by_term['harbor light']}")
    wide = grounding_of(by_term["wide lane"])
    check(wide["status"] == "unattempted" and wide["unattempted"] == 2
          and len(dependencies_of(wide)) == 12,
          f"a closure past the bound read as finished: {wide}")

    # The date changes the answer, which is why no verdict in the term
    # list could have stood for every message in an interval. Both
    # terms name the zephyr cache in words alone, so a server that
    # discovered mentions in the dated definitions would call the
    # older check grounded and these stills couldn't be produced.
    def dated(term: str, days_ago: int) -> Json:
        at = server.now - days_ago * DAY
        return grounding_of(call(
            server.base, "GET",
            f"/api/v1/channels/{CHANNEL}/glossary/grounding"
            f"?term={term.replace(' ', '%20')}&at_ms={at}",
            READ_TOKEN))

    def absent(held: Json, why: str) -> None:
        rows = dependencies_of(held)
        check(held["status"] == "dangling" and len(rows) == 1
              and rows[0]["term"] == "zephyr cache"
              and rows[0]["reason"] == "no_definition"
              and rows[0]["origin"] is None and rows[0]["definition"] is None
              and rows[0]["depth"] == 1,
              f"{why}: {held}")

    absent(dated("moonbase", 20),
           "the zephyr cache held before anybody defined it")
    check(dated("moonbase", 7)["status"] == "grounded",
          "the same meaning didn't hold once its dependency arrived")
    # A reviewed term stands at every date, and its dependencies still
    # move under it.
    absent(dated("harbor light", 20),
           "a reviewed definition naming a later term read as grounded")
    check(dated("harbor light", 7)["status"] == "grounded",
          "the same reviewed words didn't hold once the cache arrived")
    print("server: the press names the missing term with no model call, the term list "
          "refuses a moved source as known and counts a wide closure's remainder, "
          "and the dated check changes with the instant")


def until(page: Page, script: str, why: str) -> None:
    browser_waits.wait_until(page, script, why)


def new_page(browser: Browser, width: int, height: int, touch: bool,
             scheme: Literal["light", "dark", "no-preference"] = "no-preference",
             ) -> tuple[Page, list[str], list[str]]:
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
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)});"
        " localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    return page, requests, errors


def check_clean(page: Page, errors: list[str], where: str) -> None:
    check(bool(page.evaluate("() => document.getElementById('error-wrap').hidden")),
          f"{where}: the error banner stands: {page.text_content('#error-wrap')!r}")
    check(not errors, f"{where}: the page threw: {errors}")


def open_channel(page: Page, server: Server, scheme: str, where: str) -> None:
    page.goto(f"{server.base}/?c={CHANNEL}&v=main", wait_until="load")
    ids = " && ".join(
        f"document.querySelector('#discord-log > li[data-id={json.dumps(i)}]')"
        for i in server.ids.values())
    until(page, f"() => {ids} && document.documentElement.getAttribute('data-theme') === {json.dumps(scheme)}",
          f"{where}: the seeded channel didn't open in {scheme}")
    # Terms load on a first selection, never at page load.
    page.click("#channel-compose-text")
    until(page, "() => document.querySelectorAll('#discord-log .glossary-term').length >= 4",
          f"{where}: the glossary terms never linked")


# The popover as the reader meets it: its verdict, its rows with the
# chips and words they carry, the remainder, and where it stands.
POPOVER_JS = """() => {
  const pop = document.getElementById('glossary-popover');
  const box = document.getElementById('glossary-popover-grounding');
  const r = pop.getBoundingClientRect();
  return {hidden: pop.hidden, term: document.getElementById('glossary-popover-term').textContent,
    body: document.getElementById('glossary-popover-body').textContent,
    grounding: box.getAttribute('data-grounding'), groundingHidden: box.hidden,
    state: document.getElementById('glossary-popover-grounding-state').textContent,
    stateInk: getComputedStyle(document.getElementById('glossary-popover-grounding-state')).color,
    more: document.getElementById('glossary-popover-grounding-more').innerText,
    moreHidden: document.getElementById('glossary-popover-grounding-more').hidden,
    rows: [...document.querySelectorAll('#glossary-popover-dependencies > li')].map((li) => ({
      status: li.getAttribute('data-status'), depth: li.getAttribute('data-depth'),
      chip: li.querySelector('.glossary-dependency-chip').textContent,
      visible: li.checkVisibility(), words: li.innerText,
      detail: li.querySelector('.glossary-dependency-detail').hidden})),
    top: r.top, bottom: r.bottom, left: r.left, right: r.right,
    width: window.innerWidth, height: window.innerHeight};
}"""


def popover(page: Page) -> Json:
    return cast(Json, page.evaluate(POPOVER_JS))


def tap_term(page: Page, term: str, status: str, where: str) -> Json:
    """Tap a linked term and wait for its dated verdict, not for a duration."""
    if not page.locator("#glossary-popover").is_hidden():
        page.click("#glossary-popover-close")
    page.locator(f"#discord-log .glossary-term[data-glossary-term={json.dumps(term)}]").first.click()
    until(page,
          f"() => !document.getElementById('glossary-popover').hidden"
          f" && document.getElementById('glossary-popover-term').textContent === {json.dumps(term)}"
          f" && document.getElementById('glossary-popover-grounding')"
          f".getAttribute('data-grounding') === {json.dumps(status)}",
          f"{where}: {term} didn't settle as {status}")
    page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
    held = popover(page)
    check(cast(float, held["top"]) >= 0 and cast(float, held["left"]) >= 0
          and cast(float, held["right"]) <= cast(float, held["width"]) + 1
          and cast(float, held["bottom"]) <= cast(float, held["height"]) + 1,
          f"{where}: the {term} popover isn't whole in the frame: {held}")
    return held


def check_states(page: Page, where: str, shots: Path | None, label: str) -> list[str]:
    """The three verdicts, each asserted before its shutter where one is owed."""
    names: list[str] = []

    def shot(state: str) -> None:
        if shots is not None:
            name = f"glossary-grounding-{label}-{state}.png"
            page.screenshot(path=str(shots / name))
            names.append(name)

    held = tap_term(page, "moonbase", "grounded", where)
    check(str(held["state"]).startswith("Grounded —")
          and {str(row["status"]) for row in cast(list[Json], held["rows"])} == {"grounded"},
          f"{where}: the grounded popover doesn't say its terms hold: {held}")
    shot("grounded")

    held = tap_term(page, "alpha lane", "dangling", where)
    rows = cast(list[Json], held["rows"])
    check(str(held["state"]).startswith("Not grounded —"),
          f"{where}: a dangling definition wasn't called not grounded outright: {held['state']}")
    check(any(row["chip"] == "Dangling" and "wave three" in str(row["words"])
              and "no definition stood for it" in str(row["words"]) for row in rows),
          f"{where}: the missing term isn't named as dangling: {rows}")
    check(any(row["chip"] == "Grounded" and "beta sweep" in str(row["words"]) for row in rows),
          f"{where}: the term that holds isn't beside the one that doesn't: {rows}")
    # One click opens a dependency where it stands.
    page.locator("#glossary-popover-dependencies .glossary-dependency-open",
                 has_text="beta sweep").first.click()
    until(page,
          "() => [...document.querySelectorAll('.glossary-dependency-detail')]"
          ".some((one) => !one.hidden && one.innerText.includes('nightly cleanup'))",
          f"{where}: one click didn't open the dependency")
    held = popover(page)
    check(cast(float, held["bottom"]) <= cast(float, held["height"]) + 1,
          f"{where}: the opened dependency pushed the popover out of the frame: {held}")
    shot("dangling")

    held = tap_term(page, "wide lane", "unattempted", where)
    check(str(held["state"]).startswith("Not fully checked —"),
          f"{where}: an unfinished closure borrowed the grounded wording: {held['state']}")
    check(len(cast(list[Json], held["rows"])) == 12 and held["moreHidden"] is False
          and "Unattempted" in str(held["more"])
          and "2 more dependencies weren't checked" in str(held["more"]),
          f"{where}: the bound's remainder was dropped rather than labelled: {held}")
    shot("unattempted")
    return names


def walk(browser: Browser, server: Server) -> None:
    corners: list[tuple[str, int, int, bool, Literal["light", "dark"]]] = [
        ("phone", 412, 915, True, "dark"), ("desktop", 1280, 800, False, "light")]
    for regime, width, height, touch, scheme in corners:
        page, requests, errors = new_page(browser, width, height, touch, scheme)
        open_channel(page, server, scheme, regime)
        links = cast(list[Json], page.evaluate(
            "() => [...document.querySelectorAll('#discord-log .glossary-term')].map((one) => ({"
            "term: one.getAttribute('data-glossary-term'), classes: one.className,"
            " grounding: one.getAttribute('data-grounding'),"
            " underline: getComputedStyle(one).textDecorationColor}))"))
        by_term = {str(one["term"]): one for one in links}
        check("glossary-term-ungrounded" in str(by_term["alpha lane"]["classes"])
              and "glossary-term-ungrounded" in str(by_term["wide lane"]["classes"])
              and "glossary-term-ungrounded" in str(by_term["splice"]["classes"]),
              f"{regime}: a term that doesn't hold kept the plain underline: {links}")
        check("glossary-term-ungrounded" not in str(by_term["moonbase"]["classes"])
              and by_term["alpha lane"]["underline"] != by_term["moonbase"]["underline"],
              f"{regime}: the underline doesn't tell the verdicts apart: {links}")
        check_states(page, regime, None, regime)
        checks = [one for one in requests if "/glossary/grounding?" in one]
        check(len(checks) >= 3 and all("at_ms=" in one for one in checks),
              f"{regime}: a tap didn't ask for its message's instant: {checks}")
        # The panel reads the standing verdict too, moved source included.
        page.click("#glossary-popover-open")
        until(page, "() => !document.getElementById('glossary-panel').hidden"
                    " && document.querySelectorAll('.glossary-entry').length > 4",
              f"{regime}: the glossary didn't open")
        panel = str(page.evaluate(
            "() => document.getElementById('glossary-panel-list').innerText"))
        check("Not grounded" in panel and "Not fully checked" in panel
              and "can't still link this definition's source" in panel,
              f"{regime}: the panel lists dangling rows plain: {panel[:600]}")
        page.click("#glossary-panel-close")
        check_clean(page, errors, regime)
        page.context.close()
    print("page: grounded, dangling with the missing term named and a dependency opened "
          "in place, and not fully checked with the remainder counted, on a phone and a "
          "desk, with the links and the panel reading the same standing verdict")


def stills(browser: Browser, server: Server, folder: Path, binary: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    names: list[str] = []
    combos: list[tuple[str, int, int, bool]] = [("phone", 412, 915, True),
                                                ("desktop", 1280, 800, False)]
    for regime, width, height, touch in combos:
        for scheme in ("light", "dark"):
            label = f"{regime}-{scheme}"
            page, _requests, errors = new_page(browser, width, height, touch, scheme)
            open_channel(page, server, scheme, label)
            names.extend(check_states(page, label, folder, label))
            check_clean(page, errors, label)
            page.context.close()
    write_build_stamp(folder, server, binary)
    check(len(names) == 12, f"{len(names)} stills, not twelve")
    print(f"glossary_grounding_browser: {len(names)} stills in {folder}")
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
                        help="write the twelve-still evidence and BUILD.txt here, "
                             "instead of running the walk")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    args = parser.parse_args()
    args.binary = args.binary.absolute()
    if not args.binary.exists():
        raise SystemExit(f"no server binary at {args.binary}: cargo build --release first")
    from playwright.sync_api import sync_playwright
    with browser_scratch.run_scratch("glossary-grounding-") as work:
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
    print("glossary_grounding_browser: PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
