//! Declared slot outputs and the removal gate (#3344 output-removal-gate).
//!
//! This mirrors the Python edition's `outputs.py` check, which stays the
//! authority for declaring and collecting outputs: finish, remove,
//! recycle, and slot-blockers here only verify that a declaration's
//! receipt still describes the slot's files, and they never collect
//! anything or run a store plugin. The problem kinds and detail strings
//! are Python's, transcribed rather than reinvented, because a caller
//! shouldn't be able to tell which edition refused it from the refusal
//! body alone.
//!
//! The gate covers an agent slot declared for its current generation,
//! `--none` included, and one whose carry a crash interrupted after the
//! registry advance became durable: the advance's event says whether the
//! work continued, so those records are judged in memory rather than the
//! slot reading as undeclared. A recycle, a creation or an imported
//! baseline owes nothing and stays legacy, where the existing rules
//! stand unchanged, and a validate slot isn't gated at all.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::active_state::Cfg;
use crate::storage_state::py_repr;

type Result<T> = std::result::Result<T, String>;

const DECLARATION_SCHEMA: &str = "wrkslots/output-declaration/v1";
const RECEIPT_SCHEMA: &str = "wrkslots/output-receipt/v1";
/// The reserved root naming a slot's build cache, beside checkout names.
pub(crate) const BUILD_CACHE_ROOT: &str = "build-cache";
/// Farmd caps a job at 64 declared outputs; a slot needs no more.
pub(crate) const MAX_OUTPUTS: usize = 64;
const RECORD_CAP: u64 = 1024 * 1024;
const CHUNK: usize = 1024 * 1024;

/// One declared output: a root, a path under it, and whether it's owed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Declared {
    pub(crate) root: String,
    pub(crate) path: String,
    pub(crate) required: bool,
}

impl Declared {
    fn label(&self) -> String {
        format!("{}={}", self.root, self.path)
    }
}

/// One reason a slot's outputs aren't collected, in Python's spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Problem {
    pub(crate) kind: &'static str,
    pub(crate) detail: String,
}

fn problem(kind: &'static str, detail: String) -> Problem {
    Problem { kind, detail }
}

/// One collected output as the handoff and the salvage receipt record it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectedEntry {
    pub(crate) root: String,
    pub(crate) path: String,
    pub(crate) required: bool,
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
    pub(crate) key: String,
}

impl CollectedEntry {
    /// The exact identity an ignored inventory is partitioned by.
    pub(crate) fn triple(&self) -> (String, u64, String) {
        (self.path.clone(), self.bytes, self.sha256.clone())
    }

    pub(crate) fn to_value(&self) -> Value {
        json!({
            "root": self.root,
            "path": self.path,
            "required": self.required,
            "bytes": self.bytes,
            "sha256": self.sha256,
            "key": self.key,
        })
    }
}

/// A declaration whose receipt the check just verified against the slot.
///
/// Both lists ride in declaration order (sorted by root, then path), and
/// `required` comes from the declaration rather than the receipt, since
/// the declaration is what the digest binds. An empty pair of lists is
/// the `--none` answer, which is a different thing from no declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectedRecord {
    pub(crate) declaration_sha256: String,
    pub(crate) collected_at: String,
    pub(crate) missing: Vec<(String, String)>,
    pub(crate) outputs: Vec<CollectedEntry>,
}

impl CollectedRecord {
    /// The handoff's `collected_outputs` field, level 4 (#3344).
    pub(crate) fn to_value(&self) -> Value {
        json!({
            "declaration_sha256": self.declaration_sha256,
            "collected_at": self.collected_at,
            "missing": self
                .missing
                .iter()
                .map(|(root, path)| json!({"root": root, "path": path}))
                .collect::<Vec<_>>(),
            "outputs": self.outputs.iter().map(CollectedEntry::to_value).collect::<Vec<_>>(),
        })
    }

    /// The entries one checkout root holds, in declaration order.
    pub(crate) fn entries_for(&self, root: &str) -> Vec<CollectedEntry> {
        self.outputs
            .iter()
            .filter(|entry| entry.root == root)
            .cloned()
            .collect()
    }
}

/// What the gate says about one slot.
pub(crate) enum Gate {
    /// No declaration, or not an agent slot: the old rules stand.
    Legacy,
    /// A declaration exists and the receipt doesn't cover the slot now.
    Blocked(Vec<Problem>),
    /// A declaration exists and every output matches its receipt.
    Verified(CollectedRecord),
}

/// Where one slot generation's declaration and receipt live.
#[derive(Clone)]
pub(crate) struct SlotOutputs {
    directory: PathBuf,
    machine: String,
    slot: String,
    generation: i64,
    agent: String,
}

impl SlotOutputs {
    fn declaration_path(&self) -> PathBuf {
        self.directory
            .join(format!("declaration.{}.json", self.generation))
    }

    fn receipt_path(&self) -> PathBuf {
        self.directory
            .join(format!("receipt.{}.json", self.generation))
    }
}

/// One generation's output records, outside the slot and the registry.
fn slot_outputs(
    control: &Path,
    machine: &str,
    slot: &str,
    generation: i64,
    agent: &str,
) -> SlotOutputs {
    SlotOutputs {
        directory: control.join("outputs").join(machine).join(slot),
        machine: machine.to_string(),
        slot: slot.to_string(),
        generation,
        agent: agent.to_string(),
    }
}

/// Whether `path` is a declared output path, by farmd's rules.
///
/// Relative, bounded, no `..` or empty part, no control character or
/// backslash, and nothing inside a Git directory. A handoff isn't an
/// output either; it has its own sidecar and its own reader. Lengths
/// count characters, as Python's `len` does.
pub(crate) fn safe_output_path(path: &str) -> bool {
    if path.is_empty() || path.chars().count() > 512 || path.starts_with('/') {
        return false;
    }
    if path
        .chars()
        .any(|char| (char as u32) < 32 || (char as u32) == 127 || char == '\\')
    {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.iter().any(|part| {
        part.is_empty() || part.chars().count() > 255 || matches!(*part, "." | ".." | ".git")
    }) {
        return false;
    }
    !parts[parts.len() - 1].starts_with("HANDOFF")
}

/// The canonical hash a receipt binds, so a later declaration shows.
pub(crate) fn declaration_digest(outputs: &[Declared]) -> String {
    let lines = outputs
        .iter()
        .map(|item| {
            format!(
                "{}\0{}\0{}",
                item.root,
                item.path,
                if item.required {
                    "required"
                } else {
                    "optional"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut digest = Sha256::new();
    digest.update(b"wrkslots/output-declaration/v1\0");
    digest.update(lines.as_bytes());
    format!("{:x}", digest.finalize())
}

fn sorted_declared(mut outputs: Vec<Declared>) -> Vec<Declared> {
    outputs.sort_by(|left, right| (&left.root, &left.path).cmp(&(&right.root, &right.path)));
    outputs
}

/// Farmd's content key. A plugin may prefix its own namespace inside
/// its store, but it may not choose or report a different key.
pub(crate) fn content_key(sha256: &str) -> String {
    format!("objects/sha256/{}/{sha256}", &sha256[..2])
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Python's OSError rendering: `[Errno N] strerror: 'name'`.
fn py_os_error(error: &std::io::Error, path: &Path) -> String {
    let message = error.to_string();
    let message = message
        .rsplit_once(" (os error ")
        .map(|(head, _)| head)
        .unwrap_or(&message);
    format!(
        "[Errno {}] {}: {}",
        error.raw_os_error().unwrap_or(1),
        message,
        py_repr(&path.to_string_lossy())
    )
}

/// Python's `repr` of one JSON value, for identity refusals.
fn py_value_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => py_repr(text),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(py_value_repr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(items) => format!(
            "{{{}}}",
            items
                .iter()
                .map(|(key, item)| format!("{}: {}", py_repr(key), py_value_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python's `==` between a JSON value and the identity a record wants:
/// numbers compare across int and float, and a bool is an int there.
fn py_equal(found: Option<&Value>, want: &Value) -> bool {
    let Some(found) = found else { return false };
    let number = |value: &Value| -> Option<f64> {
        match value {
            Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
            Value::Number(number) => number.as_f64(),
            _ => None,
        }
    };
    match (number(found), number(want)) {
        (Some(left), Some(right)) => left == right,
        _ => found == want,
    }
}

fn read_record(path: &Path, label: &str) -> Result<Option<serde_json::Map<String, Value>>> {
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "cannot inspect {label} {}: {}",
                path.display(),
                py_os_error(&error, path)
            ))
        }
    };
    if !info.is_file() || info.file_type().is_symlink() {
        return Err(format!("{label} {} isn't a regular file", path.display()));
    }
    if info.len() > RECORD_CAP {
        return Err(format!(
            "{label} {} is {} bytes, over the record cap",
            path.display(),
            info.len()
        ));
    }
    // Plain serde_json, deliberately: Python's json.loads keeps the last
    // of a duplicate key, and so does this parser. The crate's stricter
    // house reader refuses duplicates, which would make one edition gate
    // a declaration the other edition collected (#3344 parity).
    let text = std::fs::read_to_string(path).map_err(|error| {
        format!(
            "{label} {} can't be read as JSON: {}",
            path.display(),
            if error.kind() == std::io::ErrorKind::InvalidData {
                error.to_string()
            } else {
                py_os_error(&error, path)
            }
        )
    })?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("{label} {} can't be read as JSON: {error}", path.display()))?;
    match value {
        Value::Object(document) => Ok(Some(document)),
        _ => Err(format!("{label} {} isn't a JSON object", path.display())),
    }
}

fn check_identity(
    document: &serde_json::Map<String, Value>,
    record: &SlotOutputs,
    label: &str,
    schema: &str,
) -> Result<()> {
    let expected: [(&str, Value); 5] = [
        ("schema", json!(schema)),
        ("machine", json!(record.machine)),
        ("slot", json!(record.slot)),
        ("generation", json!(record.generation)),
        ("agent", json!(record.agent)),
    ];
    for (key, want) in &expected {
        if !py_equal(document.get(*key), want) {
            return Err(format!(
                "{label} names {key} {}, not {}; a record from another slot, agent, or \
                 generation proves nothing about this one",
                py_value_repr(document.get(*key).unwrap_or(&Value::Null)),
                py_value_repr(want)
            ));
        }
    }
    Ok(())
}

fn exact_entry_keys(entry: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    entry.len() == keys.len() && keys.iter().all(|key| entry.contains_key(*key))
}

fn declared_from(value: Option<&Value>, label: &str) -> Result<Vec<Declared>> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Err(format!(
            "{label} outputs isn't a list of at most {MAX_OUTPUTS}"
        ));
    };
    if items.len() > MAX_OUTPUTS {
        return Err(format!(
            "{label} outputs isn't a list of at most {MAX_OUTPUTS}"
        ));
    }
    let mut outputs: Vec<Declared> = Vec::new();
    for (index, entry) in items.iter().enumerate() {
        let Some(entry) = entry
            .as_object()
            .filter(|entry| exact_entry_keys(entry, &["root", "path", "required"]))
        else {
            return Err(format!(
                "{label} outputs[{index}] doesn't hold exactly root, path, required"
            ));
        };
        let (Some(root), Some(path)) = (
            entry["root"].as_str().filter(|root| !root.is_empty()),
            entry["path"].as_str(),
        ) else {
            return Err(format!("{label} outputs[{index}] names no root and path"));
        };
        let Some(required) = entry["required"]
            .as_bool()
            .filter(|_| safe_output_path(path))
        else {
            return Err(format!(
                "{label} outputs[{index}] path {} isn't a safe output path",
                py_repr(path)
            ));
        };
        outputs.push(Declared {
            root: root.to_string(),
            path: path.to_string(),
            required,
        });
    }
    let keys: BTreeSet<(&str, &str)> = outputs
        .iter()
        .map(|item| (item.root.as_str(), item.path.as_str()))
        .collect();
    if keys.len() != outputs.len() {
        return Err(format!("{label} declares one output twice"));
    }
    Ok(sorted_declared(outputs))
}

/// This generation's declaration, or `None` when nobody declared.
///
/// An empty list is a different answer: somebody said this slot produces
/// no outputs beyond its commits.
fn load_declaration(record: &SlotOutputs) -> Result<Option<Vec<Declared>>> {
    // Only this generation's file answers. An advance that continues
    // the work carries the records across explicitly
    // (`prepare_carry`), while recycle deliberately doesn't, and
    // filenames alone can't tell those apart: inferring a carry here
    // stranded a recycled slot on its predecessor's identity.
    let Some(document) = read_record(&record.declaration_path(), "output declaration")? else {
        return Ok(None);
    };
    check_identity(&document, record, "output declaration", DECLARATION_SCHEMA)?;
    Ok(Some(declared_from(
        document.get("outputs"),
        "output declaration",
    )?))
}

fn load_receipt(record: &SlotOutputs) -> Result<Option<serde_json::Map<String, Value>>> {
    let Some(document) = read_record(&record.receipt_path(), "output receipt")? else {
        return Ok(None);
    };
    check_identity(&document, record, "output receipt", RECEIPT_SCHEMA)?;
    match document.get("declaration_sha256").and_then(Value::as_str) {
        Some(digest) if is_hash(digest) => {}
        _ => return Err("the output receipt names no declaration hash".to_string()),
    }
    if !matches!(document.get("collected_at"), Some(Value::String(_))) {
        return Err("the output receipt names no collection time".to_string());
    }
    Ok(Some(document))
}

/// One receipt entry, kept whole so the check can name its bytes.
struct ReceiptEntry {
    required: bool,
    bytes: u64,
    sha256: String,
    key: String,
}

#[allow(clippy::type_complexity)]
fn receipt_entries(
    receipt: &serde_json::Map<String, Value>,
) -> Result<(
    BTreeMap<(String, String), ReceiptEntry>,
    BTreeSet<(String, String)>,
)> {
    let mut entries: BTreeMap<(String, String), ReceiptEntry> = BTreeMap::new();
    let raw = receipt.get("outputs").and_then(Value::as_array);
    let Some(raw) = raw.filter(|items| items.len() <= MAX_OUTPUTS) else {
        return Err("the output receipt's outputs aren't a bounded list".to_string());
    };
    for (index, entry) in raw.iter().enumerate() {
        let Some(entry) = entry.as_object().filter(|entry| {
            exact_entry_keys(
                entry,
                &[
                    "root", "path", "required", "sha256", "bytes", "key", "existed",
                ],
            )
        }) else {
            return Err(format!(
                "the output receipt's outputs[{index}] has the wrong fields"
            ));
        };
        // Bytes are an int and never a bool or a float, as in Python.
        let size = match &entry["bytes"] {
            Value::Number(number) => number.as_u64(),
            _ => None,
        };
        let valid = match (
            entry["root"].as_str(),
            entry["path"].as_str(),
            entry["sha256"].as_str(),
            size,
        ) {
            (Some(root), Some(path), Some(sha256), Some(size))
                if safe_output_path(path)
                    && entry["required"].is_boolean()
                    && is_hash(sha256)
                    && entry["key"].as_str() == Some(content_key(sha256).as_str())
                    && entry["existed"].is_boolean() =>
            {
                Some((root.to_string(), path.to_string(), sha256.to_string(), size))
            }
            _ => None,
        };
        let Some((root, path, sha256, size)) = valid else {
            return Err(format!(
                "the output receipt's outputs[{index}] doesn't name valid content"
            ));
        };
        let key = content_key(&sha256);
        if entries
            .insert(
                (root, path),
                ReceiptEntry {
                    required: entry["required"].as_bool().unwrap_or(false),
                    bytes: size,
                    sha256,
                    key,
                },
            )
            .is_some()
        {
            return Err("the output receipt names one output twice".to_string());
        }
    }
    let mut missing: BTreeSet<(String, String)> = BTreeSet::new();
    let raw_missing = receipt.get("missing").and_then(Value::as_array);
    let Some(raw_missing) = raw_missing.filter(|items| items.len() <= MAX_OUTPUTS) else {
        return Err("the output receipt's missing list isn't bounded".to_string());
    };
    for entry in raw_missing {
        let pair = entry.as_object().and_then(|entry| {
            if !exact_entry_keys(entry, &["root", "path"]) {
                return None;
            }
            Some((
                entry["root"].as_str()?.to_string(),
                entry["path"].as_str()?.to_string(),
            ))
        });
        let Some(pair) = pair else {
            return Err("the output receipt's missing list holds a malformed entry".to_string());
        };
        if !missing.insert(pair) {
            return Err("the output receipt names one output twice".to_string());
        }
    }
    if missing.iter().any(|key| entries.contains_key(key)) {
        return Err("the output receipt calls one output both collected and missing".to_string());
    }
    Ok((entries, missing))
}

/// A no-follow descriptor for one output, or `None` when it's absent.
///
/// Every parent has to be a real directory. A symlinked output, or a
/// symlinked directory above it, could otherwise hand the gate a token
/// file or a sibling slot's work, and neither is this slot's output.
fn open_output(root: &Path, item: &Declared) -> Result<Option<std::fs::File>> {
    use rustix::fs::{openat, OFlags};
    use std::os::unix::fs::OpenOptionsExt as _;
    let info = match std::fs::symlink_metadata(root) {
        Ok(info) => info,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "output {}: its root {} can't be inspected: {}",
                item.label(),
                root.display(),
                py_os_error(&error, root)
            ))
        }
    };
    if !info.is_dir() || info.file_type().is_symlink() {
        return Err(format!(
            "output {}: its root {} isn't a real directory",
            item.label(),
            root.display()
        ));
    }
    // The descriptor walk Python takes: every component opens
    // no-follow from its held parent, so a directory swapped for a
    // symlink between a check and an open by path can't escape the
    // slot. The wording is Python's, errno rendering included.
    let mut current = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(root)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "output {}: its root {} can't be opened without following a link: {}",
                item.label(),
                root.display(),
                py_os_error(&error, root)
            ))
        }
    };
    let parts: Vec<&str> = item.path.split('/').collect();
    for part in &parts[..parts.len() - 1] {
        current = match openat(
            &current,
            *part,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY,
            rustix::fs::Mode::empty(),
        ) {
            Ok(fd) => std::fs::File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "output {} crosses {part}, which won't follow a symlink: {}",
                    item.label(),
                    py_os_error(
                        &std::io::Error::from_raw_os_error(error.raw_os_error()),
                        Path::new(part)
                    )
                ))
            }
        };
    }
    let name = parts[parts.len() - 1];
    let file = match openat(
        &current,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    ) {
        Ok(fd) => std::fs::File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => {
            return Err(format!(
                "output {} can't be opened without following a link: {}",
                item.label(),
                py_os_error(
                    &std::io::Error::from_raw_os_error(error.raw_os_error()),
                    Path::new(name)
                )
            ))
        }
    };
    match file.metadata() {
        Ok(info) if info.is_file() => Ok(Some(file)),
        _ => Err(format!("output {} isn't a regular file", item.label())),
    }
}

/// Hash one descriptor in chunks, so a large output never sits in memory.
fn hash_descriptor(mut file: std::fs::File) -> Result<(String, u64)> {
    let mut digest = Sha256::new();
    let mut size: u64 = 0;
    let mut buffer = vec![0_u8; CHUNK];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read a declared output: {error}"))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((format!("{:x}", digest.finalize()), size))
}

/// Verify one collected entry at a root that may have moved (#3344).
///
/// The post-fence recheck uses this on the fenced checkout, where the
/// declaration's own record no longer names the path. `Ok(false)` means
/// the file isn't there or isn't the bytes the receipt names.
pub(crate) fn collected_still_matches(root: &Path, entry: &CollectedEntry) -> Result<bool> {
    let item = Declared {
        root: entry.root.clone(),
        path: entry.path.clone(),
        required: entry.required,
    };
    let Some(file) = open_output(root, &item)? else {
        return Ok(false);
    };
    let (sha256, size) = hash_descriptor(file)?;
    Ok(sha256 == entry.sha256 && size == entry.bytes)
}

/// Every reason this slot's outputs aren't collected, rehashed now.
///
/// The receipt alone can't answer this. A slot whose output changed
/// after collection, or whose declaration grew since, holds bytes no
/// store has, and only reading the slot again can see that. An empty
/// problem list comes with the verified record, and it means every
/// declared output is in the store under the hash the receipt names, or
/// that the slot declared it produces none.
fn check(
    record: &SlotOutputs,
    declared: Vec<Declared>,
    roots: &BTreeMap<String, PathBuf>,
) -> Result<(Vec<Problem>, Option<CollectedRecord>)> {
    let receipt = match load_receipt(record) {
        Ok(receipt) => receipt,
        Err(detail) => return Ok((vec![problem("outputs-receipt-invalid", detail)], None)),
    };
    check_documents(record, declared, receipt, roots)
}

/// Judge one declaration and receipt against the slot's bytes now.
///
/// The documents arrive already read, so the same judgment covers the
/// current generation's files and records a reader reconstructed from a
/// carry a crash interrupted. Nothing here writes either form.
fn check_documents(
    record: &SlotOutputs,
    declared: Vec<Declared>,
    receipt: Option<serde_json::Map<String, Value>>,
    roots: &BTreeMap<String, PathBuf>,
) -> Result<(Vec<Problem>, Option<CollectedRecord>)> {
    let Some(receipt) = receipt else {
        return Ok((
            vec![problem(
                "outputs-not-collected",
                format!(
                    "slot {} declares {} output(s) and no receipt says they reached a \
                     durable store; run outputs collect",
                    record.slot,
                    declared.len()
                ),
            )],
            None,
        ));
    };
    let (entries, missing) = match receipt_entries(&receipt) {
        Ok(parsed) => parsed,
        Err(detail) => return Ok((vec![problem("outputs-receipt-invalid", detail)], None)),
    };
    for item in &declared {
        if let Some(entry) = entries.get(&(item.root.clone(), item.path.clone())) {
            if entry.required != item.required {
                return Ok((
                    vec![problem(
                        "outputs-receipt-invalid",
                        format!(
                            "the output receipt calls {} {}, which contradicts \
                             the declaration",
                            item.label(),
                            if entry.required {
                                "required"
                            } else {
                                "optional"
                            }
                        ),
                    )],
                    None,
                ));
            }
        }
    }
    let mut problems: Vec<Problem> = Vec::new();
    let digest = declaration_digest(&declared);
    if receipt["declaration_sha256"].as_str() != Some(digest.as_str()) {
        problems.push(problem(
            "outputs-declaration-changed",
            "the declaration changed after collection, so the receipt doesn't cover \
             what's declared now; collect again"
                .to_string(),
        ));
    }
    for item in &declared {
        let key = (item.root.clone(), item.path.clone());
        let Some(root) = roots.get(&item.root) else {
            problems.push(problem(
                "outputs-root-missing",
                format!(
                    "output {} names a root this slot doesn't have anymore",
                    item.label()
                ),
            ));
            continue;
        };
        let file = match open_output(root, item) {
            Ok(file) => file,
            Err(detail) => {
                problems.push(problem("outputs-unsafe", detail));
                continue;
            }
        };
        let Some(file) = file else {
            if entries.contains_key(&key) {
                problems.push(problem(
                    "outputs-vanished",
                    format!(
                        "output {} was collected and isn't in the slot anymore; the store \
                         holds it, but the slot changed after collection and somebody \
                         should say why",
                        item.label()
                    ),
                ));
            } else if item.required && missing.contains(&key) {
                problems.push(problem(
                    "outputs-not-collected",
                    format!(
                        "required output {} isn't there, and the receipt names it \
                         missing; a required output can't be missing, so produce \
                         it and collect again",
                        item.label()
                    ),
                ));
            } else if item.required || !missing.contains(&key) {
                problems.push(problem(
                    "outputs-not-collected",
                    format!(
                        "output {} isn't there and the receipt doesn't name it missing",
                        item.label()
                    ),
                ));
            }
            continue;
        };
        let (sha256, size) = hash_descriptor(file)?;
        match entries.get(&key) {
            None => problems.push(problem(
                "outputs-not-collected",
                format!(
                    "output {} is in the slot and no receipt entry covers it; collect again",
                    item.label()
                ),
            )),
            Some(entry) if entry.sha256 != sha256 || entry.bytes != size => problems.push(problem(
                "outputs-changed-since-collection",
                format!(
                    "output {} changed after collection ({} bytes became {size}), so \
                         the store holds an older version; collect again",
                    item.label(),
                    entry.bytes
                ),
            )),
            Some(_) => {}
        }
    }
    let declared_keys: BTreeSet<(String, String)> = declared
        .iter()
        .map(|item| (item.root.clone(), item.path.clone()))
        .collect();
    let named: BTreeSet<&(String, String)> = entries.keys().chain(missing.iter()).collect();
    for (root, path) in named {
        if !declared_keys.contains(&(root.clone(), path.clone())) {
            problems.push(problem(
                "outputs-receipt-undeclared",
                format!("the receipt names {root}={path}, which this slot hasn't declared"),
            ));
        }
    }
    if !problems.is_empty() {
        return Ok((problems, None));
    }
    // A clean check leaves the receipt naming exactly the declaration,
    // so the verified record walks the declaration and picks up each
    // entry's content. That keeps the order and the owed flag the
    // declaration's, not whatever order a receipt happened to use.
    let collected = CollectedRecord {
        declaration_sha256: digest,
        collected_at: receipt["collected_at"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        missing: declared
            .iter()
            .filter(|item| missing.contains(&(item.root.clone(), item.path.clone())))
            .map(|item| (item.root.clone(), item.path.clone()))
            .collect(),
        outputs: declared
            .iter()
            .filter_map(|item| {
                entries
                    .get(&(item.root.clone(), item.path.clone()))
                    .map(|entry| CollectedEntry {
                        root: item.root.clone(),
                        path: item.path.clone(),
                        required: item.required,
                        bytes: entry.bytes,
                        sha256: entry.sha256.clone(),
                        key: entry.key.clone(),
                    })
            })
            .collect(),
    };
    Ok((problems, Some(collected)))
}

/// Advances that continue a lane's work, so its output records carry.
/// `owner-transferred` also covers a same-generation rebind, but only
/// generation changes enter the history below, and a rename is the one
/// transfer that changes it.
const CARRY_ACTIONS: [&str; 4] = [
    "handoff-checkpoint-superseded",
    "handoff-superseded",
    "owner-reopened",
    "owner-transferred",
];
const RECYCLE_ACTIONS: [&str; 2] = ["slot-recycled", "slot-recycled-by-recovery"];

fn declaration_present(record: &SlotOutputs) -> bool {
    // A file that can't even be inspected still counts, as in Python,
    // so the check refuses it by name instead of calling the slot
    // undeclared.
    match std::fs::symlink_metadata(record.declaration_path()) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Whether an earlier generation left a declaration file here.
///
/// This only decides whether a reader needs the registry history at
/// all. The filename proves nothing by itself, because the history
/// still has to show whether the generation arrived by a carry or by a
/// recycle, and an unreadable directory counts as present so that
/// question doesn't get skipped.
fn earlier_declaration_present(record: &SlotOutputs) -> bool {
    let entries = match std::fs::read_dir(&record.directory) {
        Ok(entries) => entries,
        Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        name.strip_prefix("declaration.")
            .and_then(|rest| rest.strip_suffix(".json"))
            .filter(|generation| {
                !generation.is_empty() && generation.bytes().all(|byte| byte.is_ascii_digit())
            })
            .and_then(|generation| generation.parse::<i64>().ok())
            .is_some_and(|generation| generation < record.generation)
    })
}

fn snapshot_identity(
    value: &Value,
    current: &SlotOutputs,
    label: &str,
) -> Result<Option<(i64, String)>> {
    use crate::active_state::{as_int, as_mapping, as_str};
    let recorded = as_mapping(value, label)?;
    if recorded.get("slot").and_then(Value::as_str) != Some(current.slot.as_str()) {
        return Ok(None);
    }
    let null = Value::Null;
    Ok(Some((
        as_int(
            recorded.get("generation").unwrap_or(&null),
            &format!("{label}.generation"),
            1,
        )?,
        as_str(
            recorded.get("agent").unwrap_or(&null),
            &format!("{label}.agent"),
        )?
        .to_string(),
    )))
}

/// The earlier records a crash left owed to this generation, if any.
///
/// Publishing a carry only after the registry write is the right order
/// for a failed write, but a crash in that window used to leave the new
/// generation looking undeclared, and undeclared slots keep the old
/// removal rules. The event that advanced the generation is already
/// durable when the window opens, though, and its action says exactly
/// what a filename can't: a transfer, reopen or supersede continues the
/// work, while a recycle starts a lane that owes nothing. This folds
/// only the slot's current incarnation, so a reused name can't inherit
/// a removed lane's records either.
///
/// The walk goes back through consecutive carries rather than stopping
/// at the previous generation. A second advance can crash in the same
/// window before any reader runs, and the records are then two
/// generations back; a recycle, a creation or an imported baseline ends
/// the walk, since nothing before it was carried into this lane. An
/// advance this build doesn't recognise returns its reason instead of
/// guessing, because guessing "undeclared" is the failure being fixed.
#[allow(clippy::type_complexity)]
fn carry_source_from_events(
    current: &SlotOutputs,
    events: &[Value],
) -> Result<(Option<SlotOutputs>, Option<String>)> {
    use crate::active_state::{as_list, as_mapping};
    let null = Value::Null;
    let mut snapshot: Option<(i64, String)> = None;
    let mut advances: Vec<(String, (i64, String), (i64, String))> = Vec::new();
    for event in events {
        let kind = event.get("kind").and_then(Value::as_str);
        if kind == Some("state-imported") {
            let payload = as_mapping(
                event.get("payload").unwrap_or(&null),
                "state-imported payload",
            )?;
            let imported = as_mapping(
                payload.get("active").unwrap_or(&null),
                "imported active state",
            )?;
            snapshot = None;
            advances.clear();
            for value in as_list(
                imported.get("slots").unwrap_or(&null),
                "imported active state.slots",
            )? {
                let recorded = as_mapping(value, "imported active state slot")?;
                if recorded.get("slot").and_then(Value::as_str) == Some(current.slot.as_str()) {
                    snapshot = snapshot_identity(value, current, "imported active state slot")?;
                }
            }
            continue;
        }
        if kind != Some("active-state-recorded") {
            continue;
        }
        let payload = as_mapping(
            event.get("payload").unwrap_or(&null),
            "active-state-recorded payload",
        )?;
        if payload.get("slot").and_then(Value::as_str) != Some(current.slot.as_str()) {
            continue;
        }
        let Some(recorded) = payload.get("record").filter(|value| !value.is_null()) else {
            snapshot = None;
            advances.clear();
            continue;
        };
        let Some(advanced) = snapshot_identity(recorded, current, "active-state-recorded record")?
        else {
            return Ok((
                None,
                Some(format!(
                    "slot {} registry history records another slot in its place, so \
                     nobody can tell whether its declared outputs carry",
                    current.slot
                )),
            ));
        };
        match &snapshot {
            None => advances.clear(),
            Some(previous) if advanced.0 != previous.0 => advances.push((
                payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                previous.clone(),
                advanced.clone(),
            )),
            Some(_) => {}
        }
        snapshot = Some(advanced);
    }
    if snapshot.as_ref() != Some(&(current.generation, current.agent.clone())) {
        // No event log, no slot in it, or a record that's moved on since
        // the caller read it. A real carry crash can't look like any of
        // these, because the advance ensures the log and appends its
        // event before the window opens, so legacy and stale records
        // keep the rules they already had.
        return Ok((None, None));
    }
    for (action, previous, advanced) in advances.iter().rev() {
        if RECYCLE_ACTIONS.contains(&action.as_str()) {
            return Ok((None, None));
        }
        if !CARRY_ACTIONS.contains(&action.as_str()) || previous.0 >= advanced.0 {
            return Ok((
                None,
                Some(format!(
                    "slot {} generation {} arrived by {} from generation {}, which \
                     doesn't say whether its declared outputs carry; the earlier \
                     declaration stays in force until somebody reconciles it",
                    current.slot,
                    advanced.0,
                    py_repr(action),
                    previous.0
                )),
            ));
        }
        let source = SlotOutputs {
            directory: current.directory.clone(),
            machine: current.machine.clone(),
            slot: current.slot.clone(),
            generation: previous.0,
            agent: previous.1.clone(),
        };
        if declaration_present(&source) {
            return Ok((Some(source), None));
        }
    }
    Ok((None, None))
}

/// Records a crash left owed to this generation, judged and ready.
///
/// Only a missing current declaration beside an earlier one needs the
/// history, so an ordinary undeclared slot never loads the event log for
/// this. The chain is still verified whole when it does load, because an
/// unverified action can't be trusted to say whether records carry. A
/// source that can't be judged comes back as a reason rather than an
/// error, since `slot-blockers` needs it as a blocker.
fn owed_carry(
    control: &Path,
    current: &SlotOutputs,
) -> Result<(Option<JudgedCarry>, Option<String>)> {
    if declaration_present(current) || !earlier_declaration_present(current) {
        return Ok((None, None));
    }
    let events = crate::global_state::load_event_chain_filtered(
        &control.join(format!("EVENTS.{}", current.machine)),
        &current.machine,
        &["state-imported", "active-state-recorded"],
    )?;
    let (source, unresolved) = carry_source_from_events(current, &events)?;
    let Some(source) = source else {
        return Ok((None, unresolved));
    };
    match judge_carry(&source, current.clone()) {
        Ok(judged) if judged.declaration.is_some() => Ok((Some(judged), None)),
        Ok(_) => Ok((None, None)),
        Err(detail) => Ok((
            None,
            Some(format!(
                "slot {} generation {} is owed the output records of generation \
                 {}, and they can't be judged: {detail}",
                current.slot, current.generation, source.generation
            )),
        )),
    }
}

/// The roots one slot may declare outputs under, mirroring Python's
/// `_outputs_record`: its checkouts, and its build cache when it has one.
fn record_roots(cfg: &Cfg, record: &Value) -> Result<BTreeMap<String, PathBuf>> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    for checkout in record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if name == BUILD_CACHE_ROOT {
            return Err(format!(
                "slot {slot} has a checkout named {}, which outputs reserve for the \
                 build cache; rename the checkout",
                py_repr(BUILD_CACHE_ROOT)
            ));
        }
        roots.insert(
            name.to_string(),
            crate::finish_write::stored_path(
                cfg,
                checkout
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "checkout path",
            )?,
        );
    }
    if let Some(cache) = cfg.slot_build_cache_root(slot) {
        roots.insert(BUILD_CACHE_ROOT.to_string(), cache);
    }
    Ok(roots)
}

/// Judge one record's declared outputs now (#3344).
///
/// A validate slot and a slot nobody declared outputs for both come
/// back legacy, and the caller keeps whatever rules it already had. A
/// missing current file isn't quite that answer on its own, though,
/// since a crash between a carry's registry write and its publication
/// leaves exactly that shape, so the gate reconstructs those records
/// from the durable advance and judges them in memory. A malformed
/// declaration is a problem named like any other, since a declaration
/// nobody can read proves nothing about the slot's work. Roots resolve
/// only once a declaration exists, so a legacy slot with a checkout
/// named like the build cache doesn't start refusing here.
///
/// The undeclared path costs three stats of the current file and one
/// listing attempt of a directory that usually isn't there; the
/// repeated stat is deliberate, since a declaration can land while
/// the history is being read. It loads no event history, resolves no
/// roots, hashes nothing and builds no ignored inventory, so removal
/// keeps exactly the work it had apart from those probes and the
/// outputs lock an advance takes on purpose.
pub(crate) fn gate(cfg: &Cfg, record: &Value) -> Result<Gate> {
    if record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        != "agent"
    {
        return Ok(Gate::Legacy);
    }
    let text = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let outputs = slot_outputs(
        &cfg.control,
        &text("machine"),
        &text("slot"),
        record
            .get("generation")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        &text("agent"),
    );
    let (problems, collected) = match load_declaration(&outputs) {
        Ok(Some(declared)) => check(&outputs, declared, &record_roots(cfg, record)?)?,
        Ok(None) => {
            let (judged, unresolved) = owed_carry(&cfg.control, &outputs)?;
            if let Some(detail) = unresolved {
                return Ok(Gate::Blocked(vec![problem(
                    "outputs-carry-incomplete",
                    detail,
                )]));
            }
            match judged {
                Some(judged) => judged.check(&record_roots(cfg, record)?)?,
                // A declaration may have landed while the history was
                // being read, so ask the current file once more before
                // calling the slot legacy.
                None => match load_declaration(&outputs) {
                    Ok(Some(declared)) => check(&outputs, declared, &record_roots(cfg, record)?)?,
                    Ok(None) => return Ok(Gate::Legacy),
                    Err(detail) => {
                        return Ok(Gate::Blocked(vec![problem(
                            "outputs-declaration-invalid",
                            detail,
                        )]))
                    }
                },
            }
        }
        Err(detail) => {
            return Ok(Gate::Blocked(vec![problem(
                "outputs-declaration-invalid",
                detail,
            )]))
        }
    };
    match collected {
        Some(collected) => Ok(Gate::Verified(collected)),
        None => Ok(Gate::Blocked(problems)),
    }
}

/// The refusal body both editions share, with the caller's state.
///
/// Exit codes and prefixes stay each edition's own; everything after
/// them reads the same, so a coordinator's remedy doesn't change with
/// the binary that happened to refuse.
pub(crate) fn refusal(slot: &str, problems: &[Problem], state: &str) -> String {
    format!(
        "slot {slot} declared outputs aren't collected and current: {}. state: \
         REFUSED -- {state}. remedy: collect the declared outputs again with \
         'wrkslots outputs collect {slot} --store-plugin PLUGIN', then rerun",
        problems
            .iter()
            .map(|item| format!("{}: {}", item.kind, item.detail))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

/// The verified record a mutation needs, or the shared refusal.
///
/// `None` is the legacy answer. `Some` carries a declaration whose
/// receipt the check just rehashed, `--none` included.
pub(crate) fn require_collected(
    cfg: &Cfg,
    record: &Value,
    state: &str,
) -> Result<Option<CollectedRecord>> {
    match gate(cfg, record)? {
        Gate::Legacy => Ok(None),
        Gate::Verified(collected) => Ok(Some(collected)),
        Gate::Blocked(problems) => Err(refusal(
            record
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            &problems,
            state,
        )),
    }
}

/// Drop the exact collected triples out of one ignored inventory.
///
/// Exact means path, bytes, and sha256 together. A file at a declared
/// path holding other bytes isn't the collected output, and an
/// undeclared sibling inside a collapsed ignored directory keeps
/// today's rules, which is why this never looks at status line text.
pub(crate) fn without_collected<T>(
    files: Vec<T>,
    collected: &[CollectedEntry],
    triple: impl Fn(&T) -> (String, u64, String),
) -> Vec<T> {
    if collected.is_empty() {
        return files;
    }
    let triples: BTreeSet<(String, u64, String)> =
        collected.iter().map(CollectedEntry::triple).collect();
    files
        .into_iter()
        .filter(|item| !triples.contains(&triple(item)))
        .collect()
}

/// One checkout's collected entries, or `None` when it holds none.
///
/// A checkout with no collected entries keeps the legacy judgment
/// exactly, whatever the slot's build cache declared.
pub(crate) fn entries_for_checkout(
    collected: Option<&CollectedRecord>,
    root: &str,
) -> Option<Vec<CollectedEntry>> {
    let entries = collected?.entries_for(root);
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

/// Whether one recorded triple is a collected output, exactly.
pub(crate) fn is_collected(triple: &(String, u64, String), collected: &[CollectedEntry]) -> bool {
    collected.iter().any(|entry| &entry.triple() == triple)
}

fn exact_keys(raw: &serde_json::Map<String, Value>, required: &[&str], label: &str) -> Result<()> {
    crate::active_state::exact_keys(raw, required, &[], label)
}

fn collected_entry_from(value: &Value, label: &str) -> Result<CollectedEntry> {
    use crate::active_state::{as_int, as_mapping, as_str};
    let entry = as_mapping(value, label)?;
    exact_keys(
        entry,
        &["root", "path", "required", "bytes", "sha256", "key"],
        label,
    )?;
    let root = as_str(&entry["root"], &format!("{label}.root"))?;
    let path = as_str(&entry["path"], &format!("{label}.path"))?;
    if root.is_empty() || !safe_output_path(path) {
        return Err(format!("{label} doesn't name a safe output path"));
    }
    let Some(required) = entry["required"].as_bool() else {
        return Err(format!("{label}.required must be a boolean"));
    };
    let bytes = as_int(&entry["bytes"], &format!("{label}.bytes"), 0)?;
    let sha256 = as_str(&entry["sha256"], &format!("{label}.sha256"))?;
    if !is_hash(sha256) {
        return Err(format!("{label} holds an invalid sha256: {sha256:?}"));
    }
    let key = as_str(&entry["key"], &format!("{label}.key"))?;
    if key != content_key(sha256) {
        return Err(format!(
            "{label}.key isn't the content key of its sha256: {key:?}"
        ));
    }
    Ok(CollectedEntry {
        root: root.to_string(),
        path: path.to_string(),
        required,
        bytes: bytes as u64,
        sha256: sha256.to_string(),
        key: key.to_string(),
    })
}

/// The collected entries a salvage receipt journaled, strictly read.
///
/// A receipt that had no collected outputs for its checkout carries no
/// field at all, which stays an empty answer rather than an error.
pub(crate) fn collected_entries_from(
    value: Option<&Value>,
    label: &str,
) -> Result<Vec<CollectedEntry>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items = crate::active_state::as_list(value, label)?;
    if items.len() > MAX_OUTPUTS {
        return Err(format!("{label} holds more than {MAX_OUTPUTS} outputs"));
    }
    let mut entries: Vec<CollectedEntry> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let entry = collected_entry_from(item, &format!("{label}[{index}]"))?;
        if entries
            .iter()
            .any(|held| held.root == entry.root && held.path == entry.path)
        {
            return Err(format!("{label} names one output twice"));
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// The handoff's `collected_outputs`, judged strictly (#3344, level 4).
///
/// Both Rust validators call this one function, so the observer and the
/// reader can't drift apart on what a collected record may hold: exact
/// keys, hex digests, the content key of each sha256, safe paths, a
/// bounded pair of lists, and no output named twice or on both sides.
pub(crate) fn validate_collected_outputs(value: &Value, label: &str) -> Result<()> {
    use crate::active_state::{as_list, as_mapping, as_str};
    let field = format!("{label}.collected_outputs");
    let raw = as_mapping(value, &field)?;
    exact_keys(
        raw,
        &["declaration_sha256", "collected_at", "missing", "outputs"],
        &field,
    )?;
    let digest = as_str(
        &raw["declaration_sha256"],
        &format!("{field}.declaration_sha256"),
    )?;
    if !is_hash(digest) {
        return Err(format!(
            "{field}.declaration_sha256 holds an invalid sha256"
        ));
    }
    as_str(&raw["collected_at"], &format!("{field}.collected_at"))?;
    let missing = as_list(&raw["missing"], &format!("{field}.missing"))?;
    let outputs = as_list(&raw["outputs"], &format!("{field}.outputs"))?;
    if missing.len() + outputs.len() > MAX_OUTPUTS {
        return Err(format!(
            "{field} holds more than {MAX_OUTPUTS} outputs across its lists"
        ));
    }
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for (index, item) in missing.iter().enumerate() {
        let entry_label = format!("{field}.missing[{index}]");
        let entry = as_mapping(item, &entry_label)?;
        exact_keys(entry, &["root", "path"], &entry_label)?;
        let root = as_str(&entry["root"], &format!("{entry_label}.root"))?;
        let path = as_str(&entry["path"], &format!("{entry_label}.path"))?;
        if root.is_empty() || !safe_output_path(path) {
            return Err(format!("{entry_label} doesn't name a safe output path"));
        }
        if !seen.insert((root.to_string(), path.to_string())) {
            return Err(format!("{field} names one output twice"));
        }
    }
    for (index, item) in outputs.iter().enumerate() {
        let entry = collected_entry_from(item, &format!("{field}.outputs[{index}]"))?;
        if !seen.insert((entry.root.clone(), entry.path.clone())) {
            return Err(format!(
                "{field} names one output twice, or as both collected and missing"
            ));
        }
    }
    Ok(())
}

/// One generation's output records, ready to cross an advance, with
/// the outputs lock held across the registry write.
///
/// The documents are judged before that write and published only
/// after it (`write`), so a malformed record refuses the advance with
/// nothing changed, and a failed registry write never strands a
/// declaration for a generation that didn't happen. The lock is the
/// same `.lock` flock Python's declare and collect take, so a
/// declaration can't land in between under either generation's name.
pub(crate) struct PreparedCarry {
    _lock: std::fs::File,
    judged: JudgedCarry,
}

/// One carry's judged documents, without the lock an advance holds.
///
/// A reader reconstructing a crash-interrupted carry needs the same
/// documents, but it mustn't take the outputs lock or publish anything:
/// `slot-blockers` promises to change nothing.
struct JudgedCarry {
    new: SlotOutputs,
    declaration: Option<Value>,
    receipt: Option<Value>,
}

impl JudgedCarry {
    fn check(
        &self,
        roots: &BTreeMap<String, PathBuf>,
    ) -> Result<(Vec<Problem>, Option<CollectedRecord>)> {
        let declaration = self
            .declaration
            .as_ref()
            .expect("an owed carry holds a declaration");
        let declared = declared_from(declaration.get("outputs"), "output declaration")?;
        let receipt = match &self.receipt {
            Some(Value::Object(receipt)) => Some(receipt.clone()),
            _ => None,
        };
        check_documents(&self.new, declared, receipt, roots)
    }

    /// Publish the carried records for the durable generation.
    fn write(&self) -> Result<()> {
        let publish = |path: &Path, document: &Option<Value>| -> Result<()> {
            match document {
                Some(document) => {
                    // A symlink planted for a generation that hadn't
                    // happened yet doesn't get to aim the write; the
                    // atomic writer refuses one outright.
                    if path
                        .symlink_metadata()
                        .map(|info| info.file_type().is_symlink())
                        .unwrap_or(false)
                    {
                        std::fs::remove_file(path).map_err(|error| error.to_string())?;
                    }
                    crate::ensure_states::atomic_write_json(path, document)
                }
                None => match std::fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error.to_string()),
                },
            }
        };
        // Nothing crosses when there's no declaration, and a file
        // planted for the new generation doesn't get to govern it:
        // both answers fall out of publishing `None` as an absence.
        publish(&self.new.declaration_path(), &self.declaration)
            .and_then(|()| publish(&self.new.receipt_path(), &self.receipt))
            .map_err(|detail| {
                format!(
                    "slot {} generation {} is durable, but its outputs couldn't \
                     carry there: {detail}; the old generation's records are \
                     still on disk",
                    self.new.slot, self.new.generation
                )
            })
    }
}

impl PreparedCarry {
    pub(crate) fn write(self) -> Result<()> {
        self.judged.write()
    }
}

/// Judge the records an advance that continues the work carries.
///
/// The declaration and its receipt travel together, rewritten under
/// the continuing identity, because a collected lane shouldn't have
/// to collect again after a transfer or a checkpoint. Recycle never
/// calls this: its new lane starts undeclared. An identity that
/// doesn't match the old record refuses here, which is what stops a
/// forged declaration from crossing under a new agent's name.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_carry(
    control: &Path,
    machine: &str,
    slot: &str,
    old_generation: i64,
    old_agent: &str,
    new_generation: i64,
    new_agent: &str,
) -> Result<PreparedCarry> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let old = slot_outputs(control, machine, slot, old_generation, old_agent);
    let new = slot_outputs(control, machine, slot, new_generation, new_agent);
    let judged = |detail: String| {
        format!("slot {slot} outputs can't carry to generation {new_generation}: {detail}")
    };
    std::fs::create_dir_all(&old.directory).map_err(|error| judged(error.to_string()))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(old.directory.join(".lock"))
        .map_err(|error| judged(error.to_string()))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|error| judged(error.to_string()))?;
    // An earlier crash may have left this generation's own carry
    // unpublished. Finishing it first, under the lock this advance
    // already holds, keeps the advance from carrying an absence forward
    // as though nobody had declared.
    let (owed, unresolved) = owed_carry(control, &old)?;
    if let Some(detail) = unresolved {
        return Err(detail);
    }
    if let Some(owed) = owed {
        owed.write()?;
    }
    Ok(PreparedCarry {
        _lock: lock,
        judged: judge_carry(&old, new)?,
    })
}

fn judge_carry(old: &SlotOutputs, new: SlotOutputs) -> Result<JudgedCarry> {
    let judged = |detail: String| {
        format!(
            "slot {} outputs can't carry to generation {}: {detail}",
            new.slot, new.generation
        )
    };
    let Some(document) =
        read_record(&old.declaration_path(), "output declaration").map_err(&judged)?
    else {
        return Ok(JudgedCarry {
            new,
            declaration: None,
            receipt: None,
        });
    };
    check_identity(&document, old, "output declaration", DECLARATION_SCHEMA).map_err(&judged)?;
    let declared = declared_from(document.get("outputs"), "output declaration").map_err(&judged)?;
    let receipt = match load_receipt(old).map_err(&judged)? {
        Some(mut receipt) => {
            receipt_entries(&receipt).map_err(&judged)?;
            receipt.insert("machine".into(), json!(new.machine));
            receipt.insert("slot".into(), json!(new.slot));
            receipt.insert("generation".into(), json!(new.generation));
            receipt.insert("agent".into(), json!(new.agent));
            Some(Value::Object(receipt))
        }
        None => None,
    };
    Ok(JudgedCarry {
        declaration: Some(json!({
            "schema": DECLARATION_SCHEMA,
            "machine": new.machine,
            "slot": new.slot,
            "generation": new.generation,
            "agent": new.agent,
            "outputs": declared.iter().map(|item| json!({
                "root": item.root, "path": item.path, "required": item.required,
            })).collect::<Vec<_>>(),
        })),
        receipt,
        new,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(root: &str, path: &str, required: bool) -> Declared {
        Declared {
            root: root.to_string(),
            path: path.to_string(),
            required,
        }
    }

    #[test]
    fn declaration_digest_matches_the_python_spelling() {
        // The values Python's outputs.declaration_digest produced for
        // these declarations (#3344): the NUL-joined lines and the
        // schema prefix are load-bearing, since a receipt one edition
        // collected has to verify in the other.
        assert_eq!(
            declaration_digest(&[]),
            "21787a31bc043212d96c345e35b0613e4d1d4e7409624df3e02ce62b2465c2a8"
        );
        assert_eq!(
            declaration_digest(&[declared("repo", "out/report.json", true)]),
            "8ef51e3e92e50e9c6bda2d2d5e19a617cf2eb043b173564577189e269835f845"
        );
        assert_eq!(
            declaration_digest(&[
                declared("build-cache", "a.bin", false),
                declared("repo", "out/r.json", true),
            ]),
            "8facca48593249c7baadd9add0c023ff3c970e05bd9744dd6667c534f30a71f4"
        );
        assert_eq!(
            content_key(&"ab".repeat(32)),
            format!("objects/sha256/ab/{}", "ab".repeat(32))
        );
    }

    #[test]
    fn safe_output_path_keeps_python_bounds() {
        for path in ["out/report.json", "a", "deep/nested/file.bin"] {
            assert!(safe_output_path(path), "{path}");
        }
        for path in [
            "",
            "/etc/passwd",
            "../escape",
            "out/../escape",
            "out//gap",
            "out/./gap",
            ".git/config",
            "out/.git/config",
            "out\\report",
            "HANDOFF.md",
            "out/HANDOFF-notes.txt",
            "out/\u{1f}control",
            "out/\u{7f}delete",
        ] {
            assert!(!safe_output_path(path), "{path:?}");
        }
        assert!(safe_output_path(&"a".repeat(255)));
        assert!(!safe_output_path(&"a".repeat(256)));
        // Characters, not bytes: Python's len counts these as one each.
        assert!(safe_output_path(&"é".repeat(255)));
        assert!(safe_output_path(&format!(
            "{}/{}",
            "a".repeat(255),
            "b".repeat(255)
        )));
        assert!(!safe_output_path(&format!(
            "{}/{}/c",
            "a".repeat(255),
            "b".repeat(255)
        )));
    }

    #[test]
    fn refusal_body_is_the_shared_spelling() {
        let problems = vec![
            problem("outputs-not-collected", "one".to_string()),
            problem("outputs-vanished", "two".to_string()),
        ];
        assert_eq!(
            refusal("slot-a", &problems, "nothing was removed"),
            "slot slot-a declared outputs aren't collected and current: \
             outputs-not-collected: one; outputs-vanished: two. state: REFUSED -- \
             nothing was removed. remedy: collect the declared outputs again with \
             'wrkslots outputs collect slot-a --store-plugin PLUGIN', then rerun"
        );
    }

    fn collected_value() -> Value {
        let sha256 = "ab".repeat(32);
        json!({
            "declaration_sha256": "cd".repeat(32),
            "collected_at": "2026-12-20T00:00:00Z",
            "missing": [{"root": "repo", "path": "out/maybe.json"}],
            "outputs": [{
                "root": "repo", "path": "out/report.json", "required": true,
                "bytes": 7, "sha256": sha256, "key": content_key(&sha256),
            }],
        })
    }

    #[test]
    fn collected_outputs_validation_is_strict() {
        assert!(validate_collected_outputs(&collected_value(), "handoff").is_ok());
        let empty = json!({
            "declaration_sha256": "cd".repeat(32),
            "collected_at": "2026-12-20T00:00:00Z",
            "missing": [], "outputs": [],
        });
        assert!(validate_collected_outputs(&empty, "handoff").is_ok());
        let mut cases: Vec<Value> = Vec::new();
        let mut extra = collected_value();
        extra["surprise"] = json!(1);
        cases.push(extra);
        let mut bad_digest = collected_value();
        bad_digest["declaration_sha256"] = json!("nope");
        cases.push(bad_digest);
        let mut bad_key = collected_value();
        bad_key["outputs"][0]["key"] = json!("objects/sha256/ab/other");
        cases.push(bad_key);
        let mut unsafe_path = collected_value();
        unsafe_path["outputs"][0]["path"] = json!("../escape");
        cases.push(unsafe_path);
        let mut negative = collected_value();
        negative["outputs"][0]["bytes"] = json!(-1);
        cases.push(negative);
        let mut float_bytes = collected_value();
        float_bytes["outputs"][0]["bytes"] = json!(7.0);
        cases.push(float_bytes);
        let mut overlap = collected_value();
        overlap["missing"] = json!([{"root": "repo", "path": "out/report.json"}]);
        cases.push(overlap);
        let mut duplicate = collected_value();
        let entry = duplicate["outputs"][0].clone();
        duplicate["outputs"] = json!([entry.clone(), entry]);
        cases.push(duplicate);
        let mut over_cap = collected_value();
        over_cap["missing"] = (0..64)
            .map(|index| json!({"root": "repo", "path": format!("out/{index}.json")}))
            .collect::<Vec<_>>()
            .into();
        cases.push(over_cap);
        let mut entry_extra = collected_value();
        entry_extra["outputs"][0]["existed"] = json!(false);
        cases.push(entry_extra);
        for case in cases {
            assert!(
                validate_collected_outputs(&case, "handoff").is_err(),
                "{case}"
            );
        }
    }

    #[test]
    fn check_names_every_problem_kind() {
        // One disposable control directory, judged through the same
        // check finish and remove call, with the declaration and the
        // receipt written the way Python writes them.
        let base = std::env::temp_dir().join(format!(
            "wrkslots-outputs-check-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let control = base.join("control");
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("out")).unwrap();
        let record = slot_outputs(&control, "node-a", "slot-a", 1, "agent-a");
        std::fs::create_dir_all(&record.directory).unwrap();
        let roots = BTreeMap::from([("repo".to_string(), repo.clone())]);
        let write = |path: &Path, value: &Value| {
            std::fs::write(path, serde_json::to_string(value).unwrap()).unwrap();
        };
        let declaration = |outputs: Value| {
            json!({
                "schema": DECLARATION_SCHEMA, "machine": "node-a", "slot": "slot-a",
                "generation": 1, "agent": "agent-a", "outputs": outputs,
            })
        };
        let kinds =
            |problems: &[Problem]| problems.iter().map(|item| item.kind).collect::<Vec<_>>();

        // No receipt at all, then --none with a receipt.
        let one = vec![declared("repo", "out/report.json", true)];
        write(
            &record.declaration_path(),
            &declaration(json!([{"root": "repo", "path": "out/report.json", "required": true}])),
        );
        let (problems, collected) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-not-collected"]);
        assert!(problems[0].detail.contains("declares 1 output(s)"));
        assert!(collected.is_none());

        std::fs::write(repo.join("out/report.json"), b"report\n").unwrap();
        let sha256 = format!("{:x}", Sha256::digest(b"report\n"));
        let receipt = |digest: &str, outputs: Value, missing: Value| {
            json!({
                "schema": RECEIPT_SCHEMA, "machine": "node-a", "slot": "slot-a",
                "generation": 1, "agent": "agent-a",
                "collected_at": "2026-12-20T00:00:00Z",
                "declaration_sha256": digest,
                "outputs": outputs, "missing": missing,
            })
        };
        let entry = json!({
            "root": "repo", "path": "out/report.json", "required": true,
            "sha256": sha256, "bytes": 7, "key": content_key(&sha256), "existed": false,
        });
        write(
            &record.receipt_path(),
            &receipt(&declaration_digest(&one), json!([entry.clone()]), json!([])),
        );
        let (problems, collected) = check(&record, one.clone(), &roots).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let collected = collected.expect("verified");
        assert_eq!(collected.outputs[0].bytes, 7);
        assert_eq!(
            collected.to_value()["outputs"][0]["key"],
            content_key(&sha256)
        );

        // Changed bytes, a vanished file, and a symlink in its place.
        std::fs::write(repo.join("out/report.json"), b"newer report\n").unwrap();
        let (problems, _) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-changed-since-collection"]);
        assert!(problems[0].detail.contains("(7 bytes became 13)"));
        std::fs::remove_file(repo.join("out/report.json")).unwrap();
        let (problems, _) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-vanished"]);
        std::os::unix::fs::symlink("/etc/hostname", repo.join("out/report.json")).unwrap();
        let (problems, _) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-unsafe"]);
        std::fs::remove_file(repo.join("out/report.json")).unwrap();
        std::fs::write(repo.join("out/report.json"), b"report\n").unwrap();

        // A grown declaration, a receipt naming an undeclared output,
        // a root the slot doesn't have, and a malformed receipt.
        write(
            &record.receipt_path(),
            &receipt(&"0".repeat(64), json!([entry.clone()]), json!([])),
        );
        let (problems, _) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-declaration-changed"]);
        let mut stray = entry.clone();
        stray["path"] = json!("out/stray.json");
        write(
            &record.receipt_path(),
            &receipt(
                &declaration_digest(&one),
                json!([entry.clone(), stray]),
                json!([]),
            ),
        );
        let (problems, _) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-receipt-undeclared"]);
        let gone = vec![declared("gone", "out/report.json", true)];
        write(
            &record.receipt_path(),
            &receipt(&declaration_digest(&gone), json!([]), json!([])),
        );
        let (problems, _) = check(&record, gone, &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-root-missing"]);
        std::fs::write(record.receipt_path(), b"not json").unwrap();
        let (problems, _) = check(&record, one.clone(), &roots).unwrap();
        assert_eq!(kinds(&problems), ["outputs-receipt-invalid"]);

        // A declaration from another generation refuses by name, and a
        // duplicate key keeps Python's last value.
        let mut foreign = declaration(json!([]));
        foreign["generation"] = json!(2);
        write(&record.declaration_path(), &foreign);
        let detail = load_declaration(&record).unwrap_err();
        assert!(detail.contains("names generation 2, not 1"), "{detail}");
        std::fs::write(
            record.declaration_path(),
            format!(
                "{{\"schema\": \"{DECLARATION_SCHEMA}\", \"machine\": \"node-a\", \
                 \"slot\": \"slot-a\", \"generation\": 1, \"agent\": \"agent-a\", \
                 \"outputs\": [{{\"root\": \"repo\", \"path\": \"x\", \"required\": true}}], \
                 \"outputs\": []}}"
            ),
        )
        .unwrap();
        assert_eq!(load_declaration(&record).unwrap(), Some(Vec::new()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn earlier_generations_prove_nothing_and_carries_travel() {
        let base = std::env::temp_dir().join(format!(
            "wrkslots-outputs-carry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let control = base.join("control");
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("out")).unwrap();
        let roots = BTreeMap::from([("repo".to_string(), repo.clone())]);
        let old = slot_outputs(&control, "node-a", "slot-a", 1, "agent-a");
        let new = slot_outputs(&control, "node-a", "slot-a", 2, "agent-b");
        std::fs::create_dir_all(&old.directory).unwrap();
        let write = |path: &Path, value: &Value| {
            std::fs::write(path, serde_json::to_string(value).unwrap()).unwrap();
        };
        let declaration = |generation: i64, agent: &str, outputs: Value| {
            json!({
                "schema": DECLARATION_SCHEMA, "machine": "node-a", "slot": "slot-a",
                "generation": generation, "agent": agent, "outputs": outputs,
            })
        };
        // A forged predecessor neither governs the new lane nor crosses
        // a carry under its name.
        write(
            &old.declaration_path(),
            &declaration(
                1,
                "mallory",
                json!([{"root": "repo", "path": "out/report.json", "required": true}]),
            ),
        );
        assert_eq!(load_declaration(&new).unwrap(), None);
        let detail = prepare_carry(&control, "node-a", "slot-a", 1, "agent-a", 2, "agent-b")
            .err()
            .expect("forged carry refuses");
        assert!(detail.contains("mallory"), "{detail}");
        assert!(!new.declaration_path().exists());

        // An honest collected --none travels whole, and only once the
        // caller publishes it after its registry write.
        write(
            &old.declaration_path(),
            &declaration(1, "agent-a", json!([])),
        );
        write(
            &old.receipt_path(),
            &json!({
                "schema": RECEIPT_SCHEMA, "machine": "node-a", "slot": "slot-a",
                "generation": 1, "agent": "agent-a",
                "collected_at": "2026-12-20T00:00:00Z",
                "declaration_sha256": declaration_digest(&[]),
                "outputs": [], "missing": [],
            }),
        );
        let carry =
            prepare_carry(&control, "node-a", "slot-a", 1, "agent-a", 2, "agent-b").unwrap();
        assert!(!new.declaration_path().exists());
        carry.write().unwrap();
        let (problems, collected) = check(&new, Vec::new(), &roots).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert!(collected.is_some());

        // Duplicate missing entries don't collapse, a required output
        // named missing says so, and a receipt can't contradict the
        // declaration about what's owed.
        let one = vec![declared("repo", "out/report.json", true)];
        let receipt = |outputs: Value, missing: Value| {
            json!({
                "schema": RECEIPT_SCHEMA, "machine": "node-a", "slot": "slot-a",
                "generation": 2, "agent": "agent-b",
                "collected_at": "2026-12-20T00:00:00Z",
                "declaration_sha256": declaration_digest(&one),
                "outputs": outputs, "missing": missing,
            })
        };
        let missing = json!({"root": "repo", "path": "out/report.json"});
        write(
            &new.receipt_path(),
            &receipt(json!([]), json!([missing.clone(), missing.clone()])),
        );
        let (problems, _) = check(&new, one.clone(), &roots).unwrap();
        assert_eq!(problems[0].kind, "outputs-receipt-invalid");
        assert!(problems[0].detail.contains("twice"), "{:?}", problems[0]);
        write(&new.receipt_path(), &receipt(json!([]), json!([missing])));
        let (problems, _) = check(&new, one.clone(), &roots).unwrap();
        assert!(
            problems[0].detail.contains("the receipt names it missing"),
            "{:?}",
            problems[0]
        );
        let sha256 = "a".repeat(64);
        write(
            &new.receipt_path(),
            &receipt(
                json!([{
                    "root": "repo", "path": "out/report.json", "required": false,
                    "sha256": sha256, "bytes": 1, "key": content_key(&sha256),
                    "existed": false,
                }]),
                json!([]),
            ),
        );
        let (problems, _) = check(&new, one, &roots).unwrap();
        assert!(
            problems[0].detail.contains("contradicts the declaration"),
            "{:?}",
            problems[0]
        );

        // The descriptor walk speaks Python's words for a symlinked
        // parent and an unreadable root.
        std::fs::remove_dir(repo.join("out")).unwrap();
        std::os::unix::fs::symlink(&base, repo.join("out")).unwrap();
        let detail = open_output(&repo, &declared("repo", "out/report.json", true)).unwrap_err();
        assert!(
            detail.starts_with(
                "output repo=out/report.json crosses out, which won't follow a symlink: [Errno "
            ),
            "{detail}"
        );
        let locked = base.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let detail = open_output(&locked, &declared("repo", "x", true)).unwrap_err();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                detail.contains("can't be opened without following a link"),
                "{detail}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn carry_history_tells_a_crash_from_a_recycle() {
        let base = std::env::temp_dir().join(format!(
            "wrkslots-outputs-history-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let control = base.join("control");
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("out")).unwrap();
        std::fs::write(repo.join("out/report.json"), b"report\n").unwrap();
        let roots = BTreeMap::from([("repo".to_string(), repo)]);
        let old = slot_outputs(&control, "node-a", "slot-a", 1, "agent-a");
        let current = slot_outputs(&control, "node-a", "slot-a", 3, "agent-c");
        std::fs::create_dir_all(&old.directory).unwrap();
        let one = vec![declared("repo", "out/report.json", true)];
        let sha256 = format!("{:x}", Sha256::digest(b"report\n"));
        for (path, value) in [
            (
                old.declaration_path(),
                json!({
                    "schema": DECLARATION_SCHEMA, "machine": "node-a", "slot": "slot-a",
                    "generation": 1, "agent": "agent-a",
                    "outputs": [{"root": "repo", "path": "out/report.json", "required": true}],
                }),
            ),
            (
                old.receipt_path(),
                json!({
                    "schema": RECEIPT_SCHEMA, "machine": "node-a", "slot": "slot-a",
                    "generation": 1, "agent": "agent-a",
                    "collected_at": "2026-12-20T00:00:00Z",
                    "declaration_sha256": declaration_digest(&one),
                    "outputs": [{
                        "root": "repo", "path": "out/report.json", "required": true,
                        "sha256": sha256, "bytes": 7, "key": content_key(&sha256),
                        "existed": false,
                    }],
                    "missing": [],
                }),
            ),
        ] {
            std::fs::write(path, serde_json::to_string(&value).unwrap()).unwrap();
        }
        let event = |action: &str, generation: i64, agent: &str| {
            json!({
                "kind": "active-state-recorded",
                "payload": {
                    "action": action, "slot": "slot-a",
                    "record": {"slot": "slot-a", "generation": generation, "agent": agent},
                },
            })
        };
        let created = event("slot-created", 1, "agent-a");

        // Two carries crashed before publishing, so the records are two
        // generations back and they still verify in memory, unwritten.
        let (source, unresolved) = carry_source_from_events(
            &current,
            &[
                created.clone(),
                event("owner-transferred", 2, "agent-b"),
                event("handoff-checkpoint-superseded", 3, "agent-c"),
            ],
        )
        .unwrap();
        assert!(unresolved.is_none());
        let source = source.expect("the owed records");
        assert_eq!((source.generation, source.agent.as_str()), (1, "agent-a"));
        let judged = judge_carry(&source, current.clone()).unwrap();
        let (problems, collected) = judged.check(&roots).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert!(collected.is_some());
        assert!(!current.declaration_path().exists());

        // A recycle anywhere in the chain ends it, an imported baseline
        // and an empty log stay legacy, and an advance nobody recognises
        // doesn't get guessed as undeclared.
        let (source, unresolved) = carry_source_from_events(
            &current,
            &[
                created.clone(),
                event("slot-recycled", 2, "agent-b"),
                event("owner-reopened", 3, "agent-c"),
            ],
        )
        .unwrap();
        assert!(source.is_none() && unresolved.is_none());
        let imported = json!({
            "kind": "state-imported",
            "payload": {"active": {"slots": [
                {"slot": "slot-a", "generation": 3, "agent": "agent-c"}
            ]}},
        });
        let (source, unresolved) = carry_source_from_events(&current, &[imported]).unwrap();
        assert!(source.is_none() && unresolved.is_none());
        let (source, unresolved) = carry_source_from_events(&current, &[]).unwrap();
        assert!(source.is_none() && unresolved.is_none());
        let (source, unresolved) = carry_source_from_events(
            &current,
            &[created, event("generation-moved", 3, "agent-c")],
        )
        .unwrap();
        assert!(source.is_none());
        assert!(unresolved.unwrap().contains("generation-moved"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_undeclared_slot_never_loads_the_event_history() {
        // Cost and equivalence together: the history here is malformed,
        // so loading it would refuse, and only an earlier declaration
        // beside a missing current one may make the gate try.
        let base = std::env::temp_dir().join(format!(
            "wrkslots-outputs-undeclared-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let control = base.join("control");
        let events = control.join("EVENTS.node-a");
        std::fs::create_dir_all(&events).unwrap();
        std::fs::write(events.join(format!("{:020}.json", 1)), "{not json").unwrap();
        let current = slot_outputs(&control, "node-a", "slot-a", 2, "agent-b");
        let (owed, unresolved) = owed_carry(&control, &current).unwrap();
        assert!(owed.is_none() && unresolved.is_none());
        std::fs::create_dir_all(&current.directory).unwrap();
        let (owed, unresolved) = owed_carry(&control, &current).unwrap();
        assert!(owed.is_none() && unresolved.is_none());
        std::fs::write(current.directory.join("declaration.1.json"), "{}").unwrap();
        let detail = match owed_carry(&control, &current) {
            Ok(_) => panic!("an earlier declaration must load the history"),
            Err(detail) => detail,
        };
        assert!(detail.contains("malformed JSON"), "{detail}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
