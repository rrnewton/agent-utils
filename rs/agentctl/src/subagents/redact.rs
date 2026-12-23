//! Rewrite one literal string out of one agent's retained history (#1963,
//! #3040 redact-false-clean).
//!
//! The agent is resolved under its lifecycle lock, and only a missing
//! record is retired. A retired agent scans every exact archive form; a
//! live one adds them only when asked, and only its own event log is
//! gated on being stopped. String tokens are rewritten in place, so
//! duplicates, order, numbers, whitespace and a missing final newline
//! stand, a processed item's top-level `id` stays bound to its file
//! name, and `left_behind` counts keys, unparseable lines, names and
//! `raw`: literal occurrences in each scanned target's final text
//! outside or across string tokens (a quoted token, punctuation,
//! whitespace, or one recreated across a re-encoded boundary) that no
//! counted key, preserved id or unparseable line already accounts for.

use super::*;

const REPLACEMENT: &str = "[redacted]";

/// Areas a redact never rewrites, named in every result (review item 11).
pub(super) const UNCOVERED: &[&str] = &[
    "queue/inbox and queue/inflight (live delivery state)",
    "queue/failed and queue/cancelled",
    "agent.json (the registry record)",
    "misroutes.jsonl and readback.jsonl",
    "chat bridge state",
    "harness transcripts and session files (clean those with the harness's own tooling)",
];

/// One grammar in both editions (#3040): a plain ASCII decimal, with no
/// padding, underscores, non-ASCII digits or infinities.
fn plain_decimal(literal: &str) -> bool {
    let bytes = literal.as_bytes();
    let mut index = 0;
    if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
        index += 1;
    }
    let digits = |bytes: &[u8], index: &mut usize| {
        let start = *index;
        while *index < bytes.len() && bytes[*index].is_ascii_digit() {
            *index += 1;
        }
        *index - start
    };
    let whole = digits(bytes, &mut index);
    let mut fraction = 0;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        fraction = digits(bytes, &mut index);
    }
    if whole == 0 && fraction == 0 {
        return false;
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        if digits(bytes, &mut index) == 0 {
            return false;
        }
    }
    index == bytes.len()
}

fn validate_literal(literal: &str) -> Result<()> {
    if literal.chars().count() < 12 {
        return Err(fail(
            "redact literal must be at least 12 characters — remedy: pass a longer, specific string (a full token or id), not a short fragment",
        ));
    }
    if plain_decimal(literal) || literal.contains(REPLACEMENT) {
        return Err(fail(
            "redact literal is a plain decimal number or holds the replacement itself — remedy: pass the specific string to remove, not a number or [redacted]",
        ));
    }
    Ok(())
}

/// Replace to a fixpoint: each replacement shrinks the text (a literal
/// is at least 12 characters, the replacement 10), so this terminates
/// even when the boundary recreates the literal.
fn fixpoint(text: &str, literal: &str) -> (String, usize) {
    let mut text = text.to_owned();
    let mut total = 0;
    loop {
        let count = text.match_indices(literal).count();
        if count == 0 {
            return (text, total);
        }
        total += count;
        text = text.replace(literal, REPLACEMENT);
    }
}

fn scrub(text: &str, literal: &str) -> String {
    fixpoint(text, literal).0
}

/// A kept token's decoded matches, and the raw spans of those whose
/// raw form is the literal itself (#3040).
///
/// Spans are byte coordinates in the rewritten output, `offset` being
/// where `token` stands in it, so the raw scan can skip exactly what
/// the key or preserved-id count already accounts for. An escaped
/// match stays counted but has no span: its raw bytes are not the
/// literal, and a literal standing raw elsewhere in the token (an
/// escape spelling it) must still count as raw. Decoded characters
/// map to raw spans unit by unit: an ordinary character, a two-byte
/// escape, a `\uXXXX`, or a surrogate pair as one unit.
fn counted_matches(
    token: &str,
    decoded: &str,
    literal: &str,
    offset: usize,
) -> Option<(usize, Vec<(usize, usize)>)> {
    let matches: Vec<usize> = decoded.match_indices(literal).map(|(at, _)| at).collect();
    if matches.is_empty() {
        return Some((0, Vec::new()));
    }
    let bytes = token.as_bytes();
    let code =
        |at: usize| -> Option<u32> { u32::from_str_radix(token.get(at + 2..at + 6)?, 16).ok() };
    // (decoded start, decoded end, raw start, raw end) per unit.
    let mut units = Vec::new();
    let (mut decoded_at, mut raw_at) = (0, 1);
    while raw_at + 1 < bytes.len() {
        let width = if bytes[raw_at] != b'\\' {
            token[raw_at..].chars().next()?.len_utf8()
        } else if bytes[raw_at + 1] != b'u' {
            2
        } else if code(raw_at).is_some_and(|value| (0xd800..0xdc00).contains(&value))
            && bytes.get(raw_at + 6) == Some(&b'\\')
            && bytes.get(raw_at + 7) == Some(&b'u')
            && code(raw_at + 6).is_some_and(|value| (0xdc00..0xe000).contains(&value))
        {
            12
        } else {
            6
        };
        let raw_end = raw_at + width;
        let unit = token.get(raw_at..raw_end)?;
        let decoded_unit: String = serde_json::from_str(&format!("\"{unit}\"")).ok()?;
        units.push((decoded_at, decoded_at + decoded_unit.len(), raw_at, raw_end));
        decoded_at += decoded_unit.len();
        raw_at = raw_end;
    }
    if decoded_at != decoded.len() {
        return None;
    }
    let mut spans = Vec::new();
    for at in &matches {
        let start = units.iter().find(|unit| unit.0 == *at)?;
        let end = units.iter().find(|unit| unit.1 == *at + literal.len())?;
        if &token[start.2..end.3] == literal {
            spans.push((offset + start.2, offset + end.3));
        }
    }
    Some((matches.len(), spans))
}

/// Raw literal occurrences in a final text no counted span covers:
/// each segment between the sorted, non-overlapping spans is scanned
/// on its own (#3040), never a total minus a count.
fn raw_left(text: &str, literal: &str, counted: &[(usize, usize)]) -> usize {
    let mut raw = 0;
    let mut at = 0;
    for &(start, end) in counted {
        raw += text[at..start].match_indices(literal).count();
        at = end;
    }
    raw + text[at..].match_indices(literal).count()
}

/// One valid document rewritten, with the counted raw spans of its
/// kept keys and preserved ids (see [`counted_matches`]).
struct Rewritten {
    text: String,
    matches: usize,
    keys: usize,
    identifiers: usize,
    counted: Vec<(usize, usize)>,
}

/// Rewrite string tokens, never the document; `None` is invalid.
///
/// A string followed by `:` is a key; a processed item's top-level
/// `id` values stand, duplicates included, because a stored
/// identifier equals its file name. Every other byte stands.
fn rewrite_json(text: &str, literal: &str, processed: bool) -> Option<Rewritten> {
    serde_json::from_str::<Value>(text).ok()?;
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut stack: Vec<char> = Vec::new();
    let mut pending_id = false;
    let (mut matches, mut keys, mut identifiers) = (0, 0, 0);
    let mut counted = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'"' {
            let character = text[index..].chars().next()?;
            match character {
                '{' | '[' => stack.push(character),
                '}' | ']' => {
                    let _ = stack.pop();
                }
                _ => {}
            }
            out.push(character);
            index += character.len_utf8();
            continue;
        }
        let mut end = index + 1;
        while bytes[end] != b'"' {
            end += if bytes[end] == b'\\' { 2 } else { 1 };
        }
        end += 1;
        let token = &text[index..end];
        let decoded: String = serde_json::from_str(token).ok()?;
        let mut following = end;
        while following < bytes.len() && matches!(bytes[following], b' ' | b'\t' | b'\n' | b'\r') {
            following += 1;
        }
        if following < bytes.len() && bytes[following] == b':' {
            let (count, spans) = counted_matches(token, &decoded, literal, out.len())?;
            keys += count;
            counted.extend(spans);
            pending_id = stack.as_slice() == ['{'] && decoded == "id";
            out.push_str(token);
        } else if processed && pending_id && stack.as_slice() == ['{'] {
            let (count, spans) = counted_matches(token, &decoded, literal, out.len())?;
            identifiers += count;
            counted.extend(spans);
            pending_id = false;
            out.push_str(token);
        } else {
            pending_id = false;
            let (changed, count) = fixpoint(&decoded, literal);
            matches += count;
            if count > 0 {
                out.push_str(&serde_json::to_string(&changed).ok()?);
            } else {
                out.push_str(token);
            }
        }
        index = end;
    }
    Some(Rewritten {
        text: out,
        matches,
        keys,
        identifiers,
        counted,
    })
}

type Identity = (u64, u64, u64, i64, i64);

struct Target {
    path: PathBuf,
    processed: bool,
    live_events: bool,
}

struct Planned {
    path: PathBuf,
    matches: usize,
    original: Vec<u8>,
    rewritten: Vec<u8>,
    mode: u32,
    identity: Identity,
    live_events: bool,
}

fn identity_of(metadata: &fs::Metadata) -> Identity {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    )
}

fn owner_file(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && metadata.uid() == unsafe { libc::getuid() } && metadata.nlink() == 1
}

/// One redact's scan: what names were counted, and what targets stand.
struct Redactor<'a> {
    registry: &'a Path,
    literal: &'a str,
    names: usize,
    counted: BTreeSet<PathBuf>,
    targets: Vec<Target>,
}

impl Redactor<'_> {
    fn scrub(&self, text: &str) -> String {
        scrub(text, self.literal)
    }

    fn shown(&self, path: &Path) -> String {
        self.scrub(&agent_queue::error::display_path(path))
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(self.registry)
            .unwrap_or(path)
            .display()
            .to_string()
    }

    /// A root once, and each base or target only what its path adds to
    /// its parent's, so a literal spanning components counts too.
    fn count_path(&mut self, path: &Path, parent: Option<&Path>) {
        if !self.counted.insert(path.to_path_buf()) {
            return;
        }
        self.names += self.relative(path).match_indices(self.literal).count()
            - parent.map_or(0, |parent| {
                self.relative(parent).match_indices(self.literal).count()
            });
    }

    fn real_directory(&self, path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_dir() => Ok(true),
            Ok(_) => Err(fail(format!(
                "cannot redact {}: it is not a real directory — remedy: put a real directory there or remove it, then retry",
                self.shown(path)
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(fail(format!(
                "cannot inspect {}: {error}",
                self.shown(path)
            ))),
        }
    }

    fn list_directory(&self, path: &Path) -> Result<Option<Vec<PathBuf>>> {
        if !self.real_directory(path)? {
            return Ok(None);
        }
        let entries = fs::read_dir(path)
            .map_err(|error| fail(format!("cannot list {}: {error}", self.shown(path))))?;
        let mut paths = Vec::new();
        for entry in entries {
            paths.push(
                entry
                    .map_err(|error| fail(format!("cannot list {}: {error}", self.shown(path))))?
                    .path(),
            );
        }
        paths.sort();
        Ok(Some(paths))
    }

    /// The three exact archive forms, ASCII digits and lowercase hex
    /// only: a generation, its adopt-failed variant, and a whole
    /// retired registration under its record digest.
    fn archive_dirs(&self, record_name: &str) -> Result<Vec<PathBuf>> {
        let root = self.registry.join("archive");
        let Some(entries) = self.list_directory(&root)? else {
            return Ok(Vec::new());
        };
        let prefix = format!("{record_name}-");
        let mut dirs = Vec::new();
        for path in entries {
            let entry = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Some(rest) = entry.strip_prefix(&prefix) else {
                continue;
            };
            let matching = if let Some(digest) = rest.strip_prefix("stale-") {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            } else {
                let token = rest.strip_suffix("-adopt-failed").unwrap_or(rest);
                let parts: Vec<&str> = token.split('-').collect();
                parts.len() == 2
                    && parts.iter().all(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
            };
            if matching {
                if !self.real_directory(&path)? {
                    return Err(fail(format!(
                        "cannot inspect {}: it vanished",
                        self.shown(&path)
                    )));
                }
                dirs.push(path);
            }
        }
        Ok(dirs)
    }

    fn scan_root(&mut self, root: &Path, live: bool) -> Result<()> {
        self.count_path(root, None);
        let queue = root.join("queue");
        if self.real_directory(&queue)? {
            self.count_path(&queue, Some(root));
            let base = queue.join("processed");
            if let Some(entries) = self.list_directory(&base)? {
                self.count_path(&base, Some(&queue));
                for path in entries {
                    if path.extension().is_some_and(|ext| ext == "json") {
                        self.count_path(&path, Some(&base));
                        self.targets.push(Target {
                            path,
                            processed: true,
                            live_events: false,
                        });
                    }
                }
            }
        }
        let events = root.join("events");
        if let Some(entries) = self.list_directory(&events)? {
            self.count_path(&events, Some(root));
            for path in entries {
                if path.extension().is_some_and(|ext| ext == "jsonl") {
                    self.count_path(&path, Some(&events));
                    self.targets.push(Target {
                        path,
                        processed: false,
                        live_events: live,
                    });
                }
            }
        }
        Ok(())
    }

    fn read_checked(&self, path: &Path) -> Result<(Vec<u8>, u32, Identity)> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|error| fail(format!("cannot read {}: {error}", self.shown(path))))?;
        let before = file
            .metadata()
            .map_err(|error| fail(format!("cannot read {}: {error}", self.shown(path))))?;
        if !owner_file(&before) {
            return Err(fail(format!(
                "cannot redact {}: it is not one owner regular file at one link — remedy: replace the link or special file with the real file, then retry",
                self.shown(path)
            )));
        }
        let mut data = Vec::new();
        file.read_to_end(&mut data)
            .map_err(|error| fail(format!("cannot read {}: {error}", self.shown(path))))?;
        let after = file
            .metadata()
            .map_err(|error| fail(format!("cannot read {}: {error}", self.shown(path))))?;
        if data.len() as u64 != before.len()
            || identity_of(&before) != identity_of(&after)
            || before.permissions().mode() & 0o7777 != after.permissions().mode() & 0o7777
        {
            return Err(fail(format!(
                "cannot redact {}: it changed while it was read — remedy: retry the redact",
                self.shown(path)
            )));
        }
        Ok((
            data,
            before.permissions().mode() & 0o7777,
            identity_of(&before),
        ))
    }

    fn recheck(&self, item: &Planned) -> Result<()> {
        let metadata = fs::symlink_metadata(&item.path).map_err(|error| {
            fail(format!(
                "cannot redact {}: it changed since it was scanned ({error}) — remedy: retry the redact",
                self.shown(&item.path)
            ))
        })?;
        if !owner_file(&metadata)
            || identity_of(&metadata) != item.identity
            || metadata.permissions().mode() & 0o7777 != item.mode
        {
            return Err(fail(format!(
                "cannot redact {}: it changed since it was scanned — remedy: retry the redact",
                self.shown(&item.path)
            )));
        }
        Ok(())
    }

    fn append_audit(&self, root: &Path, line: &str) -> Result<()> {
        let path = root.join("redact-audit.jsonl");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|error| fail(format!("cannot open {}: {error}", self.shown(&path))))?;
        let metadata = file
            .metadata()
            .map_err(|error| fail(format!("cannot write {}: {error}", self.shown(&path))))?;
        if !owner_file(&metadata) {
            return Err(fail(format!(
                "cannot redact {}: the audit is not one owner regular file at one link — remedy: replace the link or special file with the real file, then retry",
                self.shown(&path)
            )));
        }
        let write = (|| -> io::Result<()> {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(line.as_bytes())?;
            file.sync_all()
        })();
        write.map_err(|error| fail(format!("cannot write {}: {error}", self.shown(&path))))?;
        agent::sync_directory(root)
    }

    /// One atomic-bytes writer for both kinds: a private temporary in
    /// the directory, the original mode on the descriptor, sync,
    /// rename, sync the directory.
    fn atomic_write(&self, item: &Planned) -> Result<()> {
        let parent = item
            .path
            .parent()
            .ok_or_else(|| fail("redact target has no parent"))?;
        let (temporary, mut file) = agent_queue::fsio::temporary_file(parent)
            .map_err(|error| fail(format!("cannot write {}: {error}", self.shown(&item.path))))?;
        let write = (|| -> io::Result<()> {
            file.set_permissions(fs::Permissions::from_mode(item.mode))?;
            file.write_all(&item.rewritten)?;
            file.sync_all()?;
            fs::rename(&temporary, &item.path)
        })();
        if let Err(error) = write {
            let _ = fs::remove_file(&temporary);
            return Err(fail(format!(
                "cannot write {}: {error}",
                self.shown(&item.path)
            )));
        }
        agent::sync_directory(parent)
    }
}

impl<C: ManagedApi + ?Sized> ManagedAgents<'_, C> {
    /// Rewrite `literal` to `[redacted]` across one agent's processed queue
    /// and events (#1963, #3040). See the CLI help for what stays uncovered.
    #[allow(clippy::too_many_arguments)]
    pub fn redact(
        &self,
        agent_name: &str,
        literal: &str,
        include_archived: bool,
        dry_run: bool,
        no_backup: bool,
    ) -> Result<Value> {
        validate_literal(literal)?;
        self.redact_checked(agent_name, literal, include_archived, dry_run, no_backup)
            .map_err(|error| match error {
                // A helper's refusal may name the agent or a path holding
                // the literal; no redact error prints it (#3040).
                AgentError::Delivery(text) => AgentError::Delivery(scrub(&text, literal)),
                AgentError::UnknownAgent(text) => AgentError::UnknownAgent(scrub(&text, literal)),
                AgentError::Refused(text) => AgentError::Refused(scrub(&text, literal)),
                other => other,
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn redact_checked(
        &self,
        agent_name: &str,
        literal: &str,
        include_archived: bool,
        dry_run: bool,
        no_backup: bool,
    ) -> Result<Value> {
        let mut redactor = Redactor {
            registry: &self.registry,
            literal,
            names: 0,
            counted: BTreeSet::new(),
            targets: Vec::new(),
        };
        // The lock resolves a live alias; re-resolve under it, so the
        // record judged is the one the lock holds, and refuse a name
        // that moved while the lock was taken. Quiet throughout: the
        // literal can be the kept old name, which no note may print
        // or record (#3040), a rename racing the lock included.
        let before_lock = self
            .resolve_alias(agent_name)?
            .map_or_else(|| agent_name.to_owned(), |(current, _)| current);
        let _lock = self.lock_quiet(agent_name)?;
        let record_name = self
            .resolve_alias(agent_name)?
            .map_or_else(|| agent_name.to_owned(), |(current, _)| current);
        if record_name != before_lock {
            return Err(fail(format!(
                "agent {:?} changed while its lifecycle lock was taken — remedy: retry the redact",
                redactor.scrub(agent_name)
            )));
        }
        // Before absence is judged: a rename or revive that crashed
        // after its directory move leaves the old name record-absent
        // with a live journal, and its archives are not its history.
        self.refuse_pending_rename(&[agent_name, &record_name])?;
        let agent_dir = self.directory(&record_name)?;
        let record_absent = self.record_absent(&record_name)?;
        let mut stopped = true;
        let mut live_token = String::new();
        if !record_absent {
            // Every failure but absence propagates: a corrupt live
            // record never cleans an archive in its place.
            let record = self.load_quiet(&record_name)?;
            stopped = record.lifecycle == "stopped";
            live_token = record.token;
            let _ = redactor.real_directory(&agent_dir.join("queue"))?;
        }
        // Redact rewrites the queue and the events beside the
        // record rather than the record itself, so the guarded
        // save can't cover it. A restart journal or a departure
        // therefore refuses here, dry run included, as the rename
        // and revive fence above always did: the queue a replace
        // means to drain and the events a stop means to archive
        // aren't this command's to rewrite meanwhile. An absent
        // record asks about journals alone, since no current
        // token stands for a marker to name.
        if let Some(reason) = self.record_write_pin(&record_name, &live_token)? {
            return Err(refused(format!(
                "redact refused: {reason}; nothing was changed"
            )));
        }
        let _queue = if record_absent {
            None
        } else {
            Some(self.queue_locks(&record_name)?)
        };
        if record_absent {
            let roots = redactor.archive_dirs(&record_name)?;
            if roots.is_empty() {
                return Err(fail(format!("unknown agent {record_name:?}")));
            }
            for root in &roots {
                redactor.scan_root(root, false)?;
            }
        } else {
            let queue = agent_dir.join("queue");
            if redactor.real_directory(&queue)? {
                redactor.count_path(&agent_dir, None);
                redactor.count_path(&queue, Some(&agent_dir));
                let inflight = queue.join("inflight");
                if let Some(entries) = redactor.list_directory(&inflight)? {
                    redactor.count_path(&inflight, Some(&queue));
                    if entries
                        .iter()
                        .any(|path| path.extension().is_some_and(|ext| ext == "json"))
                    {
                        return Err(fail(format!(
                            "agent {:?} is mid-delivery (an inflight entry exists); refusing to redact — remedy: wait for the delivery to finish, then retry",
                            redactor.scrub(&record_name)
                        )));
                    }
                }
            }
            redactor.scan_root(&agent_dir, true)?;
            if include_archived {
                for root in redactor.archive_dirs(&record_name)? {
                    redactor.scan_root(&root, false)?;
                }
            }
        }
        let targets = std::mem::take(&mut redactor.targets);
        let mut left_names = redactor.names;
        let mut planned: Vec<Planned> = Vec::new();
        let mut left_keys = 0usize;
        let mut left_unparseable = 0usize;
        let mut left_raw = 0usize;
        for target in targets {
            let (data, mode, identity) = redactor.read_checked(&target.path)?;
            let text = std::str::from_utf8(&data).map_err(|_| {
                fail(format!(
                    "cannot redact {}: it is not valid UTF-8",
                    redactor.shown(&target.path)
                ))
            })?;
            let (text, matches, counted) = if target.processed {
                let Some(rewritten) = rewrite_json(text, literal, true) else {
                    return Err(fail(format!(
                        "cannot redact {}: it is not valid JSON",
                        redactor.shown(&target.path)
                    )));
                };
                left_keys += rewritten.keys;
                left_names += rewritten.identifiers;
                (rewritten.text, rewritten.matches, rewritten.counted)
            } else {
                let mut matches = 0;
                let mut lines = Vec::new();
                let mut counted = Vec::new();
                // Each line's offset in the final joined text, its
                // preceding newline included, so spans stay in the
                // coordinates the raw scan reads.
                let mut offset = 0;
                for (index, line) in text.split('\n').enumerate() {
                    if index > 0 {
                        offset += 1;
                    }
                    if line.is_empty() {
                        lines.push(line.to_owned());
                        continue;
                    }
                    match rewrite_json(line, literal, false) {
                        Some(rewritten) => {
                            matches += rewritten.matches;
                            left_keys += rewritten.keys;
                            counted.extend(
                                rewritten
                                    .counted
                                    .iter()
                                    .map(|&(start, end)| (offset + start, offset + end)),
                            );
                            offset += rewritten.text.len();
                            lines.push(rewritten.text);
                        }
                        None => {
                            for (at, _) in line.match_indices(literal) {
                                left_unparseable += 1;
                                counted.push((offset + at, offset + at + literal.len()));
                            }
                            offset += line.len();
                            lines.push(line.to_owned());
                        }
                    }
                }
                (lines.join("\n"), matches, counted)
            };
            // Every scanned target, planned or standing, dry run too:
            // a literal outside or across string tokens is never
            // called clean (#3040).
            left_raw += raw_left(&text, literal, &counted);
            if matches > 0 {
                planned.push(Planned {
                    path: target.path,
                    matches,
                    original: data,
                    rewritten: text.into_bytes(),
                    mode,
                    identity,
                    live_events: target.live_events,
                });
            }
        }
        if !dry_run && !stopped && planned.iter().any(|item| item.live_events) {
            return Err(fail(format!(
                "agent {:?} is not stopped and its events would be rewritten; the event log is appended live — remedy: stop the agent first (`agentctl stop {}`), then redact",
                redactor.scrub(&record_name),
                redactor.scrub(&record_name)
            )));
        }
        let total_matches: usize = planned.iter().map(|item| item.matches).sum();
        let file_names: Vec<String> = planned
            .iter()
            .map(|item| redactor.scrub(&redactor.relative(&item.path)))
            .collect();
        let file_rows: Vec<Value> = file_names
            .iter()
            .zip(&planned)
            .map(|(file, item)| json!({"file": file, "matches": item.matches}))
            .collect();
        let uncovered: Vec<String> = UNCOVERED.iter().map(|area| redactor.scrub(area)).collect();
        let result = |backup: Value| {
            json!({
                "name": record_name,
                "dry_run": dry_run,
                "files": file_rows,
                "total_matches": total_matches,
                "left_behind": {"keys": left_keys, "unparseable_lines": left_unparseable,
                                "names": left_names, "raw": left_raw},
                "clean": left_keys == 0 && left_unparseable == 0 && left_names == 0
                    && left_raw == 0,
                "backup": backup,
                "uncovered": uncovered,
            })
        };
        if dry_run || planned.is_empty() {
            return Ok(result(Value::Null));
        }
        for item in &planned {
            redactor.recheck(item)?;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| fail(error.to_string()))?
            .as_secs();
        let who = std::env::var("USER").unwrap_or_else(|_| "unknown".to_owned());
        let backups_root = self.registry.join("backups");
        let root_existed = fs::symlink_metadata(&backups_root).is_ok();
        agent::create_private_directory(&backups_root, "redact backups directory", false, true)?;
        if !root_existed {
            agent::sync_directory(&self.registry)?;
        }
        let mut backup_name = redactor.scrub("none (--no-backup)");
        let mut backup_dir: Option<PathBuf> = None;
        if !no_backup {
            let mut tried = BTreeSet::new();
            for suffix in 0..1000 {
                let raw = if suffix == 0 {
                    format!("redact-{record_name}-{now}")
                } else {
                    format!("redact-{record_name}-{now}-{suffix}")
                };
                let candidate = redactor.scrub(&raw);
                if !tried.insert(candidate.clone()) {
                    continue;
                }
                let dir = backups_root.join(&candidate);
                match DirBuilder::new().mode(0o700).create(&dir) {
                    Ok(()) => {
                        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(
                            |error| {
                                fail(format!(
                                    "cannot create a backup directory in {}: {error}",
                                    redactor.shown(&backups_root)
                                ))
                            },
                        )?;
                        agent::sync_directory(&backups_root)?;
                        backup_name = candidate;
                        backup_dir = Some(dir);
                        break;
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(fail(format!(
                            "cannot create a backup directory in {}: {error}",
                            redactor.shown(&backups_root)
                        )))
                    }
                }
            }
            if backup_dir.is_none() {
                return Err(fail(format!(
                    "cannot create a backup directory in {}: every name is taken",
                    redactor.shown(&backups_root)
                )));
            }
        }
        let audit_line = |phase: &str| -> Result<String> {
            let audit = json!({
                "schema": redactor.scrub("agentctl-redact-audit/v1"),
                "phase": redactor.scrub(phase),
                "agent": redactor.scrub(&record_name),
                "who": redactor.scrub(&who),
                "at": now,
                "files": file_names.iter().map(|file| redactor.scrub(file)).collect::<Vec<_>>(),
                "total_matches": total_matches,
                "backup": redactor.scrub(&backup_name),
            });
            let mut line =
                serde_json::to_string(&audit).map_err(|error| fail(error.to_string()))?;
            line.push('\n');
            if line.contains(literal) {
                return Err(fail(
                    "cannot redact: the audit line would hold the literal itself — remedy: retry in a later second",
                ));
            }
            Ok(line)
        };
        // Both lines are judged before anything is backed up or
        // rewritten; every backup is synced before the first rewrite.
        let started = audit_line("started")?;
        let completed = audit_line("completed")?;
        redactor.append_audit(&backups_root, &started)?;
        if let Some(dir) = &backup_dir {
            for (index, item) in planned.iter().enumerate() {
                let backup = dir.join(format!("{index:04}.bak"));
                let write = (|| -> io::Result<()> {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&backup)?;
                    // On the descriptor, so a restrictive umask cannot
                    // leave the promised 0600 backup unreadable.
                    file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    file.write_all(&item.original)?;
                    file.sync_all()
                })();
                write.map_err(|error| {
                    fail(format!(
                        "cannot create backup {}: {error}",
                        redactor.shown(&backup)
                    ))
                })?;
                agent::sync_directory(dir)?;
            }
        }
        for item in &planned {
            redactor.recheck(item)?;
        }
        for item in &planned {
            redactor.recheck(item)?;
            redactor.atomic_write(item)?;
        }
        redactor.append_audit(&backups_root, &completed)?;
        Ok(result(if backup_dir.is_some() {
            json!(redactor.scrub(&format!("backups/{backup_name}")))
        } else {
            Value::Null
        }))
    }
}
