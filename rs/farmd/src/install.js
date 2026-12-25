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
const updateNotice = document.getElementById("update-notice");
const steps = document.getElementById("steps");
const plan = document.getElementById("plan");
const removedBox = document.getElementById("removed");
const outcome = document.getElementById("outcome");
const button = document.getElementById("apply");
const recheck = document.getElementById("recheck");
const undoBtn = document.getElementById("undo");
const startTray = document.getElementById("start-tray");
const closeBtn = document.getElementById("close-installer");
const setupForm = document.getElementById("setup-form");
const tokenFix = document.getElementById("token-fix");
const retryTokenInput = document.getElementById("f-retry-token");
const scopeSection = document.getElementById("scope-section");
const scopeUserRadio = document.getElementById("scope-user");
const scopeMachineRadio = document.getElementById("scope-machine");
const scopeMigrationNote = document.getElementById("scope-migration-note");
const elevationBanner = document.getElementById("elevation-banner");
const relaunchAdminBtn = document.getElementById("relaunch-admin-btn");
const connectionChoice = document.getElementById("connection-choice");
const reuseConnectionRadio = document.getElementById("connection-reuse");
const newConnectionRadio = document.getElementById("connection-new");
const connectionCodeFields = document.getElementById("connection-code-fields");
const connBox = document.getElementById("f-connection-code");
const pasteCodeBtn = document.getElementById("paste-code-btn");
let formSeeded = false;
let closed = false;
let lastState = null;
let selectedScope = "user";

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
function applyScopeDefaults(state, scope) {
  selectedScope = scope === "machine" ? "machine" : "user";
  if (scopeUserRadio) scopeUserRadio.checked = selectedScope === "user";
  if (scopeMachineRadio) scopeMachineRadio.checked = selectedScope === "machine";
  const src = selectedScope === "machine"
    ? (state.machine_defaults || state.defaults)
    : (state.user_defaults || state.defaults);
  if (src) {
    document.getElementById("f-prefix").value = src.prefix || "";
    document.getElementById("f-config-dir").value = src.config_dir || "";
    document.getElementById("f-units-dir").value = src.units_dir || "";
    document.getElementById("f-token-file").value = src.token_file || "";
  }
  updateScopeBanners(state);
  updateConnectionChoice(state, true);
  summary.textContent = summaryFor(state);
}
function existingConnection(state) {
  if (!state.machine_defaults || state.code_from_file) return null;
  if (selectedScope === "machine" && state.machine_defaults.server_key) return state.machine_defaults;
  return state.user_defaults?.server_key ? state.user_defaults : null;
}
function updateConnectionChoice(state, scopeChanged = false) {
  const existing = existingConnection(state);
  const reuse = !!existing && !newConnectionRadio.checked;
  const wasReusing = connBox.disabled;
  connectionChoice.hidden = !existing;
  connectionCodeFields.hidden = reuse;
  connBox.disabled = reuse;
  if (reuse && (!wasReusing || scopeChanged)) {
    // Clear the pasted code and undo its preview of the replacement server.
    connBox.value = "";
    document.getElementById("f-server").value = existing.server;
    document.getElementById("f-server-key").value = existing.server_key;
    inspectConnectionCode();
  } else if (wasReusing && !reuse && scopeChanged) {
    const defaults = selectedScope === "machine" ? state.machine_defaults : state.user_defaults;
    document.getElementById("f-server").value = defaults.server;
    document.getElementById("f-server-key").value = defaults.server_key;
  }
}
function updateScopeBanners(state) {
  if (!state) return;
  const isMachine = selectedScope === "machine";
  if (scopeMigrationNote) {
    if (isMachine && state.per_user_existing) {
      scopeMigrationNote.hidden = false;
      scopeMigrationNote.textContent = "Upgrading from your existing per-user install (farmd " + state.per_user_existing + ").";
    } else {
      scopeMigrationNote.hidden = true;
      scopeMigrationNote.textContent = "";
    }
  }
  const needsAdmin = isMachine && state.elevated === false;
  if (elevationBanner) elevationBanner.hidden = !needsAdmin;
  if (button && !button.hidden) {
    button.disabled = needsAdmin || !(state.phase === "planned" || state.phase === "setup");
  }
}
function seedForm(defaults, state) {
  if (!defaults || formSeeded) return;
  formSeeded = true;
  reuseConnectionRadio.checked = true;
  newConnectionRadio.checked = false;
  if (state && state.install_scope === "machine") {
    selectedScope = "machine";
  }
  if (scopeUserRadio) scopeUserRadio.checked = selectedScope === "user";
  if (scopeMachineRadio) scopeMachineRadio.checked = selectedScope === "machine";
  document.getElementById("f-server").value = defaults.server || "127.0.0.1:7411";
  document.getElementById("f-server-key").value = defaults.server_key || "";
  document.getElementById("f-token-file").value = defaults.token_file || "";
  document.getElementById("f-prefix").value = defaults.prefix || "";
  document.getElementById("f-config-dir").value = defaults.config_dir || "";
  document.getElementById("f-units-dir").value = defaults.units_dir || "";
  document.getElementById("f-autostart").checked = defaults.tray_autostart !== false;
  const sshTarget = document.getElementById("f-ssh-target");
  const sshRemote = document.getElementById("f-ssh-remote");
  const sshId = document.getElementById("f-ssh-identity");
  if (sshTarget) sshTarget.value = defaults.ssh_target || "";
  if (sshRemote) sshRemote.value = defaults.ssh_remote || "/run/farmd/farmd.sock";
  if (sshId) sshId.value = defaults.ssh_identity_file || "";
  const keyCard = document.getElementById("ssh-key-card");
  const keyBox = document.getElementById("ssh-pubkey-box");
  if (keyCard && keyBox && defaults.ssh_public_key) {
    keyBox.textContent = defaults.ssh_public_key;
    keyCard.hidden = false;
  }
}
function versionLabel(state) {
  const v = state.version ? "farmd " + state.version : "farmd";
  return v;
}
function headingFor(state) {
  const name = versionLabel(state);
  const repair = state.existing_version && state.existing_version === state.version;
  const upg = state.existing_version && state.version
    ? "farmd " + state.existing_version + " → " + state.version
    : name;
  switch (state.phase) {
    case "setup": return repair ? "Repair " + name : state.existing_version ? "Upgrade " + upg : "Install " + name;
    case "planned": return repair ? "Ready to repair " + name : state.existing_version ? "Ready to upgrade " + upg : "Ready to install " + name;
    case "running": return repair ? "Repairing " + name + "…" : state.existing_version ? "Upgrading " + upg + "…" : "Installing " + name + "…";
    case "done": return repair ? "Repaired " + name : state.existing_version ? "Upgraded " + upg : name + " is installed";
    case "installed-health-failed": return name + " is installed (not connected yet)";
    case "uninstall-confirm": return "Uninstall " + name;
    case "uninstalled": return name + " was removed";
    case "rolled-back": return name + " install canceled";
    case "recovery-owed": return name + " install needs repair";
    default: return "Install " + name;
  }
}
function summaryFor(state) {
  switch (state.phase) {
    case "setup":
      if (state.code_from_file) return "Connection code loaded from file. Click Install to continue. No files have been changed yet.";
      if (existingConnection(state)) return "Your farm connection was found. Choose how to connect and click Install.";
      if (!state.machine_defaults && state.existing_version) return "Your existing connection will be kept; paste a new code only to re-pair.";
      return "Paste your connection code below and click Install. No files have been changed yet.";
    case "planned":
      return !state.machine_defaults && state.existing_version && !state.code_from_file
        ? "Your existing connection will be kept; paste a new code only to re-pair."
        : "Review the files below, then click Install. No files have been changed yet.";
    case "running":
      return "Copying files and checking the connection to the farm…";
    case "done":
      return state.tray_launched
        ? "Installed, connected to the farm, and the system tray is running. Click Finish to close this installer."
        : "Installed and connected to the farm server. Click Launch tray now, or click Finish to close this installer.";
    case "installed-health-failed":
      return "Files were installed, but the connection check failed. Follow the hint below and click Try again, or click Undo install to remove everything that was installed.";
    case "uninstall-confirm":
      return "Click Uninstall farmd below to stop the tray and remove the installed files, config, and startup entry.";
    case "uninstalled":
      return "All installed farmd files, settings, and startup entries listed below were removed. Click Finish to close this installer.";
    case "recovery-owed":
      return "Installation stopped partway through and automatic cleanup failed. Run the installer again to repair the partial files.";
    case "rolled-back":
      return "Installation failed and all changes were undone. Fix the error below and try again.";
    default:
      return state.phase;
  }
}
function draw(state) {
  if (closed) return;
  lastState = state;
  const titleText = headingFor(state);
  heading.textContent = titleText;
  document.title = titleText;
  if (state.version) {
    versionBadge.hidden = false;
    versionBadge.textContent = "v" + state.version + (state.commit ? " (" + state.commit + ")" : "");
  } else {
    versionBadge.hidden = true;
  }
  const scopeEl = document.getElementById("scope");
  const hideScope = state.phase === "done" || state.phase === "uninstalled" || state.phase === "uninstall-confirm";
  scopeEl.hidden = hideScope;
  scopeEl.textContent = hideScope ? "" : (state.scope || "");
  if (state.defaults) {
    seedForm(state.defaults, state);
    setupForm.hidden = !(state.phase === "setup" || state.phase === "planned");
    if (scopeSection) {
      scopeSection.hidden = !state.machine_defaults;
    }
    updateScopeBanners(state);
    updateConnectionChoice(state);
    if (state.code_from_file && connBox && !connBox.value) {
      connBox.placeholder = "(loaded from --code-file — leave blank to use it, or paste a different code)";
      const st = document.getElementById("pairing-status");
      if (st) {
        st.textContent = "Connection code loaded from file — ready to connect to " + (state.defaults.server || "your farm") + ".";
      }
    }
  } else {
    setupForm.hidden = true;
  }
  summary.textContent = summaryFor(state);
  updateNotice.hidden = !state.update_notice;
  updateNotice.textContent = state.update_notice || "";
  if (state.health_hint) {
    healthHint.hidden = false;
    healthHint.textContent = state.health_hint;
  } else {
    healthHint.hidden = true;
    healthHint.textContent = "";
  }
  const showSteps = state.phase !== "uninstall-confirm" && state.phase !== "uninstalled";
  steps.hidden = !showSteps;
  steps.replaceChildren(...(showSteps ? state.steps : []).map(s => {
    const li = document.createElement("li");
    li.textContent = s.label + " — " + s.state + (s.detail ? " (" + s.detail + ")" : "");
    li.dataset.state = s.state;
    return li;
  }));
  const actions = state.report ? state.report.actions : [];
  plan.hidden = actions.length === 0 || !showSteps;
  plan.replaceChildren(...actions.map(a => {
    const p = document.createElement("p");
    p.textContent = a.action + " " + a.kind + ": " + a.path;
    return p;
  }));
  const removedList = Array.isArray(state.removed) ? state.removed : [];
  if (removedBox) {
    removedBox.hidden = removedList.length === 0;
    const h = document.createElement("h2");
    h.textContent = state.phase === "uninstall-confirm" ? "Files to remove" : "Removed files";
    const ul = document.createElement("ul");
    for (const p of removedList) {
      const li = document.createElement("li");
      li.textContent = p;
      ul.appendChild(li);
    }
    removedBox.replaceChildren(h, ul);
  }
  const isDone = state.phase === "done";
  const isFailed = state.phase === "installed-health-failed";
  const isUninstallConfirm = state.phase === "uninstall-confirm";
  const isUninstalled = state.phase === "uninstalled";
  const finished = isDone || isFailed || isUninstallConfirm || isUninstalled;
  button.hidden = finished;
  const needsAdmin = selectedScope === "machine" && state.elevated === false;
  button.disabled = needsAdmin || !(state.phase === "planned" || state.phase === "setup");
  button.textContent = state.existing_version && state.existing_version === state.version ? "Repair farmd" : state.existing_version ? "Upgrade farmd" : "Install farmd";
  if (tokenFix) tokenFix.hidden = !isFailed;
  recheck.hidden = !isFailed;
  recheck.disabled = false;
  recheck.textContent = "Try again";
  if (undoBtn) {
    undoBtn.hidden = !(isFailed || isUninstallConfirm);
    undoBtn.disabled = false;
    undoBtn.textContent = isUninstallConfirm ? "Uninstall farmd" : "Undo install";
  }
  startTray.hidden = !(isFailed || (isDone && !state.tray_launched));
  startTray.disabled = !!state.tray_launched;
  startTray.textContent = state.tray_launched ? "Tray is running" : "Launch tray now";
  if (closeBtn) {
    closeBtn.hidden = false;
    closeBtn.disabled = state.phase === "running";
    closeBtn.textContent = (isDone || isUninstalled) ? "Finish" : "Close installer";
  }
  const healthLine = friendlyHealth(state.health);
  outcome.textContent = healthLine || (state.tray_launched
    ? "Tray launched — look for the farmd tractor icon in your system tray."
    : (state.error || ""));
}
function friendlyHealth(h) {
  if (!h?.backend?.reachable) return "";
  const summary = h.tray?.summary?.replace(/^farmd:\s*/, "");
  return summary ? "Connected to the farm: " + summary + "." : "Connected to the farm.";
}
async function refresh() {
  const state = await call("/api/install.json");
  draw(state);
  return state;
}
function decodeConnectionCode(raw) {
  const s = (raw || "").trim();
  if (!s) return null;
  if (s.startsWith("farmd1_")) {
    let b64 = s.slice(7).replace(/\s+/g, "").replace(/-/g, "+").replace(/_/g, "/");
    while (b64.length % 4) b64 += "=";
    return JSON.parse(atob(b64));
  }
  if (s.startsWith("{")) return JSON.parse(s);
  return null;
}

function inspectConnectionCode() {
  const raw = (connBox?.value || "").trim();
  const st = document.getElementById("pairing-status");
  if (!raw) {
    if (st) st.textContent = "Paste the one-time connection code from your farm portal. farmd redeems it for a private long-lived credential and connects directly over HTTPS.";
    return;
  }
  try {
    const p = decodeConnectionCode(raw);
    if (p && p.server && p.server_key) {
      document.getElementById("f-server").value = String(p.server).trim();
      document.getElementById("f-server-key").value = String(p.server_key).trim().toLowerCase();
      const minsLeft = p.expires_ms ? Math.max(0, Math.round((p.expires_ms - Date.now()) / 60000)) : null;
      const exp = minsLeft === null ? "" : (minsLeft === 0 ? " (expired — generate a fresh code)" : " (expires in ~" + minsLeft + " min)");
      if (st) st.textContent = "Ready to connect to " + p.server + exp;
      return;
    }
    if (st) st.textContent = "Unrecognized connection code format; paste the full farmd1_... string from your farm portal.";
  } catch (_) {
    if (st) st.textContent = "Could not decode connection code; paste the full farmd1_... string from your farm portal.";
  }
}
for (const radio of [reuseConnectionRadio, newConnectionRadio]) {
  radio.addEventListener("change", () => {
    if (lastState && radio.checked) updateConnectionChoice(lastState);
  });
}
if (connBox) {
  connBox.addEventListener("input", inspectConnectionCode);
  connBox.addEventListener("change", inspectConnectionCode);
}
if (pasteCodeBtn && connBox) {
  pasteCodeBtn.addEventListener("click", async () => {
    try {
      const txt = await navigator.clipboard.readText();
      if (txt && !connBox.disabled) {
        connBox.value = txt.trim();
        inspectConnectionCode();
      }
    } catch (_) {
      connBox.focus();
    }
  });
}
const copyPubBtn = document.getElementById("copy-ssh-pubkey");
if (copyPubBtn) {
  copyPubBtn.addEventListener("click", async () => {
    const text = (document.getElementById("ssh-pubkey-box")?.textContent || "").trim();
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      copyPubBtn.textContent = "Copied";
      setTimeout(() => { copyPubBtn.textContent = "Copy key"; }, 1500);
    } catch (_) {}
  });
}

async function submitPlan() {
  outcome.textContent = "";
  const connCode = connBox.disabled ? "" : connBox.value.trim();
  const sshTarget = (document.getElementById("f-ssh-target")?.value || "").trim();
  const sshRemote = (document.getElementById("f-ssh-remote")?.value || "").trim();
  const sshIdentity = (document.getElementById("f-ssh-identity")?.value || "").trim();
  const sshKnownHosts = (document.getElementById("f-ssh-known-hosts")?.value || "").trim();
  const client = {
    server: document.getElementById("f-server").value.trim(),
    server_key: document.getElementById("f-server-key").value.trim().toLowerCase(),
    token_file: document.getElementById("f-token-file").value.trim(),
    backend_config: null,
    worker_config: null,
    install_scope: selectedScope,
  };
  if (!connCode && sshTarget && sshIdentity) {
    client.ssh_tunnel = {
      target: sshTarget,
      identity_file: sshIdentity,
      remote_forward: sshRemote || "/run/farmd/farmd.sock",
    };
  }
  const req = {
    schema: "farmd/install-request/v1",
    prefix: document.getElementById("f-prefix").value.trim(),
    config_dir: document.getElementById("f-config-dir").value.trim(),
    units_dir: document.getElementById("f-units-dir").value.trim(),
    tray_autostart: document.getElementById("f-autostart").checked,
    client,
  };
  const rawToken = (document.getElementById("f-token-value")?.value || "").trim();
  const payload = Object.assign({}, req);
  payload.install_scope = selectedScope;
  if (connCode) payload.connection_code = connCode;
  if (rawToken) payload.token = rawToken;
  if (sshKnownHosts) payload.ssh_known_hosts = sshKnownHosts;
  const state = await call("/api/plan", "POST", payload);
  draw(state);
  return state;
}

if (scopeUserRadio) {
  scopeUserRadio.addEventListener("change", () => {
    if (scopeUserRadio.checked && lastState) applyScopeDefaults(lastState, "user");
  });
}
if (scopeMachineRadio) {
  scopeMachineRadio.addEventListener("change", () => {
    if (scopeMachineRadio.checked && lastState) applyScopeDefaults(lastState, "machine");
  });
}
if (relaunchAdminBtn) {
  relaunchAdminBtn.addEventListener("click", async () => {
    relaunchAdminBtn.disabled = true;
    outcome.textContent = "Opening Administrator prompt…";
    try {
      await call("/api/relaunch-elevated", "POST");
      heading.textContent = "Continuing as Administrator";
      summary.textContent = "An elevated installer window has been opened. You can close this tab once it appears.";
      outcome.textContent = "";
    } catch (e) {
      relaunchAdminBtn.disabled = false;
      outcome.textContent = "Could not restart as Administrator: " + e.message;
    }
  });
}

setupForm.addEventListener("submit", async (ev) => {
  ev.preventDefault();
  try {
    await submitPlan();
  } catch (e) {
    outcome.textContent = "Could not build install plan: " + e.message;
  }
});
button.addEventListener("click", async () => {
  button.disabled = true;
  try {
    if (lastState?.phase === "setup" || (!setupForm.hidden && lastState?.machine_defaults)) {
      const planned = await submitPlan();
      if (planned.phase !== "planned") {
        button.disabled = false;
        return;
      }
      button.disabled = true;
    }
    await call("/api/apply", "POST");
  } catch (e) {
    button.disabled = false;
    outcome.textContent = "Could not start install: " + e.message;
    return;
  }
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
  const retryVal = retryTokenInput ? retryTokenInput.value.trim() : "";
  const body = !retryVal
    ? undefined
    : retryVal.startsWith("farmd1_") || retryVal.startsWith("{")
      ? { connection_code: retryVal }
      : { token: retryVal };
  try {
    const state = await call("/api/recheck", "POST", body);
    if (retryTokenInput) retryTokenInput.value = "";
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
if (undoBtn) {
  undoBtn.addEventListener("click", async () => {
    undoBtn.disabled = true;
    outcome.textContent = "Removing installed files…";
    try {
      const state = await call("/api/undo", "POST");
      draw(state);
    } catch (e) {
      undoBtn.disabled = false;
      outcome.textContent = "Could not undo install: " + e.message;
    }
  });
}
if (closeBtn) {
  closeBtn.addEventListener("click", async () => {
    closeBtn.disabled = true;
    closed = true;
    try {
      await call("/api/close", "POST");
    } catch (_) {}
    heading.textContent = "Installer closed";
    document.title = "Installer closed";
    summary.textContent = "The farmd installer has stopped. You can safely close this browser tab.";
    setupForm.hidden = true;
    if (tokenFix) tokenFix.hidden = true;
    healthHint.hidden = true;
    updateNotice.hidden = true;
    steps.hidden = true;
    plan.hidden = true;
    button.hidden = true;
    recheck.hidden = true;
    if (undoBtn) undoBtn.hidden = true;
    startTray.hidden = true;
    closeBtn.hidden = true;
    outcome.textContent = "";
  });
}
(async () => {
  const code = fragment.get("code");
  if (code) {
    token = code;
    token = (await call("/api/handoff", "POST")).token;
  }
  await refresh();
})().catch(e => { outcome.textContent = e.message; });
