//! Pure decision logic: observed signals in, desired limits out. No I/O here, so
//! every rule is unit-testable and every decision carries the cause that made it.

/// What the box is being used for right now, highest priority first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// A person is gaming (detected, or the manual button). Farm work is killed.
    Gaming,
    /// A person is at the keyboard. The whole farm is capped.
    Desktop,
    /// Nobody is here. Farm work runs uncapped.
    Idle,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Gaming => "gaming",
            Level::Desktop => "desktop",
            Level::Idle => "idle",
        }
    }
}

/// Signals gathered by the daemon on one tick.
#[derive(Clone, Debug, Default)]
pub struct Signals {
    /// Seconds since the host session helper last reported; None = never reported.
    pub helper_age_s: Option<f64>,
    /// Seconds since last keyboard/mouse input, as reported by the helper.
    pub input_idle_s: f64,
    /// Name of a detected game (process list or full-screen), if any.
    pub game: Option<String>,
    /// Tray "I'm gaming" button on the host.
    pub button: bool,
    /// `farm gaming on` from inside the box.
    pub manual_gaming: bool,
    /// A CI job is running (its worker process exists).
    pub ci_active: bool,
    /// Whether this box expects a host helper at all (WSL2 guests do).
    pub helper_expected: bool,
    /// A local validation or benchmark window is running (name of the reason).
    /// Like CI, it clears self-play; our own agents are the biggest local user.
    pub queue_busy: Option<String>,
    /// Host demand by programs OUTSIDE the farm/VM (Fable verdict: measure
    /// demand first, presence second). None = not reported.
    pub host_gpu_other_pct: Option<f64>,
    pub host_gpu_other_mb: Option<f64>,
    pub host_cpu_other_pct: Option<f64>,
    pub host_free_ram_mb: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub idle_threshold_s: f64,
    pub helper_stale_s: f64,
    pub desktop_cpu_pct: u32,
    pub gaming_cpu_pct: u32,
    /// Non-farm GPU utilisation (%) that means "a person's program wants the GPU".
    pub gpu_demand_pct: f64,
    /// Non-farm dedicated GPU memory (MB) that means the same.
    pub gpu_demand_mb: f64,
    /// Non-farm CPU use (% of all host CPUs) that means "the box is in use".
    pub cpu_demand_pct: f64,
    /// Host free RAM below this (MB) caps the farm.
    pub free_ram_min_mb: f64,
}

impl Default for Config {
    fn default() -> Self {
        Config { idle_threshold_s: 300.0, helper_stale_s: 10.0, desktop_cpu_pct: 50, gaming_cpu_pct: 10,
                 gpu_demand_pct: 25.0, gpu_demand_mb: 3072.0, cpu_demand_pct: 25.0, free_ram_min_mb: 4096.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub level: Level,
    /// Human-readable cause of `level` (logged with every change).
    pub cause: String,
    pub selfplay_allowed: bool,
    pub train_allowed: bool,
    /// Cap for the whole farm slice, in percent of all CPUs; None = uncapped.
    pub farm_cpu_pct: Option<u32>,
    /// True when the farm is held back although no person was observed:
    /// the "throttled while nobody was there" accounting.
    pub no_input_throttle: bool,
}

pub fn decide(s: &Signals, c: &Config) -> Decision {
    let helper_fresh = matches!(s.helper_age_s, Some(a) if a <= c.helper_stale_s);
    let person_input = helper_fresh && s.input_idle_s < c.idle_threshold_s;

    let (level, cause) = if s.manual_gaming {
        (Level::Gaming, "manual: farm gaming on".to_string())
    } else if helper_fresh && s.button {
        (Level::Gaming, "host button: I'm gaming".to_string())
    } else if helper_fresh && s.game.is_some() {
        (Level::Gaming, format!("game detected: {}", s.game.as_deref().unwrap_or("")))
    } else if helper_fresh && s.host_gpu_other_pct.is_some_and(|g| g >= c.gpu_demand_pct) {
        (Level::Gaming, format!("host GPU demand {:.0}%", s.host_gpu_other_pct.unwrap_or(0.0)))
    } else if helper_fresh && s.host_gpu_other_mb.is_some_and(|m| m >= c.gpu_demand_mb) {
        (Level::Gaming, format!("host GPU memory {:.0} MB", s.host_gpu_other_mb.unwrap_or(0.0)))
    } else if s.helper_expected && !helper_fresh {
        // Named state helper_lost: Desktop cap (not Gaming), shown in status,
        // and `farm doctor` fails while it holds.
        let why = match s.helper_age_s {
            None => "helper_lost: host helper never reported".to_string(),
            Some(a) => format!("helper_lost: host helper silent for {a:.0}s"),
        };
        (Level::Desktop, why)
    } else if helper_fresh && s.host_free_ram_mb.is_some_and(|m| m < c.free_ram_min_mb) {
        (Level::Desktop, format!("host free RAM {:.0} MB", s.host_free_ram_mb.unwrap_or(0.0)))
    } else if helper_fresh && s.host_cpu_other_pct.is_some_and(|p| p >= c.cpu_demand_pct) {
        (Level::Desktop, format!("host CPU demand {:.0}%", s.host_cpu_other_pct.unwrap_or(0.0)))
    } else if person_input {
        (Level::Desktop, format!("input {:.0}s ago", s.input_idle_s))
    } else {
        (Level::Idle, if helper_fresh {
            format!("no input for {:.0}s", s.input_idle_s)
        } else {
            "no host helper expected; idle".to_string()
        })
    };

    let farm_cpu_pct = match level {
        Level::Gaming => Some(c.gaming_cpu_pct),
        Level::Desktop => Some(c.desktop_cpu_pct),
        Level::Idle => None,
    };
    let no_input_throttle = level != Level::Idle && !person_input && !s.manual_gaming
        && !(helper_fresh && s.button);
    Decision {
        level,
        cause,
        selfplay_allowed: !s.ci_active && s.queue_busy.is_none() && level != Level::Gaming,
        train_allowed: level != Level::Gaming,
        farm_cpu_pct,
        no_input_throttle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::default()
    }
    fn fresh(idle: f64) -> Signals {
        Signals { helper_age_s: Some(1.0), input_idle_s: idle, helper_expected: true, ..Default::default() }
    }

    #[test]
    fn idle_box_runs_everything_uncapped() {
        let d = decide(&fresh(900.0), &cfg());
        assert_eq!(d.level, Level::Idle);
        assert!(d.selfplay_allowed && d.train_allowed);
        assert_eq!(d.farm_cpu_pct, None);
        assert!(!d.no_input_throttle);
    }

    #[test]
    fn recent_input_caps_farm() {
        let d = decide(&fresh(5.0), &cfg());
        assert_eq!(d.level, Level::Desktop);
        assert_eq!(d.farm_cpu_pct, Some(50));
        assert!(d.selfplay_allowed);
        assert!(!d.no_input_throttle);
    }

    #[test]
    fn ci_clears_selfplay_but_not_training() {
        let mut s = fresh(900.0);
        s.ci_active = true;
        let d = decide(&s, &cfg());
        assert!(!d.selfplay_allowed);
        assert!(d.train_allowed);
        assert_eq!(d.level, Level::Idle);
    }

    #[test]
    fn game_kills_all_farm_work_even_when_input_idle() {
        let mut s = fresh(900.0); // controller-only games may not register input
        s.game = Some("eldenring.exe".into());
        let d = decide(&s, &cfg());
        assert_eq!(d.level, Level::Gaming);
        assert!(!d.selfplay_allowed && !d.train_allowed);
        assert_eq!(d.farm_cpu_pct, Some(10));
        assert!(d.cause.contains("eldenring.exe"));
        assert!(d.no_input_throttle, "game-only detection is audited");
    }

    #[test]
    fn button_and_manual_are_gaming_and_count_as_a_person() {
        let mut s = fresh(900.0);
        s.button = true;
        let d = decide(&s, &cfg());
        assert_eq!(d.level, Level::Gaming);
        assert!(!d.no_input_throttle);
        let mut s = fresh(900.0);
        s.manual_gaming = true;
        assert_eq!(decide(&s, &cfg()).level, Level::Gaming);
    }

    #[test]
    fn stale_helper_fails_safe_and_is_audited() {
        let mut s = fresh(900.0);
        s.helper_age_s = Some(60.0);
        s.button = true; // stale button state must not be trusted
        let d = decide(&s, &cfg());
        assert_eq!(d.level, Level::Desktop);
        assert!(d.cause.starts_with("helper_lost") && d.cause.contains("silent"));
        assert!(d.no_input_throttle);
        s.helper_age_s = None;
        assert!(decide(&s, &cfg()).cause.contains("never"));
    }

    #[test]
    fn native_linux_without_helper_is_idle() {
        let s = Signals { helper_expected: false, ..Default::default() };
        assert_eq!(decide(&s, &cfg()).level, Level::Idle);
    }

    #[test]
    fn host_gpu_demand_is_gaming_without_a_game_list() {
        // Borderless or controller-only: no game name, no input, but the GPU is busy.
        let mut s = fresh(900.0);
        s.host_gpu_other_pct = Some(60.0);
        let d = decide(&s, &cfg());
        assert_eq!(d.level, Level::Gaming);
        assert!(!d.train_allowed && !d.selfplay_allowed);
        let mut s = fresh(900.0);
        s.host_gpu_other_mb = Some(5000.0);
        assert_eq!(decide(&s, &cfg()).level, Level::Gaming);
        let mut s = fresh(900.0);
        s.host_gpu_other_pct = Some(3.0); // desktop compositing noise
        s.host_gpu_other_mb = Some(900.0);
        assert_eq!(decide(&s, &cfg()).level, Level::Idle);
    }

    #[test]
    fn host_cpu_or_ram_demand_caps_but_keeps_training() {
        let mut s = fresh(900.0);
        s.host_cpu_other_pct = Some(40.0);
        let d = decide(&s, &cfg());
        assert_eq!(d.level, Level::Desktop);
        assert!(d.train_allowed, "Desktop does not kill training (verdict item 5)");
        let mut s = fresh(900.0);
        s.host_free_ram_mb = Some(1500.0);
        let d = decide(&s, &cfg());
        assert_eq!(d.level, Level::Desktop);
        assert!(d.cause.contains("RAM"));
    }

    #[test]
    fn validate_queue_clears_selfplay_like_ci() {
        let mut s = fresh(900.0);
        s.queue_busy = Some("validate queue".into());
        let d = decide(&s, &cfg());
        assert!(!d.selfplay_allowed && d.train_allowed);
        assert_eq!(d.level, Level::Idle);
    }
}
