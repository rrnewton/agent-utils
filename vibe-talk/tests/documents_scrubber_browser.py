"""The document scrubber navigator, against the REAL server (`#1541`).

Seeds large synthetic documents (hundreds of blocks, nested sections,
one huge leaf section of 118 paragraphs), one author-numbered document,
one document with a table between two paragraphs, and canary documents
with a long paragraph and a four-row table BEFORE their target sections
(`#2266`: the server reads those as several spoken pieces, so a seek in
the prepared list's own numbering lands early). Every read walk runs on
BOTH voices — the cloud voice (the default; the fake sidecar records
every text it is asked to say) and the device voice — at phone
(393x852) and desktop (1280x800) widths, checking: section numbers drawn
ON the document before each heading (and never duplicated beside an
author's own numbers); no navigator at the reader's head; while a
document read stands, exactly two navigator rows inside the orange
scrubber (the section tree unfolded to the current section, over that
section's chunk blocks), fitting on screen with the flat per-block
timeline hidden; tapping a section, a chunk or the document body starts
the read at exactly that block with the reading light on it (the FIRST
block lit after the tap, recorded in the page, and the first words
spoken), the table's chunk between its neighbouring paragraphs. A
frontier document at the owner's own size (`#3397 frontier-top-row`)
holds the top row exact in both directions — ellipses, aunts and
uncles, a collapsed top-level section expanding as the read crosses
it — by touch and by keyboard. All waits are on page state, never on
the clock (owner rule 346). Screenshots land in $DOCNAV_SCREENSHOTS
when that names a directory; `--screenshots DIR` runs only the frontier
stills, phone and desktop in light and dark, with BUILD.txt.
"""

import argparse
import json
import os
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import Literal, cast

from playwright.sync_api import BrowserContext, Locator, Page, sync_playwright

from browser_audio import CHROMIUM_AUDIO_ARGS
import documents_read_browser as harness
import browser_waits

ROOT = harness.ROOT
CHANNEL = harness.CHANNEL
READ_TOKEN = harness.READ_TOKEN
WRITE_TOKEN = harness.WRITE_TOKEN
check = harness.check
call = harness.call
free_port = harness.free_port


def big_document(label: str) -> str:
    lines = [f"# The {label} field report", "", f"Opening words of the {label} document.", ""]
    for s in range(1, 13):
        lines += [f"## Part {s} of {label}", ""]
        for ss in range(1, 4):
            lines += [f"### Part {s}.{ss} of {label}", ""]
            count = 118 if (s, ss) == (3, 2) else 6
            for b in range(count):
                lines += [f"Paragraph {s}.{ss} number {b} of {label} carries plain words "
                          "for the reading light to rest on here.", ""]
    return "\n".join(lines)


AUTHORED = """# Authored notes

## 3. First authored section

Authored opening paragraph with plain words to read aloud here.

## 4. Second authored section

Authored closing paragraph with plain words to read aloud here.
"""


def frontier_document(label: str) -> str:
    """`#3397`: the owner's example at real size. Sixteen top-level
    sections counting the Introduction; 13 has six children, 13.1 five
    and 13.3 six, 14 has children and grandchildren of its own, and
    every other section has children too, so a row that wrongly expands
    one is caught by name. Each section carries a paragraph of its own
    before its children, so the read can stand in a parent itself."""
    lines = [f"# The {label} frontier report", "", f"Opening words of the {label} document.", ""]
    for s in range(1, 16):
        lines += [f"## Part {s} of {label}", "", f"Part {s} opening words of {label} here.", ""]
        for ss in range(1, (6 if s == 13 else 2) + 1):
            lines += [f"### Part {s}.{ss} of {label}", "",
                      f"Part {s}.{ss} opening words of {label} here.", ""]
            grandchildren = {(13, 1): 5, (13, 3): 6, (14, 1): 2, (14, 2): 1}.get((s, ss), 0)
            for sss in range(1, grandchildren + 1):
                lines += [f"#### Part {s}.{ss}.{sss} of {label}", "",
                          f"Part {s}.{ss}.{sss} opening words of {label} here.", ""]
    return "\n".join(lines)


def first_spoken_after(page: Page, marker: int) -> str:
    spoken = cast(list[dict[str, object]], page.evaluate("() => window.deviceSpeech"))
    texts = [str(entry["text"]) for entry in spoken[marker:]]
    return texts[0] if texts else ""


def sidecar_texts() -> list[str]:
    with harness.SidecarHandler.lock:
        return list(harness.SidecarHandler.texts)


def spoken_marker(page: Page, voice: str) -> int:
    if voice == "cloud":
        return len(sidecar_texts())
    return int(page.evaluate("() => window.deviceSpeech.length"))


def wait_spoken(page: Page, voice: str, marker: int, words: str) -> str:
    """The first words said after `marker` that name `words`, either voice.

    Device speech is already recorded by the time its light lands; cloud
    speech is waited for on the sidecar's record. A restart's first
    synthesis can queue behind a few the previous read had in flight
    (it fetched ahead while the tap was still landing), so the first
    few new texts are looked through; a wrong landing says its own
    block there and reaches `words` only by playing on to it.
    """
    if voice != "cloud":
        spoken = first_spoken_after(page, marker)
        check(words in spoken, f"the device voice did not start at {words!r}: {spoken[:60]!r}")
        return spoken
    deadline = time.time() + 20
    while time.time() < deadline:
        new = sidecar_texts()[marker:]
        for text in new[:6]:
            if words in text:
                return text
        if len(new) >= 6:
            break
        time.sleep(0.1)
    check(False, f"the cloud voice did not start at {words!r}; new texts: {sidecar_texts()[marker:marker + 6]!r}")
    return ""


def wait_said(page: Page, voice: str, marker: int, words: str) -> None:
    """`words` are said at all after `marker` (the canary's cloud arm:
    its document is small enough that synthesis lookahead cannot hide
    a landing, and the lit log + count carry the exact order)."""
    if voice != "cloud":
        wait_spoken(page, voice, marker, words)
        return
    deadline = time.time() + 20
    while time.time() < deadline:
        if any(words in text for text in sidecar_texts()[marker:]):
            return
        time.sleep(0.1)
    check(False, f"the cloud voice never said {words!r} after the tap; "
                 f"new texts: {sidecar_texts()[marker:marker + 6]!r}")


def set_voice(page: Page, touch: bool, voice: str) -> None:
    """The bar's voice toggle: checked is the cloud (agent) voice."""
    want = "true" if voice == "cloud" else "false"
    if page.locator("#audio-source").get_attribute("aria-checked") == want:
        return
    page.tap("#audio-source") if touch else page.click("#audio-source")
    page.wait_for_function(
        "(want) => document.getElementById('audio-source').getAttribute('aria-checked') === want",
        arg=want, timeout=20_000)


# The first block lit after a tap, recorded in the page itself: a cloud
# read's one-second blocks move on while a busy host is still polling, so
# the landing is judged from this log, not from whichever block is lit by
# the time the check looks.
LIT_RECORDER = """() => {
  if (window.__litLog) return;
  window.__litLog = [];
  let last = null;
  const grab = () => {
    const lit = document.querySelector('#doc-body [data-reading-block="current"]');
    const text = lit ? (lit.textContent || '').trim() : null;
    if (text !== last) { last = text; if (text) window.__litLog.push(text); }
  };
  new MutationObserver(grab).observe(document.getElementById('doc-body'),
    {attributes: true, subtree: true, attributeFilter: ['data-reading-block']});
  grab();
}"""


def install_lit_log(page: Page) -> None:
    page.evaluate(LIT_RECORDER)


def lit_marker(page: Page) -> int:
    return int(page.evaluate("() => (window.__litLog || []).length"))


def wait_first_lit(page: Page, marker: int, words: str, what: str) -> None:
    """`words` is lit as the tap's landing: within the first few blocks lit
    after `marker` (a cloud read already playing may advance one block
    between marking and tapping; a wrong landing lights its own block
    there instead and reaches `words` only much later, if ever)."""
    try:
        page.wait_for_function(
            """([marker, words]) => {
              const log = window.__litLog || [];
              return log.slice(marker, marker + 3).some((text) => text.includes(words));
            }""", arg=[marker, words], timeout=20_000)
    except Exception:
        log = page.evaluate("([marker]) => (window.__litLog || []).slice(marker, marker + 6)", arg=[marker])
        check(False, f"{what} did not light {words!r} on landing; lit after the tap: {log!r}")


def click_centre(page: Page, locator: Locator, touch: bool, what: str) -> None:
    """Tap `locator` by coordinates, after proving the point hits it."""
    box = locator.bounding_box(timeout=20_000)
    check(box is not None, f"{what} has no box to tap")
    assert box is not None
    x = box["x"] + box["width"] / 2
    y = box["y"] + box["height"] / 2
    handle = locator.element_handle(timeout=20_000)
    check(handle is not None, f"{what} is not on the page")
    hit = handle.evaluate(
        "(el, [x, y]) => document.elementFromPoint(x, y) === el || el.contains(document.elementFromPoint(x, y))",
        [x, y])
    if hit is not True:
        # Name what covers the point, so a red reads as state, not luck
        # (browser_waits.click_when_clear's idiom).
        stack = page.evaluate(
            """([x, y]) => document.elementsFromPoint(x, y).slice(0, 5)
              .map((n) => n.id || n.className || n.tagName)""", arg=[x, y])
        check(False, f"the centre of {what} is covered by {stack!r} at ({x:.0f}, {y:.0f}), box {box}")
    if touch:
        page.touchscreen.tap(x, y)
    else:
        page.mouse.click(x, y)


def scroll_body_to_centre(locator: Locator) -> None:
    """Bring a document-body target to the scroller's centre before tapping it.

    `scroll_into_view_if_needed` is not enough here: a paragraph already
    inside the viewport but under a desk's floating read strip counts as
    in view, so nothing scrolls and the tap's centre stays covered by the
    navigator. A reader scrolls the words clear first; centring does that
    in one act, and the document's foot room for the strip means even its
    last blocks can come clear. A target whose centre is already hittable
    is left exactly where it stands, so a playing read's follow is never
    fought for nothing.
    """
    locator.evaluate(
        """el => {
          const r = el.getBoundingClientRect();
          const at = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          if (!at || (at !== el && !el.contains(at))) el.scrollIntoView({ block: 'center' });
        }""", timeout=20_000)


def row_words(page: Page) -> list[str]:
    """The top row as words (`#3397`): each cell's § number, `…` per ellipsis."""
    return cast(list[str], page.evaluate(
        "() => [...document.querySelectorAll('#doc-nav .doc-nav-sections .doc-nav-num')]"
        ".map((el) => el.textContent)"))


def hold_read(page: Page, touch: bool) -> None:
    """Pause the standing read, so the slice can't move between acts.

    A held tap still cues its block and the arrows still paint theirs,
    which is what lets a walk name the row exactly on a hot host instead
    of chasing a cloud read that advances a block a second.
    """
    page.tap("#read-aloud") if touch else page.click("#read-aloud")
    page.wait_for_function("() => readAloudOwner().nowPlaying?.paused === true", timeout=20_000)


def resume_read(page: Page, touch: bool) -> None:
    page.tap("#read-aloud") if touch else page.click("#read-aloud")
    page.wait_for_function("() => readAloudOwner().nowPlaying?.paused === false", timeout=20_000)


def check_centred(page: Page, what: str) -> None:
    """The row stands where centring should put it, clamped as designed.

    Near either end the product centres only as far as the row allows,
    so this compares the scroll against the centring formula clamped
    to what the painted row can hold, within rounding. A caller that
    needs the check to distinguish centring from a plain restore
    scrolls the row away before its step.
    """
    placed = page.evaluate("""() => {
      const row = document.querySelector('#doc-nav .doc-nav-sections');
      const cell = row.querySelector('[aria-current="true"]');
      const r = row.getBoundingClientRect();
      const c = cell.getBoundingClientRect();
      const wanted = row.scrollLeft + (c.left + c.right) / 2 - (r.left + r.right) / 2;
      return { left: row.scrollLeft,
               wanted: Math.min(Math.max(Math.round(wanted), 0),
                                Math.max(0, row.scrollWidth - row.clientWidth)) };
    }""")
    check(abs(placed["left"] - placed["wanted"]) <= 2,
          f"{what}: the row stands at {placed['left']}, centring wants {placed['wanted']}")


TABLE_DOC = """# Table notes

## Results

Before the table there is a paragraph with plain words to read aloud here now.

| Lever | Cost |
| --- | --- |
| Alpha | 10 |
| Beta | 20 |

After the table there is a paragraph with plain words to read aloud here now.
"""


def canary_document(label: str) -> str:
    """`#2266`: a paragraph over 60 words and a four-row table BEFORE the
    target sections, so the server's spoken pieces outnumber the drawn
    blocks (9 drawn, 13 spoken) and a seek in the wrong numbering lands
    early. Every block carries `label`, so the server's speech cache can
    never answer one voice's walk with the other voice's words."""
    long_para = (
        f"LONG{label}START This opening sentence of the long canary paragraph "
        "carries enough plain words for the reading light to rest on while "
        f"it waits here in the {label} document. The second sentence keeps "
        "adding ordinary words about the weather over the harbour and the "
        "boats coming home in the evening light again today. The third "
        "sentence talks about stores and ledgers and careful counting of "
        "every crate that arrived on the morning cart from the farm beyond "
        "the hill. The final sentence closes the paragraph with a few more "
        f"quiet words so the whole block stands well past sixty words LONG{label}END.")
    return f"""# Canary {label} report

## Alpha {label} start

{long_para}

| Lever | Cost |
| --- | --- |
| ROW-ALPHA-{label} | 10 |
| ROW-BETA-{label} | 20 |
| ROW-GAMMA-{label} | 30 |
| ROW-DELTA-{label} | 40 |

## Beta {label} section

TARGET-{label}-BETA-1 short paragraph carries plain words here.

TARGET-{label}-BETA-2 short paragraph carries plain words here.

### Gamma {label} subsection

TARGET-{label}-GAMMA-1 short paragraph carries plain words here.
"""


def walk_big(page: Page, touch: bool, card_name: str, label: str, width: int, voice: str) -> None:
    def act(selector: str) -> None:
        if touch:
            page.tap(selector)
        else:
            page.click(selector)

    def tap_cell(locator: Locator) -> None:
        locator.tap() if touch else locator.click()

    card = page.locator("#documents-list .doc-card", has_text=card_name).locator(".doc-title")
    if touch:
        card.tap()
    else:
        card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg=f"Paragraph 3.2 number 0 of {label}", timeout=20_000)
    install_lit_log(page)

    # (a) Numbers on the document itself, before the headings.
    secnums = page.evaluate("""() => [...document.querySelectorAll('#doc-body .doc-secnum')]
      .map((el) => [el.textContent, el.parentElement.textContent.replace(el.textContent, '').trim()])""")
    by_title = {title: number for number, title in secnums}
    check(by_title.get(f"Part 1 of {label}") == "1", f"heading Part 1 carries no number 1: {secnums[:4]}")
    check(by_title.get(f"Part 3.2 of {label}") == "3.2", f"heading Part 3.2 carries no number 3.2: {secnums[:6]}")
    title_numbered = page.evaluate("""() => {
      const h1 = document.querySelector('#doc-body h1');
      return h1 !== null && h1.querySelector('.doc-secnum') !== null;
    }""")
    check(not title_numbered, "the title heading is numbered, but the design leaves it unnumbered")

    # `#1541`: before any read, no navigator at the reader's head — it
    # lives in the scrubber, which is not up yet.
    at_head = page.evaluate("() => document.querySelectorAll('#docs-reader #doc-nav').length")
    check(at_head == 0, "the navigator is still mounted at the reader's head")
    nav_hidden = page.evaluate("() => document.getElementById('doc-nav').hidden === true")
    check(nav_hidden, "the navigator shows before a document read stands")

    # Read with this walk's voice: the scrubber comes up carrying the
    # two rows (sections over the current section's chunks), and the
    # flat per-block timeline gives way to them.
    set_voice(page, touch, voice)
    act("#read-aloud")
    page.wait_for_function(
        "() => document.querySelectorAll('#doc-body [data-reading-block=\"current\"]').length === 1",
        timeout=20_000)
    page.wait_for_selector("#read-steer #doc-nav:not([hidden]) .doc-nav-row", timeout=20_000)
    rows = page.evaluate("() => document.querySelectorAll('#doc-nav .doc-nav-row').length")
    check(rows == 2, f"the scrubber navigator shows {rows} rows at {width}px, want exactly 2")
    # `#3397 frontier-top-row`, held at a known section rather than
    # racing the playing read: the top level stands whole, and no
    # section the read isn't in shows its subsections. Chunk ticks
    # carry no numbers.
    hold_read(page, touch)
    lit_at = lit_marker(page)
    tap_cell(page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 1 "]').first)
    wait_first_lit(page, lit_at, "Part 1 of", "tapping section 1")
    check(row_words(page) == [f"§{s}" for s in range(13)],
          f"sections the read isn't in still show their detail: {row_words(page)!r}")
    resume_read(page, touch)
    tick_texts = page.evaluate(
        "() => [...document.querySelectorAll('#doc-nav .doc-nav-chunk')].map((el) => el.textContent)")
    check(all(text == "" for text in tick_texts), f"chunk ticks still carry numbers: {tick_texts[:6]!r}")
    timeline_display = page.evaluate(
        "() => getComputedStyle(document.getElementById('read-timeline')).display")
    check(timeline_display == "none",
          f"the flat timeline still shows beside the document rows: display={timeline_display}")
    fit = page.evaluate("""() => {
      const nav = document.getElementById('doc-nav');
      const steer = document.getElementById('read-steer');
      const box = steer.getBoundingClientRect();
      return { scroll: nav.scrollWidth, client: nav.clientWidth,
               left: box.left, right: box.right, vw: window.innerWidth };
    }""")
    # Rows scroll sideways inside the strip by design (`#2266`); the
    # strip itself must stay on screen.
    check(fit["left"] >= -1 and fit["right"] <= fit["vw"] + 1,
          f"the scrubber spills off screen at {width}px: {fit}")

    # Tap a section: the read starts at that section's first block and
    # the light lands on it — first lit after the tap, first words said.
    marker = spoken_marker(page, voice)
    lit_at = lit_marker(page)
    tap_cell(page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 2 "]').first)
    wait_first_lit(page, lit_at, "Part 2 of", "tapping section 2")
    # Spoken order proves the start only on the device voice: cloud
    # synthesis runs ahead of playback, so its record cannot order a
    # restart against the read it replaced (the canary walk asserts
    # cloud speech on a document small enough to bound that).
    if voice != "cloud":
        wait_spoken(page, voice, marker, "Part 2 of")

    # Deep navigation (`#3397`), held so the slice can't move between
    # acts: section 3 stands whole until the read crosses into 3.1,
    # which opens 3 to its neighbours and one ellipsis, and 3.2 is a
    # press from there. It stands current and highlighted, scrolled
    # into its row's view.
    hold_read(page, touch)
    lit_at = lit_marker(page)
    tap_cell(page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 3 "]').first)
    wait_first_lit(page, lit_at, "Part 3 of", "tapping section 3")
    check(row_words(page) == [f"§{s}" for s in range(13)],
          f"3's detail showed before the read crossed into it: {row_words(page)!r}")
    lit_at = lit_marker(page)
    act("#read-next")
    wait_first_lit(page, lit_at, "Part 3.1 of", "stepping into 3.1")
    check(row_words(page) == ["§0", "§1", "§2", "§3", "§3.1", "§3.2", "…"]
          + [f"§{s}" for s in range(4, 13)],
          f"the slice at 3.1 is {row_words(page)!r}")
    lit_at = lit_marker(page)
    tap_cell(page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 3.2 "]').first)
    wait_first_lit(page, lit_at, "Part 3.2 of", "tapping section 3.2")
    check(row_words(page) == ["§0", "§1", "§2", "§3", "§3.1", "§3.2", "§3.3"]
          + [f"§{s}" for s in range(4, 13)],
          f"the slice at 3.2 is {row_words(page)!r}")
    deep_rows = page.evaluate("() => document.querySelectorAll('#doc-nav .doc-nav-row').length")
    check(deep_rows == 2, f"deep in 3.2 the navigator shows {deep_rows} rows at {width}px, want 2")
    current_section = page.evaluate(
        "() => document.querySelector('#doc-nav .doc-nav-section[aria-current=\"true\"] .doc-nav-num')?.textContent")
    check(current_section == "§3.2", f"the current section is {current_section!r}, want §3.2 highlighted")
    in_row = page.evaluate("""() => {
      const cell = document.querySelector('#doc-nav .doc-nav-section[aria-current="true"]');
      const row = cell?.closest('.doc-nav-row');
      if (!cell || !row) return false;
      const cellBox = cell.getBoundingClientRect();
      const rowBox = row.getBoundingClientRect();
      return cellBox.left >= rowBox.left - 1 && cellBox.right <= rowBox.right + 1;
    }""")
    check(in_row is True, "the current section cell is scrolled out of its row")
    fit = page.evaluate("""() => {
      const nav = document.getElementById('doc-nav');
      const steer = document.getElementById('read-steer');
      const box = steer.getBoundingClientRect();
      return { scroll: nav.scrollWidth, client: nav.clientWidth,
               left: box.left, right: box.right, vw: window.innerWidth };
    }""")
    check(fit["left"] >= -1 and fit["right"] <= fit["vw"] + 1,
          f"deep in 3.2 the scrubber spills at {width}px: {fit}")

    # A chunk tap lands on exactly its own block: the tick addressed
    # 3.2 ¶ 2 is the section's second paragraph (the heading tick
    # addresses as the section itself).
    lit_at = lit_marker(page)
    tap_cell(page.locator('#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 3.2 ¶ 2"]').first)
    wait_first_lit(page, lit_at, f"Paragraph 3.2 number 1 of {label}", "tapping chunk ¶ 2 of 3.2")

    shots = os.environ.get("DOCNAV_SCREENSHOTS", "")
    if shots:
        Path(shots).mkdir(parents=True, exist_ok=True)
        page.screenshot(path=str(Path(shots) / f"scrubber-{label}-{width}.png"))


ROOTS_15 = [f"§{s}" for s in range(16)]
DEEP_1334 = (ROOTS_15[:14] + ["…", "§13.2", "§13.3", "…", "§13.3.3", "§13.3.4", "§13.3.5", "…",
                              "§13.4", "…", "§14", "§15"])


def walk_frontier(page: Page, touch: bool, card_name: str, label: str,
                  shots: Path | None = None, prefix: str = "") -> None:
    """`#3397 frontier-top-row`, held throughout so every slice is exact:
    the backwards mirror deep in 13.3.4, ellipses pressed in both
    directions (by touch, and on a desk by arrow keys and Enter, with
    focus surviving the refill), then 14 pressed whole and expanding as
    the read crosses its headers into its first subsection."""
    def act(selector: str) -> None:
        page.tap(selector) if touch else page.click(selector)

    def press(locator: Locator) -> None:
        locator.tap() if touch else locator.click()

    def shot(state: str) -> None:
        if shots is not None:
            page.screenshot(path=str(shots / f"{prefix}-{state}.png"))

    card = page.locator("#documents-list .doc-card", has_text=card_name).locator(".doc-title")
    card.tap() if touch else card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg=f"Part 13.3.4 opening words of {label}", timeout=20_000)
    install_lit_log(page)
    set_voice(page, touch, "cloud")
    # The read opens deep, from a marked paragraph, while the strip
    # still stands hidden — the case where a centring keyed to the
    # slice was owed nothing and left the current cell at an edge.
    deep = page.locator("#doc-body > p", has_text=f"Part 13.3.4 opening words of {label}").first
    scroll_body_to_centre(deep)
    click_centre(page, deep, touch, "the 13.3.4 paragraph (marking tap)")
    lit_at = lit_marker(page)
    act("#read-aloud")
    page.wait_for_selector("#read-steer #doc-nav:not([hidden]) .doc-nav-row", timeout=20_000)
    wait_first_lit(page, lit_at, f"Part 13.3.4 opening words of {label}", "Read from the deep mark")
    hold_read(page, touch)
    # However far the playing read got before the hold landed, its
    # section stands centred; the exact slice comes once held.
    check_centred(page, "a read opening deep didn't centre its section")
    lit_at = lit_marker(page)
    press(page.locator('#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 13.3.4"]').first)
    wait_first_lit(page, lit_at, f"Part 13.3.4 of {label}", "tapping the 13.3.4 chunk")
    check(row_words(page) == DEEP_1334, f"the slice at 13.3.4 is {row_words(page)!r}")
    overflow = page.evaluate("""() => {
      const row = document.querySelector('#doc-nav .doc-nav-sections');
      return { scroll: row.scrollWidth, client: row.clientWidth };
    }""")
    check(overflow["scroll"] > overflow["client"],
          f"sixteen top-level sections don't scroll off the row: {overflow}")
    check_centred(page, "a read opening deep didn't centre its section")
    # The context fits, measured rather than trusted to centring: both
    # neighbours' § numbers stand wholly clear of the row's 1.2rem
    # clipped-edge fade, and the nearest ellipsis on each side stands
    # on screen with them.
    geometry = page.evaluate("""() => {
      const row = document.querySelector('#doc-nav .doc-nav-sections');
      const r = row.getBoundingClientRect();
      const cells = [...row.querySelectorAll('.doc-nav-section')];
      const at = cells.findIndex((el) => el.getAttribute('aria-current') === 'true');
      const box = (el) => { const b = el.getBoundingClientRect(); return [b.left, b.right]; };
      return {
        row: [r.left, r.right],
        predecessor: box(cells[at - 1].querySelector('.doc-nav-num')),
        successor: box(cells[at + 1].querySelector('.doc-nav-num')),
        before: box(cells[at - 2]),
        after: box(cells[at + 2]),
        words: [cells[at - 2].textContent, cells[at + 2].textContent],
        rem: parseFloat(getComputedStyle(document.documentElement).fontSize),
      };
    }""")
    check(geometry["words"] == ["…", "…"], f"the nearest ellipses aren't beside the neighbours: {geometry}")
    for side in ("predecessor", "successor"):
        left, right = geometry[side]
        fade = 1.2 * geometry["rem"]
        check(left >= geometry["row"][0] + fade - 1 and right <= geometry["row"][1] - fade + 1,
              f"the {side}'s number stands under the edge fade: {geometry}")
    for side in ("before", "after"):
        left, right = geometry[side]
        check(right > geometry["row"][0] and left < geometry["row"][1],
              f"the nearest ellipsis {side} isn't on screen at all: {geometry}")
    shot("1-deep-13-3-4")

    if not touch:
        # Focus on a section the next slice hides lands on the ellipsis
        # covering it, and the reader's scroll stands through the
        # boundary. Twice, because the two places prove different
        # halves: the centred place near the row's end catches a restore
        # against the unpainted width, where preservation and recentring
        # happen to agree, while an interior place is the only thing
        # that can tell the deliberate guard from its absence. The steps
        # go through the Next control's own click, which leaves focus
        # where the reader put it.
        for chosen in (None, 200):
            page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 13.3.3 "]').first.focus()
            if chosen is not None:
                page.evaluate(
                    f"() => {{ document.querySelector('#doc-nav .doc-nav-sections').scrollLeft = {chosen}; }}")
            deliberate_left = page.evaluate(
                "() => document.querySelector('#doc-nav .doc-nav-sections').scrollLeft")
            if chosen is not None:
                check(deliberate_left == chosen,
                      f"the premise: the row wouldn't take the scroll: {deliberate_left}")
            for words in (f"Part 13.3.4 opening words of {label}", f"Part 13.3.5 of {label}"):
                lit_at = lit_marker(page)
                page.evaluate("() => document.getElementById('read-next').click()")
                wait_first_lit(page, lit_at, words, "stepping past the focused section")
            active = page.evaluate("() => document.activeElement?.getAttribute('aria-label') || ''")
            check(str(active).startswith("3 hidden sections: read from section 13.3.3"),
                  f"focus didn't land on the covering ellipsis: {active!r}")
            # The painted row can hold the chosen place, or this would be
            # a font change rather than a product red.
            holdable = page.evaluate("""() => {
              const row = document.querySelector('#doc-nav .doc-nav-sections');
              return row.scrollWidth - row.clientWidth;
            }""")
            check(holdable >= deliberate_left,
                  f"the premise: the painted row holds {holdable}, not {deliberate_left}")
            left = page.evaluate("() => document.querySelector('#doc-nav .doc-nav-sections').scrollLeft")
            check(left == deliberate_left,
                  f"a deliberate place lost its scroll: {deliberate_left} -> {left}")
            lit_at = lit_marker(page)
            press(page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 13.3.4 "]').first)
            wait_first_lit(page, lit_at, f"Part 13.3.4 of {label}", "returning to 13.3.4")
            check(row_words(page) == DEEP_1334, f"the slice back at 13.3.4 is {row_words(page)!r}")

    # The forwards ellipsis covers exactly 13.3.6 and presses there.
    forwards = page.locator(
        '#doc-nav .doc-nav-ellipsis[aria-label^="1 hidden section: read from section 13.3.6 "]').first
    lit_at = lit_marker(page)
    if touch:
        press(forwards)
    else:
        # Arrow keys walk ellipses like sections, and Enter presses one.
        page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 13.3.5 "]').first.focus()
        page.keyboard.press("ArrowRight")
        active = page.evaluate("() => document.activeElement?.getAttribute('aria-label') || ''")
        check(str(active).startswith("1 hidden section: read from section 13.3.6"),
              f"ArrowRight off 13.3.5 landed on {active!r}, not its ellipsis")
        page.keyboard.press("ArrowRight")
        active = page.evaluate("() => document.activeElement?.getAttribute('aria-label') || ''")
        check(str(active).startswith("Read from section 13.4"),
              f"ArrowRight off the ellipsis landed on {active!r}, not 13.4")
        page.keyboard.press("ArrowLeft")
        page.keyboard.press("Enter")
    wait_first_lit(page, lit_at, f"Part 13.3.6 of {label}", "pressing the forwards ellipsis")
    check(row_words(page) == ROOTS_15[:14]
          + ["…", "§13.2", "§13.3", "…", "§13.3.5", "§13.3.6", "§13.4", "…", "§14", "§15"],
          f"the slice at 13.3.6 is {row_words(page)!r}")
    if not touch:
        active = page.evaluate(
            "() => [document.activeElement?.getAttribute('aria-label') || '',"
            " document.activeElement?.getAttribute('aria-current')]")
        check(str(active[0]).startswith("Read from section 13.3.6") and active[1] == "true",
              f"focus didn't follow the ellipsis to its section: {active!r}")

    # Backwards mirrors it: the hidden run's nearest section is 13.3.4.
    lit_at = lit_marker(page)
    press(page.locator(
        '#doc-nav .doc-nav-ellipsis[aria-label^="4 hidden sections: read from section 13.3.4 "]').first)
    wait_first_lit(page, lit_at, f"Part 13.3.4 of {label}", "pressing the backwards ellipsis")
    check(row_words(page) == DEEP_1334, f"the slice back at 13.3.4 is {row_words(page)!r}")

    # A pressed sibling hiding behind a growing ellipsis: press §13.3.1,
    # touch nothing else, and let the read run. The ellipsis covering it
    # keeps changing the section its button names, so only where focus
    # came from can tell the leftovers from a place.
    lit_at = lit_marker(page)
    press(page.locator('#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 13.3.1"]').first)
    wait_first_lit(page, lit_at, f"Part 13.3.1 of {label}", "tapping the 13.3.1 chunk")
    # Step into its paragraph first: pressing the section from its own
    # heading lights the block already lit, which the log rightly
    # records as no change at all.
    lit_at = lit_marker(page)
    act("#read-next")
    wait_first_lit(page, lit_at, f"Part 13.3.1 opening words of {label}", "stepping into 13.3.1")
    lit_at = lit_marker(page)
    press(page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 13.3.1 "]').first)
    wait_first_lit(page, lit_at, f"Part 13.3.1 of {label}", "pressing section 13.3.1")
    for number in (2, 3, 4, 5, 6):
        # Scrolled away first, as a reader may be: near the end a plain
        # restore clamps to the same place centring chooses, so only a
        # row standing elsewhere can tell the two apart.
        page.evaluate("() => { document.querySelector('#doc-nav .doc-nav-sections').scrollLeft = 0; }")
        for words in (f"Part 13.3.{number - 1} opening words of {label}", f"Part 13.3.{number} of {label}"):
            lit_at = lit_marker(page)
            page.evaluate("() => document.getElementById('read-next').click()")
            wait_first_lit(page, lit_at, words, f"stepping to {words!r}")
        check_centred(page, f"a pressed sibling behind an ellipsis switched centring off at §13.3.{number}")
    lit_at = lit_marker(page)
    press(page.locator('#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 13.3.4"]').first)
    wait_first_lit(page, lit_at, f"Part 13.3.4 of {label}", "returning to 13.3.4")
    check(row_words(page) == DEEP_1334, f"the slice back at 13.3.4 is {row_words(page)!r}")

    # Pressing 14 starts at its heading with the row top-level again,
    # and the row expands as the read crosses the headers below it.
    lit_at = lit_marker(page)
    section14 = page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 14 "]').first
    # A reader scrolls the row to a section off its edge, then presses
    # what they can see: by coordinates, with the hit proved first.
    section14.evaluate("el => el.scrollIntoView({ block: 'nearest', inline: 'center' })")
    click_centre(page, section14, touch, "section cell 14")
    wait_first_lit(page, lit_at, f"Part 14 of {label}", "pressing section 14")
    check(row_words(page) == ROOTS_15, f"14 showed detail at its heading: {row_words(page)!r}")
    shot("2-collapsed-14")
    # Identity over one expansion. Every Next here is a jump, and a
    # jump used to report a stop in the middle of itself, which made
    # the reader rebuild the whole navigator — chunk groups included —
    # on each press; the cells standing through §14.1.1 are the guard
    # on that report, seen from the page.
    page.evaluate("() => { window.__frontierChunks = [...document.querySelectorAll('#doc-nav .doc-nav-chunk')]; }")
    for words, want in (
            (f"Part 14 opening words of {label}", ROOTS_15),
            (f"Part 14.1 of {label}", ROOTS_15[:15] + ["§14.1", "§14.2", "§15"]),
            (f"Part 14.1 opening words of {label}", ROOTS_15[:15] + ["§14.1", "§14.2", "§15"]),
            (f"Part 14.1.1 of {label}",
             ROOTS_15[:15] + ["§14.1", "§14.1.1", "§14.1.2", "§14.2", "§15"])):
        lit_at = lit_marker(page)
        act("#read-next")
        wait_first_lit(page, lit_at, words, f"stepping to {words!r}")
        check(row_words(page) == want, f"the slice at {words!r} is {row_words(page)!r}")
    shot("3-expanded-14-1-1")
    same_chunks = page.evaluate("""() => {
      const now = [...document.querySelectorAll('#doc-nav .doc-nav-chunk')];
      return now.length === window.__frontierChunks.length
        && now.every((el, at) => el === window.__frontierChunks[at]
          && el.getAttribute('data-start') !== null);
    }""")
    check(same_chunks is True, "the chunk row's cells were replaced under the frontier")

    # A move inside one slice still centres: the top level is the same
    # row at §5 and at §11, so a slice-keyed centring would leave §11
    # at whichever edge the press brought it to.
    for number in (5, 11):
        lit_at = lit_marker(page)
        press(page.locator(
            f'#doc-nav .doc-nav-section[aria-label^="Read from section {number} "]').first)
        wait_first_lit(page, lit_at, f"Part {number} of {label}", f"pressing section {number}")
        check(row_words(page) == ROOTS_15, f"the slice at §{number} is {row_words(page)!r}")
        check_centred(page, f"§{number} isn't centred inside its unchanged slice")

    # Focus left on §11 by that press is leftovers, not a place, and
    # it stays leftovers however many boundaries follow: §11.1 centres,
    # and so does §11.2 after it. The steps go through the Next
    # control's own click, so nothing moves focus for us.
    for words in (f"Part 11 opening words of {label}", f"Part 11.1 of {label}",
                  f"Part 11.1 opening words of {label}", f"Part 11.2 of {label}"):
        if "opening" in words:
            page.evaluate("() => { document.querySelector('#doc-nav .doc-nav-sections').scrollLeft = 0; }")
        lit_at = lit_marker(page)
        page.evaluate("() => document.getElementById('read-next').click()")
        wait_first_lit(page, lit_at, words, f"stepping to {words!r}")
        if "opening" not in words:
            check_centred(page, f"stale focus switched centring off at {words!r}")

    # And a reader who scrolls ahead keeps the row: the next block's
    # report, inside the same section, doesn't drag it back.
    page.evaluate("() => { document.querySelector('#doc-nav .doc-nav-sections').scrollLeft = 0; }")
    lit_at = lit_marker(page)
    act("#read-next")
    wait_first_lit(page, lit_at, f"Part 11.2 opening words of {label}", "stepping inside §11.2")
    left = page.evaluate("() => document.querySelector('#doc-nav .doc-nav-sections').scrollLeft")
    check(left == 0, f"a block report dragged the top row back to {left}")

    if not touch:
        # A pointer in the row holds the render, and a drag released
        # well below the strip still lets it land: capture brings the
        # release home, so the navigator can't freeze on a drag nobody
        # is holding any more.
        cell = page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 12 "]').first
        cell.evaluate("el => el.scrollIntoView({ block: 'nearest', inline: 'center' })")
        box = cell.bounding_box(timeout=20_000)
        check(box is not None, "section cell 12 has no box")
        assert box is not None
        x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
        page.mouse.move(x, y)
        page.mouse.down()
        lit_at = lit_marker(page)
        page.evaluate("() => document.getElementById('read-next').click()")
        wait_first_lit(page, lit_at, f"Part 12 of {label}", "stepping under a held pointer")
        current = page.evaluate(
            "() => document.querySelector('#doc-nav .doc-nav-sections [aria-current=\"true\"]')"
            "?.getAttribute('aria-label') || ''")
        check(str(current).startswith("Read from section 11.2"),
              f"the row refilled under a standing pointer: {current!r}")
        page.mouse.move(x - 80, y + 200)
        page.mouse.up()
        page.wait_for_function(
            """() => (document.querySelector('#doc-nav .doc-nav-sections [aria-current="true"]')
              ?.getAttribute('aria-label') || '').startsWith('Read from section 12 ')""",
            timeout=20_000)

        # An unmoved press under a deferred report still reads from the
        # cell under the finger, not from wherever the report got to.
        cell = page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 13 "]').first
        cell.evaluate("el => el.scrollIntoView({ block: 'nearest', inline: 'center' })")
        box = cell.bounding_box(timeout=20_000)
        check(box is not None, "section cell 13 has no box")
        assert box is not None
        page.mouse.move(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
        page.mouse.down()
        for words in (f"Part 12 opening words of {label}", f"Part 12.1 of {label}"):
            lit_at = lit_marker(page)
            page.evaluate("() => document.getElementById('read-next').click()")
            wait_first_lit(page, lit_at, words, "stepping under an unmoved press")
        lit_at = lit_marker(page)
        page.mouse.up()
        wait_first_lit(page, lit_at, f"Part 13 of {label}", "releasing the unmoved press")
        check(row_words(page) == ROOTS_15, f"the slice at §13 is {row_words(page)!r}")


def walk_table(page: Page, touch: bool, voice: str) -> None:
    def tap_cell(locator: Locator) -> None:
        locator.tap() if touch else locator.click()

    card = page.locator("#documents-list .doc-card", has_text="table-doc").locator(".doc-title")
    if touch:
        card.tap()
    else:
        card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg="After the table", timeout=20_000)
    install_lit_log(page)
    set_voice(page, touch, voice)
    page.tap("#read-aloud") if touch else page.click("#read-aloud")
    page.wait_for_selector("#read-steer #doc-nav:not([hidden]) .doc-nav-chunk", timeout=20_000)
    # Section 1's ticks by address: its heading, ¶ 1 before, ¶ 2 the
    # table, ¶ 3 after. Each tap must light exactly that block. On the
    # cloud voice the table is spoken a row at a time (`#2266`): ¶ 3 is
    # the block AFTER those rows, not the fourth spoken piece.
    for address, words in (("Read from 1 ¶ 1", "Before the table"), ("Read from 1 ¶ 3", "After the table")):
        lit_at = lit_marker(page)
        tap_cell(page.locator(f'#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="{address}"]').first)
        wait_first_lit(page, lit_at, words, f"tapping table tick {address}")
    lit_at = lit_marker(page)
    tap_cell(page.locator('#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 1 ¶ 2"]').first)
    wait_first_lit(page, lit_at, "Alpha", "tapping the table chunk")
    lit_tag = page.evaluate(
        "() => document.querySelector('#doc-body [data-reading-block=\"current\"]')?.tagName")
    check(lit_tag == "TABLE", f"the table chunk lit a {lit_tag}, not the table")
    shots = os.environ.get("DOCNAV_SCREENSHOTS", "")
    if shots:
        Path(shots).mkdir(parents=True, exist_ok=True)
        page.screenshot(path=str(Path(shots) / "scrubber-table-393.png"))

def walk_canary(page: Page, touch: bool, card_name: str, label: str, voice: str) -> None:
    """`#2266`: every control after the long paragraph and the table
    lands on its own block — thin arrows a visible chunk a press, fat
    arrows the top row's sections, cells and body by coordinates —
    lit, spoken and counted in model blocks, either voice."""
    def act(selector: str) -> None:
        page.tap(selector) if touch else page.click(selector)

    card = page.locator("#documents-list .doc-card", has_text=card_name).locator(".doc-title")
    card.tap() if touch else card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg=f"TARGET-{label}-GAMMA-1", timeout=20_000)
    install_lit_log(page)
    set_voice(page, touch, voice)
    act("#read-aloud")
    page.wait_for_function(
        "() => document.querySelectorAll('#doc-body [data-reading-block=\"current\"]').length === 1",
        timeout=20_000)
    page.wait_for_selector("#read-steer #doc-nav:not([hidden]) .doc-nav-row", timeout=20_000)

    # Labels and count: a frontier slice (`#3397`) wherever the playing
    # read has got to — holding it here would let the cloud voice prepare
    # the rest, and the body tap below couldn't prove it said anything.
    # The frontier walk names exact slices held; this one only refuses a
    # row that isn't a slice of this document. Ticks stay unnumbered, and
    # the count is in drawn blocks (9) on either voice.
    secnums = row_words(page)
    check(secnums in (["§1", "§2"], ["§1", "§2", "§2.1"]),
          f"the canary section row isn't a slice: {secnums!r}")
    tick_texts = page.evaluate(
        "() => [...document.querySelectorAll('#doc-nav .doc-nav-chunk')].map((el) => el.textContent)")
    check(all(text == "" for text in tick_texts), f"canary ticks carry numbers: {tick_texts!r}")
    if not touch:
        padding = page.evaluate("""() => {
          const main = document.getElementById('screen-main');
          const read = () => getComputedStyle(document.getElementById('scroll-area')).scrollPaddingBottom;
          const before = read();
          main.setAttribute('data-searching', '');
          main.setAttribute('data-react-steer', '');
          const after = read();
          main.removeAttribute('data-searching');
          main.removeAttribute('data-react-steer');
          return [before, after];
        }""")
        check(padding[0] == padding[1],
              f"searching took the reader's strip clearance: {padding!r}")
    count = str(page.evaluate("() => document.getElementById('read-steer-count')?.textContent || ''"))
    check(count.endswith(" of 9"), f"the {voice} count {count!r} does not count the 9 drawn blocks")

    # A body tap first, while the fresh read stands at the top (and
    # before synthesis lookahead can cache its target away).
    lit_at = lit_marker(page)
    marker = spoken_marker(page, voice)
    para = page.locator("#doc-body > p", has_text=f"TARGET-{label}-BETA-2").first
    scroll_body_to_centre(para)
    click_centre(page, para, touch, "the BETA-2 paragraph")
    wait_first_lit(page, lit_at, f"TARGET-{label}-BETA-2", "tapping the BETA-2 paragraph")
    # The canary's words are its own, so the cloud voice may have made this block before the tap: on a
    # loaded host the read's look-ahead gets that far first, and the landing (lit just above) then plays
    # the stored sound. Said at all, from the first text on, is what this can ask.
    wait_said(page, voice, 0 if voice == "cloud" else marker, f"TARGET-{label}-BETA-2")

    # A section cell by coordinates, back to the top section.
    lit_at = lit_marker(page)
    click_centre(page, page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 1 "]').first,
                 touch, "section cell 1")
    wait_first_lit(page, lit_at, f"Alpha {label} start", "tapping section §1")

    # Thin arrows step one visible chunk a press, the table whole.
    for words in (f"LONG{label}START", f"ROW-ALPHA-{label}", f"Beta {label} section"):
        lit_at = lit_marker(page)
        act("#read-next")
        wait_first_lit(page, lit_at, words, f"thin Next to {words!r}")

    # Fat arrows step the top row's sections.
    lit_at = lit_marker(page)
    act("#read-section-next")
    wait_first_lit(page, lit_at, f"Gamma {label} subsection", "fat Next section")

    # Later taps assert speech only on the device voice: a cloud
    # restart replays the server's speech cache without asking the
    # sidecar again, so its record goes quiet where the landing is
    # right; the lit log carries those landings.
    lit_at = lit_marker(page)
    marker = spoken_marker(page, voice)
    click_centre(page, page.locator('#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 2.1 ¶ 1"]').first,
                 touch, "the subsection's paragraph tick")
    wait_first_lit(page, lit_at, f"TARGET-{label}-GAMMA-1", "tapping the subsection's paragraph tick")
    if voice != "cloud":
        wait_spoken(page, voice, marker, f"TARGET-{label}-GAMMA-1")

    lit_at = lit_marker(page)
    marker = spoken_marker(page, voice)
    click_centre(page, page.locator('#doc-nav .doc-nav-section[aria-label^="Read from section 2 "]').first,
                 touch, "section cell 2")
    wait_first_lit(page, lit_at, f"Beta {label} section", "tapping section §2")
    if voice != "cloud":
        wait_spoken(page, voice, marker, f"Beta {label} section")

    shots = os.environ.get("DOCNAV_SCREENSHOTS", "")
    if shots:
        Path(shots).mkdir(parents=True, exist_ok=True)
        page.screenshot(path=str(Path(shots) / f"scrubber-canary-{label}-{voice}.png"))


def walk_geometry(page: Page) -> None:
    """`#2266` step C: the strip holds one size at every position on a
    desk, its width drags wider by its right-edge handle, the width is
    remembered across a reload, and a double-click restores it."""
    card = page.locator("#documents-list .doc-card", has_text="canary-cloud").locator(".doc-title")
    card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg="TARGET-cloudcanary-GAMMA-1", timeout=20_000)
    install_lit_log(page)
    set_voice(page, False, "cloud")
    page.click("#read-aloud")
    page.wait_for_selector("#read-steer #doc-nav:not([hidden]) .doc-nav-row", timeout=20_000)

    def strip_box() -> dict[str, float]:
        return cast(dict[str, float], page.evaluate("""() => {
          const box = document.getElementById('read-steer').getBoundingClientRect();
          return { w: Math.round(box.width), h: Math.round(box.height) };
        }"""))

    def reopen_and_read() -> None:
        page.reload(wait_until="load")
        page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
        page.locator("#documents-list .doc-card", has_text="canary-cloud").first.locator(".doc-title").click()
        page.wait_for_function(
            "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
            arg="TARGET-cloudcanary-GAMMA-1", timeout=20_000)
        install_lit_log(page)
        set_voice(page, False, "cloud")
        page.click("#read-aloud")
        page.wait_for_selector("#read-steer #doc-nav:not([hidden]) .doc-nav-row", timeout=20_000)

    first = strip_box()
    # Positions change (sections, chunk counts); the box does not.
    lit_at = lit_marker(page)
    # `#3397`: §2.1 isn't in the top row until the read is in §2, so the
    # deep position comes through its chunk tick, which always stands.
    click_centre(page, page.locator(
        '#doc-nav .doc-nav-chunks .doc-nav-chunk[aria-label="Read from 2.1"]').first,
        False, "chunk tick 2.1")
    wait_first_lit(page, lit_at, "Gamma cloudcanary subsection", "tapping the §2.1 chunk")
    deep = strip_box()
    check(deep == first, f"the strip changed size deep in the document: {first} -> {deep}")
    lit_at = lit_marker(page)
    click_centre(page, page.locator(
        '#doc-nav .doc-nav-section[aria-label^="Read from section 1 "]').first,
        False, "section cell 1")
    wait_first_lit(page, lit_at, "Alpha cloudcanary start", "tapping section §1")
    check(strip_box() == first, f"the strip changed size back at the top: {strip_box()} vs {first}")

    handle = page.locator("#read-steer-resize")
    box = handle.bounding_box(timeout=20_000)
    check(box is not None, "the width handle has no box on a desk")
    assert box is not None
    x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
    page.mouse.move(x, y)
    page.mouse.down()
    page.mouse.move(x + 70, y)
    page.mouse.up()
    grown = strip_box()
    check(grown["w"] >= first["w"] + 100, f"dragging the handle did not widen the strip: {first} -> {grown}")
    check(grown["h"] == first["h"], f"widening changed the strip height: {first} -> {grown}")

    reopen_and_read()
    kept = strip_box()
    check(abs(kept["w"] - grown["w"]) <= 2, f"the width was not remembered across a reload: {kept} vs {grown}")
    page.locator("#read-steer-resize").dblclick()
    page.wait_for_function(
        "() => document.getElementById('read-steer').style.getPropertyValue('--read-steer-width') === '544px'",
        timeout=20_000)
    check(abs(strip_box()["w"] - 544) <= 2, f"a double-click did not restore the usual width: {strip_box()}")


def walk_taps(page: Page) -> None:
    """`#2266` step D, on a desk by mouse: a tap with no read standing
    marks where Read starts and says nothing; a paused tap cues held;
    a mid-paragraph tap starts at its sentence without scrolling; a
    table tap starts at its row."""
    card = page.locator("#documents-list .doc-card", has_text="canary-taps").locator(".doc-title")
    card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg="TARGET-taps-GAMMA-1", timeout=20_000)
    install_lit_log(page)
    set_voice(page, False, "cloud")

    def scroll_top() -> float:
        return float(page.evaluate("() => document.getElementById('scroll-area').scrollTop"))

    # No read standing: the tap only marks its block.
    said_at = len(sidecar_texts())
    para = page.locator("#doc-body > p", has_text="TARGET-taps-BETA-2").first
    scroll_body_to_centre(para)
    click_centre(page, para, False, "the BETA-2 paragraph (marking tap)")
    marked = page.evaluate(
        "() => document.querySelector('[data-read-start=\"true\"]')?.textContent || ''")
    check("TARGET-taps-BETA-2" in str(marked), f"the tap marked {marked!r}, not its paragraph")
    check(page.evaluate("() => document.getElementById('read-steer').hidden") is True,
          "a marking tap brought the strip up")
    check(len(sidecar_texts()) == said_at, "a marking tap said something")

    # Read starts at the mark.
    lit_at = lit_marker(page)
    page.click("#read-aloud")
    wait_first_lit(page, lit_at, "TARGET-taps-BETA-2", "Read from the mark")

    # Paused: a tap cues its block held (not the last block, so the
    # resume below still has somewhere to play to).
    page.click("#read-aloud")
    page.wait_for_function("() => readAloudOwner().nowPlaying?.paused === true", timeout=20_000)
    lit_at = lit_marker(page)
    beta1 = page.locator("#doc-body > p", has_text="TARGET-taps-BETA-1").first
    scroll_body_to_centre(beta1)
    click_centre(page, beta1, False, "the BETA-1 paragraph (paused tap)")
    wait_first_lit(page, lit_at, "TARGET-taps-BETA-1", "the paused tap")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused === true") is True,
          "a paused tap resumed the voice")
    check(str(page.evaluate("() => document.getElementById('read-steer-count')?.textContent")) == "6 of 9",
          "the paused tap did not cue its block")
    page.click("#read-aloud")
    page.wait_for_function("() => readAloudOwner().nowPlaying?.paused === false", timeout=20_000)

    # A table tap starts at its row (its own spoken piece).
    lit_at = lit_marker(page)
    marker = len(sidecar_texts())
    cell = page.locator("#doc-body td", has_text="ROW-GAMMA-taps").first
    scroll_body_to_centre(cell)
    click_centre(page, cell, False, "the ROW-GAMMA cell")
    wait_first_lit(page, lit_at, "ROW-GAMMA-taps", "tapping the table row")
    wait_said(page, "cloud", marker, "ROW-GAMMA-taps")

    # A tap deep in a long paragraph starts at its sentence's piece,
    # and the reader's scroll does not move for it. The paragraph stands
    # with its top cut off by the scroller's head, because a paragraph
    # standing wholly clear wouldn't move even with no tap guard at all:
    # keep-in-view leaves a clear block put, so only a block it would
    # scroll can show the guard working. The read is held first, since a
    # playing read advances a piece a second and its follow-scroll could
    # move the reader between the placement and the tap, and the placement
    # and its proof happen in one page turn. A held tap still makes the
    # reports that used to yank the reader — the jump's paint, then the
    # rebuilt read's start after the old read's stop — and the resume
    # below carries the same block on.
    page.click("#read-aloud")
    page.wait_for_function("() => readAloudOwner().nowPlaying?.paused === true", timeout=20_000)
    long_para = page.locator("#doc-body > p", has_text="LONGtapsSTART").first
    placed = cast(dict[str, float], long_para.evaluate("""el => {
      const root = document.getElementById('scroll-area');
      let r = el.getBoundingClientRect();
      const v = root.getBoundingClientRect();
      root.scrollTop += r.top - v.top + 31;
      r = el.getBoundingClientRect();
      const x = r.left + r.width / 2, y = r.top + r.height * 0.8;
      const at = document.elementFromPoint(x, y);
      return { before: root.scrollTop, x, y, cut: v.top - r.top,
               hit: at === el || el.contains(at) ? 1 : 0 };
    }""", timeout=20_000))
    check(abs(placed["cut"] - 31) <= 2,
          f"the long paragraph isn't standing cut off, so a no-move claim proves nothing: {placed}")
    check(placed["hit"] == 1, f"the long paragraph's 80% point isn't hittable where it stands: {placed}")
    before = placed["before"]
    lit_at = lit_marker(page)
    marker = len(sidecar_texts())
    page.mouse.click(placed["x"], placed["y"])
    wait_first_lit(page, lit_at, "LONGtapsSTART", "tapping deep in the long paragraph")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused === true") is True,
          "the deep tap resumed the held voice")
    check(abs(scroll_top() - before) <= 1,
          f"a body tap scrolled the reader as it rebuilt: {before} -> {scroll_top()}")
    page.click("#read-aloud")
    page.wait_for_function("() => readAloudOwner().nowPlaying?.paused === false", timeout=20_000)
    wait_said(page, "cloud", marker, "third sentence")
    check(abs(scroll_top() - before) <= 1,
          f"a body tap scrolled the reader: {before} -> {scroll_top()}")


def walk_authored(page: Page, touch: bool) -> None:
    card = page.locator("#documents-list .doc-card", has_text="authored-doc").locator(".doc-title")
    if touch:
        card.tap()
    else:
        card.click()
    page.wait_for_function(
        "(words) => (document.getElementById('doc-body')?.textContent || '').includes(words)",
        arg="Authored opening paragraph", timeout=20_000)
    doubled = page.evaluate("""() => [...document.querySelectorAll('#doc-body h2')]
      .filter((h) => h.querySelector('.doc-secnum') !== null).length""")
    check(doubled == 0, "an author's own numbers gained a second computed number beside them")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path,
                        help="run only the frontier stills (phone and desktop, light and dark) into DIR")
    args = parser.parse_args()
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    sidecar = ThreadingHTTPServer(("127.0.0.1", 0), harness.SidecarHandler)
    threading.Thread(target=sidecar.serve_forever, daemon=True).start()
    sidecar_base = f"http://127.0.0.1:{sidecar.server_address[1]}"
    with tempfile.TemporaryDirectory(prefix="documents-scrubber-check-") as tmp:
        work = Path(tmp)
        # One big document a (width, voice) walk, differently worded: the
        # server caches synthesized speech, so a second cloud walk over the
        # same words would honestly have nothing new to record.
        for name in ("phonecloud", "phonedevice", "deskcloud", "deskdevice"):
            (work / f"big-{name}").write_text(big_document(name))
        (work / "authored-doc").write_text(AUTHORED)
        (work / "table-doc").write_text(TABLE_DOC)
        (work / "canary-cloud").write_text(canary_document("cloudcanary"))
        (work / "canary-device").write_text(canary_document("devicecanary"))
        (work / "canary-phone").write_text(canary_document("phonecanary"))
        (work / "canary-taps").write_text(canary_document("taps"))
        (work / "frontier-phone").write_text(frontier_document("frontierphone"))
        (work / "frontier-desk").write_text(frontier_document("frontierdesk"))
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "documents-scrubber-check-bot-token-never-sent"\n'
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
        import subprocess
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            names = ("big-phonecloud", "big-phonedevice", "big-deskcloud", "big-deskdevice",
                     "authored-doc", "table-doc", "canary-cloud", "canary-device", "canary-phone",
                     "canary-taps", "frontier-phone", "frontier-desk")
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                 {"text": "Docs: " + " and ".join(f"https://paste.example/{name}" for name in names)})
            docs = []
            deadline = time.time() + 30
            while time.time() < deadline:
                call(base, "GET", f"/api/v1/channels/{CHANNEL}/page?limit=20&render=html", WRITE_TOKEN)
                answer = call(base, "GET", "/api/v1/documents?limit=20", READ_TOKEN)
                docs = cast(list[dict[str, object]], answer["documents"])
                if len(docs) == len(names):
                    break
                time.sleep(0.5)
            check(len(docs) == len(names), f"the fold registered {len(docs)} documents, not {len(names)}: {docs}")
            with sync_playwright() as pw:
                browser = pw.chromium.launch(args=CHROMIUM_AUDIO_ARGS)

                def fresh_page(width: int, height: int, touch: bool,
                               scheme: Literal["light", "dark"] = "light") -> tuple[BrowserContext, Page]:
                    ctx = browser.new_context(
                        viewport={"width": width, "height": height}, has_touch=touch, is_mobile=touch,
                        color_scheme=scheme)
                    browser_waits.hot_host_timeouts(ctx)
                    page = ctx.new_page()
                    browser_waits.hot_host_timeouts(page)
                    page.add_init_script(
                        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
                    page.add_init_script(harness.DEVICE_VOICE)
                    page.add_init_script(harness.MEDIA_PROBE)
                    page.goto(base + "/?v=docs", wait_until="load")
                    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
                    return ctx, page

                if args.screenshots is not None:
                    # The frontier stills (`#3397`): the same asserted walk
                    # at phone and desktop in light and dark, photographed
                    # deep, collapsed, and expanded. What a still can't
                    # show (R17) — the expansion itself, focus, the
                    # backwards mirror — the walk's own checks carry.
                    harness.write_build_stamp(args.screenshots)
                    schemes: tuple[Literal["light", "dark"], ...] = ("light", "dark")
                    for scheme in schemes:
                        for size, width, height, touch, name, label in (
                                ("phone", 393, 852, True, "frontier-phone", "frontierphone"),
                                ("desktop", 1280, 800, False, "frontier-desk", "frontierdesk")):
                            ctx, page = fresh_page(width, height, touch, scheme)
                            walk_frontier(page, touch, name, label,
                                          shots=args.screenshots, prefix=f"{size}-{scheme}")
                            ctx.close()
                    browser.close()
                    shots = sorted(p.name for p in args.screenshots.glob("*.png"))
                    check(len(shots) == 12, f"{len(shots)} frontier stills, not twelve: {shots}")
                    print(f"documents scrubber frontier stills: {len(shots)} in {args.screenshots}, "
                          "phone and desktop in light and dark, BUILD.txt beside them")
                    return 0

                for width, height, touch, name, voice in (
                        (393, 852, True, "big-phonecloud", "cloud"),
                        (1280, 800, False, "big-deskcloud", "cloud"),
                        (393, 852, True, "big-phonedevice", "device"),
                        (1280, 800, False, "big-deskdevice", "device")):
                    ctx, page = fresh_page(width, height, touch)
                    walk_big(page, touch, name, name.removeprefix("big-"), width, voice)
                    ctx.close()
                ctx, page = fresh_page(393, 852, True)
                walk_authored(page, True)
                ctx.close()
                for voice in ("cloud", "device"):
                    ctx, page = fresh_page(393, 852, True)
                    walk_table(page, True, voice)
                    ctx.close()
                for width, height, touch, name, label, voice in (
                        (1280, 800, False, "canary-cloud", "cloudcanary", "cloud"),
                        (1280, 800, False, "canary-device", "devicecanary", "device"),
                        (393, 852, True, "canary-phone", "phonecanary", "cloud")):
                    ctx, page = fresh_page(width, height, touch)
                    walk_canary(page, touch, name, label, voice)
                    ctx.close()
                for width, height, touch, name, label in (
                        (393, 852, True, "frontier-phone", "frontierphone"),
                        (1280, 800, False, "frontier-desk", "frontierdesk")):
                    ctx, page = fresh_page(width, height, touch)
                    walk_frontier(page, touch, name, label)
                    ctx.close()
                ctx, page = fresh_page(1280, 800, False)
                walk_geometry(page)
                ctx.close()
                ctx, page = fresh_page(1280, 800, False)
                walk_taps(page)
                ctx.close()
                browser.close()
            print("documents scrubber browser check: numbers on the document (author's win, title "
                  "unnumbered), two scrubber rows from the section tree fitting 393x852 and 1280x800, "
                  "section, chunk and body taps land on the right block on both voices (canary: "
                  "after a split paragraph and a table), table chunk between its neighbours, "
                  "frontier top row exact in both directions by touch and keyboard")
            return 0
        finally:
            server.terminate()
            server.wait(timeout=10)
            sidecar.shutdown()


if __name__ == "__main__":
    sys.exit(main())
