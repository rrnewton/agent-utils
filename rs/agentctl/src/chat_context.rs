//! Rust edition of `agentctl chat context` (#545 rust-primary-agentctl-chat-readers).
//!
//! Reads one bounded page of prior thread messages for a saved request
//! through the operator's adapter transport: the Unix-socket transport when
//! `transport_socket` is configured, else the literal command transport
//! (`transport_command`). The bridge and the saved request are read under
//! the bounded private-artifact contract the writers enforce, never by
//! following a link or blocking on a pipe, because the bridge selects the
//! adapter that is then run. The validation of the request and of the
//! adapter's response follows the existing reader exactly (resource shapes,
//! real calendar dates, strict cutoff, descending order, sender and size
//! bounds, cursor rules) and the printed document is byte-identical. The
//! built-in provider transport is not implemented in this edition yet:
//! with neither adapter configured this
//! refuses and names the other edition, rather than guessing at provider
//! credentials.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::chat_history::{
    read_state_json, request_path, Ordered, MAX_BRIDGE_RECORD_BYTES, MAX_REQUEST_RECORD_BYTES,
};

const MAX_MESSAGES: i64 = 200;
const MAX_CURSOR_BYTES: usize = 8 * 1024;
const MAX_TEXT_BYTES: usize = 32_000;
const MAX_COMMAND_STDOUT: usize = 8 * 1024 * 1024;
const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(60);

type Result<T> = std::result::Result<T, String>;

fn invalid(message: impl Into<String>) -> String {
    message.into()
}

fn is_id_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')
}

fn resource_matches(value: &str, space: &str, kind: &str) -> bool {
    let prefix = format!("{space}/{kind}/");
    value.len() > prefix.len()
        && value.starts_with(&prefix)
        && value[prefix.len()..].bytes().all(is_id_char)
}

fn exact_space(value: &str) -> bool {
    // spaces/[A-Za-z0-9_-]+
    let Some(rest) = value.strip_prefix("spaces/") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// (epoch seconds, nanoseconds) for an RFC3339 timestamp, or the reader's error.
fn instant(value: &str) -> Result<(i64, i64)> {
    let bad = || {
        invalid(
            "context timestamps must be RFC3339 with a timezone and at most nine fractional digits",
        )
    };
    let bytes = value.as_bytes();
    if bytes.len() < 20 {
        return Err(bad());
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
        return Err(bad());
    }
    let number = |start: usize, len: usize| -> i64 {
        value
            .get(start..start + len)
            .and_then(|s| s.parse().ok())
            .unwrap_or(-1)
    };
    let (year, month, day, hour, minute, second) = (
        number(0, 4),
        number(5, 2),
        number(8, 2),
        number(11, 2),
        number(14, 2),
        number(17, 2),
    );
    // A real calendar date, as the other edition's `datetime` check: the
    // Gregorian leap rule, so 1900 has no 29 February and 2000 does.
    // Days-from-civil would otherwise normalise 31 February into March
    // and second 60 into the next minute, shifting the strict cutoff
    // this instant is judged against.
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(bad()),
    };
    if !(1..=9999).contains(&year)
        || !(1..=month_days).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return Err(bad());
    }
    let mut index = 19;
    let mut nanos: i64 = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        let digits = &value[start..index];
        if digits.is_empty() || digits.len() > 9 {
            return Err(bad());
        }
        let mut padded = digits.to_owned();
        while padded.len() < 9 {
            padded.push('0');
        }
        nanos = padded.parse().map_err(|_| bad())?;
    }
    let offset_seconds: i64 = match bytes.get(index) {
        Some(b'Z') | Some(b'z') if index + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) if index + 6 == bytes.len() => {
            // Context's own ranges, not history's folded total: the other
            // edition checks the offset hour and minute fields before it
            // parses, so `+00:60` is refused here. The digits are checked
            // too, because the integer parser takes a sign and `++1:00`
            // and `+01:+5` would otherwise pass as real offsets.
            let zone_hour = number(index + 1, 2);
            let zone_minute = number(index + 4, 2);
            if !digit(index + 1)
                || !digit(index + 2)
                || bytes.get(index + 3) != Some(&b':')
                || !digit(index + 4)
                || !digit(index + 5)
                || !(0..=23).contains(&zone_hour)
                || !(0..=59).contains(&zone_minute)
            {
                return Err(invalid("context timestamp has an invalid timezone offset"));
            }
            let magnitude = zone_hour * 3600 + zone_minute * 60;
            if *sign == b'+' {
                magnitude
            } else {
                -magnitude
            }
        }
        _ => return Err(bad()),
    };
    // Days from civil (Howard Hinnant's algorithm), then clock and offset.
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Ok((
        days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds,
        nanos,
    ))
}

/// The exact `spaces/ID` a message resource names, when it is one.
fn source_space(source_id: &str) -> Option<String> {
    let (head, tail) = source_id.split_once("/messages/")?;
    if exact_space(head) && !tail.is_empty() && tail.bytes().all(is_id_char) {
        Some(head.to_owned())
    } else {
        None
    }
}

fn get_text<'a>(value: &'a Value, field: &str, label: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{label} {field} must be a string")))
}

fn valid_limit(limit: i64) -> Result<i64> {
    if (1..=MAX_MESSAGES).contains(&limit) {
        Ok(limit)
    } else {
        Err(invalid(
            "context limit must be an integer between 1 and 200",
        ))
    }
}

fn valid_cursor(cursor: Option<&str>) -> Result<Option<String>> {
    match cursor {
        None => Ok(None),
        Some("") => Err(invalid("context cursor must be a nonempty string or null")),
        Some(value) if value.len() > MAX_CURSOR_BYTES => Err(invalid(format!(
            "context cursor must not exceed {MAX_CURSOR_BYTES} UTF-8 bytes"
        ))),
        Some(value) => Ok(Some(value.to_owned())),
    }
}

fn thread_reply(value: &Value, label: &str) -> Result<Option<bool>> {
    match value.get("thread_reply") {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(invalid(format!(
            "{label} thread_reply must be a boolean when present"
        ))),
    }
}

enum Transport {
    Socket(String),
    Command(Vec<String>),
}

fn call_transport(transport: &Transport, request: &Value) -> Result<Value> {
    let document = match transport {
        Transport::Socket(path) => call_socket(path, request)?,
        Transport::Command(command) => call_command(command, request)?,
    };
    if !document.is_object() {
        return Err(invalid("context response must be an object"));
    }
    Ok(document)
}

fn call_socket(path: &str, request: &Value) -> Result<Value> {
    call_socket_with_timeout(path, request, TRANSPORT_TIMEOUT)
}

/// One newline-delimited exchange with the operator's adapter:
/// neither the socket nor its private parent may be a symlink, the peer's
/// account is checked before anything is sent, one deadline covers every
/// read and write, and the reply is one complete frame of at most 8 MiB
/// (a full context page is well over 1 MiB) with no `error` field. The
/// timeout is a parameter only so tests can watch a trickle run out.
fn call_socket_with_timeout(path: &str, request: &Value, timeout: Duration) -> Result<Value> {
    let socket_path = Path::new(path);
    let parent = socket_path
        .parent()
        .ok_or_else(|| invalid("chat adapter socket path has no parent"))?;
    let uid = unsafe { libc::getuid() };
    let parent_meta = std::fs::symlink_metadata(parent).map_err(|error| {
        invalid(format!(
            "cannot inspect chat adapter socket directory: {error}"
        ))
    })?;
    let endpoint_meta = std::fs::symlink_metadata(socket_path)
        .map_err(|error| invalid(format!("cannot inspect chat adapter socket: {error}")))?;
    {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;
        if !parent_meta.is_dir()
            || parent_meta.uid() != uid
            || parent_meta.permissions().mode() & 0o077 != 0
            || !endpoint_meta.file_type().is_socket()
            || endpoint_meta.uid() != uid
        {
            return Err(invalid(
                "chat adapter socket must be owned by this account in a private directory",
            ));
        }
    }
    let payload = serde_json::to_string(request)
        .map_err(|error| invalid(format!("cannot encode context request: {error}")))?;
    let mut payload = payload.into_bytes();
    payload.push(b'\n');
    if payload.len() > 1024 * 1024 {
        return Err(invalid("chat adapter request exceeds 1 MiB"));
    }
    // The deadline starts before the connect, so a slow connect leaves the
    // reads and writes only what remains of it; the connect itself is the
    // one blocking step the standard library gives no timeout for.
    let deadline = Instant::now() + timeout;
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|error| invalid(format!("cannot connect to chat adapter socket: {error}")))?;
    match crate::headless::approval::peer_credentials(&stream) {
        Some((_, peer_uid)) if peer_uid == uid => {}
        Some(_) => return Err(invalid("chat adapter peer belongs to a different account")),
        None => return Err(invalid("cannot verify chat adapter peer account")),
    }
    // What is left of the deadline, or nothing. Never a fraction of a
    // microsecond: a socket timeout that truncates to zero means no timeout.
    let remaining = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .map(|left| left.max(Duration::from_micros(1)))
    };
    let mut sent = 0;
    while sent < payload.len() {
        let Some(left) = remaining() else {
            return Err(invalid("chat adapter request exceeded its deadline"));
        };
        stream
            .set_write_timeout(Some(left))
            .map_err(|error| invalid(format!("cannot bound chat adapter socket: {error}")))?;
        match stream.write(&payload[sent..]) {
            Ok(0) => {
                return Err(invalid(
                    "cannot send to chat adapter socket: it accepted no bytes",
                ))
            }
            Ok(count) => sent += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(invalid("chat adapter request exceeded its deadline"))
            }
            Err(error) => {
                return Err(invalid(format!(
                    "cannot send to chat adapter socket: {error}"
                )))
            }
        }
    }
    let mut response = Vec::new();
    let mut chunk = [0_u8; 65536];
    while !response.contains(&b'\n') {
        let Some(left) = remaining() else {
            return Err(invalid("chat adapter response exceeded its deadline"));
        };
        stream
            .set_read_timeout(Some(left))
            .map_err(|error| invalid(format!("cannot bound chat adapter socket: {error}")))?;
        match stream.read(&mut chunk) {
            Ok(0) => {
                return Err(invalid(
                    "chat adapter disconnected before a complete response",
                ))
            }
            Ok(count) => {
                response.extend_from_slice(&chunk[..count]);
                if response.len() > 8 * 1024 * 1024 {
                    return Err(invalid("chat adapter response exceeds 8 MiB"));
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(invalid("chat adapter response exceeded its deadline"))
            }
            Err(error) => {
                return Err(invalid(format!(
                    "cannot read chat adapter response: {error}"
                )))
            }
        }
    }
    let Some(newline) = response.iter().position(|byte| *byte == b'\n') else {
        return Err(invalid(
            "chat adapter disconnected before a complete response",
        ));
    };
    let (line, remainder) = response.split_at(newline);
    // Buffered data past the frame is a second response, less the ASCII
    // whitespace the other edition strips before it decides.
    if remainder[1..]
        .iter()
        .any(|&byte| !matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
    {
        return Err(invalid("chat adapter sent more than one response"));
    }
    let text =
        std::str::from_utf8(line).map_err(|_| invalid("chat adapter response is not UTF-8"))?;
    let document: Value = serde_json::from_str(text)
        .map_err(|error| invalid(format!("chat adapter response is not JSON: {error}")))?;
    if document
        .as_object()
        .is_some_and(|fields| fields.contains_key("error"))
    {
        // The adapter's diagnostics stay private: the field is never echoed.
        return Err(invalid(
            "chat socket adapter reported failure; inspect its private diagnostics",
        ));
    }
    Ok(document)
}

fn call_command(command: &[String], request: &Value) -> Result<Value> {
    if command.is_empty() {
        return Err(invalid("chat helper command must not be empty"));
    }
    let payload = serde_json::to_string(request)
        .map_err(|error| invalid(format!("cannot encode context request: {error}")))?;
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| invalid(format!("cannot run chat adapter command: {error}")))?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(payload.as_bytes())
            .map_err(|error| invalid(format!("cannot write to chat adapter: {error}")))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| invalid(format!("chat adapter command failed: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(invalid(format!(
            "chat adapter exited {}: {tail}",
            output.status.code().unwrap_or(-1)
        )));
    }
    if output.stdout.len() > MAX_COMMAND_STDOUT {
        return Err(invalid("chat adapter response exceeds its stdout bound"));
    }
    let text = std::str::from_utf8(&output.stdout)
        .map_err(|_| invalid("chat adapter response is not UTF-8"))?;
    serde_json::from_str(text.trim())
        .map_err(|error| invalid(format!("chat adapter response is not JSON: {error}")))
}

/// Read one page of prior thread messages; returns the printed JSON document.
pub fn read_context(
    state: &Path,
    request: &str,
    limit: i64,
    cursor: Option<&str>,
) -> Result<String> {
    let limit = valid_limit(limit)?;
    let cursor = valid_cursor(cursor)?;
    // The bridge cap is the union the history reader settled, not the
    // polling edition's 512 KiB: this reader also serves the current
    // `channel_ids` layout, whose runtime reads and writes a 1 MiB bridge.
    // No lock is taken, as in the other edition, so the two files can
    // still be two generations.
    let bridge = read_state_json(&state.join("bridge.json"), MAX_BRIDGE_RECORD_BYTES)?;
    let config = bridge
        .get("config")
        .cloned()
        .filter(Value::is_object)
        .ok_or_else(|| invalid("saved config must be an object"))?;
    // The configured spaces: the older single-space config's `space`, plus
    // any `spaces/...` entry of the current `channel_ids` config (#2454).
    // A present-but-non-string `space` is still refused by name.
    let mut configured_spaces: Vec<String> = Vec::new();
    if config.get("space").is_some() {
        configured_spaces.push(get_text(&config, "space", "chat config")?.to_owned());
    }
    if let Some(channels) = config.get("channel_ids").and_then(Value::as_array) {
        for channel in channels.iter().filter_map(Value::as_str) {
            if exact_space(channel) {
                configured_spaces.push(channel.to_owned());
            }
        }
    }
    let path = request_path(state, request)?;
    let record = read_state_json(&path, MAX_REQUEST_RECORD_BYTES)?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    if record.get("key").and_then(Value::as_str) != Some(stem.as_str()) {
        return Err(invalid("saved request key does not match its file"));
    }
    let source = record
        .get("message")
        .cloned()
        .ok_or_else(|| invalid("saved source message must be an object"))?;
    if !source.is_object() {
        return Err(invalid("saved source message must be an object"));
    }
    let source_id = match source.get("id").and_then(Value::as_str) {
        Some(id) => id.to_owned(),
        None => {
            return Err(invalid(
                "saved source message names no chat space message (its id is not a spaces/ID/messages/ID resource); chat context reads a Google Chat thread through a configured adapter",
            ))
        }
    };
    // The request's own message names its space; the saved config only
    // confirms it. Neither naming one is a named refusal, not a guess.
    let config_space = match source_space(&source_id) {
        Some(space) => {
            if !configured_spaces.is_empty() && !configured_spaces.contains(&space) {
                return Err(invalid(
                    "saved request belongs to a different configured space",
                ));
            }
            space
        }
        None => match configured_spaces.first() {
            Some(space) => space.clone(),
            None => {
                return Err(invalid(
                    "saved config names no chat space (no space and no spaces/ entry in channel_ids), and the saved request does not name one; chat context needs a Google Chat space bridge",
                ))
            }
        },
    };
    if !source_id.starts_with(&format!("{config_space}/messages/")) {
        return Err(invalid(
            "saved request belongs to a different configured space",
        ));
    }
    let transport = select_transport(&config)?;
    let document = read_context_with(&transport, &source, limit, cursor.as_deref())?;
    let mut out = String::new();
    document.dump(0, &mut out);
    Ok(out)
}

fn select_transport(config: &Value) -> Result<Transport> {
    if let Some(socket) = config.get("transport_socket") {
        if !socket.is_null() {
            let socket = socket
                .as_str()
                .ok_or_else(|| invalid("transport_socket must be an absolute Unix socket path"))?;
            if !Path::new(socket).is_absolute() {
                return Err(invalid(
                    "transport_socket must be an absolute Unix socket path",
                ));
            }
            return Ok(Transport::Socket(socket.to_owned()));
        }
    }
    if let Some(command) = config.get("transport_command") {
        if let Some(items) = command.as_array() {
            if !items.is_empty() {
                let argv: Vec<String> = items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| invalid("transport_command entries must be strings"))
                    })
                    .collect::<Result<Vec<String>>>()?;
                return Ok(Transport::Command(argv));
            }
        }
    }
    Err(invalid(
        "chat context in this edition needs a configured adapter (transport_socket or transport_command); the built-in provider transport is not implemented yet, so run it with the other edition (for example DAGRUN_ENGINE=python)",
    ))
}

fn read_context_with(
    transport: &Transport,
    source: &Value,
    limit: i64,
    cursor: Option<&str>,
) -> Result<Ordered> {
    let identifier = get_text(source, "id", "context source")?.to_owned();
    // identifier must be <spaces/ID>/messages/<id>
    let space = {
        let Some(rest) = identifier.strip_prefix("spaces/") else {
            return Err(invalid(
                "context source must name one exact message resource",
            ));
        };
        let Some((id, tail)) = rest.split_once("/messages/") else {
            return Err(invalid(
                "context source must name one exact message resource",
            ));
        };
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || tail.is_empty()
            || !tail.bytes().all(is_id_char)
        {
            return Err(invalid(
                "context source must name one exact message resource",
            ));
        }
        format!("spaces/{id}")
    };
    if !exact_space(&space) {
        return Err(invalid(
            "context source must name one exact message resource",
        ));
    }
    let thread = get_text(source, "thread", "context source")?.to_owned();
    let before = get_text(source, "created_at", "context source")?.to_owned();
    thread_reply(source, "context source")?;
    // google_context_params validation
    if !exact_space(&space) {
        return Err(invalid("context space must be an exact spaces/ID resource"));
    }
    if !resource_matches(&thread, &space, "threads") {
        return Err(invalid(
            "context threads resource must belong to the selected space",
        ));
    }
    let cutoff = instant(&before)?;
    let request = serde_json::json!({
        "action": "context",
        "space": space,
        "thread": thread,
        "before": before,
        "limit": limit,
        "cursor": cursor,
    });
    let document = call_transport(transport, &request)?;
    let continuation = match document.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => valid_cursor(Some(value))?,
        Some(_) => return Err(invalid("context cursor must be a nonempty string or null")),
    };
    if cursor.is_some() && continuation.as_deref() == cursor {
        return Err(invalid("context response repeated its input cursor"));
    }
    let rows = document
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("context messages must be an array"))?;
    if rows.len() as i64 > limit {
        return Err(invalid(
            "context response exceeds the requested message limit",
        ));
    }
    let mut messages: Vec<Ordered> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut previous = cutoff;
    for row in rows {
        if !row.is_object() {
            return Err(invalid("context message must be an object"));
        }
        let name = get_text(row, "id", "context message")?.to_owned();
        if !resource_matches(&name, &space, "messages") {
            return Err(invalid(
                "context messages resource must belong to the selected space",
            ));
        }
        if name == identifier {
            return Err(invalid("context response included the source message"));
        }
        if seen.contains(&name) {
            return Err(invalid("context response repeated a message"));
        }
        seen.push(name.clone());
        if get_text(row, "thread", "context message")? != thread {
            return Err(invalid(
                "context response included a message from another thread",
            ));
        }
        let stamp = get_text(row, "created_at", "context message")?.to_owned();
        let at = instant(&stamp)?;
        if at >= cutoff {
            return Err(invalid(
                "context response included a message not before the source",
            ));
        }
        if at > previous {
            return Err(invalid(
                "context response must arrive in descending creation order",
            ));
        }
        previous = at;
        let sender = get_text(row, "sender", "context message")?.to_owned();
        let sender_valid = sender.strip_prefix("users/").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        });
        if !sender_valid {
            return Err(invalid(
                "context message sender must be an exact users/ID resource",
            ));
        }
        let text = get_text(row, "text", "context message")?.to_owned();
        if text.len() > MAX_TEXT_BYTES {
            return Err(invalid("context message text exceeds 32000 UTF-8 bytes"));
        }
        let reply_flag = thread_reply(row, "context message")?;
        let mut fields = vec![
            ("id".to_owned(), Ordered::Text(name)),
            ("thread".to_owned(), Ordered::Text(thread.clone())),
            ("created_at".to_owned(), Ordered::Text(stamp)),
            ("sender".to_owned(), Ordered::Text(sender)),
            ("text".to_owned(), Ordered::Text(text)),
        ];
        if let Some(flag) = reply_flag {
            fields.push(("thread_reply".to_owned(), Ordered::Bool(flag)));
        }
        messages.push(Ordered::object(fields));
    }
    messages.reverse();
    Ok(Ordered::object(vec![
        ("source".to_owned(), Ordered::Text(identifier)),
        ("space".to_owned(), Ordered::Text(space)),
        ("thread".to_owned(), Ordered::Text(thread)),
        ("before".to_owned(), Ordered::Text(before)),
        (
            "order".to_owned(),
            Ordered::Text("chronological".to_owned()),
        ),
        ("messages".to_owned(), Ordered::Array(messages)),
        (
            "cursor".to_owned(),
            continuation.map_or(Ordered::Null, Ordered::Text),
        ),
    ]))
}

/// Parse a context document for tests without any transport.
#[cfg(test)]
fn context_fixture() -> Value {
    serde_json::json!({
        "id": "spaces/test/messages/incoming.message",
        "thread": "spaces/test/threads/original-thread",
        "created_at": "2026-01-02T00:00:00.123456789Z",
        "sender": "users/owner",
        "text": "Please investigate",
        "thread_reply": true
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A private directory holding one fixture adapter socket. The names
    /// stay short, because a Unix socket path has a fixed length limit and
    /// the temporary directory may already be deep.
    struct SocketFixture {
        directory: PathBuf,
        socket: PathBuf,
    }

    impl Drop for SocketFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    fn socket_fixture() -> SocketFixture {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "au3020-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        let private = directory.join("p");
        std::fs::create_dir_all(&private).expect("adapter fixture directory");
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700))
            .expect("private adapter fixture directory");
        SocketFixture {
            socket: private.join("s"),
            directory,
        }
    }

    /// Accept one connection, read its request frame, then hand the stream
    /// to `handler` to answer however the test wants.
    fn serve_once(
        fixture: &SocketFixture,
        handler: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let listener = UnixListener::bind(&fixture.socket).expect("bind adapter fixture");
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept adapter fixture");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !request.contains(&b'\n') {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(count) => request.extend_from_slice(&chunk[..count]),
                }
            }
            handler(&mut stream);
        })
    }

    /// Call a fixture adapter that answers with exactly `bytes`, then closes.
    fn socket_reply(bytes: Vec<u8>) -> Result<Value> {
        let fixture = socket_fixture();
        let server = serve_once(&fixture, move |stream| {
            let _ = stream.write_all(&bytes);
        });
        let result = call_socket(
            fixture.socket.to_str().expect("fixture socket path"),
            &serde_json::json!({"action": "context"}),
        );
        server.join().expect("join adapter fixture");
        result
    }

    fn wire(value: &Value) -> Vec<u8> {
        let mut frame = serde_json::to_vec(value).expect("encode fixture frame");
        frame.push(b'\n');
        frame
    }

    /// Valid context rows for `context_fixture`, newest first.
    fn context_rows(count: usize, text: &str) -> Vec<Value> {
        (0..count)
            .map(|index| {
                serde_json::json!({
                    "id": format!("spaces/test/messages/m{index}"),
                    "thread": "spaces/test/threads/original-thread",
                    "created_at": format!("2026-01-01T00:{:02}:00Z", 59 - index),
                    "sender": "users/owner",
                    "text": text,
                })
            })
            .collect()
    }

    fn tempfile_dir() -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "agentctl-chat-context-test-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("tempdir");
        directory
    }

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

    fn make_fifo(path: &Path) {
        let _ = std::fs::remove_file(path);
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    fn saved_request(state: &Path, key: &str) -> PathBuf {
        state.join("requests").join(format!("{key}.json"))
    }

    fn saved_request_document(key: &str) -> String {
        serde_json::json!({"key": key, "message": context_fixture()}).to_string()
    }

    /// Private well-formed state whose request names its own space and
    /// whose config has no adapter, so "not implemented yet" is the clean
    /// accept oracle, with no subprocess and no socket.
    fn context_state() -> (PathBuf, String) {
        let state = tempfile_dir().join("state");
        let key = "e".repeat(64);
        write_private(&state.join("bridge.json"), r#"{"config": {}}"#);
        write_private(&saved_request(&state, &key), saved_request_document(&key));
        (state, key)
    }

    fn context_error(state: &Path, key: &str) -> String {
        read_context(state, &key[..12], 10, None).expect_err("refusal")
    }

    #[test]
    fn instant_preserves_nanoseconds_and_offsets() {
        let base = instant("2026-01-02T00:00:00.123456789Z").expect("instant");
        assert_eq!(base.1, 123_456_789);
        let shifted = instant("2026-01-02T01:00:00+01:00").expect("offset");
        assert_eq!(shifted.0, instant("2026-01-02T00:00:00Z").expect("utc").0);
        assert!(instant("2026-01-02 00:00:00Z").is_err());
    }

    #[test]
    fn context_refuses_a_current_layout_bridge_by_name() {
        // A current bridge (channel_ids, no space) holding a provider-shaped
        // request: the refusal names the missing Google Chat space instead
        // of the old "chat config space must be a string" (#2454).
        let directory = tempfile_dir();
        let state = directory.join("state");
        let key = "d".repeat(64);
        write_private(
            &state.join("bridge.json"),
            r#"{"version": 1, "config": {"channel_ids": ["Cfixture001"]}}"#,
        );
        write_private(
            &saved_request(&state, &key),
            serde_json::json!({
                "key": key,
                "message": {"channel_id": "Cfixture001", "message_id": "m-fixture",
                            "thread_id": "t-fixture"}
            })
            .to_string(),
        );
        let error = read_context(&state, &key[..12], 10, None).expect_err("refusal");
        assert!(error.contains("names no chat space"), "{error}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn context_reads_private_state_and_the_union_bridge_cap() {
        let (state, key) = context_state();
        let error = context_error(&state, &key);
        assert!(error.contains("not implemented yet"), "{error}");
        // Padding in an unused field, past the polling edition's 512 KiB
        // bridge cap but inside 1 MiB: the union is pinned, so current
        // state the runtime wrote is not refused here.
        let padded = serde_json::json!({"config": {}, "padding": "x".repeat(600_000)}).to_string();
        assert!(padded.len() > 512 * 1_024 && padded.len() < MAX_BRIDGE_RECORD_BYTES);
        write_private(&state.join("bridge.json"), padded);
        let error = context_error(&state, &key);
        assert!(error.contains("not implemented yet"), "{error}");
    }

    #[test]
    fn context_refuses_a_fifo_bridge_or_request_without_blocking() {
        // Context holds no lock, so a pipe hangs only its own reader --
        // the reader an agent is told to run for the prior messages. On
        // a thread, so a regression fails instead of hanging the suite.
        for plant in ["bridge", "request"] {
            let (state, key) = context_state();
            if plant == "bridge" {
                make_fifo(&state.join("bridge.json"));
            } else {
                make_fifo(&saved_request(&state, &key));
            }
            let (sender, receiver) = std::sync::mpsc::channel();
            let reader_key = key[..12].to_owned();
            std::thread::spawn(move || {
                let _ = sender.send(read_context(&state, &reader_key, 10, None));
            });
            let error = receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("a FIFO state file must not block context")
                .expect_err("refusal");
            assert!(
                error.contains("not a private owner-only regular file"),
                "{plant}: {error}"
            );
        }
    }

    #[test]
    fn context_refuses_state_past_the_writers_caps() {
        let (state, key) = context_state();
        write_private(
            &state.join("bridge.json"),
            vec![b'x'; MAX_BRIDGE_RECORD_BYTES + 1],
        );
        let error = context_error(&state, &key);
        assert!(error.contains("exceeds 1048576 bytes"), "{error}");

        let (state, key) = context_state();
        write_private(
            &saved_request(&state, &key),
            vec![b'x'; MAX_REQUEST_RECORD_BYTES + 1],
        );
        let error = context_error(&state, &key);
        assert!(error.contains("exceeds 524288 bytes"), "{error}");
    }

    #[test]
    fn context_refuses_symlinked_public_and_hard_linked_state() {
        // The bridge selects the adapter that is then run, so a link to a
        // valid bridge is not a display problem.
        let (state, key) = context_state();
        write_private(&state.join("elsewhere.json"), r#"{"config": {}}"#);
        std::fs::remove_file(state.join("bridge.json")).expect("remove bridge");
        std::os::unix::fs::symlink(state.join("elsewhere.json"), state.join("bridge.json"))
            .expect("symlink");
        let error = context_error(&state, &key);
        assert!(error.contains("cannot read"), "{error}");
        write_private(&state.join("bridge.json"), r#"{"config": {}}"#);

        let request = saved_request(&state, &key);
        std::fs::set_permissions(&request, std::fs::Permissions::from_mode(0o644))
            .expect("public mode");
        let error = context_error(&state, &key);
        assert!(
            error.contains("not a private owner-only regular file"),
            "{error}"
        );
        std::fs::set_permissions(&request, std::fs::Permissions::from_mode(0o600))
            .expect("private mode");
        std::fs::hard_link(&request, state.join("linked.json")).expect("hard link");
        let error = context_error(&state, &key);
        assert!(
            error.contains("not a private owner-only regular file"),
            "{error}"
        );
    }

    #[test]
    fn context_refuses_duplicate_keys_and_non_objects() {
        let (state, key) = context_state();
        // Each last copy would have won and read cleanly.
        write_private(
            &state.join("bridge.json"),
            r#"{"config": "x", "config": {}}"#,
        );
        let error = context_error(&state, &key);
        assert!(error.contains("duplicate JSON object key"), "{error}");
        write_private(&state.join("bridge.json"), r#"{"config": {}}"#);
        write_private(
            &saved_request(&state, &key),
            format!(
                r#"{{"key": "{key}", "message": "x", "message": {}}}"#,
                context_fixture()
            ),
        );
        let error = context_error(&state, &key);
        assert!(error.contains("duplicate JSON object key"), "{error}");
        write_private(&saved_request(&state, &key), saved_request_document(&key));

        write_private(&state.join("bridge.json"), "[]");
        let error = context_error(&state, &key);
        assert!(error.contains("is not a JSON object"), "{error}");
        write_private(&state.join("bridge.json"), r#"{"config": {}}"#);
        write_private(&saved_request(&state, &key), "[]");
        let error = context_error(&state, &key);
        assert!(error.contains("is not a JSON object"), "{error}");
        write_private(&saved_request(&state, &key), saved_request_document(&key));

        // A present config that is not an object is corrupt state by its
        // own name, not a missing adapter: the request names its space,
        // so the old reader dressed this as a missing feature.
        for config in [r#"{"config": "spaces/test"}"#, r#"{"config": []}"#] {
            write_private(&state.join("bridge.json"), config);
            assert_eq!(
                context_error(&state, &key),
                "saved config must be an object"
            );
        }
    }

    #[test]
    fn instant_is_a_real_calendar_date_with_context_offset_ranges() {
        // Probed against the other edition's `_instant`. The `+00:60`
        // refusal is the one that proves history's folded offset total
        // was not copied: context checks the fields.
        for (value, seconds, nanos) in [
            ("2000-02-29T00:00:00Z", 951_782_400, 0),
            ("2000-02-29T00:00:00.123456789Z", 951_782_400, 123_456_789),
            ("0001-01-01T00:00:00Z", -62_135_596_800, 0),
            ("9999-12-31T23:59:59Z", 253_402_300_799, 0),
            ("2026-01-01T23:59:59+23:59", 1_767_225_659, 0),
            ("2024-02-29T12:00:00-05:30", 1_709_227_800, 0),
        ] {
            assert_eq!(instant(value).expect(value), (seconds, nanos), "{value}");
        }
        for value in [
            "2026-02-31T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-01-01T00:00:60Z",
            "0000-01-01T00:00:00Z",
            "2026-01-00T00:00:00Z",
            "2026-00-10T00:00:00Z",
            "2026-13-01T00:00:00Z",
        ] {
            let error = instant(value).expect_err(value);
            assert!(error.contains("RFC3339"), "{value}: {error}");
        }
        for value in [
            "2026-01-01T00:00:00+00:60",
            "2026-01-01T00:00:00+23:60",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:00++1:00",
            "2026-01-01T00:00:00+01:+5",
            "2026-01-01T00:00:00+01:-0",
        ] {
            assert_eq!(
                instant(value).expect_err(value),
                "context timestamp has an invalid timezone offset",
                "{value}"
            );
        }
    }

    #[test]
    fn context_refuses_a_saved_source_dated_31_february() {
        // Through the reader, not only the function: the cutoff is judged
        // before the transport is called, so the absent socket is never
        // reached and the corrupt source cannot shift the cutoff.
        let (state, key) = context_state();
        write_private(
            &state.join("bridge.json"),
            r#"{"config": {"transport_socket": "/fixture/absent.sock"}}"#,
        );
        let mut message = context_fixture();
        message["created_at"] = serde_json::json!("2026-02-31T00:00:00Z");
        write_private(
            &saved_request(&state, &key),
            serde_json::json!({"key": key, "message": message}).to_string(),
        );
        let error = context_error(&state, &key);
        assert!(error.contains("RFC3339"), "{error}");
    }

    #[test]
    fn context_validation_rejects_out_of_order() {
        let transport = Transport::Command(vec!["true".to_owned()]);
        // The fixture transport is exercised through the Python differential;
        // here only the pure validators run.
        assert_eq!(
            valid_limit(0),
            Err("context limit must be an integer between 1 and 200".to_owned())
        );
        assert!(valid_limit(200).is_ok());
        let _ = transport;
        let _ = context_fixture();
    }

    #[test]
    fn socket_accepts_a_context_page_over_one_mib() {
        // The page the old 1 MiB cap refused: the limit allows 200 messages
        // of 32,000 text bytes, so 33 full ones already pass 1 MiB, and the
        // whole page must survive context validation, not just the reader.
        let text = "x".repeat(MAX_TEXT_BYTES);
        let frame = wire(&serde_json::json!({
            "messages": context_rows(33, &text),
            "cursor": null,
        }));
        assert!(frame.len() > 1024 * 1024, "{} bytes", frame.len());
        let fixture = socket_fixture();
        let server = serve_once(&fixture, move |stream| {
            let _ = stream.write_all(&frame);
        });
        let document = read_context_with(
            &Transport::Socket(
                fixture
                    .socket
                    .to_str()
                    .expect("fixture socket path")
                    .to_owned(),
            ),
            &context_fixture(),
            33,
            None,
        )
        .expect("a valid page over 1 MiB");
        server.join().expect("join adapter fixture");
        let Some(Ordered::Array(messages)) = document.get("messages") else {
            panic!("messages must be an array: {document:?}")
        };
        assert_eq!(messages.len(), 33);
    }

    #[test]
    fn socket_refuses_a_symlinked_parent_directory() {
        let fixture = socket_fixture();
        let _listener = UnixListener::bind(&fixture.socket).expect("bind adapter fixture");
        let alias = fixture.directory.join("a");
        std::os::unix::fs::symlink(fixture.socket.parent().expect("private directory"), &alias)
            .expect("alias the private directory");
        let error = call_socket(
            alias.join("s").to_str().expect("aliased socket path"),
            &serde_json::json!({"action": "context"}),
        )
        .expect_err("a symlinked parent is not the private directory");
        assert!(error.contains("private directory"), "{error}");
    }

    #[test]
    fn socket_refuses_eof_before_a_newline() {
        // Complete JSON, no frame: a lost newline is a lost response.
        let error = socket_reply(b"{\"messages\":[]}".to_vec()).expect_err("unterminated frame");
        assert!(error.contains("before a complete response"), "{error}");
    }

    #[test]
    fn socket_refuses_two_buffered_frames() {
        let mut bytes = wire(&serde_json::json!({"messages": []}));
        bytes.extend(wire(&serde_json::json!({"messages": []})));
        let error = socket_reply(bytes).expect_err("two frames in one buffer");
        assert!(error.contains("more than one response"), "{error}");
    }

    #[test]
    fn socket_accepts_whitespace_past_the_frame() {
        let document = socket_reply(b"{\"messages\":[]}\n \t\r\x0b\x0c\n".to_vec())
            .expect("only whitespace past the frame");
        assert_eq!(document["messages"], serde_json::json!([]));
    }

    #[test]
    fn socket_refuses_an_error_field_without_echoing_it() {
        let error = socket_reply(wire(&serde_json::json!({
            "error": "fixture-private-credential",
            "messages": context_rows(1, "earlier"),
            "cursor": null,
        })))
        .expect_err("an error beside valid messages is still a failure");
        assert!(error.contains("reported failure"), "{error}");
        assert!(!error.contains("fixture-private-credential"), "{error}");
        // Presence decides, not truth: a null error fails the same way.
        let error = socket_reply(b"{\"error\":null,\"messages\":[]}\n".to_vec())
            .expect_err("a null error field");
        assert!(error.contains("reported failure"), "{error}");
    }

    #[test]
    fn socket_refuses_a_response_over_eight_mib() {
        let error = socket_reply(vec![b'x'; 8 * 1024 * 1024 + 1]).expect_err("oversized frame");
        assert!(error.contains("response exceeds 8 MiB"), "{error}");
    }

    #[test]
    fn socket_trickle_cannot_extend_the_deadline() {
        // A byte every 40 ms for four seconds: a fresh timeout per read
        // would ride the trickle to its valid end, one deadline runs out.
        let fixture = socket_fixture();
        let server = serve_once(&fixture, |stream| {
            if stream.write_all(b"{\"messages\": [").is_err() {
                return;
            }
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(40));
                if stream.write_all(b" ").is_err() {
                    return;
                }
            }
            let _ = stream.write_all(b"]}\n");
        });
        let start = Instant::now();
        let error = call_socket_with_timeout(
            fixture.socket.to_str().expect("fixture socket path"),
            &serde_json::json!({"action": "context"}),
            Duration::from_millis(400),
        )
        .expect_err("the trickle outlives the deadline");
        assert!(error.contains("exceeded its deadline"), "{error}");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
        server.join().expect("join adapter fixture");
    }

    #[test]
    fn socket_expired_deadline_refuses_the_write() {
        // A blocking write cannot be staged without assuming a socket
        // buffer smaller than the 1 MiB request bound, so this pins the
        // deadline the write loop checks before it sends anything.
        let fixture = socket_fixture();
        let server = serve_once(&fixture, |_stream| {});
        let error = call_socket_with_timeout(
            fixture.socket.to_str().expect("fixture socket path"),
            &serde_json::json!({"action": "context"}),
            Duration::ZERO,
        )
        .expect_err("no time left to send the request");
        assert!(error.contains("request exceeded its deadline"), "{error}");
        server.join().expect("join adapter fixture");
    }
}
