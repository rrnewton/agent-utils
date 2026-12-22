#!/usr/bin/env python3
"""Consecutive replies share one bridge, drawn and pressed in Chromium (`#3363`).

The fake-DOM suites decide which rows run together. This walk checks what only
a browser can: the run's spine is one straight line however its speakers'
boxes are inset, every branch reaches its own box, only the first row draws a
head, and each row's button — stretched down its row and widened to cover a
long branch — is still that row's own target, spine included. It draws an
adjacent run under a full-width parent (a folded member included), a run
under the owner's inset row, and a disconnected run answering a message far
above, on a phone and a desk in both schemes, at the ordinary type size and at
150%. An adjacent head gets the older walk's whole treatment: its point fitted
from pixels against the parent's flat foot or its side, the spine drawn across
the room above the first row, a press on the head, and the circle on the
parent's corner keeping clear of it, lifted where the head comes up too near
the corner. Real presses on the heads, on the spine beside the owner's long
branches and on a middle branch jump to the parent, and two on the last branch
gather the conversation, after which the stack's own bridge stands alone.
Local fixtures only.
"""

from __future__ import annotations

import argparse
import base64
import math
import os
import re
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import COALESCE_FILLER, OWNER_ID, TOKEN, FakeApi, Json, check, handler_for, said
from two_column_browser import Desk

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType

# 204 is the agent's question, answered directly below by the owner, the agent
# and a third party (205-207, the first folded) and far below by all three
# again (213-215). 209 is the owner's inset question, answered below by 210
# and 211 and far below by 217 alone. The rest is filler, so the list scrolls
# and every run has to be brought on screen to be photographed.
ADJACENT = ["205", "206", "207"]
INSET = ["210", "211"]
DISCONNECTED = ["213", "214", "215"]


class BridgeApi(FakeApi):
    """The channel above, in All, with the owner known to the page."""

    def __init__(self) -> None:
        super().__init__()
        self.messages = [
            *(said(i, f"Shard {i}. {COALESCE_FILLER}") for i in range(0, 4)),
            said(4, "Is the overnight runner wedged?"),
            said(5, f"Which runner was it on? {COALESCE_FILLER}", "me", "204"),
            said(6, "Runner four; its disk filled up.", "coder", "204"),
            said(7, "Same failure on my branch.", "human", "204"),
            said(8, f"Unrelated. {COALESCE_FILLER}"),
            said(9, "Cleaning the disk on runner four now.", "me"),
            said(10, "Disk cleaned; rerunning the job.", "coder", "209"),
            said(11, "Packaging passed here too.", "human", "209"),
            said(12, f"Something else. {COALESCE_FILLER}"),
            said(13, "The runner is green again.", "coder", "204"),
            said(14, "Thanks, closing the incident.", "me", "204"),
            said(15, "Confirmed on my branch.", "human", "204"),
            said(16, f"Later. {COALESCE_FILLER}"),
            said(17, "Runner five is at ninety percent too.", "human", "209"),
            *(said(i, f"Shard {i}. {COALESCE_FILLER}") for i in range(18, 22)),
        ]
        self.threads = []

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "owner_author_id": OWNER_ID}


PLACES_JS = """() => [...document.querySelectorAll('#discord-log > li')].flatMap((row) => {
    const arrow = row.querySelector(':scope > .reply-jump');
    return arrow ? [[row.getAttribute('data-id'), arrow.getAttribute('data-reply-style'),
                     arrow.getAttribute('data-reply-run')]] : [];
})"""

# Put one row's TOP a third of the way down the list, and say whether it
# settled there. The drawing a member carries beside itself all stands near
# its top — the branch 1.35rem down, the spine across the room above it, a
# side head as far as 2.4rem over it — while the row itself need not fit the
# screen at all: 205 opened at 150% type on the phone is most of a screen
# tall, so centring the middle member put 205's branch under the floating
# line, and a whole-run photograph can't hold a tall run either. Each member
# is therefore shown and photographed on its own. Scrolling alone races
# layout settling under load, which the older walk learned in `#2012`, so
# `show` below retries against this condition, the way that walk retries
# against `ROW_IN_BAND_JS`. The band keeps the head's whole reach below what
# floats over the list's head and the branch well inside its foot.
SHOW_JS = """async (id) => {
    const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
    const area = document.getElementById('scroll-area');
    const list = area.getBoundingClientRect(), r = row.getBoundingClientRect();
    area.scrollTop += r.top - (list.top + list.height * 0.35);
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
}"""

IN_BAND_JS = """(id) => {
    const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
    const area = document.getElementById('scroll-area');
    if (!row || !area) return false;
    const a = area.getBoundingClientRect(), r = row.getBoundingClientRect();
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
    let clear = a.top;
    for (const one of ['channel-freshness', 'search-float', 'connection-banner', 'summarizer-health-banner']) {
        const node = document.getElementById(one);
        if (node && !node.hidden && node.getBoundingClientRect().height > 0) {
            clear = Math.max(clear, node.getBoundingClientRect().bottom);
        }
    }
    return r.top - 2.5 * rem >= clear && r.top + 2 * rem <= a.bottom;
}"""

# The measuring pass has caught up with the layout it was asked about: every
# spine segment below the first starts where the row above it ends. A change
# of type reaches the arrows through a ResizeObserver and its `setTimeout(0)`
# remeasure, and two frames don't promise either has run on a hot farm, while
# a stale `--reply-rise` leaves each segment visibly short of the row above
# (or over it, when the type shrinks again). This is the condition to wait
# on, rather than the older walk's 250ms.
MEASURED_JS = """() => {
    const arrows = [...document.querySelectorAll(
        '#discord-log > li > .reply-jump[data-reply-run="middle"], '
        + '#discord-log > li > .reply-jump[data-reply-run="last"]')];
    return arrows.length > 0 && arrows.every((arrow) => {
        const above = arrow.closest('li').previousElementSibling;
        return above && Math.abs(arrow.querySelector('.reply-jump-mark').getBoundingClientRect().top
                                 - above.getBoundingClientRect().bottom) <= 1;
    });
}"""

# One run as drawn: every member's row, button and mark, whether its
# pseudo-elements draw anything, and what a press on its branch and on the
# spine beside its own row each land on. The spine point matters as much as
# the branch: it's the part of a long branch's drawing that a gutter-wide
# button left standing over the owner's margin, and probing the button's
# centre, as this walk first did, could never have found that. A last
# member's spine ends at its branch, so its point stands above the branch,
# and a disconnected first member's spine starts there, so every other
# member's stands below. Only the member `show` brought into the band can be
# hit-tested or photographed; the rest are read for the boxes they give it.
RUN_JS = """({ids, parent}) => {
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
    const box = (e) => { const r = e.getBoundingClientRect();
        return {left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height}; };
    const rowOf = (id) => document.querySelector(`#discord-log > li[data-id="${id}"]`);
    const members = ids.map((id, at) => {
        const row = rowOf(id), arrow = row.querySelector(':scope > .reply-jump');
        const mark = arrow.querySelector('.reply-jump-mark');
        const r = box(row), a = box(arrow), m = box(mark);
        const branchY = r.top + 1 + 1.35 * rem - 0.09375 * rem;
        const branchX = (m.left + m.right) / 2;
        const spineX = m.left + 0.09375 * rem;
        const spineY = branchY + (at === ids.length - 1 ? -0.4 : 0.4) * rem;
        const owns = (x, y) => { const hit = document.elementFromPoint(x, y);
                                 return Boolean(hit && arrow.contains(hit)); };
        return {id, row: r, button: a, mark: m, branchX, branchY, spineX, spineY,
                reach: arrow.getAttribute('data-reply-reach'),
                hub: arrow.hasAttribute('data-reply-hub'),
                collapsed: row.getAttribute('data-collapsed'),
                before: getComputedStyle(mark, '::before').content,
                after: getComputedStyle(mark, '::after').content,
                transform: getComputedStyle(mark, '::before').transform,
                accent: getComputedStyle(arrow).color,
                branchHit: owns(branchX, branchY), spineHit: owns(spineX, spineY),
                name: arrow.getAttribute('aria-label')};
    });
    const p = parent ? box(rowOf(parent)) : null;
    const circle = parent ? Boolean(rowOf(parent).querySelector(':scope > .reply-marker')) : false;
    return {rem, members, parent: p, circle, area: box(document.getElementById('scroll-area')),
            overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth};
}"""

# Whether each point is drawn in the accent, from a screenshot of the
# viewport. Computed colours can't say this: a spine under a row's veil, or
# one a rule quietly took away, computes exactly like a drawn one.
INK_JS = """async ({png, accent, points}) => {
    const image = new Image();
    image.src = `data:image/png;base64,${png}`;
    await image.decode();
    const canvas = document.createElement('canvas');
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);
    const {data, width, height} = context.getImageData(0, 0, canvas.width, canvas.height);
    const scale = width / window.innerWidth;
    const want = (accent.match(/[0-9.]+/g) || []).slice(0, 3).map(Number);
    return points.map(([x, y]) => {
        const X = Math.round(x * scale), Y = Math.round(y * scale);
        if (X < 0 || Y < 0 || X >= width || Y >= height) return false;
        const i = (Y * width + X) * 4;
        return Math.hypot(data[i] - want[0], data[i + 1] - want[1], data[i + 2] - want[2]) <= 60;
    });
}"""

LANDING_JS = fixture.LANDING_LATCH_JS

def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per state into")
    return parser.parse_args()


def num(value: object) -> float:
    assert isinstance(value, (int, float)), f"{value!r} is not a number"
    return float(value)


def part(member: Json, name: str) -> dict[str, object]:
    value = member[name]
    assert isinstance(value, dict), f"{name} is {value!r}"
    return value


def show(desk: Desk, row_id: str) -> None:
    """Bring `row_id`'s top into the band, retrying while layout settles (`#2012`)."""
    for _ in range(5):
        desk.page.evaluate(SHOW_JS, row_id)
        try:
            desk.page.wait_for_function(IN_BAND_JS, arg=row_id, timeout=5_000)
            return
        except Exception:
            continue
    desk.check(bool(desk.page.evaluate(IN_BAND_JS, row_id)),
               f"row {row_id} never settled inside the visible band")


def members_of(found: Json) -> list[Json]:
    members = found["members"]
    assert isinstance(members, list)
    whole: list[Json] = []
    for member in members:
        assert isinstance(member, dict)
        whole.append(member)
    return whole


def problems_of(found: Json) -> list[str]:
    problems = found["problems"]
    assert isinstance(problems, list)
    return [str(problem) for problem in problems]


def shown_run(desk: Desk, ids: list[str], parent: str, row_id: str) -> Json:
    """The run as drawn with `row_id` in the band, so that member can be photographed."""
    show(desk, row_id)
    desk.settled()
    found: Json = desk.page.evaluate(RUN_JS, {"ids": ids, "parent": parent})
    return found


def check_ink(desk: Desk, found: Json, accent: object, points: list[list[float]],
              wanted: list[bool], why: str, png: str | None = None) -> None:
    """Each point drawn in the accent, or clear of it, and on screen to begin with.

    A point off the list reads as no ink for the wrong reason, which is how a
    tall member's branch could fail this walk on a hot farm while the drawing
    was fine, so standing inside the scroll area is its own check first.
    """
    area = part(found, "area")
    for x, y in points:
        desk.check(num(area["left"]) <= x <= num(area["right"]) and num(area["top"]) <= y <= num(area["bottom"]),
                   f"{why}: the sampled point ({x:.1f}, {y:.1f}) isn't on screen, in a list at "
                   f"{area['left']}..{area['right']} by {area['top']}..{area['bottom']}")
    if png is None:
        png = base64.b64encode(desk.page.screenshot()).decode("ascii")
    ink = desk.page.evaluate(INK_JS, {"png": png, "accent": accent, "points": points})
    desk.check([bool(one) for one in ink] == wanted,
               f"{why}: the pixels at {points} are {ink}, not {wanted}")


def run_geometry(desk: Desk, ids: list[str], parent: str, why: str) -> Json:
    """One bridge as drawn, checked member by member: one straight spine, a
    branch and a covering button per row, one head at the top, and the pixels
    to prove it. Each member is shown on its own, because a tall run doesn't
    fit one photograph."""
    members: list[Json] = []
    rem = 0.0
    spine = 0.0
    circle = False
    parent_box: object = None
    for at, row_id in enumerate(ids):
        found = shown_run(desk, ids, parent, row_id)
        rem = num(found["rem"])
        circle, parent_box = bool(found["circle"]), found["parent"]
        whole = members_of(found)
        member = whole[at]
        members.append(member)
        desk.check(num(found["overflow"]) <= 0, f"{why}: the page scrolls sideways by {found['overflow']}px")
        row, button, mark = part(member, "row"), part(member, "button"), part(member, "mark")
        if at == 0:
            spine = num(mark["left"])
        name = f"{why}, {member['id']}"
        desk.check(abs(num(mark["left"]) - spine) <= 1,
                   f"{name}: its spine is at x {mark['left']}, the run's at {spine} — the spine steps sideways")
        desk.check(abs(num(mark["right"]) - num(row["left"])) <= 1.5,
                   f"{name}: its branch ends at {mark['right']}, its box starts at {row['left']}")
        # At least the gutter, and covering its own spine with the half rem of
        # slack the stylesheet gives it. Pinning the width at the gutter, as
        # this walk first did, enshrined the defect it was meant to catch: on
        # a desk the owner's branch is far longer than the gutter.
        desk.check(num(button["width"]) >= 2.75 * rem - 1
                   and num(button["left"]) <= num(member["spineX"]) - 0.5 * rem + 1
                   and num(button["height"]) >= num(row["height"]) - 2.5,
                   f"{name}: its button is {button['width']}x{button['height']}px from x {button['left']}, "
                   f"for a spine at x {member['spineX']} beside a {row['height']}px row")
        desk.check(bool(member["branchHit"]),
                   f"{name}: a press on its branch at ({member['branchX']}, {member['branchY']}) "
                   "isn't its own button's")
        desk.check(bool(member["spineHit"]),
                   f"{name}: a press on the spine beside its row at ({member['spineX']}, {member['spineY']}) "
                   "isn't its own button's — the button doesn't cover the drawing")
        desk.check(member["name"] == "Jump to the message this answers",
                   f"{name}: its button is named {member['name']!r}")
        points: list[list[float]] = []
        if at == 0:
            desk.check(member["after"] != "none", f"{name}: the bridge has no head")
        else:
            desk.check(member["before"] == "none" and member["after"] == "none",
                       f"{name}: a segment below the first draws a head of its own")
            previous = part(whole[at - 1], "row")
            desk.check(abs(num(mark["top"]) - num(previous["bottom"])) <= 1,
                       f"{name}: its segment starts at {mark['top']}, the row above ends at {previous['bottom']}")
            # The spine across the room above this row.
            points.append([num(member["spineX"]), (num(previous["bottom"]) + num(row["top"])) / 2])
        desk.check(abs(num(mark["bottom"]) - (num(row["bottom"]) if at < len(ids) - 1
                                              else num(row["top"]) + 1 + 1.35 * rem)) <= 1,
                   f"{name}: its segment ends at {mark['bottom']}, "
                   + (f"short of its foot {row['bottom']}" if at < len(ids) - 1 else "not at its last branch"))
        # The branch itself, between the spine and the box (a last branch
        # rounds at its corner, so the point keeps clear of both ends), and
        # the spine beside this row, at the very point the hit test pressed.
        points.append([num(member["branchX"]), num(member["branchY"])])
        points.append([num(member["spineX"]), num(member["spineY"])])
        check_ink(desk, found, member["accent"], points, [True] * len(points),
                  f"{name}: the spine or the branch isn't drawn")
    return {"rem": rem, "members": members, "parent": parent_box, "circle": circle}


def adjacent_head(desk: Desk, ids: list[str], parent: str, kind: str, lifted: bool, why: str) -> tuple[float, float]:
    """Where the bridge's one head meets its parent, and a place to press it.

    The older walk's machinery, because it already owns the hard part:
    `COALESCE_LOOK_JS` fits the head's point from pixels and holds it to the
    parent's flat foot (`below`) or its left side (`side`) within a pixel,
    `HEAD_HIT_JS` hit-tests the head itself, and `CIRCLE_BESIDE_HEAD_JS` keeps
    the parent's circle clear of it. The reach and the circle's lift are
    pinned per size by the caller, since either value passing at either size
    would leave the lifted case — the reason these parents earn circles in
    the fixture at all — checked by nobody. The spine across the room above
    the first row, and a side head's run along to it, are sampled from the
    same photograph, which has the circle hidden as the older walk's does:
    the head is found by the accent in its pixels, and the circle is the
    accent too.
    """
    page = desk.page
    for _ in range(3):
        found = shown_run(desk, ids, parent, ids[0])
        rem = num(found["rem"])
        first = members_of(found)[0]
        desk.check(first["reach"] == kind,
                   f"{why}: the head reaches {first['reach']!r}, not {kind!r}")
        hidden = page.add_style_tag(content="#discord-log .reply-marker { visibility: hidden !important; }")
        try:
            png = base64.b64encode(page.screenshot()).decode("ascii")
        finally:
            hidden.evaluate("element => element.remove()")
        looked: Json = page.evaluate(fixture.COALESCE_LOOK_JS,
                                     {"png": png, "check": kind, "id": ids[0], "parent": parent, "stack": []})
        problems = problems_of(looked)
        if problems and not bool(page.evaluate(IN_BAND_JS, ids[0])):
            continue
        desk.check(not problems, f"{why}: {problems}")
        if not bool(page.evaluate(IN_BAND_JS, ids[0])):
            continue
        tip = looked["tip"]
        assert isinstance(tip, list)
        row, over = part(first, "row"), part(found, "parent")
        spine_x = num(first["spineX"])
        # Across the room above the first row, where a head that stopped short
        # would leave the gap empty; and, to the side, the level run from the
        # run's spine to a head placed from that spine rather than a shaft of
        # this row's own.
        points = [[spine_x, (num(over["bottom"]) + num(row["top"])) / 2]]
        if kind == "side":
            run_to = num(tip[0]) - 0.6 * rem
            desk.check(run_to - spine_x > 1.2 * rem,
                       f"{why}: the run to the side is only {run_to - spine_x}px, too short to sample")
            points.append([(spine_x + run_to) / 2, num(tip[1])])
        check_ink(desk, found, first["accent"], points, [True] * len(points),
                  f"{why}: the spine doesn't cross to the head", png)
        hit: Json = page.evaluate(fixture.HEAD_HIT_JS,
                                  {"id": ids[0], "kind": kind, "tip": tip, "over": False})
        problems = problems_of(hit)
        if problems and not bool(page.evaluate(IN_BAND_JS, ids[0])):
            continue
        desk.check(not problems, f"{why}: {problems}")
        circle: Json = page.evaluate(fixture.CIRCLE_BESIDE_HEAD_JS,
                                     {"id": ids[0], "parent": parent, "kind": kind, "tip": tip})
        problems = problems_of(circle)
        desk.check(not problems, f"{why}: {problems}")
        desk.check(bool(circle["circle"]) and bool(circle["lifted"]) == lifted,
                   f"{why}: {parent}'s circle beside the head is {circle}, "
                   f"not {'lifted up its side' if lifted else 'on its corner'}")
        at = hit["at"]
        assert isinstance(at, list)
        return num(at[0]), num(at[1])
    raise AssertionError(f"{why}: row {ids[0]} never stayed inside the visible band")


def disconnected_head(desk: Desk, ids: list[str], why: str) -> None:
    """The one head leaves the first branch diagonally, clear of the row above.

    The diagonal is a bar turned about a point one stroke right of the
    spine's centre — its containing block is the mark's padding box, a stroke
    in from the spine's outer edge — so its axis runs from that corner up and
    left at forty-five degrees, and the head's point stands 0.85rem along it.
    The sampled diagonal point sits on the axis well short of where the head
    triangle starts (0.475rem along), because a point inside the triangle
    would read as ink even with the diagonal gone entirely. A second point
    inside the head but off the axis proves the head in its turn, and the two
    clear points rule out a level or a vertical run.
    """
    found = shown_run(desk, ids, "", ids[0])
    rem = num(found["rem"])
    first = members_of(found)[0]
    mark, row = part(first, "mark"), part(first, "row")
    desk.check(abs(num(mark["top"]) - (num(row["top"]) + 1 + 1.35 * rem - 0.1875 * rem)) <= 1,
               f"{why}: the spine starts at {mark['top']}, not at its first branch")
    spine, branch = num(first["spineX"]), num(first["branchY"])
    corner = spine + 0.1875 * rem
    values = [float(one) for one in re.findall(r"-?[0-9.e]+", str(first["transform"]))]
    desk.check(len(values) >= 2 and abs(math.degrees(math.atan2(values[1], values[0])) - 45) <= 1,
               f"{why}: the diagonal's transform is {first['transform']!r}, not 45 degrees")
    points = [[corner - 0.32 * rem, branch - 0.32 * rem],   # the bar alone
              [corner - 0.50 * rem, branch - 0.77 * rem],   # the head, off the axis
              [corner - 0.45 * rem, branch],                # not level with the branch
              [spine, branch - 0.45 * rem]]                 # not straight above the spine
    check_ink(desk, found, first["accent"], points, [True, True, False, False],
              f"{why}: the head doesn't leave diagonally")


def bridges_walk(desk: Desk, touch: bool) -> None:
    page = desk.page
    desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length === 22",
                  "the channel did not open in All")
    desk.settled()
    places = page.evaluate(PLACES_JS)
    desk.check(places == [
        ["205", "adjacent", "first"], ["206", "adjacent", "middle"], ["207", "adjacent", "last"],
        ["210", "adjacent", "first"], ["211", "adjacent", "last"],
        ["213", "disconnected", "first"], ["214", "disconnected", "middle"],
        ["215", "disconnected", "last"], ["217", "disconnected", None],
    ], f"the runs aren't the ones this walk assumes: {places}")

    def press(x: float, y: float, twice: bool = False) -> None:
        if touch:
            page.touchscreen.tap(x, y)
            if twice:
                page.touchscreen.tap(x, y)
        elif twice:
            page.mouse.dblclick(x, y)
        else:
            page.mouse.click(x, y)

    def member_point(ids: list[str], row_id: str, place: str) -> tuple[float, float]:
        """A point on `row_id`'s own drawing, with that row shown first."""
        found = shown_run(desk, ids, "", row_id)
        member = members_of(found)[ids.index(row_id)]
        # On a desk the owner's branch must really be the long one, or the
        # spine press below stops being the case it exists for.
        if not touch and row_id in ("205", "214"):
            desk.check(num(part(member, "mark")["width"]) > 2.75 * num(found["rem"]),
                       f"{row_id}'s branch is only {part(member, 'mark')['width']}px on a desk, "
                       "so this isn't the long branch any more")
        return num(member[f"{place}X"]), num(member[f"{place}Y"])

    def jump(x: float, y: float, parent: str, why: str) -> None:
        page.evaluate(LANDING_JS, parent)
        press(x, y)
        desk.wait_for(f"() => window.__landedOn === '{parent}'", why)

    # Where each head meets, per size. 204's foot spans the spine everywhere,
    # but on a desk the spine comes up 0.9rem from its corner, too near for
    # the circle as well, so the circle is lifted there and stays put on the
    # phone, where the tile's edge is further left. The owner's 209 is the
    # other way round: on the phone the spine moves under his flat foot too
    # near the corner and lifts the circle, while on a desk his wider inset
    # leaves no foot to come up under, so the head turns to his side, raised
    # clear of a circle that stays on the corner.
    inset_kind = "below" if touch else "side"
    desk.wait_for(MEASURED_JS, "the bridges were never measured")
    run_geometry(desk, ADJACENT, "204", "the adjacent bridge")
    adjacent_head(desk, ADJACENT, "204", "below", lifted=not touch, why="the adjacent bridge's head")
    desk.shot("0-adjacent-bridge")
    run_geometry(desk, INSET, "209", "the bridge under the owner's row")
    adjacent_head(desk, INSET, "209", inset_kind, lifted=touch, why="the inset bridge's head")
    desk.shot("1-inset-bridge")
    run_geometry(desk, DISCONNECTED, "", "the disconnected bridge")
    disconnected_head(desk, DISCONNECTED, "the disconnected bridge")
    desk.shot("2-disconnected-bridge")

    # Opening the folded member by a real press on its text: its segment
    # follows its foot with no script, and the spine stays one line.
    show(desk, "205")
    desk.settled()
    body = page.evaluate("""() => {
        const r = document.querySelector('#discord-log > li[data-id="205"] > .body').getBoundingClientRect();
        return [r.left + r.width / 2, r.top + Math.min(r.height / 2, 20)];
    }""")
    press(float(body[0]), float(body[1]))
    desk.wait_for("() => document.querySelector('#discord-log > li[data-id=\"205\"]').getAttribute('data-collapsed') === 'false'",
                  "a press on the folded member's text didn't open it")
    desk.wait_for(MEASURED_JS, "the bridges weren't measured again after the fold opened")
    run_geometry(desk, ADJACENT, "204", "the adjacent bridge with its first reply opened")

    # Larger type: everything in the gutter is in rem, and the spine is
    # measured again when the type grows. The wait is on the segments meeting
    # the rows above them, which only the remeasure can make true.
    large = page.add_style_tag(content="html { font-size: 150% !important; }")
    desk.wait_for(MEASURED_JS, "the bridges weren't measured again at 150% type")
    run_geometry(desk, ADJACENT, "204", "the adjacent bridge at 150% type")
    adjacent_head(desk, ADJACENT, "204", "below", lifted=not touch, why="the adjacent bridge's head at 150% type")
    run_geometry(desk, INSET, "209", "the bridge under the owner's row at 150% type")
    adjacent_head(desk, INSET, "209", inset_kind, lifted=touch, why="the inset bridge's head at 150% type")
    run_geometry(desk, DISCONNECTED, "", "the disconnected bridge at 150% type")
    disconnected_head(desk, DISCONNECTED, "the disconnected bridge at 150% type")
    desk.shot("3-bridges-150")
    large.evaluate("element => element.remove()")
    desk.wait_for(MEASURED_JS, "the bridges weren't measured again when the type shrank back")

    # Real presses on the heads themselves, the part a reader aims at.
    jump(*adjacent_head(desk, ADJACENT, "204", "below", lifted=not touch, why="the adjacent head, to press"),
         "204", "a press on the adjacent bridge's head didn't jump to the parent")
    jump(*adjacent_head(desk, INSET, "209", inset_kind, lifted=touch, why="the inset head, to press"),
         "209", "a press on the inset bridge's head didn't jump to the parent")

    # The spine beside the owner's own row, in both runs that give him a long
    # branch on a desk. That spine stood outside a gutter-wide button, over
    # his margin, so a press there did nothing at all.
    jump(*member_point(ADJACENT, "205", "spine"), "204",
         "a press on the spine beside the owner's adjacent reply didn't jump to the parent")
    jump(*member_point(DISCONNECTED, "214", "spine"), "204",
         "a press on the spine beside the owner's disconnected reply didn't jump to the parent")

    # A real press on the middle branch jumps too: the button is that row's
    # own, however the drawing is shared.
    jump(*member_point(ADJACENT, "206", "branch"), "204",
         "a press on the middle branch didn't jump to the parent")

    # Two presses on the last disconnected branch gather the conversation,
    # and the stack's own bridge then stands alone.
    x, y = member_point(DISCONNECTED, "215", "branch")
    press(x, y, twice=True)
    desk.wait_for("() => document.querySelector('#discord-log > li[data-coalesce=\"parent\"]') !== null",
                  "two presses on the last branch gathered nothing")
    desk.check(page.evaluate("() => document.querySelector('#discord-log > li[data-stack-under] > .reply-jump[data-reply-run]') === null"),
               "a gathered row kept a second bridge beside the stack's")
    desk.check(page.evaluate("() => document.querySelectorAll('#discord-log > li[data-stack-under] > .reply-bridge').length > 0"),
               "the stack lost its own bridge")
    desk.shot("4-gathered")
    desk.notes.append("one straight spine per run with a branch and a covering button per row, "
                      "heads fitted to the parent's foot and side with their circles clear, folds "
                      "and 150% type followed, and head, spine and branch presses jumped and gathered")

def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int,
         scale: float, touch: bool, scheme: Literal["dark", "light"] = "dark") -> str:
    api = BridgeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-reply-bridges-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme=scheme,
                device_scale_factor=scale, is_mobile=touch, has_touch=touch)
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, label, width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            if not touch:
                page.mouse.move(1, 1)
            bridges_walk(desk, touch)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height}, {label}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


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
        for scheme in ("dark", "light"):
            report.append(walk(playwright.chromium, args, f"phone-412-{scheme}", 412, 915, 2.625, True, scheme))
            report.append(walk(playwright.chromium, args, f"desk-1280-{scheme}", 1280, 800, 1.0, False, scheme))
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
