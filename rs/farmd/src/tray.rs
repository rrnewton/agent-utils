//! The typed tray state the adapters draw (#3105
//! farmd-tray-dashboard): colour, tooltip, menu, and a generated
//! icon, all derived in one place so a Linux tray, a Windows tray,
//! and the dashboard header cannot disagree about the same poll.
//!
//! Linux draws it as `org.kde.StatusNotifierItem` over the session
//! bus, and Windows draws it with `Shell_NotifyIconW`; neither
//! adapter brings a dependency with it. Windows is client-only, so
//! its tray reports on a farm it can reach over the wire and never
//! on a worker or a server running there. A platform with neither
//! adapter refuses by name rather than stubbing the absence over.
//! See `ai_docs/plans/2026-12-15-farmd-tray-dashboard.md`.
//! `farmd tray --once` prints this state as JSON, which is what
//! the adapters consume.

use crate::health::Health;
use crate::policy::Share;
use crate::*;

/// One menu entry. Ids only, never argv or a URL: the adapter maps
/// an id to its own configured act, and "Open dashboard" in
/// particular mints a single-use handoff code at click time, so no
/// token ever sits in a menu or another program's argv.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct MenuItem {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) default: bool,
    pub(crate) enabled: bool,
}

/// Default inactivity threshold (10 minutes) separating active desktop use
/// (Light) from idle desktop (Full). Configurable via `policy.json` (`away_after_mins`).
pub(crate) const DESKTOP_IDLE_THRESHOLD_MS: u64 =
    crate::policy::DEFAULT_AWAY_AFTER_MINS as u64 * 60 * 1000;

/// Minimum summed non-farm desktop GPU 3D-engine utilization (%) that counts
/// as active desktop GPU usage (e.g. controller gaming without mouse/keyboard).
pub(crate) const NON_FARM_GPU_3D_ACTIVE_PERCENT: u32 = 15;

/// User presence readout as observed by `farmd` for the current session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UserPresence {
    /// `active` | `idle` | `unavailable`.
    pub(crate) state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) idle_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) other_user_at_console: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fullscreen_app_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) non_farm_gpu_3d_percent: Option<u32>,
    pub(crate) label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) full_now: bool,
}

/// Raw OS presence signals collected from `PlatformHost`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MachinePresenceSignals {
    pub(crate) idle_ms: Option<u64>,
    pub(crate) other_user_at_console: bool,
    pub(crate) fullscreen_app_active: bool,
    pub(crate) non_farm_gpu_3d_percent: Option<u32>,
    /// The OS answered that no session is active: the sign-in screen after a
    /// reboot. Nobody can be at the desktop, so the machine counts as away.
    pub(crate) no_active_session: bool,
}

impl MachinePresenceSignals {
    pub(crate) fn gpu_3d_active(&self) -> bool {
        self.non_farm_gpu_3d_percent
            .is_some_and(|pct| pct >= NON_FARM_GPU_3D_ACTIVE_PERCENT)
    }

    pub(crate) fn secondary_active(&self) -> bool {
        !self.no_active_session
            && (self.other_user_at_console || self.fullscreen_app_active || self.gpu_3d_active())
    }
}

/// What a tray draws for one snapshot.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct TrayState {
    pub(crate) schema: String,
    /// `down|degraded|busy|idle`, health's own word.
    pub(crate) icon: String,
    /// `red|amber|green|grey`.
    pub(crate) color: String,
    pub(crate) tooltip: String,
    pub(crate) menu: Vec<MenuItem>,
    pub(crate) generated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) presence: Option<UserPresence>,
}

pub(crate) const TRAY_SCHEMA: &str = "farmd/tray/v1";

/// Red means the backend didn't answer. Degraded work is still
/// work, so it's amber; pinning degraded red would teach people to
/// ignore red, and the tray's whole job is that red means broken.
/// An icon word we don't know reads red too, because a snapshot we
/// can't interpret isn't a healthy one.
pub(crate) fn color(icon: &str) -> &'static str {
    match icon {
        "degraded" => "amber",
        "busy" => "green",
        "idle" => "grey",
        _ => "red",
    }
}

fn item(id: &str, label: &str, default: bool) -> MenuItem {
    MenuItem {
        id: id.into(),
        label: label.into(),
        default,
        enabled: true,
    }
}

fn disabled_item(id: &str, label: String) -> MenuItem {
    MenuItem {
        id: id.into(),
        label,
        default: false,
        enabled: false,
    }
}

/// Donor/client mode control state shared between the tray menu and the
/// dashboard hero buttons (`farmd/control/v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PauseKind {
    #[default]
    Now,
    Drain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PauseRequeues {
    Listed(Vec<String>),
    All,
}

impl PauseRequeues {
    #[cfg(any(not(windows), test))]
    pub(crate) fn permits(&self, job: &str) -> bool {
        match self {
            Self::Listed(ids) => ids.iter().any(|id| id == job),
            Self::All => true,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Listed(ids) => ids.len() <= 64 && ids.iter().all(|id| crate::safe_id(id)),
            Self::All => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ControlState {
    pub(crate) schema: String,
    /// `full` | `light` | `paused`.
    pub(crate) mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pause_choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pause_kind: Option<PauseKind>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) drain_from_light: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pause_requeues: Option<PauseRequeues>,
    #[serde(default)]
    pub(crate) updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) full_now_since_ms: Option<u64>,
}

pub(crate) const CONTROL_SCHEMA: &str = "farmd/control/v1";

pub(crate) fn format_clock_12h(hour_24: u16, minute: u16) -> String {
    let suffix = if hour_24 >= 12 { "PM" } else { "AM" };
    let h12 = match hour_24 % 12 {
        0 => 12,
        h => h,
    };
    format!("{h12}:{minute:02} {suffix}")
}

fn local_clock_hhmm_for_unix_ms(unix_ms: u64) -> Option<String> {
    #[cfg(windows)]
    {
        crate::win32::local_clock_hhmm_for_unix_ms(unix_ms)
    }
    #[cfg(not(windows))]
    {
        #[allow(deprecated)]
        let secs = (unix_ms / 1000) as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
            return None;
        }
        Some(format_clock_12h(
            tm.tm_hour.clamp(0, 23) as u16,
            tm.tm_min.clamp(0, 59) as u16,
        ))
    }
}

impl ControlState {
    pub(crate) fn default_full() -> Self {
        Self {
            schema: CONTROL_SCHEMA.into(),
            mode: "full".into(),
            paused_until_ms: None,
            pause_choice: None,
            pause_kind: None,
            drain_from_light: false,
            pause_requeues: None,
            full_now_since_ms: None,
            updated_ms: 0,
        }
    }

    pub(crate) fn from_mode(
        mode: &str,
        pause_minutes: Option<u64>,
        now_ms: u64,
    ) -> Result<Self, String> {
        match mode {
            "full" | "light" => Ok(Self {
                schema: CONTROL_SCHEMA.into(),
                mode: mode.into(),
                paused_until_ms: None,
                pause_choice: None,
                pause_kind: None,
                drain_from_light: false,
                pause_requeues: None,
                full_now_since_ms: None,
                updated_ms: now_ms,
            }),
            "paused" => {
                let until = pause_minutes.map(|m| now_ms.saturating_add(m.saturating_mul(60_000)));
                let pause_choice = match pause_minutes {
                    Some(60) => Some("pause-1h".into()),
                    Some(240) => Some("pause-4h".into()),
                    None => Some("pause-forever".into()),
                    Some(_) => None,
                };
                Ok(Self {
                    schema: CONTROL_SCHEMA.into(),
                    mode: "paused".into(),
                    paused_until_ms: until,
                    pause_choice,
                    pause_kind: None,
                    drain_from_light: false,
                    pause_requeues: None,
                    full_now_since_ms: None,
                    updated_ms: now_ms,
                })
            }
            other => Err(format!(
                "bad-control-mode: {other} (want full, light, or paused)"
            )),
        }
    }

    pub(crate) fn effective(&self, now_ms: u64) -> Self {
        if self.mode == "paused" && self.paused_until_ms.is_some_and(|until| now_ms >= until) {
            Self {
                schema: CONTROL_SCHEMA.into(),
                mode: "full".into(),
                paused_until_ms: None,
                pause_choice: None,
                pause_kind: None,
                drain_from_light: false,
                pause_requeues: None,
                full_now_since_ms: None,
                updated_ms: now_ms,
            }
        } else {
            self.clone()
        }
    }

    pub(crate) fn load(path: &Path, now_ms: u64) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<ControlState>(&s).ok())
            .filter(|c| matches!(c.mode.as_str(), "full" | "light" | "paused"))
            .map(|c| c.effective(now_ms))
            .unwrap_or_else(Self::default_full)
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("control save {}: {e}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(self).unwrap() + "\n";
        std::fs::write(&tmp, body).map_err(|e| format!("control write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("control rename {}: {e}", path.display()))
    }

    pub(crate) fn apply_action(&mut self, action: &str, now_ms: u64) -> bool {
        let next = match action {
            "mode-full" | "resume" => Self::from_mode("full", None, now_ms).ok(),
            "mode-light" => Self::from_mode("light", None, now_ms).ok(),
            "pause-1h" => Self::from_mode("paused", Some(60), now_ms).ok(),
            "pause-4h" => Self::from_mode("paused", Some(240), now_ms).ok(),
            "pause-forever" => Self::from_mode("paused", None, now_ms).ok(),
            "drain-forever" => Self::drain(None, now_ms),
            _ => None,
        };
        if let Some(mut n) = next {
            if n.pause_kind == Some(PauseKind::Drain) {
                n.drain_from_light = self.mode == "light" || self.drain_from_light;
                n.full_now_since_ms = self.full_now_since_ms;
            }
            if matches!(action, "mode-full" | "mode-light") && self.mode != "paused" {
                n.full_now_since_ms = self.full_now_since_ms;
            }
            *self = n;
            true
        } else {
            false
        }
    }

    pub(crate) fn request_full_now(
        &mut self,
        signals: MachinePresenceSignals,
        policy: &crate::policy::ModePolicy,
        now: u64,
    ) -> bool {
        if signals
            .idle_ms
            .is_none_or(|idle| idle >= policy.away_threshold_ms())
        {
            return false;
        }
        let mut next = self.effective(now);
        if next.mode == "paused" {
            return false;
        }
        next.full_now_since_ms = Some(now);
        next.updated_ms = now;
        *self = next;
        true
    }

    pub(crate) fn mode_label(&self, now_ms: u64) -> String {
        let eff = self.effective(now_ms);
        match eff.mode.as_str() {
            "light" => "Light".into(),
            "paused" if eff.pause_kind == Some(PauseKind::Drain) => "Drain then pause".into(),
            "paused" => match eff.paused_until_ms {
                Some(until) if until > now_ms => {
                    if let Some(clock) = local_clock_hhmm_for_unix_ms(until) {
                        format!("Paused — resumes {clock}")
                    } else {
                        let mins = (until - now_ms).div_ceil(60_000);
                        if mins >= 60 {
                            let h = mins / 60;
                            let m = mins % 60;
                            if m == 0 {
                                format!("Paused ({h}h left)")
                            } else {
                                format!("Paused ({h}h {m}m left)")
                            }
                        } else {
                            format!("Paused ({mins}m left)")
                        }
                    }
                }
                _ => "Paused".into(),
            },
            _ => "Full".into(),
        }
    }

    fn drain(minutes: Option<u64>, now_ms: u64) -> Option<Self> {
        let mut next = Self::from_mode("paused", minutes, now_ms).ok()?;
        next.pause_kind = Some(PauseKind::Drain);
        Some(next)
    }
}

fn format_idle_span(ms: u64) -> String {
    if ms < 60_000 {
        format!("{} s", ms / 1000)
    } else if ms < 3_600_000 {
        format!("{} min", ms / 60_000)
    } else {
        let h = ms / 3_600_000;
        let m = (ms % 3_600_000) / 60_000;
        if m == 0 {
            format!("{h} h")
        } else {
            format!("{h} h {m} min")
        }
    }
}

/// Derive the user-presence readout line from an observed idle duration,
/// current control state, and active mode policy.
#[cfg(test)]
pub(crate) fn user_presence_for(
    idle_ms: Option<u64>,
    control: &ControlState,
    now_ms: u64,
) -> UserPresence {
    user_presence_for_policy(
        idle_ms,
        control,
        &crate::policy::ModePolicy::default(),
        now_ms,
    )
}

#[cfg(test)]
pub(crate) fn user_presence_for_policy(
    idle_ms: Option<u64>,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> UserPresence {
    user_presence_for_machine(idle_ms, false, control, policy, now_ms)
}

#[cfg(test)]
pub(crate) fn user_presence_for_machine(
    idle_ms: Option<u64>,
    other_user_at_console: bool,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> UserPresence {
    user_presence_for_signals(
        MachinePresenceSignals {
            idle_ms,
            other_user_at_console,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: None,
            no_active_session: false,
        },
        control,
        policy,
        now_ms,
    )
}

pub(crate) fn user_presence_for_signals(
    signals: MachinePresenceSignals,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> UserPresence {
    let eff = control.effective(now_ms);
    let full_now = eff.mode != "paused"
        && eff.full_now_since_ms.is_some()
        && signals
            .idle_ms
            .is_some_and(|idle| idle < policy.away_threshold_ms());
    let full_now_note = full_now.then(|| format!("farm gets {}", full_now_mode_label(policy)));
    let farm_gets = |presence: &str| match policy.share_for(&eff.mode, presence) {
        Share::None => "foreground farm jobs are paused",
        Share::Light => "farm gets Light",
        Share::Full => "farm gets Full",
    };
    let farm_if_active = if eff.mode == "paused" {
        "farm is Paused"
    } else {
        full_now_note
            .as_deref()
            .unwrap_or_else(|| farm_gets("active"))
    };
    if signals.no_active_session {
        let farm_uses = match eff.mode.as_str() {
            "paused" => "farm is Paused",
            _ => farm_gets("idle"),
        };
        return UserPresence {
            state: "idle".into(),
            full_now: false,
            idle_ms: None,
            other_user_at_console: false,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
            label: format!("Nobody is signed in — {farm_uses}"),
        };
    }
    if signals.other_user_at_console {
        return UserPresence {
            state: "active".into(),
            full_now,
            idle_ms: Some(0),
            other_user_at_console: true,
            fullscreen_app_active: signals.fullscreen_app_active,
            non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
            label: format!("Another user is active at this PC — {farm_if_active}"),
        };
    }
    if signals.fullscreen_app_active {
        return UserPresence {
            state: "active".into(),
            full_now,
            idle_ms: Some(0),
            other_user_at_console: false,
            fullscreen_app_active: true,
            non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
            label: format!("Full-screen app or game active — {farm_if_active}"),
        };
    }
    if let Some(pct) = signals
        .non_farm_gpu_3d_percent
        .filter(|&p| p >= NON_FARM_GPU_3D_ACTIVE_PERCENT)
    {
        return UserPresence {
            state: "active".into(),
            full_now,
            idle_ms: Some(0),
            other_user_at_console: false,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: Some(pct),
            label: format!("Desktop GPU in use ({pct}% 3D) — {farm_if_active}"),
        };
    }
    let Some(ms) = signals.idle_ms else {
        return UserPresence {
            state: "unavailable".into(),
            full_now: false,
            idle_ms: None,
            other_user_at_console: false,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
            label: "Desktop presence unavailable".into(),
        };
    };
    let is_active = ms < policy.away_threshold_ms();
    let span = format_idle_span(ms);
    let farm_uses = match eff.mode.as_str() {
        "paused" => "farm is Paused",
        _ if is_active => farm_if_active,
        _ => farm_gets("idle"),
    };
    if is_active {
        UserPresence {
            state: "active".into(),
            full_now,
            idle_ms: Some(ms),
            other_user_at_console: false,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
            label: format!("You: active, input {span} ago — {farm_uses}"),
        }
    } else {
        UserPresence {
            state: "idle".into(),
            full_now: false,
            idle_ms: Some(ms),
            other_user_at_console: false,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
            label: format!("You: away {span} — {farm_uses}"),
        }
    }
}

/// Small per-OS host surface behind which all menu text, presence policy,
/// pause timers, `control.json`, and dashboard logic stay shared.
pub(crate) trait PlatformHost {
    /// Milliseconds since last mouse/keyboard input in this desktop session, if observable.
    #[allow(dead_code)]
    fn idle_ms(&self) -> Option<u64>;
    /// Full machine-wide presence signals (input idle + fast user switching +
    /// full-screen foreground app + non-farm GPU 3D-engine usage).
    fn presence_signals(&self) -> MachinePresenceSignals;
    /// Whether a `farmd tray` instance is currently running in this session.
    fn tray_running(&self) -> bool;
    /// Active desktop theme word (`dark`, `light`, or `system`).
    fn theme_name(&self) -> &'static str;
    /// Stop all running `farmd` tray/dashboard processes launched from `prefix`.
    fn stop_installed_processes(&self, prefix: &Path);
}

struct NativeHost;

impl PlatformHost for NativeHost {
    fn idle_ms(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            crate::win32::last_input_idle_ms()
        }
        #[cfg(not(windows))]
        {
            crate::tray_linux::probe_session_idle_ms()
        }
    }

    fn presence_signals(&self) -> MachinePresenceSignals {
        #[cfg(windows)]
        {
            MachinePresenceSignals {
                idle_ms: crate::win32::last_input_idle_ms(),
                other_user_at_console: crate::win32::other_user_at_console(),
                fullscreen_app_active: crate::win32::fullscreen_app_active(),
                non_farm_gpu_3d_percent: crate::win32::non_farm_gpu_3d_percent(),
                no_active_session: false,
            }
        }
        #[cfg(not(windows))]
        {
            MachinePresenceSignals {
                idle_ms: crate::tray_linux::probe_session_idle_ms(),
                other_user_at_console: false,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: None,
                no_active_session: false,
            }
        }
    }

    fn tray_running(&self) -> bool {
        #[cfg(windows)]
        {
            crate::tray_windows::tray_window_exists()
        }
        #[cfg(not(windows))]
        {
            std::process::Command::new("systemctl")
                .args(["--user", "is-active", "--quiet", "farmd-tray.service"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }
    }

    fn theme_name(&self) -> &'static str {
        #[cfg(windows)]
        {
            crate::tray_windows::current_theme_name()
        }
        #[cfg(not(windows))]
        {
            "system"
        }
    }

    fn stop_installed_processes(&self, prefix: &Path) {
        #[cfg(windows)]
        {
            crate::tray_windows::close_existing_tray();
            let _ = crate::win32::terminate_processes_under(prefix);
        }
        #[cfg(not(windows))]
        {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", "farmd-tray.service"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            let target = prefix.join("bin").join("farmd");
            let self_pid = std::process::id();
            if let Ok(entries) = std::fs::read_dir("/proc") {
                for entry in entries.flatten() {
                    let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                        continue;
                    };
                    if pid == self_pid {
                        continue;
                    }
                    let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
                        continue;
                    };
                    if exe == target {
                        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                    }
                }
            }
        }
    }
}

pub(crate) fn host() -> &'static dyn PlatformHost {
    &NativeHost
}

/// Probe live user presence for this session through the shared `PlatformHost`.
pub(crate) fn probe_user_presence(control: &ControlState, now_ms: u64) -> UserPresence {
    probe_user_presence_with_policy(control, &crate::policy::ModePolicy::default(), now_ms)
}

pub(crate) fn probe_user_presence_with_policy(
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> UserPresence {
    user_presence_for_signals(host().presence_signals(), control, policy, now_ms)
}

/// Closed vocabulary of presence/control budget reason codes advertised by a
/// worker and displayed in the dashboard worker row.
pub(crate) fn valid_budget_reason(code: &str) -> bool {
    matches!(
        code,
        "desktop-idle"
            | "desktop-active"
            | "full-now-override"
            | "light-mode"
            | "paused"
            | "presence-stale"
            | "presence-missing"
    )
}

/// Live desktop presence + tray control snapshot written beside `control.json`
/// (`presence.json`) so a local or WSL2 worker can follow the exact same
/// presence signal and Full/Light/Pause state the tray shows.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PresenceSnapshot {
    pub(crate) schema: String,
    /// `present | idle | paused | unknown` (compatible with governor `file` probe).
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) idle_secs: Option<u64>,
    #[serde(default)]
    pub(crate) idle_ms: Option<u64>,
    /// Effective tray mode: `full | light | paused`.
    pub(crate) mode: String,
    #[serde(default)]
    pub(crate) pause_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pause_kind: Option<PauseKind>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) drain_from_light: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pause_requeues: Option<PauseRequeues>,
    /// Effective budget percentage: 100 when idle+Full, 50 when active or Light, 0 when Paused.
    pub(crate) budget_percent: u64,
    /// Closed reason code (`desktop-idle | desktop-active | light-mode | paused | presence-missing`).
    pub(crate) budget_reason: String,
    pub(crate) observed_ms: u64,
    pub(crate) source: String,
    /// Effective mode after combining ceiling (`mode`) with live presence: `full | light | paused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) effective_mode: Option<String>,
    /// True when another interactive Windows session currently owns the physical console.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) other_user_at_console: bool,
    /// True when a full-screen foreground app or Direct3D game is active.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fullscreen_app_active: bool,
    /// Non-farm desktop GPU 3D-engine utilization percentage (0..=100), if observable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) non_farm_gpu_3d_percent: Option<u32>,
    /// True at the sign-in screen, with no active user session; `state` is `idle`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) no_active_session: bool,
    /// Live mode resource policy mirrored to the WSL/Linux worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) policy: Option<crate::policy::ModePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) full_now_since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) full_now_present_until_ms: Option<u64>,
}

/// Derive a `PresenceSnapshot` from raw OS idle milliseconds and the user's
/// tray control state.
#[cfg(all(test, not(windows)))]
pub(crate) fn presence_snapshot_for(
    idle_ms: Option<u64>,
    control: &ControlState,
    now_ms: u64,
) -> PresenceSnapshot {
    presence_snapshot_for_policy(
        idle_ms,
        control,
        &crate::policy::ModePolicy::default(),
        now_ms,
    )
}

#[cfg(all(test, not(windows)))]
pub(crate) fn presence_snapshot_for_policy(
    idle_ms: Option<u64>,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> PresenceSnapshot {
    presence_snapshot_for_machine(idle_ms, false, control, policy, now_ms)
}

#[cfg(test)]
pub(crate) fn presence_snapshot_for_machine(
    idle_ms: Option<u64>,
    other_user_at_console: bool,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> PresenceSnapshot {
    presence_snapshot_for_signals(
        MachinePresenceSignals {
            idle_ms,
            other_user_at_console,
            fullscreen_app_active: false,
            non_farm_gpu_3d_percent: None,
            no_active_session: false,
        },
        control,
        policy,
        now_ms,
    )
}

pub(crate) fn presence_snapshot_for_signals(
    signals: MachinePresenceSignals,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now_ms: u64,
) -> PresenceSnapshot {
    let effective_idle = if signals.secondary_active() {
        Some(0)
    } else {
        signals.idle_ms
    };
    let eff = control.effective(now_ms);
    let threshold = policy.away_threshold_ms();
    let seen = match effective_idle {
        _ if signals.no_active_session => "idle",
        Some(ms) if ms >= threshold => "idle",
        Some(_) => "present",
        None => "unknown",
    };
    let full_now = eff.full_now_since_ms.filter(|_| {
        (eff.mode != "paused" || eff.pause_kind == Some(PauseKind::Drain))
            && signals.idle_ms.is_some_and(|idle| idle < threshold)
    });
    let (state, effective_mode, budget_percent, budget_reason) =
        if eff.pause_kind == Some(PauseKind::Drain) {
            (seen, "paused", 0, "draining")
        } else if eff.mode == "paused" {
            ("paused", "paused", 0, "paused")
        } else if full_now.is_some() {
            ("present", "full", 100, "full-now-override")
        } else {
            let share = policy.share_for(&eff.mode, seen);
            let budget = match share {
                Share::None => 0,
                Share::Light => 50,
                Share::Full => 100,
            };
            let reason = match seen {
                _ if eff.mode == "light" && share == Share::Light => "light-mode",
                "idle" if share == Share::Light => "light-mode",
                "idle" => "desktop-idle",
                "present" => "desktop-active",
                _ => "presence-missing",
            };
            (seen, share.mode(), budget, reason)
        };
    // A worker older than the away setting only follows `mode`, so an away
    // share of Light reaches it as the mode it knows.
    let mode = if eff.mode == "full" && state == "idle" && effective_mode == "light" {
        "light".to_string()
    } else {
        eff.mode
    };
    PresenceSnapshot {
        schema: "farmd/presence/v1".into(),
        state: state.into(),
        idle_secs: effective_idle.map(|ms| ms / 1000),
        idle_ms: effective_idle,
        mode,
        pause_until_ms: eff.paused_until_ms,
        pause_kind: eff.pause_kind,
        drain_from_light: eff.drain_from_light,
        pause_requeues: eff.pause_requeues,
        budget_percent,
        budget_reason: budget_reason.into(),
        observed_ms: now_ms,
        source: "tray".into(),
        effective_mode: Some(effective_mode.into()),
        other_user_at_console: signals.other_user_at_console,
        fullscreen_app_active: signals.fullscreen_app_active,
        non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
        no_active_session: signals.no_active_session,
        policy: Some(policy.clone()),
        full_now_since_ms: full_now,
        full_now_present_until_ms: full_now
            .map(|_| now_ms.saturating_add(threshold.saturating_sub(signals.idle_ms.unwrap_or(0)))),
    }
}

pub(crate) fn user_presence_from_snapshot(
    snapshot: &PresenceSnapshot,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    now: u64,
) -> UserPresence {
    let mut control = control.clone();
    control.full_now_since_ms = snapshot.full_now_since_ms.filter(|_| {
        snapshot
            .full_now_present_until_ms
            .is_some_and(|until| until > now)
    });
    user_presence_for_signals(
        MachinePresenceSignals {
            idle_ms: snapshot.idle_ms,
            other_user_at_console: snapshot.other_user_at_console,
            fullscreen_app_active: snapshot.fullscreen_app_active,
            non_farm_gpu_3d_percent: snapshot.non_farm_gpu_3d_percent,
            no_active_session: snapshot.no_active_session,
        },
        &control,
        policy,
        now,
    )
}

/// Atomically publish `presence.json` in the same config directory as
/// `control.json` so a worker (on Linux or WSL2) follows the live tray
/// presence, Full/Light/Pause state, and mode resource policy. Also appends
/// a `mode-transitions.jsonl` line whenever the effective mode switches.
pub(crate) fn publish_presence_beside(
    control_path: &Path,
    control: &ControlState,
    now_ms: u64,
) -> Option<PresenceSnapshot> {
    publish_presence_with_signals(control_path, control, host().presence_signals(), now_ms)
}

pub(crate) fn publish_presence_with_signals(
    control_path: &Path,
    control: &ControlState,
    signals: MachinePresenceSignals,
    now_ms: u64,
) -> Option<PresenceSnapshot> {
    let dir = control_path.parent()?;
    if dir.as_os_str().is_empty() {
        return None;
    }
    let policy = crate::policy::ModePolicy::load_beside_control(control_path);
    let target = dir.join("presence.json");
    let previous = std::fs::read_to_string(&target)
        .ok()
        .and_then(|s| serde_json::from_str::<PresenceSnapshot>(&s).ok());
    let mut observed_control = control.clone();
    let override_expired = control.full_now_since_ms.is_some_and(|started| {
        let prior_deadline = previous
            .as_ref()
            .filter(|p| p.full_now_since_ms == Some(started))
            .and_then(|p| p.full_now_present_until_ms)
            .unwrap_or_else(|| started.saturating_add(policy.away_threshold_ms()));
        // The person who asked for Full now has left.
        signals.no_active_session
            || signals.idle_ms.is_some_and(|idle| {
                idle >= policy.away_threshold_ms()
                    || (now_ms >= prior_deadline && now_ms.saturating_sub(idle) >= prior_deadline)
            })
    });
    if override_expired {
        observed_control.full_now_since_ms = None;
        let mut saved_control = ControlState::load(control_path, now_ms);
        if saved_control.full_now_since_ms == control.full_now_since_ms {
            saved_control.full_now_since_ms = None;
            let _ = saved_control.save(control_path);
        }
    }
    let snap = presence_snapshot_for_signals(signals, &observed_control, &policy, now_ms);
    let next_mode = snap
        .effective_mode
        .clone()
        .unwrap_or_else(|| "light".into());
    let tmp = dir.join(format!("presence.json.tmp.{}", std::process::id()));
    if std::fs::create_dir_all(dir).is_err() {
        return Some(snap);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&snap) {
        if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &target).is_err() {
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::rename(&tmp, &target);
        }
    }
    let before = previous.as_ref();
    let prior_mode = before
        .and_then(|p| p.effective_mode.as_deref())
        .unwrap_or("unknown");
    let prior_ceiling = before.map(|p| p.mode.as_str());
    let previous_override = before.and_then(|p| p.full_now_since_ms);
    let override_reason = if snap.full_now_since_ms.is_some()
        && previous_override != snap.full_now_since_ms
    {
        Some("full-now-override-start")
    } else if snap.full_now_since_ms.is_none() && (previous_override.is_some() || override_expired)
    {
        Some("full-now-override-clear")
    } else {
        None
    };
    if prior_mode != next_mode
        || prior_ceiling != Some(snap.mode.as_str())
        || override_reason.is_some()
    {
        crate::policy::append_mode_transition(
            control_path,
            &crate::policy::ModeTransition {
                ts_ms: now_ms,
                from_mode: prior_mode.into(),
                to_mode: next_mode,
                from_ceiling: prior_ceiling.map(str::to_string),
                to_ceiling: snap.mode.clone(),
                reason: override_reason.unwrap_or(&snap.budget_reason).into(),
                idle_secs: snap.idle_secs,
            },
        );
    }
    Some(snap)
}

/// Sync a local worker's veto file with the control state when a worker
/// config specifies one: pausing writes the veto file, resuming removes it.
#[cfg(not(windows))]
pub(crate) fn sync_veto_file(veto_file: &Path, control: &ControlState, now_ms: u64) {
    let eff = control.effective(now_ms);
    if eff.mode == "paused" {
        if let Some(parent) = veto_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(veto_file, format!("{}\n", eff.mode_label(now_ms)));
    } else if veto_file.exists() {
        let _ = std::fs::remove_file(veto_file);
    }
}

fn full_now_duration(policy: &crate::policy::ModePolicy) -> String {
    format!(
        "until you're away {} min",
        policy.away_threshold_ms() / 60_000
    )
}

pub(crate) fn full_now_control_label(policy: &crate::policy::ModePolicy) -> String {
    format!(
        "Full now: {} CPUs / {} GB ({})",
        policy.full.cpus,
        policy.full.memory_gb,
        full_now_duration(policy)
    )
}

pub(crate) fn full_now_mode_label(policy: &crate::policy::ModePolicy) -> String {
    format!("Full (your override, {})", full_now_duration(policy))
}

fn presence_clause(presence: Option<&UserPresence>) -> Option<String> {
    let p = presence?;
    if p.other_user_at_console {
        return Some("another user is active at this PC".into());
    }
    if p.fullscreen_app_active {
        return Some("full-screen app or game active".into());
    }
    if let Some(pct) = p
        .non_farm_gpu_3d_percent
        .filter(|&v| v >= NON_FARM_GPU_3D_ACTIVE_PERCENT)
    {
        return Some(format!("desktop GPU in use, {pct}% 3D"));
    }
    match p.state.as_str() {
        "active" => {
            let ms = p.idle_ms.unwrap_or(0);
            let secs = ms / 1000;
            if secs < 60 {
                Some(format!("you're active, input {secs} s ago"))
            } else {
                Some(format!("you're active, input {} min ago", secs / 60))
            }
        }
        "idle" => {
            let ms = p.idle_ms.unwrap_or(DESKTOP_IDLE_THRESHOLD_MS);
            Some(format!("you're away {}", format_idle_span(ms)))
        }
        _ => None,
    }
}

/// The share in force now, outside a pause. No presence signal at all is a
/// machine without a desktop to watch, which counts as away.
pub(crate) fn current_share(
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    presence: Option<&UserPresence>,
) -> Share {
    if presence.is_some_and(|p| p.full_now) {
        return Share::Full;
    }
    let state = match presence.map(|p| p.state.as_str()) {
        None | Some("unavailable") => "idle",
        Some(state) => state,
    };
    policy.share_for(&control.mode, state)
}

fn status_summary(
    health: Option<&Health>,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    presence: Option<&UserPresence>,
    now_ms: u64,
) -> String {
    let eff = control.effective(now_ms);
    let Some(health) = health else {
        return "Farm now: Offline (can't reach farm)".into();
    };
    if !health.backend.reachable || health.tray.icon == "down" {
        return "Farm now: Offline (can't reach farm)".into();
    }
    let clause = presence_clause(presence);
    if eff.mode == "paused" {
        let label = paused_label(&eff, health, now_ms);
        let base = format!("Farm now: {label}");
        return match clause {
            Some(c) => format!("{base} ({c})"),
            None => base,
        };
    }
    let running = health.jobs.as_ref().map_or(0, |j| j.by_state.running);
    let jobs_suffix = if running == 1 {
        " · 1 job".into()
    } else if running > 1 {
        format!(" · {running} jobs")
    } else {
        String::new()
    };
    if presence.is_some_and(|p| p.full_now) {
        return format!("Farm now: {}{jobs_suffix}", full_now_mode_label(policy));
    }
    let effective_mode = current_share(&eff, policy, presence).label();
    match clause {
        Some(c) => format!("Farm now: {effective_mode} ({c}){jobs_suffix}"),
        None => format!("Farm now: {effective_mode}{jobs_suffix}"),
    }
}

fn paused_label(control: &ControlState, health: &Health, now_ms: u64) -> String {
    if control.pause_kind != Some(PauseKind::Drain) {
        return control.mode_label(now_ms);
    }
    match health.jobs.as_ref().map(|counts| counts.by_state.running) {
        Some(0) => "Paused".into(),
        Some(1) => "Draining · 1 job finishing".into(),
        Some(n) => format!("Draining · {n} jobs finishing"),
        None => "Drain then pause".into(),
    }
}

fn build_menu(
    health: Option<&Health>,
    control: &ControlState,
    autostart: Option<bool>,
    presence: Option<&UserPresence>,
    now_ms: u64,
) -> Vec<MenuItem> {
    build_menu_with_policy(
        health,
        control,
        &crate::policy::ModePolicy::default(),
        autostart,
        presence,
        now_ms,
    )
}

fn build_menu_with_policy(
    health: Option<&Health>,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    autostart: Option<bool>,
    presence: Option<&UserPresence>,
    now_ms: u64,
) -> Vec<MenuItem> {
    let eff = control.effective(now_ms);
    let check = |active: bool, label: &str| {
        if active {
            format!("✓ {label}")
        } else {
            label.to_string()
        }
    };
    let mut menu = vec![
        disabled_item(
            "header",
            format!("farmd {} — job farm client", env!("CARGO_PKG_VERSION")),
        ),
        disabled_item(
            "status",
            status_summary(health, &eff, policy, presence, now_ms),
        ),
    ];
    menu.push(item("open-dashboard", "Open farmd dashboard", true));
    if eff.mode != "paused" {
        menu.push(item(
            "mode-full-now",
            &check(
                presence.is_some_and(|p| p.full_now),
                &full_now_control_label(policy),
            ),
            false,
        ));
    }
    if eff.mode == "paused" {
        menu.push(item("resume", "Resume farm jobs", false));
    }
    let pause_1h_active = eff.mode == "paused"
        && (eff.pause_choice.as_deref() == Some("pause-1h")
            || (eff.pause_choice.is_none()
                && eff
                    .paused_until_ms
                    .is_some_and(|u| u.saturating_sub(now_ms) <= 90 * 60_000)));
    let pause_4h_active = eff.mode == "paused"
        && (eff.pause_choice.as_deref() == Some("pause-4h")
            || (eff.pause_choice.is_none()
                && eff
                    .paused_until_ms
                    .is_some_and(|u| u.saturating_sub(now_ms) > 90 * 60_000)));
    let pause_forever_active = eff.mode == "paused" && eff.paused_until_ms.is_none();
    menu.push(item(
        "pause-1h",
        &check(pause_1h_active, "Pause now for 1 hour"),
        false,
    ));
    menu.push(item(
        "pause-4h",
        &check(pause_4h_active, "Pause now for 4 hours"),
        false,
    ));
    menu.push(item(
        "pause-forever",
        &check(
            pause_forever_active && eff.pause_kind != Some(PauseKind::Drain),
            "Pause now until resumed",
        ),
        false,
    ));
    menu.push(item(
        "drain-forever",
        &check(
            eff.mode == "paused" && eff.pause_kind == Some(PauseKind::Drain),
            "Drain then pause",
        ),
        false,
    ));
    if let Some(enabled) = autostart {
        menu.push(item(
            "autostart-toggle",
            &check(enabled, "Start on login"),
            false,
        ));
    }
    menu.push(disabled_item(
        "legend",
        "Icon: Green=running Full · Yellow=Light · Grey=idle/paused · Red=offline".into(),
    ));
    menu.push(item("uninstall", "Uninstall farmd...", false));
    menu.push(item("quit-tray", "Quit farmd", false));
    menu
}

fn format_tooltip(
    health: &Health,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    presence: Option<&UserPresence>,
    now_ms: u64,
) -> String {
    let ver = env!("CARGO_PKG_VERSION");
    if !health.backend.reachable || health.tray.icon == "down" {
        return truncate_str(
            &format!("farmd {ver} — Farm now: Offline (can't reach farm)"),
            126,
        );
    }
    let eff = control.effective(now_ms);
    if eff.mode == "paused" {
        return truncate_str(
            &format!(
                "farmd {ver} — Farm now: {}",
                paused_label(&eff, health, now_ms)
            ),
            126,
        );
    }
    let running = health.jobs.as_ref().map_or(0, |j| j.by_state.running);
    let jobs_str = if running == 1 {
        "1 job".into()
    } else {
        format!("{running} jobs")
    };
    let override_label = presence
        .is_some_and(|p| p.full_now)
        .then(|| full_now_mode_label(policy));
    let effective_label;
    let effective = if let Some(label) = override_label.as_deref() {
        label
    } else {
        let label = current_share(&eff, policy, presence).label();
        effective_label = match presence.map(|p| p.state.as_str()) {
            Some("active") => format!("{label} (you're active)"),
            Some("idle") => format!("{label} (you're away)"),
            _ => label.to_string(),
        };
        &effective_label
    };
    truncate_str(
        &format!("farmd {ver} — Farm now: {effective} · {jobs_str}"),
        126,
    )
}

/// The state for one snapshot.
pub(crate) fn state(health: &Health) -> TrayState {
    state_with_control(
        health,
        &ControlState::default_full(),
        None,
        health.generated_ms,
    )
}

pub(crate) fn state_with_control(
    health: &Health,
    control: &ControlState,
    autostart: Option<bool>,
    now_ms: u64,
) -> TrayState {
    state_with_control_and_policy(
        health,
        control,
        &crate::policy::ModePolicy::default(),
        autostart,
        now_ms,
    )
}

pub(crate) fn state_with_control_and_policy(
    health: &Health,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    autostart: Option<bool>,
    now_ms: u64,
) -> TrayState {
    let presence = probe_user_presence_with_policy(control, policy, now_ms);
    state_with_control_policy_and_presence(
        health,
        control,
        policy,
        autostart,
        Some(presence),
        now_ms,
    )
}

#[cfg(test)]
pub(crate) fn state_with_control_and_presence(
    health: &Health,
    control: &ControlState,
    autostart: Option<bool>,
    presence: Option<UserPresence>,
    now_ms: u64,
) -> TrayState {
    state_with_control_policy_and_presence(
        health,
        control,
        &crate::policy::ModePolicy::default(),
        autostart,
        presence,
        now_ms,
    )
}

/// Apply a machine-scoped roster to the tray's private health snapshot.
pub(crate) fn apply_local_running_count(health: &mut Health, running: u64) {
    if let Some(jobs) = &mut health.jobs {
        jobs.total = jobs
            .total
            .saturating_sub(jobs.by_state.running)
            .saturating_add(running);
        jobs.by_state.running = running;
    }
    apply_running_summary(health, running, false);
}

pub(crate) fn apply_running_summary(health: &mut Health, running: u64, fleet: bool) {
    if !health.backend.reachable {
        return;
    }
    if matches!(health.tray.icon.as_str(), "idle" | "busy") {
        health.tray.icon = if running == 0 { "idle" } else { "busy" }.into();
    }
    let mut status = match running {
        0 => "idle".into(),
        1 => "running 1 job".into(),
        n => format!("running {n} jobs"),
    };
    if fleet {
        status.push_str(" across the farm");
    }
    health.tray.summary = health.workers.as_ref().map_or_else(
        || status.clone(),
        |w| format!("{status}, {} of {} workers online", w.fresh, w.total),
    );
    if let Some(problem) = health.problems.iter().find(|p| p.severity == "degraded") {
        health.tray.summary.push_str(&format!("; {}", problem.code));
    }
}

pub(crate) fn state_with_control_policy_and_presence(
    health: &Health,
    control: &ControlState,
    policy: &crate::policy::ModePolicy,
    autostart: Option<bool>,
    presence: Option<UserPresence>,
    now_ms: u64,
) -> TrayState {
    let eff = control.effective(now_ms);
    let share = current_share(&eff, policy, presence.as_ref());
    let icon_color = if !health.backend.reachable || health.tray.icon == "down" {
        "red"
    } else if eff.mode == "paused" {
        "grey"
    } else if presence.as_ref().is_some_and(|p| p.full_now) {
        "green"
    } else if share != Share::Full || health.tray.icon == "degraded" {
        "amber"
    } else {
        color(&health.tray.icon)
    };
    TrayState {
        schema: TRAY_SCHEMA.into(),
        icon: if eff.mode == "paused" && health.backend.reachable {
            "paused".into()
        } else {
            health.tray.icon.clone()
        },
        color: icon_color.into(),
        tooltip: format_tooltip(health, &eff, policy, presence.as_ref(), now_ms),
        menu: build_menu_with_policy(
            Some(health),
            &eff,
            policy,
            autostart,
            presence.as_ref(),
            now_ms,
        ),
        generated_ms: health.generated_ms,
        presence,
    }
}

/// Save the settings page's changes beside `control_path`. The caller then
/// publishes presence, which hands them to the worker.
pub(crate) fn save_settings(
    control_path: &Path,
    patch: &serde_json::Value,
    now_ms: u64,
) -> Result<(ControlState, crate::policy::ModePolicy), String> {
    use crate::policy::ModePolicy;
    let before = ControlState::load(control_path, now_ms);
    let mut control = before.clone();
    let policy = ModePolicy::load_beside_control(control_path).patched(patch, &mut control)?;
    policy.save(&ModePolicy::path_beside_control(control_path))?;
    if control != before {
        control.save(control_path)?;
    }
    Ok((control, policy))
}

/// This computer's jobs, as the right-click menu shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LocalJobs {
    /// Name and running time of each running job, longest first.
    pub(crate) running: Vec<(String, Option<u64>)>,
    /// Jobs waiting that this computer could run. `None` when the server
    /// doesn't say.
    pub(crate) queued: Option<u64>,
}

/// Running jobs named in the menu before it says "and N more".
const MENU_JOBS: usize = 4;

impl LocalJobs {
    /// The rows that belong to the bound local worker.
    pub(crate) fn from_rows(
        rows: &[crate::dashboard::JobRow],
        worker: Option<&str>,
        queued: Option<u64>,
    ) -> Option<Self> {
        let worker = worker?;
        let mut running: Vec<_> = rows
            .iter()
            .filter(|r| r.state == "running" && r.worker.as_deref() == Some(worker))
            .map(|r| {
                let name = if r.label.is_empty() { &r.id } else { &r.label };
                let name = crate::clean_text(name).replace(['\n', '\t'], " ");
                (truncate_str(&name, 48), r.running_ms)
            })
            .collect();
        running.sort_by_key(|(_, ms)| std::cmp::Reverse(ms.unwrap_or(0)));
        Some(Self { running, queued })
    }
}

/// Put this computer's running and queued jobs under the status line.
pub(crate) fn add_local_jobs(state: &mut TrayState, jobs: &LocalJobs) {
    let Some(at) = state.menu.iter().position(|m| m.id == "status") else {
        return;
    };
    let queued = jobs
        .queued
        .map_or_else(String::new, |n| format!(" · {n} queued"));
    let mut items = vec![disabled_item(
        "local-jobs",
        format!("This computer: {} running{queued}", jobs.running.len()),
    )];
    for (name, ms) in jobs.running.iter().take(MENU_JOBS) {
        let span = ms.map_or_else(String::new, |ms| format!(" ({})", format_idle_span(ms)));
        items.push(disabled_item("local-job", format!("    {name}{span}")));
    }
    if jobs.running.len() > MENU_JOBS {
        items.push(disabled_item(
            "local-job",
            format!("    and {} more", jobs.running.len() - MENU_JOBS),
        ));
    }
    state.menu.splice(at + 1..at + 1, items);
}

pub(crate) fn add_update_notice(state: &mut TrayState, notice: &str) {
    if let Some(at) = state.menu.iter().position(|m| m.id == "status") {
        state
            .menu
            .insert(at + 1, disabled_item("update-status", notice.into()));
    }
}

/// The tray when no snapshot could be had at all.
pub(crate) fn unavailable(code: &str, generated_ms: u64) -> TrayState {
    let ver = env!("CARGO_PKG_VERSION");
    let ctrl = ControlState::default_full();
    let presence = probe_user_presence(&ctrl, generated_ms);
    TrayState {
        schema: TRAY_SCHEMA.into(),
        icon: "down".into(),
        color: "red".into(),
        tooltip: format!(
            "farmd {ver} — Can't reach farm ({})",
            truncate_str(code, 60)
        ),
        menu: build_menu(None, &ctrl, None, Some(&presence), generated_ms),
        generated_ms,
        presence: Some(presence),
    }
}

/// Where a platform adapter plugs in. One call per snapshot, and
/// the adapter draws the whole state rather than a diff, because a
/// tray that missed a transition should still be right.
#[allow(dead_code)] // driven by the adapter slice's event loop
pub(crate) trait Adapter {
    fn apply(&mut self, state: &TrayState) -> Result<(), String>;
    /// Wait up to `delay`, answering the platform; return an action id.
    fn wait(&mut self, delay: std::time::Duration) -> Option<String> {
        std::thread::sleep(delay);
        None
    }
}

/// The headless adapter tests and emulation drive: it records what
/// a real one would have drawn.
#[derive(Default)]
#[allow(dead_code)] // the adapter slice's emulation seam; tests drive it today
pub(crate) struct Headless {
    pub(crate) applied: Vec<TrayState>,
    pub(crate) waits: Vec<std::time::Duration>,
    pub(crate) quit: bool,
}

impl Adapter for Headless {
    fn apply(&mut self, state: &TrayState) -> Result<(), String> {
        self.applied.push(state.clone());
        Ok(())
    }
    fn wait(&mut self, delay: std::time::Duration) -> Option<String> {
        self.waits.push(delay);
        self.quit.then(|| "quit-tray".to_string())
    }
}

/// This platform's adapter, or the reason there isn't one. Callers
/// name this to the operator; nothing starts and draws nothing.
pub(crate) fn platform() -> Result<Box<dyn Adapter>, String> {
    #[cfg(windows)]
    {
        Ok(Box::new(crate::tray_windows::WindowsTray::new()?))
    }
    #[cfg(all(unix, not(windows)))]
    {
        Ok(Box::new(crate::tray_linux::LinuxTray::new()?))
    }
    #[cfg(not(any(windows, unix)))]
    Err("tray-platform-unimplemented: this build has no adapter".into())
}
/// A 16x16 farm tractor silhouette, scaled cleanly to `size` by `size` RGBA.
/// `B` is the tractor body in the state color (green running/Full, amber
/// Light/degraded, grey Paused/idle, red error/unreachable), `D` is dark
/// tires & exhaust stack, `H` is bright wheel hubs, and `.` is transparent.
const TRACTOR_16: [&[u8; 16]; 16] = [
    b"................",
    b"................",
    b"..BBBBBB........",
    b"..B....B...D....",
    b"..B....B...D....",
    b"..B....B...D....",
    b"..BBBBBBBBBBBB..",
    b"..BBBBBBBBBBBBB.",
    b"..BBBBBBBBBBBBB.",
    b"..DDDD.BBBBBBB..",
    b".DDDDDDBBBBBDD..",
    b".DDHHDD....DDDD.",
    b".DDHHDD....DHHD.",
    b".DDDDDD....DDDD.",
    b"..DDDD......DD..",
    b"................",
];

#[allow(dead_code)] // drawn by the adapter slice; tested today
pub(crate) fn icon_rgba(state: &TrayState, size: u32) -> Vec<u8> {
    let body = match state.color.as_str() {
        "amber" => [0xe3, 0x9b, 0x14, 0xff],
        "green" => [0x2e, 0xa0, 0x43, 0xff],
        "grey" => [0x8b, 0x94, 0x9e, 0xff],
        _ => [0xe0, 0x3e, 0x3e, 0xff],
    };
    let dark = [0x1c, 0x21, 0x28, 0xff];
    let hub = [0xe6, 0xed, 0xf3, 0xff];
    let size = size.clamp(8, 256);
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        let sy = ((y * 16) / size).min(15) as usize;
        for x in 0..size {
            let sx = ((x * 16) / size).min(15) as usize;
            let px = match TRACTOR_16[sy][sx] {
                b'B' => body,
                b'D' => dark,
                b'H' => hub,
                _ => [0, 0, 0, 0],
            };
            out.extend_from_slice(&px);
        }
    }
    out
}

/// Health's cadence lives in dashboard.rs; the tray counts sick
/// polls the same way rather than keeping a second schedule.
pub(crate) use crate::dashboard::POLL_FLOOR;

/// One tray process: poll, draw the whole state, sleep. Actions
/// arrive from the adapter between polls; quitting stops only this
/// process. `polls` bounds tests, `None` runs until quit.
#[cfg(test)]
pub(crate) fn run_loop(
    adapter: &mut dyn Adapter,
    poll: impl FnMut() -> Result<(TrayState, bool), String>,
    polls: Option<usize>,
) -> Result<(), String> {
    run_loop_opening(adapter, poll, polls, &mut || {})
}
#[cfg(test)]
pub(crate) fn run_loop_opening(
    adapter: &mut dyn Adapter,
    mut poll: impl FnMut() -> Result<(TrayState, bool), String>,
    polls: Option<usize>,
    open: &mut dyn FnMut(),
) -> Result<(), String> {
    run_loop_with_actions(adapter, &mut poll, polls, open, &mut |_| false)
}

pub(crate) fn run_loop_with_actions(
    adapter: &mut dyn Adapter,
    poll: &mut dyn FnMut() -> Result<(TrayState, bool), String>,
    polls: Option<usize>,
    open: &mut dyn FnMut(),
    on_action: &mut dyn FnMut(&str) -> bool,
) -> Result<(), String> {
    let mut sick = 0u32;
    let mut done = 0;
    loop {
        let (state, ok) = match poll() {
            Ok((s, busy)) => (s, Some(busy)),
            Err(_) => (
                unavailable(crate::dashboard::SNAPSHOT_FAILED, crate::now_ms()),
                None,
            ),
        };
        adapter.apply(&state)?;
        done += 1;
        if polls.is_some_and(|n| done >= n) {
            return Ok(());
        }
        let delay = match ok {
            Some(false) => {
                sick = 0;
                POLL_FLOOR
            }
            Some(true) => {
                let d = crate::dashboard::scaled_floor(sick + 1);
                sick += 1;
                d
            }
            None => {
                let d = crate::dashboard::failure_floor(sick);
                sick += 1;
                d
            }
        };
        // Actions happen at click time; the floor governs fetches.
        let until = std::time::Instant::now() + delay;
        let mut first = Some(delay);
        loop {
            let left = first.take().unwrap_or_else(|| {
                until
                    .checked_duration_since(std::time::Instant::now())
                    .unwrap_or_default()
            });
            if left.is_zero() {
                break;
            }
            match adapter.wait(left).as_deref() {
                Some("quit-tray") => return Ok(()),
                Some("open-dashboard") => open(),
                Some(other) => {
                    if on_action(other) {
                        // Control state changed; redraw immediately.
                        break;
                    }
                    continue;
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_retains_input_state_while_pause_now_requests_freezing() {
        let mut control = ControlState::default_full();
        let signals = MachinePresenceSignals {
            idle_ms: Some(0),
            ..MachinePresenceSignals::default()
        };
        let policy = crate::policy::ModePolicy::default();
        assert!(control.apply_action("drain-forever", 100));
        let snapshot = presence_snapshot_for_signals(signals, &control, &policy, 100);
        assert_eq!(snapshot.state, "present");
        assert_eq!(snapshot.budget_percent, 0);
        assert_eq!(snapshot.pause_kind, Some(PauseKind::Drain));
        assert_eq!(snapshot.budget_reason, "draining");
        assert!(control.apply_action("pause-1h", 200));
        let snapshot = presence_snapshot_for_signals(signals, &control, &policy, 200);
        assert_eq!(snapshot.state, "paused");
        assert_eq!(snapshot.pause_kind.unwrap_or_default(), PauseKind::Now);
        let approvals = PauseRequeues::Listed(vec!["job-1".into()]);
        assert!(approvals.valid() && approvals.permits("job-1") && !approvals.permits("job-2"));
        assert!(control.apply_action("resume", 300));
        assert_eq!(control.pause_kind, None);
    }

    fn tray(icon: &str) -> TrayState {
        let mut s = unavailable("backend-unreachable", 7);
        s.icon = icon.into();
        s.color = color(icon).into();
        s
    }

    #[test]
    fn red_means_broken_and_unknown_is_not_healthy() {
        assert_eq!(color("down"), "red");
        assert_eq!(color("degraded"), "amber");
        assert_eq!(color("busy"), "green");
        assert_eq!(color("idle"), "grey");
        // A word this build doesn't know is a snapshot it can't
        // interpret, so it doesn't get a reassuring colour.
        assert_eq!(color("CANARYicon"), "red");
        assert_eq!(color(""), "red");
    }

    #[test]
    fn the_menu_opens_the_dashboard_by_default_and_mutates_nothing() {
        let s = tray("busy");
        let ids: Vec<&str> = s
            .menu
            .iter()
            .map(|m| m.id.as_str())
            .filter(|id| *id != "presence")
            .collect();
        assert_eq!(
            ids,
            [
                "header",
                "status",
                "open-dashboard",
                "mode-full-now",
                "pause-1h",
                "pause-4h",
                "pause-forever",
                "drain-forever",
                "legend",
                "uninstall",
                "quit-tray",
            ]
        );
        assert!(
            !s.menu[0].enabled
                && s.menu[0].label.contains(env!("CARGO_PKG_VERSION"))
                && s.menu[0].label.contains("job farm client")
        );
        assert!(!s.menu[1].enabled && s.menu[1].label == "Farm now: Offline (can't reach farm)");
        let open_item = s.menu.iter().find(|m| m.id == "open-dashboard").unwrap();
        assert!(open_item.default && open_item.label == "Open farmd dashboard");
        let busy =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap();
        let live_full = state_with_control_and_presence(
            &busy.health,
            &ControlState::default_full(),
            Some(true),
            None,
            busy.health.generated_ms,
        );
        assert_eq!(live_full.menu[1].label, "Farm now: Full · 3 jobs");
        let active_pres = user_presence_for(
            Some(2_000),
            &ControlState::default_full(),
            busy.health.generated_ms,
        );
        let live_active = state_with_control_and_presence(
            &busy.health,
            &ControlState::default_full(),
            Some(true),
            Some(active_pres),
            busy.health.generated_ms,
        );
        assert_eq!(live_active.color, "amber");
        assert_eq!(
            live_active.menu[1].label,
            "Farm now: Light (you're active, input 2 s ago) · 3 jobs"
        );
        // The away choice lives in Settings, not beside the Pause items.
        assert!(!live_active
            .menu
            .iter()
            .any(|m| m.label.contains("When you're away")));
        let light = ControlState::from_mode("light", None, busy.health.generated_ms).unwrap();
        let live_light = state_with_control_and_presence(
            &busy.health,
            &light,
            Some(true),
            None,
            busy.health.generated_ms,
        );
        assert_eq!(live_light.color, "amber");
        assert_eq!(live_light.menu[1].label, "Farm now: Light · 3 jobs");
        assert!(
            live_light.tooltip.contains("3 jobs") && live_light.tooltip.contains("Farm now: Light"),
            "{}",
            live_light.tooltip
        );
        assert_eq!(s.menu.iter().filter(|m| m.default).count(), 1);
        let json = serde_json::to_string(&s).unwrap();
        for forbidden in ["http", "token", "veto", "cancel"] {
            assert!(!json.contains(forbidden), "{forbidden} in {json}");
        }
    }

    #[test]
    fn icons_are_tractors_in_the_state_colour() {
        for (icon, rgb) in [
            ("down", [0xe0, 0x3e, 0x3e]),
            ("degraded", [0xe3, 0x9b, 0x14]),
            ("busy", [0x2e, 0xa0, 0x43]),
            ("idle", [0x8b, 0x94, 0x9e]),
        ] {
            let px = icon_rgba(&tray(icon), 32);
            assert_eq!(px.len(), 32 * 32 * 4);
            // Corner is transparent.
            assert_eq!(&px[0..4], &[0, 0, 0, 0], "{icon} corner");
            // Tractor body pixel at (x=8, y=7) -> (16, 14) in 32x32 carries state colour.
            let body_at = (14 * 32 + 16) * 4;
            assert_eq!(&px[body_at..body_at + 3], &rgb, "{icon} body");
            assert_eq!(px[body_at + 3], 0xff);
        }
        // Absurd sizes clamp rather than allocating without bound.
        assert_eq!(icon_rgba(&tray("idle"), 0).len(), 8 * 8 * 4);
        assert_eq!(icon_rgba(&tray("idle"), u32::MAX).len(), 256 * 256 * 4);
    }

    #[test]
    fn the_headless_adapter_records_and_the_platform_refuses_by_name() {
        let mut a = Headless::default();
        a.apply(&tray("idle")).unwrap();
        a.apply(&tray("down")).unwrap();
        assert_eq!(
            a.applied
                .iter()
                .map(|s| s.color.as_str())
                .collect::<Vec<_>>(),
            ["grey", "red"]
        );
        // No session bus in tests: a named refusal, never a crash.
        // Windows has no bus to be without, and creating a real
        // tray isn't something a test should do to a runner that
        // may not have a shell, so this half is Unix-only.
        #[cfg(unix)]
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            assert!(platform()
                .err()
                .unwrap()
                .starts_with("tray-no-session-bus:"));
        }
    }
    #[test]
    fn loop_backs_off_recovers_and_quits() {
        let mut a = Headless::default();
        let mut n = 0;
        run_loop(
            &mut a,
            || {
                n += 1;
                if n == 3 {
                    Ok((tray("busy"), false))
                } else {
                    Err("x".into())
                }
            },
            Some(4),
        )
        .unwrap();
        assert_eq!(
            a.applied
                .iter()
                .map(|s| s.color.as_str())
                .collect::<Vec<_>>(),
            ["red", "red", "green", "red"]
        );
        assert_eq!(
            a.waits.iter().map(|d| d.as_secs()).collect::<Vec<_>>(),
            [5, 10, 5]
        );
        let mut a = Headless {
            quit: true,
            ..Default::default()
        };
        run_loop(&mut a, || Ok((tray("idle"), false)), None).unwrap();
        assert_eq!(a.applied.len(), 1);
    }

    #[test]
    fn local_running_jobs_make_a_full_tray_green() {
        let mut health =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap()
                .health;
        health.tray.icon = "idle".into();
        health.jobs.as_mut().unwrap().by_state.running = 0;
        apply_local_running_count(&mut health, 4);
        let state =
            state_with_control_and_presence(&health, &ControlState::default_full(), None, None, 0);
        assert_eq!(state.color, "green");
        assert!(state.tooltip.contains("4 jobs"));
    }

    #[test]
    fn degraded_summary_keeps_the_scoped_count_and_health_notice() {
        let mut health =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap()
                .health;
        health.tray.icon = "degraded".into();
        health.problems.push(crate::health::Problem {
            code: "workers-stale".into(),
            severity: "degraded".into(),
            detail: String::new(),
        });
        apply_local_running_count(&mut health, 4);
        assert_eq!(health.tray.icon, "degraded");
        assert!(health.tray.summary.contains("running 4 jobs"));
        assert!(health.tray.summary.contains("workers-stale"));
        let scoped_count = health.jobs.as_ref().unwrap().by_state.running;
        apply_running_summary(&mut health, 7, true);
        assert!(health
            .tray
            .summary
            .contains("running 7 jobs across the farm"));
        assert_eq!(health.jobs.unwrap().by_state.running, scoped_count);
    }

    #[test]
    fn full_now_keeps_away_policy_and_expires_before_next_presence_session() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-full-now-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let path = dir.join("control.json");
        let policy = crate::policy::ModePolicy {
            away_after_mins: 7,
            ..Default::default()
        };
        std::fs::create_dir_all(&dir).unwrap();
        policy.save(&dir.join("policy.json")).unwrap();
        let present = MachinePresenceSignals {
            idle_ms: Some(0),
            ..Default::default()
        };
        let initial = 1000;
        let mut ctrl = ControlState::from_mode("light", None, initial).unwrap();
        assert!(ctrl.request_full_now(present, &policy, initial));
        ctrl.save(&path).unwrap();
        let active = publish_presence_with_signals(&path, &ctrl, present, initial).unwrap();
        assert_eq!(active.effective_mode.as_deref(), Some("full"));
        assert_eq!(active.mode, "light");
        let observed = user_presence_from_snapshot(&active, &ctrl, &policy, initial);
        let health =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap()
                .health;
        let tray = state_with_control_policy_and_presence(
            &health,
            &ctrl,
            &policy,
            None,
            Some(observed),
            initial,
        );
        assert_eq!(tray.color, "green");
        assert!(tray
            .tooltip
            .contains("Full (your override, until you're away 7 min)"));
        assert!(tray.menu.iter().any(|item| {
            item.id == "mode-full-now"
                && item.label
                    == format!(
                        "✓ Full now: {} CPUs / 48 GB (until you're away 7 min)",
                        policy.full.cpus
                    )
        }));
        let away_at = initial + policy.away_threshold_ms();
        let away = MachinePresenceSignals {
            idle_ms: Some(policy.away_threshold_ms()),
            ..Default::default()
        };
        let expired = publish_presence_with_signals(&path, &ctrl, away, away_at).unwrap();
        assert_eq!(expired.effective_mode.as_deref(), Some("light"));
        assert_eq!(expired.full_now_since_ms, None);
        let persisted = ControlState::load(&path, away_at + 1);
        assert_eq!(persisted.full_now_since_ms, None);
        let back = publish_presence_with_signals(&path, &persisted, present, away_at + 1).unwrap();
        assert_eq!(back.effective_mode.as_deref(), Some("light"));
        let transitions = std::fs::read_to_string(dir.join("mode-transitions.jsonl")).unwrap();
        assert!(transitions.contains("full-now-override-start"));
        assert!(transitions.contains("full-now-override-clear"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_menu_names_this_computers_jobs_and_nobody_elses() {
        let row = |id: &str, state: &str, worker: &str, ms: u64| crate::dashboard::JobRow {
            id: id.into(),
            label: format!("label {id}"),
            state: state.into(),
            worker: Some(worker.into()),
            running_ms: Some(ms),
            ..Default::default()
        };
        let mut rows = vec![
            row("a", "running", "mine", 90_000),
            row("b", "running", "mine", 7_200_000),
            row("x", "running", "theirs", 1),
            row("q", "queued", "mine", 0),
        ];
        assert_eq!(LocalJobs::from_rows(&rows, None, None), None);
        let jobs = LocalJobs::from_rows(&rows, Some("mine"), Some(3)).unwrap();
        let mut state = tray("busy");
        add_local_jobs(&mut state, &jobs);
        let labels: Vec<&str> = state.menu[1..6].iter().map(|m| m.label.as_str()).collect();
        assert_eq!(
            labels[1..],
            [
                "This computer: 2 running · 3 queued",
                "    label b (2 h)",
                "    label a (1 min)",
                "Open farmd dashboard",
            ]
        );
        assert!(state.menu[2..5].iter().all(|m| !m.enabled && !m.default));

        for i in 0..5 {
            rows.push(row(&format!("n{i}"), "running", "mine", 10));
        }
        let mut state = tray("busy");
        let jobs = LocalJobs::from_rows(&rows, Some("mine"), None).unwrap();
        add_local_jobs(&mut state, &jobs);
        assert_eq!(state.menu[2].label, "This computer: 7 running");
        assert_eq!(state.menu[7].label, "    and 3 more");
    }

    #[test]
    fn settings_for_away_and_present_reach_the_tray_and_older_workers() {
        let full = ControlState::default_full();
        let mut policy = crate::policy::ModePolicy {
            when_away: Share::Light,
            when_present: Share::Full,
            ..Default::default()
        };
        let snap = |policy: &crate::policy::ModePolicy, idle| {
            presence_snapshot_for_machine(Some(idle), false, &full, policy, 1)
        };
        let here = snap(&policy, 0);
        assert_eq!(here.effective_mode.as_deref(), Some("full"));
        assert_eq!((here.mode.as_str(), here.budget_percent), ("full", 100));
        let away = snap(&policy, 3_600_000);
        assert_eq!(away.effective_mode.as_deref(), Some("light"));
        // An older worker reads `mode` and would otherwise go to Full.
        assert_eq!((away.mode.as_str(), away.budget_percent), ("light", 50));

        policy.when_present = Share::None;
        let held = snap(&policy, 0);
        assert_eq!(held.effective_mode.as_deref(), Some("none"));
        assert_eq!((held.mode.as_str(), held.budget_percent), ("full", 0));
        let presence = user_presence_for_policy(Some(0), &full, &policy, 1);
        assert!(presence.label.ends_with("foreground farm jobs are paused"));
        assert_eq!(
            current_share(&full, &policy, Some(&presence)).label(),
            "Foreground paused"
        );
    }

    #[test]
    fn full_now_does_not_arm_offline_or_resume_a_pause() {
        let policy = crate::policy::ModePolicy::default();
        let mut ctrl = ControlState::default_full();
        assert!(!ctrl.request_full_now(MachinePresenceSignals::default(), &policy, 1));
        assert!(ctrl.apply_action("pause-forever", 2));
        let input = MachinePresenceSignals {
            idle_ms: Some(0),
            ..Default::default()
        };
        assert!(!ctrl.request_full_now(input, &policy, 3));
        assert_eq!(ctrl.mode, "paused");
    }

    #[test]
    fn mode_log_records_ceilings_even_when_effective_mode_stays_light() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-transition-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        let control_path = dir.join("control.json");
        let active = MachinePresenceSignals {
            idle_ms: Some(0),
            ..Default::default()
        };
        let mut control = ControlState::default_full();
        publish_presence_with_signals(&control_path, &control, active, 1).unwrap();
        publish_presence_with_signals(&control_path, &control, active, 2).unwrap();
        control.apply_action("mode-light", 3);
        publish_presence_with_signals(&control_path, &control, active, 3).unwrap();
        let data = std::fs::read_to_string(dir.join("mode-transitions.jsonl")).unwrap();
        let rows: Vec<serde_json::Value> = data
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["from_mode"], "unknown");
        assert_eq!(rows[1]["from_ceiling"], "full");
        assert_eq!(rows[1]["to_ceiling"], "light");
        assert_eq!(rows[1]["to_mode"], "light");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn user_presence_and_top_level_pause_checkmarks() {
        let now = 1_797_798_000_000u64;
        let full = ControlState::default_full();
        let active = user_presence_for(Some(2_000), &full, now);
        assert_eq!(active.state, "active");
        assert!(active.label.contains("You: active, input 2 s ago"));
        assert!(active.label.contains("farm gets Light"));

        let idle = user_presence_for(Some(14 * 60_000), &full, now);
        assert_eq!(idle.state, "idle");
        assert!(idle.label.contains("You: away 14 min"));
        assert!(idle.label.contains("farm gets Full"));

        let mut paused = ControlState::default_full();
        assert!(paused.apply_action("pause-1h", now));
        let p_pres = user_presence_for(Some(1_000), &paused, now);
        assert!(p_pres.label.contains("farm is Paused"));
        let busy =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap();
        let menu = build_menu(Some(&busy.health), &paused, Some(true), Some(&p_pres), now);
        assert!(menu
            .iter()
            .any(|m| m.id == "status" && !m.enabled && m.label.contains("Farm now: Paused")));
        assert!(menu.iter().any(|m| m.id == "legend" && !m.enabled));
        assert!(!menu.iter().any(|m| m.id == "refresh"));
        assert!(menu
            .iter()
            .any(|m| m.id == "pause-1h" && m.label == "✓ Pause now for 1 hour"));
        assert!(menu
            .iter()
            .any(|m| m.id == "pause-4h" && m.label == "Pause now for 4 hours"));
        assert!(paused.mode_label(now).starts_with("Paused"));

        let idle_menu = build_menu(Some(&busy.health), &full, Some(true), Some(&idle), now);
        let status_row = idle_menu.iter().find(|m| m.id == "status").unwrap();
        assert_eq!(
            status_row.label,
            "Farm now: Full (you're away 14 min) · 3 jobs"
        );

        // Machine-wide presence (Windows fast user switching): when another
        // interactive session owns the physical console, treat as active/Light
        // even if this disconnected session has been idle for hours.
        assert!(!crate::win32::console_owned_by_other_session(Some(1), 1));
        assert!(crate::win32::console_owned_by_other_session(Some(1), 2));
        assert!(!crate::win32::console_owned_by_other_session(
            Some(1),
            0xFFFF_FFFF
        ));
        let pol = crate::policy::ModePolicy::default();
        let switched_pres = user_presence_for_machine(Some(3 * 3_600_000), true, &full, &pol, now);
        assert_eq!(switched_pres.state, "active");
        assert!(switched_pres.other_user_at_console);
        assert!(switched_pres
            .label
            .contains("Another user is active at this PC"));
        let switched_snap =
            presence_snapshot_for_machine(Some(3 * 3_600_000), true, &full, &pol, now);
        assert_eq!(switched_snap.state, "present");
        assert_eq!(switched_snap.effective_mode.as_deref(), Some("light"));
        assert!(switched_snap.other_user_at_console);
        let switched_menu = build_menu(
            Some(&busy.health),
            &full,
            Some(true),
            Some(&switched_pres),
            now,
        );
        let switched_status = switched_menu.iter().find(|m| m.id == "status").unwrap();
        assert_eq!(
            switched_status.label,
            "Farm now: Light (another user is active at this PC) · 3 jobs"
        );

        // Secondary presence signals: full-screen D3D game and non-farm GPU 3D usage
        // (controller gaming with zero keyboard/mouse motion).
        assert!(!crate::win32::fullscreen_state_is_active(2)); // QUNS_BUSY
        assert!(!crate::win32::fullscreen_state_is_active(4)); // QUNS_PRESENTATION_MODE
        assert!(crate::win32::fullscreen_state_is_active(3)); // QUNS_RUNNING_D3D_FULL_SCREEN
        assert!(!crate::win32::fullscreen_state_is_active(5)); // QUNS_ACCEPTS_NOTIFICATIONS
        assert!(crate::win32::is_farm_or_wsl_image("vmmemWSL"));
        assert!(crate::win32::is_farm_or_wsl_image("vmwp.exe"));
        assert!(crate::win32::is_farm_or_wsl_image(r"C:\farmd\farmd.exe"));
        assert!(!crate::win32::is_farm_or_wsl_image("game.exe"));
        let gpu_sum = crate::win32::sum_non_farm_gpu_3d_utilization(
            &[
                ("pid_900_luid_0x0_phys_0_eng_0_engtype_3D", 85.0), // excluded WSL vmmem
                ("pid_4200_luid_0x0_phys_0_eng_0_engtype_3D", 48.2), // desktop game
                ("pid_100_luid_0x0_phys_0_eng_0_engtype_3D", 1.1),  // dwm
            ],
            &[900],
        );
        assert_eq!(gpu_sum, 49);
        let fs_pres = user_presence_for_signals(
            MachinePresenceSignals {
                idle_ms: Some(30 * 60_000),
                other_user_at_console: false,
                fullscreen_app_active: true,
                non_farm_gpu_3d_percent: Some(0),
                no_active_session: false,
            },
            &full,
            &pol,
            now,
        );
        assert_eq!(fs_pres.state, "active");
        assert!(fs_pres.label.contains("Full-screen app or game active"));

        let gpu_pres = user_presence_for_signals(
            MachinePresenceSignals {
                idle_ms: Some(30 * 60_000),
                other_user_at_console: false,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: Some(49),
                no_active_session: false,
            },
            &full,
            &pol,
            now,
        );
        assert_eq!(gpu_pres.state, "active");
        assert!(gpu_pres.label.contains("Desktop GPU in use (49% 3D)"));
        let gpu_snap = presence_snapshot_for_signals(
            MachinePresenceSignals {
                idle_ms: Some(30 * 60_000),
                other_user_at_console: false,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: Some(49),
                no_active_session: false,
            },
            &full,
            &pol,
            now,
        );
        assert_eq!(gpu_snap.effective_mode.as_deref(), Some("light"));
    }
}
