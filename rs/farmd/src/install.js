"use strict";
// The walkthrough draws only what the typed verbs answer. A code in
// the fragment exchanges once for the bearer token, so the token
// itself never sat in another program's argv.
const fragment = new URLSearchParams(location.hash.slice(1));
history.replaceState(null, "", location.pathname);
let token = fragment.get("token") || "";
const steps = document.getElementById("steps");
const outcome = document.getElementById("outcome");
const button = document.getElementById("apply");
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
function draw(state) {
  // The binary says what it's installing, since only it knows which
  // platform it was built for. Drawing the line here from a guess
  // about the browser would be wrong on a forwarded page.
  document.getElementById("scope").textContent = state.scope || "";
  if (state.defaults) {
    seedForm(state.defaults);
    setupForm.hidden = !(state.phase === "setup" || state.phase === "planned");
  } else {
    setupForm.hidden = true;
  }
  document.getElementById("summary").textContent =
    state.phase === "setup" ? "Fill in your farm details and click Preview plan. Nothing has changed yet." :
    state.phase === "planned" ? "Here's what will change. Nothing has yet." :
    state.phase === "running" ? "Installing…" :
    state.phase === "done" ? "Installed, and the farm answered." :
    state.phase === "installed-health-failed" ? "Installed, but the farm didn't answer. The files stand; check the server and token." :
    state.phase === "recovery-owed" ? "That didn't finish and rollback didn't either. The journal stands, and the next install recovers first." :
    state.phase === "rolled-back" ? "That didn't finish, so the previous install stands unchanged." :
    state.phase;
  steps.replaceChildren(...state.steps.map(s => {
    const li = document.createElement("li");
    li.textContent = s.label + " — " + s.state + (s.detail ? " (" + s.detail + ")" : "");
    li.dataset.state = s.state;
    return li;
  }));
  const plan = document.getElementById("plan");
  plan.replaceChildren(...(state.report ? state.report.actions.map(a => {
    const p = document.createElement("p");
    p.textContent = a.action + " " + a.kind + ": " + a.path;
    return p;
  }) : []));
  button.disabled = state.phase !== "planned";
  const canLaunch = (state.phase === "done" || state.phase === "installed-health-failed");
  startTray.hidden = !canLaunch;
  startTray.disabled = !!state.tray_launched;
  startTray.textContent = state.tray_launched ? "Tray launched" : "Launch tray now";
  outcome.textContent = state.tray_launched ?
    "Tray launched — look for the farmd icon in your notification area." :
    state.health ? "Farm health: " + state.health.tray.summary : (state.error || "");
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
    outcome.textContent = "Could not build plan: " + e.message;
  }
});
button.addEventListener("click", async () => {
  button.disabled = true;
  await call("/api/apply", "POST");
  const timer = setInterval(async () => {
    try {
      const state = await refresh();
      if (state.phase !== "running") clearInterval(timer);
    } catch (e) { outcome.textContent = "Lost the installer: " + e.message; clearInterval(timer); }
  }, 250);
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
