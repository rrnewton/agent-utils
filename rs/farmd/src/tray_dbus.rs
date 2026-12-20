//! The bounded D-Bus wire subset a StatusNotifierItem needs.
//! Hand-written because ksni and slint aren't in any farm cache and
//! egui alone outweighs farmd; no libdbus, so a headless box loads
//! nothing. Little-endian, protocol 1, no file descriptors.

pub(crate) fn align(buf: &mut Vec<u8>, n: usize) {
    while !buf.len().is_multiple_of(n) {
        buf.push(0);
    }
}
pub(crate) fn put_u32(buf: &mut Vec<u8>, v: u32) {
    align(buf, 4);
    buf.extend(v.to_le_bytes());
}
pub(crate) fn put_i32(buf: &mut Vec<u8>, v: i32) {
    put_u32(buf, v as u32);
}
pub(crate) fn put_str(buf: &mut Vec<u8>, s: &str) {
    put_u32(buf, s.len() as u32);
    buf.extend(s.as_bytes());
    buf.push(0);
}
pub(crate) fn put_sig(buf: &mut Vec<u8>, s: &str) {
    buf.push(s.len() as u8);
    buf.extend(s.as_bytes());
    buf.push(0);
}
pub(crate) fn put_bytes(buf: &mut Vec<u8>, b: &[u8]) {
    put_u32(buf, b.len() as u32);
    buf.extend(b);
}

/// One method call. Headers are a(yv); only the fields the bus and
/// watcher need are sent, in code order.
pub(crate) fn method_call(
    serial: u32,
    path: &str,
    dest: Option<&str>,
    iface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::new();
    let mut field = |fields: &mut Vec<u8>, code: u8, sig: &str, write: &dyn Fn(&mut Vec<u8>)| {
        align(fields, 8);
        fields.push(code);
        put_sig(fields, sig);
        write(fields);
    };
    field(&mut fields, 1, "o", &|b| put_str(b, path));
    field(&mut fields, 2, "s", &|b| put_str(b, iface));
    field(&mut fields, 3, "s", &|b| put_str(b, member));
    if let Some(d) = dest {
        field(&mut fields, 6, "s", &|b| put_str(b, d));
    }
    if !signature.is_empty() {
        field(&mut fields, 8, "g", &|b| put_sig(b, signature));
    }
    let mut out = vec![b'l', 1, 0, 1];
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(serial.to_le_bytes());
    out.extend((fields.len() as u32).to_le_bytes());
    out.extend(fields);
    align(&mut out, 8);
    out.extend(body);
    out
}

#[derive(Debug, PartialEq)]
pub(crate) struct Message {
    pub kind: u8,
    pub serial: u32,
    pub reply_serial: Option<u32>,
    pub member: Option<String>,
    pub interface: Option<String>,
    pub path: Option<String>,
    pub sender: Option<String>,
    pub signature: String,
    pub body: Vec<u8>,
}

pub(crate) struct Reader<'a> {
    pub(crate) b: &'a [u8],
    pub(crate) at: usize,
}
impl Reader<'_> {
    fn align(&mut self, n: usize) {
        self.at = self.at.div_ceil(n) * n;
    }
    fn u8(&mut self) -> Result<u8, String> {
        let v = *self.b.get(self.at).ok_or("dbus-truncated")?;
        self.at += 1;
        Ok(v)
    }
    fn u32(&mut self) -> Result<u32, String> {
        self.align(4);
        let s = self.b.get(self.at..self.at + 4).ok_or("dbus-truncated")?;
        self.at += 4;
        Ok(u32::from_le_bytes(s.try_into().unwrap()))
    }
    fn str(&mut self) -> Result<String, String> {
        let n = self.u32()? as usize;
        let s = self.b.get(self.at..self.at + n).ok_or("dbus-truncated")?;
        self.at += n + 1;
        String::from_utf8(s.to_vec()).map_err(|_| "dbus-utf8".to_string())
    }
    fn sig(&mut self) -> Result<String, String> {
        let n = self.u8()? as usize;
        let s = self.b.get(self.at..self.at + n).ok_or("dbus-truncated")?;
        self.at += n + 1;
        String::from_utf8(s.to_vec()).map_err(|_| "dbus-utf8".to_string())
    }
    /// Skip one complete value of `sig`, bounded by the buffer.
    pub(crate) fn skip(&mut self, sig: &str) -> Result<(), String> {
        let (n, _) = self.skip_one(sig)?;
        if n != sig.len() {
            return Err("dbus-signature".into());
        }
        Ok(())
    }
    fn skip_one(&mut self, sig: &str) -> Result<(usize, ()), String> {
        let c = sig.chars().next().ok_or("dbus-signature")?;
        match c {
            'y' => {
                self.u8()?;
                Ok((1, ()))
            }
            'b' | 'u' | 'i' | 'h' => {
                self.u32()?;
                Ok((1, ()))
            }
            'n' | 'q' => {
                self.align(2);
                self.at += 2;
                Ok((1, ()))
            }
            'x' | 't' | 'd' => {
                self.align(8);
                self.at += 8;
                Ok((1, ()))
            }
            's' | 'o' => {
                self.str()?;
                Ok((1, ()))
            }
            'g' => {
                self.sig()?;
                Ok((1, ()))
            }
            'v' => {
                let s = self.sig()?;
                self.skip(&s)?;
                Ok((1, ()))
            }
            'a' => {
                let len = self.u32()? as usize;
                self.align(match sig.as_bytes().get(1) {
                    Some(b'(' | b'{' | b'x' | b't' | b'd') => 8,
                    Some(b'n' | b'q') => 2,
                    Some(b'y' | b'g' | b'v') => 1,
                    _ => 4,
                });
                let end = self.at + len;
                let (used, _) = (1, ());
                let inner = &sig[1..];
                let (w, _) = type_width(inner)?;
                while self.at < end {
                    self.skip(&inner[..w])?;
                }
                self.at = end;
                Ok((used + w, ()))
            }
            '(' | '{' => {
                self.align(8);
                let close = if c == '(' { ')' } else { '}' };
                let mut at = 1;
                while sig[at..].chars().next() != Some(close) {
                    let (w, _) = self.skip_one(&sig[at..])?;
                    at += w;
                }
                Ok((at + 1, ()))
            }
            _ => Err("dbus-signature".into()),
        }
    }
}
fn type_width(sig: &str) -> Result<(usize, ()), String> {
    let c = sig.chars().next().ok_or("dbus-signature")?;
    match c {
        'a' => Ok((1 + type_width(&sig[1..])?.0, ())),
        '(' | '{' => {
            let close = if c == '(' { ')' } else { '}' };
            let mut at = 1;
            while sig[at..].chars().next() != Some(close) {
                at += type_width(&sig[at..])?.0;
            }
            Ok((at + 1, ()))
        }
        _ => Ok((1, ())),
    }
}

/// Parse one message, or None when more bytes are needed.
pub(crate) fn parse(b: &[u8]) -> Result<Option<(Message, usize)>, String> {
    if b.len() < 16 {
        return Ok(None);
    }
    if b[0] != b'l' || b[3] != 1 {
        return Err("dbus-protocol".into());
    }
    let body_len = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    let fields_len = u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;
    if body_len > 1 << 20 || fields_len > 1 << 16 {
        return Err("dbus-oversize".into());
    }
    let header = (16 + fields_len).div_ceil(8) * 8;
    if b.len() < header + body_len {
        return Ok(None);
    }
    let mut m = Message {
        kind: b[1],
        serial: u32::from_le_bytes(b[8..12].try_into().unwrap()),
        reply_serial: None,
        member: None,
        interface: None,
        path: None,
        sender: None,
        signature: String::new(),
        body: b[header..header + body_len].to_vec(),
    };
    let mut r = Reader { b, at: 16 };
    while r.at < 16 + fields_len {
        r.align(8);
        if r.at >= 16 + fields_len {
            break;
        }
        let code = r.u8()?;
        let sig = r.sig()?;
        match code {
            1 => m.path = Some(r.str()?),
            2 => m.interface = Some(r.str()?),
            3 => m.member = Some(r.str()?),
            5 => m.reply_serial = Some(r.u32()?),
            7 => m.sender = Some(r.str()?),
            8 => m.signature = r.sig()?,
            _ => r.skip(&sig)?,
        }
    }
    Ok(Some((m, header + body_len)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hello_round_trips_and_truncation_waits() {
        let wire = method_call(
            1,
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        );
        let (m, n) = parse(&wire).unwrap().unwrap();
        assert_eq!(n, wire.len());
        assert_eq!(m.member.as_deref(), Some("Hello"));
        assert_eq!(m.path.as_deref(), Some("/org/freedesktop/DBus"));
        assert!(parse(&wire[..10]).unwrap().is_none());
        let mut body = Vec::new();
        put_str(&mut body, "org.kde.StatusNotifierItem-1-1");
        let wire = method_call(
            2,
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "org.freedesktop.DBus",
            "RequestName",
            "su",
            &body,
        );
        assert_eq!(parse(&wire).unwrap().unwrap().0.signature, "su");
        let mut bad = wire.clone();
        bad[0] = b'B';
        assert!(parse(&bad).is_err());
    }
}

/// One array whose elements align to `element`, built in place.
/// Building entries standalone and prefixing the length puts every
/// dict entry four bytes early, which real hosts reject.
pub(crate) fn put_array(buf: &mut Vec<u8>, element: usize, write: impl FnOnce(&mut Vec<u8>)) {
    align(buf, 4);
    let at = buf.len();
    buf.extend(0u32.to_le_bytes());
    align(buf, element);
    let start = buf.len();
    write(buf);
    let len = (buf.len() - start) as u32;
    buf[at..at + 4].copy_from_slice(&len.to_le_bytes());
}
