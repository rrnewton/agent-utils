//! Machine-wide counters. Only the aggregate values leave the worker.
use crate::MachineUse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Counters {
    total: u64,
    idle: u64,
    background: BTreeMap<PathBuf, u64>,
}

fn cpu(text: &str) -> Option<Counters> {
    // guest and guest_nice are already included in user and nice.
    let fields = text
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some(Counters {
        total: fields.iter().sum(),
        idle: *fields.get(3)? + fields.get(4)?,
        ..Default::default()
    })
}

fn percent(part: u64, total: u64) -> u8 {
    ((part as u128 * 100 + total as u128 / 2) / total.max(1) as u128).min(100) as u8
}

fn split(a: &Counters, b: &Counters, ticks: u64) -> Option<(u8, u8)> {
    let total = b.total.checked_sub(a.total)?;
    if total == 0 || ticks == 0 {
        return None;
    }
    let busy = total.checked_sub(b.idle.checked_sub(a.idle)?)?;
    let micros: u64 = b
        .background
        .iter()
        .map(|(p, v)| v.saturating_sub(*a.background.get(p).unwrap_or(&0)))
        .sum();
    let all = percent(busy, total);
    let bg = percent(
        micros.saturating_mul(ticks),
        total.saturating_mul(1_000_000),
    )
    .min(all);
    Some((all - bg, bg))
}

fn container_groups(root: &Path, attempts: &Path, jobs: Vec<(String, u64)>) -> Vec<PathBuf> {
    // Use only IDs the local runtime wrote for admitted background jobs.
    // A user's unrelated low-priority container remains foreground. Dedicated
    // farm slices are accounted in aggregate, so never visit their children.
    let mut groups = Vec::new();
    for (id, generation) in jobs {
        let cid = attempts
            .join(format!("{id}-g{generation}"))
            .join("container.id");
        let Ok(raw) = std::fs::read_to_string(cid) else {
            continue;
        };
        let hash = raw.trim();
        if crate::sha256_id(hash) {
            let scope = format!("libpod-{hash}.scope");
            groups.extend([
                root.join(&scope),
                root.join("user.slice").join(&scope),
                root.join("app.slice").join(&scope),
            ]);
        }
    }
    groups
}

fn counters(soak: Option<&Path>, state: &Path, jobs: Vec<(String, u64)>) -> Option<Counters> {
    let mut out = cpu(&std::fs::read_to_string("/proc/stat").ok()?)?;
    let uid = unsafe { libc::geteuid() };
    let root = PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service"
    ));
    let mut groups = vec![
        root.join("selfplay.slice"),
        root.join("farm.slice/farm-selfplay.slice"),
    ];
    if let Some(path) = soak {
        groups.push(path.to_owned());
    }
    groups.extend(container_groups(&root, &state.join("attempts"), jobs));
    for group in groups {
        if let Ok(stats) = std::fs::read_to_string(group.join("cpu.stat")) {
            if let Some(us) = stats
                .lines()
                .find_map(|l| l.strip_prefix("usage_usec ")?.parse().ok())
            {
                out.background.insert(group, us);
            }
        }
    }
    Some(out)
}

fn memory(text: &str) -> Option<u8> {
    let kb = |name: &str| {
        text.lines().find_map(|line| {
            line.strip_prefix(name)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    let total = kb("MemTotal:")?;
    Some(percent(total.checked_sub(kb("MemAvailable:")?)?, total))
}

fn gpu() -> Option<u8> {
    // Optional DRM busy counter only. Never spawn an external GPU probe.
    std::fs::read_dir("/sys/class/drm")
        .ok()?
        .flatten()
        .filter_map(|entry| {
            std::fs::read_to_string(entry.path().join("device/gpu_busy_percent"))
                .ok()?
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|n| *n <= 100)
        })
        .max()
}

pub(crate) fn last(state: &Path) -> Result<Option<MachineUse>, String> {
    let data = match std::fs::read(state.join("machine-use.json")) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read the machine report: {e}")),
    };
    serde_json::from_slice::<MachineUse>(&data)
        .ok()
        .filter(MachineUse::valid)
        .map(Some)
        .ok_or_else(|| "Invalid machine report".to_string())
}

pub(crate) struct Sampler {
    last: Instant,
    previous: Option<Counters>,
    machine: Option<String>,
    latest: Option<MachineUse>,
}
impl Sampler {
    pub(crate) fn new(server: &str, soak: Option<&Path>, state: &Path) -> Self {
        // Farm-specific, shared within one boot. Prefer the OS machine ID
        // for continuity across reboots. Never transmit the source identifier.
        let machine = ["/etc/machine-id", "/proc/sys/kernel/random/boot_id"]
            .into_iter()
            .find_map(|path| {
                std::fs::read_to_string(path)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .map(|id| {
                crate::sha256_hex(format!("farmd/usage/v1/{server}/{}", id.trim()).as_bytes())
            });
        Self {
            last: Instant::now(),
            previous: counters(soak, state, Vec::new()),
            machine,
            latest: None,
        }
    }

    pub(crate) fn sample(
        &mut self,
        state: &Path,
        soak: Option<&Path>,
        jobs: impl FnOnce() -> Vec<(String, u64)>,
    ) -> Option<MachineUse> {
        if self.last.elapsed() < Duration::from_secs(60) {
            return self.latest.clone();
        }
        let elapsed = self.last.elapsed();
        self.last = Instant::now();
        let next = counters(soak, state, jobs());
        let prev = std::mem::replace(&mut self.previous, next);
        self.latest = None;
        if elapsed > Duration::from_secs(100) {
            return None;
        }
        let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        let (foreground, background) = split(prev.as_ref()?, self.previous.as_ref()?, ticks)?;
        self.latest = Some(MachineUse {
            machine: self.machine.clone()?,
            at_ms: crate::now_ms(),
            foreground,
            background,
            memory: std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|s| memory(&s)),
            disk: crate::image_gc::statvfs(state)
                .ok()
                .map(|d| percent(d.used_bytes(), d.capacity_bytes())),
            gpu: gpu(),
        });
        if let Err(e) = crate::atomic_write(
            &state.join("machine-use.json"),
            &serde_json::to_vec(&self.latest).unwrap(),
        ) {
            eprintln!("farmd worker: cannot save machine report: {e}");
        }
        self.latest.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_recorded_background_container_ids_can_name_a_scope() {
        let temp = std::env::temp_dir().join(format!("farmd-sample-{}", std::process::id()));
        let attempt = temp.join("job-1-g3");
        std::fs::create_dir_all(&attempt).unwrap();
        let id = attempt.join("container.id");
        let groups = || container_groups(Path::new("/scopes"), &temp, vec![("job-1".into(), 3)]);
        assert!(groups().is_empty());
        std::fs::write(&id, "../wrong").unwrap();
        assert!(groups().is_empty());
        let hash = "a".repeat(64);
        std::fs::write(id, &hash).unwrap();
        let paths = groups();
        assert!(paths.contains(&PathBuf::from(format!(
            "/scopes/user.slice/libpod-{hash}.scope"
        ))));
        assert!(!paths
            .iter()
            .any(|p| p.starts_with("/scopes/selfplay.slice")));
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn recorded_host_counts_guest_once_and_separates_idle_work() {
        let mut first = cpu("cpu  100 0 100 500 20 0 0 0 10 0").unwrap();
        let mut last = cpu("cpu  400 0 200 590 30 0 0 0 40 0").unwrap();
        first.background.insert("idle.slice".into(), 1_000_000);
        last.background.insert("idle.slice".into(), 4_000_000);
        assert_eq!(split(&first, &last, 100), Some((20, 60)));
        assert_eq!(split(&last, &first, 100), None);
        assert_eq!(split(&last, &last, 100), None);
        assert_eq!(memory("MemTotal: 1000 kB\nMemAvailable: 470 kB"), Some(53));
        assert_eq!(memory("MemTotal: 1000 kB"), None);
    }
}
