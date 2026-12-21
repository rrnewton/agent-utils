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

impl ModeLimits {
    pub(crate) fn default_full() -> Self {
        Self {
            cpus: 12,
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
                    "unknown config key {key:?} (valid: away_after_mins, downshift_grace_secs, \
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
    limits: &ModeLimits,
) -> Result<String, String> {
    if std::env::var_os("FARMD_SKIP_SLICE_APPLY").is_some() {
        return Ok("farm.slice skipped (FARMD_SKIP_SLICE_APPLY)".into());
    }
    if effective_mode == "paused" {
        return Ok("farm.slice caps retained while paused".into());
    }
    let (eff_cpus, eff_mem_gb) = (limits.cpus.max(1), limits.memory_gb.max(1));
    let cpu_quota_arg = format!("CPUQuota={}%", eff_cpus.saturating_mul(100));
    let mem_max_arg = format!("MemoryMax={eff_mem_gb}G");
    let mem_bytes = u64::from(eff_mem_gb).saturating_mul(1u64 << 30);
    if let Some(dir) = find_farm_slice_cgroup() {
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
    if let Ok(out) = std::process::Command::new("systemctl")
        .args([
            "--user",
            "set-property",
            "farm.slice",
            &cpu_quota_arg,
            &mem_max_arg,
        ])
        .output()
    {
        if out.status.success() {
            return Ok(format!(
                "farm.slice -> {cpu_quota_arg} {mem_max_arg} ({effective_mode})"
            ));
        }
    }
    // Direct cgroup v2 fallback if systemd user bus isn't reachable.
    let Some(dir) = find_farm_slice_cgroup() else {
        return Err("farm.slice cgroup not available".into());
    };
    let period = 100_000u64;
    let quota = u64::from(eff_cpus).saturating_mul(period);
    std::fs::write(dir.join("cpu.max"), format!("{quota} {period}\n"))
        .map_err(|e| format!("write cpu.max: {e}"))?;
    std::fs::write(dir.join("memory.max"), format!("{mem_bytes}\n"))
        .map_err(|e| format!("write memory.max: {e}"))?;
    Ok(format!(
        "farm.slice cgroup -> {eff_cpus} CPUs / {eff_mem_gb} GB ({effective_mode})"
    ))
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
    frozen: bool,
    applied: bool,
}

#[cfg(target_os = "linux")]
impl ScopedGpuDuty {
    pub(crate) fn create(attempt_id: &str, payload: Option<&Path>) -> std::io::Result<Self> {
        Self::create_scope(attempt_id, payload, "gpu-duty")
    }

    pub(crate) fn create_pause_scope(attempt_id: &str) -> std::io::Result<Self> {
        Self::create_scope(attempt_id, None, "owner-pause")
    }

    fn create_scope(
        attempt_id: &str,
        payload: Option<&Path>,
        prefix: &str,
    ) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        let outside = || Error::new(ErrorKind::PermissionDenied, "worker must run in farm.slice");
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
        if let Err(err) = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("cgroup.freeze"))
        {
            let _ = std::fs::remove_dir(&dir);
            return Err(err);
        }
        Ok(Self {
            dir,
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

    pub(crate) fn stop_remaining(&self) -> std::io::Result<bool> {
        let empty = || {
            std::fs::read_to_string(self.dir.join("cgroup.events"))
                .map(|events| events.lines().any(|line| line == "populated 0"))
        };
        if empty()? {
            return Ok(true);
        }
        std::fs::write(self.dir.join("cgroup.kill"), "1\n")?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if empty()? {
                return Ok(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        empty()
    }

    pub(crate) fn applied(&self) -> bool {
        self.applied
    }
}

#[cfg(target_os = "linux")]
impl Drop for ScopedGpuDuty {
    fn drop(&mut self) {
        let _ = self.set_frozen(false);
        let _ = std::fs::remove_dir(&self.dir);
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
    fn paused_memory_is_preserved_until_a_lower_envelope_fits() {
        assert!(!memory_reduction_safe(48, Some(30), 24));
        assert!(!memory_reduction_safe(48, None, 24));
        assert!(memory_reduction_safe(48, Some(20), 24));
        assert!(memory_reduction_safe(24, Some(30), 48));
        let pause = apply_farm_slice_limits("paused", &ModeLimits::default_paused()).unwrap();
        assert!(pause.contains("retained") || pause.contains("skipped"));
    }

    #[test]
    fn defaults_and_config_get_set_match_spec() {
        let mut p = ModePolicy::default();
        assert_eq!(p.away_after_mins, 10);
        assert_eq!(p.downshift_grace_secs, 60);
        assert_eq!(p.full.cpus, 12);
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
