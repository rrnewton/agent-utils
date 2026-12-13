// Settings' short readouts (`#624 voice-page-modularity`), moved from the legacy script.
// These draw facts owned by the page or its feature owners; the Slack-link control keeps its
// device setting through core/settings. Construction draws nothing and reads no lazy dependency.

import { DEVICE_SETTINGS } from "../../core/settings/index.ts";
import type { DeviceSettings } from "../../core/settings/index.ts";
import { setTextIfChanged } from "../dom/index.ts";

export interface SettingsReadoutsDependencies {
  lookup(id: string): HTMLElement;
  deploymentHost(): string;
  pageOutOfDate(): boolean;
  readonly pageBuild: string;
  readonly serverPageBuild: string;
  readonly voice: { readonly name: string; readonly settings_url: string | null; readonly instance_id: string | null };
  renderFolds(): void;
  deviceSettings(): DeviceSettings;
}

export interface SettingsReadouts {
  serverHost(): void;
  serverVersion(version: unknown, about?: unknown): void;
  pageBuild(): void;
  agentLink(): void;
  speechPrep(enabled: unknown): void;
  slackOpenChanged(): void;
}

export const ABOUT_UPTIME_TICK_MS = 30000;
/** `#3212`: 45s, 12m, 3h 12m, 6d 3h. */
export function formatUptime(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds));
  if (whole < 60) return `${whole}s`;
  if (whole < 3600) return `${Math.floor(whole / 60)}m`;
  if (whole < 86400) return `${Math.floor(whole / 3600)}h ${Math.floor((whole % 3600) / 60)}m`;
  return `${Math.floor(whole / 86400)}d ${Math.floor((whole % 86400) / 3600)}h`;
}

/** Made where the header first draws; later feature values are read only by their own readouts. */
export function mountSettingsReadouts(deps: SettingsReadoutsDependencies): SettingsReadouts {
  /**
   * `#372 settings-header-layout`. The host on one line, whole in its tooltip, and in two parts: the name,
   * cut with an ellipsis where the line is too short for it, and the port, never cut, since the port is
   * what tells two instances on one host apart (`#342 settings-server-hostname`) and a phone has no
   * tooltip to show it in. `[::1]:8443` splits at its last colon; `[::1]` has no port.
   */
  function renderServerHost(): void {
    const host = deps.deploymentHost();
    const [, name, port] = /^(.+?)(:\d+)?$/.exec(host) || ["", host, ""];
    const namePart = document.createElement("span");
    namePart.className = "settings-server-name";
    namePart.textContent = name!;
    const portPart = document.createElement("span");
    portPart.className = "settings-server-port";
    portPart.textContent = port || "";
    deps.lookup("settings-server-host").replaceChildren(namePart, portPart);
    deps.lookup("settings-server-host").style.setProperty("--port-width", `${(port || "").length}ch`);
    deps.lookup("settings-server-host").title = host;
  }

  /**
   * The reload chips shown exactly while this page is out of date, and Settings saying which build it is.
   *
   * `#2297 vibe-talk-settings-header-layout`: the head of Settings says it in two words, "Update available
   * · Reload", on a chip a tap reloads by, and says nothing while the page is up to date; the sentence
   * naming both builds is the chip's tooltip, and Storage and connection's build line.
   */
  function renderPageBuild(): void {
    const stale = deps.pageOutOfDate();
    for (const id of ["page-update", "settings-page-update"]) {
      const chip = deps.lookup(id);
      if (chip.hidden === stale) chip.hidden = !stale;
    }
    const short = (build: string): string => build.slice(0, 8);
    const detail = deps.pageBuild === "" ? "" : stale
      ? `This page is build ${short(deps.pageBuild)}; the server now serves ${short(deps.serverPageBuild)}.`
      : `This page is build ${short(deps.pageBuild)}.`;
    setTextIfChanged(deps.lookup("settings-page-build"), detail);
    const tip = stale ? `${detail} Tap to reload.` : "";
    const update = deps.lookup("settings-page-update");
    if (update.title !== tip) update.title = tip;
  }

  /**
   * Show the link when there is an agent to link to, and hide the whole group when there is not.
   *
   * Hidden rather than greyed: an older server does not report the id at all, and a dead link
   * labelled "open this agent's configuration" is worse than no link — it is a control that is
   * present, looks live, and goes somewhere wrong.
   */
  function renderAgentLink(): void {
    const url = deps.voice.settings_url;
    const id = deps.voice.instance_id;
    deps.lookup("agent-settings").hidden = !url;
    // `#351 settings-polish`. A fold shown or hidden with it changes what Expand all is about.
    deps.renderFolds();
    if (!url) {
      return;
    }
    deps.lookup("agent-id").textContent = id || deps.voice.name;
    deps.lookup("agent-console-link").textContent = `Open ${deps.voice.name} configuration`;
    deps.lookup("agent-console-link").setAttribute("href", url);
  }

  /**
   * Say which arm this deployment is in for the rewrite-for-speech pass.
   *
   * Reported, never controlled: the rewrite happens on the server before a message reaches this page
   * at all, and the voice agent's own tool calls never pass through this browser. A switch here
   * could only govern one of the three paths that read a message out.
   *
   * `#332 settings-voice-agent-section`. The line opens Help's How messages are said, rather than
   * standing on Settings as a group with no control in it; the paragraphs under it say what the
   * rewrite does, so the line only says which arm. `#347 settings-prose` renamed the entry "How
   * messages are pre-processed for speech", the words of the link under Reading full messages in
   * channel view that opens it.
   *
   * A server too old to send the field is NOT reported as off. Older servers prepared bodies
   * unconditionally, so "off" would be a false statement about a deployment that is in fact doing
   * the rewriting — and the reader is looking at this line precisely to find out which arm they are
   * in. Only an explicit `false` says off.
   */
  function renderSpeechPrepState(enabled: unknown): void {
    const state = deps.lookup("speech-prep-state");
    if (!state) {
      return;
    }
    state.textContent =
      enabled === false
        ? "Off on this server: messages are read out exactly as they were typed."
        : "On for this server: messages are rewritten for the ear, and the channel view still " +
          "shows what was typed.";
  }

  function slackOpenChanged(): void {
    const chosen = (deps.lookup("slack-open-in") as HTMLSelectElement).value === "app" ? "app" : "browser";
    let saved = false;
    try {
      deps.deviceSettings().keep(DEVICE_SETTINGS.slackOpen, chosen);
      saved = deps.deviceSettings().keptAs(DEVICE_SETTINGS.slackOpen, chosen);
    } catch (_error) {
      saved = false;
    }
    deps.lookup("slack-open-state").textContent = saved
      ? chosen === "app"
        ? "Saved. Open in Slack goes to the app from here; copied links are web addresses either way."
        : "Saved. Open in Slack opens the message in a browser tab."
      : "This browser refused to store the setting, so links will open in the browser after a reload.";
  }

  /**
   * `#2856 visible-vibe-talk-versions`. Which build the server is, on the Server line: what
   * client-config said, word for word. Anything but a non-empty string leaves the line empty —
   * a server too old to send a version is never reported as a version it is not (the same stance
   * as renderSpeechPrepState). The whole text is the tooltip, so an ellipsized long version
   * stays reachable (R6).
   */
  let aboutTimer: ReturnType<typeof setTimeout> | null = null;
  function renderServerVersion(version: unknown, about?: unknown): void {
    const said = typeof version === "string" ? version.trim() : "";
    const text = said === "" ? "" : `vibe-talk ${said}`;
    const line = deps.lookup("settings-server-version");
    setTextIfChanged(line, text);
    if (line.title !== text) line.title = text;
    // `#3212`: commit, date, and uptime ticking from what the server said.
    const facts = (typeof about === "object" && about !== null ? about : {}) as
      { build_sha?: unknown; build_date?: unknown; uptime_seconds?: unknown };
    const sha = typeof facts.build_sha === "string" ? facts.build_sha.trim() : "";
    const date = typeof facts.build_date === "string" ? facts.build_date.trim() : "";
    const up = typeof facts.uptime_seconds === "number" && facts.uptime_seconds >= 0
      ? facts.uptime_seconds : null;
    const answeredAt = Date.now();
    const draw = (): void => {
      const parts = [sha, date && `built ${date}`,
        up === null ? "" : `up ${formatUptime(up + (Date.now() - answeredAt) / 1000)}`].filter(Boolean);
      setTextIfChanged(deps.lookup("settings-server-about"), parts.join(" · "));
    };
    if (aboutTimer !== null) clearTimeout(aboutTimer);
    const tick = (): void => { draw(); aboutTimer = setTimeout(tick, ABOUT_UPTIME_TICK_MS); };
    if (up === null) draw(); else tick();
  }

  return { serverHost: renderServerHost, serverVersion: renderServerVersion, pageBuild: renderPageBuild,
    agentLink: renderAgentLink, speechPrep: renderSpeechPrepState, slackOpenChanged };
}
