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

async function call(path, method) {
  const r = await fetch(path, {method: method || "GET",
    headers: {"Authorization": "Bearer " + token}});
  if (!r.ok) throw new Error(path + " answered " + r.status);
  return r.json();
}
function draw(state) {
  // The binary says what it's installing, since only it knows which
  // platform it was built for. Drawing the line here from a guess
  // about the browser would be wrong on a forwarded page.
  document.getElementById("scope").textContent = state.scope || "";
  document.getElementById("summary").textContent =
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
  outcome.textContent = state.health ?
    "Farm health: " + state.health.tray.summary : (state.error || "");
}
async function refresh() {
  const state = await call("/api/install.json");
  draw(state);
  return state;
}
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
(async () => {
  const code = fragment.get("code");
  if (code) {
    token = code;
    token = (await call("/api/handoff", "POST")).token;
  }
  await refresh();
})().catch(e => { outcome.textContent = e.message; });
