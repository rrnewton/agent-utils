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
  const indicator = main.querySelector?.("[data-connection-state]");
  if (indicator) {
    const snapshotState = indicator.dataset.connectionState;
    let state = snapshotState;
    if (problem) state = "disconnected";
    else if (snapshotState === "connected" && shown.source === "live" &&
             age >= STALE_AFTER_MS) state = "reconnecting";
    indicator.dataset.displayState = state;
    indicator.textContent = {
      connected: "Connected · Healthy",
      reconnecting: "Reconnecting",
      disconnected: "Disconnected",
    }[state];
  }
  const lastPoll = main.querySelector?.("[data-server-poll-ms]");
  if (lastPoll && shown.source === "live") {
    const elapsed = Math.max(0, Date.now() - Number(lastPoll.dataset.serverPollMs));
    lastPoll.textContent = ageWords(elapsed) + " ago";
  }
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

// How the jobs table is shown. It lives here because each refresh replaces
// the table, and the filters above it, with the server's own order.
const jobsView = { sort: "", descending: true, filters: {} };

function sortedJobs(rows, view) {
  if (!view.sort) return rows;
  const value = (row) => {
    const raw = row.dataset[view.sort] || "";
    if (view.sort === "state" || view.sort === "category") return raw;
    return raw === "" ? null : Number(raw);
  };
  // Rows without a value go last either way round.
  return rows.map((row) => ({ row, v: value(row) })).sort((a, b) => {
    if (a.v === null || b.v === null) return (a.v === null) - (b.v === null);
    const order = a.v < b.v ? -1 : a.v > b.v ? 1 : 0;
    return view.descending ? -order : order;
  }).map((x) => x.row);
}

function jobMatches(row, filters) {
  return Object.entries(filters).every(([name, want]) =>
    !want || row.dataset[name] === want);
}

function paintJobs() {
  if (typeof main.querySelectorAll !== "function") return;
  const rows = [...main.querySelectorAll("tr[data-job]")];
  if (!rows.length) return;
  let shownRows = 0;
  for (const row of rows) {
    row.hidden = !jobMatches(row, jobsView.filters);
    if (!row.hidden) shownRows += 1;
  }
  const body = rows[0].parentNode;
  for (const row of sortedJobs(rows, jobsView)) body.appendChild(row);
  for (const control of main.querySelectorAll("[data-job-filter]")) {
    const want = jobsView.filters[control.dataset.jobFilter] || "";
    if (control.type === "checkbox") {
      control.checked = want === "1";
      continue;
    }
    // Keep a chosen value visible after its last job has gone.
    if (want && ![...control.options].some((o) => o.value === want)) {
      const option = document.createElement("option");
      option.value = want;
      option.textContent = want;
      control.appendChild(option);
    }
    control.value = want;
  }
  for (const button of main.querySelectorAll("[data-sort]")) {
    const on = button.dataset.sort === jobsView.sort;
    const head = button.closest("th");
    if (head) {
      if (on) head.setAttribute("aria-sort", jobsView.descending ? "descending" : "ascending");
      else head.removeAttribute("aria-sort");
    }
  }
  const count = document.getElementById("jobs-shown");
  if (count) count.textContent = "Showing " + shownRows + " of " + rows.length;
}

// Replacing the page closes an open drop-down and drops keyboard focus, so
// a poll leaves the page alone for a while after somebody opens a filter,
// and puts focus back on the control that had it.
const FILTER_HOLD_MS = 20000;
let filterOpenedMs = 0;
function filterInUse() {
  const el = document.activeElement;
  return !!(el && el.tagName === "SELECT" && el.dataset.jobFilter) &&
    Date.now() - filterOpenedMs < FILTER_HOLD_MS;
}
function focusedControl() {
  const el = document.activeElement;
  if (!el || !el.dataset) return null;
  if (el.dataset.sort) return '[data-sort="' + el.dataset.sort + '"]';
  if (el.dataset.jobFilter) return '[data-job-filter="' + el.dataset.jobFilter + '"]';
  return null;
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
    if (!filterInUse()) {
      const focused = focusedControl();
      main.innerHTML = html;
      paintJobs();
      const again = focused && main.querySelector(focused);
      if (again) again.focus({ preventScroll: true });
    }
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
        const response = await fetch("/api/control", {
          method: "POST",
          headers: {
            Authorization: "Bearer " + token,
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ mode: target.dataset.mode, pause_minutes: pause, full_now: target.dataset.modeNow === "1" }),
        });
        await refresh();
        if (!response.ok && target.dataset.modeNow) {
          const feedback = document.getElementById("control-status");
          if (feedback) {
            feedback.textContent = "Full now requires an active, unpaused desktop session.";
            feedback.hidden = false;
          }
        }
      } finally {
        target.disabled = false;
      }
      return;
    }
    if (target.dataset.sort) {
      const key = target.dataset.sort;
      jobsView.descending = jobsView.sort === key ? !jobsView.descending : true;
      jobsView.sort = key;
      paintJobs();
      return;
    }
    if (target.dataset.openSettings) {
      openSettingsDialog();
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
if (typeof main.addEventListener === "function") {
  main.addEventListener("focusin", () => { filterOpenedMs = Date.now(); });
  main.addEventListener("change", (ev) => {
    const control = ev.target;
    const name = control && control.dataset ? control.dataset.jobFilter : "";
    if (!name) return;
    jobsView.filters[name] = control.type === "checkbox"
      ? (control.checked ? "1" : "") : control.value;
    filterOpenedMs = 0;
    paintJobs();
  });
}
const logClose = typeof document.getElementById === "function" ? document.getElementById("log-close") : null;
if (logClose && typeof logClose.addEventListener === "function") {
  logClose.addEventListener("click", () => {
    const dlg = document.getElementById("log-dialog");
    if (dlg && typeof dlg.close === "function") dlg.close();
  });
}

let lastHostBudget = { cpus: 16, memory_gb: 72 };

function updateReserveReadout() {
  const byId = (id) => typeof document.getElementById === "function" ? document.getElementById(id) : null;
  const hostCpus = lastHostBudget.cpus;
  const hostMem = lastHostBudget.memory_gb;
  const fmt = (c, m) => Math.max(0, hostCpus - c) + " CPUs / " + Math.max(0, hostMem - m) + " GB";
  const rf = byId("res-full");
  const rl = byId("res-light");
  const rp = byId("res-paused");
  if (rf) rf.textContent = fmt(Number(byId("set-full-cpus").value || 0), Number(byId("set-full-mem").value || 0));
  if (rl) rl.textContent = fmt(Number(byId("set-light-cpus").value || 0), Number(byId("set-light-mem").value || 0));
  if (rp) rp.textContent = hostCpus + " CPUs / " + hostMem + " GB (all)";
}

function showSettingsStatus(msg, isErr) {
  const box = typeof document.getElementById === "function" ? document.getElementById("settings-status") : null;
  if (!box) return;
  box.textContent = msg;
  box.className = isErr ? "settings-status err" : "settings-status";
  box.hidden = false;
}

function paintWslPriority(priority) {
  const note = document.getElementById("wsl-priority");
  if (!note) return;
  note.hidden = !priority;
  if (priority) {
    const current = priority.current ? "Live: " + priority.current :
      priority.error ? "Live priority unavailable" : "WSL VM is stopped";
    const detail = priority.error ? " · " + priority.error : "";
    note.textContent = "WSL VM priority: Below normal (Light) / Normal (Full) · " + current + detail;
  }
}

async function openSettingsDialog() {
  const byId = (id) => typeof document.getElementById === "function" ? document.getElementById(id) : null;
  const dlg = byId("settings-dialog");
  const statusBox = byId("settings-status");
  if (statusBox) statusBox.hidden = true;
  if (dlg && typeof dlg.showModal === "function") dlg.showModal();
  try {
    const r = await fetch("/api/settings", {
      headers: { Authorization: "Bearer " + token },
      cache: "no-store",
    });
    if (!r.ok) throw new Error("settings returned " + r.status);
    const data = await r.json();
    const wsl = data.wsl || {};
    const live = data.live_wsl || {};
    const pol = data.policy || {};
    const slice = data.farm_slice || {};
    const reserve = data.dev_agent_reserve;
    lastHostBudget = { cpus: reserve.host_cpus, memory_gb: reserve.host_memory_gb };
    const reserveHeading = byId("reserve-heading");
    if (reserveHeading) reserveHeading.textContent = "Dev-agent reserve (" + reserve.basis + ")";
    const wslSum = byId("wsl-summary");
    if (wslSum) {
      const cfgText = (wsl.processors ? wsl.processors + " CPUs" : "default CPUs") + " / " +
        (wsl.memory_gb ? wsl.memory_gb + " GB" : "default RAM");
      const liveText = live.cpus ? (" · Live WSL now: " + live.cpus + " CPUs" + (live.memory_gb ? " / " + live.memory_gb + " GB" : "")) : "";
      const note = (wsl.processors && live.cpus && wsl.processors !== live.cpus)
        ? " (takes effect at next WSL restart)"
        : "";
      wslSum.textContent = ".wslconfig: " + cfgText + liveText + note;
    }
    paintWslPriority(data.wsl_vm_priority);
    if (byId("set-wsl-cpus")) byId("set-wsl-cpus").value = wsl.processors || live.cpus || 14;
    if (byId("set-wsl-mem")) byId("set-wsl-mem").value = wsl.memory_gb || live.memory_gb || 72;
    const sliceSum = byId("slice-summary");
    if (sliceSum) {
      sliceSum.textContent = slice.available
        ? "Live farm.slice: CPUQuota " + (slice.cpu_quota_cpus || "unlimited") +
          " · MemoryMax " + (slice.memory_max_gb || "unlimited")
        : "Edits publish to the worker via presence.json and apply live to farm.slice.";
    }
    if (byId("set-when-away")) byId("set-when-away").value = pol.when_away || "full";
    if (byId("set-when-present")) byId("set-when-present").value = pol.when_present || "light";
    if (byId("set-bound-background")) {
      byId("set-bound-background").checked = !!pol.bound_background_by_foreground;
    }
    if (byId("set-away-mins")) byId("set-away-mins").value = pol.away_after_mins ?? 10;
    if (byId("set-grace-secs")) byId("set-grace-secs").value = pol.downshift_grace_secs ?? 60;
    if (pol.full) {
      byId("set-full-cpus").value = pol.full.cpus;
      byId("set-full-mem").value = pol.full.memory_gb;
      byId("set-full-gpu-mem").value = pol.full.gpu_memory_gb;
      byId("set-full-gpu-pct").value = pol.full.gpu_compute_percent;
    }
    if (pol.light) {
      byId("set-light-cpus").value = pol.light.cpus;
      byId("set-light-mem").value = pol.light.memory_gb;
      byId("set-light-gpu-mem").value = pol.light.gpu_memory_gb;
      byId("set-light-gpu-pct").value = pol.light.gpu_compute_percent;
    }
    updateReserveReadout();
  } catch (e) {
    showSettingsStatus("Could not load settings: " + String(e), true);
  }
}

const settingsClose = typeof document.getElementById === "function" ? document.getElementById("settings-close") : null;
if (settingsClose && typeof settingsClose.addEventListener === "function") {
  settingsClose.addEventListener("click", () => {
    const dlg = document.getElementById("settings-dialog");
    if (dlg && typeof dlg.close === "function") dlg.close();
  });
}
const settingsDlg = typeof document.getElementById === "function" ? document.getElementById("settings-dialog") : null;
if (settingsDlg && typeof settingsDlg.addEventListener === "function") {
  settingsDlg.addEventListener("input", updateReserveReadout);
  setInterval(async () => {
    const priority = document.getElementById("wsl-priority");
    if (!settingsDlg.open || !priority || priority.hidden) return;
    const controller = new AbortController();
    const giveUp = setTimeout(() => controller.abort(), POLL_MS - 500);
    try {
      const r = await fetch("/api/wsl-priority", {
        headers: { Authorization: "Bearer " + token },
        cache: "no-store",
        signal: controller.signal,
      });
      const status = r.ok ? await r.json() : null;
      paintWslPriority(status || { error: "Machine service unavailable" });
    } catch (_) {
      paintWslPriority({ error: "Machine service unavailable" });
    } finally {
      clearTimeout(giveUp);
    }
  }, POLL_MS);
}
const saveWslBtn = typeof document.getElementById === "function" ? document.getElementById("save-wsl-btn") : null;
if (saveWslBtn && typeof saveWslBtn.addEventListener === "function") {
  saveWslBtn.addEventListener("click", async () => {
    const processors = Number(document.getElementById("set-wsl-cpus").value);
    const memory_gb = Number(document.getElementById("set-wsl-mem").value);
    saveWslBtn.disabled = true;
    try {
      const r = await fetch("/api/settings", {
        method: "POST",
        headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
        body: JSON.stringify({ wsl: { processors, memory_gb } }),
      });
      const data = await r.json();
      if (!r.ok) showSettingsStatus(data.error || "Failed to save .wslconfig", true);
      else showSettingsStatus("Saved .wslconfig (" + processors + " CPUs / " + memory_gb + " GB). Takes effect at next WSL restart.", false);
    } catch (e) {
      showSettingsStatus("Could not save .wslconfig: " + String(e), true);
    } finally {
      saveWslBtn.disabled = false;
    }
  });
}
const savePolBtn = typeof document.getElementById === "function" ? document.getElementById("save-policy-btn") : null;
if (savePolBtn && typeof savePolBtn.addEventListener === "function") {
  savePolBtn.addEventListener("click", async () => {
    const byId = (id) => document.getElementById(id);
    const policy = {
      when_away: byId("set-when-away").value,
      when_present: byId("set-when-present").value,
      bound_background_by_foreground: byId("set-bound-background").checked,
      away_after_mins: Number(byId("set-away-mins").value),
      downshift_grace_secs: Number(byId("set-grace-secs").value),
      full: {
        cpus: Number(byId("set-full-cpus").value),
        memory_gb: Number(byId("set-full-mem").value),
        gpu_memory_gb: Number(byId("set-full-gpu-mem").value),
        gpu_compute_percent: Number(byId("set-full-gpu-pct").value),
      },
      light: {
        cpus: Number(byId("set-light-cpus").value),
        memory_gb: Number(byId("set-light-mem").value),
        gpu_memory_gb: Number(byId("set-light-gpu-mem").value),
        gpu_compute_percent: Number(byId("set-light-gpu-pct").value),
      },
    };
    savePolBtn.disabled = true;
    try {
      const r = await fetch("/api/settings", {
        method: "POST",
        headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
        body: JSON.stringify({ policy }),
      });
      const data = await r.json();
      if (!r.ok) {
        showSettingsStatus(data.error || "Failed to apply policy", true);
      } else {
        const share = { full: "Full", light: "Light", none: "no foreground jobs" };
        showSettingsStatus("Applied: " + share[policy.when_away] + " when away, " + share[policy.when_present] + " when present (Full " + policy.full.cpus + " CPUs/" + policy.full.memory_gb + " GB; Light " + policy.light.cpus + " CPUs/" + policy.light.memory_gb + " GB).", false);
        await refresh();
      }
    } catch (e) {
      showSettingsStatus("Could not apply policy: " + String(e), true);
    } finally {
      savePolBtn.disabled = false;
    }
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
