// farmd dashboard shell (#3105 farmd-tray-dashboard). Rust renders
// the page from the typed snapshot; this script only carries the
// token, refreshes, and says when what it's showing has stopped
// being current. There's still no rendering logic here to drift,
// but the staleness logic is the page's whole honesty story, so
// dashboard.test.cjs drives it against a dead server, a hung
// fetch, and a rejected token.
//
// The token arrives in the URL fragment, which browsers don't send,
// and leaves as an Authorization header. The script strips the
// fragment from the address bar and the current history entry as
// soon as it has read it, since a fragment the server never sees
// still lands in browser history otherwise. Farmd stores it
// nowhere, and the printed URL is the way back.
"use strict";

const POLL_MS = 5000;
const MAX_DELAY_MS = 60000;
// A fetch may queue behind the cache lock while another tab's slow
// fetch runs, and a slow fetch is --timeout-ms (at most ten
// seconds) plus the storage deadline, so this bound is generous on
// purpose. Generosity doesn't hide anything: the stale banner
// below runs on its own timer and appears while a fetch hangs,
// rather than waiting for the fetch to admit it.
const FETCH_TIMEOUT_MS = 40000;
// Past this, a live snapshot says how old it is. A healthy poll is
// five seconds, so fifteen means something is slow, hung, or
// backed off, and every one of those is worth saying out loud.
const STALE_AFTER_MS = 15000;
const TICK_MS = 1000;

const main = document.getElementById("main");
const stale = document.getElementById("stale");
const fragment = new URLSearchParams(location.hash.slice(1));
let token = fragment.get("token") || "";
const code = fragment.get("code");
async function handoff() {
  const r = await fetch("/api/handoff", {method: "POST",
    headers: {Authorization: "Bearer " + code}});
  if (r.ok) token = (await r.json()).token;
}
async function restoreSession() {
  try {
    const r = await fetch("/api/session", {method: "GET", cache: "no-store"});
    if (r.ok) {
      const data = await r.json();
      if (data && data.token) token = data.token;
    }
  } catch (_) {
    // Handled cleanly below when token stays empty.
  }
}
async function persistSessionCookie() {
  if (!token) return;
  try {
    await fetch("/api/session", {
      method: "POST",
      headers: {Authorization: "Bearer " + token},
      cache: "no-store",
    });
  } catch (_) {}
}
if (location.hash) {
  history.replaceState(null, "", location.pathname + location.search);
}

let delay = POLL_MS;
let pollTimer = null;
// The last snapshot farmd actually sent, by the instant the server
// generated it. The age comes from that stamp, not from when the
// fetch landed, because a cached snapshot can already be a minute
// old on arrival while the backend is busy.
let shown = null; // {generatedMs, source}
let problem = null; // {text, retrying}
let fetchingSince = null;
let waitingSaid = false;

function say(text) {
  const p = document.createElement("p");
  p.className = "banner";
  p.textContent = text;
  main.replaceChildren(p);
}

function ageWords(ms) {
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return seconds + (seconds === 1 ? " second" : " seconds");
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) {
    const rest = seconds % 60;
    return minutes + (minutes === 1 ? " minute" : " minutes") +
      (rest ? " " + rest + " seconds" : "");
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 48) {
    const rest = minutes % 60;
    return hours + (hours === 1 ? " hour" : " hours") +
      (rest ? " " + rest + " minutes" : "");
  }
  const days = Math.floor(hours / 24);
  return days + (days === 1 ? " day" : " days");
}

// The one place the banner's text is decided, called on every
// state change and once a second besides. The timer is what makes
// a hung fetch visible: without it, a fetch that never settles
// would never schedule anything and never say anything either.
function paintBanner() {
  if (!shown) {
    stale.hidden = true;
    stale.textContent = "";
    if (fetchingSince !== null && !waitingSaid &&
        Date.now() - fetchingSince >= 10000) {
      waitingSaid = true;
      say("farmd hasn't answered yet. The first snapshot can wait " +
          "behind another tab's fetch; this page gives up on a fetch " +
          "after 40 seconds and tries again.");
    }
    return;
  }
  const age = Math.max(0, Date.now() - shown.generatedMs);
  if (problem) {
    stale.hidden = false;
    stale.textContent = problem.text + " Showing the last snapshot " +
      "farmd sent, generated " + ageWords(age) + " ago; it isn't current." +
      (problem.retrying ? " Retrying automatically." : "");
    return;
  }
  // A fixture is old by design and its own banner says so, so
  // connected staleness is a live snapshot's story only. Losing
  // the server still gets the disconnected banner above.
  if (shown.source === "fixture" || age < STALE_AFTER_MS) {
    stale.hidden = true;
    stale.textContent = "";
    return;
  }
  stale.hidden = false;
  stale.textContent = "Stale — this snapshot is " + ageWords(age) +
    " old. " + (fetchingSince !== null
      ? "farmd hasn't answered the latest poll yet."
      : "The next poll is backed off or the backend is answering slowly.");
}

async function refresh() {
  if (!token) {
    say("Your dashboard session expired or wasn't opened from farmd. " +
        "Open it again from the farmd tray icon.");
    return;
  }
  fetchingSince = Date.now();
  const controller = new AbortController();
  const giveUp = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
  try {
    const r = await fetch("/api/dashboard.html", {
      headers: { Authorization: "Bearer " + token },
      cache: "no-store",
      signal: controller.signal,
    });
    if (r.status === 401) {
      // A fixed port and a restarted dashboard. On the default
      // port 0 the new process listens elsewhere, so that case
      // arrives as a network error below rather than here.
      const text = "Your dashboard session expired because farmd restarted. " +
        "Open the dashboard again from the farmd tray icon.";
      if (shown) problem = { text, retrying: false };
      else say(text);
      fetchingSince = null;
      paintBanner();
      return; // Polling a token farmd refuses can't start working.
    }
    if (!r.ok) throw new Error("farmd answered " + r.status);
    const html = await r.text();
    // Server-rendered and escaped in Rust; no field reaches this
    // string unescaped, and tests prove a canary worker id stays text.
    main.innerHTML = html;
    if (typeof main.querySelectorAll === "function") {
      for (const el of main.querySelectorAll("time.local-time[data-ms]")) {
        const ms = Number(el.dataset.ms);
        if (Number.isFinite(ms) && ms > 0) {
          el.textContent = new Date(ms).toLocaleTimeString([], {
            hour: "numeric",
            minute: "2-digit",
          });
        }
      }
    }
    const generated = /data-generated-ms="(\d+)"/.exec(html);
    const source = /data-source="([a-z]+)"/.exec(html);
    shown = {
      generatedMs: generated ? Number(generated[1]) : Date.now(),
      source: source ? source[1] : "live",
    };
    problem = null;
    waitingSaid = false;
    delay = POLL_MS;
  } catch (e) {
    // Keep the last snapshot on screen, since a dated page beats a
    // blank one — but dated has to mean labelled. A green dot with
    // a muted timestamp somebody must do arithmetic on is exactly
    // the failure this surface exists to prevent.
    const why = e && e.name === "AbortError"
      ? "farmd didn't answer within 40 seconds"
      : e && /^farmd answered \d+$/.test(e.message || "")
        ? e.message
        : "farmd isn't answering";
    if (shown) {
      problem = {
        text: "Disconnected — " + why +
          ". The dashboard process may have stopped, or restarted on " +
          "another port.",
        retrying: true,
      };
    } else {
      say("farmd isn't answering: " + why + ". Retrying automatically.");
    }
    delay = Math.min(delay * 2, MAX_DELAY_MS);
  } finally {
    clearTimeout(giveUp);
    if (fetchingSince !== null) fetchingSince = null;
  }
  paintBanner();
  // Scheduled after the fetch, never beside it, so polls can't overlap.
  if (pollTimer) clearTimeout(pollTimer);
  pollTimer = setTimeout(refresh, delay);
}

if (typeof main.addEventListener === "function") {
  main.addEventListener("click", async (ev) => {
    const target = ev.target && ev.target.closest ? ev.target.closest("button") : null;
    if (!target || !token) return;
    if (target.dataset.retry) {
      target.disabled = true;
      refresh();
      return;
    }
    if (target.dataset.mode) {
      target.disabled = true;
      const pause = target.dataset.pause ? Number(target.dataset.pause) : null;
      try {
        await fetch("/api/control", {
          method: "POST",
          headers: {
            Authorization: "Bearer " + token,
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ mode: target.dataset.mode, pause_minutes: pause }),
        });
        await refresh();
      } finally {
        target.disabled = false;
      }
      return;
    }
    if (target.dataset.logJob) {
      const jobId = target.dataset.logJob;
      const dlg = document.getElementById("log-dialog");
      const title = document.getElementById("log-title");
      const body = document.getElementById("log-body");
      if (title) title.textContent = "Log — " + jobId;
      if (body) body.textContent = "Loading log…";
      if (dlg && typeof dlg.showModal === "function") dlg.showModal();
      try {
        const r = await fetch("/api/job-log?job=" + encodeURIComponent(jobId), {
          headers: { Authorization: "Bearer " + token },
          cache: "no-store",
        });
        const data = await r.json();
        if (body) body.textContent = data.log || "(empty log)";
      } catch (e) {
        if (body) body.textContent = "Could not load log: " + String(e);
      }
    }
  });
}
const logClose = typeof document.getElementById === "function" ? document.getElementById("log-close") : null;
if (logClose && typeof logClose.addEventListener === "function") {
  logClose.addEventListener("click", () => {
    const dlg = document.getElementById("log-dialog");
    if (dlg && typeof dlg.close === "function") dlg.close();
  });
}

setInterval(paintBanner, TICK_MS);
// Handoff URL exchanges the one-time code for a token + HttpOnly SameSite=Strict
// session cookie; a direct #token URL registers the cookie for future reloads;
// a plain reload (no hash) restores the token from the HttpOnly cookie.
if (code) {
  handoff().then(refresh);
} else if (token) {
  refresh();
  persistSessionCookie();
} else {
  restoreSession().then(refresh);
}
