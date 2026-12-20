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
    incoming: Vec<u8>,
    state: TrayState,
    pub(crate) action: Option<String>,
    name: String,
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
        loop {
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
        let mut buf = [0u8; 8192];
        match self.stream.read(&mut buf) {
            Ok(0) => return Err("tray-bus: closed".into()),
            Ok(n) => self.incoming.extend(&buf[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Ok(Vec::new())
            }
            Err(e) => return Err(format!("tray-bus: {e}")),
        }
        let mut out = Vec::new();
        while let Some((m, n)) = parse(&self.incoming)? {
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
        let mut field = |f: &mut Vec<u8>, c: u8, s: &str, w: &dyn Fn(&mut Vec<u8>)| {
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
        let mut entries = Vec::new();
        let mut e = |b: &mut Vec<u8>, k: &str, sig: &str, w: &dyn Fn(&mut Vec<u8>)| {
            align(b, 8);
            put_str(b, k);
            put_sig(b, sig);
            w(b);
        };
        e(&mut entries, "Category", "s", &|b| {
            put_str(b, "SystemServices")
        });
        e(&mut entries, "Id", "s", &|b| put_str(b, "farmd"));
        e(&mut entries, "Title", "s", &|b| put_str(b, "farmd"));
        e(&mut entries, "Status", "s", &|b| {
            put_str(
                b,
                if self.state.color == "red" {
                    "NeedsAttention"
                } else {
                    "Active"
                },
            )
        });
        e(&mut entries, "WindowId", "i", &|b| put_i32(b, 0));
        e(&mut entries, "IconName", "s", &|b| put_str(b, ""));
        let rgba = crate::tray::icon_rgba(&self.state, 32);
        let argb: Vec<u8> = rgba
            .chunks(4)
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect();
        e(&mut entries, "IconPixmap", "a(iiay)", &|b| {
            let mut inner = Vec::new();
            align(&mut inner, 8);
            put_i32(&mut inner, 32);
            put_i32(&mut inner, 32);
            put_bytes(&mut inner, &argb);
            put_u32(b, inner.len() as u32);
            b.extend(inner);
        });
        e(&mut entries, "Menu", "o", &|b| put_str(b, "/MenuBar"));
        e(&mut entries, "ItemIsMenu", "b", &|b| put_u32(b, 0));
        let tip = self.state.tooltip.clone();
        e(&mut entries, "ToolTip", "(sa(iiay)ss)", &|b| {
            align(b, 8);
            put_str(b, "");
            put_u32(b, 0);
            put_str(b, &tip);
            put_str(b, "");
        });
        let mut body = Vec::new();
        put_u32(&mut body, entries.len() as u32);
        body.extend(entries);
        body
    }
    fn answer(&mut self, m: &Message) -> Result<(), String> {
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
            (Some("com.canonical.dbusmenu"), Some("GetLayout")) => {
                // u(ia{sv}av): revision, root with children omitted in
                // properties-only form hosts accept; labels ride a{sv}.
                let mut b = Vec::new();
                put_u32(&mut b, 1);
                align(&mut b, 8);
                put_i32(&mut b, 0);
                put_u32(&mut b, 0);
                let mut kids = Vec::new();
                for (i, item) in self.state.menu.iter().enumerate() {
                    // v of (ia{sv}av)
                    let mut child = Vec::new();
                    align(&mut child, 8);
                    put_i32(&mut child, i as i32 + 1);
                    let mut props = Vec::new();
                    align(&mut props, 8);
                    put_str(&mut props, "label");
                    put_sig(&mut props, "s");
                    put_str(&mut props, &item.label);
                    put_u32(&mut child, props.len() as u32);
                    child.extend(props);
                    put_u32(&mut child, 0);
                    put_sig(&mut kids, "(ia{sv}av)");
                    // variant content aligns from message start; our
                    // child was built from an 8-aligned base below.
                    kids.extend(child);
                }
                put_u32(&mut b, kids.len() as u32);
                b.extend(kids);
                self.reply(m, "u(ia{sv}av)", &b)
            }
            (Some("com.canonical.dbusmenu"), Some("Event")) => {
                if m.body.len() >= 4 {
                    let id = i32::from_le_bytes(m.body[..4].try_into().unwrap());
                    if let Some(item) = self.state.menu.get((id - 1).max(0) as usize) {
                        self.action = Some(item.id.clone());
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
        let end = std::time::Instant::now() + delay;
        loop {
            if let Some(a) = self.take_action() {
                return Some(a);
            }
            let left = end.checked_duration_since(std::time::Instant::now())?;
            self.stream
                .set_read_timeout(Some(left.min(std::time::Duration::from_millis(200))))
                .ok();
            if self.pump().is_err() {
                return Some("quit-tray".into());
            }
        }
    }
}
impl Adapter for LinuxTray {
    fn apply(&mut self, state: &TrayState) -> Result<(), String> {
        self.state = state.clone();
        for signal in ["NewIcon", "NewToolTip", "NewStatus"] {
            self.serial += 1;
            let mut fields = Vec::new();
            let mut f = |b: &mut Vec<u8>, c: u8, s: &str, w: &dyn Fn(&mut Vec<u8>)| {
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
            let mut out = vec![b'l', 4, 0, 1];
            out.extend(0u32.to_le_bytes());
            out.extend(self.serial.to_le_bytes());
            out.extend((fields.len() as u32).to_le_bytes());
            out.extend(fields);
            align(&mut out, 8);
            self.stream
                .write_all(&out)
                .map_err(|e| format!("tray-bus: {e}"))?;
        }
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
        assert_eq!(server.join().unwrap(), 3);
        match old {
            Some(v) => unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", v) },
            None => unsafe { std::env::remove_var("DBUS_SESSION_BUS_ADDRESS") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
