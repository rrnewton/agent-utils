//! Per-job CPU width (#3008 job-farm-prototype): thread-cap
//! environment by default, a CPU set only where a profile opts in,
//! beside the quota that bounds how much a job can use.
//!
//! A `cpu.max` / `--cpus` quota alone leaves `nproc` and every
//! parallelism probe built on affinity at the host width (measured:
//! 316 under a 1.5-core quota), so tools that size themselves that
//! way spawn host-many threads. Pinning by default would fix the
//! probe at the cost of the scheduler's freedom to put quota-fitting
//! work on whichever CPUs are idle, so the default is quota plus
//! [`thread_env`]: the standard thread- and job-count variables set
//! to `ceil(millicores / 1000)` (500 millicores one, 1500 two).
//! That is advisory — a tool that reads none of them still sees
//! the host affinity (`nproc` may too: GNU `nproc` honours
//! `OMP_NUM_THREADS`, `nproc --all` and `sched_getaffinity` do
//! not). A profile that needs the visible
//! width itself sets `"cpuset": true` and also gets that many
//! distinct CPUs, as a container `--cpuset-cpus` or a governed job
//! cgroup's `cpuset.cpus`, with the quota unchanged: the set bounds
//! which CPUs and how many are visible, never how much CPU time is
//! granted.
//!
//! One allocator per worker for the opt-in sets, decided at admission
//! under the accounting lock and held until that accounting is
//! released (unproven custody included, so a maybe-live container's
//! CPUs are never reissued); an unpinned job holds and reserves
//! none, so it never narrows a pinned neighbour's choice.
//! CPUs no pinned job holds win first, so sets are disjoint whenever
//! the allowed pool has room at admission; past that — eight 500-
//! millicore jobs on four CPUs — a job takes the least-loaded CPUs
//! rather than refusing work admission already fits by quota. Running
//! jobs are never migrated to defragment, topology (SMT, NUMA) is not
//! consulted, and another worker on the same box allocates blind to
//! this one: a visible width and less inter-job contention, not CPU
//! isolation (nothing here reserves CPUs from the rest of the host).

use std::collections::BTreeMap;
use std::path::PathBuf;

/// The whole-CPU width a declaration presents: `ceil(millicores /
/// 1000)`, at least one. The one derivation behind both the
/// thread-cap environment and an opt-in set's size, so the two can
/// never disagree about a shape.
pub fn width(millicores: u64) -> u64 {
    millicores.div_ceil(1000).max(1)
}

/// Thread- and job-count environment for one enforced job, every
/// value [`width`] of its declaration (`MAKEFLAGS` as `-j<width>`).
///
/// The variables common runtimes and build tools actually read,
/// set over whatever the worker or image carried — an ambient
/// host-wide value is exactly what they replace, `MAKEFLAGS`
/// included (replaced, not merged). Advisory by nature: an
/// explicit flag in the profile argv, or the payload re-exporting
/// a variable, wins, and a tool that reads none of these or probes
/// affinity still sees the host unless the profile opted
/// into a cpuset. I/O pools (`UV_THREADPOOL_SIZE`) are deliberately
/// absent: they are not CPU width.
pub fn thread_env(millicores: u64) -> Vec<(&'static str, String)> {
    let n = width(millicores);
    let mut env: Vec<(&'static str, String)> = [
        "OMP_NUM_THREADS",
        "OPENBLAS_NUM_THREADS",
        "MKL_NUM_THREADS",
        "BLIS_NUM_THREADS",
        "NUMEXPR_NUM_THREADS",
        "NUMBA_NUM_THREADS",
        "RAYON_NUM_THREADS",
        "TOKIO_WORKER_THREADS",
        "CARGO_BUILD_JOBS",
        "RUST_TEST_THREADS",
        "NEXTEST_TEST_THREADS",
        "CMAKE_BUILD_PARALLEL_LEVEL",
        "GOMAXPROCS",
        "JULIA_NUM_THREADS",
        "POLARS_MAX_THREADS",
        "PYTEST_XDIST_AUTO_NUM_WORKERS",
        "TF_NUM_INTRAOP_THREADS",
        "TF_NUM_INTEROP_THREADS",
    ]
    .into_iter()
    .map(|k| (k, n.to_string()))
    .collect();
    env.push(("MAKEFLAGS", format!("-j{n}")));
    env
}

/// Parse a kernel CPU list (`0-3,8,10-11`) into sorted, distinct CPUs.
/// `None` on anything else, reversed or absurdly wide ranges included.
pub fn parse(s: &str) -> Option<Vec<u32>> {
    let mut cpus = Vec::new();
    for part in s.trim().split(',') {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?),
            None => {
                let a = part.parse::<u32>().ok()?;
                (a, a)
            }
        };
        if b < a || cpus.len() as u64 + u64::from(b - a) + 1 > 16_384 {
            return None;
        }
        cpus.extend(a..=b);
    }
    cpus.sort_unstable();
    cpus.dedup();
    (!cpus.is_empty()).then_some(cpus)
}

/// Render CPUs as a kernel CPU list, contiguous runs as ranges — the
/// form `cpuset.cpus` reads back and `--cpuset-cpus` accepts.
pub fn render(cpus: &[u32]) -> String {
    let mut cpus = cpus.to_vec();
    cpus.sort_unstable();
    cpus.dedup();
    let mut parts = Vec::new();
    let mut it = cpus.into_iter().peekable();
    while let Some(a) = it.next() {
        let mut b = a;
        while it.peek() == Some(&(b + 1)) {
            b = it.next().unwrap();
        }
        parts.push(if a == b {
            a.to_string()
        } else {
            format!("{a}-{b}")
        });
    }
    parts.join(",")
}

/// The CPUs this worker may hand out, read fresh at each admission:
/// its own affinity (`Cpus_allowed_list`, which a payload inherits and
/// the kernel already intersects with any cpuset) narrowed by its
/// cgroup's `cpuset.cpus.effective` where one is readable. Assigning
/// only inside both means a governed payload's inherited affinity can
/// never trim its set, and a container's set stays inside whatever
/// enclosing slot cpuset the worker runs under, even where the runtime
/// creates containers in a wider parent. The pool is the allowed set,
/// not the configured core count: configured CPU is a quota admission
/// accounts in millicores, and eight half-core jobs visible as one CPU
/// each need eight distinct CPUs to be disjoint at all.
pub fn allowed() -> Result<Vec<u32>, String> {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let affinity = status
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
        .and_then(parse)
        .ok_or("cpuset-unavailable: no Cpus_allowed_list in /proc/self/status")?;
    let own = std::fs::read_to_string("/proc/self/cgroup")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("0::").map(str::to_string));
    let effective = own.and_then(|rel| {
        let dir = PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
        parse(&std::fs::read_to_string(dir.join("cpuset.cpus.effective")).ok()?)
    });
    let pool: Vec<u32> = match &effective {
        Some(e) => affinity.into_iter().filter(|c| e.contains(c)).collect(),
        None => affinity,
    };
    if pool.is_empty() {
        Err("cpuset-unavailable: affinity and cpuset.cpus.effective are disjoint".into())
    } else {
        Ok(pool)
    }
}

/// Allocate `ceil(millicores / 1000)` CPUs from `pool` against the
/// sets running jobs hold (each with its declared millicores).
///
/// A CPU's load is the sum of each holder's millicores spread over its
/// set (1500 over two CPUs loads each by 750), so an unheld CPU — load
/// zero — always wins and sharing lands on the lightest holders, not
/// merely the fewest. Ties break by CPU id, so the choice is
/// deterministic. A declaration wider than the pool takes the whole
/// pool: quota above the allowed hardware was never deliverable, and
/// refusing it here would wedge a job every other check admitted
/// (a governed base is clamped by cpuset and affinity, so only an
/// over-configured ungoverned worker reaches that case). Held CPUs
/// the pool no longer names (hot-unplug, a narrowed ancestor) score
/// nothing; their jobs keep the set they were given.
pub fn allocate(pool: &[u32], held: &[(u64, &[u32])], millicores: u64) -> Vec<u32> {
    let mut load: BTreeMap<u32, u64> = pool.iter().map(|c| (*c, 0)).collect();
    for (milli, cpus) in held {
        if cpus.is_empty() {
            continue;
        }
        // Microcores, so spreading a small declaration over a wide
        // set does not round its load away to a false zero.
        let share = (milli.saturating_mul(1000) / cpus.len() as u64).max(1);
        for c in *cpus {
            if let Some(l) = load.get_mut(c) {
                *l = l.saturating_add(share);
            }
        }
    }
    let mut ranked: Vec<(u64, u32)> = load.into_iter().map(|(c, l)| (l, c)).collect();
    ranked.sort_unstable();
    let width = (width(millicores) as usize).min(pool.len());
    let mut cpus: Vec<u32> = ranked.into_iter().take(width).map(|(_, c)| c).collect();
    cpus.sort_unstable();
    cpus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_width_disjoint_then_least_loaded() {
        // Ceil, never round or floor: any fraction sees a whole CPU,
        // an exact core no spare.
        for (milli, width) in [(1, 1), (500, 1), (1000, 1), (1001, 2), (1500, 2), (4000, 4)] {
            assert_eq!(allocate(&[0, 1, 2, 3], &[], milli).len(), width, "{milli}");
        }
        // Disjoint while the pool has room, from a non-contiguous pool
        // (an enclosing cpuset need not start at zero or be dense).
        let pool = [4, 5, 9, 10, 11, 12];
        let a = allocate(&pool, &[], 1500);
        let b = allocate(&pool, &[(1500, &a)], 1500);
        assert_eq!(a, [4, 5]);
        assert_eq!(b, [9, 10], "unheld CPUs win over sharing");
        // Room for one unheld plus sharing: the unheld are taken, and
        // no third job is refused for want of disjointness.
        let c = allocate(&pool, &[(1500, &a), (1500, &b)], 2500);
        assert_eq!(c, [4, 11, 12]);
        // Sharing follows declared load, not holder count: a 100-
        // millicore job's CPU beats a whole core's, and 1500 spread
        // over two (750 each) beats 1000 on one.
        assert_eq!(allocate(&[0, 1], &[(100, &[0]), (1000, &[1])], 500), [0]);
        assert_eq!(
            allocate(&[0, 1, 2], &[(1500, &[0, 1]), (1000, &[2])], 500),
            [0]
        );
        // Eight half cores on four CPUs: every CPU ends up holding
        // exactly two, none stacked while another sat lighter.
        let mut held: Vec<(u64, Vec<u32>)> = vec![];
        for _ in 0..8 {
            let view: Vec<(u64, &[u32])> = held.iter().map(|(m, c)| (*m, &c[..])).collect();
            held.push((500, allocate(&[0, 1, 2, 3], &view, 500)));
        }
        for cpu in 0..4 {
            assert_eq!(held.iter().filter(|(_, c)| c == &[cpu]).count(), 2, "{cpu}");
        }
        // A released set is reissued whole; a wider-than-pool
        // declaration takes the pool, not a refusal.
        assert_eq!(allocate(&pool, &[(1500, &b)], 1500), [4, 5]);
        assert_eq!(allocate(&[2, 3], &[], 8000), [2, 3]);
        // A held CPU the pool no longer names scores nothing.
        assert_eq!(allocate(&[0, 1], &[(1000, &[7])], 500), [0]);
    }

    #[test]
    fn thread_env_is_the_declared_width() {
        // Same ceil as a set: a fraction one thread, never zero or
        // the host; an exact core no spare.
        for (milli, n) in [(1, 1), (500, 1), (1000, 1), (1001, 2), (1500, 2), (8000, 8)] {
            let env = thread_env(milli);
            let get = |k: &str| {
                env.iter()
                    .find(|(x, _)| *x == k)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or_else(|| panic!("{k} missing at {milli}"))
            };
            for k in [
                "OMP_NUM_THREADS",
                "OPENBLAS_NUM_THREADS",
                "MKL_NUM_THREADS",
                "RAYON_NUM_THREADS",
                "TOKIO_WORKER_THREADS",
                "CARGO_BUILD_JOBS",
                "RUST_TEST_THREADS",
                "CMAKE_BUILD_PARALLEL_LEVEL",
                "GOMAXPROCS",
            ] {
                assert_eq!(get(k), n.to_string(), "{k} at {milli}");
            }
            assert_eq!(get("MAKEFLAGS"), format!("-j{n}"), "at {milli}");
            // No duplicates (a runtime would take one silently), and
            // every plain count is the width, none left host-wide.
            let mut keys: Vec<&str> = env.iter().map(|(k, _)| *k).collect();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), env.len());
            assert!(env
                .iter()
                .all(|(k, v)| *k == "MAKEFLAGS" || *v == n.to_string()));
            assert_eq!(width(milli), n);
        }
    }

    #[test]
    fn cpu_lists_round_trip_and_pool_is_real() {
        assert_eq!(parse("0-3,8,10-11"), Some(vec![0, 1, 2, 3, 8, 10, 11]));
        assert_eq!(parse(" 5\n"), Some(vec![5]));
        assert_eq!(parse("3,0-2,2"), Some(vec![0, 1, 2, 3]));
        for bad in ["", "3-1", "a", "0-", "0-999999", "1,,2", "-1"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        assert_eq!(render(&[11, 0, 1, 2, 3, 8, 10]), "0-3,8,10-11");
        assert_eq!(render(&[5]), "5");
        assert_eq!(parse(&render(&[4, 5, 9])), Some(vec![4, 5, 9]));
        // This process is allowed somewhere, and the pool never names
        // a CPU outside its own affinity.
        let pool = allowed().unwrap();
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let affinity = parse(
            status
                .lines()
                .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
                .unwrap(),
        )
        .unwrap();
        assert!(!pool.is_empty() && pool.iter().all(|c| affinity.contains(c)));
    }
}
