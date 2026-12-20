//! Linux tray: org.kde.StatusNotifierItem on the session bus socket.
//! No libdbus and no GTK, so a headless box loads nothing and this
//! verb refuses by name while worker and server run untouched.
use crate::tray::{Adapter, TrayState};
use crate::tray_dbus::*;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

pub(crate) struct LinuxTray {
    stream: UnixStream,
    serial: u32,
    menu_revision: u32,
    incoming: Vec<u8>,
    state: TrayState,
    pub(crate) action: Option<String>,
    name: String,
}

/// Query desktop session idle milliseconds via D-Bus (GNOME Mutter IdleMonitor
/// first, then freedesktop ScreenSaver for KDE/XFCE). Returns `None` cleanly
/// on headless systems where no session bus or desktop idle service answers.
pub(crate) fn probe_session_idle_ms() -> Option<u64> {
    let path = bus_path().ok()?;
    let mut stream = UnixStream::connect(&path).ok()?;
    let timeout = std::time::Duration::from_millis(250);
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let uid = unsafe { libc::getuid() };
    let hex: String = uid
        .to_string()
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    stream
        .write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())
        .ok()?;
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    while !line.ends_with(b"\r\n") {
        if stream.read(&mut b).ok()? == 0 || line.len() > 256 {
            return None;
        }
        line.push(b[0]);
    }
    if !line.starts_with(b"OK") {
        return None;
    }
    stream.write_all(b"BEGIN\r\n").ok()?;
    let mut serial = 0u32;
    let mut incoming = Vec::new();
    let mut rpc = |path: &str, dest: &str, iface: &str, member: &str| -> Option<Message> {
        serial += 1;
        let wire = method_call(serial, path, Some(dest), iface, member, "", &[]);
        stream.write_all(&wire).ok()?;
        let end = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < end {
            if let Ok(Some((m, n))) = parse(&incoming) {
                incoming.drain(..n);
                if m.reply_serial == Some(serial) {
                    return (m.kind == 2).then_some(m);
                }
                continue;
            }
            let mut buf = [0u8; 4096];
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return None,
                Ok(n) => incoming.extend(&buf[..n]),
            }
        }
        None
    };
    rpc(
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "org.freedesktop.DBus",
        "Hello",
    )?;
    // GNOME / Fedora desktop: org.gnome.Mutter.IdleMonitor.GetIdletime -> u64 ms
    if let Some(m) = rpc(
        "/org/gnome/Mutter/IdleMonitor/Core",
        "org.gnome.Mutter.IdleMonitor",
        "org.gnome.Mutter.IdleMonitor",
        "GetIdletime",
    ) {
        if m.body.len() >= 8 {
            return Some(u64::from_le_bytes(m.body[..8].try_into().ok()?));
        }
    }
    // KDE / XFCE / freedesktop: GetSessionIdleTime -> u32 ms
    if let Some(m) = rpc(
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
        "org.freedesktop.ScreenSaver",
        "GetSessionIdleTime",
    ) {
        if m.body.len() >= 4 {
            return Some(u64::from(u32::from_le_bytes(m.body[..4].try_into().ok()?)));
        }
    }
    None
}
fn bus_path() -> Result<String, String> {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .map_err(|_| "tray-no-session-bus: DBUS_SESSION_BUS_ADDRESS is unset")?;
    for part in addr.split(',') {
        if let Some(p) = part.strip_prefix("unix:path=") {
            return Ok(p.to_string());
        }
    }
    Err("tray-no-session-bus: no unix:path in the session bus address".into())
}
impl LinuxTray {
    pub(crate) fn new() -> Result<Self, String> {
        let mut stream =
            UnixStream::connect(bus_path()?).map_err(|e| format!("tray-no-session-bus: {e}"))?;
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .ok();
        let uid = unsafe { libc::getuid() };
        let hex: String = uid
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        stream
            .write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes())
            .map_err(|e| format!("tray-bus: {e}"))?;
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while !line.ends_with(b"\r\n") {
            if stream.read(&mut b).map_err(|e| format!("tray-bus: {e}"))? == 0 {
                return Err("tray-bus: closed during auth".into());
            }
            line.push(b[0]);
            if line.len() > 512 {
                return Err("tray-bus: auth reply oversize".into());
            }
        }
        if !line.starts_with(b"OK") {
            return Err("tray-bus: auth refused".into());
        }
        stream
            .write_all(b"BEGIN\r\n")
            .map_err(|e| format!("tray-bus: {e}"))?;
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let mut t = Self {
            stream,
            serial: 0,
            menu_revision: 1,
            incoming: Vec::new(),
            state: crate::tray::unavailable("starting", crate::now_ms()),
            action: None,
            name,
        };
        t.call(
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        t.await_reply()?;
        let mut body = Vec::new();
        put_str(&mut body, &t.name.clone());
        put_u32(&mut body, 0);
        t.call(
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "org.freedesktop.DBus",
            "RequestName",
            "su",
            &body,
        )?;
        t.await_reply()?;
        let mut body = Vec::new();
        put_str(&mut body, &t.name.clone());
        t.call(
            "/StatusNotifierWatcher",
            Some("org.kde.StatusNotifierWatcher"),
            "org.kde.StatusNotifierWatcher",
            "RegisterStatusNotifierItem",
            "s",
            &body,
        )?;
        t.await_reply()
            .map_err(|_| "tray-no-watcher: no StatusNotifierWatcher answered".to_string())?;
        Ok(t)
    }
    fn call(
        &mut self,
        path: &str,
        dest: Option<&str>,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> Result<(), String> {
        self.serial += 1;
        let wire = method_call(self.serial, path, dest, iface, member, sig, body);
        self.stream
            .write_all(&wire)
            .map_err(|e| format!("tray-bus: {e}"))
    }
    fn await_reply(&mut self) -> Result<Message, String> {
        let want = self.serial;
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if std::time::Instant::now() >= end {
                return Err("tray-bus: reply timed out".into());
            }
            for m in self.pump()? {
                if m.reply_serial == Some(want) {
                    if m.kind == 3 {
                        return Err("tray-bus: call refused".into());
                    }
                    return Ok(m);
                }
            }
        }
    }
    /// Read what's available and answer calls. Returns parsed messages.
    pub(crate) fn pump(&mut self) -> Result<Vec<Message>, String> {
        // Buffered messages go first, since a quiet socket shouldn't
        // strand the 65th message of a flood behind a read timeout.
        if parse(&self.incoming)?.is_none() {
            let mut buf = [0u8; 8192];
            match self.stream.read(&mut buf) {
                Ok(0) => return Err("tray-bus: closed".into()),
                Ok(n) => {
                    if self.incoming.len() + n > 1 << 20 {
                        return Err("tray-bus: oversize".into());
                    }
                    self.incoming.extend(&buf[..n])
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Ok(Vec::new())
                }
                Err(e) => return Err(format!("tray-bus: {e}")),
            }
        }
        let mut out = Vec::new();
        let mut count = 0;
        while count < 64 {
            let Some((m, n)) = parse(&self.incoming)? else {
                break;
            };
            count += 1;
            self.incoming.drain(..n);
            if m.kind == 1 {
                self.answer(&m)?;
            } else {
                out.push(m);
            }
        }
        Ok(out)
    }
    fn reply(&mut self, to: &Message, sig: &str, body: &[u8]) -> Result<(), String> {
        self.serial += 1;
        let mut fields = Vec::new();
        let field = |f: &mut Vec<u8>, c: u8, s: &str, w: &dyn Fn(&mut Vec<u8>)| {
            align(f, 8);
            f.push(c);
            put_sig(f, s);
            w(f);
        };
        field(&mut fields, 5, "u", &|b| put_u32(b, to.serial));
        if let Some(d) = &to.sender {
            field(&mut fields, 6, "s", &|b| put_str(b, d));
        }
        if !sig.is_empty() {
            field(&mut fields, 8, "g", &|b| put_sig(b, sig));
        }
        let mut out = vec![b'l', 2, 0, 1];
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(self.serial.to_le_bytes());
        out.extend((fields.len() as u32).to_le_bytes());
        out.extend(fields);
        align(&mut out, 8);
        out.extend(body);
        self.stream
            .write_all(&out)
            .map_err(|e| format!("tray-bus: {e}"))
    }
    fn properties(&self) -> Vec<u8> {
        // a{sv}
        let mut body = Vec::new();
        put_array(&mut body, 8, |entries| {
            let e = |b: &mut Vec<u8>, k: &str, sig: &str, w: &dyn Fn(&mut Vec<u8>)| {
                align(b, 8);
                put_str(b, k);
                put_sig(b, sig);
                w(b);
            };
            e(entries, "Category", "s", &|b| put_str(b, "SystemServices"));
            e(entries, "Id", "s", &|b| put_str(b, "farmd"));
            e(entries, "Title", "s", &|b| put_str(b, "farmd"));
            e(entries, "Status", "s", &|b| {
                put_str(
                    b,
                    if self.state.color == "red" {
                        "NeedsAttention"
                    } else {
                        "Active"
                    },
                )
            });
            e(entries, "WindowId", "i", &|b| put_i32(b, 0));
            e(entries, "IconName", "s", &|b| put_str(b, ""));
            let rgba = crate::tray::icon_rgba(&self.state, 32);
            let argb: Vec<u8> = rgba
                .chunks(4)
                .flat_map(|p| [p[3], p[0], p[1], p[2]])
                .collect();
            e(entries, "IconPixmap", "a(iiay)", &|b| {
                put_array(b, 8, |inner| {
                    put_i32(inner, 32);
                    put_i32(inner, 32);
                    put_bytes(inner, &argb);
                });
            });
            e(entries, "Menu", "o", &|b| put_str(b, "/MenuBar"));
            e(entries, "ItemIsMenu", "b", &|b| put_u32(b, 0));
            let tip = self.state.tooltip.clone();
            e(entries, "ToolTip", "(sa(iiay)ss)", &|b| {
                align(b, 8);
                put_str(b, "");
                put_array(b, 8, |_| {});
                put_str(b, &tip);
                put_str(b, "");
            });
        });
        body
    }
    fn answer(&mut self, m: &Message) -> Result<(), String> {
        let want = match (m.interface.as_deref(), m.member.as_deref()) {
            (Some("org.freedesktop.DBus.Properties"), Some("GetAll")) => {
                ("/StatusNotifierItem", "s")
            }
            (Some("org.freedesktop.DBus.Introspectable"), Some("Introspect")) => {
                ("/StatusNotifierItem", "")
            }
            (Some("org.kde.StatusNotifierItem"), Some("Activate")) => ("/StatusNotifierItem", "ii"),
            (Some("com.canonical.dbusmenu"), Some("GetLayout")) => ("/MenuBar", "iias"),
            (Some("com.canonical.dbusmenu"), Some("AboutToShow")) => ("/MenuBar", "i"),
            (Some("com.canonical.dbusmenu"), Some("Event")) => ("/MenuBar", "isvu"),
            _ => return self.reply(m, "", &[]),
        };
        if m.sender.is_none() || m.path.as_deref() != Some(want.0) || m.signature != want.1 {
            return self.reply(m, "", &[]);
        }
        match (m.interface.as_deref(), m.member.as_deref()) {
            (Some("org.freedesktop.DBus.Properties"), Some("GetAll")) => {
                let body = self.properties();
                self.reply(m, "a{sv}", &body)
            }
            (Some("org.freedesktop.DBus.Introspectable"), Some("Introspect")) => {
                let mut b = Vec::new();
                put_str(&mut b, "<node><interface name=\"org.kde.StatusNotifierItem\"/><interface name=\"com.canonical.dbusmenu\"/></node>");
                self.reply(m, "s", &b)
            }
            (Some("org.kde.StatusNotifierItem"), Some("Activate")) => {
                self.action = Some("open-dashboard".into());
                self.reply(m, "", &[])
            }
            (Some("com.canonical.dbusmenu"), Some("AboutToShow")) => {
                crate::tray::refresh_presence_on_menu_open(
                    &mut self.state.menu,
                    probe_session_idle_ms(),
                );
                self.menu_revision = self.menu_revision.wrapping_add(1).max(1);
                let mut b = Vec::new();
                put_u32(&mut b, 1); // needUpdate = true
                self.reply(m, "b", &b)
            }
            (Some("com.canonical.dbusmenu"), Some("GetLayout")) => {
                // u(ia{sv}av): revision, root with children; labels, enabled,
                // and native checkmarks ride a{sv} so GNOME AppIndicator and
                // KDE Plasma render disabled headers and dark/light themes natively.
                let mut b = Vec::new();
                put_u32(&mut b, self.menu_revision);
                align(&mut b, 8);
                put_i32(&mut b, 0);
                put_array(&mut b, 8, |_| {});
                put_array(&mut b, 1, |kids| {
                    for (i, item) in self.state.menu.iter().enumerate() {
                        let (checked, display_label) = match item.label.strip_prefix("✓ ") {
                            Some(rest) => (true, rest),
                            None => (false, item.label.as_str()),
                        };
                        put_sig(kids, "(ia{sv}av)");
                        align(kids, 8);
                        put_i32(kids, i as i32 + 1);
                        put_array(kids, 8, |props| {
                            align(props, 8);
                            put_str(props, "label");
                            put_sig(props, "s");
                            put_str(props, display_label);
                            align(props, 8);
                            put_str(props, "enabled");
                            put_sig(props, "b");
                            put_u32(props, if item.enabled { 1 } else { 0 });
                            if checked {
                                align(props, 8);
                                put_str(props, "toggle-type");
                                put_sig(props, "s");
                                put_str(props, "checkmark");
                                align(props, 8);
                                put_str(props, "toggle-state");
                                put_sig(props, "i");
                                put_i32(props, 1);
                            }
                        });
                        put_u32(kids, 0);
                    }
                });
                self.reply(m, "u(ia{sv}av)", &b)
            }
            (Some("com.canonical.dbusmenu"), Some("Event")) => {
                if m.body.len() >= 8 {
                    let id = i32::from_le_bytes(m.body[..4].try_into().unwrap());
                    let n = u32::from_le_bytes(m.body[4..8].try_into().unwrap()) as usize;
                    if m.body.get(8..8 + n) != Some(b"clicked".as_slice()) {
                        return self.reply(m, "", &[]);
                    }
                    if id >= 1 {
                        if let Some(item) = self.state.menu.get((id - 1) as usize) {
                            if item.enabled {
                                self.action = Some(item.id.clone());
                            }
                        }
                    }
                }
                self.reply(m, "", &[])
            }
            _ => self.reply(m, "", &[]),
        }
    }
    pub(crate) fn take_action(&mut self) -> Option<String> {
        self.action.take()
    }
    fn wait_inner(&mut self, delay: std::time::Duration) -> Option<String> {
        // The delay is a floor on polling, not a ceiling on waiting:
        // actions queue here, so a spoofed Activate loop can't drive
        // health fetches faster than the dashboard would.
        let end = std::time::Instant::now() + delay;
        loop {
            if let Some(a) = self.take_action() {
                return Some(a);
            }
            if std::time::Instant::now() >= end {
                return None;
            }
            let left = end
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or_default();
            self.stream
                .set_read_timeout(Some(left.min(std::time::Duration::from_millis(200))))
                .ok();
            match self.pump() {
                Ok(_) => {}
                Err(e) if e.contains("closed") => return Some("quit-tray".into()),
                Err(_) => return Some("quit-tray".into()),
            }
        }
    }
}
impl Adapter for LinuxTray {
    fn apply(&mut self, state: &TrayState) -> Result<(), String> {
        self.state = state.clone();
        self.menu_revision = self.menu_revision.wrapping_add(1).max(1);
        for signal in ["NewIcon", "NewToolTip", "NewStatus"] {
            self.serial += 1;
            let mut fields = Vec::new();
            let f = |b: &mut Vec<u8>, c: u8, s: &str, w: &dyn Fn(&mut Vec<u8>)| {
                align(b, 8);
                b.push(c);
                put_sig(b, s);
                w(b);
            };
            f(&mut fields, 1, "o", &|b| put_str(b, "/StatusNotifierItem"));
            f(&mut fields, 2, "s", &|b| {
                put_str(b, "org.kde.StatusNotifierItem")
            });
            f(&mut fields, 3, "s", &|b| put_str(b, signal));
            let mut body = Vec::new();
            if signal == "NewStatus" {
                f(&mut fields, 8, "g", &|b| put_sig(b, "s"));
                put_str(
                    &mut body,
                    if self.state.color == "red" {
                        "NeedsAttention"
                    } else {
                        "Active"
                    },
                );
            }
            let mut out = vec![b'l', 4, 0, 1];
            out.extend((body.len() as u32).to_le_bytes());
            out.extend(self.serial.to_le_bytes());
            out.extend((fields.len() as u32).to_le_bytes());
            out.extend(fields);
            align(&mut out, 8);
            out.extend(body);
            self.stream
                .write_all(&out)
                .map_err(|e| format!("tray-bus: {e}"))?;
        }
        // Notify dbusmenu hosts (GNOME AppIndicator / KDE Plasma) that menu items changed.
        self.serial += 1;
        let mut fields = Vec::new();
        let f = |b: &mut Vec<u8>, c: u8, s: &str, w: &dyn Fn(&mut Vec<u8>)| {
            align(b, 8);
            b.push(c);
            put_sig(b, s);
            w(b);
        };
        f(&mut fields, 1, "o", &|b| put_str(b, "/MenuBar"));
        f(&mut fields, 2, "s", &|b| {
            put_str(b, "com.canonical.dbusmenu")
        });
        f(&mut fields, 3, "s", &|b| put_str(b, "LayoutUpdated"));
        f(&mut fields, 8, "g", &|b| put_sig(b, "ui"));
        let mut body = Vec::new();
        put_u32(&mut body, self.menu_revision);
        put_i32(&mut body, 0);
        let mut out = vec![b'l', 4, 0, 1];
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(self.serial.to_le_bytes());
        out.extend((fields.len() as u32).to_le_bytes());
        out.extend(fields);
        align(&mut out, 8);
        out.extend(body);
        self.stream
            .write_all(&out)
            .map_err(|e| format!("tray-bus: {e}"))?;
        Ok(())
    }
    fn wait(&mut self, delay: std::time::Duration) -> Option<String> {
        self.wait_inner(delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    #[test]
    fn fake_watcher_registers_and_headless_refuses() {
        // Headless refusal is a name, and worker/server never call this.
        let old = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        unsafe { std::env::remove_var("DBUS_SESSION_BUS_ADDRESS") };
        assert!(LinuxTray::new()
            .err()
            .unwrap()
            .starts_with("tray-no-session-bus:"));
        let dir = std::env::temp_dir().join(format!("farmtray{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("bus");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let mut seen = Vec::new();
            // Auth, then answer Hello/RequestName/Register by serial.
            let mut replied = 0;
            while replied < 3 {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                seen.extend(&buf[..n]);
                if seen.windows(4).any(|w| w == b"AUTH") && !seen.windows(2).any(|w| w == b"OK") {
                    s.write_all(b"OK 1234\r\n").unwrap();
                    seen.extend(b"OK");
                }
                while let Some(at) = seen.iter().position(|b| *b == b'l') {
                    if seen.len() - at < 16 {
                        break;
                    }
                    match parse(&seen[at..]) {
                        Ok(Some((m, used))) => {
                            seen.drain(..at + used);
                            if m.kind == 1 {
                                let mut fields = Vec::new();
                                align(&mut fields, 8);
                                fields.push(5);
                                put_sig(&mut fields, "u");
                                put_u32(&mut fields, m.serial);
                                align(&mut fields, 8);
                                fields.push(7);
                                put_sig(&mut fields, "s");
                                put_str(
                                    &mut fields,
                                    if replied < 2 {
                                        "org.freedesktop.DBus"
                                    } else {
                                        ":1.42"
                                    },
                                );
                                let mut out = vec![b'l', 2, 0, 1];
                                out.extend(0u32.to_le_bytes());
                                out.extend((100 + replied as u32).to_le_bytes());
                                out.extend((fields.len() as u32).to_le_bytes());
                                out.extend(fields);
                                align(&mut out, 8);
                                s.write_all(&out).unwrap();
                                replied += 1;
                            }
                        }
                        _ => break,
                    }
                }
            }
            // Keep reading the signals apply() sends; closing here
            // is what broke the tray's pipe.
            let mut sink = [0u8; 4096];
            while s.read(&mut sink).is_ok_and(|n| n > 0) {}
            replied
        });
        unsafe {
            std::env::set_var(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", sock.display()),
            )
        };
        let mut tray = LinuxTray::new().unwrap();
        tray.apply(&crate::tray::unavailable("x", 1)).unwrap();
        drop(tray);
        assert_eq!(server.join().unwrap(), 3);
        match old {
            Some(v) => unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", v) },
            None => unsafe { std::env::remove_var("DBUS_SESSION_BUS_ADDRESS") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn properties_wire_parses_whole() {
        let (a, b) = UnixStream::pair().unwrap();
        let _ = b;
        let tray = LinuxTray {
            stream: a,
            serial: 0,
            menu_revision: 1,
            incoming: Vec::new(),
            state: crate::tray::unavailable("x", 1),
            action: None,
            name: "x".into(),
        };
        let body = tray.properties();
        let mut r = Reader { b: &body, at: 0 };
        r.skip("a{sv}").unwrap();
        assert_eq!(r.at, body.len());
        // Hover gets the state's own tooltip, spelled in the wire.
        let tip = tray.state.tooltip.as_bytes();
        assert!(
            body.windows(tip.len()).any(|w| w == tip),
            "ToolTip lacks {:?}",
            tray.state.tooltip
        );
        assert!(body.windows(7).any(|w| w == b"ToolTip"));
    }

    #[test]
    fn sixty_fifth_buffered_message_is_not_stranded() {
        let (a, _b) = UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        let mut incoming = Vec::new();
        for n in 1..=65u32 {
            incoming.extend([b'l', 4, 0, 1]);
            incoming.extend(0u32.to_le_bytes());
            incoming.extend(n.to_le_bytes());
            incoming.extend(0u32.to_le_bytes());
        }
        let mut tray = LinuxTray {
            stream: a,
            serial: 0,
            menu_revision: 1,
            incoming,
            state: crate::tray::unavailable("x", 1),
            action: None,
            name: "x".into(),
        };
        assert_eq!(tray.pump().unwrap().len(), 64);
        let rest = tray.pump().unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].serial, 65);
    }
}
