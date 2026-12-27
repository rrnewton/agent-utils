//! Machine-level client service for multi-user Windows installs (`--scope machine`).
//!
//! In an all-users install:
//! - One privileged service (`farmd-client`, running as `LocalSystem`) owns the
//!   farm server credential (`%ProgramData%\farmd\credentials\client.token`,
//!   locked with an admin/SYSTEM-only DACL so standard users can never read it).
//! - Each signed-in Windows user runs a lightweight per-session tray that talks
//!   to the machine service over an authenticated loopback HTTP bridge
//!   (`service-endpoint.json`, bearer token readable by signed-in users).
//! - The service aggregates presence signals (input idle time, WTS active
//!   console session, full-screen foreground app, non-farm GPU 3D usage) across
//!   ALL active user sessions and writes the single authoritative machine
//!   `presence.json` read by the WSL/Linux worker.

use crate::dashboard::{
    error, guard, guard_body, header, mint_token, token_matches, Request, Response,
};
use crate::tray::{ControlState, MachinePresenceSignals, PresenceSnapshot};
use crate::*;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub(crate) const WINDOWS_SERVICE_NAME: &str = "farmd-client";
pub(crate) const ENDPOINT_SCHEMA: &str = "farmd/machine-service-endpoint/v1";
const SESSION_STALE_MS: u64 = 15_000;
const HEALTH_CACHE_TTL: Duration = Duration::from_secs(4);

#[cfg(any(windows, test))]
const TRAY_TASK_USERS: &str = "S-1-5-32-545"; // BUILTIN\Users on every locale

#[cfg(any(windows, test))]
fn tray_task_xml(binary: &Path, client: &Path) -> String {
    let xml_path = |path: &Path| {
        path.to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let binary = xml_path(binary);
    let client = xml_path(client);
    // Parallel lets different sessions start concurrently. The tray's Local\
    // mutex admits just one instance inside each session.
    format!(
        r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger/>
    <SessionStateChangeTrigger><StateChange>ConsoleConnect</StateChange></SessionStateChangeTrigger>
    <SessionStateChangeTrigger><StateChange>SessionUnlock</StateChange></SessionStateChangeTrigger>
  </Triggers>
  <Principals>
    <Principal id="TrayUser"><GroupId>{TRAY_TASK_USERS}</GroupId><RunLevel>LeastPrivilege</RunLevel></Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="TrayUser">
    <Exec><Command>{binary}</Command><Arguments>tray --client-config &quot;{client}&quot; --detach-console</Arguments></Exec>
  </Actions>
</Task>"#
    )
}

#[cfg(windows)]
pub(crate) fn configure_windows_tray_task(paths: Option<(&Path, &Path)>) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // RegisterTask uses TASK_CREATE_OR_UPDATE (6) and TASK_LOGON_GROUP (4).
    // Group activation uses the triggering user's interactive token. Windows
    // reserves TASK_LOGON_INTERACTIVE_TOKEN (3) for an individual UserId.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$service = New-Object -ComObject 'Schedule.Service'
$service.Connect()
$folder = $service.GetFolder('\')
$name = 'farmd-tray'
if ($env:FARMD_TRAY_TASK_XML) {
    $folder.RegisterTask($name, $env:FARMD_TRAY_TASK_XML, 6, $env:FARMD_TRAY_TASK_GROUP, $null, 4, $null) | Out-Null
} elseif ($folder.GetTasks(1) | Where-Object Name -EQ $name) {
    $folder.DeleteTask($name, 0)
}
"#;
    let xml = paths.map(|(binary, client)| tray_task_xml(binary, client));
    let output = std::process::Command::new(crate::win32::system32_exe(
        r"WindowsPowerShell\v1.0\powershell.exe",
    ))
    .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
    .env("FARMD_TRAY_TASK_XML", xml.unwrap_or_default())
    .env("FARMD_TRAY_TASK_GROUP", TRAY_TASK_USERS)
    .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
    .output()
    .map_err(|e| format!("Windows tray scheduled task: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Windows tray scheduled task: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ServiceEndpoint {
    pub(crate) schema: String,
    /// Loopback base URL, e.g. `http://127.0.0.1:17420`.
    pub(crate) url: String,
    /// Random per-boot 256-bit hex bearer token for local session trays.
    pub(crate) bridge_token: String,
    pub(crate) pid: u32,
    pub(crate) updated_ms: u64,
    #[serde(default)]
    pub(crate) install_scope: Option<String>,
    #[serde(default)]
    pub(crate) worker_os_user: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SessionPresenceReport {
    pub(crate) session_id: u32,
    pub(crate) idle_ms: Option<u64>,
    #[serde(default)]
    pub(crate) other_user_at_console: bool,
    #[serde(default)]
    pub(crate) fullscreen_app_active: bool,
    #[serde(default)]
    pub(crate) non_farm_gpu_3d_percent: Option<u32>,
    #[serde(default)]
    pub(crate) reported_ms: u64,
}

/// Aggregates presence across all active interactive sessions on the machine.
#[derive(Default)]
pub(crate) struct PresenceAggregator {
    sessions: BTreeMap<u32, SessionPresenceReport>,
    active_sessions: Option<fn() -> Option<Vec<u32>>>,
    /// Optional host-wide non-farm GPU 3D usage sampler (usable even from a
    /// Session 0 Windows service when another signed-in user has no tray).
    host_gpu_3d: Option<fn() -> Option<u32>>,
}

impl PresenceAggregator {
    pub(crate) fn record(&mut self, mut report: SessionPresenceReport, now_ms: u64) {
        report.reported_ms = now_ms;
        self.sessions.insert(report.session_id, report);
        self.prune(now_ms);
    }

    pub(crate) fn prune(&mut self, now_ms: u64) {
        self.sessions
            .retain(|_, r| now_ms.saturating_sub(r.reported_ms) <= SESSION_STALE_MS);
    }

    /// Count only reports from active sessions. A missing idle report cannot
    /// establish that everyone is away.
    fn aggregate(&mut self, now_ms: u64) -> (MachinePresenceSignals, usize) {
        self.prune(now_ms);
        let active = match self.active_sessions {
            Some(check) => check(),
            None => Some(self.sessions.keys().copied().collect()),
        };
        let Some(active) = active else {
            return (
                MachinePresenceSignals {
                    non_farm_gpu_3d_percent: self.host_gpu_3d.and_then(|f| f()),
                    ..Default::default()
                },
                0,
            );
        };
        self.sessions.retain(|id, _| active.contains(id));
        let mut min_idle: Option<u64> = None;
        let mut idle_reports = 0;
        let mut other_user = false;
        let mut fullscreen = false;
        let mut max_gpu: Option<u32> = self.host_gpu_3d.and_then(|f| f());
        for r in active.iter().filter_map(|id| self.sessions.get(id)) {
            if let Some(ms) = r.idle_ms {
                idle_reports += 1;
                min_idle = Some(min_idle.map_or(ms, |cur| cur.min(ms)));
            }
            other_user |= r.other_user_at_console;
            fullscreen |= r.fullscreen_app_active;
            if let Some(pct) = r.non_farm_gpu_3d_percent {
                max_gpu = Some(max_gpu.map_or(pct, |cur| cur.max(pct)));
            }
        }
        (
            MachinePresenceSignals {
                idle_ms: min_idle.filter(|_| idle_reports == active.len()),
                other_user_at_console: other_user,
                fullscreen_app_active: fullscreen,
                non_farm_gpu_3d_percent: max_gpu,
                // Only the OS's own list can say this; no reports means nothing.
                no_active_session: self.active_sessions.is_some() && active.is_empty(),
            },
            active.len(),
        )
    }
}

pub(crate) fn read_endpoint(path: &Path) -> Result<ServiceEndpoint, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("machine-service endpoint {}: {e}", path.display()))?;
    let ep: ServiceEndpoint = serde_json::from_str(&text)
        .map_err(|e| format!("bad machine-service endpoint {}: {e}", path.display()))?;
    if ep.schema != ENDPOINT_SCHEMA || ep.bridge_token.len() < 32 {
        return Err(format!(
            "invalid machine-service endpoint {}",
            path.display()
        ));
    }
    let host_port = ep
        .url
        .strip_prefix("http://")
        .ok_or_else(|| format!("non-http machine-service endpoint {}", ep.url))?;
    let addr: SocketAddr = host_port
        .parse()
        .map_err(|_| format!("bad loopback address in endpoint {}", ep.url))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback machine-service endpoint {}",
            ep.url
        ));
    }
    Ok(ep)
}

fn bridge_http_call(
    ep: &ServiceEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    let host_port = ep
        .url
        .strip_prefix("http://")
        .ok_or_else(|| format!("bad endpoint url {}", ep.url))?;
    let addr: SocketAddr = host_port
        .parse()
        .map_err(|_| format!("bad endpoint addr {host_port}"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("machine-service unreachable ({host_port}): {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let payload = body.unwrap_or(&[]);
    let content_headers = if !payload.is_empty() {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        )
    } else {
        String::new()
    };
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nAuthorization: Bearer {}\r\n{content_headers}Connection: close\r\n\r\n",
        ep.bridge_token
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|e| format!("machine-service write: {e}"))?;
    if !payload.is_empty() {
        stream
            .write_all(payload)
            .map_err(|e| format!("machine-service body write: {e}"))?;
    }
    let mut raw = Vec::new();
    stream
        .take(2 * 1024 * 1024)
        .read_to_end(&mut raw)
        .map_err(|e| format!("machine-service read: {e}"))?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "machine-service: truncated HTTP response".to_string())?;
    let head_str = String::from_utf8_lossy(&raw[..split]);
    let status = head_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| "machine-service: malformed HTTP status".to_string())?;
    Ok((status, raw[split + 4..].to_vec()))
}

pub(crate) fn client_fetch_health(
    endpoint_path: &Path,
    timeout: Duration,
) -> Result<crate::health::Health, String> {
    let ep = read_endpoint(endpoint_path)?;
    let (status, body) = bridge_http_call(&ep, "GET", "/v1/health", None, timeout)?;
    if status != 200 {
        return Err(format!("machine-service /v1/health returned HTTP {status}"));
    }
    serde_json::from_slice(&body).map_err(|e| format!("machine-service /v1/health bad JSON: {e}"))
}

pub(crate) fn client_report_presence(
    endpoint_path: &Path,
    session_id: u32,
    signals: MachinePresenceSignals,
) -> Result<PresenceSnapshot, String> {
    let ep = read_endpoint(endpoint_path)?;
    let body = serde_json::to_vec(&SessionPresenceReport {
        session_id,
        idle_ms: signals.idle_ms,
        other_user_at_console: signals.other_user_at_console,
        fullscreen_app_active: signals.fullscreen_app_active,
        non_farm_gpu_3d_percent: signals.non_farm_gpu_3d_percent,
        reported_ms: now_ms(),
    })
    .map_err(|e| e.to_string())?;
    let (status, resp) = bridge_http_call(
        &ep,
        "POST",
        "/v1/presence",
        Some(&body),
        Duration::from_secs(2),
    )?;
    if status != 200 {
        return Err(format!(
            "machine-service /v1/presence returned HTTP {status}"
        ));
    }
    serde_json::from_slice(&resp).map_err(|e| format!("machine-service /v1/presence bad JSON: {e}"))
}

/// Job rows, the worker they're limited to, and how many queued jobs that
/// worker could run.
pub(crate) type WorkerJobs = (Vec<crate::dashboard::JobRow>, Option<String>, Option<u64>);
pub(crate) type JobsFetcher = Arc<dyn Fn() -> WorkerJobs + Send + Sync>;

pub(crate) fn client_fetch_jobs(endpoint_path: &Path) -> Result<WorkerJobs, String> {
    let ep = read_endpoint(endpoint_path)?;
    let (status, resp) = bridge_http_call(&ep, "GET", "/v1/jobs", None, Duration::from_secs(3))?;
    if status != 200 {
        return Err(format!("machine-service /v1/jobs returned HTTP {status}"));
    }
    serde_json::from_slice(&resp).map_err(|e| format!("bad /v1/jobs JSON: {e}"))
}

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct WslVmPriorityStatus {
    pub(crate) current: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) error: Option<String>,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WslPriorityTarget {
    BelowNormal,
    Normal,
}

#[cfg(any(windows, test))]
impl WslPriorityTarget {
    fn for_mode(mode: &str) -> Option<Self> {
        match mode {
            "light" | "none" => Some(Self::BelowNormal),
            "full" => Some(Self::Normal),
            _ => None,
        }
    }

    #[cfg(windows)]
    fn label(self) -> &'static str {
        match self {
            Self::BelowNormal => "Below normal",
            Self::Normal => "Normal",
        }
    }
}

pub(crate) fn client_fetch_wsl_priority(
    endpoint_path: &Path,
) -> Result<Option<WslVmPriorityStatus>, String> {
    let ep = read_endpoint(endpoint_path)?;
    let (status, resp) =
        bridge_http_call(&ep, "GET", "/v1/wsl-priority", None, Duration::from_secs(2))?;
    if status != 200 {
        return Err(format!(
            "machine-service /v1/wsl-priority returned HTTP {status}"
        ));
    }
    serde_json::from_slice(&resp).map_err(|e| format!("bad /v1/wsl-priority JSON: {e}"))
}

#[cfg(windows)]
#[derive(Default)]
struct WslVmPriorityMonitor {
    last_check: Option<Instant>,
    last_mode: Option<String>,
    last_ceiling: Option<String>,
    last_pid: Option<u32>,
    last_status: WslVmPriorityStatus,
}

#[cfg(windows)]
impl WslVmPriorityMonitor {
    fn check(
        &mut self,
        control_path: &Path,
        aggregator: &Mutex<PresenceAggregator>,
        shared: &Mutex<Option<WslVmPriorityStatus>>,
    ) {
        if self
            .last_check
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.last_check = Some(Instant::now());
        let now = now_ms();
        let control = ControlState::load(control_path, now);
        let policy = crate::policy::ModePolicy::load_beside_control(control_path);
        let (signals, _) = aggregator.lock().unwrap().aggregate(now);
        let presence = crate::tray::presence_snapshot_for_signals(signals, &control, &policy, now);
        let mode = presence.effective_mode.as_deref().unwrap_or("light");
        let target = WslPriorityTarget::for_mode(mode);
        let result = crate::win32::reconcile_wsl_vm_priority(target);
        let mut status = WslVmPriorityStatus {
            target: target.map(|p| p.label().into()),
            ..Default::default()
        };
        let mut pid = None;
        let mut previous = self.last_status.current.clone();
        match result {
            Ok(Some(reading)) => {
                pid = Some(reading.pid);
                previous = Some(reading.previous.into());
                status.current = Some(reading.current.into());
                status.error = reading.error.map(|e| e.to_string());
            }
            Ok(None) => (),
            Err(e) => status.error = Some(e.to_string()),
        }
        let priority_changed = previous != status.current;
        if (pid.is_some() || status.error.is_some() || self.last_pid.is_some())
            && (self.last_mode.as_deref() != Some(mode)
                || self.last_pid != pid
                || status != self.last_status
                || priority_changed)
        {
            #[derive(Serialize)]
            struct PriorityTransition<'a> {
                #[serde(flatten)]
                mode: crate::policy::ModeTransition,
                wsl_vm_pid: Option<u32>,
                from_wsl_vm_priority: Option<&'a str>,
                to_wsl_vm_priority: Option<&'a str>,
                target_wsl_vm_priority: Option<&'a str>,
                wsl_vm_priority_error: Option<&'a str>,
            }
            crate::policy::append_mode_transition(
                control_path,
                &PriorityTransition {
                    mode: crate::policy::ModeTransition {
                        ts_ms: now,
                        from_mode: self.last_mode.clone().unwrap_or_else(|| "unknown".into()),
                        to_mode: mode.into(),
                        from_ceiling: self.last_ceiling.clone(),
                        to_ceiling: presence.mode.clone(),
                        reason: "wsl-vm-priority".into(),
                        idle_secs: presence.idle_secs,
                    },
                    wsl_vm_pid: pid,
                    from_wsl_vm_priority: previous.as_deref(),
                    to_wsl_vm_priority: status.current.as_deref(),
                    target_wsl_vm_priority: status.target.as_deref(),
                    wsl_vm_priority_error: status.error.as_deref(),
                },
            );
        }
        self.last_mode = Some(mode.into());
        self.last_ceiling = Some(presence.mode);
        self.last_pid = pid;
        self.last_status = status.clone();
        *shared.lock().unwrap() = Some(status);
    }
}

pub(crate) fn client_fetch_state(
    endpoint_path: &Path,
) -> Result<(ControlState, crate::policy::ModePolicy, PresenceSnapshot), String> {
    let ep = read_endpoint(endpoint_path)?;
    let (status, resp) = bridge_http_call(&ep, "GET", "/v1/state", None, Duration::from_secs(2))?;
    if status != 200 {
        return Err(format!("machine-service /v1/state returned HTTP {status}"));
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&resp).map_err(|e| format!("bad /v1/state JSON: {e}"))?;
    let ctrl: ControlState = serde_json::from_value(parsed["control"].clone())
        .map_err(|e| format!("bad /v1/state control: {e}"))?;
    let pol: crate::policy::ModePolicy = serde_json::from_value(parsed["policy"].clone())
        .map_err(|e| format!("bad /v1/state policy: {e}"))?;
    let pres: PresenceSnapshot = serde_json::from_value(parsed["presence"].clone())
        .map_err(|e| format!("bad /v1/state presence: {e}"))?;
    Ok((ctrl, pol, pres))
}

pub(crate) fn client_send_control(
    endpoint_path: &Path,
    action: &str,
) -> Result<ControlState, String> {
    client_send_pause_control(endpoint_path, action, None)
}

pub(crate) fn client_send_pause_control(
    endpoint_path: &Path,
    action: &str,
    requeues: Option<&crate::tray::PauseRequeues>,
) -> Result<ControlState, String> {
    let ep = read_endpoint(endpoint_path)?;
    let body = serde_json::json!({ "action": action, "pause_requeues": requeues }).to_string();
    let (status, resp) = bridge_http_call(
        &ep,
        "POST",
        "/v1/control",
        Some(body.as_bytes()),
        Duration::from_secs(3),
    )?;
    if status != 200 {
        return Err(format!(
            "machine-service /v1/control returned HTTP {status}"
        ));
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&resp).map_err(|e| format!("bad /v1/control JSON: {e}"))?;
    serde_json::from_value(parsed["control"].clone())
        .map_err(|e| format!("bad /v1/control state: {e}"))
}

pub(crate) fn client_send_control_mode(
    endpoint_path: &Path,
    mode: &str,
    pause_minutes: Option<u64>,
) -> Result<ControlState, String> {
    let ep = read_endpoint(endpoint_path)?;
    let body = serde_json::json!({ "mode": mode, "pause_minutes": pause_minutes }).to_string();
    let (status, resp) = bridge_http_call(
        &ep,
        "POST",
        "/v1/control",
        Some(body.as_bytes()),
        Duration::from_secs(3),
    )?;
    if status != 200 {
        return Err(format!(
            "machine-service /v1/control returned HTTP {status}"
        ));
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&resp).map_err(|e| format!("bad /v1/control JSON: {e}"))?;
    serde_json::from_value(parsed["control"].clone())
        .map_err(|e| format!("bad /v1/control state: {e}"))
}

/// Save settings-page changes for every user of this computer.
pub(crate) fn client_save_policy(
    endpoint_path: &Path,
    patch: &serde_json::Value,
) -> Result<(ControlState, crate::policy::ModePolicy), String> {
    let ep = read_endpoint(endpoint_path)?;
    let (status, resp) = bridge_http_call(
        &ep,
        "POST",
        "/v1/policy",
        Some(patch.to_string().as_bytes()),
        Duration::from_secs(3),
    )?;
    let parsed: serde_json::Value =
        serde_json::from_slice(&resp).map_err(|e| format!("bad /v1/policy JSON: {e}"))?;
    if status != 200 {
        return Err(parsed["error"]
            .as_str()
            .map_or_else(|| format!("machine service: HTTP {status}"), str::to_string));
    }
    let part = |name: &str| parsed[name].clone();
    Ok((
        serde_json::from_value(part("control")).map_err(|e| format!("bad /v1/policy: {e}"))?,
        serde_json::from_value(part("policy")).map_err(|e| format!("bad /v1/policy: {e}"))?,
    ))
}

pub(crate) fn current_session_id() -> u32 {
    #[cfg(windows)]
    {
        crate::win32::current_session_id().unwrap_or(1)
    }
    #[cfg(not(windows))]
    {
        unsafe { libc::geteuid() }
    }
}

/// Callback type for fetching fresh farm health inside the machine service.
pub(crate) type HealthFetcher =
    Arc<dyn Fn() -> Result<crate::health::Health, String> + Send + Sync>;

struct CachedHealth {
    fetched: Instant,
    health: crate::health::Health,
}

pub(crate) struct BridgePresence {
    manage_wsl_priority: bool,
    aggregator: PresenceAggregator,
    #[cfg(windows)]
    tray_exe: Option<PathBuf>,
}

impl BridgePresence {
    pub(crate) fn machine(manage_wsl_priority: bool) -> Self {
        Self {
            manage_wsl_priority,
            aggregator: PresenceAggregator {
                #[cfg(windows)]
                active_sessions: Some(crate::win32::active_interactive_sessions),
                #[cfg(windows)]
                host_gpu_3d: Some(crate::win32::non_farm_gpu_3d_percent),
                ..Default::default()
            },
            #[cfg(windows)]
            tray_exe: None,
        }
    }

    #[cfg(windows)]
    pub(crate) fn with_session_trays(mut self, exe: Option<PathBuf>) -> Self {
        self.tray_exe = exe;
        self
    }
}

#[cfg(windows)]
fn spawn_session_trays(
    exe: PathBuf,
    config_dir: &Path,
    endpoint: &Path,
    aggregator: Arc<Mutex<PresenceAggregator>>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let client = config_dir.join("client.json");
    let launcher = config_dir.join("farmd-tray.cmd");
    // An older installer may have left inherited permissions on the two
    // public files. Repair only the managed machine client and launcher.
    let config = crate::install::load_client(&client)?;
    if config.client.machine_service_endpoint.as_deref() != Some(endpoint)
        || config.client.token_file.is_some()
    {
        return Err(
            "machine-service: client.json does not name this service's public endpoint".into(),
        );
    }
    let body = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())? + "\n";
    crate::win32::write_interactive_read_file(&client, body.as_bytes())?;
    if launcher.is_file() {
        let body = crate::install::tray_launcher(&exe, &client);
        crate::win32::write_interactive_read_file(&launcher, &body)?;
    }

    let endpoint = endpoint.to_owned();
    std::thread::spawn(move || {
        let mut launched = BTreeMap::<u32, bool>::new();
        while !stop.load(Ordering::SeqCst) {
            // Existing trays need time to reconnect after a service restart.
            std::thread::sleep(Duration::from_secs(5));
            if stop.load(Ordering::SeqCst)
                || crate::update_trial::is_pending(&exe)
                || !launcher.is_file()
            {
                continue;
            }
            let Some(sessions) = crate::win32::active_interactive_sessions() else {
                continue;
            };
            launched.retain(|id, _| sessions.contains(id));
            let reporting: Vec<_> = {
                let mut guard = aggregator.lock().unwrap();
                guard.prune(now_ms());
                guard.sessions.keys().copied().collect()
            };
            for id in sessions {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                if reporting.contains(&id) {
                    // Respect Quit for the rest of this active session.
                    launched.insert(id, true);
                } else if !launched.get(&id).copied().unwrap_or(false) {
                    match crate::win32::launch_session_tray(id, &exe, &client, &launcher, &endpoint)
                    {
                        Ok(()) => {
                            launched.insert(id, true);
                        }
                        Err(e) => {
                            if launched.insert(id, false).is_none() {
                                eprintln!(
                                    "farmd machine-service: cannot start tray in session {id}: {e}"
                                );
                            }
                        }
                    }
                }
            }
        }
    });
    Ok(())
}

/// Run the authenticated loopback bridge server until `stop` becomes true.
/// Writes `endpoint_path` atomically once bound so per-session trays discover
/// the bound port and bearer token immediately.
pub(crate) fn serve_bridge(
    listen: &str,
    control_path: PathBuf,
    endpoint_path: PathBuf,
    fetcher: HealthFetcher,
    jobs: JobsFetcher,
    stop: Arc<AtomicBool>,
    presence: BridgePresence,
) -> Result<(), String> {
    let addr = crate::dashboard::loopback(listen)?;
    let listener = TcpListener::bind(addr).map_err(|e| format!("bind {addr}: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("nonblocking listener: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;
    let host = bound.to_string();
    let bridge_token = mint_token()?;
    #[cfg(windows)]
    let worker_os_user = crate::win32::process_username();
    #[cfg(not(windows))]
    let worker_os_user = std::env::var("USER").ok().filter(|s| !s.is_empty());
    let endpoint = ServiceEndpoint {
        schema: ENDPOINT_SCHEMA.into(),
        url: format!("http://{bound}"),
        bridge_token: bridge_token.clone(),
        pid: std::process::id(),
        updated_ms: now_ms(),
        install_scope: Some("machine".into()),
        worker_os_user,
    };
    if let Some(parent) = endpoint_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(&endpoint).unwrap() + "\n";
    #[cfg(windows)]
    if presence.tray_exe.is_some() {
        crate::win32::write_interactive_read_file(&endpoint_path, body.as_bytes())?;
    } else {
        write_foreground_endpoint(&endpoint_path, &body)?;
    }
    #[cfg(not(windows))]
    write_foreground_endpoint(&endpoint_path, &body)?;

    let aggregator = Arc::new(Mutex::new(presence.aggregator));
    let refresh_control = control_path.clone();
    let refresh_aggregator = aggregator.clone();
    #[cfg(windows)]
    if let Some((exe, config_dir)) = presence.tray_exe.zip(control_path.parent()) {
        if let Err(e) = spawn_session_trays(
            exe,
            config_dir,
            &endpoint_path,
            aggregator.clone(),
            stop.clone(),
        ) {
            eprintln!("farmd machine-service: {e}");
        }
    }
    let _manage_wsl_priority = presence.manage_wsl_priority;
    let wsl_priority = Arc::new(Mutex::new(None::<WslVmPriorityStatus>));
    let priority_for_client = wsl_priority.clone();
    #[cfg(windows)]
    let (mut priority_monitor, priority_control, priority_aggregator) = (
        WslVmPriorityMonitor::default(),
        control_path.clone(),
        aggregator.clone(),
    );
    let health_cache: Arc<Mutex<Option<CachedHealth>>> = Arc::new(Mutex::new(None));
    let max_body = 8 * 1024usize;

    let handler: Arc<dyn Fn(&Request) -> Response + Send + Sync> =
        Arc::new(move |req: &Request| {
            if let Err(r) = guard_body(req, &host, &["GET", "POST"], max_body) {
                return r;
            }
            let given = match header(req, "authorization") {
                Ok(v) => v.and_then(|v| v.strip_prefix("Bearer ")),
                Err(s) => return error(s, "bad-request"),
            };
            if !given.is_some_and(|g| token_matches(g, &bridge_token)) {
                return error(401, "unauthorized");
            }
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/v1/health") => {
                    if let Err(r) = guard(req, &host, &["GET"]) {
                        return r;
                    }
                    {
                        let guard_h = health_cache.lock().unwrap();
                        if let Some(ref c) = *guard_h {
                            if c.fetched.elapsed() < HEALTH_CACHE_TTL {
                                return Response {
                                    status: 200,
                                    content_type: "application/json",
                                    body: serde_json::to_vec(&c.health).unwrap(),
                                    set_cookie: None,
                                };
                            }
                        }
                    }
                    match fetcher() {
                        Ok(h) => {
                            let bytes = serde_json::to_vec(&h).unwrap();
                            *health_cache.lock().unwrap() = Some(CachedHealth {
                                fetched: Instant::now(),
                                health: h,
                            });
                            Response {
                                status: 200,
                                content_type: "application/json",
                                body: bytes,
                                set_cookie: None,
                            }
                        }
                        Err(e) => Response {
                            status: 503,
                            content_type: "application/json",
                            body: serde_json::json!({"error": e}).to_string().into_bytes(),
                            set_cookie: None,
                        },
                    }
                }
                ("GET", "/v1/jobs") => {
                    if let Err(r) = guard(req, &host, &["GET"]) {
                        return r;
                    }
                    Response {
                        status: 200,
                        content_type: "application/json",
                        body: serde_json::to_vec(&jobs()).unwrap(),
                        set_cookie: None,
                    }
                }
                ("GET", "/v1/wsl-priority") => {
                    if let Err(r) = guard(req, &host, &["GET"]) {
                        return r;
                    }
                    Response {
                        status: 200,
                        content_type: "application/json",
                        body: serde_json::to_vec(&*priority_for_client.lock().unwrap()).unwrap(),
                        set_cookie: None,
                    }
                }
                ("GET", "/v1/state") => {
                    let now = now_ms();
                    let ctrl = ControlState::load(&control_path, now);
                    let pol = crate::policy::ModePolicy::load_beside_control(&control_path);
                    let (signals, sessions) = aggregator.lock().unwrap().aggregate(now);
                    let snap =
                        crate::tray::presence_snapshot_for_signals(signals, &ctrl, &pol, now);
                    Response {
                        status: 200,
                        content_type: "application/json",
                        body: serde_json::json!({
                            "control": ctrl,
                            "policy": pol,
                            "presence": snap,
                            "active_sessions": sessions,
                        })
                        .to_string()
                        .into_bytes(),
                        set_cookie: None,
                    }
                }
                ("POST", "/v1/presence") => {
                    let report: SessionPresenceReport = match serde_json::from_slice(&req.body) {
                        Ok(r) => r,
                        Err(_) => return error(400, "bad-request"),
                    };
                    let now = now_ms();
                    let (signals, _) = {
                        let mut agg = aggregator.lock().unwrap();
                        agg.record(report, now);
                        agg.aggregate(now)
                    };
                    let ctrl = ControlState::load(&control_path, now);
                    let snap = crate::tray::publish_presence_with_signals(
                        &control_path,
                        &ctrl,
                        signals,
                        now,
                    )
                    .unwrap_or_else(|| {
                        let pol = crate::policy::ModePolicy::load_beside_control(&control_path);
                        crate::tray::presence_snapshot_for_signals(signals, &ctrl, &pol, now)
                    });
                    Response {
                        status: 200,
                        content_type: "application/json",
                        body: serde_json::to_vec(&snap).unwrap(),
                        set_cookie: None,
                    }
                }
                ("POST", "/v1/policy") => {
                    let now = now_ms();
                    let saved = serde_json::from_slice(&req.body)
                        .map_err(|e| format!("bad settings: {e}"))
                        .and_then(|patch| crate::tray::save_settings(&control_path, &patch, now));
                    let (status, body) = match saved {
                        Ok((control, policy)) => {
                            let (signals, _) = aggregator.lock().unwrap().aggregate(now);
                            crate::tray::publish_presence_with_signals(
                                &control_path,
                                &control,
                                signals,
                                now,
                            );
                            (
                                200,
                                serde_json::json!({"control": control, "policy": policy}),
                            )
                        }
                        Err(e) => (400, serde_json::json!({"error": e})),
                    };
                    Response {
                        status,
                        content_type: "application/json",
                        body: body.to_string().into_bytes(),
                        set_cookie: None,
                    }
                }
                ("POST", "/v1/control") => {
                    #[derive(Deserialize)]
                    struct CtrlReq {
                        #[serde(default)]
                        action: Option<String>,
                        #[serde(default)]
                        mode: Option<String>,
                        #[serde(default)]
                        pause_minutes: Option<u64>,
                        #[serde(default)]
                        pause_requeues: Option<crate::tray::PauseRequeues>,
                    }
                    let parsed: CtrlReq = match serde_json::from_slice(&req.body) {
                        Ok(v) => v,
                        Err(_) => return error(400, "bad-request"),
                    };
                    let now = now_ms();
                    let mut ctrl = ControlState::load(&control_path, now);
                    if let Some(ref act) = parsed.action {
                        if act == "mode-full-now" {
                            let (signals, _) = aggregator.lock().unwrap().aggregate(now);
                            let policy =
                                crate::policy::ModePolicy::load_beside_control(&control_path);
                            if !ctrl.request_full_now(signals, &policy, now) {
                                return error(409, "full-now-requires-presence");
                            }
                        } else if !ctrl.apply_action(act, now) {
                            return error(400, "bad-control-action");
                        }
                    } else if let Some(ref mode) = parsed.mode {
                        match ControlState::from_mode(mode, parsed.pause_minutes, now) {
                            Ok(mut next) => {
                                if matches!(mode.as_str(), "full" | "light") {
                                    next.full_now_since_ms = ctrl.full_now_since_ms;
                                }
                                ctrl = next;
                            }
                            Err(_) => return error(400, "bad-control-mode"),
                        }
                    } else {
                        return error(400, "bad-control-action");
                    }
                    if let Some(requeues) = parsed.pause_requeues {
                        if ctrl.mode != "paused"
                            || ctrl.pause_kind == Some(crate::tray::PauseKind::Drain)
                            || !requeues.valid()
                        {
                            return error(400, "bad-pause-confirmation");
                        }
                        ctrl.pause_requeues = Some(requeues);
                    }
                    if let Err(e) = ctrl.save(&control_path) {
                        return Response {
                            status: 500,
                            content_type: "application/json",
                            body: serde_json::json!({"error": e}).to_string().into_bytes(),
                            set_cookie: None,
                        };
                    }
                    let (signals, _) = aggregator.lock().unwrap().aggregate(now);
                    let snap = crate::tray::publish_presence_with_signals(
                        &control_path,
                        &ctrl,
                        signals,
                        now,
                    );
                    Response {
                        status: 200,
                        content_type: "application/json",
                        body: serde_json::json!({"control": ctrl, "presence": snap})
                            .to_string()
                            .into_bytes(),
                        set_cookie: None,
                    }
                }
                _ => error(404, "not-found"),
            }
        });

    let mut last_presence_refresh: Option<Instant> = None;
    const PRESENCE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

    while !stop.load(Ordering::SeqCst) {
        #[cfg(windows)]
        if _manage_wsl_priority {
            priority_monitor.check(&priority_control, &priority_aggregator, &wsl_priority);
        }
        // Keep presence.json fresh even when no per-session tray is posting
        // (for example, a Fast-User-Switched account without a running tray).
        if last_presence_refresh.is_none_or(|t| t.elapsed() >= PRESENCE_REFRESH_INTERVAL) {
            let now = now_ms();
            let (signals, _) = refresh_aggregator.lock().unwrap().aggregate(now);
            let ctrl = ControlState::load(&refresh_control, now);
            let _ =
                crate::tray::publish_presence_with_signals(&refresh_control, &ctrl, signals, now);
            last_presence_refresh = Some(Instant::now());
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let h = handler.clone();
                let _ = std::thread::Builder::new().spawn(move || {
                    crate::dashboard::handle_bridge_stream(stream, &h, max_body);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let _ = std::fs::remove_file(&endpoint_path);
    Ok(())
}

fn write_foreground_endpoint(path: &Path, body: &str) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Register and start the Windows `farmd-client` service via `%SystemRoot%\System32\sc.exe`.
#[cfg(windows)]
pub(crate) fn install_windows_service(
    exe_path: &Path,
    client_config_path: &Path,
) -> Result<(), String> {
    let sc = crate::win32::system32_exe("sc.exe");
    // Stop and remove any previous definition cleanly before creating the fresh one.
    let _ = std::process::Command::new(&sc)
        .args(["stop", WINDOWS_SERVICE_NAME])
        .output();
    std::thread::sleep(Duration::from_millis(600));
    let _ = std::process::Command::new(&sc)
        .args(["delete", WINDOWS_SERVICE_NAME])
        .output();
    std::thread::sleep(Duration::from_millis(400));

    let bin_path = format!(
        "\"{}\" machine-service --client-config \"{}\"",
        exe_path.display(),
        client_config_path.display()
    );
    let out = std::process::Command::new(&sc)
        .args([
            "create",
            WINDOWS_SERVICE_NAME,
            "binPath=",
            &bin_path,
            "start=",
            "auto",
            "DisplayName=",
            "farmd Job Farm Client",
        ])
        .output()
        .map_err(|e| format!("sc create failed to launch: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "sc create {WINDOWS_SERVICE_NAME} failed (run as Administrator): {}",
            String::from_utf8_lossy(&out.stdout).trim()
        ));
    }
    let _ = std::process::Command::new(&sc)
        .args([
            "description",
            WINDOWS_SERVICE_NAME,
            "Shares farm status, machine-wide presence, and farm controls with all signed-in users without exposing farm credentials.",
        ])
        .output();
    let _ = std::process::Command::new(&sc)
        .args([
            "failure",
            WINDOWS_SERVICE_NAME,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/10000/restart/30000",
        ])
        .output();
    let start = std::process::Command::new(&sc)
        .args(["start", WINDOWS_SERVICE_NAME])
        .output()
        .map_err(|e| format!("sc start failed: {e}"))?;
    if !start.status.success() {
        return Err(format!(
            "sc start {WINDOWS_SERVICE_NAME} failed: {}",
            String::from_utf8_lossy(&start.stdout).trim()
        ));
    }
    Ok(())
}

/// Stop and delete the Windows `farmd-client` service if registered.
#[cfg(windows)]
pub(crate) fn remove_windows_service() -> bool {
    let sc = crate::win32::system32_exe("sc.exe");
    let q = std::process::Command::new(&sc)
        .args(["query", WINDOWS_SERVICE_NAME])
        .output();
    if !q.is_ok_and(|o| o.status.success()) {
        return false;
    }
    let _ = std::process::Command::new(&sc)
        .args(["stop", WINDOWS_SERVICE_NAME])
        .output();
    std::thread::sleep(Duration::from_millis(600));
    let _ = std::process::Command::new(&sc)
        .args(["delete", WINDOWS_SERVICE_NAME])
        .output();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_task_uses_the_group_and_all_interactive_triggers() {
        let xml = tray_task_xml(
            Path::new(r"C:\Program Files\farmd & tools\farmd.exe"),
            Path::new(r"C:\ProgramData\farmd & tools\client.json"),
        );
        assert!(xml.contains("<GroupId>S-1-5-32-545</GroupId>"));
        assert!(!xml.contains("<UserId>"));
        assert!(xml.contains("<LogonTrigger/>"));
        assert!(xml.contains("<StateChange>ConsoleConnect</StateChange>"));
        assert!(xml.contains("<StateChange>SessionUnlock</StateChange>"));
        assert!(xml.contains("<MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>"));
        assert!(xml.contains(r"<Command>C:\Program Files\farmd &amp; tools\farmd.exe</Command>"));
        assert!(xml.contains(
            r"tray --client-config &quot;C:\ProgramData\farmd &amp; tools\client.json&quot; --detach-console"
        ));
    }

    #[test]
    fn vm_priority_tracks_effective_light_and_full() {
        assert_eq!(
            WslPriorityTarget::for_mode("light"),
            Some(WslPriorityTarget::BelowNormal)
        );
        assert_eq!(
            WslPriorityTarget::for_mode("full"),
            Some(WslPriorityTarget::Normal)
        );
        assert_eq!(WslPriorityTarget::for_mode("paused"), None);
    }

    #[test]
    fn presence_aggregator_combines_multiple_interactive_sessions() {
        let mut agg = PresenceAggregator::default();
        let now = 1_797_810_000_000u64;
        // Session 1 (owner) has been idle 20 min, session 2 (second user) typed 3 s ago.
        agg.record(
            SessionPresenceReport {
                session_id: 1,
                idle_ms: Some(20 * 60_000),
                other_user_at_console: false,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: Some(0),
                reported_ms: now,
            },
            now,
        );
        agg.record(
            SessionPresenceReport {
                session_id: 2,
                idle_ms: Some(3_000),
                other_user_at_console: false,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: Some(42),
                reported_ms: now,
            },
            now,
        );
        let (combined, _) = agg.aggregate(now + 1_000);
        assert_eq!(combined.idle_ms, Some(3_000));
        assert_eq!(combined.non_farm_gpu_3d_percent, Some(42));
        assert!(combined.gpu_3d_active());

        // After session 2 goes stale (>15 s), only session 1 remains -> away 20 min.
        agg.record(
            SessionPresenceReport {
                session_id: 1,
                idle_ms: Some(20 * 60_000),
                other_user_at_console: false,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: Some(0),
                reported_ms: now + 20_000,
            },
            now + 20_000,
        );
        let (after, _) = agg.aggregate(now + 20_000);
        assert_eq!(after.idle_ms, Some(20 * 60_000));
        assert!(!after.secondary_active());
    }

    #[test]
    fn disconnected_session_cannot_keep_active_sessions_in_light() {
        let now = now_ms();
        let mut agg = PresenceAggregator {
            active_sessions: Some(|| Some(vec![9, 12])),
            ..Default::default()
        };
        let report = |session_id, idle_ms, disconnected: bool| SessionPresenceReport {
            session_id,
            idle_ms: Some(idle_ms),
            other_user_at_console: disconnected,
            fullscreen_app_active: disconnected,
            non_farm_gpu_3d_percent: disconnected.then_some(100),
            reported_ms: now,
        };
        agg.record(report(6, 0, true), now);
        agg.record(report(9, 650_000, false), now);
        let (unknown, _) = agg.aggregate(now);
        assert_eq!(unknown.idle_ms, None);
        assert!(!unknown.secondary_active());

        agg.record(report(12, 620_000, false), now);
        let (away, count) = agg.aggregate(now);
        assert_eq!(count, 2);
        assert_eq!(away.idle_ms, Some(620_000));
        assert!(!away.secondary_active());

        agg.record(report(12, 3_000, false), now);
        let (present, _) = agg.aggregate(now);
        assert_eq!(present.idle_ms, Some(3_000));

        agg.active_sessions = Some(|| None);
        let (unavailable, _) = agg.aggregate(now);
        assert_eq!(unavailable.idle_ms, None);
    }

    #[test]
    fn bridge_authenticates_proxies_health_and_aggregates_sessions() {
        let dir = std::env::temp_dir().join(format!("farmd-machine-svc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctrl_path = dir.join("control.json");
        let ep_path = dir.join("service-endpoint.json");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let ctrl_bg = ctrl_path.clone();
        let ep_bg = ep_path.clone();
        let sample =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap()
                .health;
        let fetcher: HealthFetcher = Arc::new(move || Ok(sample.clone()));

        let th = std::thread::spawn(move || {
            serve_bridge(
                "127.0.0.1:0",
                ctrl_bg,
                ep_bg,
                fetcher,
                Arc::new(|| (Vec::new(), None, None)),
                stop_bg,
                BridgePresence {
                    manage_wsl_priority: false,
                    aggregator: PresenceAggregator {
                        active_sessions: Some(|| Some(vec![2])),
                        ..Default::default()
                    },
                    #[cfg(windows)]
                    tray_exe: None,
                },
            )
            .unwrap();
        });
        for _ in 0..80 {
            if ep_path.is_file() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(ep_path.is_file(), "service-endpoint.json not written");

        // Unauthenticated request refused with 401.
        let mut bad_ep = read_endpoint(&ep_path).unwrap();
        assert_eq!(bad_ep.install_scope.as_deref(), Some("machine"));
        #[cfg(windows)]
        assert_eq!(bad_ep.worker_os_user, crate::win32::process_username());
        bad_ep.bridge_token = "0".repeat(64);
        let (st_unauth, _) =
            bridge_http_call(&bad_ep, "GET", "/v1/health", None, Duration::from_secs(2)).unwrap();
        assert_eq!(st_unauth, 401);
        let (st_unauth, _) = bridge_http_call(
            &bad_ep,
            "GET",
            "/v1/wsl-priority",
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(st_unauth, 401);
        assert_eq!(client_fetch_wsl_priority(&ep_path).unwrap(), None);

        // Authenticated tray client fetches health, posts presence from session 2, and toggles mode.
        let h = client_fetch_health(&ep_path, Duration::from_secs(2)).unwrap();
        assert!(h.backend.reachable);
        let snap = client_report_presence(
            &ep_path,
            2,
            MachinePresenceSignals {
                idle_ms: Some(1_000),
                other_user_at_console: false,
                fullscreen_app_active: true,
                non_farm_gpu_3d_percent: Some(35),
                no_active_session: false,
            },
        )
        .unwrap();
        assert_eq!(snap.effective_mode.as_deref(), Some("light"));
        assert!(snap.fullscreen_app_active);
        assert!(dir.join("presence.json").is_file());

        let ctrl = client_send_control(&ep_path, "mode-light").unwrap();
        assert_eq!(ctrl.mode, "light");
        let ctrl = client_send_control(&ep_path, "mode-full-now").unwrap();
        assert_eq!(ctrl.mode, "light");
        assert!(ctrl.full_now_since_ms.is_some());
        let (_, _, active) = client_fetch_state(&ep_path).unwrap();
        assert_eq!(active.effective_mode.as_deref(), Some("full"));
        let away = client_report_presence(
            &ep_path,
            2,
            MachinePresenceSignals {
                idle_ms: Some(crate::policy::ModePolicy::default().away_threshold_ms()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(away.effective_mode.as_deref(), Some("light"));
        let (cleared, _, _) = client_fetch_state(&ep_path).unwrap();
        assert_eq!(cleared.full_now_since_ms, None);

        // Settings: a posted key changes, the others stay, and a bad value
        // or a wrong token changes nothing.
        let policy_path = crate::policy::ModePolicy::path_beside_control(&ctrl_path);
        let (_, saved) =
            client_save_policy(&ep_path, &serde_json::json!({"when_present": "none"})).unwrap();
        assert_eq!(saved.when_present, crate::policy::Share::None);
        let (_, saved) = client_save_policy(
            &ep_path,
            &serde_json::json!({"bound_background_by_foreground": true}),
        )
        .unwrap();
        assert!(saved.bound_background_by_foreground);
        assert_eq!(saved.when_present, crate::policy::Share::None);
        let on_disk = std::fs::read(&policy_path).unwrap();
        assert!(client_save_policy(&ep_path, &serde_json::json!({"when_away": "none"})).is_err());
        let (st_unauth, _) = bridge_http_call(
            &bad_ep,
            "POST",
            "/v1/policy",
            Some(b"{\"when_present\": \"full\"}"),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(st_unauth, 401);
        assert_eq!(std::fs::read(&policy_path).unwrap(), on_disk);
        client_report_presence(
            &ep_path,
            2,
            MachinePresenceSignals {
                idle_ms: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        let (_, policy, snapshot) = client_fetch_state(&ep_path).unwrap();
        assert_eq!(policy.when_present, crate::policy::Share::None);
        assert_eq!(snapshot.effective_mode.as_deref(), Some("none"));

        let ctrl = client_send_control(&ep_path, "pause-1h").unwrap();
        assert_eq!(ctrl.mode, "paused");

        stop.store(true, Ordering::SeqCst);
        let _ = th.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_gpu_3d_and_other_user_at_console_protect_unreported_sessions() {
        let now = now_ms();
        // Fast-User-Switched console session (session 2) has no running tray,
        // while the host-wide GPU 3D probe sees a 3D game at 65%.
        let mut agg = PresenceAggregator {
            active_sessions: Some(|| Some(vec![2])),
            host_gpu_3d: Some(|| Some(65)),
            ..Default::default()
        };
        let (signals, count) = agg.aggregate(now);
        assert_eq!(count, 1);
        assert_eq!(signals.idle_ms, None);
        assert_eq!(signals.non_farm_gpu_3d_percent, Some(65));
        assert!(signals.gpu_3d_active());
        assert!(signals.secondary_active());

        // Active session reporting `other_user_at_console: true` is preserved.
        let mut agg2 = PresenceAggregator {
            active_sessions: Some(|| Some(vec![1])),
            host_gpu_3d: Some(|| Some(0)),
            ..Default::default()
        };
        agg2.record(
            SessionPresenceReport {
                session_id: 1,
                idle_ms: Some(900_000),
                other_user_at_console: true,
                fullscreen_app_active: false,
                non_farm_gpu_3d_percent: Some(0),
                reported_ms: now,
            },
            now,
        );
        let (signals2, _) = agg2.aggregate(now);
        assert!(signals2.other_user_at_console);
        assert!(signals2.secondary_active());
    }

    #[test]
    fn sign_in_screen_counts_as_away() {
        let now = now_ms();
        let snapshot = |sessions, control: &ControlState| {
            let mut agg = PresenceAggregator {
                active_sessions: sessions,
                host_gpu_3d: Some(|| Some(65)),
                ..Default::default()
            };
            let policy = crate::policy::ModePolicy::default();
            let (signals, _) = agg.aggregate(now);
            crate::tray::presence_snapshot_for_signals(signals, control, &policy, now)
        };
        let full = ControlState::default_full();
        // An unattended reboot: Windows lists no active session.
        let empty: Option<fn() -> Option<Vec<u32>>> = Some(|| Some(vec![]));
        let away = snapshot(empty, &full);
        assert_eq!(away.state, "idle");
        assert_eq!(away.effective_mode.as_deref(), Some("full"));
        assert_eq!(away.budget_reason, "desktop-idle");
        assert!(away.no_active_session);
        // Somebody signs in and no tray has reported yet; or Windows gives no list.
        for sessions in [Some((|| Some(vec![1])) as fn() -> _), Some(|| None), None] {
            let held = snapshot(sessions, &full);
            assert_eq!(held.effective_mode.as_deref(), Some("light"));
            assert!(!held.no_active_session);
        }
        // A chosen Light or Pause still holds with nobody there.
        let light = ControlState {
            mode: "light".into(),
            ..ControlState::default_full()
        };
        assert_eq!(
            snapshot(empty, &light).effective_mode.as_deref(),
            Some("light")
        );
        let paused = ControlState {
            mode: "paused".into(),
            ..ControlState::default_full()
        };
        assert_eq!(snapshot(empty, &paused).budget_percent, 0);
    }

    #[test]
    fn serve_bridge_publishes_presence_periodically_without_tray_posts() {
        let dir = std::env::temp_dir().join(format!("farmd-periodic-pres-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctrl_path = dir.join("control.json");
        let ep_path = dir.join("service-endpoint.json");
        let pres_path = dir.join("presence.json");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let ctrl_bg = ctrl_path.clone();
        let ep_bg = ep_path.clone();
        let sample =
            crate::dashboard::fixture(include_bytes!("../tests/fixtures/dashboard-busy.json"))
                .unwrap()
                .health;
        let fetcher: HealthFetcher = Arc::new(move || Ok(sample.clone()));

        let th = std::thread::spawn(move || {
            serve_bridge(
                "127.0.0.1:0",
                ctrl_bg,
                ep_bg,
                fetcher,
                Arc::new(|| (Vec::new(), None, None)),
                stop_bg,
                BridgePresence {
                    manage_wsl_priority: false,
                    aggregator: PresenceAggregator {
                        active_sessions: Some(|| Some(vec![2])),
                        host_gpu_3d: Some(|| Some(55)),
                        ..Default::default()
                    },
                    #[cfg(windows)]
                    tray_exe: None,
                },
            )
        });

        for _ in 0..40 {
            if pres_path.is_file() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            pres_path.is_file(),
            "machine-service should publish presence.json even when no session tray posts"
        );
        let snap: PresenceSnapshot =
            serde_json::from_slice(&std::fs::read(&pres_path).unwrap()).unwrap();
        assert_eq!(snap.effective_mode.as_deref(), Some("light"));
        assert_eq!(snap.non_farm_gpu_3d_percent, Some(55));
        assert_eq!(snap.state, "present");

        stop.store(true, Ordering::SeqCst);
        let _ = th.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
