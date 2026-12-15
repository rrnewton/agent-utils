//! Rust edition of `agentctl chat history` (#545 rust-primary-agentctl-chat-readers).
//!
//! Reads every retained reply body for one request from the durable bridge
//! state, in either of the two layouts a bridge can hold: the polling
//! bridge's `reply_storage` 2 artifacts under `replies/items/`, and the
//! current runtime's flat `replies/<key>-NNNNNN.json` records beside a
//! request that counts its replies in `reply_count` (#2454
//! chat-history-config-space). This is a pure reader: it takes the same
//! shared state lock, validates the request summary and every reply artifact
//! the way the existing reader does, and prints the same JSON document. For
//! the `reply_storage` 2 layout the other edition remains the writer until
//! the launch slice moves; this reader must therefore treat its on-disk
//! format as a foreign, versioned format — the reply item identity is a
//! UUIDv5 derivation, implemented here (with the SHA-1 it needs) rather than
//! hand-maintained a second time in the other edition's terms.

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde_json::Value;

const MAX_REPLY_ITEMS: i64 = 1_000_000;
const MAX_REPLY_BYTES: i64 = 30_000;
const REPLY_BUCKET_SIZE: i64 = 1_000;
/// Encoded-file caps the writers already enforce. The bridge cap is the
/// current runtime's 1 MiB, the union of the two editions: the polling
/// edition's 512 KiB
/// would refuse current state the runtime wrote and reads back. The
/// request and current reply caps are the runtime's record caps; the
/// `reply_storage` 2 item cap is the polling edition's reply artifact cap.
pub(crate) const MAX_BRIDGE_RECORD_BYTES: usize = 1 << 20;
pub(crate) const MAX_REQUEST_RECORD_BYTES: usize = 512 * 1_024;
const MAX_REPLY_ARTIFACT_BYTES: usize = 256 * 1_024;
const MAX_REPLY_RECORD_BYTES: usize = 64 * 1_024;
const ALLOWED_ITEM_FIELDS: [&str; 8] = [
    "reply_key",
    "request_id",
    "reply_source",
    "text",
    "reply_ordinal",
    "reply_shift_from",
    "reply_id",
    "replied_at",
];

type Result<T> = std::result::Result<T, String>;

fn invalid(message: impl Into<String>) -> String {
    message.into()
}

/// One JSON value that remembers object field order, for byte-faithful output.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ordered {
    Null,
    Bool(bool),
    Int(i64),
    /// A non-integer number, kept as written; validation rejects these in items.
    RawNumber(String),
    Text(String),
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl Ordered {
    /// Build an object from ordered fields.
    pub(crate) fn object(fields: Vec<(String, Ordered)>) -> Self {
        Ordered::Object(fields)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Ordered> {
        match self {
            Ordered::Object(fields) => fields.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_text(&self) -> Option<&str> {
        match self {
            Ordered::Text(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn as_int(&self) -> Option<i64> {
        match self {
            Ordered::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// Serialize like `json.dumps(..., indent=2)` in the other edition: two-space indent and
    /// `\uXXXX` escapes for every non-ASCII character.
    pub(crate) fn dump(&self, indent: usize, out: &mut String) {
        match self {
            Ordered::Null => out.push_str("null"),
            Ordered::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Ordered::Int(value) => out.push_str(&value.to_string()),
            Ordered::RawNumber(raw) => out.push_str(raw),
            Ordered::Text(text) => dump_string(text, out),
            Ordered::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                for (index, item) in items.iter().enumerate() {
                    out.push_str(&" ".repeat(indent + 2));
                    item.dump(indent + 2, out);
                    if index + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(indent));
                out.push(']');
            }
            Ordered::Object(fields) => {
                if fields.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                for (index, (key, value)) in fields.iter().enumerate() {
                    out.push_str(&" ".repeat(indent + 2));
                    dump_string(key, out);
                    out.push_str(": ");
                    value.dump(indent + 2, out);
                    if index + 1 < fields.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(indent));
                out.push('}');
            }
        }
    }
}

fn dump_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            character if (character as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character if (character as u32) < 0x7f => out.push(character),
            character => {
                let mut buffer = [0_u16; 2];
                for unit in character.encode_utf16(&mut buffer) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Minimal JSON parser producing [`Ordered`]; item artifacts are small.
pub(crate) struct Parser<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Parser<'a> {
    pub(crate) fn parse(text: &'a str) -> Result<Ordered> {
        let mut parser = Parser {
            bytes: text.as_bytes(),
            index: 0,
        };
        let value = parser.value()?;
        parser.whitespace();
        if parser.index != parser.bytes.len() {
            return Err(invalid("trailing data after JSON document"));
        }
        Ok(value)
    }

    fn whitespace(&mut self) {
        while self
            .bytes
            .get(self.index)
            .is_some_and(|b| b.is_ascii_whitespace())
        {
            self.index += 1;
        }
    }

    fn peek(&mut self) -> Result<u8> {
        self.whitespace();
        self.bytes
            .get(self.index)
            .copied()
            .ok_or_else(|| invalid("unexpected end of JSON"))
    }

    fn value(&mut self) -> Result<Ordered> {
        match self.peek()? {
            b'{' => {
                self.index += 1;
                let mut fields = Vec::new();
                if self.peek()? == b'}' {
                    self.index += 1;
                    return Ok(Ordered::Object(fields));
                }
                loop {
                    let key = match self.value()? {
                        Ordered::Text(text) => text,
                        _ => return Err(invalid("object key is not a string")),
                    };
                    if self.peek()? != b':' {
                        return Err(invalid("expected ':' in object"));
                    }
                    self.index += 1;
                    let value = self.value()?;
                    fields.push((key, value));
                    match self.peek()? {
                        b',' => self.index += 1,
                        b'}' => {
                            self.index += 1;
                            return Ok(Ordered::Object(fields));
                        }
                        _ => return Err(invalid("expected ',' or '}' in object")),
                    }
                }
            }
            b'[' => {
                self.index += 1;
                let mut items = Vec::new();
                if self.peek()? == b']' {
                    self.index += 1;
                    return Ok(Ordered::Array(items));
                }
                loop {
                    items.push(self.value()?);
                    match self.peek()? {
                        b',' => self.index += 1,
                        b']' => {
                            self.index += 1;
                            return Ok(Ordered::Array(items));
                        }
                        _ => return Err(invalid("expected ',' or ']' in array")),
                    }
                }
            }
            b'"' => Ok(Ordered::Text(self.string()?)),
            b't' => self.literal("true", Ordered::Bool(true)),
            b'f' => self.literal("false", Ordered::Bool(false)),
            b'n' => self.literal("null", Ordered::Null),
            _ => self.number(),
        }
    }

    fn literal(&mut self, word: &str, value: Ordered) -> Result<Ordered> {
        if self.bytes[self.index..].starts_with(word.as_bytes()) {
            self.index += word.len();
            Ok(value)
        } else {
            Err(invalid("invalid JSON literal"))
        }
    }

    fn number(&mut self) -> Result<Ordered> {
        let start = self.index;
        while self
            .bytes
            .get(self.index)
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.index += 1;
        }
        if start == self.index {
            return Err(invalid("invalid JSON value"));
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.index])
            .map_err(|_| invalid("invalid number"))?;
        if !raw.contains(['.', 'e', 'E']) {
            if let Ok(value) = raw.parse::<i64>() {
                return Ok(Ordered::Int(value));
            }
        }
        Ok(Ordered::RawNumber(raw.to_owned()))
    }

    fn string(&mut self) -> Result<String> {
        if self.peek()? != b'"' {
            return Err(invalid("expected string"));
        }
        self.index += 1;
        let mut out = String::new();
        loop {
            let byte = *self
                .bytes
                .get(self.index)
                .ok_or_else(|| invalid("unterminated string"))?;
            self.index += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = *self
                        .bytes
                        .get(self.index)
                        .ok_or_else(|| invalid("unterminated escape"))?;
                    self.index += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            if (0xd800..0xdc00).contains(&first) {
                                if self.bytes.get(self.index) == Some(&b'\\')
                                    && self.bytes.get(self.index + 1) == Some(&b'u')
                                {
                                    self.index += 2;
                                    let second = self.hex4()?;
                                    let combined = 0x1_0000
                                        + (((first - 0xd800) as u32) << 10)
                                        + (second as u32).saturating_sub(0xdc00);
                                    out.push(
                                        char::from_u32(combined)
                                            .ok_or_else(|| invalid("invalid surrogate pair"))?,
                                    );
                                } else {
                                    return Err(invalid("unpaired surrogate in string"));
                                }
                            } else {
                                out.push(
                                    char::from_u32(first as u32)
                                        .ok_or_else(|| invalid("invalid unicode escape"))?,
                                );
                            }
                        }
                        _ => return Err(invalid("invalid string escape")),
                    }
                }
                _ => {
                    // Re-decode the UTF-8 sequence starting here.
                    let rest = &self.bytes[self.index - 1..];
                    let text = std::str::from_utf8(rest)
                        .map_err(|_| invalid("invalid UTF-8 in string"))?;
                    let character = text.chars().next().ok_or_else(|| invalid("empty string"))?;
                    out.push(character);
                    self.index += character.len_utf8() - 1;
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u16> {
        let raw = self
            .bytes
            .get(self.index..self.index + 4)
            .ok_or_else(|| invalid("short unicode escape"))?;
        let text = std::str::from_utf8(raw).map_err(|_| invalid("invalid unicode escape"))?;
        self.index += 4;
        u16::from_str_radix(text, 16).map_err(|_| invalid("invalid unicode escape"))
    }
}

/// SHA-1 (FIPS 180-1), needed only for UUIDv5 reply identities.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_length = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_length.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut words = [0_u32; 80];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[index * 4],
                chunk[index * 4 + 1],
                chunk[index * 4 + 2],
                chunk[index * 4 + 3],
            ]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) =
            (state[0], state[1], state[2], state[3], state[4]);
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999_u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }
    let mut out = [0_u8; 20];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn uuid_bytes(text: &str) -> Result<[u8; 16]> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(format!("request_id {text:?} is not a UUID")));
    }
    let mut out = [0_u8; 16];
    for index in 0..16 {
        out[index] = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16)
            .map_err(|_| invalid("invalid UUID"))?;
    }
    Ok(out)
}

fn format_uuid(bytes: &[u8; 16]) -> String {
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// UUIDv5 (SHA-1, RFC 4122) of `name` under the namespace UUID `base`.
fn uuid5(base: &str, name: &str) -> Result<String> {
    if name.is_empty() {
        return Ok(format_uuid(&uuid_bytes(base)?));
    }
    let namespace = uuid_bytes(base)?;
    let mut data = namespace.to_vec();
    data.extend_from_slice(name.as_bytes());
    let digest = sha1(&data);
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format_uuid(&bytes))
}

fn reply_identity(record: &Value, index: i64) -> Result<String> {
    let base = record
        .get("request_id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("request request_id must be a string"))?;
    if index == 0 {
        // Validate it is a UUID, then return it normalized like the other edition's UUID string.
        return Ok(format_uuid(&uuid_bytes(base)?));
    }
    uuid5(base, &format!("reply:{index}"))
}

fn valid_timestamp(value: &str) -> bool {
    // RFC3339 with timezone and at most nine fractional digits (the other edition's
    // `_RFC3339_TIMESTAMP` shape), with real calendar ranges.
    if value.len() > 128 {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let shape = digit(0)
        && digit(1)
        && digit(2)
        && digit(3)
        && bytes.get(4) == Some(&b'-')
        && digit(5)
        && digit(6)
        && bytes.get(7) == Some(&b'-')
        && digit(8)
        && digit(9)
        && matches!(bytes.get(10), Some(b'T') | Some(b't'))
        && digit(11)
        && digit(12)
        && bytes.get(13) == Some(&b':')
        && digit(14)
        && digit(15)
        && bytes.get(16) == Some(&b':')
        && digit(17)
        && digit(18);
    if !shape {
        return false;
    }
    let number =
        |start: usize, len: usize| -> Option<u32> { value.get(start..start + len)?.parse().ok() };
    let (year, month, day, hour, minute, second) = (
        number(0, 4).unwrap_or(0),
        number(5, 2).unwrap_or(0),
        number(8, 2).unwrap_or(0),
        number(11, 2).unwrap_or(0),
        number(14, 2).unwrap_or(0),
        number(17, 2).unwrap_or(0),
    );
    // A real calendar date, as the other edition's `datetime` check: the
    // Gregorian leap rule, so 1900 has no 29 February and 2000 does.
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if !(1..=9999).contains(&year)
        || !(1..=month_days).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return false;
    }
    let mut index = 19;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start || index - start > 9 {
            return false;
        }
    }
    match bytes.get(index) {
        Some(b'Z') | Some(b'z') => index + 1 == bytes.len(),
        Some(b'+') | Some(b'-') => {
            // Total minutes, not a minute field under 60: the other
            // edition's `fromisoformat` folds offset minutes, so it
            // accepts `+00:60` and `+22:99` and refuses `+23:60`, whose
            // total is the whole day a timezone offset must stay inside.
            index + 6 == bytes.len()
                && digit(index + 1)
                && digit(index + 2)
                && bytes.get(index + 3) == Some(&b':')
                && digit(index + 4)
                && digit(index + 5)
                && number(index + 1, 2).unwrap_or(99) * 60 + number(index + 4, 2).unwrap_or(99)
                    < 1_440
        }
        _ => false,
    }
}

fn summary_count(record: &Value, field: &str) -> Result<i64> {
    let value = record.get(field).cloned().unwrap_or(Value::from(0));
    match value.as_i64() {
        Some(count) if (0..=MAX_REPLY_ITEMS).contains(&count) && value.is_i64() => Ok(count),
        _ => Err(invalid(format!(
            "saved {field} must be an integer between 0 and {MAX_REPLY_ITEMS}"
        ))),
    }
}

fn summary_bytes(record: &Value, field: &str) -> Result<i64> {
    let value = record.get(field).cloned().unwrap_or(Value::from(0));
    match value.as_i64() {
        Some(count)
            if value.is_i64() && (0..=MAX_REPLY_ITEMS * MAX_REPLY_BYTES).contains(&count) =>
        {
            Ok(count)
        }
        _ => Err(invalid(format!(
            "saved {field} is outside the durable reply byte range"
        ))),
    }
}

fn reply_summary(record: &Value) -> Result<(i64, i64, i64, i64)> {
    if record.get("reply_storage").and_then(Value::as_i64) != Some(2) {
        return Err(invalid("reply outbox migration was not completed"));
    }
    let count = summary_count(record, "reply_item_count")?;
    let sent = summary_count(record, "reply_sent_count")?;
    let total_bytes = summary_bytes(record, "reply_total_bytes")?;
    let pending_bytes = summary_bytes(record, "reply_pending_bytes")?;
    if sent > count || pending_bytes > total_bytes {
        return Err(invalid(
            "saved reply summary counts or bytes are inconsistent",
        ));
    }
    Ok((count, sent, total_bytes, pending_bytes))
}

pub(crate) fn request_path(state: &Path, key: &str) -> Result<PathBuf> {
    let valid = (12..=64).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid {
        return Err(invalid(
            "request must be a hexadecimal key or unique prefix of at least 12 characters",
        ));
    }
    let directory = state.join("requests");
    let mut matches: Vec<PathBuf> = Vec::new();
    let entries = std::fs::read_dir(&directory)
        .map_err(|error| invalid(format!("cannot read {}: {error}", directory.display())))?;
    for entry in entries {
        let entry = entry.map_err(|error| invalid(format!("cannot read requests: {error}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(key) && name.ends_with(".json") {
            matches.push(entry.path());
        }
    }
    matches.sort();
    if matches.len() != 1 {
        return Err(invalid(format!(
            "request prefix must identify exactly one saved request; found {}",
            matches.len()
        )));
    }
    Ok(matches.into_iter().next().unwrap_or_default())
}

fn reply_item_path(state: &Path, key: &str, index: i64, sent: bool) -> PathBuf {
    state
        .join("replies")
        .join("items")
        .join(&key[0..2])
        .join(&key[2..4])
        .join(key)
        .join(if sent { "history" } else { "pending" })
        .join(format!("{:04}", index / REPLY_BUCKET_SIZE))
        .join(format!("{index:06}.json"))
}

/// One private state artifact, read the way both writers read theirs:
/// no symlink followed, a regular owner-only file of this account with
/// at most one link, the cap refused from the opened file's own length
/// before any byte is read, and a file that changes length while it is
/// read refused rather than returned in part. This copies the current
/// runtime's private artifact reader, which is private to its module;
/// sharing that one is a later dedup, and `chat context` reads its two
/// state files here rather than growing a third copy. `O_NONBLOCK`
/// matters most under a lock: history reads the request and the replies
/// under the shared state lock, so a pipe left where a record belongs
/// must be refused by the type check instead of blocking the open, and
/// with it every bridge writer waiting for the exclusive side; context
/// holds no lock, and the pipe would hang only its own reader. It
/// changes nothing for a regular file. No links left means a writer renamed a replacement over the file after
/// it was opened, so what was opened is a complete earlier copy; more
/// than one link is a hard link to the record, and is refused.
fn read_private_artifact(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| invalid(format!("cannot read {}: {error}", path.display())))?;
    let metadata = file
        .metadata()
        .map_err(|error| invalid(format!("cannot read {}: {error}", path.display())))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() > 1
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(invalid(format!(
            "chat artifact is not a private owner-only regular file: {}",
            path.display()
        )));
    }
    let maximum_u64 = u64::try_from(maximum).unwrap_or(u64::MAX);
    if metadata.len() > maximum_u64 {
        return Err(invalid(format!(
            "chat artifact exceeds {maximum} bytes: {}",
            path.display()
        )));
    }
    let mut bytes = Vec::with_capacity(
        usize::try_from(metadata.len())
            .unwrap_or(maximum)
            .min(maximum),
    );
    Read::by_ref(&mut file)
        .take(maximum_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| invalid(format!("cannot read {}: {error}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(invalid(format!(
            "chat artifact changed while it was read: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

/// Strict JSON from already bounded bytes: duplicate keys at every
/// depth, non-standard constants, raw control characters, bad numbers,
/// trailing data and nesting past serde's recursion limit are all
/// refused, and the document must be an object, as every state file
/// this reader serves is.
fn decode_state_object(path: &Path, bytes: &[u8]) -> Result<Value> {
    let value: Value = chat_subscription_plugin::decode_strict_json(bytes)
        .map_err(|error| invalid(format!("cannot parse {}: {error}", path.display())))?;
    if !value.is_object() {
        return Err(invalid(format!("{} is not a JSON object", path.display())));
    }
    Ok(value)
}

pub(crate) fn read_state_json(path: &Path, maximum: usize) -> Result<Value> {
    decode_state_object(path, &read_private_artifact(path, maximum)?)
}

/// The lock whose shared side history takes: the current runtime's
/// `.state.lock` when one is there, else a standing polling
/// bridge's `.bridge.lock`, else none, because a read creates no
/// lock file (#3085) and no writer can hold a file that does not
/// stand. Presence is by `symlink_metadata`, never `exists()`, so
/// a dangling `.state.lock` symlink is refused instead of silently
/// falling back to the wrong lock. A standing lock of either name
/// is opened without following a link and must be the private
/// regular file of this account its writer made, with its one link
/// still there: locking an unlinked copy would exclude nobody.
/// `O_NONBLOCK` keeps a pipe at that path from blocking the open.
/// Read-only is enough for a shared flock.
fn open_history_lock(state: &Path) -> Result<Option<File>> {
    for name in [".state.lock", ".bridge.lock"] {
        let lock = state.join(name);
        match std::fs::symlink_metadata(&lock) {
            Ok(_) => {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&lock)
                    .map_err(|error| invalid(format!("cannot open chat state lock: {error}")))?;
                let metadata = file
                    .metadata()
                    .map_err(|error| invalid(format!("cannot open chat state lock: {error}")))?;
                // SAFETY: geteuid takes no arguments and cannot fail.
                if !metadata.file_type().is_file()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.nlink() != 1
                    || metadata.permissions().mode() & 0o077 != 0
                {
                    return Err(invalid(format!(
                        "chat state lock is not a private owner-only regular file: {}",
                        lock.display()
                    )));
                }
                return Ok(Some(file));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(invalid(format!(
                    "cannot inspect {}: {error}",
                    lock.display()
                )))
            }
        }
    }
    Ok(None)
}

fn get_text<'a>(item: &'a Ordered, field: &str, label: &str) -> Result<&'a str> {
    item.get(field)
        .and_then(Ordered::as_text)
        .ok_or_else(|| invalid(format!("{label} {field} must be a string")))
}

fn validate_reply_item(
    record: &Value,
    item: &Ordered,
    index: i64,
    space: Option<&str>,
) -> Result<()> {
    let fields = match item {
        Ordered::Object(fields) => fields,
        _ => return Err(invalid("reply item must be an object")),
    };
    let mut unknown: Vec<&str> = fields
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| !ALLOWED_ITEM_FIELDS.contains(name))
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(invalid(format!(
            "reply artifact contains unsupported fields: {}",
            unknown.join(", ")
        )));
    }
    if item.get("reply_key").and_then(Ordered::as_text) != Some(index.to_string().as_str()) {
        return Err(invalid(
            "reply artifact key does not match its sequence path",
        ));
    }
    if get_text(item, "request_id", "reply item")? != reply_identity(record, index)? {
        return Err(invalid(
            "reply artifact request ID does not match its stable sequence identity",
        ));
    }
    let text = get_text(item, "text", "reply item")?;
    if text.trim().is_empty() || text.len() > MAX_REPLY_BYTES as usize {
        return Err(invalid(
            "reply artifact text must contain 1-30000 UTF-8 bytes",
        ));
    }
    let source = get_text(item, "reply_source", "reply item")?;
    if !matches!(source, "file" | "capture" | "legacy") {
        return Err(invalid(
            "reply artifact source must be file, capture, or legacy",
        ));
    }
    let ordinal = item.get("reply_ordinal");
    if let Some(ordinal) = ordinal {
        if !matches!(ordinal, Ordered::Null)
            && !matches!(ordinal.as_int(), Some(value) if (1..=999_999).contains(&value))
        {
            return Err(invalid(
                "reply artifact ordinal must be between 1 and 999999",
            ));
        }
    }
    let shift = item.get("reply_shift_from");
    let shift_valid = match shift {
        None | Some(Ordered::Null) => true,
        Some(_) => {
            shift.and_then(Ordered::as_int) == Some(0)
                && index == 1
                && source == "capture"
                && ordinal.and_then(Ordered::as_int) == Some(1)
        }
    };
    if !shift_valid {
        return Err(invalid(
            "reply shift journal has invalid transaction metadata",
        ));
    }
    let identifier = item.get("reply_id");
    if let Some(identifier) = identifier {
        if !matches!(identifier, Ordered::Null) {
            let identifier = identifier
                .as_text()
                .ok_or_else(|| invalid("reply artifact provider ID must be a string"))?;
            let Some(space) = space else {
                return Err(invalid(
                    "reply artifact provider ID cannot be checked: neither the saved config nor the saved request names a chat space",
                ));
            };
            let prefix = format!("{space}/messages/");
            let valid = identifier.starts_with(&prefix)
                && identifier[prefix.len()..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
                && identifier.len() > prefix.len();
            if !valid {
                return Err(invalid(
                    "reply artifact provider ID belongs outside the configured space",
                ));
            }
        }
    }
    let replied_at = item.get("replied_at");
    if let Some(replied_at) = replied_at {
        if !matches!(replied_at, Ordered::Null) {
            let replied_at = replied_at
                .as_text()
                .ok_or_else(|| invalid("reply artifact completion time must be a string"))?;
            if !valid_timestamp(replied_at) {
                return Err(invalid(
                    "chat timestamps must be RFC3339 with a timezone and at most nine fractional digits",
                ));
            }
        }
    }
    let id_missing = matches!(identifier, None | Some(Ordered::Null));
    let at_missing = matches!(replied_at, None | Some(Ordered::Null));
    if id_missing != at_missing {
        return Err(invalid(
            "reply artifact provider ID and completion time must appear together",
        ));
    }
    Ok(())
}

/// The chat space a `reply_storage` 2 reply artifact's provider ID must
/// belong to: the saved config's `space` when it has one (the older
/// single-space format), else the space the saved request's own message
/// names, else a `spaces/...` entry of the current `channel_ids` config
/// (#2454). `None` when nothing names a space; artifacts without a provider
/// ID then still read, and one with an ID is refused by name.
fn configured_space(config: Option<&Value>, record: &Value) -> Option<String> {
    if let Some(space) = config
        .and_then(|config| config.get("space"))
        .and_then(Value::as_str)
    {
        return Some(space.to_owned());
    }
    if let Some(id) = record
        .get("message")
        .and_then(|message| message.get("id"))
        .and_then(Value::as_str)
    {
        if let Some((head, _)) = id.split_once("/messages/") {
            if head.starts_with("spaces/") && head.len() > "spaces/".len() {
                return Some(head.to_owned());
            }
        }
    }
    config
        .and_then(|config| config.get("channel_ids"))
        .and_then(Value::as_array)
        .and_then(|channels| {
            channels.iter().filter_map(Value::as_str).find(|channel| {
                channel.starts_with("spaces/")
                    && channel.len() > "spaces/".len()
                    && channel["spaces/".len()..]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        })
        .map(str::to_owned)
}

fn history_document(
    stem: &str,
    count: i64,
    sent: i64,
    total_bytes: i64,
    pending_bytes: i64,
    items: Vec<Ordered>,
) -> String {
    let document = Ordered::Object(vec![
        ("request".to_owned(), Ordered::Text(stem.to_owned())),
        ("count".to_owned(), Ordered::Int(count)),
        ("sent".to_owned(), Ordered::Int(sent)),
        ("total_bytes".to_owned(), Ordered::Int(total_bytes)),
        ("pending_bytes".to_owned(), Ordered::Int(pending_bytes)),
        ("items".to_owned(), Ordered::Array(items)),
    ]);
    let mut out = String::new();
    document.dump(0, &mut out);
    out
}

/// Every retained reply of a current-runtime request: flat
/// `replies/<key>-NNNNNN.json` records counted by the request's
/// `reply_count`, checked against the saved config's `channel_ids` through
/// the channel the saved request's own message names (#2454).
fn read_current_reply_history(
    state: &Path,
    config: Option<&Value>,
    record: &Value,
    record_key: &str,
    stem: &str,
) -> Result<String> {
    let channel = record
        .get("message")
        .and_then(|message| message.get("channel_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("saved source message channel_id must be a string"))?;
    match config.and_then(|config| config.get("channel_ids")) {
        Some(channels) => {
            let channels = channels
                .as_array()
                .ok_or_else(|| invalid("saved config channel_ids must be an array of strings"))?;
            if channels.iter().any(|entry| !entry.is_string()) {
                return Err(invalid(
                    "saved config channel_ids must be an array of strings",
                ));
            }
            if !channels.iter().any(|entry| entry.as_str() == Some(channel)) {
                return Err(invalid(
                    "saved request belongs to a different configured channel",
                ));
            }
        }
        None => {
            return Err(invalid(
                "saved config names no channel_ids; cannot check the saved request's channel",
            ))
        }
    }
    let count = summary_count(record, "reply_count")?;
    let mut items = Vec::new();
    let mut sent: i64 = 0;
    let mut total_bytes: i64 = 0;
    let mut pending_bytes: i64 = 0;
    for ordinal in 1..=count {
        let item_path = state
            .join("replies")
            .join(format!("{record_key}-{ordinal:06}.json"));
        let item = read_state_json(&item_path, MAX_REPLY_RECORD_BYTES)?;
        if item.get("request_key").and_then(Value::as_str) != Some(record_key) {
            return Err(invalid(
                "reply artifact request key does not match its request",
            ));
        }
        if item.get("ordinal").and_then(Value::as_i64) != Some(ordinal) {
            return Err(invalid(
                "reply artifact ordinal does not match its sequence path",
            ));
        }
        let text = item
            .get("body")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("reply item text must be a string"))?;
        if text.trim().is_empty() || text.len() > MAX_REPLY_BYTES as usize {
            return Err(invalid(
                "reply artifact text must contain 1-30000 UTF-8 bytes",
            ));
        }
        let phase = item
            .get("phase")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("reply item phase must be a string"))?;
        if !matches!(phase, "pending" | "sending" | "sent" | "failed") {
            return Err(invalid(
                "reply artifact phase must be pending, sending, sent, or failed",
            ));
        }
        // The runtime bounds a reservation by the record cap it reserved
        // under. A present non-negative count over that cap is refused by
        // name, `i64::MAX` included, instead of panicking a debug sum or
        // wrapping a release one; a missing or otherwise invalid one
        // still falls back to the text length, because history is
        // deliberately more lenient than the runtime validator.
        let reserved = match item.get("reserved_bytes").and_then(Value::as_u64) {
            Some(bytes) if bytes > u64::try_from(MAX_REPLY_RECORD_BYTES).unwrap_or(u64::MAX) => {
                return Err(invalid(format!(
                    "reply artifact reserved_bytes exceeds {MAX_REPLY_RECORD_BYTES} bytes"
                )))
            }
            Some(bytes) => i64::try_from(bytes).unwrap_or(i64::MAX),
            None => text.len() as i64,
        };
        total_bytes = total_bytes
            .checked_add(reserved)
            .ok_or_else(|| invalid("saved reply byte total is outside the durable range"))?;
        if phase == "sent" {
            sent += 1;
        } else {
            pending_bytes = pending_bytes
                .checked_add(reserved)
                .ok_or_else(|| invalid("saved reply byte total is outside the durable range"))?;
        }
        let provider = match item.get("provider_message_id") {
            Some(Value::String(id)) => Ordered::Text(id.clone()),
            _ => Ordered::Null,
        };
        let sent_at = match item.get("sent_at_millis") {
            Some(Value::Number(number)) if number.as_i64().is_some() => {
                Ordered::Int(number.as_i64().unwrap_or_default())
            }
            _ => Ordered::Null,
        };
        let captured = match item.get("captured_at_millis") {
            Some(Value::Number(number)) if number.as_i64().is_some() => {
                Ordered::Int(number.as_i64().unwrap_or_default())
            }
            _ => Ordered::Null,
        };
        items.push(Ordered::Object(vec![
            ("reply_key".to_owned(), Ordered::Text(ordinal.to_string())),
            (
                "request_key".to_owned(),
                Ordered::Text(record_key.to_owned()),
            ),
            ("ordinal".to_owned(), Ordered::Int(ordinal)),
            ("text".to_owned(), Ordered::Text(text.to_owned())),
            ("phase".to_owned(), Ordered::Text(phase.to_owned())),
            ("provider_message_id".to_owned(), provider),
            ("captured_at_millis".to_owned(), captured),
            ("sent_at_millis".to_owned(), sent_at),
        ]));
    }
    if let Some(recorded) = record.get("reply_bytes").and_then(Value::as_i64) {
        if recorded >= 0 {
            total_bytes = recorded;
        }
    }
    Ok(history_document(
        stem,
        count,
        sent,
        total_bytes,
        pending_bytes,
        items,
    ))
}

/// Read every retained reply body for one request; returns the JSON document
/// the other edition's `chat history` prints (without the trailing newline).
pub fn read_reply_history(state: &Path, key: &str) -> Result<String> {
    let bridge = read_state_json(&state.join("bridge.json"), MAX_BRIDGE_RECORD_BYTES)?;
    let config = bridge.get("config").cloned();
    let lock_file = open_history_lock(state)?;
    if let Some(lock_file) = &lock_file {
        FileExt::lock_shared(lock_file)
            .map_err(|error| invalid(format!("cannot lock chat bridge lock: {error}")))?;
    }
    let path = request_path(state, key)?;
    let record = read_state_json(&path, MAX_REQUEST_RECORD_BYTES)?;
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_owned();
    let record_key = record
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("request key must be a string"))?
        .to_owned();
    if record.get("reply_storage").and_then(Value::as_i64) == Some(2) {
        let space = configured_space(config.as_ref(), &record);
        let (count, sent, total_bytes, pending_bytes) = reply_summary(&record)?;
        let mut items = Vec::new();
        for index in 0..count {
            let item_path = reply_item_path(state, &record_key, index, index < sent);
            let item_bytes = read_private_artifact(&item_path, MAX_REPLY_ARTIFACT_BYTES)?;
            // Strict decode first, the ordered parser only after it: the
            // hand parser keeps field order for byte-faithful output, but
            // it recurses without a depth bound, takes the first of a
            // duplicate key, and accepts bad numbers and raw control
            // characters. Serde's recursion limit bounds it, and the rest
            // are refused before it runs.
            decode_state_object(&item_path, &item_bytes)?;
            let item_text = String::from_utf8(item_bytes).map_err(|error| {
                invalid(format!("cannot parse {}: {error}", item_path.display()))
            })?;
            let item = Parser::parse(&item_text)?;
            validate_reply_item(&record, &item, index, space.as_deref())?;
            items.push(item);
        }
        return Ok(history_document(
            &stem,
            count,
            sent,
            total_bytes,
            pending_bytes,
            items,
        ));
    }
    if record.get("reply_count").is_some() {
        return read_current_reply_history(state, config.as_ref(), &record, &record_key, &stem);
    }
    Err(invalid(
        "reply history requires chat tick/run migration first",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_uuid5_match_python_vectors() {
        // Other edition: uuid.uuid5(uuid.UUID("12345678-1234-5678-1234-567812345678"), "reply:1")
        // and uuid.uuid5(uuid.NAMESPACE_DNS, "python.org") are published shapes;
        // the namespace vector below is the canonical published example.
        let dns = uuid5("6ba7b810-9dad-11d1-80b4-00c04fd430c8", "python.org").expect("uuid5");
        assert_eq!(dns, "886313e1-3b8a-5372-9b90-0c9aee199e5d");
        let identity = reply_identity(
            &serde_json::json!({"request_id": "12345678-1234-5678-1234-567812345678"}),
            1,
        )
        .expect("identity");
        assert_eq!(identity.len(), 36);
        assert_eq!(&identity[14..15], "5");
    }

    const TEST_REQUEST_ID: &str = "12345678-1234-5678-1234-567812345678";

    /// A state file as the real writers leave it: private, one link.
    /// Any earlier node at the path goes first, so a mutation never
    /// writes through a link or a pipe a test planted.
    fn write_private(path: &Path, contents: impl AsRef<[u8]>) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        let _ = std::fs::remove_file(path);
        std::fs::write(path, contents.as_ref()).expect("write private");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .expect("private mode");
    }

    /// One pending `reply_storage` 2 reply; returns the state, the
    /// request key, and the item path.
    fn storage2_state() -> (PathBuf, String, PathBuf) {
        let state = tempfile_dir().join("state");
        let key = "a".repeat(64);
        write_private(
            &state.join("bridge.json"),
            r#"{"config": {"space": "spaces/test"}}"#,
        );
        write_private(
            &state.join("requests").join(format!("{key}.json")),
            serde_json::json!({
                "key": key,
                "request_id": TEST_REQUEST_ID,
                "reply_storage": 2,
                "reply_item_count": 1,
                "reply_sent_count": 0,
                "reply_total_bytes": 5,
                "reply_pending_bytes": 5
            })
            .to_string(),
        );
        let item_path = reply_item_path(&state, &key, 0, false);
        write_private(
            &item_path,
            serde_json::json!({
                "reply_key": "0",
                "request_id": TEST_REQUEST_ID,
                "reply_source": "capture",
                "text": "hello",
                "reply_ordinal": 1,
                "reply_shift_from": null,
                "reply_id": null,
                "replied_at": null
            })
            .to_string(),
        );
        (state, key, item_path)
    }

    fn current_reply(key: &str, reserved_bytes: Value) -> String {
        serde_json::json!({
            "version": 1,
            "request_key": key,
            "ordinal": 1,
            "body": "fixture reply",
            "send_request_id": "00000000-0000-4000-8000-000000000001",
            "reserved_bytes": reserved_bytes,
            "phase": "sent",
            "provider_message_id": "p-fixture",
            "captured_at_millis": 1000,
            "sent_at_millis": 2000,
            "send_attempts": 1
        })
        .to_string()
    }

    /// One sent current-runtime reply; returns the state, the request
    /// key, and the reply path.
    fn current_state() -> (PathBuf, String, PathBuf) {
        let state = tempfile_dir().join("state");
        let key = "b".repeat(64);
        write_private(
            &state.join("bridge.json"),
            r#"{"version": 1, "config": {"channel_ids": ["Cfixture001", "Cfixture002"]}}"#,
        );
        write_private(&state.join(".state.lock"), "");
        write_private(
            &state.join("requests").join(format!("{key}.json")),
            serde_json::json!({
                "key": key,
                "version": 1,
                "message": {"channel_id": "Cfixture001", "message_id": "m-fixture",
                            "thread_id": "t-fixture", "sender_id": "Ufixture001",
                            "text": "fixture request", "created_at": "2026-01-02T00:00:00Z",
                            "thread_reply": false},
                "reply_count": 1,
                "reply_bytes": 15
            })
            .to_string(),
        );
        let reply_path = state.join("replies").join(format!("{key}-000001.json"));
        write_private(&reply_path, current_reply(&key, serde_json::json!(15)));
        (state, key, reply_path)
    }

    fn make_fifo(path: &Path) {
        let _ = std::fs::remove_file(path);
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    #[test]
    fn history_reads_python_format_state() {
        let (state, key, _item) = storage2_state();
        // A read creates no lock file (#3085), either name.
        for name in [".state.lock", ".bridge.lock"] {
            let _ = std::fs::remove_file(state.join(name));
        }
        let output = read_reply_history(&state, &key[..12]).expect("history");
        for name in [".state.lock", ".bridge.lock"] {
            assert!(!state.join(name).exists(), "{name} was created");
        }
        assert!(output.contains("\"text\": \"hello\""), "{output}");
        assert!(output.contains("\"count\": 1"), "{output}");
        let bad = read_reply_history(&state, "zzzzzzzzzzzz");
        assert!(bad.is_err());
    }

    #[test]
    fn history_reads_current_runtime_layout_state() {
        let (state, key, _reply) = current_state();
        let output = read_reply_history(&state, &key[..12]).expect("history");
        assert!(output.contains("\"text\": \"fixture reply\""), "{output}");
        assert!(output.contains("\"count\": 1"), "{output}");
        assert!(output.contains("\"sent\": 1"), "{output}");
    }

    #[test]
    fn history_refuses_a_request_outside_the_configured_channels_by_name() {
        let directory = tempfile_dir();
        let state = directory.join("state");
        let key = "c".repeat(64);
        write_private(
            &state.join("bridge.json"),
            r#"{"version": 1, "config": {"channel_ids": ["Cfixture001"]}}"#,
        );
        write_private(&state.join(".state.lock"), "");
        write_private(
            &state.join("requests").join(format!("{key}.json")),
            serde_json::json!({
                "key": key,
                "version": 1,
                "message": {"channel_id": "Cother001", "message_id": "m-fixture",
                            "thread_id": "t-fixture", "sender_id": "Ufixture001",
                            "text": "fixture request", "created_at": "2026-01-02T00:00:00Z",
                            "thread_reply": false},
                "reply_count": 0,
                "reply_bytes": 0
            })
            .to_string(),
        );
        let error = read_reply_history(&state, &key[..12]).expect_err("refusal");
        assert!(error.contains("different configured channel"), "{error}");
    }

    #[test]
    fn history_keeps_item_field_order_and_non_ascii_escaping() {
        let (state, key, item) = storage2_state();
        write_private(
            &item,
            format!(
                r#"{{"replied_at": null, "reply_id": null, "text": "café —", "reply_source": "capture", "request_id": "{TEST_REQUEST_ID}", "reply_key": "0"}}"#
            ),
        );
        let output = read_reply_history(&state, &key[..12]).expect("history");
        assert!(
            output.contains("\"text\": \"caf\\u00e9 \\u2014\""),
            "{output}"
        );
        assert!(
            output.find("\"text\"").expect("text") < output.find("\"reply_key\"").expect("key"),
            "{output}"
        );
    }

    #[test]
    fn history_refuses_a_fifo_reply_without_blocking_under_the_lock() {
        let (state, key, item) = storage2_state();
        make_fifo(&item);
        // On a thread, so a regression fails this test instead of
        // hanging the suite in the open.
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader_key = key[..12].to_owned();
        std::thread::spawn(move || {
            let _ = sender.send(read_reply_history(&state, &reader_key));
        });
        let error = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a FIFO reply must not block history")
            .expect_err("refusal");
        assert!(
            error.contains("not a private owner-only regular file"),
            "{error}"
        );
    }

    #[test]
    fn history_refuses_public_hard_linked_and_symlinked_artifacts() {
        let (state, key, item) = storage2_state();
        std::fs::set_permissions(&item, std::fs::Permissions::from_mode(0o644))
            .expect("public mode");
        let error = read_reply_history(&state, &key[..12]).expect_err("public");
        assert!(
            error.contains("not a private owner-only regular file"),
            "{error}"
        );
        std::fs::set_permissions(&item, std::fs::Permissions::from_mode(0o600))
            .expect("private mode");
        let linked = state.join("linked.json");
        std::fs::hard_link(&item, &linked).expect("hard link");
        let error = read_reply_history(&state, &key[..12]).expect_err("hard linked");
        assert!(
            error.contains("not a private owner-only regular file"),
            "{error}"
        );
        std::fs::remove_file(&linked).expect("unlink");
        std::fs::remove_file(&item).expect("remove item");
        std::os::unix::fs::symlink(state.join("bridge.json"), &item).expect("symlink");
        let error = read_reply_history(&state, &key[..12]).expect_err("symlink");
        assert!(error.contains("cannot read"), "{error}");
    }

    #[test]
    fn history_refuses_every_state_file_past_the_writers_cap() {
        let (state, key, _item) = storage2_state();
        write_private(
            &state.join("bridge.json"),
            vec![b'x'; MAX_BRIDGE_RECORD_BYTES + 1],
        );
        let error = read_reply_history(&state, &key[..12]).expect_err("bridge");
        assert!(error.contains("exceeds 1048576 bytes"), "{error}");

        let (state, key, _item) = storage2_state();
        write_private(
            &state.join("requests").join(format!("{key}.json")),
            vec![b'x'; MAX_REQUEST_RECORD_BYTES + 1],
        );
        let error = read_reply_history(&state, &key[..12]).expect_err("request");
        assert!(error.contains("exceeds 524288 bytes"), "{error}");

        let (state, key, item) = storage2_state();
        write_private(&item, vec![b'x'; MAX_REPLY_ARTIFACT_BYTES + 1]);
        let error = read_reply_history(&state, &key[..12]).expect_err("storage 2 item");
        assert!(error.contains("exceeds 262144 bytes"), "{error}");

        let (state, key, reply) = current_state();
        write_private(&reply, vec![b'x'; MAX_REPLY_RECORD_BYTES + 1]);
        let error = read_reply_history(&state, &key[..12]).expect_err("current reply");
        assert!(error.contains("exceeds 65536 bytes"), "{error}");
    }

    #[test]
    fn history_refuses_duplicates_depth_constants_and_a_non_object_bridge() {
        let (state, key, _item) = storage2_state();
        write_private(&state.join("bridge.json"), "[]");
        let error = read_reply_history(&state, &key[..12]).expect_err("non-object");
        assert!(error.contains("is not a JSON object"), "{error}");

        let (state, key, _item) = storage2_state();
        write_private(
            &state.join("requests").join(format!("{key}.json")),
            format!(r#"{{"key": "{key}", "key": "{key}"}}"#),
        );
        let error = read_reply_history(&state, &key[..12]).expect_err("request duplicate");
        assert!(error.contains("duplicate JSON object key"), "{error}");

        let (state, key, item) = storage2_state();
        for (contents, wanted) in [
            (
                r#"{"reply_key": "0", "reply_key": "0"}"#.to_owned(),
                "duplicate JSON object key",
            ),
            (
                format!(r#"{{"x": {}1{}}}"#, "[".repeat(200), "]".repeat(200)),
                "recursion limit",
            ),
            (r#"{"x": NaN}"#.to_owned(), "cannot parse"),
            (r#"{"x": 1..2}"#.to_owned(), "cannot parse"),
            ("{\"x\": \"a\u{1}b\"}".to_owned(), "cannot parse"),
        ] {
            write_private(&item, contents);
            let error = read_reply_history(&state, &key[..12]).expect_err("strict item");
            assert!(error.contains(wanted), "{error}");
        }
    }

    #[test]
    fn history_never_falls_back_from_a_planted_state_lock() {
        let (state, key, _item) = storage2_state();
        std::os::unix::fs::symlink(state.join("absent"), state.join(".state.lock"))
            .expect("dangling symlink");
        let error = read_reply_history(&state, &key[..12]).expect_err("dangling");
        assert!(error.contains("cannot open chat state lock"), "{error}");
        assert!(
            std::fs::symlink_metadata(state.join(".bridge.lock")).is_err(),
            "the wrong lock must not be created"
        );
        make_fifo(&state.join(".state.lock"));
        let error = read_reply_history(&state, &key[..12]).expect_err("fifo lock");
        assert!(
            error.contains("not a private owner-only regular file"),
            "{error}"
        );
        assert!(
            std::fs::symlink_metadata(state.join(".bridge.lock")).is_err(),
            "the wrong lock must not be created"
        );
    }

    #[test]
    fn history_refuses_a_reservation_past_the_record_cap_by_name() {
        let (state, key, reply) = current_state();
        for reserved in [
            serde_json::json!(MAX_REPLY_RECORD_BYTES + 1),
            serde_json::json!(i64::MAX),
            serde_json::json!(u64::MAX),
        ] {
            write_private(&reply, current_reply(&key, reserved));
            let error = read_reply_history(&state, &key[..12]).expect_err("reserved");
            assert!(
                error.contains("reserved_bytes exceeds 65536 bytes"),
                "{error}"
            );
        }
        // An invalid count keeps the lenient text-length fallback.
        write_private(&reply, current_reply(&key, serde_json::json!(-1)));
        assert!(read_reply_history(&state, &key[..12]).is_ok());
    }

    #[test]
    fn timestamps_are_real_calendar_dates_inside_a_day_of_offset() {
        // Probed against the other edition's `_timestamp`: offset
        // minutes fold, so `+00:60` and `+22:99` pass and `+23:60`,
        // a whole day, does not.
        for value in [
            "2024-02-29T03:04:05Z",
            "2000-02-29T03:04:05Z",
            "2026-01-02T03:04:05+23:59",
            "2026-01-02T03:04:05+00:60",
            "2026-01-02T03:04:05+00:99",
            "2026-01-02T03:04:05+22:99",
            "2026-01-02T03:04:05-23:59",
            "2026-01-02T03:04:05.123456789Z",
            "0001-01-01T00:00:00Z",
            "9999-12-31T23:59:59Z",
        ] {
            assert!(valid_timestamp(value), "{value}");
        }
        for value in [
            "2026-02-31T03:04:05Z",
            "2026-02-29T03:04:05Z",
            "1900-02-29T03:04:05Z",
            "2026-04-31T03:04:05Z",
            "2026-01-02T03:04:60Z",
            "0000-01-01T00:00:00Z",
            "2026-01-02T03:04:05+24:00",
            "2026-01-02T03:04:05+23:60",
            "2026-01-02T03:04:05-24:00",
            "2026-01-02T03:04:05+99:99",
            "2026-01-02T03:04:05.1234567890Z",
            "2026-01-00T03:04:05Z",
            "2026-13-01T03:04:05Z",
            "2026-01-02T03:60:00Z",
        ] {
            assert!(!valid_timestamp(value), "{value}");
        }
    }

    fn tempfile_dir() -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "agentctl-chat-history-test-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("tempdir");
        directory
    }
}
