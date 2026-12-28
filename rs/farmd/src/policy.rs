//! Two-layer resource policy, presence threshold, `.wslconfig` host layer,
//! live `farm.slice` enforcement, and per-job GPU/cgroup freeze-thaw control.
//!
//! All policy defaults, parsing, validation, and duty-cycle math live here
//! (cross-platform, pure Rust) so Windows tray/dashboard, Linux tray/dashboard,
//! CLI (`farmd config get/set`, `farmd mode`), and the Linux/WSL worker share
//! one exact source of truth.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) const POLICY_SCHEMA: &str = "farmd/mode-policy/v1";
pub(crate) const DEFAULT_AWAY_AFTER_MINS: u32 = 10;
pub(crate) const DEFAULT_DOWNSHIFT_GRACE_SECS: u64 = 60;
pub(crate) const DEFAULT_GPU_DUTY_CYCLE_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PauseBehavior {
    #[default]
    Freeze,
    Requeue,
}

/// How much foreground farm work may use, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Share {
    /// Foreground jobs are held; background jobs continue.
    None,
    Light,
    Full,
}

impl Share {
    pub(crate) fn mode(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Light => "light",
            Self::Full => "full",
        }
    }

    /// The word shown for this share in the tray and the dashboard.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::None => "Foreground paused",
            Self::Light => "Light",
            Self::Full => "Full",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "light" => Some(Self::Light),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

fn share_full() -> Share {
    Share::Full
}
fn share_light() -> Share {
    Share::Light
}

/// Per-mode resource caps for the live farm layer (`farm.slice` + GPU jobs).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ModeLimits {
    /// Max logical CPUs for farm work (0 = frozen/no jobs).
    pub(crate) cpus: u32,
    /// Max RAM in GiB for `farm.slice` (0 = frozen/no jobs).
    pub(crate) memory_gb: u32,
    /// Max GPU VRAM in GiB that a farm job may hold in this mode.
    pub(crate) gpu_memory_gb: u32,
    /// GPU compute duty cycle 0..=100% (0 = GPU jobs frozen, 100 = unthrottled).
    pub(crate) gpu_compute_percent: u8,
}

/// Complete operator policy for presence detection, mode caps, and down-shift
/// grace periods. Stored in `policy.json` beside `control.json` and mirrored
/// inside `presence.json` so a WSL worker picks up edits live within seconds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ModePolicy {
    #[serde(default = "default_policy_schema")]
    pub(crate) schema: String,
    /// Minutes without keyboard/mouse input before returning from Light to Full.
    #[serde(default = "default_away_after_mins")]
    pub(crate) away_after_mins: u32,
    /// Seconds to keep an over-limit job frozen on down-shift before killing &
    /// requeuing it. Switching back within this grace thaws cleanly.
    #[serde(default = "default_downshift_grace_secs")]
    pub(crate) downshift_grace_secs: u64,
    /// Period (ms) for cgroup freeze/thaw GPU compute duty cycling when
    /// `0 < gpu_compute_percent < 100`.
    #[serde(default = "default_gpu_duty_cycle_ms")]
    pub(crate) gpu_duty_cycle_ms: u64,
    /// Share while nobody uses this computer: `full` or `light`.
    #[serde(default = "share_full")]
    pub(crate) when_away: Share,
    /// Share while somebody uses it: `full`, `light`, or `none`.
    #[serde(default = "share_light")]
    pub(crate) when_present: Share,
    /// Hold low-memory background jobs to the foreground limits too. Off by
    /// default: they run at the lowest priority with their own memory cap.
    #[serde(default)]
    pub(crate) bound_background_by_foreground: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pause_by_class: BTreeMap<String, PauseBehavior>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pause_by_profile: BTreeMap<String, PauseBehavior>,
    #[serde(default = "ModeLimits::default_full")]
    pub(crate) full: ModeLimits,
    #[serde(default = "ModeLimits::default_light")]
    pub(crate) light: ModeLimits,
    #[serde(default = "ModeLimits::default_paused")]
    pub(crate) paused: ModeLimits,
}

fn default_policy_schema() -> String {
    POLICY_SCHEMA.into()
}
fn default_away_after_mins() -> u32 {
    DEFAULT_AWAY_AFTER_MINS
}
fn default_downshift_grace_secs() -> u64 {
    DEFAULT_DOWNSHIFT_GRACE_SECS
}
fn default_gpu_duty_cycle_ms() -> u64 {
    DEFAULT_GPU_DUTY_CYCLE_MS
}

/// CPUs in the Full default before 0.65.0, on any machine.
const OLD_DEFAULT_FULL_CPUS: u32 = 12;

fn all_cpus() -> u32 {
    std::thread::available_parallelism().map_or(OLD_DEFAULT_FULL_CPUS, |n| {
        u32::try_from(n.get()).unwrap_or(1024).min(1024)
    })
}

impl ModeLimits {
    /// Full offers every CPU. Local work keeps the upper hand through CPU
    /// weight, not through CPUs left idle.
    pub(crate) fn default_full() -> Self {
        Self {
            cpus: all_cpus(),
            memory_gb: 48,
            gpu_memory_gb: 14,
            gpu_compute_percent: 100,
        }
    }

    pub(crate) fn default_light() -> Self {
        Self {
            cpus: 6,
            memory_gb: 24,
            gpu_memory_gb: 4,
            gpu_compute_percent: 0,
        }
    }

    pub(crate) fn default_paused() -> Self {
        Self {
            cpus: 0,
            memory_gb: 0,
            gpu_memory_gb: 0,
            gpu_compute_percent: 0,
        }
    }
}

impl Default for ModePolicy {
    fn default() -> Self {
        Self {
            schema: POLICY_SCHEMA.into(),
            away_after_mins: DEFAULT_AWAY_AFTER_MINS,
            downshift_grace_secs: DEFAULT_DOWNSHIFT_GRACE_SECS,
            gpu_duty_cycle_ms: DEFAULT_GPU_DUTY_CYCLE_MS,
            when_away: Share::Full,
            when_present: Share::Light,
            bound_background_by_foreground: false,
            pause_by_class: BTreeMap::new(),
            pause_by_profile: BTreeMap::new(),
            full: ModeLimits::default_full(),
            light: ModeLimits::default_light(),
            paused: ModeLimits::default_paused(),
        }
    }
}

impl ModePolicy {
    pub(crate) fn pause_behavior(&self, class: &str, profile: &str) -> PauseBehavior {
        self.pause_by_profile
            .get(profile)
            .or_else(|| self.pause_by_class.get(class))
            .copied()
            .unwrap_or_default()
    }

    /// These settings as they act under a `control.json` mode.
    pub(crate) fn under_control(mut self, control_mode: &str) -> Self {
        let mode = if control_mode == "light" {
            "light"
        } else {
            "full"
        };
        self.when_away = self.share_for(mode, "idle");
        self.when_present = self.share_for(mode, "present");
        self
    }

    /// Apply the settings page's changes, leaving what it doesn't show alone.
    /// The page showed the settings with any `light` cap applied, so saving
    /// them takes over from that cap.
    pub(crate) fn patched(
        self,
        patch: &serde_json::Value,
        control: &mut crate::tray::ControlState,
    ) -> Result<Self, String> {
        let fields = patch.as_object().ok_or("settings must be an object")?;
        let mut merged =
            serde_json::to_value(self.under_control(&control.mode)).map_err(|e| e.to_string())?;
        for (key, value) in fields {
            merged[key.as_str()] = value.clone();
        }
        let mut policy: Self =
            serde_json::from_value(merged).map_err(|e| format!("bad settings: {e}"))?;
        policy.validate()?;
        if control.mode == "light" {
            control.mode = "full".into();
        }
        Ok(policy)
    }

    /// The one rule that turns the owner's settings and live presence into a
    /// share. `control_mode` is the tray's `control.json` mode, where `light`
    /// (from `farmd mode light`, or an install older than these settings) caps
    /// the result. An unknown presence never gets more than Light.
    pub(crate) fn share_for(&self, control_mode: &str, presence: &str) -> Share {
        let share = match presence {
            "idle" => self.when_away,
            "present" | "active" => self.when_present,
            _ => self.when_present.min(Share::Light),
        };
        if control_mode == "light" {
            share.min(Share::Light)
        } else {
            share
        }
    }

    pub(crate) fn away_threshold_ms(&self) -> u64 {
        u64::from(self.away_after_mins.clamp(1, 240)) * 60_000
    }

    #[allow(dead_code)]
    pub(crate) fn limits_for(&self, effective_mode: &str) -> &ModeLimits {
        match effective_mode {
            "full" => &self.full,
            "light" => &self.light,
            _ => &self.paused,
        }
    }

    pub(crate) fn validate(&mut self) -> Result<(), String> {
        self.schema = POLICY_SCHEMA.into();
        if self.when_away == Share::None {
            return Err("when_away must be full or light (pause the farm to stop it)".into());
        }
        if self.away_after_mins == 0 || self.away_after_mins > 240 {
            return Err("away_after_mins must be between 1 and 240 minutes".into());
        }
        if self.downshift_grace_secs > 3600 {
            return Err("downshift_grace_secs must be between 0 and 3600 seconds".into());
        }
        if self.gpu_duty_cycle_ms < 200 || self.gpu_duty_cycle_ms > 30_000 {
            return Err("gpu_duty_cycle_ms must be between 200 and 30000 ms".into());
        }
        for (name, m) in [("full", &self.full), ("light", &self.light)] {
            if m.cpus > 1024 {
                return Err(format!("{name}.cpus out of range (0..=1024)"));
            }
            if m.memory_gb > 4096 {
                return Err(format!("{name}.memory_gb out of range (0..=4096)"));
            }
            if m.gpu_memory_gb > 1024 {
                return Err(format!("{name}.gpu_memory_gb out of range (0..=1024)"));
            }
            if m.gpu_compute_percent > 100 {
                return Err(format!("{name}.gpu_compute_percent must be 0..=100"));
            }
        }
        self.paused = ModeLimits::default_paused();
        if self
            .pause_by_class
            .keys()
            .any(|c| !crate::CLASSES.contains(&c.as_str()))
            || self.pause_by_profile.len() > 64
            || self
                .pause_by_profile
                .keys()
                .any(|name| !crate::safe_id(name))
        {
            return Err(
                "pause policy needs known classes and at most 64 valid profile names".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn path_beside_control(control_path: &Path) -> PathBuf {
        control_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("policy.json")
    }

    pub(crate) fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut parsed) = serde_json::from_str::<Self>(&text) else {
            return Self::default();
        };
        // Earlier versions saved their 12-CPU default with every other
        // setting. A file from one of them that still holds exactly that
        // default never chose it, so it follows the new default.
        let old_default = ModeLimits {
            cpus: OLD_DEFAULT_FULL_CPUS,
            ..ModeLimits::default_full()
        };
        if parsed.full == old_default && !text.contains("\"when_present\"") {
            parsed.full = ModeLimits::default_full();
        }
        if parsed.validate().is_err() {
            return Self::default();
        }
        parsed
    }

    pub(crate) fn load_beside_control(control_path: &Path) -> Self {
        Self::load(&Self::path_beside_control(control_path))
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let mut copy = self.clone();
        copy.validate()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("policy save {}: {e}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(&copy).unwrap() + "\n";
        std::fs::write(&tmp, body).map_err(|e| format!("policy write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("policy rename {}: {e}", path.display()))
    }

    /// Look up one dotted setting key for `farmd config get`.
    pub(crate) fn get_key(&self, key: &str) -> Option<serde_json::Value> {
        use serde_json::json;
        match key {
            "away_after_mins" => Some(json!(self.away_after_mins)),
            "downshift_grace_secs" => Some(json!(self.downshift_grace_secs)),
            "gpu_duty_cycle_ms" => Some(json!(self.gpu_duty_cycle_ms)),
            "when_away" => Some(json!(self.when_away)),
            "when_present" => Some(json!(self.when_present)),
            "background.bound_by_foreground" => Some(json!(self.bound_background_by_foreground)),
            "full.cpus" => Some(json!(self.full.cpus)),
            "full.memory_gb" => Some(json!(self.full.memory_gb)),
            "full.gpu_memory_gb" => Some(json!(self.full.gpu_memory_gb)),
            "full.gpu_compute_percent" => Some(json!(self.full.gpu_compute_percent)),
            "light.cpus" => Some(json!(self.light.cpus)),
            "light.memory_gb" => Some(json!(self.light.memory_gb)),
            "light.gpu_memory_gb" => Some(json!(self.light.gpu_memory_gb)),
            "light.gpu_compute_percent" => Some(json!(self.light.gpu_compute_percent)),
            "paused.cpus" => Some(json!(self.paused.cpus)),
            "paused.memory_gb" => Some(json!(self.paused.memory_gb)),
            "paused.gpu_memory_gb" => Some(json!(self.paused.gpu_memory_gb)),
            "paused.gpu_compute_percent" => Some(json!(self.paused.gpu_compute_percent)),
            key if key.starts_with("pause.class.") => {
                self.pause_by_class.get(&key[12..]).map(|v| json!(v))
            }
            key if key.starts_with("pause.profile.") => {
                self.pause_by_profile.get(&key[14..]).map(|v| json!(v))
            }
            _ => None,
        }
    }

    /// Mutate one dotted setting key for `farmd config set`.
    pub(crate) fn set_key(&mut self, key: &str, value: &str) -> Result<(), String> {
        if let Some((name, policies)) = key
            .strip_prefix("pause.class.")
            .map(|name| (name, &mut self.pause_by_class))
            .or_else(|| {
                key.strip_prefix("pause.profile.")
                    .map(|name| (name, &mut self.pause_by_profile))
            })
        {
            let behavior = match value {
                "freeze" => PauseBehavior::Freeze,
                "requeue" => PauseBehavior::Requeue,
                _ => return Err("pause behavior must be freeze or requeue".into()),
            };
            policies.insert(name.into(), behavior);
            return self.validate();
        }
        match key {
            "when_away" | "when_present" => {
                let share = Share::parse(value.trim()).ok_or_else(|| {
                    format!(
                        "{key} must be full, light{}",
                        if key == "when_present" {
                            ", or none"
                        } else {
                            ""
                        }
                    )
                })?;
                if key == "when_away" {
                    self.when_away = share;
                } else {
                    self.when_present = share;
                }
                return self.validate();
            }
            "background.bound_by_foreground" => {
                self.bound_background_by_foreground = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("{key} must be true or false"))?;
                return self.validate();
            }
            _ => {}
        }
        let parse_u32 = || {
            value
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("invalid integer for {key}: {value:?}"))
        };
        let parse_u64 = || {
            value
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("invalid integer for {key}: {value:?}"))
        };
        let parse_u8 = || {
            value
                .trim()
                .parse::<u8>()
                .map_err(|_| format!("invalid percentage (0..=100) for {key}: {value:?}"))
        };
        match key {
            "away_after_mins" => self.away_after_mins = parse_u32()?,
            "downshift_grace_secs" => self.downshift_grace_secs = parse_u64()?,
            "gpu_duty_cycle_ms" => self.gpu_duty_cycle_ms = parse_u64()?,
            "full.cpus" => self.full.cpus = parse_u32()?,
            "full.memory_gb" => self.full.memory_gb = parse_u32()?,
            "full.gpu_memory_gb" => self.full.gpu_memory_gb = parse_u32()?,
            "full.gpu_compute_percent" => self.full.gpu_compute_percent = parse_u8()?,
            "light.cpus" => self.light.cpus = parse_u32()?,
            "light.memory_gb" => self.light.memory_gb = parse_u32()?,
            "light.gpu_memory_gb" => self.light.gpu_memory_gb = parse_u32()?,
            "light.gpu_compute_percent" => self.light.gpu_compute_percent = parse_u8()?,
            _ => {
                return Err(format!(
                    "unknown config key {key:?} (valid: when_away, when_present, \
                     background.bound_by_foreground, away_after_mins, downshift_grace_secs, \
                     gpu_duty_cycle_ms, full.cpus, full.memory_gb, full.gpu_memory_gb, \
                     full.gpu_compute_percent, light.cpus, light.memory_gb, light.gpu_memory_gb, \
                     light.gpu_compute_percent, wsl.processors, wsl.memory_gb)"
                ));
            }
        }
        self.validate()
    }
}

/// Dev-agent reserve left outside farm limits for a given host/WSL budget.
pub(crate) fn dev_agent_reserve(
    wsl_cpus: u32,
    wsl_memory_gb: u32,
    limits: &ModeLimits,
) -> (u32, u32) {
    (
        wsl_cpus.saturating_sub(limits.cpus),
        wsl_memory_gb.saturating_sub(limits.memory_gb),
    )
}

/// Mode transition log entry written to `mode-transitions.jsonl` beside `control.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ModeTransition {
    pub(crate) ts_ms: u64,
    pub(crate) from_mode: String,
    pub(crate) to_mode: String,
    pub(crate) from_ceiling: Option<String>,
    pub(crate) to_ceiling: String,
    pub(crate) reason: String,
    pub(crate) idle_secs: Option<u64>,
}

pub(crate) fn append_mode_transition(control_path: &Path, ev: &impl Serialize) {
    let Some(dir) = control_path.parent() else {
        return;
    };
    let path = dir.join("mode-transitions.jsonl");
    let Ok(mut line) = serde_json::to_vec(ev) else {
        return;
    };
    line.push(b'\n');
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(&line);
    }
}

/// Host layer (Windows -> WSL VM) view of `%USERPROFILE%\.wslconfig`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct WslConfigSummary {
    pub(crate) path: Option<String>,
    pub(crate) exists: bool,
    pub(crate) processors: Option<u32>,
    pub(crate) memory_gb: Option<u32>,
}

pub(crate) fn default_wslconfig_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join(".wslconfig"))
    }
    #[cfg(not(windows))]
    {
        if let Ok(explicit) = std::env::var("FARMD_WSLCONFIG") {
            let p = PathBuf::from(explicit);
            if !p.as_os_str().is_empty() {
                return Some(p);
            }
        }
        // In WSL2, look for a readable Windows user profile `.wslconfig`.
        if let Ok(entries) = std::fs::read_dir("/mnt/c/Users") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if matches!(
                    s.as_ref(),
                    "Public" | "Default" | "Default User" | "All Users"
                ) {
                    continue;
                }
                let candidate = entry.path().join(".wslconfig");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

fn parse_wsl_memory_gb(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_uppercase();
    if let Some(gb) = s.strip_suffix("GB").or_else(|| s.strip_suffix('G')) {
        return gb.trim().parse::<u32>().ok();
    }
    if let Some(mb) = s.strip_suffix("MB").or_else(|| s.strip_suffix('M')) {
        return mb.trim().parse::<u32>().ok().map(|m| m / 1024);
    }
    if let Some(tb) = s.strip_suffix("TB").or_else(|| s.strip_suffix('T')) {
        return tb.trim().parse::<u32>().ok().map(|t| t * 1024);
    }
    s.parse::<u32>().ok()
}

pub(crate) fn parse_wslconfig(text: &str) -> (Option<u32>, Option<u32>) {
    let mut in_wsl2 = false;
    let mut processors = None;
    let mut memory_gb = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_wsl2 = line[1..line.len() - 1].trim().eq_ignore_ascii_case("wsl2");
            continue;
        }
        if !in_wsl2 {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.split('#').next().unwrap_or(v).trim();
            match key.as_str() {
                "processors" => processors = val.parse::<u32>().ok(),
                "memory" => memory_gb = parse_wsl_memory_gb(val),
                _ => {}
            }
        }
    }
    (processors, memory_gb)
}

/// Update `processors=` and/or `memory=` inside `[wsl2]` of `.wslconfig`,
/// preserving all comments, formatting, and unrelated keys/sections verbatim.
pub(crate) fn update_wslconfig(
    existing: &str,
    processors: Option<u32>,
    memory_gb: Option<u32>,
) -> Result<String, String> {
    if let Some(p) = processors {
        if p == 0 || p > 1024 {
            return Err("wsl.processors must be between 1 and 1024".into());
        }
    }
    if let Some(m) = memory_gb {
        if m == 0 || m > 4096 {
            return Err("wsl.memory_gb must be between 1 and 4096".into());
        }
    }
    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out: Vec<String> = Vec::new();
    let mut in_wsl2 = false;
    let mut saw_wsl2 = false;
    let mut wrote_proc = processors.is_none();
    let mut wrote_mem = memory_gb.is_none();

    let flush_missing = |out: &mut Vec<String>, wrote_proc: &mut bool, wrote_mem: &mut bool| {
        if !*wrote_proc {
            if let Some(p) = processors {
                out.push(format!("processors={p}"));
            }
            *wrote_proc = true;
        }
        if !*wrote_mem {
            if let Some(m) = memory_gb {
                out.push(format!("memory={m}GB"));
            }
            *wrote_mem = true;
        }
    };

    for raw_line in existing.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_wsl2 {
                flush_missing(&mut out, &mut wrote_proc, &mut wrote_mem);
            }
            in_wsl2 = trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case("wsl2");
            if in_wsl2 {
                saw_wsl2 = true;
            }
            out.push(raw_line.to_string());
            continue;
        }
        if in_wsl2 && !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with(';')
        {
            if let Some((k, _)) = trimmed.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                if key == "processors" {
                    if let Some(p) = processors {
                        out.push(format!("processors={p}"));
                        wrote_proc = true;
                        continue;
                    }
                } else if key == "memory" {
                    if let Some(m) = memory_gb {
                        out.push(format!("memory={m}GB"));
                        wrote_mem = true;
                        continue;
                    }
                }
            }
        }
        out.push(raw_line.to_string());
    }
    if in_wsl2 {
        flush_missing(&mut out, &mut wrote_proc, &mut wrote_mem);
    } else if !saw_wsl2 && (!wrote_proc || !wrote_mem) {
        if !out.is_empty() && !out.last().unwrap().is_empty() {
            out.push(String::new());
        }
        out.push("[wsl2]".into());
        flush_missing(&mut out, &mut wrote_proc, &mut wrote_mem);
    }
    Ok(out.join(eol) + eol)
}

pub(crate) fn read_wslconfig_summary() -> WslConfigSummary {
    let Some(path) = default_wslconfig_path() else {
        return WslConfigSummary {
            path: None,
            exists: false,
            processors: None,
            memory_gb: None,
        };
    };
    let path_str = path.display().to_string();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let (processors, memory_gb) = parse_wslconfig(&text);
            WslConfigSummary {
                path: Some(path_str),
                exists: true,
                processors,
                memory_gb,
            }
        }
        Err(_) => WslConfigSummary {
            path: Some(path_str),
            exists: false,
            processors: None,
            memory_gb: None,
        },
    }
}

pub(crate) fn write_wslconfig_settings(
    processors: Option<u32>,
    memory_gb: Option<u32>,
) -> Result<WslConfigSummary, String> {
    let path = default_wslconfig_path().ok_or_else(|| {
        "cannot locate .wslconfig (no USERPROFILE or /mnt/c/Users/*/.wslconfig)".to_string()
    })?;
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let updated = update_wslconfig(&existing, processors, memory_gb)?;
    let tmp = path.with_extension("wslconfig.tmp");
    std::fs::write(&tmp, &updated).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("save {}: {e}", path.display()))?;
    Ok(read_wslconfig_summary())
}

/// Framework GPU memory-fraction environment variables passed to every GPU job
/// based on the current mode's `gpu_memory_gb` cap.
#[allow(dead_code)]
pub(crate) fn gpu_env_vars(
    limits: &ModeLimits,
    total_gpu_memory_bytes: Option<u64>,
) -> Vec<(String, String)> {
    let mut vars = vec![
        (
            "FARMD_GPU_MEMORY_LIMIT_GB".into(),
            limits.gpu_memory_gb.to_string(),
        ),
        (
            "FARMD_GPU_COMPUTE_PERCENT".into(),
            limits.gpu_compute_percent.to_string(),
        ),
        ("TF_FORCE_GPU_ALLOW_GROWTH".into(), "true".into()),
    ];
    let total_gb = total_gpu_memory_bytes
        .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0))
        .filter(|&g| g > 0.5)
        .unwrap_or(16.0);
    let frac = ((f64::from(limits.gpu_memory_gb)) / total_gb).clamp(0.0, 1.0);
    let frac_str = format!("{frac:.3}");
    vars.push(("FARMD_GPU_MEMORY_FRACTION".into(), frac_str.clone()));
    vars.push(("FARMD_PYTORCH_MEMORY_FRACTION".into(), frac_str.clone()));
    vars.push(("XLA_PYTHON_CLIENT_MEM_FRACTION".into(), frac_str));
    vars
}

/// Pure, testable decision function for per-job freeze/thaw and grace-timeout
/// requeue on mode shifts.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JobControlDecision {
    /// Whether this job's cgroup should be frozen right now.
    pub(crate) freeze: bool,
    /// Whether this job exceeds the current mode's limits (drives the grace
    /// timer before killing & requeuing).
    pub(crate) over_limit: bool,
    /// Short human reason for logs/eviction.
    pub(crate) reason: &'static str,
}

#[allow(dead_code)]
pub(crate) fn evaluate_job_control(
    effective_mode: &str,
    policy: &ModePolicy,
    is_gpu_job: bool,
    job_cpus_milli: u64,
    job_mem_bytes: u64,
    job_gpu_mem_bytes: u64,
    now_ms: u64,
) -> JobControlDecision {
    if effective_mode == "paused" {
        return JobControlDecision {
            freeze: true,
            over_limit: false,
            reason: "paused",
        };
    }
    if effective_mode == "none" {
        return JobControlDecision {
            freeze: true,
            over_limit: false,
            reason: "owner-present",
        };
    }
    let limits = policy.limits_for(effective_mode);
    let max_cpu_milli = u64::from(limits.cpus).saturating_mul(1000);
    let max_mem_bytes = u64::from(limits.memory_gb).saturating_mul(1u64 << 30);
    let max_gpu_bytes = u64::from(limits.gpu_memory_gb).saturating_mul(1u64 << 30);

    if is_gpu_job {
        let gpu_mem_over = job_gpu_mem_bytes > 0 && job_gpu_mem_bytes > max_gpu_bytes;
        if limits.gpu_compute_percent == 0 {
            // 0% GPU compute freezes the job immediately; only counts as
            // over_limit (grace-killable) if its VRAM request exceeds the mode cap.
            return JobControlDecision {
                freeze: true,
                over_limit: gpu_mem_over,
                reason: if gpu_mem_over {
                    "gpu-memory-over-limit"
                } else {
                    "gpu-compute-frozen"
                },
            };
        }
        if limits.gpu_compute_percent < 100 {
            let cycle = policy.gpu_duty_cycle_ms.max(200);
            let phase = now_ms % cycle;
            let active_window = (cycle.saturating_mul(u64::from(limits.gpu_compute_percent))) / 100;
            return JobControlDecision {
                freeze: phase >= active_window,
                over_limit: gpu_mem_over,
                reason: if gpu_mem_over {
                    "gpu-memory-over-limit"
                } else {
                    "gpu-duty-cycle"
                },
            };
        }
        if gpu_mem_over {
            return JobControlDecision {
                freeze: true,
                over_limit: true,
                reason: "gpu-memory-over-limit",
            };
        }
    }

    if (max_cpu_milli > 0 && job_cpus_milli > max_cpu_milli)
        || (max_mem_bytes > 0 && job_mem_bytes > max_mem_bytes)
    {
        return JobControlDecision {
            freeze: true,
            over_limit: true,
            reason: "resource-over-mode-limit",
        };
    }

    JobControlDecision {
        freeze: false,
        over_limit: false,
        reason: "within-limits",
    }
}

/// Live `farm.slice` status (Linux cgroup v2).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FarmSliceStatus {
    pub(crate) available: bool,
    pub(crate) cgroup_path: Option<String>,
    pub(crate) cpu_quota_cpus: Option<String>,
    pub(crate) memory_max_gb: Option<String>,
    pub(crate) memory_current_mb: Option<u64>,
}

#[cfg(target_os = "linux")]
pub(crate) fn find_farm_slice_cgroup() -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let direct = PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/farm.slice"
    ));
    if direct.is_dir() {
        return Some(direct);
    }
    None
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
pub(crate) fn find_farm_slice_cgroup() -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn read_farm_slice_status() -> FarmSliceStatus {
    let Some(dir) = find_farm_slice_cgroup() else {
        return FarmSliceStatus::default();
    };
    let cpu_quota_cpus = std::fs::read_to_string(dir.join("cpu.max")).ok().map(|s| {
        let parts: Vec<&str> = s.split_whitespace().collect();
        if parts.len() == 2 {
            if parts[0] == "max" {
                "unlimited".to_string()
            } else if let (Ok(q), Ok(p)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>()) {
                if p > 0.0 {
                    format!("{:.1} CPUs", q / p)
                } else {
                    s.trim().to_string()
                }
            } else {
                s.trim().to_string()
            }
        } else {
            s.trim().to_string()
        }
    });
    let memory_max_gb = std::fs::read_to_string(dir.join("memory.max"))
        .ok()
        .map(|s| {
            let t = s.trim();
            if t == "max" {
                "unlimited".to_string()
            } else if let Ok(bytes) = t.parse::<u64>() {
                format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
            } else {
                t.to_string()
            }
        });
    let memory_current_mb = std::fs::read_to_string(dir.join("memory.current"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|b| b / (1024 * 1024));
    FarmSliceStatus {
        available: true,
        cgroup_path: Some(dir.display().to_string()),
        cpu_quota_cpus,
        memory_max_gb,
        memory_current_mb,
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn read_farm_slice_status() -> FarmSliceStatus {
    FarmSliceStatus::default()
}

/// Apply live hard CPU and memory limits to `farm.slice`. A pause
/// preserves the existing envelope for frozen or draining attempts.
#[cfg(target_os = "linux")]
pub(crate) fn apply_farm_slice_limits(
    effective_mode: &str,
    policy: &ModePolicy,
) -> Result<String, String> {
    if std::env::var_os("FARMD_SKIP_SLICE_APPLY").is_some() {
        return Ok("farm.slice skipped (FARMD_SKIP_SLICE_APPLY)".into());
    }
    if effective_mode == "paused" {
        return Ok("farm.slice caps retained while paused".into());
    }
    let limits = policy.limits_for(effective_mode);
    let dir =
        find_farm_slice_cgroup().ok_or("farm.slice cgroup not available; RAM cap retained")?;
    // A governor holds foreground jobs to the mode inside their own cgroup.
    // The slice then only has to leave room for the exempt background jobs.
    let background = (!policy.bound_background_by_foreground)
        .then(|| background_memory_max(&dir))
        .flatten();
    if effective_mode == "none" {
        // Held jobs keep their memory, so only the CPU quota can move, and
        // only background jobs would use it.
        if background.is_none() {
            return Ok("farm.slice caps retained while foreground jobs are held".into());
        }
        set_farm_slice(&dir, &["CPUQuota="], &[("cpu.max", "max 100000".into())])?;
        return Ok("farm.slice -> all CPUs for background jobs (none)".into());
    }
    let (eff_cpus, eff_mem_gb) = (limits.cpus.max(1), limits.memory_gb.max(1));
    let mem_bytes = u64::from(eff_mem_gb)
        .saturating_mul(1u64 << 30)
        .saturating_add(background.unwrap_or(0));
    let cpu_quota_arg = if background.is_some() {
        "CPUQuota=".to_string()
    } else {
        format!("CPUQuota={}%", eff_cpus.saturating_mul(100))
    };
    let mem_max_arg = format!("MemoryMax={mem_bytes}");
    {
        let counter = |file: &str| {
            std::fs::read_to_string(dir.join(file))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
        };
        let current_max = counter("memory.max").unwrap_or(u64::MAX);
        if !memory_reduction_safe(current_max, counter("memory.current"), mem_bytes) {
            return Err(format!("retaining farm.slice caps until resident RAM fits {eff_mem_gb} GiB; retrying the downshift"));
        }
    }
    let period = 100_000u64;
    let quota = if background.is_some() {
        format!("max {period}")
    } else {
        format!("{} {period}", u64::from(eff_cpus).saturating_mul(period))
    };
    set_farm_slice(
        &dir,
        &[&cpu_quota_arg, &mem_max_arg],
        &[("cpu.max", quota), ("memory.max", mem_bytes.to_string())],
    )?;
    Ok(if background.is_some() {
        format!("farm.slice -> all CPUs, {eff_mem_gb} GB plus the background allowance ({effective_mode}; foreground jobs held to {eff_cpus} CPUs by the governor)")
    } else {
        format!("farm.slice -> {eff_cpus} CPUs / {eff_mem_gb} GB ({effective_mode})")
    })
}

/// Set `farm.slice` properties through systemd, or straight in the cgroup
/// when the user bus isn't reachable.
#[cfg(target_os = "linux")]
fn set_farm_slice(dir: &Path, properties: &[&str], files: &[(&str, String)]) -> Result<(), String> {
    let applied = std::process::Command::new("systemctl")
        .args(["--user", "set-property", "farm.slice"])
        .args(properties)
        .output()
        .is_ok_and(|out| out.status.success());
    if applied {
        return Ok(());
    }
    for (file, value) in files {
        std::fs::write(dir.join(file), format!("{value}\n"))
            .map_err(|e| format!("write {file}: {e}"))?;
    }
    Ok(())
}

/// The memory cap of a governor's background cgroup under `farm.slice`, or
/// `None` when no governor splits foreground from background work there.
#[cfg(target_os = "linux")]
fn background_memory_max(slice: &Path) -> Option<u64> {
    fn search(dir: &Path, depth: u8) -> Option<u64> {
        if dir.ends_with("jobs/soak") {
            return std::fs::read_to_string(dir.join("memory.max"))
                .ok()?
                .trim()
                .parse()
                .ok();
        }
        if depth == 0 {
            return None;
        }
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .find_map(|e| search(&e.path(), depth - 1))
    }
    search(slice, 6)
}

/// CPU weight of `farm.slice` while a foreground job runs. Other work in this
/// login has 100, so a busy machine still favours it two to one.
#[cfg(target_os = "linux")]
const FOREGROUND_CPU_WEIGHT: u32 = 50;

/// Weigh the farm against the owner's own work: below normal while a
/// foreground job runs, and only otherwise idle CPU for background jobs.
#[cfg(target_os = "linux")]
pub(crate) fn apply_farm_slice_weight(foreground: bool) -> Result<String, String> {
    if std::env::var_os("FARMD_SKIP_SLICE_APPLY").is_some() {
        return Ok("farm.slice weight skipped (FARMD_SKIP_SLICE_APPLY)".into());
    }
    // Another worker's slice isn't this one's to weigh.
    delegated_worker_cgroup().map_err(|e| e.to_string())?;
    let dir = find_farm_slice_cgroup().ok_or("farm.slice cgroup not available")?;
    if foreground {
        let weight = FOREGROUND_CPU_WEIGHT.to_string();
        // The kernel refuses a weight while the group is still marked idle.
        set_farm_slice(
            &dir,
            &[&format!("CPUWeight={weight}")],
            &[("cpu.idle", "0".into()), ("cpu.weight", weight.clone())],
        )?;
        Ok(format!("farm.slice CPU weight -> {weight}"))
    } else {
        set_farm_slice(&dir, &["CPUWeight=idle"], &[("cpu.idle", "1".into())])?;
        Ok("farm.slice CPU weight -> idle".into())
    }
}

#[cfg(target_os = "linux")]
fn memory_reduction_safe(current_max: u64, resident: Option<u64>, requested: u64) -> bool {
    requested >= current_max || resident.is_some_and(|bytes| bytes <= requested)
}

/// Fractional GPU duty for an explicitly delegated host worker. Its child
/// joins a new private cgroup before exec, so descendants inherit the scope.
#[cfg(target_os = "linux")]
pub(crate) struct ScopedGpuDuty {
    dir: PathBuf,
    record: Option<PathBuf>,
    frozen: bool,
    applied: bool,
}

#[cfg(target_os = "linux")]
#[derive(Serialize, Deserialize)]
struct OwnedAttemptScope {
    path: PathBuf,
    boot: String,
    device: u64,
    inode: u64,
}

#[cfg(target_os = "linux")]
fn delegated_worker_cgroup() -> std::io::Result<PathBuf> {
    let outside = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "worker must run in farm.slice",
        )
    };
    let slice = find_farm_slice_cgroup().ok_or_else(outside)?;
    let current = std::fs::read_to_string("/proc/self/cgroup")?;
    let path = current
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .ok_or_else(outside)?;
    let worker = Path::new("/sys/fs/cgroup").join(path).canonicalize()?;
    if worker == slice || !worker.starts_with(&slice) {
        return Err(outside());
    }
    Ok(worker)
}

#[cfg(target_os = "linux")]
pub(crate) fn lock_attempt_scopes(state: &Path) -> std::io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(state.join("worker-scope.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(lock)
}

#[cfg(target_os = "linux")]
fn recover_attempt_scopes(
    records: &Path,
    worker: &Path,
    boot: &str,
    mut remove_scope: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let owned_name = |name: &str| {
        ["owner-pause-", "gpu-duty-"].iter().any(|prefix| {
            name.strip_prefix(prefix).is_some_and(|tail| {
                !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        })
    };
    for entry in std::fs::read_dir(records)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(scope_name) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            .filter(|s| owned_name(s))
        else {
            continue;
        };
        let record: OwnedAttemptScope = serde_json::from_slice(&std::fs::read(entry.path())?)?;
        let path = worker.join(scope_name);
        if record.boot != boot {
            std::fs::remove_file(entry.path())?;
            continue;
        }
        if record.path != path {
            // The worker moved. The old directory is only safe to forget
            // once the kernel has removed it, even with a saved receipt.
            if matches!(std::fs::symlink_metadata(&record.path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                std::fs::remove_file(entry.path())?;
                continue;
            }
            return Err(std::io::Error::other(
                "owned attempt scope is outside this worker",
            ));
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta)
                if meta.is_dir() && (meta.dev(), meta.ino()) == (record.device, record.inode) =>
            {
                remove_scope(&path)?;
            }
            Ok(_) => {} // The kernel removed the original and reused its name.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::remove_file(entry.path())?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
impl ScopedGpuDuty {
    pub(crate) fn create(
        attempt_id: &str,
        payload: Option<&Path>,
        state: &Path,
    ) -> std::io::Result<Self> {
        Self::create_scope(attempt_id, payload, "gpu-duty", state)
    }

    pub(crate) fn create_pause_scope(attempt_id: &str, state: &Path) -> std::io::Result<Self> {
        Self::create_scope(attempt_id, None, "owner-pause", state)
    }

    pub(crate) fn reap_recorded(state: &Path) -> std::io::Result<()> {
        let records = state.join("attempt-scopes");
        if !records.exists() {
            return Ok(());
        }
        let boot = crate::host_custody::boot_id().map_err(std::io::Error::other)?;
        recover_attempt_scopes(&records, &delegated_worker_cgroup()?, &boot, |path| {
            crate::governor::thaw_tree(path).map_err(std::io::Error::other)?;
            std::fs::write(path.join("cgroup.kill"), "1\n")?;
            if !Self::wait_empty(path)? || !crate::governor::remove_cgroup_tree(path) {
                return Err(std::io::Error::other(
                    "cannot remove prior owned attempt scope",
                ));
            }
            Ok(())
        })
    }

    fn create_scope(
        attempt_id: &str,
        payload: Option<&Path>,
        prefix: &str,
        state: &Path,
    ) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        let outside = || Error::new(ErrorKind::PermissionDenied, "worker must run in farm.slice");
        let slice = find_farm_slice_cgroup().ok_or_else(outside)?;
        let worker = delegated_worker_cgroup()?;
        if attempt_id.is_empty()
            || !attempt_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid attempt identifier",
            ));
        }
        let parent = match payload {
            Some(path) => {
                let path = path.canonicalize()?;
                if !path.starts_with(&slice) || path == slice {
                    return Err(outside());
                }
                path
            }
            None => worker,
        };
        let dir = parent.join(format!("{prefix}-{attempt_id}"));
        std::fs::create_dir(&dir)?;
        let record_result = (|| -> std::io::Result<Option<PathBuf>> {
            use std::os::unix::fs::MetadataExt;
            std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join("cgroup.freeze"))?;
            if payload.is_some() {
                return Ok(None); // The governor already reaps its own job roots.
            }
            let meta = std::fs::metadata(&dir)?;
            let record = OwnedAttemptScope {
                path: dir.clone(),
                boot: crate::host_custody::boot_id().map_err(Error::other)?,
                device: meta.dev(),
                inode: meta.ino(),
            };
            let path = state
                .join("attempt-scopes")
                .join(format!("{prefix}-{attempt_id}.json"));
            crate::atomic_write(&path, &serde_json::to_vec(&record)?).map_err(Error::other)?;
            Ok(Some(path))
        })();
        if record_result.is_err() {
            let _ = std::fs::remove_dir(&dir);
        }
        Ok(Self {
            dir,
            record: record_result?,
            frozen: false,
            applied: false,
        })
    }

    pub(crate) fn cgroup(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn attach_before_exec(
        &self,
        cmd: &mut std::process::Command,
    ) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::process::CommandExt;
        let mut membership = std::fs::OpenOptions::new()
            .write(true)
            .open(self.dir.join("cgroup.procs"))?;
        // Writing zero moves the calling child. No PID is accepted from a job
        // or looked up after spawn, and the payload cannot start outside it.
        unsafe {
            cmd.pre_exec(move || membership.write_all(b"0\n"));
        }
        Ok(())
    }

    pub(crate) fn set_frozen(&mut self, freeze: bool) -> std::io::Result<()> {
        if self.frozen != freeze {
            std::fs::write(
                self.dir.join("cgroup.freeze"),
                if freeze { "1\n" } else { "0\n" },
            )?;
            self.frozen = freeze;
            self.applied |= freeze;
        }
        Ok(())
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen
    }

    pub(crate) fn prove_frozen(&self) -> std::io::Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            let events = std::fs::read_to_string(self.dir.join("cgroup.events"))?;
            if events
                .lines()
                .any(|line| line == "frozen 1" || line == "populated 0")
            {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::other("kernel freeze unproven"));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub(crate) fn stop_remaining(&self) -> std::io::Result<bool> {
        if Self::empty(&self.dir)? {
            return Ok(true);
        }
        std::fs::write(self.dir.join("cgroup.kill"), "1\n")?;
        crate::governor::thaw_tree(&self.dir).map_err(std::io::Error::other)?;
        Self::wait_empty(&self.dir)
    }

    fn empty(path: &Path) -> std::io::Result<bool> {
        std::fs::read_to_string(path.join("cgroup.events"))
            .map(|events| events.lines().any(|line| line == "populated 0"))
    }

    fn wait_empty(path: &Path) -> std::io::Result<bool> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if Self::empty(path)? {
                return Ok(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Self::empty(path)
    }

    pub(crate) fn applied(&self) -> bool {
        self.applied
    }
}

#[cfg(target_os = "linux")]
impl Drop for ScopedGpuDuty {
    fn drop(&mut self) {
        if self.stop_remaining().unwrap_or(false) && crate::governor::remove_cgroup_tree(&self.dir)
        {
            if let Some(record) = &self.record {
                let _ = std::fs::remove_file(record);
            }
        }
    }
}

/// Lightweight per-job cgroup handle under `farm.slice` for instant
/// `cgroup.freeze` / thaw (with `SIGSTOP`/`SIGCONT` process-group fallback
/// when running outside `farm.slice`).
#[cfg(target_os = "linux")]
pub(crate) struct JobFreezeHandle {
    cgroup_dir: Option<PathBuf>,
    pgid: i32,
    frozen: bool,
}

#[cfg(target_os = "linux")]
impl JobFreezeHandle {
    pub(crate) fn attach(job_id: &str, pid: i32, existing_cgroup: Option<&Path>) -> Self {
        if let Some(cg) = existing_cgroup {
            if cg.join("cgroup.freeze").exists() {
                return Self {
                    cgroup_dir: Some(cg.to_path_buf()),
                    pgid: pid,
                    frozen: false,
                };
            }
        }
        if let Some(slice) = find_farm_slice_cgroup() {
            let safe_id: String = job_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .take(48)
                .collect();
            let dir = slice.join(format!("farmd-job-{safe_id}-{pid}"));
            if std::fs::create_dir(&dir).is_ok() {
                if std::fs::write(dir.join("cgroup.procs"), format!("{pid}\n")).is_ok() {
                    return Self {
                        cgroup_dir: Some(dir),
                        pgid: pid,
                        frozen: false,
                    };
                }
                let _ = std::fs::remove_dir(&dir);
            }
        }
        Self {
            cgroup_dir: None,
            pgid: pid,
            frozen: false,
        }
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen
    }

    pub(crate) fn set_frozen(&mut self, freeze: bool) {
        if self.frozen == freeze {
            return;
        }
        if let Some(ref dir) = self.cgroup_dir {
            if std::fs::write(
                dir.join("cgroup.freeze"),
                if freeze { "1\n" } else { "0\n" },
            )
            .is_ok()
            {
                self.frozen = freeze;
                return;
            }
        }
        // Fallback: freeze/thaw the job's own process group via SIGSTOP/SIGCONT.
        if self.pgid <= 1 {
            return;
        }
        let sig = if freeze { libc::SIGSTOP } else { libc::SIGCONT };
        unsafe {
            libc::kill(-self.pgid, sig);
        }
        self.frozen = freeze;
    }

    /// Clean up the transient job cgroup directory if we created it (not an
    /// externally managed governor cgroup).
    pub(crate) fn cleanup_owned(&mut self, existing_cgroup: Option<&Path>) {
        self.set_frozen(false);
        if let Some(ref dir) = self.cgroup_dir {
            if existing_cgroup != Some(dir.as_path()) {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn recovery_only_reaps_matching_cgroup_receipts() {
        use std::os::unix::fs::MetadataExt;
        let root =
            std::env::temp_dir().join(format!("farmd-scope-recovery-{}", std::process::id()));
        let worker = root.join("worker");
        let records = root.join("records");
        std::fs::create_dir_all(&records).unwrap();
        for (name, boot, changed) in [
            ("owner-pause-job-a-g1", "this-boot", false),
            ("gpu-duty-job-b-g1", "this-boot", false),
            ("owner-pause-job-c-g1", "prior-boot", false),
            ("gpu-duty-job-d-g1", "this-boot", true),
        ] {
            let path = worker.join(name);
            std::fs::create_dir_all(&path).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let record = OwnedAttemptScope {
                path,
                boot: boot.into(),
                device: meta.dev(),
                inode: meta.ino() + u64::from(changed),
            };
            std::fs::write(
                records.join(format!("{name}.json")),
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        }
        std::fs::create_dir_all(worker.join("owner-pause-without-receipt")).unwrap();
        let mut reaped = Vec::new();
        recover_attempt_scopes(&records, &worker, "this-boot", |path| {
            reaped.push(path.file_name().unwrap().to_string_lossy().into_owned());
            std::fs::remove_dir(path)
        })
        .unwrap();
        reaped.sort_unstable();
        assert_eq!(reaped, ["gpu-duty-job-b-g1", "owner-pause-job-a-g1"]);
        assert!(worker.join("owner-pause-job-c-g1").is_dir());
        assert!(worker.join("gpu-duty-job-d-g1").is_dir());
        assert!(worker.join("owner-pause-without-receipt").is_dir());
        assert_eq!(std::fs::read_dir(records).unwrap().count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an isolated delegated scope inside farm.slice"]
    fn kernel_recovery_reaps_a_frozen_owned_scope_only() {
        use std::os::unix::process::CommandExt;
        let worker = delegated_worker_cgroup().unwrap();
        let expected = std::env::var("FARMD_TEST_PAUSE_SCOPE").expect("name the disposable scope");
        assert_eq!(
            worker.file_name().and_then(|name| name.to_str()),
            Some(expected.as_str())
        );
        let state =
            std::env::temp_dir().join(format!("farmd-kernel-recovery-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let _lock = lock_attempt_scopes(&state).unwrap();
        assert!(lock_attempt_scopes(&state).is_err());
        let mut scope = ScopedGpuDuty::create_pause_scope("job-recovery-g1", &state).unwrap();
        let ours = scope.cgroup().to_path_buf();
        let neighbor = worker.join("gpu-duty-unrecorded-neighbor");
        std::fs::create_dir(&neighbor).unwrap();
        let mut cmd = std::process::Command::new("/bin/sleep");
        cmd.arg("45");
        scope.attach_before_exec(&mut cmd).unwrap();
        // A new session defeats process-group cleanup, but does not
        // change membership of the owned cgroup.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        scope.set_frozen(true).unwrap();
        scope.prove_frozen().unwrap();
        // Drop would clean it. Reap the record directly to model losing
        // the handle when the original worker's process dies.
        std::mem::forget(scope);
        ScopedGpuDuty::reap_recorded(&state).unwrap();
        assert!(!ours.exists());
        assert!(neighbor.is_dir());
        assert!(!child.wait().unwrap().success());
        std::fs::remove_dir(neighbor).unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn paused_memory_is_preserved_until_a_lower_envelope_fits() {
        assert!(!memory_reduction_safe(48, Some(30), 24));
        assert!(!memory_reduction_safe(48, None, 24));
        assert!(memory_reduction_safe(48, Some(20), 24));
        assert!(memory_reduction_safe(24, Some(30), 48));
        let pause = apply_farm_slice_limits("paused", &ModePolicy::default()).unwrap();
        assert!(pause.contains("retained") || pause.contains("skipped"));
    }

    #[test]
    fn defaults_and_config_get_set_match_spec() {
        let mut p = ModePolicy::default();
        assert_eq!(p.away_after_mins, 10);
        assert_eq!(p.downshift_grace_secs, 60);
        assert_eq!(p.full.cpus, all_cpus());
        assert_eq!(p.full.memory_gb, 48);
        assert_eq!(p.full.gpu_memory_gb, 14);
        assert_eq!(p.full.gpu_compute_percent, 100);
        assert_eq!(p.light.cpus, 6);
        assert_eq!(p.light.memory_gb, 24);
        assert_eq!(p.light.gpu_memory_gb, 4);
        assert_eq!(p.light.gpu_compute_percent, 0);
        assert_eq!(p.paused.cpus, 0);

        p.set_key("away_after_mins", "15").unwrap();
        p.set_key("light.gpu_compute_percent", "25").unwrap();
        p.set_key("full.cpus", "10").unwrap();
        assert_eq!(p.get_key("away_after_mins"), Some(serde_json::json!(15)));
        assert_eq!(
            p.get_key("light.gpu_compute_percent"),
            Some(serde_json::json!(25))
        );
        assert_eq!(p.get_key("full.cpus"), Some(serde_json::json!(10)));
        assert!(p.set_key("light.gpu_compute_percent", "101").is_err());
        assert!(p.set_key("away_after_mins", "0").is_err());
        assert_eq!(dev_agent_reserve(14, 72, &p.full), (4, 24));
        assert_eq!(dev_agent_reserve(14, 72, &p.light), (8, 48));
    }

    #[test]
    fn share_follows_presence_settings_and_a_light_cap() {
        let mut p = ModePolicy::default();
        assert_eq!(p.share_for("full", "idle"), Share::Full);
        assert_eq!(p.share_for("full", "present"), Share::Light);
        assert_eq!(p.share_for("full", "unknown"), Share::Light);
        assert_eq!(p.share_for("light", "idle"), Share::Light);

        p.set_key("when_present", "full").unwrap();
        p.set_key("when_away", "light").unwrap();
        assert_eq!(p.share_for("full", "active"), Share::Full);
        assert_eq!(p.share_for("full", "idle"), Share::Light);
        assert_eq!(p.share_for("light", "present"), Share::Light);
        // Not knowing whether somebody is here never earns Full.
        assert_eq!(p.share_for("full", "unavailable"), Share::Light);

        p.set_key("when_present", "none").unwrap();
        for control in ["full", "light"] {
            assert_eq!(p.share_for(control, "present"), Share::None);
            assert_eq!(p.share_for(control, "unknown"), Share::None);
        }
        assert_eq!(p.limits_for("none").cpus, 0);
        assert!(evaluate_job_control("none", &p, false, 1, 1, 0, 0).freeze);
        assert!(!evaluate_job_control("none", &p, false, 1, 1, 0, 0).over_limit);

        assert!(p.clone().set_key("when_away", "none").is_err());
        assert!(p.clone().set_key("when_present", "maybe").is_err());
        p.set_key("background.bound_by_foreground", "true").unwrap();
        assert_eq!(
            p.get_key("background.bound_by_foreground"),
            Some(serde_json::json!(true))
        );
    }

    #[test]
    fn an_untouched_old_full_default_moves_to_every_cpu_but_a_choice_stays() {
        let path =
            std::env::temp_dir().join(format!("farmd-policy-lift-{}.json", std::process::id()));
        let mut saved = serde_json::to_value(ModePolicy::default()).unwrap();
        saved["full"]["cpus"] = 12.into();
        let old = saved.as_object_mut().unwrap();
        for key in [
            "when_away",
            "when_present",
            "bound_background_by_foreground",
        ] {
            old.remove(key);
        }
        std::fs::write(&path, saved.to_string()).unwrap();
        let loaded = ModePolicy::load(&path);
        assert_eq!(loaded, ModePolicy::default());

        // A changed limit is the owner's choice, in an old file or a new one.
        saved["full"]["cpus"] = 10.into();
        std::fs::write(&path, saved.to_string()).unwrap();
        assert_eq!(ModePolicy::load(&path).full.cpus, 10);
        let mut chosen = ModePolicy::default();
        chosen.full.cpus = 12;
        chosen.save(&path).unwrap();
        assert_eq!(ModePolicy::load(&path).full.cpus, 12);
        std::fs::remove_file(&path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_slice_leaves_room_only_for_a_governed_background_group() {
        let slice = std::env::temp_dir().join(format!("farmd-slice-{}", std::process::id()));
        std::fs::create_dir_all(slice.join("farmd-worker.service")).unwrap();
        assert_eq!(background_memory_max(&slice), None);
        let soak = slice.join("farmd-worker.service/farm/jobs/soak");
        std::fs::create_dir_all(&soak).unwrap();
        std::fs::write(soak.join("memory.max"), "4096\n").unwrap();
        assert_eq!(background_memory_max(&slice), Some(4096));
        std::fs::remove_dir_all(&slice).unwrap();
    }

    #[test]
    fn wslconfig_round_trip_preserves_comments_and_other_sections() {
        let sample = "[wsl2]\n# keep this comment\nprocessors=16\nmemory=64GB\nswap=32GB\n\n[experimental]\nautoMemoryReclaim=gradual\n";
        assert_eq!(parse_wslconfig(sample), (Some(16), Some(64)));
        let updated = update_wslconfig(sample, Some(14), Some(72)).unwrap();
        assert_eq!(parse_wslconfig(&updated), (Some(14), Some(72)));
        assert!(updated.contains("# keep this comment"));
        assert!(updated.contains("swap=32GB"));
        assert!(updated.contains("[experimental]\nautoMemoryReclaim=gradual"));
    }

    #[test]
    fn gpu_freeze_duty_cycle_and_grace_requeue_decisions() {
        let mut p = ModePolicy::default();
        // The default is what this machine has, which may be one.
        p.full.cpus = 12;
        // Light mode default: 4 GB GPU / 0% compute -> GPU job within 4 GB is frozen, NOT killed.
        let d_light_ok = evaluate_job_control("light", &p, true, 2000, 4 << 30, 3 << 30, 100);
        assert!(d_light_ok.freeze);
        assert!(!d_light_ok.over_limit);
        assert_eq!(d_light_ok.reason, "gpu-compute-frozen");

        // GPU job over 4 GB in Light -> frozen AND over_limit (grace timer starts).
        let d_light_over = evaluate_job_control("light", &p, true, 2000, 4 << 30, 8 << 30, 100);
        assert!(d_light_over.freeze);
        assert!(d_light_over.over_limit);
        assert_eq!(d_light_over.reason, "gpu-memory-over-limit");

        // Full defaults to the CPU quota of this test runner, which may
        // itself be one CPU. Exercise both sides of the two-CPU boundary.
        p.full.cpus = 1;
        let limited = evaluate_job_control("full", &p, true, 2000, 4 << 30, 8 << 30, 100);
        assert!(limited.freeze && limited.over_limit);
        assert_eq!(limited.reason, "resource-over-mode-limit");
        p.full.cpus = 2;
        // Up-shift back to Full -> thaws immediately!
        let d_full = evaluate_job_control("full", &p, true, 2000, 4 << 30, 8 << 30, 100);
        assert!(!d_full.freeze);
        assert!(!d_full.over_limit);

        // 50% duty cycle with 2000 ms period: 0..999 thawed, 1000..1999 frozen.
        p.light.gpu_compute_percent = 50;
        p.gpu_duty_cycle_ms = 2000;
        assert!(!evaluate_job_control("light", &p, true, 2000, 4 << 30, 2 << 30, 500).freeze);
        assert!(evaluate_job_control("light", &p, true, 2000, 4 << 30, 2 << 30, 1500).freeze);

        // Paused -> always frozen + over_limit.
        let d_paused = evaluate_job_control("paused", &p, false, 1000, 1 << 30, 0, 100);
        assert!(d_paused.freeze && !d_paused.over_limit);

        // GPU env vars compute exact fraction for framework limits.
        let env = gpu_env_vars(&p.light, Some(16u64 << 30));
        assert!(env
            .iter()
            .any(|(k, v)| k == "FARMD_GPU_MEMORY_LIMIT_GB" && v == "4"));
        assert!(env
            .iter()
            .any(|(k, v)| k == "FARMD_GPU_MEMORY_FRACTION" && v == "0.250"));
        assert!(env
            .iter()
            .any(|(k, v)| k == "XLA_PYTHON_CLIENT_MEM_FRACTION" && v == "0.250"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_job_freeze_handle_freezes_and_thaws_dummy_child_cleanly() {
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        use std::time::Duration;

        let tick_file =
            std::env::temp_dir().join(format!("farmd-freeze-ticks-{}", std::process::id()));
        let _ = std::fs::remove_file(&tick_file);
        let script = format!(
            "i=0; while [ $i -lt 200 ]; do i=$((i+1)); echo $i > '{}'; sleep 0.05; done",
            tick_file.display()
        );
        let mut child = Command::new("/bin/sh")
            .args(["-c", &script])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(Duration::from_millis(180));
        let mut handle = JobFreezeHandle::attach("dummy-gpu-test", pid, None);
        handle.set_frozen(true);
        assert!(handle.is_frozen());
        std::thread::sleep(Duration::from_millis(80));
        let frozen_val = std::fs::read_to_string(&tick_file).unwrap_or_default();
        std::thread::sleep(Duration::from_millis(260));
        let still_frozen_val = std::fs::read_to_string(&tick_file).unwrap_or_default();
        assert_eq!(
            frozen_val, still_frozen_val,
            "frozen child must make zero progress while frozen"
        );

        handle.set_frozen(false);
        assert!(!handle.is_frozen());
        std::thread::sleep(Duration::from_millis(260));
        let thawed_val = std::fs::read_to_string(&tick_file).unwrap_or_default();
        assert_ne!(
            still_frozen_val, thawed_val,
            "thawed child must resume making progress with nothing lost"
        );

        let _ = child.kill();
        let _ = child.wait();
        handle.cleanup_owned(None);
        let _ = std::fs::remove_file(&tick_file);
    }
}
