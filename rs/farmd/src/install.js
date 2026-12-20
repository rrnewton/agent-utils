"use strict";
// The installer UI renders state from the local farmd backend.
// A one-time code in the URL fragment exchanges for a bearer token.
const fragment = new URLSearchParams(location.hash.slice(1));
history.replaceState(null, "", location.pathname);
let token = fragment.get("token") || "";
const heading = document.getElementById("heading");
const versionBadge = document.getElementById("version-badge");
const summary = document.getElementById("summary");
const healthHint = document.getElementById("health-hint");
const steps = document.getElementById("steps");
const plan = document.getElementById("plan");
const outcome = document.getElementById("outcome");
const button = document.getElementById("apply");
const recheck = document.getElementById("recheck");
const startTray = document.getElementById("start-tray");
const setupForm = document.getElementById("setup-form");
let formSeeded = false;

async function call(path, method, payload) {
  const headers = {"Authorization": "Bearer " + token};
  const opts = {method: method || "GET", headers};
  if (payload !== undefined) {
    headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(payload);
  }
  const r = await fetch(path, opts);
  if (!r.ok) throw new Error(path + " answered " + r.status);
  return r.json();
}
function seedForm(defaults) {
  if (!defaults || formSeeded) return;
  formSeeded = true;
  document.getElementById("f-server").value = defaults.server || "127.0.0.1:7411";
  document.getElementById("f-server-key").value = defaults.server_key || "";
  document.getElementById("f-token-file").value = defaults.token_file || "";
  document.getElementById("f-prefix").value = defaults.prefix || "";
  document.getElementById("f-config-dir").value = defaults.config_dir || "";
  document.getElementById("f-units-dir").value = defaults.units_dir || "";
  document.getElementById("f-autostart").checked = defaults.tray_autostart !== false;
}
function versionLabel(state) {
  const v = state.version ? "farmd " + state.version : "farmd";
  return v;
}
function headingFor(state) {
  const name = versionLabel(state);
  switch (state.phase) {
    case "setup": return "Install " + name;
    case "planned": return "Ready to install " + name;
    case "running": return "Installing " + name + "…";
    case "done": return name + " is installed";
    case "installed-health-failed": return name + " is installed (not connected yet)";
    case "rolled-back": return name + " install canceled";
    case "recovery-owed": return name + " install needs repair";
    default: return "Install " + name;
  }
}
function summaryFor(state) {
  switch (state.phase) {
    case "setup":
      return "Enter your server details below and click Preview plan. No files have been changed yet.";
    case "planned":
      return "Review the files below, then click Install. No files have been changed yet.";
    case "running":
      return "Copying files and testing the connection to your farm server…";
    case "done":
      return "Installed and connected to the farm server. Click Launch tray now to show the tray icon.";
    case "installed-health-failed":
      return "Installed, but could not reach the farm server yet. Follow the step below to connect, or click Launch tray now.";
    case "recovery-owed":
      return "Installation stopped partway through and automatic cleanup failed. Run the installer again to repair the partial files.";
    case "rolled-back":
      return "Installation failed and all changes were undone. Fix the error below and try again.";
    default:
      return state.phase;
  }
}
function draw(state) {
  const titleText = headingFor(state);
  heading.textContent = titleText;
  document.title = titleText;
  if (state.version) {
    versionBadge.hidden = false;
    versionBadge.textContent = "v" + state.version + (state.commit ? " (" + state.commit + ")" : "");
  } else {
    versionBadge.hidden = true;
  }
  document.getElementById("scope").textContent = state.scope || "";
  if (state.defaults) {
    seedForm(state.defaults);
    setupForm.hidden = !(state.phase === "setup" || state.phase === "planned");
  } else {
    setupForm.hidden = true;
  }
  summary.textContent = summaryFor(state);
  if (state.health_hint) {
    healthHint.hidden = false;
    healthHint.textContent = state.health_hint;
  } else {
    healthHint.hidden = true;
    healthHint.textContent = "";
  }
  steps.replaceChildren(...state.steps.map(s => {
    const li = document.createElement("li");
    li.textContent = s.label + " — " + s.state + (s.detail ? " (" + s.detail + ")" : "");
    li.dataset.state = s.state;
    return li;
  }));
  const actions = state.report ? state.report.actions : [];
  plan.hidden = actions.length === 0;
  plan.replaceChildren(...actions.map(a => {
    const p = document.createElement("p");
    p.textContent = a.action + " " + a.kind + ": " + a.path;
    return p;
  }));
  const finished = (state.phase === "done" || state.phase === "installed-health-failed");
  button.hidden = finished;
  button.disabled = state.phase !== "planned";
  recheck.hidden = state.phase !== "installed-health-failed";
  recheck.disabled = false;
  startTray.hidden = !finished;
  startTray.disabled = !!state.tray_launched;
  startTray.textContent = state.tray_launched ? "Tray is running" : "Launch tray now";
  outcome.textContent = state.tray_launched ?
    "Tray launched — look for the farmd icon in your system tray." :
    state.health && state.health.backend && state.health.backend.reachable ?
      "Farm status: " + state.health.tray.summary : (state.error || "");
}
async function refresh() {
  const state = await call("/api/install.json");
  draw(state);
  return state;
}
setupForm.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  outcome.textContent = "";
  const req = {
    schema: "farmd/install-request/v1",
    prefix: document.getElementById("f-prefix").value.trim(),
    config_dir: document.getElementById("f-config-dir").value.trim(),
    units_dir: document.getElementById("f-units-dir").value.trim(),
    tray_autostart: document.getElementById("f-autostart").checked,
    client: {
      server: document.getElementById("f-server").value.trim(),
      server_key: document.getElementById("f-server-key").value.trim().toLowerCase(),
      token_file: document.getElementById("f-token-file").value.trim(),
      backend_config: null,
      worker_config: null,
    },
  };
  try {
    const state = await call("/api/plan", "POST", req);
    draw(state);
  } catch (e) {
    outcome.textContent = "Could not build install plan: " + e.message;
  }
});
button.addEventListener("click", async () => {
  button.disabled = true;
  await call("/api/apply", "POST");
  const timer = setInterval(async () => {
    try {
      const state = await refresh();
      if (state.phase !== "running") clearInterval(timer);
    } catch (e) { outcome.textContent = "Lost connection to installer: " + e.message; clearInterval(timer); }
  }, 250);
});
recheck.addEventListener("click", async () => {
  recheck.disabled = true;
  outcome.textContent = "Checking connection…";
  try {
    const state = await call("/api/recheck", "POST");
    draw(state);
  } catch (e) {
    recheck.disabled = false;
    outcome.textContent = "Could not check connection: " + e.message;
  }
});
startTray.addEventListener("click", async () => {
  startTray.disabled = true;
  try {
    const state = await call("/api/start-tray", "POST");
    draw(state);
  } catch (e) {
    startTray.disabled = false;
    outcome.textContent = "Could not start tray: " + e.message;
  }
});
(async () => {
  const code = fragment.get("code");
  if (code) {
    token = code;
    token = (await call("/api/handoff", "POST")).token;
  }
  await refresh();
})().catch(e => { outcome.textContent = e.message; });
