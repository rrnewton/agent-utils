//! Machine-wide counters. Only the aggregate values leave the worker.
use crate::{FarmLoad, HostLoad, MachineUse, Pressure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Counters {
    total: u64,
    idle: u64,
    background: BTreeMap<PathBuf, u64>,
    /// Usage of the farm's outermost groups, foreground included.
    farm: BTreeMap<PathBuf, u64>,
    /// Throttled time of those groups and every group inside them.
    throttled: BTreeMap<PathBuf, u64>,
}

/// How often a machine is measured.
const SAMPLE: Duration = Duration::from_secs(15);
/// A longer gap means the machine slept, so the difference says nothing.
const STALE: Duration = Duration::from_secs(45);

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

/// A `name value` line of a cgroup's cpu.stat.
fn stat(group: &Path, name: &str) -> Option<u64> {
    std::fs::read_to_string(group.join("cpu.stat"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix(name)?.trim().parse().ok())
}

/// The groups no other one contains. The kernel already adds a group's
/// children to its usage, so counting both would count the work twice.
fn outermost(mut groups: Vec<PathBuf>) -> Vec<PathBuf> {
    groups.sort();
    groups.dedup();
    let mut out: Vec<PathBuf> = Vec::new();
    for g in groups {
        // Component-wise and sorted, so a parent always comes first.
        if !out.iter().any(|o| g.starts_with(o)) {
            out.push(g);
        }
    }
    out
}

/// `group` and what is inside it. Unlike usage, throttled time is counted
/// only for the group whose own limit was hit.
fn inside(group: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    out.push(group.to_owned());
    if depth == 0 || out.len() >= 256 {
        return;
    }
    for e in std::fs::read_dir(group).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            inside(&e.path(), depth - 1, out);
        }
    }
}

/// The group this worker runs in: its service, or the farm slice around it.
fn own_group() -> Option<PathBuf> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = text.lines().find_map(|l| l.strip_prefix("0::/"))?;
    // Started by hand, a worker shares its login's group with other programs.
    path.ends_with(".service")
        .then(|| Path::new("/sys/fs/cgroup").join(path))
}

fn pressure_of(text: &str) -> Option<u8> {
    let some = text.lines().find(|l| l.starts_with("some "))?;
    let v: f64 = some
        .split_whitespace()
        .find_map(|f| f.strip_prefix("avg60="))?
        .parse()
        .ok()?;
    Some(v.clamp(0.0, 100.0).round() as u8)
}

fn pressure(file: impl Fn(&str) -> PathBuf) -> Pressure {
    let read = |name| pressure_of(&std::fs::read_to_string(file(name)).ok()?);
    Pressure {
        cpu: read("cpu"),
        memory: read("memory"),
        io: read("io"),
    }
}

/// (running or waiting, all) from `/proc/loadavg`.
fn queue(text: &str) -> Option<(u32, u32)> {
    let (run, all) = text.split_whitespace().nth(3)?.split_once('/')?;
    Some((run.parse().ok()?, all.parse().ok()?))
}

/// Extract a concise, single-line CPU model name from `/proc/cpuinfo`.
pub(crate) fn parse_cpu_model(text: &str) -> Option<String> {
    let raw = text.lines().find_map(|line| {
        let (key, val) = line.split_once(':')?;
        let k = key.trim();
        if matches!(k, "model name" | "Model" | "Hardware") {
            let v = val.trim();
            (!v.is_empty()).then_some(v)
        } else {
            None
        }
    })?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = crate::clean_text(&collapsed);
    if cleaned.is_empty() {
        return None;
    }
    Some(crate::truncate_str(&cleaned, 128))
}

fn host_load(state: &Path, meminfo: &str, cpu_model: Option<&str>) -> Option<HostLoad> {
    let (run_queue, processes) = queue(&std::fs::read_to_string("/proc/loadavg").ok()?)?;
    let disk = crate::image_gc::statvfs(state).ok()?;
    Some(HostLoad {
        threads: u32::try_from(std::thread::available_parallelism().ok()?.get()).ok()?,
        run_queue,
        processes,
        memory_free_bytes: meminfo_kb(meminfo, "MemAvailable:")? * 1024,
        disk_free_bytes: disk.capacity_bytes().saturating_sub(disk.used_bytes()),
        pressure: pressure(|r| Path::new("/proc/pressure").join(r)),
        memory_total_bytes: meminfo_kb(meminfo, "MemTotal:").map(|kb| kb.saturating_mul(1024)),
        disk_total_bytes: Some(disk.capacity_bytes()),
        cpu_model: cpu_model.map(str::to_string),
    })
}

fn farm_load(a: &Counters, b: &Counters, elapsed: Duration) -> FarmLoad {
    let ms = u64::try_from(elapsed.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    // A group that is new or gone has no difference; its first or last
    // seconds are missing rather than wrong.
    let grown = |a: &BTreeMap<PathBuf, u64>, b: &BTreeMap<PathBuf, u64>| -> u64 {
        b.iter()
            .filter_map(|(p, v)| v.checked_sub(*a.get(p)?))
            .sum()
    };
    let mut out = FarmLoad {
        sample_ms: ms,
        // Microseconds of CPU per millisecond are thousandths of a CPU.
        cpu_millicores: grown(&a.farm, &b.farm) / ms,
        throttled_ms: grown(&a.throttled, &b.throttled) / 1000,
        ..Default::default()
    };
    for group in b.farm.keys() {
        out.processes += std::fs::read_to_string(group.join("pids.current"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let p = pressure(|r| group.join(format!("{r}.pressure")));
        out.pressure.cpu = out.pressure.cpu.max(p.cpu);
        out.pressure.memory = out.pressure.memory.max(p.memory);
        out.pressure.io = out.pressure.io.max(p.io);
    }
    out
}

/// `jobs` are the running ones as (id, generation, runs in the background).
fn counters(soak: Option<&Path>, state: &Path, jobs: Vec<(String, u64, bool)>) -> Option<Counters> {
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
    let (behind, front): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|j| j.2);
    let scopes = |jobs: Vec<(String, u64, bool)>| {
        let ids = jobs.into_iter().map(|(id, g, _)| (id, g)).collect();
        container_groups(&root, &state.join("attempts"), ids)
    };
    groups.extend(scopes(behind));
    let mut farm = groups.clone();
    farm.extend(scopes(front));
    farm.push(root.join("farm.slice"));
    farm.extend(own_group());
    for group in groups {
        if let Some(us) = stat(&group, "usage_usec ") {
            out.background.insert(group, us);
        }
    }
    for group in outermost(farm) {
        let Some(us) = stat(&group, "usage_usec ") else {
            continue;
        };
        let mut all = Vec::new();
        inside(&group, 3, &mut all);
        for g in all {
            if let Some(us) = stat(&g, "throttled_usec ") {
                out.throttled.insert(g, us);
            }
        }
        out.farm.insert(group, us);
    }
    Some(out)
}

fn meminfo_kb(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        line.strip_prefix(name)?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

fn memory(text: &str) -> Option<u8> {
    let total = meminfo_kb(text, "MemTotal:")?;
    Some(percent(
        total.checked_sub(meminfo_kb(text, "MemAvailable:")?)?,
        total,
    ))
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
    cpu_model: Option<String>,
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
        let cpu_model = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|text| parse_cpu_model(&text));
        Self {
            last: Instant::now(),
            previous: counters(soak, state, Vec::new()),
            machine,
            cpu_model,
            latest: None,
        }
    }

    pub(crate) fn sample(
        &mut self,
        state: &Path,
        soak: Option<&Path>,
        jobs: impl FnOnce() -> Vec<(String, u64, bool)>,
    ) -> Option<MachineUse> {
        if self.last.elapsed() < SAMPLE {
            return self.latest.clone();
        }
        let elapsed = self.last.elapsed();
        self.last = Instant::now();
        let next = counters(soak, state, jobs());
        let prev = std::mem::replace(&mut self.previous, next);
        self.latest = None;
        if elapsed > STALE {
            return None;
        }
        let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        let (prev, next) = (prev.as_ref()?, self.previous.as_ref()?);
        let (foreground, background) = split(prev, next, ticks)?;
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        self.latest = Some(MachineUse {
            machine: self.machine.clone()?,
            at_ms: crate::now_ms(),
            foreground,
            background,
            memory: memory(&meminfo),
            disk: crate::image_gc::statvfs(state)
                .ok()
                .map(|d| percent(d.used_bytes(), d.capacity_bytes())),
            gpu: gpu(),
            host: host_load(state, &meminfo, self.cpu_model.as_deref()),
            farm: Some(farm_load(prev, next, elapsed)),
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

    #[test]
    fn kernel_files_are_read_as_the_kernel_writes_them() {
        let psi = "some avg10=12.84 avg60=19.50 avg300=21.89 total=20211342562\n\
                   full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(pressure_of(psi), Some(20));
        assert_eq!(
            pressure_of("full avg10=0.00 avg60=9.00 avg300=0 total=0"),
            None
        );
        assert_eq!(
            queue("108.00 103.26 99.90 102/5035 1427432\n"),
            Some((102, 5035))
        );
        assert_eq!(queue("108.00 103.26"), None);
    }

    #[test]
    fn farm_groups_are_counted_once_and_throttling_where_it_happens() {
        let list = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            outermost(list(&[
                "/a/farm.slice/x",
                "/a/farm.slice",
                "/a/farm.slice-2",
                "/a/farm.slice"
            ])),
            list(&["/a/farm.slice", "/a/farm.slice-2"])
        );
        let temp = std::env::temp_dir().join(format!("farmd-groups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        let job = temp.join("jobs.slice/box.scope");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("cpu.stat"), "usage_usec 7\nthrottled_usec 90\n").unwrap();
        let mut all = Vec::new();
        inside(&temp, 3, &mut all);
        assert_eq!(all.len(), 3);
        assert_eq!(stat(&all[2], "throttled_usec "), Some(90));
        std::fs::remove_dir_all(&temp).unwrap();

        let (mut a, mut b) = (Counters::default(), Counters::default());
        a.farm.insert("/none/old".into(), 5_000_000);
        b.farm.insert("/none/old".into(), 35_000_000);
        // Started in between: unknown, not thirty CPUs at once.
        b.farm.insert("/none/new".into(), 400_000_000);
        a.throttled.insert("/none/old/in".into(), 0);
        b.throttled.insert("/none/old/in".into(), 2_000_000);
        let f = farm_load(&a, &b, Duration::from_secs(15));
        assert_eq!(
            (f.cpu_millicores, f.throttled_ms, f.sample_ms),
            (2000, 2000, 15_000)
        );
    }

    #[test]
    fn a_real_sample_of_this_machine_is_valid() {
        let temp = std::env::temp_dir().join(format!("farmd-real-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let mut s = Sampler::new("key", None, &temp);
        s.last = Instant::now().checked_sub(SAMPLE).unwrap();
        // The tick counters need a moment to move.
        std::thread::sleep(Duration::from_millis(60));
        let u = s.sample(&temp, None, Vec::new).expect("a sample");
        assert!(u.valid(), "{u:?}");
        let host = u.host.expect("host values");
        assert!(host.processes > 0 && host.memory_free_bytes > 0 && host.disk_free_bytes > 0);
        assert!(host
            .memory_total_bytes
            .is_some_and(|m| m >= host.memory_free_bytes));
        assert!(host
            .disk_total_bytes
            .is_some_and(|d| d >= host.disk_free_bytes));
        assert_eq!(last(&temp).unwrap().unwrap().farm, u.farm);
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn cpu_model_parses_x86_and_arm_cpuinfo() {
        assert_eq!(
            parse_cpu_model("processor\t: 0\nmodel name\t: AMD  Ryzen 7  9800X3D\n").as_deref(),
            Some("AMD Ryzen 7 9800X3D")
        );
        assert_eq!(
            parse_cpu_model("Hardware\t: Raspberry Pi 5\n").as_deref(),
            Some("Raspberry Pi 5")
        );
        assert_eq!(parse_cpu_model("processor\t: 0\n"), None);
    }
}
