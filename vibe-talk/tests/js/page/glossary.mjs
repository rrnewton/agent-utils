// `#2233 vibe-talk-glossary-popup`: the full-screen glossary, opened by the Glossary button of the
// glossary popover (the same button for a WTF? answer and for a tapped defined term).
//
// The owner, 2026-11-25: "when I pop open the wtf window I want a button to jump to a separate glossary
// page or full screen popup like discuss ... When I click an existing defined term I want the pop up
// definition to share the same link to go to glossary. Searchable alphabetical by default."
//
// Every term here is synthetic. The glossary routes are the fixture's (`page.glossaryTerms`), in the
// server's shapes; tests/glossary_lookup.rs holds the real routes through the real router.

import assert from "node:assert/strict";

import {
  CHANNEL, CSS, OTHER_CHANNEL, SCRIPT, readChannel, serveByChannel, message, assertMarkupContains, brokenModule, focusName, focused, press, quotePage, rowWithId, test,
  untilDeepLink, wordsIn,
} from "./fixture.mjs";

/** The synthetic glossary: reviewed and learned entries, a message source, a document source, an accent and a digit. */
const TERMS = Object.freeze([
  { term: "runner", definition: "A synthetic build worker that takes queued jobs.", origin: "reviewed",
    source: { kind: "message", href: `?c=${CHANNEL.id}&v=main&m=discord:${CHANNEL.id}:1000000000000000002`, label: "the second message" } },
  { term: "Zephyr cache", definition: "A made-up cache that keeps runner results.", origin: "dynamic", source: null },
  { term: "deploy", definition: "Shipping a synthetic build to the test fleet.", origin: "dynamic",
    source: { kind: "document", href: "paste:synthetic-runbook", label: "Synthetic runbook" } },
  { term: "alpha quorum", definition: "Three made-up votes out of five.", origin: "reviewed", source: null },
  { term: "Élan gate", definition: "A synthetic gate named to test accents.", origin: "dynamic", source: null },
  { term: "42 rule", definition: "A synthetic rule about the order of a deploy.", origin: "reviewed", source: null },
]);

const PHONE = { name: "phone 412x915", width: 412, height: 915 };
const DESK = { name: "desktop 1280x800", width: 1280, height: 800 };

/** An event a tap hands its listeners: one target, its default refusable. */
const tap = (target) => ({
  target, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopPropagation() {},
});

/** The main screen nested as web/voice.html nests it, so what the glossary makes inert can be read. */
function frame(page) {
  const nests = [
    ["frame-body", "screens"],
    ["screens", "screen-main"],
    ["screen-main", "discuss-panel", "glossary-panel", "scroll-area"],
    ["glossary-panel", "glossary-panel-close", "glossary-panel-search", "glossary-panel-state", "glossary-panel-retry",
      "glossary-panel-list"],
    ["glossary-popover", "glossary-popover-term", "glossary-popover-body", "glossary-popover-source",
      "glossary-popover-grounding", "glossary-popover-open", "glossary-popover-close"],
    ["glossary-popover-grounding", "glossary-popover-grounding-state", "glossary-popover-dependencies",
      "glossary-popover-grounding-more"],
    ["dock", "read-speed"],
  ];
  page.document.body.append(page.el("topbar"), page.el("frame-body"), page.el("selection-chip-row"),
    page.el("glossary-popover"), page.el("dock"));
  for (const [parent, ...kids] of nests) {
    for (const kid of kids) assertMarkupContains(parent, kid);
    page.el(parent).append(...kids.map((kid) => page.el(kid)));
  }
}

/** The quote page's channel, framed, at `size`, with the synthetic glossary served and WTF? able to run. */
async function glossaryPage(size = PHONE, { terms = TERMS, arrange = null, script = SCRIPT } = {}) {
  const page = await quotePage((p) => {
    p.glossaryAvailable = true;
    p.glossaryTerms = terms.map((entry) => ({ ...entry }));
    if (arrange) arrange(p);
  }, script);
  page.document.documentElement.clientWidth = size.width;
  page.viewport.layout = size.height;
  page.viewport.visual = size.height;
  frame(page);
  await page.settle();
  return page;
}

/** Select `words` in the first message and press WTF?, as a finger does; the popover answers. */
async function pressWtf(page, words = "about the runner") {
  await page.selectText(wordsIn(rowWithId(page, "1000000000000000001")), null, words);
  await page.settle();
  await page.el("selection-chip-wtf").dispatch("click", tap(page.el("selection-chip-wtf")));
  await page.settle();
  if (!page.el("glossary-candidate-row").hidden) { await page.el("glossary-popover-define").click(); await page.settle(); }
}

/** A known term in a message, as the linker draws one, and a tap on it (the fixture's DOM has no tree walker). */
async function tapDefinedTerm(page, term = "deploy") {
  const row = rowWithId(page, "1000000000000000002");
  // The term list is read on the first selection, as on a page; the button stands after it,
  // as the linker (no tree walker here) would have left it.
  await page.selectText(wordsIn(rowWithId(page, "1000000000000000001")), null, "the first");
  await page.settle();
  await page.clearSelection();
  await page.settle();
  const button = page.document.createElement("button");
  button.className = "glossary-term";
  button.textContent = term;
  button.setAttribute("data-glossary-term", term);
  wordsIn(row).append(button);
  button.closest = (selector) => (selector === ".glossary-term" ? button : null);
  const popover = page.el("glossary-popover");
  popover.contains = (node) => { for (let at = node; at; at = at.parentNode) if (at === popover) return true; return false; };
  await page.documentEvent("click", tap(button));
  await page.settle();
  return button;
}

/** Press the popover's Glossary button. */
async function openGlossary(page) {
  await page.el("glossary-popover-open").dispatch("click", tap(page.el("glossary-popover-open")));
  await page.settle();
}

/** The entries on show, top to bottom, as their terms. */
const shownTerms = (page) => page.el("glossary-panel-list").descendants()
  .filter((node) => node.tagName === "li" && String(node.className).split(/\s+/).includes("glossary-entry"))
  .map((node) => node.descendants().find((kid) => kid.className === "glossary-entry-term").textContent);

/** The letter headings on show, top to bottom. */
const shownHeadings = (page) => page.el("glossary-panel-list").descendants()
  .filter((node) => node.tagName === "h3").map((node) => node.textContent);

/** The entry marked as the one the glossary was opened at, by its term, or null. */
const markedTerm = (page) => {
  const row = page.el("glossary-panel-list").descendants().find((node) => node.getAttribute("aria-current") === "true");
  return row ? row.descendants().find((kid) => kid.className === "glossary-entry-term").textContent : null;
};

/** Whether `node` or anything around it is inert now. */
const inertNow = (node) => {
  for (let at = node; at; at = at.parentNode) if (at.hasAttribute("inert")) return true;
  return false;
};

const ALPHABETICAL = ["42 rule", "alpha quorum", "deploy", "Élan gate", "runner", "Zephyr cache"];

for (const size of [PHONE, DESK]) {
  test(`\`#2233 vibe-talk-glossary-popup\`: the WTF? popover's Glossary button opens the whole glossary full screen, alphabetical, at the term it found; the X closes it and the focus goes back (${size.name})`, async () => {
    const page = await glossaryPage(size);
    await pressWtf(page);
    assert.equal(page.el("glossary-popover").hidden, false, "fixture: WTF? opened no popover");
    assert.equal(page.el("glossary-popover-term").textContent, "runner", "fixture: the lookup did not find the term");
    assert.equal(page.el("glossary-popover-open").hidden, false, "the WTF? popover carries no Glossary button");
    const reads = page.glossaryTermReads;
    await openGlossary(page);
    assert.equal(page.el("glossary-panel").hidden, false, "the Glossary button opened nothing");
    assert.equal(page.el("glossary-popover").hidden, true, "the popover stayed up over the glossary");
    assert.ok(page.glossaryTermReads > reads, "the glossary did not read the terms fresh as it opened");
    assert.deepStrictEqual(shownTerms(page), ALPHABETICAL, "the glossary is not alphabetical");
    assert.deepStrictEqual(shownHeadings(page), ["#", "A", "D", "E", "R", "Z"], "the letter headings are not the entries' first letters");
    assert.equal(markedTerm(page), "runner", "the glossary is not opened at the term the popover found");
    assert.equal(page.el("glossary-panel-count").textContent, "6 terms");
    // Badges from the data: reviewed and learned.
    const badges = page.el("glossary-panel-list").descendants().filter((node) => node.className === "glossary-entry-badge")
      .map((node) => `${node.getAttribute("data-origin")}=${node.textContent}`);
    assert.deepStrictEqual(badges, ["reviewed=Reviewed", "reviewed=Reviewed", "dynamic=Learned", "dynamic=Learned", "reviewed=Reviewed", "dynamic=Learned"]);
    // A desk types at once; a phone keeps its keyboard down, the focus in the popup itself.
    assert.equal(focused(page), size === DESK ? page.el("glossary-panel-search") : page.el("glossary-panel"),
      `the focus is on ${focusName(page)}`);
    await page.el("glossary-panel-close").click();
    await page.settle();
    assert.equal(page.el("glossary-panel").hidden, true, "the X did not close the glossary");
    assert.equal(focused(page), page.el("selection-chip-wtf"), `closing left the focus on ${focusName(page)}, not on WTF?`);
  });

  test(`\`#2233 vibe-talk-glossary-popup\`: a defined term's popup carries the same Glossary button, which opens the glossary at that term; Escape closes it and the focus goes back to the term (${size.name})`, async () => {
    const page = await glossaryPage(size);
    const term = await tapDefinedTerm(page, "deploy");
    assert.equal(page.el("glossary-popover").hidden, false, "fixture: the defined term opened no popup");
    assert.equal(page.el("glossary-popover-term").textContent, "deploy");
    assert.equal(page.el("glossary-popover-open").hidden, false, "the defined term's popup carries no Glossary button");
    await openGlossary(page);
    assert.equal(page.el("glossary-panel").hidden, false);
    assert.equal(markedTerm(page), "deploy", "the glossary is not opened at the tapped term");
    const escape = await press(page, focused(page), "Escape");
    assert.equal(escape.defaulted, false, "Escape in the glossary was left to the browser");
    assert.equal(page.el("glossary-panel").hidden, true, "Escape did not close the glossary");
    assert.equal(focused(page), term, `closing left the focus on ${focusName(page)}, not on the term`);
  });
}

test("`#2233 vibe-talk-glossary-popup`: the search filters as it is typed, terms first, then words in definitions, and says when nothing matches", async () => {
  const page = await glossaryPage(DESK);
  await pressWtf(page, "about the zzz");
  assert.equal(page.el("glossary-popover-open").hidden, false, "a not-found answer carries no Glossary button");
  await openGlossary(page);
  assert.equal(markedTerm(page), null, "a not-found answer opened the glossary at a term");
  const search = page.el("glossary-panel-search");
  await search.setValue("RUNNER");
  assert.deepStrictEqual(shownTerms(page), ["runner", "Zephyr cache"], "the term match is not first, then the definition match");
  assert.deepStrictEqual(shownHeadings(page), ["In definitions"]);
  assert.equal(page.el("glossary-panel-count").textContent, "2 of 6 terms");
  await search.setValue("  alpha   quorum ");
  assert.deepStrictEqual(shownTerms(page), ["alpha quorum"], "runs of spaces and case changed the match");
  await search.setValue("nothing synthetic like this");
  assert.deepStrictEqual(shownTerms(page), []);
  assert.equal(page.el("glossary-panel-state").hidden, false);
  assert.equal(page.el("glossary-panel-state").textContent, "No terms match “nothing synthetic like this”.");
  await search.setValue("");
  assert.deepStrictEqual(shownTerms(page), ALPHABETICAL, "clearing the search did not bring every term back");
  assert.equal(page.el("glossary-panel-state").hidden, true);
});

test("`#2233 vibe-talk-glossary-popup`: an empty glossary says how to learn a term, and a failed read says so with Retry", async () => {
  const page = await glossaryPage(PHONE, { terms: [] });
  await pressWtf(page, "about the runner");
  await openGlossary(page);
  assert.deepStrictEqual(shownTerms(page), []);
  assert.equal(page.el("glossary-panel-state").textContent,
    "No glossary entries yet. Select words in a message and press WTF? to learn one.");
  assert.equal(page.el("glossary-panel-retry").hidden, true);
  await page.el("glossary-panel-close").click();
  page.glossaryTermsStatus = 503;
  page.glossaryTerms = TERMS.map((entry) => ({ ...entry }));
  await pressWtf(page, "about the zzz");
  await openGlossary(page);
  assert.match(page.el("glossary-panel-state").textContent, /^Couldn't load the glossary/);
  assert.equal(page.el("glossary-panel-retry").hidden, false, "a failed read offers no Retry");
  page.glossaryTermsStatus = 200;
  await page.el("glossary-panel-retry").click();
  await page.settle();
  assert.deepStrictEqual(shownTerms(page), ALPHABETICAL, "Retry did not read the glossary again");
  assert.equal(page.el("glossary-panel-retry").hidden, true);
});

test("`#2233 vibe-talk-glossary-popup`: learned entries are text only: markup in a definition stays words, and a javascript: source is no link", async () => {
  const hostile = [
    { term: "img trap", definition: '<img src=x onerror="window.__glossaryPwned=1">a synthetic trap', origin: "dynamic",
      source: { kind: "message", href: "javascript:window.__glossaryPwned=1", label: "<b>click me</b>" } },
    { term: "<script>term</script>", definition: "a synthetic term with markup in its name", origin: "dynamic", source: null },
  ];
  const page = await glossaryPage(DESK, { terms: hostile });
  const createdBefore = page.createdTags.length;
  await pressWtf(page, "about the img trap");
  await openGlossary(page);
  const made = page.createdTags.slice(createdBefore);
  assert.ok(!made.includes("img") && !made.includes("script") && !made.includes("b"), `markup became elements: ${made.join(" ")}`);
  assert.equal(page.templatesParsed, 0, "the glossary parsed markup");
  const list = page.el("glossary-panel-list");
  const definitions = list.descendants().filter((node) => node.className === "glossary-entry-definition").map((node) => node.textContent);
  assert.ok(definitions.includes('<img src=x onerror="window.__glossaryPwned=1">a synthetic trap'), "the definition was not kept as words");
  assert.ok(shownTerms(page).includes("<script>term</script>"), "the term was not kept as words");
  // No link at all for the javascript: source: its label is plain words.
  assert.ok(!list.descendants().some((node) => node.tagName === "a"), "a javascript: source became a link");
  const label = list.descendants().find((node) => node.className === "glossary-entry-source-text");
  assert.equal(label && label.textContent, "<b>click me</b>");
  // And the popover shows no source line for it either.
  await page.el("glossary-panel-close").click();
  await pressWtf(page, "about the img trap");
  assert.equal(page.el("glossary-popover-term").textContent, "img trap", "fixture: the lookup did not find the hostile term");
  assert.equal(page.el("glossary-popover-source").hidden, true, "the popover linked a javascript: source");
  assert.notEqual(page.el("glossary-popover-link").getAttribute("href"), "javascript:window.__glossaryPwned=1");
});

test("`#3455 definition-requests-weekly-thread`: an outside definition site links in a new tab, and only an https one does", async () => {
  const terms = [
    { term: "moonbase", definition: "The nightly cache sweep.", origin: "dynamic",
      source: { kind: "link", href: "https://example.test/moonbase#L12", label: "moonbase.rs" } },
    { term: "splice", definition: "A synthetic join.", origin: "dynamic",
      source: { kind: "link", href: "javascript:window.__glossaryPwned=1", label: "click me" } },
    { term: "harbor", definition: "A synthetic wait.", origin: "dynamic",
      source: { kind: "link", href: "https://reader:secret@example.test/harbor", label: "credentials" } },
  ];
  const page = await glossaryPage(DESK, { terms });
  await pressWtf(page, "about the moonbase");
  const popoverLink = page.el("glossary-popover-link");
  assert.equal(page.el("glossary-popover-source").hidden, false, "the popover hid the site");
  assert.equal(popoverLink.getAttribute("href"), "https://example.test/moonbase#L12");
  assert.equal(popoverLink.getAttribute("target"), "_blank");
  assert.equal(popoverLink.getAttribute("rel"), "noopener noreferrer");
  await openGlossary(page);
  const links = page.el("glossary-panel-list").descendants().filter((node) => node.tagName === "a");
  assert.equal(links.length, 1, "only the https site became a link");
  assert.equal(links[0].getAttribute("href"), "https://example.test/moonbase#L12");
  assert.equal(links[0].getAttribute("target"), "_blank");
  assert.equal(links[0].getAttribute("rel"), "noopener noreferrer");
});

test("`#2233 vibe-talk-glossary-popup`: while the glossary is up nothing under it takes a tap, a key or the focus, and closing gives back exactly what was there: Discuss open, the list where it was", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => { p.discussAvailable = true; } });
  await page.el("discuss-open").click();
  await page.settle();
  assert.equal(page.el("discuss-panel").hidden, false, "fixture: Discuss did not open");
  const area = page.el("scroll-area");
  const scrollBefore = area.scrollTop;
  const rowTopBefore = rowWithId(page, "1000000000000000002").getBoundingClientRect().top;
  await pressWtf(page);
  await openGlossary(page);
  assert.equal(page.el("glossary-panel").hidden, false);
  // Inert: the strip, the list (and the composer under it), Discuss, the top bar, the dock with Pace and Read.
  for (const id of ["selection-chip-row", "scroll-area", "discuss-panel", "topbar", "dock", "read-speed"]) {
    assert.equal(inertNow(page.el(id)), true, `#${id} can still be reached under the glossary`);
  }
  assert.equal(inertNow(page.el("glossary-panel")), false, "the glossary made itself inert");
  // Beyond the main screen, and in the flow: dimmed too, so nothing unreachable looks pressable.
  assert.equal(page.el("topbar").hasAttribute("data-under-dim"), true, "the top bar is not dimmed");
  assert.equal(page.el("dock").hasAttribute("data-under-dim"), true, "the dock is not dimmed");
  // The page's keys stand down: Ctrl+/ opens no search, Ctrl+S takes no box, and Tab stays in the glossary.
  // Dispatch returns before it swallows either chord, so both browser defaults stay the browser's —
  // which is what the key list, Help and the README now say instead of promising them away (`#3359`).
  let key = await press(page, page.el("glossary-panel"), "/", { ctrlKey: true });
  assert.equal(page.el("search-field").hidden, true, "Ctrl+/ opened the search under the glossary");
  assert.equal(key.defaulted, true, "Ctrl+/'s default was taken under the glossary");
  key = await press(page, page.el("glossary-panel"), "s", { ctrlKey: true });
  assert.ok(!String(focused(page)?.id || "").includes("compose"), `Ctrl+S took the focus to ${focusName(page)} under the glossary`);
  assert.equal(key.defaulted, true, "Ctrl+S's Save page was taken under the glossary");
  // Tab goes round the glossary's own stops: Shift+Tab from its first (the X) to its last (the runner's
  // source link), and Tab from there back to the X.
  key = await press(page, page.el("glossary-panel-close"), "Tab", { shiftKey: true });
  assert.equal(key.defaulted, false, "Shift+Tab from the glossary's first stop went on to the page under it");
  const last = page.el("glossary-panel-list").descendants().filter((node) => node.tagName === "a" || node.tagName === "button").at(-1);
  assert.equal(focused(page), last, `Shift+Tab from the X went to ${focusName(page)}, not the glossary's last stop`);
  key = await press(page, last, "Tab");
  assert.equal(key.defaulted, false, "Tab from the glossary's last stop went on to the page under it");
  assert.equal(focused(page), page.el("glossary-panel-close"), `Tab from the last stop went to ${focusName(page)}`);
  await page.el("glossary-panel-close").click();
  await page.settle();
  for (const id of ["selection-chip-row", "scroll-area", "discuss-panel", "topbar", "dock"]) {
    assert.equal(inertNow(page.el(id)), false, `#${id} stayed inert after the glossary closed`);
    assert.equal(page.el(id).hasAttribute("data-under-dim"), false, `#${id} stayed dimmed after the glossary closed`);
  }
  assert.equal(page.el("discuss-panel").hidden, false, "closing the glossary closed Discuss");
  assert.equal(area.scrollTop, scrollBefore, "the list moved under the glossary");
  assert.equal(rowWithId(page, "1000000000000000002").getBoundingClientRect().top, rowTopBefore, "a row moved under the glossary (dy must be 0)");
  // And the keys are the page's again.
  await press(page, null, "/", { ctrlKey: true });
  assert.equal(page.el("search-field").hidden, false, "fixture: Ctrl+/ opens the search with the glossary closed");
});

test("`#2233 vibe-talk-glossary-popup`: THE CONTROL: with the key dispatch not standing down, Ctrl+/ under the glossary reads as reaching the page", async () => {
  const guard = "    onEverywhereKey(event) {\n      if (!event || event.isComposing || event.keyCode === 229) return;\n";
  const control = await glossaryPage(PHONE, { script: await brokenModule([{ file: "src/view/shell/keydispatch.ts",
    find: `${guard}      if (deps.pageCovered?.()) return;\n`, replace: guard }]) });
  await pressWtf(control);
  await openGlossary(control);
  await press(control, control.el("glossary-panel"), "/", { ctrlKey: true });
  assert.equal(control.el("search-field").hidden, false, "a page whose keys never stand down still read as blocked, so the test cannot see it");
});

test("`#2233 vibe-talk-glossary-popup`: one phone Back closes the glossary alone; Discuss under it stays open", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => { p.discussAvailable = true; p.enableHistory(); } });
  await page.el("discuss-open").click();
  await page.settle();
  assert.equal(page.el("discuss-panel").hidden, false, "fixture: Discuss did not open");
  await pressWtf(page);
  await openGlossary(page);
  await page.traverse();
  assert.equal(page.el("glossary-panel").hidden, false);
  await page.browserBack();
  await page.settle();
  assert.equal(page.left, false, "Back left the app");
  assert.equal(page.el("glossary-panel").hidden, true, "Back did not close the glossary");
  assert.equal(page.el("discuss-panel").hidden, false, "one Back closed Discuss as well as the glossary");
});

test("`#2233 vibe-talk-glossary-popup`: a message source closes the glossary and jumps to the message through the page's jump; a document source opens it in Documents", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => {
    p.enableHistory();
    p.documents = [{ key: "paste:synthetic-runbook", title: "Synthetic runbook", content: "# Synthetic runbook\n\nMade-up steps.\n", outline: ["Synthetic runbook"] }];
  } });
  await pressWtf(page);
  await openGlossary(page);
  const list = page.el("glossary-panel-list");
  const messageLink = list.descendants().find((node) => node.getAttribute("data-glossary-source") === "message");
  assert.ok(messageLink, "the message source is no link");
  assert.equal(messageLink.tagName, "a");
  assert.equal(messageLink.getAttribute("href"), TERMS[0].source.href);
  const press1 = tap(messageLink);
  await list.dispatch("click", press1);
  await page.settle();
  assert.equal(press1.defaultPrevented, true, "the message source was left to the browser");
  assert.equal(page.el("glossary-panel").hidden, true, "the message source did not close the glossary");
  await untilDeepLink(page, () => rowWithId(page, "1000000000000000002")?.getAttribute("data-landed") === "true");
  assert.equal(rowWithId(page, "1000000000000000002").getAttribute("data-landed"), "true", "the jump did not land on the message");
  // A document source: the reader opens on it.
  await pressWtf(page);
  await openGlossary(page);
  const docLink = page.el("glossary-panel-list").descendants().find((node) => node.getAttribute("data-glossary-source") === "document");
  assert.ok(docLink, "the document source is no button");
  assert.equal(docLink.tagName, "button");
  await page.el("glossary-panel-list").dispatch("click", tap(docLink));
  await page.settle();
  assert.equal(page.el("glossary-panel").hidden, true, "the document source did not close the glossary");
  await untilDeepLink(page, () => !page.el("docs-reader").hidden && page.el("doc-title").text().includes("Synthetic runbook"));
  assert.equal(page.tab(), "docs", `the document source did not open Documents: ${page.requests.slice(-4).join(" | ")}`);
  assert.ok(page.el("doc-title").text().includes("Synthetic runbook"), "Documents did not open the source document");
});

test("`#2233 vibe-talk-glossary-popup` + `#3228`: Hide and Glossary share the term's row as matching rectangles, and an empty footer takes no room", () => {
  assertMarkupContains("glossary-popover", "glossary-popover-open");
  assert.match(CSS, /\.glossary-popover-head \{[^}]*display: flex;/,
    "the term and its controls don't share a row");
  assert.match(CSS, /\.glossary-popover-open,\s*\.glossary-popover-hide \{[^}]*height: 1\.8rem;/,
    "Hide and Glossary aren't matching rectangles");
  assert.match(CSS, /\.glossary-popover-actions:not\(:has\(> button:not\(\[hidden\]\)\)\)/,
    "an empty actions row still takes room");
});

/** Tap the popover's own source link, as a finger does. */
async function tapPopoverSource(page) {
  const link = page.el("glossary-popover-link");
  await link.dispatch("click", { ...tap(link), currentTarget: link });
  await page.settle();
}

const RUNBOOK = { key: "paste:synthetic-runbook", title: "Synthetic runbook", content: "# Synthetic runbook\n\nMade-up steps.\n", outline: ["Synthetic runbook"] };

test("`#2233 vibe-talk-glossary-popup`: the popover's document source opens the document in Documents (it used to load the reader and leave the channel on screen)", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => { p.documents = [{ ...RUNBOOK }]; } });
  await tapDefinedTerm(page, "deploy");
  assert.equal(page.el("glossary-popover-source").hidden, false, "fixture: the defined term's popup shows no source");
  assert.equal(page.el("glossary-popover-link").textContent, "Synthetic runbook");
  await tapPopoverSource(page);
  assert.equal(page.el("glossary-popover").hidden, true, "the source tap left the popover up");
  await untilDeepLink(page, () => page.tab() === "docs" && page.el("doc-title").text().includes("Synthetic runbook"));
  assert.equal(page.tab(), "docs", "the document source left the channel on screen");
  assert.ok(page.el("doc-title").text().includes("Synthetic runbook"), "Documents did not open the source document");
});

test("`#2233 vibe-talk-glossary-popup`: THE CONTROL (the code before): without the switch to Documents, the source tap reads as leaving the channel on screen", async () => {
  const control = await glossaryPage(PHONE, {
    arrange: (p) => { p.documents = [{ ...RUNBOOK }]; },
    script: await brokenModule([{ file: "src/app/main.js",
      find: '    chooseMajorView("docs", true);\n    void documentsView.show(key);\n  },\n  tokenKnown:',
      replace: "    void documentsView.show(key);\n  },\n  tokenKnown:" }]),
  });
  await tapDefinedTerm(control, "deploy");
  await tapPopoverSource(control);
  await untilDeepLink(control, () => control.requests.some((request) => request.includes("/api/v1/documents/paste%3Asynthetic-runbook")));
  assert.ok(control.requests.some((request) => request.includes("/api/v1/documents/paste%3Asynthetic-runbook")), "fixture: the old code did not even read the document");
  assert.equal(control.tab(), "discord", "the old code switched to Documents after all, so the test cannot tell the fix from it");
});

test("`#2273 vibe-talk-cross-view-back-lands-wrong`: the popover's message source jumps in the app (a Back level), never reloading the page on its address", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => { p.enableHistory(); } });
  await tapDefinedTerm(page, "runner");
  assert.equal(page.el("glossary-popover-source").hidden, false, "fixture: the defined term's popup shows no source");
  assert.equal(page.el("glossary-popover-link").textContent, "the second message");
  await tapPopoverSource(page);
  assert.equal(page.el("glossary-popover").hidden, true, "the source tap left the popover up");
  await untilDeepLink(page, () => rowWithId(page, "1000000000000000002")?.getAttribute("data-landed") === "true");
  assert.equal(rowWithId(page, "1000000000000000002")?.getAttribute("data-landed"), "true",
    "the message source did not land its message in the app");
});

test("`#2233 vibe-talk-glossary-popup`: a source jump taken with Discuss open beneath leaves Discuss open", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => { p.enableHistory(); p.discussAvailable = true; } });
  await page.el("discuss-open").click();
  await page.settle();
  assert.equal(page.el("discuss-panel").hidden, false, "fixture: Discuss did not open");
  await pressWtf(page);
  await openGlossary(page);
  const list = page.el("glossary-panel-list");
  const messageLink = list.descendants().find((node) => node.getAttribute("data-glossary-source") === "message");
  await list.dispatch("click", tap(messageLink));
  await page.settle();
  await untilDeepLink(page, () => rowWithId(page, "1000000000000000002")?.getAttribute("data-landed") === "true");
  assert.equal(page.el("discuss-panel").hidden, false, "the source jump closed Discuss");
});

test("`#2714 vibe-talk-glossary-hide-terms`: Hide unwraps the term, persists it, Settings and Glossary list it with Unhide", async () => {
  const page = await glossaryPage(PHONE);
  const button = await tapDefinedTerm(page, "deploy");
  assert.equal(page.el("glossary-popover-hide").hidden, false, "a known term carries no Hide");
  await page.el("glossary-popover-hide").click();
  await page.settle();
  assert.equal(page.el("glossary-popover").hidden, true, "hiding left the popover up");
  assert.equal(button.parentNode, null, "the hidden term is still a button in message text");
  assert.deepStrictEqual(JSON.parse(page.storage.get("vibe-talk.voice.glossary-hidden")), ["deploy"]);
  const rows = page.el("glossary-hidden-list").descendants();
  assert.ok(rows.some((n) => n.textContent === "deploy"), "Settings does not list the hidden word");
  const settingsUnhide = rows.find((n) => n.tagName === "button" && n.textContent === "Unhide");
  assert.ok(settingsUnhide, "Settings carries no Unhide");
  // The full glossary still lists it, marked, with its own Unhide; search finds it.
  await pressWtf(page);
  await openGlossary(page);
  assert.ok(shownTerms(page).includes("deploy"));
  assert.ok(page.el("glossary-panel-list").descendants().some((n) => n.textContent === "Hidden"), "no Hidden badge");
  await page.el("glossary-panel-search").setValue("deploy");
  assert.deepStrictEqual(shownTerms(page), ["deploy", "42 rule"]);
  await page.el("glossary-panel-close").click();
  await settingsUnhide.click();
  await page.settle();
  assert.deepStrictEqual(JSON.parse(page.storage.get("vibe-talk.voice.glossary-hidden")), []);
  assert.match(page.el("glossary-hidden-state").textContent, /No hidden/);
});

test("`#2714 vibe-talk-glossary-hide-terms`: a hide past the synced-value limit is refused by name, nothing truncated", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => {
    p.storage.set("vibe-talk.voice.glossary-hidden", JSON.stringify(["x".repeat(64 * 1024 - 10)]));
  } });
  const before = page.storage.get("vibe-talk.voice.glossary-hidden");
  const button = await tapDefinedTerm(page, "deploy");
  await page.el("glossary-popover-hide").click();
  await page.settle();
  assert.equal(page.el("glossary-popover").hidden, false, "a refused hide closed the popover");
  assert.match(page.el("glossary-popover-state").textContent, /deploy.*too large|too large.*deploy/i);
  assert.equal(page.storage.get("vibe-talk.voice.glossary-hidden"), before, "the list was truncated or rewritten");
  assert.ok(button.parentNode, "the refused term was unlinked anyway");
});

test("`#2714 vibe-talk-glossary-hide-terms`: a kept hidden list is back on reload, in Settings and the Glossary", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => p.storage.set("vibe-talk.voice.glossary-hidden", '["Deploy"]') });
  assert.ok(page.el("glossary-hidden-list").descendants().some((n) => n.textContent === "Deploy"));
  await pressWtf(page);
  await openGlossary(page);
  assert.ok(page.el("glossary-panel-list").descendants().some((n) => n.textContent === "Hidden"));
});

test("`#3211`: candidate is editable, failure offers Ask the coding agent", async () => {
  const page = await glossaryPage(PHONE);
  await page.selectText(wordsIn(rowWithId(page, "1000000000000000001")), null, "about the zzz");
  await page.settle();
  await page.el("selection-chip-wtf").dispatch("click", tap(page.el("selection-chip-wtf")));
  await page.settle();
  assert.equal(page.el("glossary-candidate-row").hidden, false);
  assert.ok(page.el("glossary-candidate").value);
  await page.el("glossary-popover-define").click();
  await page.settle();
  assert.match(page.el("glossary-popover-body").textContent, /Couldn't define/);
  assert.equal(page.el("glossary-popover-ask").hidden, false);
});

test("`#3233`: glossary terms stay in their channel, and a same-channel refetch keeps the button", async () => {
  const page = await glossaryPage(PHONE, { arrange: (p) => {
    p.channels = [{ ...CHANNEL }, { ...OTHER_CHANNEL }];
    p.glossaryTermsByChannel = {
      [CHANNEL.id]: TERMS,
      // "deploy" is in both lists, with different meanings: only the channel check unlinks it.
      [OTHER_CHANNEL.id]: [
        { term: "deploy", definition: "The other channel's deployment.", origin: "dynamic", source: null },
        { term: "moonbase", definition: "The other channel's job.", origin: "dynamic", source: null },
      ],
    };
  } });
  serveByChannel(page, {
    [CHANNEL.id]: page.messages,
    [OTHER_CHANNEL.id]: [message({ id: "3100000000000000002", channel_id: OTHER_CHANNEL.id, content: "deploy and moonbase" })],
  });
  const insert = (rowId, term) => {
    const b = page.document.createElement("button");
    b.className = "glossary-term"; b.textContent = term; b.setAttribute("data-glossary-term", term);
    wordsIn(rowWithId(page, rowId)).append(b);
    b.closest = (sel) => (sel === ".glossary-term" ? b : null);
    return b;
  };
  const select = async (rowId, words) => { await page.selectText(wordsIn(rowWithId(page, rowId)), null, words); await page.settle(); await page.clearSelection(); await page.settle(); };

  // First channel: terms load on selection, then the buttons stand as the linker left them.
  await select("1000000000000000001", "the first");
  assert.equal(page.glossaryTermReads, 1);
  const deploy = insert("1000000000000000002", "deploy");
  const runner = insert("1000000000000000002", "runner");
  await page.documentEvent("click", tap(deploy)); await page.settle();
  assert.equal(page.el("glossary-popover-term").textContent, "deploy");
  assert.match(page.el("glossary-popover-body").textContent, /test fleet/);

  // Same-channel refetch through the glossary panel, with runner dropped server-side.
  page.glossaryTermsByChannel[CHANNEL.id] = TERMS.filter((t) => t.term !== "runner");
  await openGlossary(page);
  assert.equal(page.glossaryTermReads, 2, "the panel did not refetch");
  assert.ok(deploy.parentNode, "a same-channel refetch replaced the standing button");
  assert.equal(runner.parentNode, null, "a dropped term stayed linked");
  await page.el("glossary-panel-close").click(); await page.settle();
  assert.equal(page.el("glossary-popover").hidden, true);

  // Switch: buttons standing in the log when the new channel's terms arrive must go,
  // deploy included even though the new list has its own deploy.
  await readChannel(page, OTHER_CHANNEL.id);
  const staleDeploy = insert("3100000000000000002", "deploy");
  const staleZephyr = insert("3100000000000000002", "Zephyr cache");
  await page.documentEvent("click", tap(staleZephyr)); await page.settle();
  assert.equal(page.el("glossary-popover").hidden, true, "a click before the new terms arrived opened the old channel's term");
  await select("3100000000000000002", "moonbase");
  assert.equal(page.glossaryTermReads, 3, "the switch did not fetch the other channel's terms");
  assert.equal(staleDeploy.parentNode, null, "the first channel's deploy stayed linked after the switch");
  assert.equal(staleZephyr.parentNode, null, "a term the other channel lacks stayed linked");
  await page.documentEvent("click", tap(staleZephyr)); await page.settle();
  assert.equal(page.el("glossary-popover").hidden, true, "a stale click opened the first channel's term");
  const moon = insert("3100000000000000002", "moonbase");
  await page.documentEvent("click", tap(moon)); await page.settle();
  assert.equal(page.el("glossary-popover-term").textContent, "moonbase");
  assert.match(page.el("glossary-popover-body").textContent, /other channel's job/);
});

test("`#3456 dated-glossary-definitions`: a term tapped inside an old message is glossed by the meaning that stood then, and the glossary shows both meanings, first seen and the pending proposal", async () => {
  // The fixture's messages stand on Aug 19, 2026, between the two meanings.
  const at = (iso) => Date.parse(iso);
  const terms = [{
    term: "deploy", definition: "A synthetic release train the crew runs.", origin: "dynamic",
    source: { kind: "document", href: "paste:synthetic-runbook", label: "Synthetic runbook" },
    meanings: [
      { definition: "Shipping a synthetic build to the test fleet.", origin: "dynamic",
        source: { kind: "message", href: `?c=${CHANNEL.id}&v=main&m=discord:${CHANNEL.id}:1000000000000000001`, label: "the defining message" },
        from_ms: at("2026-01-10T12:00:00Z"), from_date: null, start_known: true,
        until_ms: at("2026-09-01T00:00:00Z"), until_date: "2026-09-01", until_known: true, dependencies: [], uses: 2 },
      { definition: "A synthetic release train the crew runs.", origin: "dynamic",
        source: { kind: "document", href: "paste:synthetic-runbook", label: "Synthetic runbook" },
        from_ms: at("2026-09-01T00:00:00Z"), from_date: "2026-09-01", start_known: true,
        until_ms: null, until_date: null, until_known: false, dependencies: [], uses: 1 },
    ],
    proposals: [{ definition: "A synthetic train nobody has accepted yet.", source: null,
      signals: ["explicit_later_site"], requires_person: false }],
    first_seen: { at_ms: at("2026-01-05T12:00:00Z"),
      source: { kind: "message", href: `?c=${CHANNEL.id}&v=main&m=discord:${CHANNEL.id}:1000000000000000001`, label: "first use" } },
    latest_seen: { at_ms: at("2026-09-20T12:00:00Z"),
      source: { kind: "message", href: `?c=${CHANNEL.id}&v=main&m=discord:${CHANNEL.id}:1000000000000000002`, label: "latest use" } },
  }];
  const page = await glossaryPage(DESK, { terms });
  await tapDefinedTerm(page, "deploy");
  assert.equal(page.el("glossary-popover-body").textContent, "Shipping a synthetic build to the test fleet.",
    "the old message was glossed with today's meaning");
  assert.match(page.el("glossary-popover-state").textContent,
    /What it meant when this message was written\. Redefined Sep 1, 2026\./);
  assert.equal(page.el("glossary-popover-link").textContent, "the defining message",
    "the source is the standing meaning's, not the earlier one's");

  await openGlossary(page);
  const list = page.el("glossary-panel-list");
  assert.equal(list.descendants().find((node) => node.className === "glossary-entry-definition").textContent,
    "A synthetic release train the crew runs.", "the glossary's standing definition moved");
  const history = list.descendants().filter((node) => node.className === "glossary-entry-history")
    .map((node) => node.text());
  assert.ok(history.some((line) => /Earlier, Jan 10, 2026 – Sep 1, 2026: Shipping a synthetic build/.test(line)),
    `no earlier meaning with its dates: ${history.join(" | ")}`);
  assert.ok(history.some((line) => /First seen Jan 5, 2026 · latest Sep 20, 2026/.test(line)),
    `no first seen: ${history.join(" | ")}`);
  assert.ok(history.some((line) => /Proposed redefinition, not accepted: A synthetic train nobody has accepted yet\./.test(line)),
    `a proposal read as a meaning, or vanished: ${history.join(" | ")}`);
});

test("`#3456 dated-glossary-definitions`: an undated learned meaning says it carries no date, in the popover and the glossary", async () => {
  // A legacy row with no recording instant. The server can't place it
  // against any message, and silence in the popover read exactly as a
  // reviewed gloss does.
  const terms = [{
    term: "deploy", definition: "Shipping a synthetic build to the test fleet.", origin: "dynamic",
    source: null,
    meanings: [{ definition: "Shipping a synthetic build to the test fleet.", origin: "dynamic",
      source: null, from_ms: null, from_date: null, start_known: false,
      until_ms: null, until_date: null, until_known: false, dependencies: [], uses: 0 }],
    proposals: [], first_seen: null, latest_seen: null,
  }];
  const page = await glossaryPage(DESK, { terms });
  await tapDefinedTerm(page, "deploy");
  assert.equal(page.el("glossary-popover-body").textContent, "Shipping a synthetic build to the test fleet.");
  assert.match(page.el("glossary-popover-state").textContent,
    /This learned meaning carries no date, so the server can't say it stood when this message was written\./,
    "an undated learned gloss read as reviewed");
  await openGlossary(page);
  const history = page.el("glossary-panel-list").descendants()
    .filter((node) => node.className === "glossary-entry-history").map((node) => node.text());
  assert.ok(history.some((line) => /This learned meaning carries no date; when it was recorded wasn't kept\./.test(line)),
    `the glossary didn't say the meaning is undated: ${history.join(" | ")}`);
});

/** `#3462`: one verdict with a dependency of each kind, as the server sends it. */
const DANGLING = {
  status: "dangling", reason: "missing_dependency", unattempted: 2, at_ms: null,
  dependencies: [
    { term: "beta sweep", status: "grounded", reason: null, origin: "dynamic",
      definition: "The nightly cleanup of old files.",
      source: { kind: "link", href: "https://example.test/beta", label: "beta site" }, depth: 1 },
    { term: "wave three", status: "dangling", reason: "no_definition", origin: null,
      definition: null, source: null, depth: 1 },
    { term: "gate", status: "unattempted", reason: "closure_bound", origin: "reviewed",
      definition: "The validation gate a change passes.", source: null, depth: 2 },
  ],
};
const HOLDS = { status: "grounded", reason: null, unattempted: 0, at_ms: null, dependencies: [] };

/** The dependency rows on show, as `[chip, words]` apiece. */
const dependencyRows = (page) => page.el("glossary-popover-dependencies").descendants()
  .filter((node) => node.tagName === "li")
  .map((row) => [row.descendants().find((kid) => kid.className === "glossary-dependency-chip")?.textContent,
    row.getAttribute("data-status"), row.text()]);

test("`#3462 wtf-grounding-page`: a definition explaining pidgin with more pidgin never reads as understood, and each dependency opens in place", async () => {
  const terms = [
    { term: "runner", definition: "The crew that runs the beta sweep after wave three.", origin: "dynamic",
      source: null, grounding: DANGLING },
    { term: "deploy", definition: "Shipping a synthetic build.", origin: "dynamic", source: null,
      grounding: { status: "dangling", reason: "inaccessible_source", unattempted: 0, at_ms: null, dependencies: [] } },
  ];
  const page = await glossaryPage(PHONE, { terms });
  await pressWtf(page);
  assert.equal(page.el("glossary-popover-grounding").hidden, false, "the popover says nothing about the dependencies");
  assert.equal(page.el("glossary-popover-grounding").getAttribute("data-grounding"), "dangling");
  assert.match(page.el("glossary-popover-grounding-state").textContent, /^Not grounded —/,
    "a dangling definition wasn't called not grounded outright");
  const rows = dependencyRows(page);
  assert.deepStrictEqual(rows.map(([chip, status]) => [chip, status]),
    [["Grounded", "grounded"], ["Dangling", "dangling"], ["Unattempted", "unattempted"]],
    `the rows don't carry one of each: ${JSON.stringify(rows)}`);
  // "Stood", not "in this glossary": under an old message the term may be defined today,
  // and it's the date the check couldn't satisfy.
  assert.match(rows[1][2], /wave three.*no definition stood for it/,
    "the term nobody defined isn't named, which is the whole point of the server sending it");
  assert.match(rows[2][2], /gate.*Reviewed · its own dependencies weren't checked/);
  assert.match(page.el("glossary-popover-grounding-more").text(),
    /Unattempted 2 more dependencies weren't checked in this request\./,
    "the bound's remainder was dropped rather than labelled");

  // One click opens a dependency where it stands, definition and source together, and the
  // source gets the same https-only check the definition's own does.
  const open = page.el("glossary-popover-dependencies").descendants()
    .find((node) => node.className === "glossary-dependency-open" && node.textContent === "beta sweep");
  assert.ok(open, "a defined dependency doesn't open");
  const detail = page.el("glossary-popover-dependencies").descendants()
    .find((node) => node.className === "glossary-dependency-detail" && node.text().includes("nightly cleanup"));
  assert.equal(detail.hidden, true, "the detail stood open before anyone asked");
  await open.click();
  await page.settle();
  assert.equal(detail.hidden, false, "one click didn't open the dependency");
  assert.equal(open.getAttribute("aria-expanded"), "true");
  const link = detail.descendants().find((node) => node.tagName === "a");
  assert.equal(link.getAttribute("href"), "https://example.test/beta");
  assert.equal(link.getAttribute("target"), "_blank");
  await open.click();
  assert.equal(detail.hidden, true, "the row wouldn't close again");

  // The panel and the link read the same verdict. A button the linker drew before this read
  // takes the warning underline where it stands, because the linker never revisits it.
  const button = await tapDefinedTerm(page, "deploy");
  assert.match(page.el("glossary-popover-grounding-state").textContent,
    /Not grounded — the server can't still link this definition's source\./,
    "a moved source read as known in the popover");
  await openGlossary(page);
  assert.equal(button.className, "glossary-term glossary-term-ungrounded",
    "the kept link kept its plain underline through the refetch");
  assert.equal(button.getAttribute("data-grounding"), "dangling");
  const badges = page.el("glossary-panel-list").descendants()
    .filter((node) => node.getAttribute("data-grounding") && node.className.includes("badge"))
    .map((node) => node.textContent);
  assert.deepStrictEqual(badges, ["Not grounded", "Not grounded"], "the panel lists dangling rows plain");
});

test("`#3462 wtf-grounding-page`: a tapped term is checked at its message's instant, and a check nobody could read doesn't borrow today's verdict", async () => {
  const terms = [{ term: "deploy", definition: "A synthetic release train.", origin: "dynamic",
    source: null, grounding: HOLDS }];
  const page = await glossaryPage(DESK, { terms, arrange: (p) => {
    // Grounded today, dangling when the fixture's August message was written: its dependency
    // hadn't been defined yet, which no per-meaning verdict in the term list could have said.
    p.glossaryGrounding = (term, atMs) => ({ term, grounding: { ...DANGLING, at_ms: atMs } });
  } });
  await tapDefinedTerm(page, "deploy");
  assert.equal(page.glossaryGroundingReads.length, 1, "the tap didn't ask for a dated check");
  assert.equal(page.glossaryGroundingReads[0].term, "deploy");
  assert.ok(Number.isFinite(page.glossaryGroundingReads[0].atMs), "the check named no instant");
  assert.equal(page.el("glossary-popover-grounding").getAttribute("data-grounding"), "dangling",
    "today's grounded verdict stood under an old message");
  assert.match(page.el("glossary-popover-grounding-state").textContent, /^Not grounded —/);

  // The same tap where the check can't be read: unchecked, never the standing verdict.
  const failed = await glossaryPage(DESK, { terms, arrange: (p) => { p.glossaryGrounding = () => null; } });
  await tapDefinedTerm(failed, "deploy");
  assert.equal(failed.el("glossary-popover-grounding").getAttribute("data-grounding"), "unchecked");
  assert.match(failed.el("glossary-popover-grounding-state").textContent,
    /Dependencies weren't checked for this message\./);
  assert.deepStrictEqual(dependencyRows(failed), []);

  // And an older server, which sends no verdict and has no route to ask.
  const older = await glossaryPage(DESK, {
    terms: [{ term: "deploy", definition: "A synthetic release train.", origin: "dynamic", source: null }],
  });
  await tapDefinedTerm(older, "deploy");
  assert.equal(older.glossaryGroundingReads.length, 0, "an older server was asked for a route it hasn't got");
  assert.match(older.el("glossary-popover-grounding-state").textContent, /Dependencies weren't checked/);
});

test("`#3462 wtf-grounding-page`: a slow dated check doesn't land under the next popover, and an unattempted lookup isn't a miss", async () => {
  let release;
  const terms = [
    { term: "deploy", definition: "A synthetic release train.", origin: "dynamic", source: null, grounding: HOLDS },
    { term: "runner", definition: "A synthetic build worker.", origin: "reviewed", source: null, grounding: HOLDS },
  ];
  const page = await glossaryPage(PHONE, { terms, arrange: (p) => {
    p.glossaryGroundingHold = new Promise((done) => { release = done; });
    p.glossaryGrounding = (term, atMs) => ({ term, grounding: { ...DANGLING, at_ms: atMs } });
  } });
  await tapDefinedTerm(page, "deploy");
  assert.match(page.el("glossary-popover-grounding-state").textContent, /Checking its dependencies/,
    "the definition waited on the check, or the check said nothing while it ran");
  await pressWtf(page);
  assert.equal(page.el("glossary-popover-term").textContent, "runner", "fixture: the press didn't find the runner");
  release();
  await page.settle();
  assert.equal(page.el("glossary-popover-grounding").getAttribute("data-grounding"), "grounded",
    "the deploy's late verdict landed under the runner");

  // A press whose budget ran out says it wasn't checked. It used to travel as not_found, which
  // is a claim about history nobody searched.
  page.glossaryLookup = () => ({ state: "unattempted", term: "zzz", definition: null, source: null,
    cached: false, saved: false, reason: "the resolution's model budget ran out before this term", grounding: null });
  await pressWtf(page, "about the zzz");
  assert.match(page.el("glossary-popover-body").textContent, /wasn't checked just now/);
  assert.equal(page.el("glossary-popover-grounding").hidden, true, "a definition nobody found got a verdict");
  assert.equal(page.el("glossary-popover-ask").hidden, false);
});

/** `#3457`: two runs and a quiet day, as the authenticated route serves them. */
const UNDERSTANDING = {
  days: 7,
  torn_lines: 1,
  runs: [
    {
      day: "2026-12-29", period_start_ms: 1798477200000, period_end_ms: 1798563600000,
      outcome: "summarised", truncated: true, measurement: "reported", unknowns_source: "merge",
      extractor: "shown-glossary-terms-plus-reported-unknowns/v8", attribution: "summary gemini_api/model-b · chunks messages_api/model-a",
      shown_messages: 400, unknown_terms: 3, candidates: 9, terms_omitted: 2,
      terms: [
        { term: "wave three", occurrences: 4, unknown: true, origin: null,
          status: "dangling", reason: "no_definition", in_warmup: false },
        { term: "quiesce", occurrences: 1, unknown: true, origin: "reviewed",
          status: "reported_unknown_defined", reason: null, in_warmup: true },
        { term: "<img src=x onerror=boom>", occurrences: 1, unknown: true, origin: null,
          status: "capped", reason: null, in_warmup: null },
      ],
    },
    {
      day: "2026-12-28", period_start_ms: 1798390800000, period_end_ms: 1798477200000,
      outcome: "quiet_unproven", truncated: false, measurement: "not_applicable",
      unknowns_source: "", extractor: "shown-glossary-terms-plus-reported-unknowns/v8",
      attribution: "no model answered", shown_messages: 0, unknown_terms: 0, candidates: 0, terms: [], terms_omitted: 0,
    },
  ],
};

const understandingBox = (page) => page.el("glossary-panel-list").descendants()
  .find((node) => String(node.className).split(/\s+/).includes("glossary-understanding"));

for (const size of [PHONE, DESK]) {
  test(`\`#3457 understanding-metric-report\`: the glossary carries what Daily didn't understand, folded, with the terms as text (${size.name})`, async () => {
    const page = await glossaryPage(size, {
      arrange: (p) => { p.glossaryUnderstanding = UNDERSTANDING; },
    });
    await pressWtf(page);
    await openGlossary(page);
    assert.equal(page.glossaryUnderstandingReads.length, 1, "the panel didn't read the drill-down");
    assert.match(page.glossaryUnderstandingReads[0], /glossary\/understanding\?days=7$/);
    const box = understandingBox(page);
    assert.ok(box, "no drill-down stands in the glossary");
    assert.equal(box.tagName, "details");
    assert.ok(!box.open, "a week of runs pushed the glossary off the screen by default");
    const words = box.text();
    assert.match(words, /What Daily didn't understand/);
    assert.match(words, /2026-12-29 Summarised, truncated, unknowns reported \(merge\)/);
    assert.match(words, /400 shown messages, 9 candidates, 3 unknown terms kept/);
    assert.match(words, /summary gemini_api\/model-b · chunks messages_api\/model-a/,
      "the run named a configured model instead of who answered each role");
    assert.match(words, /wave three/);
    assert.match(words, /not grounded · no definition · 4 shown occurrences · missed the warm-up/);
    assert.match(words, /quiesce/);
    assert.match(words, /defined, but the model still reported it unknown · 1 shown occurrence · reached the warm-up/);
    assert.match(words, /2 more terms need attention/);
    assert.match(words, /2026-12-28 Quiet, unproven/);
    assert.match(words, /No model answered, so this run judged no terms/);
    assert.match(words, /1 record lines didn't parse/);
    assert.ok(!box.descendants().some((node) => node.tagName === "img"),
      "channel text became markup in the drill-down");
    assert.deepStrictEqual(shownTerms(page).filter((term) => ALPHABETICAL.includes(term)),
      ALPHABETICAL, "the drill-down moved the glossary under it");
    // A search is a search of the glossary.
    const search = page.el("glossary-panel-search");
    search.value = "runner";
    await search.dispatch("input", tap(search));
    await page.settle();
    assert.ok(!understandingBox(page), "the drill-down stood over a search");
  });
}

test("`#3457 understanding-metric-report`: no Daily run, an older server and a malformed run each say so, and none costs the glossary", async () => {
  const empty = await glossaryPage(DESK);
  await pressWtf(empty);
  await openGlossary(empty);
  assert.match(understandingBox(empty).text(), /No data: no Daily run ended in this window/);
  assert.deepStrictEqual(shownTerms(empty), ALPHABETICAL);

  const older = await glossaryPage(DESK, { arrange: (p) => { p.glossaryUnderstanding = null; } });
  await pressWtf(older);
  await openGlossary(older);
  assert.match(understandingBox(older).text(), /couldn't be read here\. The glossary below still stands/);
  assert.deepStrictEqual(shownTerms(older), ALPHABETICAL);

  const broken = await glossaryPage(DESK, {
    arrange: (p) => {
      p.glossaryUnderstanding = { days: 7, torn_lines: 0,
        runs: [{ ...UNDERSTANDING.runs[0], terms: [{ term: "x" }] }] };
    },
  });
  await pressWtf(broken);
  await openGlossary(broken);
  assert.match(understandingBox(broken).text(), /couldn't be read here/,
    "a half-read run drew as a week with fewer unknown words");
  assert.deepStrictEqual(shownTerms(broken), ALPHABETICAL);
});
