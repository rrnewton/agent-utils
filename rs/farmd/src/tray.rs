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

/// The state for one snapshot. The tooltip is health's summary
/// unchanged, and the menu holds no mutating entry: quitting the
/// tray stops no worker, and veto, cancel, and drain need a
/// confirmation story this surface doesn't have.
pub(crate) fn state(health: &Health) -> TrayState {
    TrayState {
        schema: TRAY_SCHEMA.into(),
        icon: health.tray.icon.clone(),
        color: color(&health.tray.icon).into(),
        tooltip: truncate_str(&health.tray.summary, 200),
        menu: vec![
            item("open-dashboard", "Open dashboard", true),
            item("refresh", "Refresh", false),
            item("quit-tray", "Quit tray", false),
            disabled_item("version", format!("farmd {}", env!("CARGO_PKG_VERSION"))),
        ],
        generated_ms: health.generated_ms,
    }
}

/// The tray when no snapshot could be had at all — the tray process
/// itself failed to poll, which is broken in the same way a down
/// backend is. The reason is a closed code from the caller, never
/// raw error text, because a tooltip is a public surface.
pub(crate) fn unavailable(code: &str, generated_ms: u64) -> TrayState {
    TrayState {
        schema: TRAY_SCHEMA.into(),
        icon: "down".into(),
        color: "red".into(),
        tooltip: format!("farmd: {}", truncate_str(code, 80)),
        menu: vec![
            item("open-dashboard", "Open dashboard", true),
            item("refresh", "Refresh", false),
            item("quit-tray", "Quit tray", false),
            disabled_item("version", format!("farmd {}", env!("CARGO_PKG_VERSION"))),
        ],
        generated_ms,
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
/// A filled circle in the state's colour, `size` by `size` RGBA.
/// StatusNotifierItem wants pixmaps and Windows wants an icon
/// handle, and a generated circle avoids shipping binary assets
/// for four colours. Transparent outside the circle, opaque
/// inside; no anti-aliasing, because a tray icon at this size is a
/// colour, not a picture.
#[allow(dead_code)] // drawn by the adapter slice; tested today
pub(crate) fn icon_rgba(state: &TrayState, size: u32) -> Vec<u8> {
    let (r, g, b) = match state.color.as_str() {
        "amber" => (0xd9, 0x8a, 0x00),
        "green" => (0x1e, 0x8a, 0x3c),
        "grey" => (0x77, 0x77, 0x77),
        _ => (0xc0, 0x1e, 0x1e),
    };
    let size = size.clamp(8, 256);
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    // Doubled coordinates keep the circle exact in integers.
    let centre = i64::from(size);
    let radius = centre - 2;
    for y in 0..size {
        for x in 0..size {
            let dx = 2 * i64::from(x) + 1 - centre;
            let dy = 2 * i64::from(y) + 1 - centre;
            if dx * dx + dy * dy <= radius * radius {
                out.extend_from_slice(&[r, g, b, 0xff]);
            } else {
                out.extend_from_slice(&[0, 0, 0, 0]);
            }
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
pub(crate) fn run_loop_opening(
    adapter: &mut dyn Adapter,
    mut poll: impl FnMut() -> Result<(TrayState, bool), String>,
    polls: Option<usize>,
    open: &mut dyn FnMut(),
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
                Some(_) => continue,
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let ids: Vec<&str> = s.menu.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["open-dashboard", "refresh", "quit-tray", "version"]);
        assert!(s.menu[0].default && s.menu[0].label == "Open dashboard");
        assert!(!s.menu[3].enabled && s.menu[3].label.contains(env!("CARGO_PKG_VERSION")));
        assert_eq!(s.menu.iter().filter(|m| m.default).count(), 1);
        let json = serde_json::to_string(&s).unwrap();
        for forbidden in ["http", "token", "veto", "cancel"] {
            assert!(!json.contains(forbidden), "{forbidden} in {json}");
        }
    }

    #[test]
    fn icons_are_circles_in_the_state_colour() {
        for (icon, rgb) in [
            ("down", [0xc0, 0x1e, 0x1e]),
            ("degraded", [0xd9, 0x8a, 0x00]),
            ("busy", [0x1e, 0x8a, 0x3c]),
            ("idle", [0x77, 0x77, 0x77]),
        ] {
            let px = icon_rgba(&tray(icon), 32);
            assert_eq!(px.len(), 32 * 32 * 4);
            assert_eq!(&px[0..4], &[0, 0, 0, 0], "{icon} corner");
            let centre = (16 * 32 + 16) * 4;
            assert_eq!(&px[centre..centre + 3], &rgb, "{icon} centre");
            assert_eq!(px[centre + 3], 0xff);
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
}
