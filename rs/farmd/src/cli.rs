//! Bounded hand-rolled CLI: `quickstart`, `userguide`, `--help`, and
//! per-subcommand help, per repository convention.

use crate::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const USAGE: &str = "\
farmd -- loopback pull-worker job farm prototype (slice 1, #3008 job-farm-prototype)

Whole runs spread over workers that only dial out and claim only when the
local box says yes. Jobs name a worker-configured profile, never a command.
Loopback only, no TLS: not wide-area safety. Host or pinned-container profiles.

Usage: farmd <command> [options]     (farmd help <command> for details)
  quickstart   first farm in a few minutes
  userguide    every rule, default, and refusal
  token mint   mint a submitter|worker|admin token (hash stored, shown once)
  identity     print the server public key clients pin (--server-key)
  serve        queue server on a loopback listener
  worker       pull worker from a strict JSON config
  doctor       runtime discovery: version, rootless, storage, pinned image, gaps
  submit       submit a whole run (optional git bundle at an exact commit)
  status       one job plus why it waits
  queue        all visible jobs and workers (--explain adds the reasons)
  cancel       cancel a queued job or tombstone a running one
  wait         poll until terminal (exit 0 only on succeeded)
  collect      write job.json, the log, and hashed artifacts to a directory
  ping         connectivity and identity for any role (claims nothing)
  governor     probe|status for a governed worker config
  unit-templates  print-only systemd user units (server, tunnel, worker)
  --version    version

Client options on submit/status/queue/cancel/wait/collect/worker:
  --server ADDR       default 127.0.0.1:7411, or unix:/abs/path
  --token-file FILE   mode-600 token file (required; tokens never ride argv)
  --server-key HEX    pinned server public key (required; farmd identity)
";

/// An executable file of this name on `PATH` (an empty entry is the
/// current directory, as exec would have it).
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| {
        std::fs::metadata(d.join(name))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

fn help(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "token" => "farmd token mint --state DIR --id ID --role submitter|worker|admin\n  Prints a 256-bit token once; only its SHA-256 is stored under DIR/tokens/.\n  Save it mode 600:  (umask 077; farmd token mint ... > w1.token)\n",
        "identity" => "farmd identity --state DIR\n  Prints the server Ed25519 public key (64 hex), creating the mode-600\n  private identity in DIR on first use. Pin it on every client:\n  --server-key HEX. Clients verify a fresh nonce signature before\n  sending any token.\n",
        "serve" => "farmd serve --state DIR [--listen 127.0.0.1:7411] [--lease-ms 15000]\n            [--protected-after-ms 1800000] [--log-cap-bytes 8388608]\n            [--artifact-cap-bytes 67108864] [--connection-deadline-ms 30000]\n            [--worker-stale-ms 60000] [--class-credit ci=7200000]...\n            [--max-queued-jobs 1000] [--max-active-per-submitter 500]\n            [--max-state-bytes 68719476736] [--retain-terminal-jobs 1000]\n            [--attempt-grace-ms 3600000]\n  Loopback or unix:/abs/path only: anything else refuses by name. Port 0\n  picks a free port. Prints one JSON line {\"listening\":...,\"state\":...,\"server_key\":...}. Class credits\n  (ms subtracted from submission time) default ci 7200000, benchmark 3600000,\n  batch 600000, backfill 0; aged protection is decided before credits.\n",
        "worker" => "farmd worker --config FILE --server ADDR --server-key HEX --token-file FILE\n  Strict JSON config: state_dir, slots, cpus, memory_bytes, disk_bytes,\n  labels [], veto_file null, allowed_submitters [], poll_ms 500, renew_ms 5000, setup_timeout_secs 600,\n  profiles {name: {argv: [...{checkout} {work} {job_id}...], classes: [...],\n  executor {kind host|podman|docker|oci-runner, image name@sha256:<64hex>,\n  binary, pids 512, storage_root}, network none|egress|host, cpuset false}}.\n  CPU: quota+thread-cap env (OMP/RAYON/TOKIO/MAKEFLAGS etc at\n  ceil(millicores/1000)); nproc may report the host unless the profile\n  sets cpuset true (container or governed host only). Containers:\n  the profile network (none by default), no runtime socket, only /work (rw)\n  and /checkout (ro), declared CPU/memory; farmd never pulls.\n  An optional governor block (see farmd governor --help) makes host profiles\n  foreground-aware; governed jobs declare memory and disk.\n  While veto_file exists the worker claims nothing. See farmd userguide.\n",
        "doctor" => "farmd doctor [--config FILE]\n  Discovery only: runs no job, pulls nothing, starts no container. With a\n  worker config, one report per profile executor (host, podman, docker,\n  oci-runner): version, rootless, storage root/driver, architecture, pinned\n  image presence, and every missing capability by name. Without one, host\n  plus podman/docker on PATH. Docker is unproven live in this tree; an\n  oci-runner's jobs refuse (limits unenforced). Exits nonzero when any\n  report cannot run jobs.\n",
        "submit" => "farmd submit --idempotency-key K --profile P [--label L] [--class ci]\n             [--bundle FILE --commit FULL40 --tree FULL40] [--cpus 1]\n             [--memory-bytes 0] [--disk-bytes 0] [--exclusive] [--require L]...\n             [--cpu-millicores 500] [--network none|egress|host]\n             [--timeout-secs 3600] [--max-attempts 3] [--output RELPATH]...\n  Classes: ci benchmark batch backfill. No command, environment, or secret\n  may be submitted. A repeat key returns the same job; a changed body refuses.\n",
        "status" => "farmd status --job ID --server ADDR --server-key HEX --token-file FILE\n  The job record plus explain: why it waits, runs, or ended.\n",
        "queue" => "farmd queue [--explain] --server ADDR --server-key HEX --token-file FILE\n  Visible jobs and registered workers; --explain is accepted explicitly\n  (reasons are always included in the JSON).\n",
        "cancel" => "farmd cancel --job ID --server ADDR --server-key HEX --token-file FILE\n  Queued ends cancelled; running gets a tombstone the worker learns on\n  lease renewal, stops its own process group, and reports aborted.\n",
        "wait" => "farmd wait --job ID [--timeout-ms 600000] --server ADDR --server-key HEX --token-file FILE\n  Polls status until terminal; prints the record; exit 0 only on succeeded.\n",
        "collect" => "farmd collect --job ID --out DIR --server ADDR --server-key HEX --token-file FILE\n  Writes DIR/job.json, DIR/job.log, and each artifact at its declared path,\n  verifying every artifact hash against the record.\n",
        "ping" => "farmd ping --server ADDR|unix:PATH --server-key HEX --token-file FILE\n  Any role; returns id, role, version, wire. Claims and reads nothing.\n",
        "governor" => "farmd governor probe|status --config FILE\n  probe: one JSON presence observation. status: the worker's published\n  governor.json with age_ms and stale. Config: governor {profile\n  devserver|desktop, probe {kind login|file|command,...}, cpu/memory\n  floor/ceiling percent, idle_after_secs, ramp_step_percent,\n  ramp_interval_secs, poll_ms, external_cpu_block_percent,\n  host_memory_reserve_percent, cpu_weight, pids_per_job, presence_uids,\n  allow_no_session_idle, disk_quota ext4-image (required)}. See userguide.\n",
        "unit-templates" => "farmd unit-templates [--binary PATH] [--state DIR] [--config FILE]\n  [--socket PATH] [--remote-socket PATH] [--ssh-host HOST]\n  [--token-file FILE] [--server-key HEX]\n  Prints three systemd user units; installs and starts nothing.\n",
        _ => return None,
    })
}

#[derive(Default)]
struct Opts(BTreeMap<String, Vec<String>>);

impl Opts {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.get(k).and_then(|v| v.last()).map(|s| s.as_str())
    }
    fn req(&self, k: &str) -> Result<&str, String> {
        self.get(k)
            .ok_or_else(|| format!("missing --{k} (see farmd --help)"))
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.0.get(k).cloned().unwrap_or_default()
    }
    fn flag(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
    fn num(&self, k: &str, default: u64) -> Result<u64, String> {
        self.get(k).map_or(Ok(default), |v| {
            v.parse()
                .map_err(|_| format!("--{k} {v:?} is not a number"))
        })
    }
}

fn parse_opts(args: &[String], allowed: &[&str], bools: &[&str]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let Some(k) = args[i].strip_prefix("--") else {
            return Err(format!(
                "unexpected argument {:?} (options start --)",
                args[i]
            ));
        };
        if !allowed.contains(&k) && !bools.contains(&k) {
            return Err(format!("unknown option --{k}"));
        }
        if bools.contains(&k) {
            o.0.entry(k.into()).or_default();
            i += 1;
        } else {
            let v = args.get(i + 1).ok_or(format!("--{k} needs a value"))?;
            o.0.entry(k.into()).or_default().push(v.clone());
            i += 2;
        }
    }
    Ok(o)
}

const CLIENT: [&str; 3] = ["server", "token-file", "server-key"];

fn client(o: &Opts) -> Result<(String, String, String), String> {
    Ok((
        o.get("server").unwrap_or("127.0.0.1:7411").into(),
        read_token_file(Path::new(o.req("token-file")?))?,
        o.req("server-key")?.into(),
    ))
}

fn call(
    o: &Opts,
    verb: &str,
    body: serde_json::Value,
    blob: &[u8],
) -> Result<(serde_json::Value, Vec<u8>), String> {
    let (addr, token, key) = client(o)?;
    request(&addr, &key, Some(&token), verb, body, blob)
}

fn print(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap());
}

/// Entry point; returns the process exit code.
pub fn main(args: Vec<String>) -> i32 {
    match run(&args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("farmd: {e}");
            1
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        print!("{USAGE}");
        return Ok(());
    };
    let rest = &args[1..];
    if cmd == "__exec" {
        return governor::exec_helper(rest);
    }
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        print!("{}", help(cmd).unwrap_or(USAGE));
        return Ok(());
    }
    match cmd {
        "--help" | "-h" | "help" => {
            match rest.first() {
                Some(c) => print!("{}", help(c).ok_or(format!("no help for {c}"))?),
                None => print!("{USAGE}"),
            }
            Ok(())
        }
        "quickstart" => {
            print!("{}", include_str!("embedded_quickstart.md"));
            Ok(())
        }
        "userguide" => {
            print!("{}", include_str!("embedded_userguide.md"));
            Ok(())
        }
        "identity" => {
            let o = parse_opts(rest, &["state"], &[])?;
            println!("{}", server::identity(Path::new(o.req("state")?))?);
            Ok(())
        }
        "token" => {
            match rest.first().map(|s| s.as_str()) {
                Some("mint") => {
                    let o = parse_opts(&rest[1..], &["state", "id", "role"], &[])?;
                    println!(
                        "{}",
                        server::mint(Path::new(o.req("state")?), o.req("id")?, o.req("role")?)?
                    );
                }
                Some("list") => {
                    let o = parse_opts(&rest[1..], &["state"], &[])?;
                    for (id, role) in server::token_list(Path::new(o.req("state")?))? {
                        println!("{id}\t{role}");
                    }
                }
                Some("revoke") => {
                    let o = parse_opts(&rest[1..], &["state", "id"], &[])?;
                    server::token_revoke(Path::new(o.req("state")?), o.req("id")?)?;
                    println!("revoked {}", o.req("id")?);
                }
                _ => {
                    return Err(
                        "usage: farmd token mint|list|revoke --state DIR [--id ID] [--role ROLE]"
                            .into(),
                    )
                }
            }
            Ok(())
        }
        "--version" | "version" => {
            println!("farmd {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "ping" => {
            let o = parse_opts(rest, &CLIENT, &[])?;
            print(&call(&o, "ping", json!({}), &[])?.0);
            Ok(())
        }
        "governor" => governor_cli(rest),
        "unit-templates" => unit_templates(rest),
        "serve" => {
            let o = parse_opts(
                rest,
                &[
                    "state",
                    "listen",
                    "lease-ms",
                    "protected-after-ms",
                    "log-cap-bytes",
                    "artifact-cap-bytes",
                    "connection-deadline-ms",
                    "worker-stale-ms",
                    "max-queued-jobs",
                    "max-active-per-submitter",
                    "max-state-bytes",
                    "retain-terminal-jobs",
                    "attempt-grace-ms",
                    "class-credit",
                ],
                &[],
            )?;
            let mut cfg = ServerConfig::new(PathBuf::from(o.req("state")?));
            cfg.lease_ms = o.num("lease-ms", cfg.lease_ms)?;
            cfg.protected_after_ms = o.num("protected-after-ms", cfg.protected_after_ms)?;
            cfg.log_cap = o.num("log-cap-bytes", cfg.log_cap)?;
            cfg.artifact_cap = o.num("artifact-cap-bytes", cfg.artifact_cap)?;
            cfg.connection_deadline_ms =
                o.num("connection-deadline-ms", cfg.connection_deadline_ms)?;
            cfg.worker_stale_ms = o.num("worker-stale-ms", cfg.worker_stale_ms)?;
            cfg.max_queued_jobs = o.num("max-queued-jobs", cfg.max_queued_jobs)?;
            cfg.max_active_per_submitter =
                o.num("max-active-per-submitter", cfg.max_active_per_submitter)?;
            cfg.max_state_bytes = o.num("max-state-bytes", cfg.max_state_bytes)?;
            cfg.retain_terminal_jobs = o.num("retain-terminal-jobs", cfg.retain_terminal_jobs)?;
            cfg.attempt_grace_ms = o.num("attempt-grace-ms", cfg.attempt_grace_ms)?;
            for c in o.all("class-credit") {
                let (k, v) = c
                    .split_once('=')
                    .ok_or(format!("--class-credit {c:?}, want class=ms"))?;
                if !CLASSES.contains(&k) {
                    return Err(format!("bad-class: {k}"));
                }
                cfg.credits_ms.insert(
                    k.into(),
                    v.parse().map_err(|_| format!("--class-credit {c:?}"))?,
                );
            }
            server::serve(cfg, o.get("listen").unwrap_or("127.0.0.1:7411"))
        }
        "worker" => {
            let o = parse_opts(rest, &["config", CLIENT[0], CLIENT[1], CLIENT[2]], &[])?;
            let cfg = worker::load_config(Path::new(o.req("config")?))?;
            if cfg.governor.is_some() {
                governor::ensure_scope(&cfg.state_dir, args)?;
            }
            let (addr, token, key) = client(&o)?;
            worker::run(addr, key, token, cfg)
        }
        "doctor" => {
            let o = parse_opts(rest, &["config"], &[])?;
            let reports: Vec<(String, executor::Executor, String, bool)> = match o.get("config") {
                Some(f) => worker::load_config(Path::new(f))?
                    .profiles
                    .into_iter()
                    .map(|(n, p)| (format!("profile {n}"), p.executor, p.network, p.cpuset))
                    .collect(),
                // Host plus the runtimes actually on PATH, as the help
                // says: probing an absent runtime made a healthy
                // Podman-only box's bare doctor exit nonzero forever.
                // A configured profile above still names its absent
                // binary, because that profile cannot run jobs.
                None => std::iter::once("host")
                    .chain(["podman", "docker"].into_iter().filter(|k| on_path(k)))
                    .map(|k| {
                        (
                            k.into(),
                            executor::Executor {
                                kind: k.into(),
                                ..Default::default()
                            },
                            "none".into(),
                            false,
                        )
                    })
                    .collect(),
            };
            let mut healthy = true;
            if let Some(f) = o.get("config") {
                let cfg = worker::load_config(Path::new(f))?;
                if let Some(g) = &cfg.governor {
                    let (lines, ok) = governor::doctor_lines(
                        &g.resolve()?,
                        cfg.millicores(),
                        cfg.memory_bytes,
                        cfg.cpuset_wanted(),
                    );
                    healthy &= ok;
                    for line in lines {
                        println!("{line}");
                    }
                }
            }
            for (label, ex, network, cpuset) in reports {
                let (lines, ok) = ex.doctor(&label, &network, cpuset);
                healthy &= ok;
                for line in lines {
                    println!("{line}");
                }
            }
            if healthy {
                Ok(())
            } else {
                Err("doctor: a runtime above cannot run jobs (named in its report)".into())
            }
        }
        "submit" => submit(rest),
        "status" | "cancel" => {
            let o = parse_opts(rest, &[CLIENT[0], CLIENT[1], CLIENT[2], "job"], &[])?;
            print(&call(&o, cmd, json!({"job_id": o.req("job")?}), &[])?.0);
            Ok(())
        }
        "queue" => {
            let o = parse_opts(rest, &CLIENT, &["explain"])?;
            // The wire paginates by byte-bounded cursors; the CLI shows
            // the whole queue, skipping nothing a prune moved.
            let (mut jobs, mut workers) = (vec![], vec![]);
            let (mut after, mut after_worker) = (0u64, String::new());
            // Until one page exhausts both collections. A collection
            // exhausted earlier keeps its cursor advanced past its last
            // row (below), so later pages neither repeat it nor refuse a
            // row that registered in the meantime.
            loop {
                let (page, _) = call(
                    &o,
                    "queue",
                    json!({"limit": 100,
                           "after_sequence": after,
                           "after_worker": after_worker}),
                    &[],
                )?;
                let (page_jobs, page_workers) = (
                    page["jobs"].as_array().cloned().unwrap_or_default(),
                    page["workers"].as_array().cloned().unwrap_or_default(),
                );
                if page_jobs.is_empty()
                    && page_workers.is_empty()
                    && (page["next_after_sequence"].is_number()
                        || page["next_after_worker"].is_string())
                {
                    return Err("queue page made no progress".into());
                }
                // Rows and cursors must strictly advance: a relayed
                // endpoint repeating a page is refused, not looped on.
                // The one unchanged cursor a genuine server sends is the
                // worker cursor when job rows took the whole byte budget
                // (no worker rows, but job rows arrived).
                let sequences: Vec<u64> = page_jobs
                    .iter()
                    .filter_map(|j| j["job"]["sequence"].as_u64())
                    .collect();
                let ids: Vec<&str> = page_workers
                    .iter()
                    .filter_map(|w| w["id"].as_str())
                    .collect();
                if sequences.len() != page_jobs.len()
                    || ids.len() != page_workers.len()
                    || sequences.iter().any(|n| *n <= after)
                    || sequences.windows(2).any(|w| w[1] <= w[0])
                    || ids.iter().any(|id| *id <= after_worker.as_str())
                    || ids.windows(2).any(|w| w[1] <= w[0])
                {
                    return Err("queue page made no progress: repeated rows".into());
                }
                let (no_workers, had_jobs) = (page_workers.is_empty(), !page_jobs.is_empty());
                let (last_seq, last_id) = (
                    sequences.last().copied(),
                    ids.last().map(|id| id.to_string()),
                );
                jobs.extend(page_jobs);
                workers.extend(page_workers);
                // No next cursor still advances past the last row seen:
                // leaving it behind makes the server repeat an exhausted
                // collection on every page the other one still needs.
                let jobs_next = page["next_after_sequence"].as_u64();
                match jobs_next {
                    Some(n) if n > after && last_seq.is_none_or(|l| n >= l) => after = n,
                    Some(_) => return Err("queue page made no progress: job cursor".into()),
                    None => {
                        if let Some(l) = last_seq {
                            after = l;
                        }
                    }
                }
                let workers_next = page["next_after_worker"].as_str();
                match workers_next {
                    Some(w)
                        if w > after_worker.as_str()
                            && last_id.as_deref().is_none_or(|l| w >= l) =>
                    {
                        after_worker = w.to_string()
                    }
                    Some(w) if w == after_worker && no_workers && had_jobs => {}
                    Some(_) => return Err("queue page made no progress: worker cursor".into()),
                    None => {
                        if let Some(l) = last_id {
                            after_worker = l;
                        }
                    }
                }
                if jobs_next.is_none() && workers_next.is_none() {
                    break;
                }
            }
            print(&json!({"jobs": jobs, "workers": workers}));
            Ok(())
        }
        "wait" => {
            let o = parse_opts(
                rest,
                &[CLIENT[0], CLIENT[1], CLIENT[2], "job", "timeout-ms"],
                &[],
            )?;
            let deadline = Instant::now() + Duration::from_millis(o.num("timeout-ms", 600_000)?);
            loop {
                let (body, _) = call(&o, "status", json!({"job_id": o.req("job")?}), &[])?;
                let state = body["job"]["state"].as_str().unwrap_or("").to_string();
                if !matches!(state.as_str(), "queued" | "running") {
                    print(&body);
                    return if state == "succeeded" {
                        Ok(())
                    } else {
                        Err(format!("job {} ended {state}", o.req("job")?))
                    };
                }
                if Instant::now() >= deadline {
                    return Err(format!("wait-timeout: {} still {state}", o.req("job")?));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        "collect" => collect(rest),
        other => Err(format!("unknown command {other}\n{USAGE}")),
    }
}

fn submit(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &[
            CLIENT[0],
            CLIENT[1],
            CLIENT[2],
            "idempotency-key",
            "label",
            "class",
            "profile",
            "bundle",
            "commit",
            "tree",
            "cpus",
            "cpu-millicores",
            "network",
            "memory-bytes",
            "disk-bytes",
            "require",
            "timeout-secs",
            "max-attempts",
            "output",
        ],
        &["exclusive"],
    )?;
    let (input, blob) = match o.get("bundle") {
        Some(p) => (
            Input {
                kind: "git-bundle".into(),
                blob_sha256: None,
                commit: Some(o.req("commit")?.into()),
                tree: Some(o.req("tree")?.into()),
            },
            std::fs::read(p).map_err(|e| format!("bundle {p}: {e}"))?,
        ),
        None => (
            Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            vec![],
        ),
    };
    let spec = SubmitBody {
        idempotency_key: o.req("idempotency-key")?.into(),
        label: o.get("label").unwrap_or(o.req("idempotency-key")?).into(),
        class: o.get("class").unwrap_or("ci").into(),
        profile: o.req("profile")?.into(),
        input,
        resources: Resources {
            cpus: match o.get("cpu-millicores") {
                Some(_) => o.num("cpu-millicores", 0)?.div_ceil(1000),
                None => o.num("cpus", 1)?,
            },
            cpu_millicores: match o.get("cpu-millicores") {
                Some(_) => Some(o.num("cpu-millicores", 0)?),
                None => None,
            },
            memory_bytes: o.num("memory-bytes", 0)?,
            disk_bytes: o.num("disk-bytes", 0)?,
            exclusive: o.flag("exclusive"),
        },
        requirements: o.all("require"),
        timeout_secs: o.num("timeout-secs", 3600)?,
        max_attempts: o.num("max-attempts", 3)?,
        outputs: o.all("output"),
        network: o.get("network").unwrap_or("none").into(),
    };
    print(&call(&o, "submit", serde_json::to_value(spec).unwrap(), &blob)?.0);
    Ok(())
}

fn collect(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(rest, &[CLIENT[0], CLIENT[1], CLIENT[2], "job", "out"], &[])?;
    let (id, out) = (o.req("job")?.to_string(), PathBuf::from(o.req("out")?));
    let (body, _) = call(&o, "status", json!({"job_id": id}), &[])?;
    let job: Job = serde_json::from_value(body["job"].clone()).map_err(|e| e.to_string())?;
    validate_job(&job)?; // record paths are about to drive writes
    if job.id != id {
        return Err(format!("record-id-mismatch: asked {id}, got {}", job.id));
    }
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    std::fs::write(
        out.join("job.json"),
        serde_json::to_string_pretty(&job).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    let (_, log) = call(&o, "get-log", json!({"job_id": id, "offset": 0}), &[])?;
    std::fs::write(out.join("job.log"), &log).map_err(|e| e.to_string())?;
    for a in &job.artifacts {
        let (_, bytes) = call(
            &o,
            "get-blob",
            json!({"job_id": id, "sha256": a.sha256}),
            &[],
        )?;
        if sha256_hex(&bytes) != a.sha256 {
            return Err(format!(
                "artifact-hash-mismatch: {} record {}, fetched {}",
                a.path,
                a.sha256,
                sha256_hex(&bytes)
            ));
        }
        atomic_write(&out.join(&a.path), &bytes)?;
    }
    print(
        &json!({"job": id, "state": job.state, "out": out.display().to_string(),
                  "log_bytes": log.len(), "artifacts": job.artifacts, "missing_outputs": job.missing_outputs}),
    );
    Ok(())
}

fn governor_cli(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(rest.get(1..).unwrap_or(&[]), &["config"], &[])?;
    let cfg = worker::load_config(Path::new(o.req("config")?))?;
    let g = cfg
        .governor
        .as_ref()
        .ok_or("governor: config has no governor block")?;
    let r = g.resolve()?;
    match rest.first().map(|s| s.as_str()) {
        Some("probe") => {
            println!(
                "{}",
                serde_json::to_string_pretty(&governor::probe(&r)).unwrap()
            );
            Ok(())
        }
        Some("status") => {
            let path = cfg.state_dir.join("governor.json");
            let mut v: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&path)
                    .map_err(|e| format!("governor status {}: {e}", path.display()))?,
            )
            .map_err(|e| format!("governor status: {e}"))?;
            let age = now_ms().saturating_sub(v["published_ms"].as_u64().unwrap_or(0));
            v["age_ms"] = json!(age);
            v["stale"] = json!(age > r.poll_ms * 3 + 1000);
            print(&v);
            Ok(())
        }
        _ => Err("usage: farmd governor probe|status --config FILE".into()),
    }
}

/// Print-only systemd user units. Installing, enabling, moving tokens,
/// and editing authorized_keys stay operator acts.
fn unit_templates(rest: &[String]) -> Result<(), String> {
    let o = parse_opts(
        rest,
        &[
            "binary",
            "state",
            "config",
            "socket",
            "remote-socket",
            "ssh-host",
            "token-file",
            "server-key",
        ],
        &[],
    )?;
    let bin = o.get("binary").unwrap_or("%h/.local/bin/farmd");
    let state = o.get("state").unwrap_or("%h/.local/state/farmd/server");
    let config = o.get("config").unwrap_or("%h/.config/farmd/worker.json");
    let socket = o.get("socket").unwrap_or("%t/farmd/farmd.sock");
    let remote = o
        .get("remote-socket")
        .unwrap_or("/run/user/UID/farmd/farmd.sock");
    let host = o.get("ssh-host").unwrap_or("FARM_SERVER_SSH_ALIAS");
    let token = o
        .get("token-file")
        .unwrap_or("%h/.config/farmd/worker.token");
    let key = o.get("server-key").unwrap_or("PINNED_SERVER_KEY_HEX");
    // The socket's own parent, and every interpolated value quoted as
    // one systemd word ($ doubled so it is not a variable; % stays, so
    // %t/%h specifiers still work, as the defaults need).
    let parent = socket
        .rsplit_once('/')
        .map(|(p, _)| p)
        .unwrap_or("%t/farmd");
    let q = |s: &str| {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('$', "$$")
                .replace('\n', "\\n")
        )
    };
    let (bin, state, config, token, key, host) =
        (q(bin), q(state), q(config), q(token), q(key), q(host));
    let (parent_q, unix_socket, forward) = (
        q(parent),
        q(&format!("unix:{socket}")),
        q(&format!("{socket}:{remote}")),
    );
    println!("\
# farmd-server.service (server box; socket parent must be own mode 700)
[Unit]
Description=farmd queue server
[Service]
ExecStartPre=/usr/bin/install -d -m 700 {parent_q}
ExecStart={bin} serve --state {state} --listen {unix_socket}
Restart=on-failure
RestartSec=2
StartLimitIntervalSec=60
StartLimitBurst=10
[Install]
WantedBy=default.target

# farmd-tunnel.service (worker box; stream-local, no loopback port)
[Unit]
Description=farmd SSH stream-local tunnel
After=network-online.target
[Service]
ExecStartPre=/usr/bin/install -d -m 700 {parent_q}
ExecStart=/usr/bin/ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes -o StreamLocalBindUnlink=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o StrictHostKeyChecking=yes -L {forward} {host}
Restart=always
RestartSec=5
StartLimitIntervalSec=0
[Install]
WantedBy=default.target

# farmd-worker.service (worker box; drain via veto file before stopping)
[Unit]
Description=farmd pull worker
Requires=farmd-tunnel.service
After=farmd-tunnel.service
[Service]
Environment=PATH=/usr/local/bin:/usr/bin:/bin
ExecStart={bin} worker --config {config} --server {unix_socket} --server-key {key} --token-file {token}
Restart=on-failure
RestartSec=2
StartLimitIntervalSec=60
StartLimitBurst=10
# A governed worker re-execs into its own delegated scope; no Delegate=
# here, and TimeoutStopSec must cover lease-bounded reports.
TimeoutStopSec=30
[Install]
WantedBy=default.target");
    Ok(())
}
