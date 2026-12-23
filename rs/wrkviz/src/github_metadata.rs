//! Bounded GitHub pull-request metadata: cache records, the
//! `gh api --include` transport, and conditional fetches. The Rust
//! mirror of `wrkviz.github_metadata` + `wrkviz.gh_resolve`.

use crate::json::{as_object, as_string, read_json};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::path::{Path, PathBuf};

const SCHEMA_VERSION: i64 = 1;
const MAX_API_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_BODY_EXCERPT_CHARS: usize = 600;
const MAX_ETAG_CHARS: usize = 1024;
/// Default per-request timeout in seconds.
pub const DEFAULT_TIMEOUT_SECONDS: f64 = 15.0;

/// A validated repository-and-number cache key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PullRequestKey {
    /// `owner/repository`.
    pub repository: String,
    /// Pull number.
    pub number: i64,
}

fn valid_repository(repository: &str) -> bool {
    let Some((owner, name)) = repository.split_once('/') else {
        return false;
    };
    if name.contains('/') || name == "." || name == ".." {
        return false;
    }
    let owner_ok = !owner.is_empty()
        && owner.len() <= 39
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !owner.starts_with('-')
        && !owner.ends_with('-');
    let name_ok = !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    owner_ok && name_ok
}

impl PullRequestKey {
    /// Validate and construct a key.
    pub fn new(repository: &str, number: i64) -> Result<PullRequestKey, String> {
        if !valid_repository(repository) {
            return Err(format!(
                "GitHub repository must be an owner/repository slug: '{repository}'"
            ));
        }
        if number <= 0 {
            return Err("a GitHub pull-request number must be positive".into());
        }
        Ok(PullRequestKey {
            repository: repository.to_string(),
            number,
        })
    }

    /// Stable spelling used as a JSON object key.
    pub fn cache_key(&self) -> String {
        format!("{}#{}", self.repository, self.number)
    }

    /// The sole GitHub API endpoint used for this key.
    pub fn api_url(&self) -> String {
        format!(
            "https://api.github.com/repos/{}/pulls/{}",
            self.repository, self.number
        )
    }
}

fn valid_header_value(value: &str, name: &str, maximum: usize) -> Result<String, String> {
    if value.is_empty() || value.chars().count() > maximum || value.contains(['\r', '\n']) {
        return Err(format!("invalid {name}"));
    }
    Ok(value.to_string())
}

/// The bounded subset of a GitHub pull response needed by the UI.
#[derive(Clone, Debug)]
pub struct PullRequestMetadata {
    /// Key.
    pub key: PullRequestKey,
    /// Title.
    pub title: String,
    /// State.
    pub state: String,
    /// Draft.
    pub draft: bool,
    /// Merged timestamp.
    pub merged_at: Option<String>,
    /// Body excerpt.
    pub body_excerpt: String,
    /// Base ref.
    pub base_ref: String,
    /// Head label.
    pub head_label: String,
    /// Author login.
    pub author: Option<String>,
    /// Updated timestamp.
    pub updated_at: String,
    /// ETag.
    pub etag: Option<String>,
    /// Fetched timestamp.
    pub fetched_at: String,
}

impl PullRequestMetadata {
    fn validate(&self) -> Result<(), String> {
        if self.title.is_empty() {
            return Err("pull-request title must not be empty".into());
        }
        if self.state != "open" && self.state != "closed" {
            return Err("pull-request state must be 'open' or 'closed'".into());
        }
        if self.body_excerpt.chars().count() > MAX_BODY_EXCERPT_CHARS {
            return Err("pull-request body excerpt is too long".into());
        }
        for (name, value) in [
            ("base_ref", &self.base_ref),
            ("head_label", &self.head_label),
            ("updated_at", &self.updated_at),
            ("fetched_at", &self.fetched_at),
        ] {
            if value.is_empty() {
                return Err(format!("pull-request {name} must not be empty"));
            }
        }
        if let Some(etag) = &self.etag {
            valid_header_value(etag, "ETag", MAX_ETAG_CHARS)?;
        }
        Ok(())
    }

    /// JSON form; credentials cannot appear.
    pub fn to_json_obj(&self) -> Value {
        json!({
            "repository": self.key.repository,
            "number": self.key.number,
            "title": self.title,
            "state": self.state,
            "draft": self.draft,
            "merged_at": self.merged_at,
            "body_excerpt": self.body_excerpt,
            "base_ref": self.base_ref,
            "head_label": self.head_label,
            "author": self.author,
            "updated_at": self.updated_at,
            "etag": self.etag,
            "fetched_at": self.fetched_at,
        })
    }

    /// Load one record, narrowing every untyped JSON value.
    pub fn from_json_obj(value: &Value, where_: &str) -> Result<PullRequestMetadata, String> {
        let item = as_object(value, where_)?;
        exact_keys(
            item,
            &[
                "repository",
                "number",
                "title",
                "state",
                "draft",
                "merged_at",
                "body_excerpt",
                "base_ref",
                "head_label",
                "author",
                "updated_at",
                "etag",
                "fetched_at",
            ],
            where_,
        )?;
        let record = PullRequestMetadata {
            key: PullRequestKey::new(
                req_string(item, "repository", where_)?,
                req_integer(item, "number", where_)?,
            )?,
            title: req_string(item, "title", where_)?.to_string(),
            state: req_string(item, "state", where_)?.to_string(),
            draft: req_boolean(item, "draft", where_)?,
            merged_at: opt_string(item, "merged_at", where_)?,
            body_excerpt: req_string(item, "body_excerpt", where_)?.to_string(),
            base_ref: req_string(item, "base_ref", where_)?.to_string(),
            head_label: req_string(item, "head_label", where_)?.to_string(),
            author: opt_string(item, "author", where_)?,
            updated_at: req_string(item, "updated_at", where_)?.to_string(),
            etag: opt_string(item, "etag", where_)?,
            fetched_at: req_string(item, "fetched_at", where_)?.to_string(),
        };
        record.validate()?;
        Ok(record)
    }
}

fn field<'a>(item: &'a Map<String, Value>, name: &str) -> &'a Value {
    item.get(name).unwrap_or(&Value::Null)
}

fn req_string<'a>(
    item: &'a Map<String, Value>,
    name: &str,
    where_: &str,
) -> Result<&'a str, String> {
    as_string(field(item, name), &format!("{where_}.{name}"))
}

fn opt_string(
    item: &Map<String, Value>,
    name: &str,
    where_: &str,
) -> Result<Option<String>, String> {
    let value = field(item, name);
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(
        as_string(value, &format!("{where_}.{name}"))?.to_string(),
    ))
}

fn req_integer(item: &Map<String, Value>, name: &str, where_: &str) -> Result<i64, String> {
    let value = field(item, name);
    value
        .as_i64()
        .filter(|_| !value.is_f64() || value.as_f64() == value.as_i64().map(|n| n as f64))
        .ok_or_else(|| format!("{where_}.{name}: expected an integer"))
}

fn req_boolean(item: &Map<String, Value>, name: &str, where_: &str) -> Result<bool, String> {
    field(item, name)
        .as_bool()
        .ok_or_else(|| format!("{where_}.{name}: expected a boolean"))
}

fn exact_keys(item: &Map<String, Value>, expected: &[&str], where_: &str) -> Result<(), String> {
    let actual: Vec<&str> = item.keys().map(String::as_str).collect();
    let missing: Vec<&str> = expected
        .iter()
        .filter(|name| !actual.contains(name))
        .copied()
        .collect();
    let extra: Vec<&str> = actual
        .iter()
        .filter(|name| !expected.contains(name))
        .copied()
        .collect();
    if missing.is_empty() && extra.is_empty() {
        return Ok(());
    }
    let mut details = Vec::new();
    if !missing.is_empty() {
        details.push(format!("missing {}", missing.join(", ")));
    }
    if !extra.is_empty() {
        details.push(format!("extra {}", extra.join(", ")));
    }
    Err(format!("{where_}: {}", details.join("; ")))
}

/// In-memory records keyed by pull-request key.
#[derive(Default)]
pub struct PullRequestMetadataCache {
    records: BTreeMap<PullRequestKey, PullRequestMetadata>,
}

impl PullRequestMetadataCache {
    /// Cached record for a key.
    pub fn get(&self, key: &PullRequestKey) -> Option<&PullRequestMetadata> {
        self.records.get(key)
    }

    /// Insert or replace one record.
    pub fn put(&mut self, record: PullRequestMetadata) {
        self.records.insert(record.key.clone(), record);
    }

    /// Complete versioned cache as JSON.
    pub fn to_json_obj(&self) -> Value {
        let mut records = Map::new();
        for record in self.records.values() {
            records.insert(record.key.cache_key(), record.to_json_obj());
        }
        json!({"schema_version": SCHEMA_VERSION, "records": records})
    }

    /// Validate and load a complete cache object.
    pub fn from_json_obj(value: &Value) -> Result<PullRequestMetadataCache, String> {
        let root = as_object(value, "GitHub metadata cache")?;
        exact_keys(
            root,
            &["schema_version", "records"],
            "GitHub metadata cache",
        )?;
        let version = req_integer(root, "schema_version", "GitHub metadata cache")?;
        if version != SCHEMA_VERSION {
            return Err(format!(
                "unsupported GitHub metadata cache schema {version}"
            ));
        }
        let raw = as_object(field(root, "records"), "GitHub metadata cache.records")?;
        let mut keys: Vec<&String> = raw.keys().collect();
        keys.sort();
        let mut cache = PullRequestMetadataCache::default();
        for cache_key in keys {
            let record = PullRequestMetadata::from_json_obj(
                &raw[cache_key],
                &format!("GitHub metadata cache.records['{cache_key}']"),
            )?;
            if *cache_key != record.key.cache_key() {
                return Err(format!(
                    "GitHub metadata cache key does not match its record: '{cache_key}' != '{}'",
                    record.key.cache_key()
                ));
            }
            cache.put(record);
        }
        Ok(cache)
    }
}

/// Load a cache; an absent file is an empty first run.
pub fn load_pull_request_metadata_cache(path: &Path) -> Result<PullRequestMetadataCache, String> {
    if !path.is_file() {
        return Ok(PullRequestMetadataCache::default());
    }
    PullRequestMetadataCache::from_json_obj(&read_json(path)?)
}

/// Atomically save deterministic JSON; return whether bytes changed.
pub fn save_pull_request_metadata_cache(
    path: &Path,
    cache: &PullRequestMetadataCache,
) -> Result<bool, String> {
    crate::transcript_io::write_json_if_changed(path, &cache.to_json_obj())
}

/// Transport-neutral HTTP response.
pub struct HttpResponse {
    /// Status code.
    pub status: i64,
    /// Lower-cased headers.
    pub headers: BTreeMap<String, String>,
    /// Body bytes.
    pub body: Vec<u8>,
}

fn validate_api_url(url: &str) -> Result<String, String> {
    let path = url
        .strip_prefix("https://api.github.com")
        .filter(|rest| !rest.contains(['?', '#', '@']))
        .ok_or_else(|| {
            "GitHub metadata requests must use https://api.github.com/repos/".to_string()
        })?;
    let parts: Vec<&str> = path.split('/').collect();
    let ok = parts.len() == 6
        && parts[1] == "repos"
        && valid_repository(&format!("{}/{}", parts[2], parts[3]))
        && parts[4] == "pulls"
        && !parts[5].is_empty()
        && parts[5].chars().all(|c| c.is_ascii_digit())
        && !parts[5].starts_with('0');
    if !ok {
        return Err("GitHub metadata requests must use https://api.github.com/repos/".to_string());
    }
    Ok(path.to_string())
}

/// The argv prefix that runs the GitHub CLI, plus its per-command environment.
///
/// The Rust mirror of Python's `GhCommand`. The transport judges
/// `argv` again at its spawn seat before gh's own arguments join the
/// line, since a caller can have cleared or rewritten the list since
/// the resolver answered, and it hands `env` to `Command::envs` for
/// the gh child only. Appending to `argv` and spawning it directly
/// would skip that judgment. The environment lives beside the argv
/// rather than in a `/usr/bin/env` prefix, because allowlists key on
/// the program a wrapper sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhCommand {
    /// The argv prefix; gh's own arguments follow it. OS strings, because
    /// a judged candidate under a non-UTF-8 directory used to come back
    /// through `display()` as a replacement-character decoy.
    pub argv: Vec<OsString>,
    /// Identity pairs for the gh child, empty on the explicit and
    /// no-account routes.
    pub env: Vec<(String, String)>,
}

/// The exact marker line a v1 gh-paced wrapper declares.
pub const WRAPPER_MARKER: &str = "# gh-paced-wrapper/v1";

/// ASCII whitespace only, spelled once for every edition: Rust's `trim()`
/// takes a non-breaking space but not `\x1c`, Python's `strip()` takes
/// both, and bash's `[:space:]` follows the locale.
fn trim_ascii(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
}

/// An identity variable as text, refusing bytes that aren't UTF-8.
///
/// `std::env::var(..).ok()` used to drop those bytes, so a non-UTF-8
/// account quietly ran plain gh and a non-UTF-8 host became github.com.
/// `PATH` and `$GH_PACED_REAL_GH` name files, so they don't go through
/// here.
fn variable(name: &str, value: Option<OsString>) -> Result<Option<String>, String> {
    value
        .map(|value| {
            value.into_string().map_err(|_| {
                format!(
                    "{name} isn't valid UTF-8, so it can't name a GitHub identity or \
                     command; fix the variable or unset it. Dropping it would run a \
                     different login, host or program than the one configured"
                )
            })
        })
        .transpose()
}

/// A hostname in the form gh-paced compares: lower case, no trailing dot.
///
/// This mirrors `normalize_hostname` in `rs/gh-paced/src/identity.rs` and
/// in the Python resolver, odd corners included, because all three have to
/// agree on whether `$GH_HOST` and `$GH_TEAM_HOST` name one host.
/// Normalizing is idempotent and never makes an invalid host valid or a
/// nonempty one empty; callers still validate first, because a refusal
/// belongs where the variable is read.
pub fn normalize_hostname(host: &str) -> String {
    let host = trim_ascii(host).to_ascii_lowercase();
    fn bare(name: &str) -> &str {
        match name.strip_suffix('.') {
            Some(stripped) if !stripped.is_empty() && !stripped.ends_with('.') => stripped,
            _ => name,
        }
    }
    let host = match host.strip_suffix(':') {
        Some(name) if !name.is_empty() && !name.contains(':') => name.to_string(),
        _ => host,
    };
    match host.rsplit_once(':') {
        Some((name, port))
            if !name.is_empty()
                && !name.contains(':')
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            let name = bare(name);
            match port.parse::<u32>() {
                Ok(443) => name.to_string(),
                Ok(n) => format!("{name}:{n}"),
                Err(_) => format!("{name}:{port}"),
            }
        }
        _ if host.contains(':') => host,
        _ => bare(&host).to_string(),
    }
}

/// Whether `host` is a hostname gh-paced would accept, empty port aside.
///
/// This mirrors `valid_hostname` in `rs/gh-paced/src/identity.rs`, with one
/// spelling added that normalization has always taken: a single trailing
/// colon, as in `github.com:`. Everything else invalid stays invalid,
/// including the spellings normalization used to launder — `.` and `:443`
/// (no name at all), `github.com:443:443`, `tenant:443.`, `github.com..`,
/// userinfo, a scheme, a path, and a port of 0 or past 65535 however many
/// digits spell it. A trailing dot on the name and leading zeros on the
/// port are fine, as they are for gh-paced.
fn valid_hostname(host: &str) -> bool {
    let host = trim_ascii(host);
    // Only an empty port: `x.example:8443:` keeps its second colon and
    // stays invalid, as gh-paced reads it, rather than validating here
    // and travelling unnormalized.
    let host = match host.strip_suffix(':') {
        Some(name) if !name.contains(':') => name,
        _ => host,
    };
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, Some(port))
        }
        _ => (host, None),
    };
    if let Some(port) = port {
        let digits = port.trim_start_matches('0');
        let digits = if digits.is_empty() { "0" } else { digits };
        if digits.len() > 5
            || !digits
                .parse::<u32>()
                .is_ok_and(|n| (1..=65535).contains(&n))
        {
            return false;
        }
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// The one host `$GH_HOST` and `$GH_TEAM_HOST` agree on, or a refusal.
///
/// An invalid value refuses whichever variable carries it and whether or
/// not the other variable names a host, so the two orders of the same
/// environment can't disagree. The refusal doesn't echo the value:
/// `GH_HOST=user:secret@tenant` put the secret in an error once, and the
/// variable's name locates the problem just as well.
fn configured_host(
    gh_host: Option<OsString>,
    team_host: Option<OsString>,
) -> Result<String, String> {
    let mut named: Vec<(&str, String)> = Vec::new();
    for (name, value) in [("GH_HOST", gh_host), ("GH_TEAM_HOST", team_host)] {
        let Some(value) = variable(name, value)? else {
            continue;
        };
        let raw = trim_ascii(&value);
        if raw.is_empty() {
            continue;
        }
        if !valid_hostname(raw) {
            return Err(format!(
                "{name}=<invalid host> isn't a hostname (a host name with an \
                 optional port, and no scheme, path, userinfo or empty name), so \
                 the configured account has no host to run on; set it to a \
                 hostname or unset it. An empty or laundered host isn't \
                 github.com"
            ));
        }
        named.push((name, normalize_hostname(raw)));
    }
    if named.len() > 1 && named[0].1 != named[1].1 {
        let spellings = named
            .iter()
            .map(|(name, host)| format!("{name}={host}"))
            .collect::<Vec<_>>()
            .join(" and ");
        return Err(format!(
            "{spellings} name different GitHub hosts, so nothing here can say which \
             one the configured account runs on; set them to the same host or unset one. \
             Preferring either silently would run the same login name on a host nobody chose"
        ));
    }
    Ok(named
        .into_iter()
        .next()
        .map(|(_, host)| host)
        .unwrap_or_else(|| "github.com".to_string()))
}

fn identity_env(account: &str, hostname: &str) -> Vec<(String, String)> {
    vec![
        ("GH_PACED_ACCOUNT".into(), account.into()),
        ("GH_HOST".into(), hostname.into()),
        ("GH_TEAM_HOST".into(), hostname.into()),
    ]
}

/// The canonical absolute target of an executable, or `None`.
///
/// Falling back to the path as spelled would hand back the relative or
/// symlinked name the judgement didn't cover, so a candidate that won't
/// canonicalize doesn't answer at all.
fn canonical(path: &Path) -> Option<PathBuf> {
    if !is_executable(path) {
        return None;
    }
    let resolved = std::fs::canonicalize(path).ok()?;
    is_executable(&resolved).then_some(resolved)
}

/// The entries of a `PATH`, bytes and all.
///
/// A non-UTF-8 directory name is a real directory, and going through
/// `String` lost it before the candidate inside it could even be judged.
fn path_entries(path_env: &OsStr) -> Vec<&OsStr> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path_env
            .as_bytes()
            .split(|byte| *byte == b':')
            .map(OsStr::from_bytes)
            .collect()
    }
    #[cfg(not(unix))]
    {
        path_env
            .to_str()
            .map(|text| text.split(';').map(OsStr::new).collect())
            .unwrap_or_default()
    }
}

/// An OS string with ASCII whitespace trimmed, for a variable naming a file.
fn trim_os(value: &OsStr) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        let bytes = value.as_bytes();
        let start = bytes
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
            .unwrap_or(bytes.len());
        let end = bytes
            .iter()
            .rposition(|b| !matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
            .map_or(start, |index| index + 1);
        OsString::from_vec(bytes[start..end].to_vec())
    }
    #[cfg(not(unix))]
    {
        OsString::from(value.to_str().map(trim_ascii).unwrap_or_default())
    }
}

fn which(program: &OsStr, path_env: &OsStr) -> Option<PathBuf> {
    // Empty entries are skipped rather than treated as the current
    // directory the way execvp treats them, so this isn't plain PATH
    // order: it's the first match in a nonempty entry, canonicalized now
    // so a relative entry or a later directory change can't redirect it.
    for directory in path_entries(path_env) {
        if directory.is_empty() {
            continue;
        }
        if let Some(resolved) = canonical(&Path::new(directory).join(program)) {
            return Some(resolved);
        }
    }
    None
}

/// *program* as a file to execute, never through an empty `PATH` entry.
///
/// The mirror of Python's `program_on_path`. A name carrying a slash
/// stands as spelled, since a spawn doesn't search for it. A bare name
/// resolves to the canonical first executable in a nonempty entry, and
/// a name no nonempty entry holds refuses by name: handing the word to
/// a spawn would let an empty entry (or an unset `PATH`'s system
/// default) run the working directory's file. Resolution happens in
/// this process, so a relative entry counts from this process's
/// directory, and the bytes survive, so a program under a non-UTF-8
/// directory is the file that runs rather than its decoy.
fn program_on_path(program: &OsStr, path_env: &OsStr) -> Result<OsString, String> {
    if program.is_empty() {
        return Err("an empty program name isn't a file to run; name an executable instead".into());
    }
    #[cfg(unix)]
    let slashed = {
        use std::os::unix::ffi::OsStrExt as _;
        program.as_bytes().contains(&b'/')
    };
    #[cfg(not(unix))]
    let slashed = program.to_string_lossy().contains('/');
    if slashed {
        return Ok(program.to_os_string());
    }
    if let Some(resolved) = which(program, path_env) {
        return Ok(resolved.into_os_string());
    }
    let program = program.to_string_lossy();
    Err(format!(
        "{program} isn't in a nonempty PATH entry, so nothing here can name the file \
         to run; install it or put its directory on PATH. The bare name isn't \
         spawned instead, because an empty PATH entry would run the working \
         directory's ./{program}"
    ))
}

/// Whether this user can execute `path`, as the kernel reads it.
///
/// Any execute bit isn't enough: a file at 0o001 owned by this user has
/// one set and still can't run, and Python's `os.access(X_OK)` never
/// chose it.
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Whether two paths name one file, by device and inode.
///
/// Canonical path equality catches a symlink chain and misses a hardlink,
/// and a hardlink to gh-paced handed back as the real gh would pace the
/// pacer.
fn same_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match (std::fs::metadata(left), std::fs::metadata(right)) {
            (Ok(one), Ok(other)) => (one.dev(), one.ino()) == (other.dev(), other.ino()),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        left == right
    }
}

fn source_root() -> Option<PathBuf> {
    source_root_from_exe(&std::env::current_exe().ok()?)
}

/// The checkout this binary runs from, when it still runs from one.
///
/// The compile-time manifest directory meant a binary copied elsewhere
/// kept preferring a build checkout that happened to survive, however
/// stale. A binary under a checkout's `rs/target/` — where the tracked
/// launcher and Cargo both put it — still finds that checkout; a copied
/// or installed one finds none, as an installed Python module doesn't.
fn source_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    exe.ancestors()
        .find(|root| {
            root.join("rs/gh-paced/Cargo.toml").is_file() && exe.starts_with(root.join("rs/target"))
        })
        .map(Path::to_path_buf)
}

fn built_gh_paced(root: &Path) -> Option<PathBuf> {
    let target = root.join("rs/target");
    let mut candidates = vec![target.join("release/gh-paced")];
    if let Ok(entries) = std::fs::read_dir(&target) {
        let mut rest: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path().join("release/gh-paced"))
            .collect();
        rest.sort();
        candidates.extend(rest);
    }
    candidates.iter().find_map(|path| canonical(path))
}

/// Whether *head* is the header of an ELF executable or shared
/// object, program headers inside a file of *len* bytes included.
/// Magic alone isn't enough: a file opening with the four ELF bytes
/// and a newline is a shell script to the `ENOEXEC` fallback, which
/// ran it in a probe, so only a header whose class, encoding, type
/// and program-header table all agree earns the skip. Anything this
/// reading can't vouch for gets scanned instead, which costs a read.
///
/// The skip is a heuristic, not a proof that the kernel could load
/// the file or that no script stands behind the header. This reading
/// doesn't check the machine against the host, the identification
/// padding or the program headers themselves, and a crafted header
/// that satisfies every field here — a foreign machine, a newline
/// in the padding, one zeroed in-file program header — in front of a
/// shell script passed it in a probe: the kernel answered
/// `ENOEXEC`, gh-paced's pre-exec spawn retried it through
/// `/bin/sh`, and the
/// script ran the pacer under its inner account. Checking the
/// padding wouldn't close that class, since another `/bin/sh`
/// needn't reject binary input the way bash does, and checking the
/// machine against the host wouldn't either: the same craft
/// carrying the host's own machine in the wrong encoding passed
/// this reading, met `ENOEXEC` and ran its script through the
/// shell in the same probe, while a compiled
/// wrapper is a genuine ELF anyway. Replicating each kernel's whole
/// reading — compat classes, `binfmt_misc` and a host where ELF
/// isn't the native format included — isn't a cheap check, so this
/// doesn't pretend to be one.
/// The polyglot therefore sits with the hostile-configuration
/// limits, beside a pacer copy and a symlink alias, rather than
/// with the accidental wrappers this scan stops.
fn plausible_elf(head: &[u8], len: u64) -> bool {
    if head.len() < 52 || head[..4] != *b"\x7fELF" {
        return false;
    }
    let (class, data) = (head[4], head[5]);
    if !matches!(class, 1 | 2) || !matches!(data, 1 | 2) || head[6] != 1 {
        return false;
    }
    let u16_at = |at: usize| {
        let bytes: [u8; 2] = head[at..at + 2].try_into().unwrap();
        if data == 1 {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let u32_at = |at: usize| {
        let bytes: [u8; 4] = head[at..at + 4].try_into().unwrap();
        if data == 1 {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    if !matches!(u16_at(16), 2 | 3) || u16_at(18) == 0 || u32_at(20) != 1 {
        return false;
    }
    let (ehsize, phentsize, phnum, phoff, entry, want_ehsize, want_phentsize) = if class == 2 {
        if head.len() < 64 {
            return false;
        }
        let u64_at = |at: usize| {
            let bytes: [u8; 8] = head[at..at + 8].try_into().unwrap();
            if data == 1 {
                u64::from_le_bytes(bytes)
            } else {
                u64::from_be_bytes(bytes)
            }
        };
        (
            u16_at(52),
            u16_at(54),
            u16_at(56),
            u64_at(32),
            u64_at(24),
            64,
            56,
        )
    } else {
        (
            u16_at(40),
            u16_at(42),
            u16_at(44),
            u64::from(u32_at(28)),
            u64::from(u32_at(24)),
            52,
            32,
        )
    };
    ehsize == want_ehsize
        && phentsize == want_phentsize
        && phnum != 0
        && phnum != 0xffff
        && phoff != 0
        && entry != 0
        && phoff
            .checked_add(u64::from(phnum) * u64::from(phentsize))
            .is_some_and(|end| end <= len)
}

/// Whether a readable file names gh-paced anywhere, comments
/// included. This broad check answers only "don't wrap this again"
/// when the resolver chooses the real gh; trusting a script to
/// answer alone is the strict question, and [`declared_wrapper`]
/// asks it, shebang included.
///
/// Wrapping an unmarked custom wrapper proves one account outside
/// and lets the inner wrapper drop those tokens and prove whatever
/// account it hard-codes, so the scan streams the whole file with
/// enough overlap that a mention straddling a chunk boundary still
/// counts, and a read that fails counts too — the first one
/// included — since the unread rest could name anything;
/// `Interrupted` retries, because a signal isn't a failure to read.
/// Only a plausible ELF header ([`plausible_elf`]) skips the scan,
/// since reading a large real binary on every call would be the
/// price otherwise. A copy of the pacer binary and a crafted ELF
/// header in front of a script both stay stated limits of that
/// skip, since the header fields agreeing isn't the kernel agreeing
/// to load the file. Everything else is scanned, because the
/// kernel isn't the only reader: gh-paced's pre-exec spawn
/// retries an `ENOEXEC` file through `/bin/sh`, so deleting the shebang, or opening with a
/// BOM, a blank line, a space, bare ELF magic, or another format's
/// magic, still leaves a script the shell runs. Scanning a non-ELF
/// binary can therefore refuse one that merely carries the word,
/// and that's the safe direction on a Linux host, where such a file
/// reaches a shell or a `binfmt_misc` handler rather than loading.
/// A file nobody can open proves neither thing: execute-only is how
/// a real binary can stand, while a script in that state can't be
/// read by its interpreter or by the shell fallback. The cost is
/// plain, and it lands on tests first: a fake or a shim that merely
/// mentions gh-paced in a comment is skipped as the real gh, so
/// the fakes in this tree don't.
fn might_wrap_gh_paced(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let len = file.metadata().map(|found| found.len()).unwrap_or(0);
    let mut tail: Vec<u8> = Vec::new();
    while tail.len() < 64 {
        let mut chunk = [0u8; 64];
        match file.read(&mut chunk[..64 - tail.len()]) {
            Ok(0) => break,
            Ok(read) => tail.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return true,
        }
    }
    if plausible_elf(&tail, len) {
        return false;
    }
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
        };
        let mut data = std::mem::take(&mut tail);
        data.extend_from_slice(&chunk[..read]);
        if data.windows(8).any(|window| window == b"gh-paced") {
            return true;
        }
        if read == 0 {
            return false;
        }
        tail = data.split_off(data.len().saturating_sub(7));
    }
}

/// Whether a backslash at the end of `line` joins it to the next line.
///
/// Inside single quotes a backslash is literal and inside a comment the
/// newline ends the comment whatever precedes it, so neither continues.
fn continues(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let char = chars[index];
        match quote {
            Some('\'') => {
                if char == '\'' {
                    quote = None;
                }
            }
            _ if char == '\\' => {
                if index == chars.len() - 1 {
                    return true;
                }
                index += 1;
            }
            Some(active) => {
                if char == active {
                    quote = None;
                }
            }
            None if char == '\'' || char == '"' => quote = Some(char),
            None if char == '#' && (index == 0 || matches!(chars[index - 1], ' ' | '\t')) => {
                return false
            }
            None => {}
        }
        index += 1;
    }
    false
}

/// Words split on spaces and tabs, the shell's default IFS whitespace here.
fn words(line: &str) -> Vec<&str> {
    line.split([' ', '\t'])
        .filter(|word| !word.is_empty())
        .collect()
}

fn assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && (name.starts_with(|c: char| c.is_ascii_alphabetic()) || name.starts_with('_'))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The program an `env` option list runs, or `None` for a shape env refuses.
///
/// `env -i bash`, `env -u FOO bash`, `env -S bash -e`, `env NAME=value bash`
/// and `env -- bash` all reach a shell, so the check reads env's own options
/// instead of skipping anything that starts with a dash and then mistaking
/// `FOO` for the program. An option env doesn't take, or one missing its
/// value, names no shell.
fn env_program(words: &[&str]) -> Option<String> {
    let mut words: Vec<String> = words.iter().map(|word| word.to_string()).collect();
    let mut index = 0;
    while index < words.len() {
        let word = words[index].clone();
        if word == "--" {
            index += 1;
            break;
        }
        if word == "-" {
            index += 1;
            continue;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (long, None),
            };
            match name {
                "ignore-environment" | "debug" if value.is_none() => index += 1,
                "split-string" => match value {
                    Some(value) => {
                        words = std::iter::once(value)
                            .chain(words[index + 1..].iter().cloned())
                            .collect();
                        index = 0;
                    }
                    None => index += 1,
                },
                "unset" | "chdir" => index += if value.is_some() { 1 } else { 2 },
                _ => return None,
            }
            continue;
        }
        if word.starts_with('-') && word.len() > 1 {
            let mut rest = word[1..].to_string();
            let mut consumed = 1;
            while !rest.is_empty() {
                let option = rest.remove(0);
                match option {
                    'i' | 'v' => {}
                    'S' => {
                        if !rest.is_empty() {
                            words = std::iter::once(rest)
                                .chain(words[index + 1..].iter().cloned())
                                .collect();
                            index = 0;
                            consumed = 0;
                        }
                        break;
                    }
                    'u' | 'C' => {
                        if rest.is_empty() {
                            consumed = 2;
                        }
                        break;
                    }
                    _ => return None,
                }
            }
            index += consumed;
            continue;
        }
        break;
    }
    while index < words.len() && assignment(&words[index]) {
        index += 1;
    }
    words.into_iter().nth(index)
}

fn shell_shebang(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("#!") else {
        return false;
    };
    let found = words(rest);
    let Some(first) = found.first() else {
        return false;
    };
    let mut program = first.rsplit('/').next().unwrap_or(first).to_string();
    if program == "env" {
        let Some(next) = env_program(&found[1..]) else {
            return false;
        };
        program = next.rsplit('/').next().unwrap_or(&next).to_string();
    }
    ["sh", "bash", "dash", "ksh", "zsh"].contains(&program.as_str())
}

/// A shell line up to its comment, honouring quotes well enough for a wrapper.
fn code_part(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (index, char) in line.char_indices() {
        match quote {
            Some(active) => {
                if char == active {
                    quote = None;
                }
            }
            None if char == '\'' || char == '"' => quote = Some(char),
            None if char == '#' && (index == 0 || line[..index].ends_with([' ', '\t'])) => {
                return &line[..index];
            }
            None => {}
        }
    }
    line
}

/// The program and arguments an `exec` line runs, or `None` for a bad shape.
///
/// Bash's `exec` takes `-c`, `-l`, `-a name` and `--`, and the `--` that
/// ends exec's own options can't be the separator the contract asks
/// gh-paced's arguments for.
fn exec_arguments<'a>(words: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let mut index = 1;
    while index < words.len() {
        let word = words[index];
        if word == "--" {
            index += 1;
            break;
        }
        if word.starts_with('-') && word.len() > 1 && !word.starts_with("--") {
            let mut rest = &word[1..];
            let mut consumed = 1;
            while let Some(option) = rest.chars().next() {
                rest = &rest[option.len_utf8()..];
                match option {
                    'c' | 'l' => {}
                    'a' => {
                        if rest.is_empty() {
                            consumed = 2;
                        }
                        rest = "";
                    }
                    _ => return None,
                }
            }
            index += consumed;
            continue;
        }
        break;
    }
    words.get(index..).filter(|rest| !rest.is_empty())
}

/// True for a script that declares the v1 wrapper contract and is shaped like one.
///
/// The shape is a shell shebang, the exact marker line
/// `# gh-paced-wrapper/v1`, gh-paced named in code, and a non-comment
/// `exec` line carrying `--account`, `--hostname`, a standalone `--` and
/// `"$@"`. The marker covers what a shape can't show: read the account and
/// the host from the environment rather than hard-coding them, apply the
/// one host rule, drop the ambient token variables, pin `GH_PATH` to
/// itself, exec gh-paced, and don't dispatch on `argv[0]`.
///
/// The whole readable script is read, line by line, because a wrapper isn't
/// obliged to put its exec in the first 64 KiB. Lines split on LF alone
/// with one trailing CR dropped, so CRLF passes while a CR-only or
/// U+2028-separated file is one long line to a shell and one here, and
/// backslash continuations join. Any script can copy a marker, and a dead
/// exec after `exit 0` still passes, so this doesn't prove the wrapper
/// paces anything; it keeps a plain binary, a stub and a passing comment
/// from answering for a configured account, and it isn't a defence against
/// whoever controls `PATH`.
fn declared_wrapper(path: &Path) -> bool {
    use std::io::BufRead as _;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = std::io::BufReader::new(file);
    let mut pending: Option<String> = None;
    let mut exhausted = false;
    // One logical line at a time, so a long script isn't held whole.
    let mut next_line = || -> Option<Result<String, ()>> {
        if exhausted && pending.is_none() {
            return None;
        }
        loop {
            if exhausted {
                return pending.take().map(Ok);
            }
            let mut raw = Vec::new();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) => exhausted = true,
                Ok(_) => {
                    let mut line = String::from_utf8_lossy(&raw).into_owned();
                    if line.ends_with('\n') {
                        line.pop();
                        if line.ends_with('\r') {
                            line.pop();
                        }
                    }
                    let line = match pending.take() {
                        Some(before) => before + &line,
                        None => line,
                    };
                    if continues(&line) {
                        pending = Some(line[..line.len() - 1].to_string());
                        continue;
                    }
                    return Some(Ok(line));
                }
                Err(_) => return Some(Err(())),
            }
        }
    };
    match next_line() {
        Some(Ok(shebang)) if shell_shebang(&shebang) => {}
        _ => return false,
    }
    let (mut marker, mut named, mut execs) = (false, false, false);
    while let Some(line) = next_line() {
        let Ok(line) = line else {
            return false;
        };
        if line.trim_matches([' ', '\t']) == WRAPPER_MARKER {
            marker = true;
        }
        let code = code_part(&line).trim_matches([' ', '\t']);
        if code.is_empty() {
            continue;
        }
        named = named || code.contains("gh-paced");
        let found: Vec<&str> = words(code)
            .into_iter()
            .map(|word| word.strip_suffix(';').unwrap_or(word))
            .collect();
        if found.first() != Some(&"exec") {
            continue;
        }
        let Some(arguments) = exec_arguments(&found).filter(|args| args.len() >= 2) else {
            continue;
        };
        let rest = &arguments[1..];
        execs = execs
            || (rest
                .iter()
                .any(|w| *w == "--account" || w.starts_with("--account="))
                && rest
                    .iter()
                    .any(|w| *w == "--hostname" || w.starts_with("--hostname="))
                && rest.contains(&"--")
                && rest.contains(&"\"$@\""));
    }
    marker && named && execs
}

fn real_gh(
    path_env: &OsStr,
    paced: &Path,
    configured: Option<&OsStr>,
) -> Result<Option<OsString>, String> {
    if let Some(configured) = configured.map(trim_os).filter(|value| !value.is_empty()) {
        // A bare name becomes a file first. Judging `Path::new("gh")`
        // read the working directory's ./gh while gh-paced would have
        // searched PATH for the word it was handed, so the judged file
        // and the executed one weren't the same file at all. A name
        // carrying a slash stands as spelled, missing included, so
        // gh-paced's own missing-gh refusal still answers for that one.
        let configured = program_on_path(&configured, path_env)
            .map_err(|why| format!("GH_PACED_REAL_GH: {why}"))?;
        // A configured file meets the same judgement a PATH candidate
        // does, and refuses by name rather than being skipped, because
        // somebody named this one outright.
        if let Some(judged) = canonical(Path::new(&configured)) {
            if same_file(&judged, paced) || might_wrap_gh_paced(&judged) {
                return Err(
                    "GH_PACED_REAL_GH names gh-paced itself or a file that might \
                     wrap it (a hardlink counts, since identity is device and inode), \
                     and pacing a wrapper again proves one account outside while the \
                     inner one proves another; point it at the real GitHub CLI or \
                     unset it"
                        .into(),
                );
            }
        }
        return Ok(Some(configured));
    }
    for directory in path_entries(path_env) {
        if directory.is_empty() {
            continue;
        }
        let Some(resolved) = canonical(&Path::new(directory).join("gh")) else {
            continue;
        };
        if same_file(&resolved, paced) || might_wrap_gh_paced(&resolved) {
            continue;
        }
        return Ok(Some(resolved.into_os_string()));
    }
    Ok(None)
}

/// The configured GitHub identity, or why there isn't one.
///
/// The account comes from `$GH_PACED_ACCOUNT` outright and the host from the
/// one rule over `$GH_HOST` and `$GH_TEAM_HOST`. There's no active-login
/// fallback: whichever login happens to be active on a shared machine isn't
/// a configuration, and asking gh or GitHub who it is would only make the
/// guess look measured.
fn configured_identity(
    account: Option<String>,
    host: Option<OsString>,
    team_host: Option<OsString>,
) -> Result<(String, String), String> {
    let account = account
        .map(|value| trim_ascii(&value).to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "no GitHub account is configured; set GH_PACED_ACCOUNT to the login this tool \
             should run as (and GH_HOST or GH_TEAM_HOST when it isn't stored for \
             github.com), or set AGENT_UTILS_GH to an explicit wrapper. The active gh \
             login isn't used, because it isn't a configuration"
                .to_string()
        })?;
    let host = configured_host(host, team_host)?;
    Ok((account, host))
}

/// A shell word list, read the way Python's `shlex.split` reads it.
///
/// Space, tab, CR and LF separate words, single quotes are literal, a
/// backslash in double quotes escapes only a quote or a backslash, and an
/// explicit `""` stays an empty argument. An unbalanced quote or a
/// trailing backslash refuses with shlex's own words, because the editions
/// have to refuse the same override.
fn split_command(text: &str) -> Result<Vec<OsString>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<OsString> = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let char = chars[index];
        match quote {
            Some('\'') => {
                if char == '\'' {
                    quote = None;
                } else {
                    current.push(char);
                }
            }
            Some('"') => {
                if char == '"' {
                    quote = None;
                } else if char == '\\'
                    && chars
                        .get(index + 1)
                        .is_some_and(|next| matches!(next, '"' | '\\'))
                {
                    current.push(chars[index + 1]);
                    index += 1;
                } else {
                    current.push(char);
                }
            }
            _ => match char {
                ' ' | '\t' | '\r' | '\n' => {
                    if started {
                        out.push(OsString::from(std::mem::take(&mut current)));
                        started = false;
                    }
                }
                '\'' | '"' => {
                    quote = Some(char);
                    started = true;
                }
                '\\' => {
                    let Some(next) = chars.get(index + 1) else {
                        return Err("No escaped character".into());
                    };
                    current.push(*next);
                    started = true;
                    index += 1;
                }
                _ => {
                    current.push(char);
                    started = true;
                }
            },
        }
        index += 1;
    }
    if quote.is_some() {
        return Err("No closing quotation".into());
    }
    if started {
        out.push(OsString::from(current));
    }
    Ok(out)
}

/// Choose the command run as the GitHub CLI (gh-paced preferred).
///
/// `$AGENT_UTILS_GH` wins outright as a choice and carries no added
/// environment, although a bare program word in it still resolves to a
/// file in a nonempty `PATH` entry or refuses by name. Else a
/// gh-paced build in this checkout, then one in a nonempty `PATH` entry,
/// wraps the real gh with the account configured in `$GH_PACED_ACCOUNT`, and
/// no account refuses rather than guessing an active login. With no gh-paced
/// anywhere, an account still isn't dropped quietly: `gh` answers only when
/// the first `gh` in a nonempty `PATH` entry declares the v1 wrapper
/// contract, which is how the sanctioned host setup links `gh-team` as `gh`
/// without necessarily installing gh-paced on `PATH`, and a plain, unmarked
/// or unreadable `gh` refuses instead. Without an account the first plain
/// `gh` in a nonempty `PATH` entry still answers as the absolute file the
/// resolver judged, because gh-paced stays optional for a tool somebody
/// installed alone; that route is neither paced nor identity-proved, and
/// when no entry yields one the resolver refuses rather than returning a
/// bare `gh` a spawn would read as the current directory's.
///
/// Every configured route carries `GH_PACED_ACCOUNT`, `GH_HOST` and
/// `GH_TEAM_HOST` in its environment, trimmed and normalized under the one
/// host rule, which refuses an invalid host outright. Candidates come back
/// as canonical absolute paths with their bytes intact, while a non-UTF-8
/// account, host or override refuses rather than dropping the identity. A
/// file swapped between the read and the exec remains possible; nothing
/// here pins the bytes.
pub fn resolve_gh() -> Result<GhCommand, String> {
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let paced = source_root()
        .and_then(|root| built_gh_paced(&root))
        .or_else(|| which(OsStr::new("gh-paced"), &path_env));
    resolve_gh_from(
        std::env::var_os("AGENT_UTILS_GH"),
        &path_env,
        paced,
        std::env::var_os("GH_PACED_ACCOUNT"),
        std::env::var_os("GH_HOST"),
        std::env::var_os("GH_TEAM_HOST"),
        std::env::var_os("GH_PACED_REAL_GH"),
    )
}

fn resolve_gh_from(
    override_: Option<OsString>,
    path_env: &OsStr,
    paced: Option<PathBuf>,
    account: Option<OsString>,
    host: Option<OsString>,
    team_host: Option<OsString>,
    configured_real: Option<OsString>,
) -> Result<GhCommand, String> {
    if let Some(override_) = variable("AGENT_UTILS_GH", override_)?
        .map(|value| trim_ascii(&value).to_string())
        .filter(|value| !value.is_empty())
    {
        let command = split_command(&override_).map_err(|why| {
            format!("AGENT_UTILS_GH isn't a shell word list ({why}); fix its quoting or unset it")
        })?;
        if command.first().is_none_or(|program| program.is_empty()) {
            return Err("AGENT_UTILS_GH names no command".into());
        }
        // The choice wins outright — no wrapper shape, account or host
        // gets a say — but the file naming still has to be honest. Only
        // the first word is the program this code spawns. Quoting has
        // already done its work by then (`"my gh"` is one bare name with
        // a space in it), and with no shell in sight an env-style
        // `FOO=1 gh` looks for a program called `FOO=1` rather than
        // treating the assignment as one. Everything after the first
        // word belongs to that program: `env FOO=1 gh` and `bash -c ...`
        // search PATH again on their own terms, exactly as a wrapper
        // script's insides do.
        let mut command = command;
        command[0] = program_on_path(&command[0].clone(), path_env)
            .map_err(|why| format!("AGENT_UTILS_GH: {why}"))?;
        return Ok(GhCommand {
            argv: command,
            env: Vec::new(),
        });
    }
    let account = variable("GH_PACED_ACCOUNT", account)?;
    if let Some(paced) = paced {
        // The caller may hand in a relative build path; the executed file
        // is the canonical one, and a candidate that won't canonicalize
        // doesn't answer.
        let paced = canonical(&paced).ok_or_else(|| {
            format!(
                "gh-paced at {} can't be named as a canonical absolute path",
                paced.display()
            )
        })?;
        let (account, hostname) = configured_identity(account, host, team_host)
            .map_err(|why| format!("gh-paced is available ({}) but {why}", paced.display()))?;
        let real = real_gh(path_env, &paced, configured_real.as_deref())?;
        let mut command = vec![
            paced.clone().into_os_string(),
            "--account".into(),
            account.clone().into(),
            "--hostname".into(),
            hostname.clone().into(),
        ];
        if let Some(real) = real {
            command.push("--real-gh".into());
            command.push(real);
        }
        command.push("--".into());
        return Ok(GhCommand {
            argv: command,
            env: identity_env(&account, &hostname),
        });
    }
    let candidate = which(OsStr::new("gh"), path_env);
    let Some(account) = account
        .map(|value| trim_ascii(&value).to_string())
        .filter(|value| !value.is_empty())
    else {
        // Never a bare "gh": a spawn reads an empty PATH entry as the
        // current directory and an unset PATH as a system default, so the
        // name the resolver judged nothing for would run ./gh or a gh
        // nobody put on PATH.
        return match candidate {
            Some(candidate) => Ok(GhCommand {
                argv: vec![candidate.into_os_string()],
                env: Vec::new(),
            }),
            None => Err(
                "no GitHub CLI is available: gh-paced isn't built in this checkout or \
                 installed in a nonempty PATH entry, and no nonempty PATH entry holds \
                 a gh this user can execute; install one or set AGENT_UTILS_GH \
                 to an explicit command. A bare gh isn't returned, because a spawn \
                 would run the current directory's"
                    .into(),
            ),
        };
    };
    let hostname = configured_host(host, team_host)?;
    if let Some(candidate) = candidate.filter(|path| declared_wrapper(path)) {
        return Ok(GhCommand {
            argv: vec![candidate.into_os_string()],
            env: identity_env(&account, &hostname),
        });
    }
    Err(format!(
        "GH_PACED_ACCOUNT configures the GitHub account {account}, but gh-paced isn't \
         built in this checkout or installed in a nonempty PATH entry, and the first gh \
         in a nonempty PATH entry isn't a declared gh-paced wrapper (a shell script \
         carrying the '{WRAPPER_MARKER}' marker and an exec line that hands gh-paced the \
         account and host), so nothing here can prove that login; build or install \
         gh-paced, put a wrapper like gh-team first as gh, add the marker to a custom \
         wrapper that really meets the contract, or set AGENT_UTILS_GH to an explicit \
         command. A plain gh isn't used instead, because it would run as whichever \
         login happens to be active"
    ))
}

/// The `gh api` line for a validated github.com path.
fn gh_api_argv(
    command: Vec<OsString>,
    path: &str,
    headers: &[(String, String)],
) -> Result<Vec<OsString>, String> {
    let mut argv: Vec<OsString> = command;
    // The hostname stands in the line because this module only ever means
    // github.com: it validated an api.github.com URL and strips it to
    // a path here. Without the pin, a stray GH_HOST would retarget that
    // path at another host instead of refusing.
    argv.extend([
        "api".into(),
        "--hostname".into(),
        "github.com".into(),
        "--include".into(),
        "--method".into(),
        "GET".into(),
    ]);
    for (name, value) in headers {
        if ["authorization", "cookie", "host"]
            .iter()
            .any(|blocked| name.eq_ignore_ascii_case(blocked))
        {
            return Err(
                "gh supplies the GitHub credential; refusing to forward a Bearer credential".into(),
            );
        }
        argv.push("-H".into());
        argv.push(format!("{name}: {value}").into());
    }
    argv.push(path.trim_start_matches('/').into());
    Ok(argv)
}

/// Fetch through `gh api --include`; gh supplies the credential.
pub fn gh_api_get(
    url: &str,
    headers: &[(String, String)],
    timeout_seconds: f64,
) -> Result<HttpResponse, String> {
    gh_api_get_from(resolve_gh()?, url, headers, timeout_seconds)
}

fn gh_api_get_from(
    command: GhCommand,
    url: &str,
    headers: &[(String, String)],
    timeout_seconds: f64,
) -> Result<HttpResponse, String> {
    let path = validate_api_url(url)?;
    // The spawn seat asks again, cheaply, and before `api` joins the
    // line: the resolver's answers carry a slash and stand, while a
    // command built some other way can't hand this spawn a bare name,
    // and an empty one can't make `api` the program.
    let mut command = command;
    if command
        .argv
        .first()
        .is_none_or(|program| program.is_empty())
    {
        return Err(
            "a GitHub command names no program, so nothing here can say what to run; \
             name an executable instead of an empty command"
                .into(),
        );
    }
    command.argv[0] = program_on_path(
        &command.argv[0].clone(),
        &std::env::var_os("PATH").unwrap_or_default(),
    )?;
    let argv = gh_api_argv(command.argv, &path, headers)?;
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        // The resolver's environment goes to this child and no other:
        // without it a wrapper branch would drop a configured host and
        // run the same login name on github.com.
        .envs(command.env.iter().cloned())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("gh api could not run: {error}"))?;
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout_seconds.max(0.0));
    let output = loop {
        match child.try_wait() {
            Ok(Some(_)) => break child.wait_with_output(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("gh api timed out".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(format!("gh api could not run: {error}")),
        }
    }
    .map_err(|error| format!("gh api could not run: {error}"))?;
    if output.stdout.len() > MAX_API_RESPONSE_BYTES + 64 * 1024 {
        return Err("GitHub API response exceeds size limit".into());
    }
    let Some(response) = parse_included_response(&output.stdout) else {
        let detail: String = String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(300)
            .collect();
        return Err(format!(
            "gh api failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            if detail.is_empty() {
                "no response"
            } else {
                &detail
            }
        ));
    };
    if response.body.len() > MAX_API_RESPONSE_BYTES {
        return Err("GitHub API response exceeds size limit".into());
    }
    Ok(response)
}

fn parse_included_response(output: &[u8]) -> Option<HttpResponse> {
    let text = String::from_utf8_lossy(output);
    let mut lines = text.split_inclusive('\n');
    let status_line = lines.next()?.trim_end_matches(['\r', '\n']);
    let status = parse_status_line(status_line)?;
    let mut headers = BTreeMap::new();
    let mut body_start = status_line.len() + 1;
    for line in lines {
        body_start += line.len();
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        let (name, value) = trimmed.split_once(':')?;
        headers.insert(name.trim().to_lowercase(), value.trim().to_string());
    }
    if body_start > output.len() {
        return None;
    }
    Some(HttpResponse {
        status,
        headers,
        body: output[body_start..].to_vec(),
    })
}

fn parse_status_line(line: &str) -> Option<i64> {
    let rest = line.strip_prefix("HTTP/")?;
    let (version, tail) = rest.split_once(' ')?;
    if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() != 3 {
        return None;
    }
    let status: i64 = digits.parse().ok()?;
    if !(100..=599).contains(&status) {
        return None;
    }
    Some(status)
}

/// A fetched record plus whether GitHub returned HTTP 304.
pub struct PullRequestFetchResult {
    /// Record.
    pub metadata: PullRequestMetadata,
    /// HTTP 304.
    pub not_modified: bool,
}

/// The transport seam: fetch one URL.
pub trait HttpTransport {
    /// Fetch one URL without following it to another host.
    fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout_seconds: f64,
    ) -> Result<HttpResponse, String>;
}

/// Default transport through the gh CLI.
pub struct GhApiTransport;
impl HttpTransport for GhApiTransport {
    fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout_seconds: f64,
    ) -> Result<HttpResponse, String> {
        gh_api_get(url, headers, timeout_seconds)
    }
}

/// Fetch one PR, conditionally using a cached ETag when available.
pub fn fetch_pull_request(
    key: &PullRequestKey,
    cached: Option<&PullRequestMetadata>,
    fetched_at: &str,
    timeout_seconds: f64,
    transport: &dyn HttpTransport,
) -> Result<PullRequestFetchResult, String> {
    if let Some(cached) = cached {
        if cached.key != *key {
            return Err("cached pull-request metadata has a different key".into());
        }
    }
    if !timeout_seconds.is_finite() || timeout_seconds <= 0.0 {
        return Err("HTTP timeout must be finite and positive".into());
    }
    if fetched_at.is_empty() {
        return Err("fetched_at must not be empty".into());
    }
    let mut headers: Vec<(String, String)> = vec![
        ("Accept".into(), "application/vnd.github+json".into()),
        ("User-Agent".into(), "wrkviz".into()),
        ("X-GitHub-Api-Version".into(), "2022-11-28".into()),
    ];
    if let Some(cached) = cached {
        if let Some(etag) = &cached.etag {
            headers.push(("If-None-Match".into(), etag.clone()));
        }
    }
    let url = key.api_url();
    validate_api_url(&url)?;
    let response = transport.get(&url, &headers, timeout_seconds)?;
    if response.body.len() > MAX_API_RESPONSE_BYTES {
        return Err("GitHub API response exceeds size limit".into());
    }
    if response.status == 304 {
        let Some(cached) = cached else {
            return Err("GitHub returned 304 without a cached record".into());
        };
        return Ok(PullRequestFetchResult {
            metadata: PullRequestMetadata {
                key: cached.key.clone(),
                title: cached.title.clone(),
                state: cached.state.clone(),
                draft: cached.draft,
                merged_at: cached.merged_at.clone(),
                body_excerpt: cached.body_excerpt.clone(),
                base_ref: cached.base_ref.clone(),
                head_label: cached.head_label.clone(),
                author: cached.author.clone(),
                updated_at: cached.updated_at.clone(),
                etag: cached.etag.clone(),
                fetched_at: cached.fetched_at.clone(),
            },
            not_modified: true,
        });
    }
    if response.status != 200 {
        return Err(format!("GitHub API returned HTTP {}", response.status));
    }
    let metadata = metadata_from_response(key, &response, fetched_at)
        .map_err(|_| "GitHub API returned malformed pull metadata".to_string())?;
    Ok(PullRequestFetchResult {
        metadata,
        not_modified: false,
    })
}

fn metadata_from_response(
    key: &PullRequestKey,
    response: &HttpResponse,
    fetched_at: &str,
) -> Result<PullRequestMetadata, String> {
    let text = std::str::from_utf8(&response.body)
        .map_err(|_| "GitHub API returned invalid JSON".to_string())?;
    let raw: Value =
        serde_json::from_str(text).map_err(|_| "GitHub API returned invalid JSON".to_string())?;
    let root = as_object(&raw, "GitHub pull response")?;
    let body_value = field(root, "body");
    let body = if body_value.is_null() {
        String::new()
    } else {
        as_string(body_value, "GitHub pull response.body")?.to_string()
    };
    let base = as_object(field(root, "base"), "GitHub pull response.base")?;
    let head = as_object(field(root, "head"), "GitHub pull response.head")?;
    let user_value = field(root, "user");
    let author = if user_value.is_null() {
        None
    } else {
        let user = as_object(user_value, "GitHub pull response.user")?;
        Some(as_string(field(user, "login"), "GitHub pull response.user.login")?.to_string())
    };
    let etag = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, value)| valid_header_value(value, "etag", MAX_ETAG_CHARS))
        .transpose()?;
    let record = PullRequestMetadata {
        key: key.clone(),
        title: as_string(field(root, "title"), "GitHub pull response.title")?.to_string(),
        state: as_string(field(root, "state"), "GitHub pull response.state")?.to_string(),
        draft: field(root, "draft")
            .as_bool()
            .ok_or("GitHub pull response.draft: expected a boolean")?,
        merged_at: opt_string(root, "merged_at", "GitHub pull response")?,
        body_excerpt: body.chars().take(MAX_BODY_EXCERPT_CHARS).collect(),
        base_ref: as_string(field(base, "ref"), "GitHub pull response.base.ref")?.to_string(),
        head_label: as_string(field(head, "label"), "GitHub pull response.head.label")?.to_string(),
        author,
        updated_at: as_string(field(root, "updated_at"), "GitHub pull response.updated_at")?
            .to_string(),
        etag,
        fetched_at: fetched_at.to_string(),
    };
    record.validate()?;
    Ok(record)
}

#[cfg(test)]
mod identity_tests {
    //! The host, PATH and detection case tables match
    //! `py/tests/test_gh_resolve.py` exactly, written twice on purpose:
    //! nothing guards this mirror's parity with Python, so identical cases
    //! are the only thing keeping it honest. Every fake is hermetic.

    use super::{
        configured_host, configured_identity, declared_wrapper, gh_api_argv, gh_api_get_from,
        normalize_hostname, resolve_gh_from, source_root_from_exe, GhCommand,
    };
    use std::ffi::{OsStr, OsString};
    use std::path::{Path, PathBuf};

    /// Write an executable from a child process, never from this one: a
    /// sibling test thread can fork while this process holds a fake
    /// open for writing, and that child keeps the descriptor until it
    /// execs, so a spawn this module makes itself — a transport's,
    /// which no test retry can reach — fails with "Text file busy".
    fn bytes(path: &Path, data: &[u8]) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::io::Write as _;
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", "exec /bin/cat > \"$1\"", "sh"])
                .arg(path)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(data).unwrap();
            assert!(child.wait().unwrap().success(), "writing {path:?}");
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        std::fs::write(path, data).unwrap();
        path.to_path_buf()
    }

    fn program(path: &Path, body: &str) -> PathBuf {
        bytes(path, format!("#!/bin/sh\n{body}").as_bytes())
    }

    fn script(path: &Path, text: &str) -> PathBuf {
        bytes(path, text.as_bytes())
    }

    /// A plausible ELF64 header, its program header inside the file.
    /// Identical in Python, where the same shape earns the skip.
    fn elf_file() -> Vec<u8> {
        let mut text = vec![0u8; 64 + 56];
        text[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        text[16..18].copy_from_slice(&3u16.to_le_bytes());
        text[18..20].copy_from_slice(&62u16.to_le_bytes());
        text[20..24].copy_from_slice(&1u32.to_le_bytes());
        text[24..32].copy_from_slice(&0x1000u64.to_le_bytes());
        text[32..40].copy_from_slice(&64u64.to_le_bytes());
        text[52..54].copy_from_slice(&64u16.to_le_bytes());
        text[54..56].copy_from_slice(&56u16.to_le_bytes());
        text[56..58].copy_from_slice(&1u16.to_le_bytes());
        text.extend_from_slice(b"gh-paced");
        text
    }

    /// A fake recording the argv and identity environment it was spawned with.
    fn recorder(path: &Path, record: &Path, output: &str) -> PathBuf {
        program(
            path,
            &format!(
                "printf 'argv=%s\\naccount=%s\\nhost=%s\\nteam=%s\\ntoken=%s\\n' \
                 \"$*\" \"${{GH_PACED_ACCOUNT:-}}\" \"${{GH_HOST:-}}\" \
                 \"${{GH_TEAM_HOST:-}}\" \"${{GH_TOKEN:-}}\" > '{}'\n\
                 printf '{}'\n",
                record.display(),
                output
            ),
        )
    }

    /// A declared v1 wrapper execing a recorder gh-paced kept off PATH.
    fn v1_wrapper(directory: &Path, record: &Path, output: &str) -> PathBuf {
        let paced = recorder(&directory.join("off-path/gh-paced"), record, output);
        script(
            &directory.join("gh-team"),
            &format!(
                "#!/bin/bash\n# gh-paced-wrapper/v1\nset -euo pipefail\n\
                 paced=\"{}\"\naccount=\"${{GH_PACED_ACCOUNT:?}}\"\n\
                 host=\"${{GH_HOST:-github.com}}\"\n\
                 unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN\n\
                 export GH_PATH=\"$0\"\n\
                 exec \"$paced\" --account \"$account\" --hostname \"$host\" -- \"$@\"\n",
                paced.display()
            ),
        )
    }

    /// Run a just-written fake, retrying while it's busy for writing: a
    /// sibling test thread can fork between the write and the exec and
    /// hold the file open for a moment (`ETXTBSY`).
    fn status(command: &mut std::process::Command) -> std::process::ExitStatus {
        for _ in 0..100 {
            match command.status() {
                Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                outcome => return outcome.unwrap(),
            }
        }
        command.status().unwrap()
    }

    fn spawn(command: &GhCommand, args: &[&str]) {
        let mut child = std::process::Command::new(&command.argv[0]);
        child
            .args(&command.argv[1..])
            .args(args)
            .env_clear()
            .envs(command.env.iter().cloned());
        assert!(status(&mut child).success(), "{command:?}");
    }

    fn resolve(
        override_: Option<&str>,
        path: &str,
        paced: Option<PathBuf>,
        account: Option<&str>,
    ) -> Result<GhCommand, String> {
        resolve_hosts(override_, path, paced, account, None, None)
    }

    fn resolve_hosts(
        override_: Option<&str>,
        path: &str,
        paced: Option<PathBuf>,
        account: Option<&str>,
        host: Option<&str>,
        team_host: Option<&str>,
    ) -> Result<GhCommand, String> {
        resolve_gh_from(
            override_.map(OsString::from),
            OsStr::new(path),
            paced,
            account.map(OsString::from),
            host.map(OsString::from),
            team_host.map(OsString::from),
            None,
        )
    }

    // (GH_HOST, GH_TEAM_HOST, expected), identical to the Python table.
    const HOST_CASES: &[(Option<&str>, Option<&str>, &str)] = &[
        (Some("tenant.ghe.com"), None, "tenant.ghe.com"),
        (None, Some("tenant.ghe.com"), "tenant.ghe.com"),
        (Some("GitHub.COM.:0443"), Some("github.com"), "github.com"),
        (Some("tenant.ghe.com:8443"), None, "tenant.ghe.com:8443"),
        (Some("  "), Some(""), "github.com"),
        (Some(" tenant.ghe.com. "), None, "tenant.ghe.com"),
        (Some("github.com:"), None, "github.com"),
        (Some("tenant.ghe.com:0008443"), None, "tenant.ghe.com:8443"),
        (Some("\tTenant.GHE.com\r\n"), None, "tenant.ghe.com"),
        (None, None, "github.com"),
    ];

    const V1_HEAD: &str = "#!/bin/bash\n# gh-paced-wrapper/v1\npaced=\"/opt/tools/gh-paced\"\n";
    const V1_EXEC: &str = "exec \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n";

    fn not_wrappers() -> Vec<(&'static str, String)> {
        vec![
            ("comment-only", "#!/bin/bash\n# this mentions gh-paced and nothing else\n".into()),
            ("unmarked", format!("#!/bin/bash\npaced=\"/opt/tools/gh-paced\"\n{V1_EXEC}")),
            ("marker-without-exec", V1_HEAD.into()),
            ("marker-not-exact", format!("{}{V1_EXEC}", V1_HEAD.replace("v1\n", "v1 please\n"))),
            ("commented-exec", format!("{V1_HEAD}# {V1_EXEC}")),
            ("exec-missing-account", format!("{V1_HEAD}exec \"$paced\" --hostname \"$h\" -- \"$@\"\n")),
            ("exec-missing-hostname", format!("{V1_HEAD}exec \"$paced\" --account \"$a\" -- \"$@\"\n")),
            ("exec-missing-separator", format!("{V1_HEAD}exec \"$paced\" --account \"$a\" --hostname \"$h\" \"$@\"\n")),
            ("exec-missing-args", format!("{V1_HEAD}exec \"$paced\" --account \"$a\" --hostname \"$h\" --\n")),
            ("exec-unquoted-args", format!("{V1_HEAD}exec \"$paced\" --account \"$a\" --hostname \"$h\" -- $@\n")),
            ("non-shell-shebang", format!("#!/usr/bin/python3\n# gh-paced-wrapper/v1\npaced=\"/opt/tools/gh-paced\"\n{V1_EXEC}")),
            ("gh-paced-only-in-comment", format!("#!/bin/bash\n# gh-paced-wrapper/v1\npaced=\"/opt/pacer\" # gh-paced\n{V1_EXEC}")),
            ("no-shebang", format!("# gh-paced-wrapper/v1\npaced=\"/opt/tools/gh-paced\"\n{V1_EXEC}")),
        ]
    }

    #[test]
    fn an_account_has_to_be_configured_outright() {
        assert_eq!(
            configured_identity(Some(" example-user ".into()), None, None).unwrap(),
            ("example-user".to_string(), "github.com".to_string())
        );
        assert_eq!(
            configured_identity(
                Some("example-user".into()),
                Some("ghe.example.invalid".into()),
                None
            )
            .unwrap()
            .1,
            "ghe.example.invalid"
        );
        for account in [None, Some(String::new()), Some("  ".into())] {
            let why = configured_identity(account, Some("github.com".into()), None).unwrap_err();
            assert!(why.contains("active gh login isn't used"), "{why}");
        }
    }
    #[test]
    fn the_api_line_pins_github_com_whatever_the_resolver_named() {
        let argv = gh_api_argv(
            vec![
                "gh-paced".into(),
                "--hostname".into(),
                "ghe.example.invalid".into(),
                "--".into(),
            ],
            "/repos/o/r/pulls/1",
            &[],
        )
        .unwrap();
        // Both names stand in the line, so the real pacer refuses the stray
        // host instead of retargeting a github.com path at it.
        assert_eq!(
            argv[4..10],
            [
                "api",
                "--hostname",
                "github.com",
                "--include",
                "--method",
                "GET"
            ]
        );
        assert!(gh_api_argv(vec!["gh".into()], "/x", &[("Cookie".into(), "a=b".into())]).is_err());
    }
    #[test]
    fn an_explicit_override_wins_in_every_case() {
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-resolve-").unwrap();
        program(&temp.path.join("real/gh"), "echo active\n");
        let path = temp.path.join("real").display().to_string();
        let command = resolve(
            Some("/opt/tools/my-gh --flag"),
            &path,
            None,
            Some("example-user"),
        )
        .unwrap();
        assert_eq!(command.argv, ["/opt/tools/my-gh", "--flag"]);
        assert!(command.env.is_empty());
    }

    #[test]
    fn a_configured_account_without_gh_paced_refuses_a_plain_gh() {
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-resolve-").unwrap();
        let real = program(&temp.path.join("real/gh"), "echo active\n");
        let path = temp.path.join("real").display().to_string();
        let why = resolve(None, &path, None, Some("example-user")).unwrap_err();
        for named in [
            "example-user",
            "build or install gh-paced",
            "gh-paced-wrapper/v1",
            "PATH",
            "AGENT_UTILS_GH",
        ] {
            assert!(why.contains(named), "{why}");
        }
        // No gh at all answers the same way.
        let empty = temp.path.join("empty").display().to_string();
        assert!(resolve(None, &empty, None, Some("example-user"))
            .unwrap_err()
            .contains("example-user"));
        // Without an account a standalone tool keeps working, unpaced, on
        // the canonical file; nothing to find refuses, because a bare name
        // would let the spawn run the current directory's gh.
        let canonical = std::fs::canonicalize(&real).unwrap();
        assert_eq!(
            resolve(None, &path, None, None).unwrap().argv,
            [canonical.clone().into_os_string()]
        );
        assert_eq!(
            resolve(None, &path, None, Some("  ")).unwrap().argv,
            [canonical.into_os_string()]
        );
        for path in [&empty, ":", "", ":/nonexistent-xyz"] {
            assert!(resolve(None, path, None, None)
                .unwrap_err()
                .contains("no GitHub CLI is available"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn one_host_rule_reaches_the_spawned_child_in_both_branches() {
        for (index, (host, team, expected)) in HOST_CASES.iter().enumerate() {
            for branch in ["paced", "wrapper"] {
                let temp = crate::summarize_core::TempDir::new("wrkviz-gh-hosts-").unwrap();
                let record = temp.path.join("record");
                let command = if branch == "paced" {
                    let paced = recorder(&temp.path.join("paced/gh-paced"), &record, "");
                    program(&temp.path.join("real/gh"), "echo active\n");
                    let path = format!(
                        "{}:{}",
                        temp.path.join("paced").display(),
                        temp.path.join("real").display()
                    );
                    resolve_hosts(
                        None,
                        &path,
                        Some(paced),
                        Some(" example-user "),
                        *host,
                        *team,
                    )
                } else {
                    let wrapper = v1_wrapper(&temp.path.join("team"), &record, "");
                    std::fs::rename(wrapper, temp.path.join("team/gh")).unwrap();
                    resolve_hosts(
                        None,
                        &temp.path.join("team").display().to_string(),
                        None,
                        Some(" example-user "),
                        *host,
                        *team,
                    )
                }
                .unwrap_or_else(|why| panic!("case {index} {branch}: {why}"));
                // Spawn it, because an argv assertion wouldn't have caught
                // the wrapper branch dropping a configured host.
                spawn(&command, &["pr", "view", "5"]);
                let seen = std::fs::read_to_string(&record).unwrap();
                assert!(
                    seen.contains(&format!(
                        "argv=--account example-user --hostname {expected}"
                    )),
                    "case {index} {branch}: {seen}"
                );
                assert!(
                    seen.contains(&format!(
                        "account=example-user\nhost={expected}\nteam={expected}\ntoken=\n"
                    )),
                    "case {index} {branch}: {seen}"
                );
            }
        }
        // A genuine conflict refuses in both branches, spawning nothing,
        // and the check belongs only to configured routes.
        for branch in ["paced", "wrapper"] {
            let temp = crate::summarize_core::TempDir::new("wrkviz-gh-conflict-").unwrap();
            let record = temp.path.join("record");
            let (path, paced) = if branch == "paced" {
                let paced = recorder(&temp.path.join("paced/gh-paced"), &record, "");
                (temp.path.join("paced").display().to_string(), Some(paced))
            } else {
                let wrapper = v1_wrapper(&temp.path.join("team"), &record, "");
                std::fs::rename(wrapper, temp.path.join("team/gh")).unwrap();
                (temp.path.join("team").display().to_string(), None)
            };
            let why = resolve_hosts(
                None,
                &path,
                paced.clone(),
                Some("example-user"),
                Some("tenant.ghe.com"),
                Some("other.ghe.com:8443"),
            )
            .unwrap_err();
            assert!(why.contains("GH_HOST=tenant.ghe.com"), "{why}");
            assert!(why.contains("GH_TEAM_HOST=other.ghe.com:8443"), "{why}");
            assert!(!record.exists());
            assert!(resolve_hosts(
                Some("/opt/gh"),
                &path,
                paced,
                Some("example-user"),
                Some("tenant.ghe.com"),
                Some("other.ghe.com"),
            )
            .unwrap()
            .env
            .is_empty());
        }
        // The Python table's hostile hosts: an invalid host refuses here,
        // the error echoes none of it, and a huge port doesn't crash
        // either reader.
        let huge = format!("tenant.ghe.com:{}", "9".repeat(5000));
        for hostile in [
            "user:PLANTED9X7@tenant.ghe.com",
            "https://user:PLANTED9X7@tenant.ghe.com/repos",
            "tenant.ghe.com/repos?token=PLANTED9X7",
            &huge,
            "tenant.ghe.com:0",
            "tenant.ghe.com:65536",
            "-tenant.ghe.com",
        ] {
            let why =
                configured_host(Some(hostile.into()), Some("other.ghe.com".into())).unwrap_err();
            assert!(!why.contains("PLANTED9X7"), "{why}");
            assert!(
                why.contains("GH_HOST=<invalid host> isn't a hostname"),
                "{why}"
            );
            assert!(why.len() < 500, "{}", why.len());
        }
        assert_eq!(normalize_hostname(&huge), huge);
        assert_eq!(
            normalize_hostname(&format!("github.com:{}443", "0".repeat(5000))),
            "github.com"
        );
        assert_eq!(
            normalize_hostname("tenant.ghe.com:4294967296"),
            "tenant.ghe.com:4294967296"
        );
    }

    #[cfg(unix)]
    #[test]
    fn empty_and_relative_path_entries_cannot_redirect_the_child() {
        // execvp treats an empty entry as the current directory, so judging
        // one file and executing a bare name ran ./gh here. The child runs
        // with that directory as its working directory to prove it doesn't.
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-path-").unwrap();
        let record = temp.path.join("record");
        let stray = temp.path.join("stray");
        let wrapper = v1_wrapper(&temp.path.join("team"), &record, "");
        std::fs::rename(wrapper, temp.path.join("team/gh")).unwrap();
        recorder(&temp.path.join("work/gh"), &stray, "");
        let team = temp.path.join("team").display().to_string();
        for path in [format!(":{team}"), format!("{team}:"), format!(":{team}:")] {
            let command = resolve_hosts(
                None,
                &path,
                None,
                Some("example-user"),
                Some("tenant.ghe.com"),
                None,
            )
            .unwrap();
            assert!(Path::new(&command.argv[0]).is_absolute());
            let mut child = std::process::Command::new(&command.argv[0]);
            child
                .args(&command.argv[1..])
                .args(["pr", "list"])
                .current_dir(temp.path.join("work"))
                .env_clear()
                .envs(command.env.iter().cloned());
            let status = status(&mut child);
            assert!(status.success());
            assert!(std::fs::read_to_string(&record)
                .unwrap()
                .contains("host=tenant.ghe.com"));
            assert!(!stray.exists(), "the current directory's gh ran");
        }
        // A relative entry canonicalizes where it was resolved. Resolution
        // reads the process working directory, which tests share, so the
        // relative spelling is built from wherever this process stands.
        let here = std::env::current_dir().unwrap();
        let mut relative = PathBuf::new();
        for _ in here.components().skip(1) {
            relative.push("..");
        }
        relative.push(temp.path.join("team").strip_prefix("/").unwrap());
        let command = resolve(
            None,
            &relative.display().to_string(),
            None,
            Some("example-user"),
        )
        .unwrap();
        assert_eq!(
            command.argv,
            [std::fs::canonicalize(temp.path.join("team/gh"))
                .unwrap()
                .into_os_string()]
        );
        // A symlinked gh resolves to its target, and a real gh ahead of the
        // wrapper still refuses.
        std::fs::create_dir_all(temp.path.join("bin")).unwrap();
        std::os::unix::fs::symlink(temp.path.join("team/gh"), temp.path.join("bin/gh")).unwrap();
        program(&temp.path.join("real/gh"), "echo active\n");
        let command = resolve(
            None,
            &format!(
                "{}:{}",
                temp.path.join("bin").display(),
                temp.path.join("real").display()
            ),
            None,
            Some("example-user"),
        )
        .unwrap();
        assert_eq!(
            command.argv,
            [std::fs::canonicalize(temp.path.join("team/gh"))
                .unwrap()
                .into_os_string()]
        );
        assert!(resolve(
            None,
            &format!(
                "{}:{}",
                temp.path.join("real").display(),
                temp.path.join("bin").display()
            ),
            None,
            Some("example-user"),
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn detection_is_strict_for_trust_and_broad_for_skipping() {
        use std::os::unix::fs::PermissionsExt as _;
        for (name, text) in not_wrappers() {
            let temp = crate::summarize_core::TempDir::new("wrkviz-gh-detect-").unwrap();
            script(&temp.path.join("bin/gh"), &text);
            let why = resolve(
                None,
                &temp.path.join("bin").display().to_string(),
                None,
                Some("example-user"),
            )
            .unwrap_err();
            assert!(why.contains("gh-paced-wrapper/v1"), "{name}: {why}");
        }
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-detect-").unwrap();
        // A binary, however many marker bytes it carries.
        bytes(
            &temp.path.join("bin/gh"),
            &[elf_file().as_slice(), &b" # gh-paced-wrapper/v1"[..]].concat(),
        );
        assert!(resolve(
            None,
            &temp.path.join("bin").display().to_string(),
            None,
            Some("example-user")
        )
        .is_err());
        for (index, shebang) in [
            "#!/bin/sh",
            "#!/usr/bin/env bash",
            "#!/usr/bin/env -S bash -e",
        ]
        .iter()
        .enumerate()
        {
            let directory = temp.path.join(format!("shell{index}"));
            script(
                &directory.join("gh"),
                &format!(
                    "{shebang}\n{}{V1_EXEC}",
                    V1_HEAD.split_once('\n').unwrap().1
                ),
            );
            let command = resolve(
                None,
                &directory.display().to_string(),
                None,
                Some("example-user"),
            )
            .unwrap();
            assert_eq!(
                command.argv,
                [std::fs::canonicalize(directory.join("gh"))
                    .unwrap()
                    .into_os_string()]
            );
        }
        // Execute-only is how a real binary can stand, even when the bytes
        // nobody can read would have declared the contract.
        let candidate = script(&temp.path.join("only/gh"), &format!("{V1_HEAD}{V1_EXEC}"));
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o111)).unwrap();
        if std::fs::File::open(&candidate).is_err() {
            assert!(resolve(
                None,
                &temp.path.join("only").display().to_string(),
                None,
                Some("example-user")
            )
            .is_err());
            // With gh-paced present that same file is the real gh it looks like.
            let paced = program(&temp.path.join("paced/gh-paced"), "");
            let command = resolve(
                None,
                &format!(
                    "{}:{}",
                    temp.path.join("paced").display(),
                    temp.path.join("only").display()
                ),
                Some(paced.clone()),
                Some("example-user"),
            )
            .unwrap();
            assert!(command
                .argv
                .contains(&std::fs::canonicalize(&candidate).unwrap().into_os_string()));
            assert!(resolve(
                None,
                &temp.path.join("only").display().to_string(),
                Some(paced),
                None
            )
            .unwrap_err()
            .contains("no GitHub account is configured"));
        }
        // The opposite direction: an unmarked comment script still gets
        // skipped when choosing the real gh, as does an unmarked wrapper.
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-skip-").unwrap();
        let paced = program(&temp.path.join("paced/gh-paced"), "");
        script(&temp.path.join("wrapper/gh"), &not_wrappers()[0].1);
        script(&temp.path.join("custom/gh"), &not_wrappers()[1].1);
        let real = program(&temp.path.join("real/gh"), "echo active\n");
        let command = resolve(
            None,
            &format!(
                "{}:{}:{}:{}",
                temp.path.join("paced").display(),
                temp.path.join("wrapper").display(),
                temp.path.join("custom").display(),
                temp.path.join("real").display()
            ),
            Some(paced.clone()),
            Some("example-user"),
        )
        .unwrap();
        assert_eq!(
            command.argv,
            [
                std::fs::canonicalize(&paced).unwrap().into_os_string(),
                "--account".into(),
                "example-user".into(),
                "--hostname".into(),
                "github.com".into(),
                "--real-gh".into(),
                std::fs::canonicalize(&real).unwrap().into_os_string(),
                "--".into(),
            ]
        );
        // The shipped gh-team declares the contract.
        let gh_team = Path::new(env!("CARGO_MANIFEST_DIR")).join("../gh-paced/gh-team");
        if gh_team.is_file() {
            assert!(declared_wrapper(&gh_team));
        }
    }

    // Invalid hosts, identical to the Python table: the spellings that
    // normalize to empty, the ones normalization laundered into accepted
    // spellings, and the trimming corners where the editions disagreed.
    const INVALID_HOSTS: &[&str] = &[
        ".",
        ":",
        ".:",
        ":443",
        ".:443",
        "github.com:443:443",
        "tenant:443.",
        "github.com..",
        "github.com::",
        "github.com:443.",
        "x.example:8443:",
        "github.com:443:",
        "-tenant.ghe.com",
        "tenant-.ghe.com",
        "tenant..ghe.com",
        "tenant.ghe.com:0",
        "tenant.ghe.com:65536",
        "user:PLANTED9X7@tenant.ghe.com",
        "https://tenant.ghe.com",
        "tenant.ghe.com/repos",
        "\u{a0}tenant.ghe.com",
        "tenant.ghe.com\u{a0}",
        "\u{1c}tenant.ghe.com",
        "tenant.ghe.com\u{1c}",
        "te nant.ghe.com",
    ];

    #[cfg(unix)]
    #[test]
    fn an_invalid_host_refuses_in_both_branches_and_both_orders() {
        let long_label = format!("{}.com", "a".repeat(64));
        for branch in ["paced", "wrapper"] {
            let temp = crate::summarize_core::TempDir::new("wrkviz-gh-invalid-").unwrap();
            let record = temp.path.join("record");
            let (path, paced) = if branch == "paced" {
                let paced = recorder(&temp.path.join("paced/gh-paced"), &record, "");
                (temp.path.join("paced").display().to_string(), Some(paced))
            } else {
                let wrapper = v1_wrapper(&temp.path.join("team"), &record, "");
                std::fs::rename(wrapper, temp.path.join("team/gh")).unwrap();
                (temp.path.join("team").display().to_string(), None)
            };
            for invalid in INVALID_HOSTS.iter().copied().chain([long_label.as_str()]) {
                for (variable, host, team) in [
                    ("GH_HOST", Some(invalid), None),
                    ("GH_TEAM_HOST", None, Some(invalid)),
                ] {
                    let why =
                        resolve_hosts(None, &path, paced.clone(), Some("example-user"), host, team)
                            .unwrap_err();
                    assert!(
                        why.contains(&format!("{variable}=<invalid host> isn't a hostname")),
                        "{branch} {invalid:?}: {why}"
                    );
                    assert!(!why.contains("PLANTED9X7"), "{why}");
                }
            }
            // `.` used to become an empty host read as github.com, and it
            // ran on the tenant in one order while refusing in the other.
            for (host, team) in [
                (Some("."), None),
                (Some("."), Some("tenant.ghe.com")),
                (Some("tenant.ghe.com"), Some(".")),
                (Some("github.com:443:443"), Some("github.com")),
                (Some("github.com"), Some("tenant:443.")),
            ] {
                assert!(resolve_hosts(
                    None,
                    &path,
                    paced.clone(),
                    Some("example-user"),
                    host,
                    team
                )
                .unwrap_err()
                .contains("isn't a hostname"));
            }
            assert!(!record.exists());
        }
    }

    #[test]
    fn the_override_split_matches_python_shlex() {
        // Identical to the Python table, empty arguments included. Every
        // program carries a slash, so the table stays about splitting: a
        // bare word now has to name a file in a nonempty PATH entry, and
        // the test below owns that reading in both editions.
        for (text, expected) in [
            ("/opt/gh \"\" x", vec!["/opt/gh", "", "x"]),
            ("/opt/gh ''", vec!["/opt/gh", ""]),
            ("\"/opt/my gh\" --x", vec!["/opt/my gh", "--x"]),
            (r"/opt/a\ b c", vec!["/opt/a b", "c"]),
            (r#""/a\$b""#, vec![r"/a\$b"]),
            (r"'/a\b'", vec![r"/a\b"]),
            ("/a #b", vec!["/a", "#b"]),
            ("/a\tb", vec!["/a", "b"]),
            ("/a\x0bb", vec!["/a\x0bb"]),
            ("/a\rb", vec!["/a", "b"]),
        ] {
            let command = resolve(Some(text), "", None, None).unwrap();
            assert_eq!(command.argv, expected, "{text:?}");
        }
        for text in ["\"a", "'a", "a\\", "\"\"", "\"\" x", "'' x"] {
            assert!(resolve(Some(text), "", None, None).is_err(), "{text:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_identity_refuses_and_a_non_utf8_path_runs_the_judged_file() {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-utf8-").unwrap();
        program(&temp.path.join("real/gh"), "echo active\n");
        let path = temp.path.join("real").into_os_string();
        let bad = |prefix: &str| {
            let mut bytes = prefix.as_bytes().to_vec();
            bytes.push(0xff);
            OsString::from_vec(bytes)
        };
        for (override_, account, host, team) in [
            (None, Some(bad("acct-")), None, None),
            (
                None,
                Some("example-user".into()),
                Some(bad("tenant-")),
                None,
            ),
            (
                None,
                Some("example-user".into()),
                None,
                Some(bad("tenant-")),
            ),
            (Some(bad("/opt/gh-")), None, None, None),
        ] {
            let why =
                resolve_gh_from(override_, &path, None, account, host, team, None).unwrap_err();
            assert!(why.contains("isn't valid UTF-8"), "{why}");
        }

        // A wrapper under a non-UTF-8 directory, beside a planted decoy
        // under the replacement-character spelling `display()` produced.
        let record = temp.path.join("record");
        let stray = temp.path.join("stray");
        let mut bad_dir = temp.path.clone().into_os_string().into_vec();
        bad_dir.extend_from_slice(b"/bad-\xff");
        let bad_dir = PathBuf::from(OsString::from_vec(bad_dir));
        let decoy = temp.path.join("bad-\u{fffd}");
        let paced = recorder(&temp.path.join("off-path/gh-paced"), &record, "");
        script(
            &bad_dir.join("gh"),
            &format!(
                "#!/bin/bash\n# gh-paced-wrapper/v1\npaced=\"{}\"\n\
                 exec \"$paced\" --account \"$GH_PACED_ACCOUNT\" \
                 --hostname \"$GH_HOST\" -- \"$@\"\n",
                paced.display()
            ),
        );
        recorder(&decoy.join("gh"), &stray, "");
        let command = resolve_gh_from(
            None,
            bad_dir.as_os_str(),
            None,
            Some("example-user".into()),
            None,
            None,
            None,
        )
        .unwrap();
        assert!(
            command.argv[0].as_bytes().ends_with(b"bad-\xff/gh"),
            "{:?}",
            command.argv[0]
        );
        spawn(&command, &["pr", "list"]);
        assert!(std::fs::read_to_string(&record)
            .unwrap()
            .contains("pr list"));
        assert!(!stray.exists(), "the replacement-character decoy ran");
    }

    #[cfg(unix)]
    #[test]
    fn no_account_never_spawns_the_current_directorys_gh() {
        // Spawn whatever resolution returns, in a working directory holding
        // a recorder gh: a bare "gh" ran that recorder for every PATH here,
        // and an unset PATH is the empty string by the time the resolver
        // sees it.
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-bare-").unwrap();
        let stray = temp.path.join("stray");
        let record = temp.path.join("record");
        recorder(&temp.path.join("work/gh"), &stray, "");
        recorder(&temp.path.join("real/gh"), &record, "");
        for path in ["", ":", ":/nonexistent-xyz"] {
            if let Ok(command) = resolve(None, path, None, None) {
                let _ = std::process::Command::new(&command.argv[0])
                    .args(&command.argv[1..])
                    .args(["pr", "list"])
                    .current_dir(temp.path.join("work"))
                    .env_clear()
                    .env("PATH", path)
                    .status();
                panic!("{path:?} resolved to {command:?}");
            }
            assert!(resolve(None, path, None, Some("  ")).is_err());
        }
        assert!(!stray.exists(), "the current directory's gh ran");
        // A judged candidate between empty entries is the file that runs.
        let command = resolve(
            None,
            &format!(":{}:", temp.path.join("real").display()),
            None,
            None,
        )
        .unwrap();
        assert!(Path::new(&command.argv[0]).is_absolute());
        let mut child = std::process::Command::new(&command.argv[0]);
        child
            .args(["pr", "list"])
            .current_dir(temp.path.join("work"))
            .env_clear();
        let status = status(&mut child);
        assert!(status.success());
        assert!(std::fs::read_to_string(&record)
            .unwrap()
            .contains("argv=pr list"));
        assert!(!stray.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_whole_script_is_scanned_and_hardlinks_are_the_same_file() {
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-whole-").unwrap();
        let paced = program(&temp.path.join("paced/gh-paced"), "");
        let real = program(&temp.path.join("real/gh"), "echo active\n");
        let real_os = std::fs::canonicalize(&real).unwrap().into_os_string();
        // A mention far in, and mentions straddling a chunk boundary
        // itself: a 64-byte head and then 64 KiB reads end at 65600
        // and 131136, so a mention starting three bytes earlier is
        // what an overlap-free scan would miss. The older cases padded
        // by eye and straddled nothing. Identical in Python.
        for (index, at) in [70000usize, 65600, 131136].iter().enumerate() {
            let directory = temp.path.join(format!("wrap{index}"));
            let start = if index == 0 { *at } else { at - 3 };
            let mut text = b"#!/bin/bash\n#".to_vec();
            text.resize(start - b"\nexec /opt/".len(), b'x');
            text.extend_from_slice(b"\nexec /opt/gh-paced --account hardcoded\n");
            assert_eq!(&text[start..start + 8], b"gh-paced");
            bytes(&directory.join("gh"), &text);
            let command = resolve(
                None,
                &format!(
                    "{}:{}",
                    directory.display(),
                    temp.path.join("real").display()
                ),
                Some(paced.clone()),
                Some("example-user"),
            )
            .unwrap();
            assert!(command.argv.contains(&real_os), "{at}: {:?}", command.argv);
        }
        std::fs::create_dir_all(temp.path.join("linked")).unwrap();
        std::fs::hard_link(&paced, temp.path.join("linked/gh")).unwrap();
        let command = resolve(
            None,
            &format!(
                "{}:{}",
                temp.path.join("linked").display(),
                temp.path.join("real").display()
            ),
            Some(paced.clone()),
            Some("example-user"),
        )
        .unwrap();
        assert!(command.argv.contains(&real_os), "{:?}", command.argv);
        // A configured real gh meets the same judgement: the hardlink
        // and a wrapper script refuse by name, while a clean file and
        // a missing one stand as spelled.
        let wrapper = script(
            &temp.path.join("wrapper-gh"),
            "#!/bin/bash\nexec gh-paced --account someone -- \"$@\"\n",
        );
        for configured in [temp.path.join("linked/gh"), wrapper] {
            let why = resolve_gh_from(
                None,
                OsStr::new(""),
                Some(paced.clone()),
                Some("example-user".into()),
                None,
                None,
                Some(configured.into_os_string()),
            )
            .unwrap_err();
            assert!(why.contains("GH_PACED_REAL_GH"), "{why}");
        }
        for configured in [real.clone(), temp.path.join("no-such-gh")] {
            let command = resolve_gh_from(
                None,
                OsStr::new(""),
                Some(paced.clone()),
                Some("example-user".into()),
                None,
                None,
                Some(configured.clone().into_os_string()),
            )
            .unwrap();
            assert!(command.argv.contains(&configured.into_os_string()));
        }
        script(
            &temp.path.join("long/gh"),
            &format!("{V1_HEAD}#{}\n{V1_EXEC}", "x".repeat(70000)),
        );
        assert!(resolve(
            None,
            &temp.path.join("long").display().to_string(),
            None,
            Some("example-user")
        )
        .is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn deleting_the_shebang_doesnt_answer_as_the_real_gh() {
        // A spawn retries an ENOEXEC file through /bin/sh, so none of
        // these openings may answer as the real gh, on a PATH candidate
        // or a configured one, while a plausible ELF carrying the word
        // still answers. Identical in Python.
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-openings-").unwrap();
        let paced = program(&temp.path.join("paced/gh-paced"), "");
        let real = program(&temp.path.join("real/gh"), "echo active\n");
        let real_os = std::fs::canonicalize(&real).unwrap().into_os_string();
        let body: &[u8] = b"exec /elsewhere/gh-paced --account somebody-else -- \"$@\"\n";
        for (name, opening) in [
            ("shebangless", &b""[..]),
            ("bom", &b"\xef\xbb\xbf#!/bin/bash\n"[..]),
            ("blank-line", &b"\n#!/bin/bash\n"[..]),
            ("space", &b" #!/bin/bash\n"[..]),
            ("bare-elf", &b"\x7fELF\n"[..]),
            ("pe", &b"MZ\n"[..]),
            ("macho", &b"\xcf\xfa\xed\xfe\n"[..]),
            ("zip", &b"PK\x03\x04\n"[..]),
        ] {
            let candidate = bytes(&temp.path.join(name).join("gh"), &[opening, body].concat());
            let command = resolve(
                None,
                &format!(
                    "{}:{}",
                    candidate.parent().unwrap().display(),
                    temp.path.join("real").display()
                ),
                Some(paced.clone()),
                Some("example-user"),
            )
            .unwrap();
            assert!(
                command.argv.contains(&real_os),
                "{name}: {:?}",
                command.argv
            );
            let why = resolve_gh_from(
                None,
                OsStr::new(""),
                Some(paced.clone()),
                Some("example-user".into()),
                None,
                None,
                Some(candidate.into_os_string()),
            )
            .unwrap_err();
            assert!(why.contains("GH_PACED_REAL_GH"), "{name}: {why}");
        }
        let elf = bytes(&temp.path.join("elf/gh"), &elf_file());
        let command = resolve(
            None,
            &format!(
                "{}:{}",
                temp.path.join("elf").display(),
                temp.path.join("real").display()
            ),
            Some(paced.clone()),
            Some("example-user"),
        )
        .unwrap();
        assert_eq!(
            command.argv[command.argv.len() - 3..],
            [
                OsString::from("--real-gh"),
                std::fs::canonicalize(&elf).unwrap().into_os_string(),
                OsString::from("--")
            ]
        );
        // The stated limit of that skip, so the guides can't quietly
        // promise more: the same header with a foreign machine and a
        // newline in the identification bytes, in front of a shell
        // script naming gh-paced, still skips the scan and answers on
        // a PATH candidate and a configured one alike. The kernel
        // answers ENOEXEC for it and gh-paced's pre-exec spawn ran the
        // script through /bin/sh in a probe, which is why this sits
        // with the hostile-configuration limits rather than with the
        // accidental wrappers above. Identical in Python.
        let mut crafted = elf_file();
        crafted.truncate(crafted.len() - b"gh-paced".len());
        crafted[7] = b'\n';
        crafted[18..20].copy_from_slice(&10u16.to_le_bytes());
        crafted
            .extend_from_slice(b"\nexec /elsewhere/gh-paced --account somebody-else -- \"$@\"\n");
        let polyglot = bytes(&temp.path.join("polyglot/gh"), &crafted);
        let want = [
            OsString::from("--real-gh"),
            std::fs::canonicalize(&polyglot).unwrap().into_os_string(),
            OsString::from("--"),
        ];
        let command = resolve(
            None,
            &format!(
                "{}:{}",
                temp.path.join("polyglot").display(),
                temp.path.join("real").display()
            ),
            Some(paced.clone()),
            Some("example-user"),
        )
        .unwrap();
        assert_eq!(command.argv[command.argv.len() - 3..], want);
        let command = resolve_gh_from(
            None,
            OsStr::new(""),
            Some(paced),
            Some("example-user".into()),
            None,
            None,
            Some(polyglot.into_os_string()),
        )
        .unwrap();
        assert_eq!(command.argv[command.argv.len() - 3..], want);
    }

    #[cfg(unix)]
    #[test]
    fn script_shapes_agree_with_the_python_mirror() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-shapes-").unwrap();
        let body = V1_HEAD.split_once('\n').unwrap().1;
        let answers = |directory: &Path| {
            resolve(
                None,
                &directory.display().to_string(),
                None,
                Some("example-user"),
            )
            .is_ok()
        };
        for (index, shebang) in [
            "#!/bin/bash",
            "#!/usr/bin/env bash",
            "#!/usr/bin/env -S bash -e",
            "#!/usr/bin/env -i bash",
            "#!/usr/bin/env -u FOO bash",
            "#!/usr/bin/env -i -u FOO -uBAR FOO=1 bash",
            "#!/usr/bin/env -- bash",
            "#!/usr/bin/env NAME=value bash",
            "#! /bin/sh -e",
        ]
        .iter()
        .enumerate()
        {
            let directory = temp.path.join(format!("shell{index}"));
            script(
                &directory.join("gh"),
                &format!("{shebang}\n{body}{V1_EXEC}"),
            );
            assert!(answers(&directory), "{shebang}");
        }
        for (index, shebang) in [
            "#!/usr/bin/env -u",
            "#!/usr/bin/env -Z bash",
            "#!/usr/bin/env FOO=1 -i bash",
            "#!/usr/bin/env -0 bash",
            "#!/usr/bin/env -u FOO",
            "#!/usr/bin/python3",
        ]
        .iter()
        .enumerate()
        {
            let directory = temp.path.join(format!("notshell{index}"));
            script(
                &directory.join("gh"),
                &format!("{shebang}\n{body}{V1_EXEC}"),
            );
            assert!(!answers(&directory), "{shebang}");
        }
        // The continuation case is part of the table.
        let exec_shapes: Vec<String> = vec![
            V1_EXEC.into(),
            "exec -c \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n".into(),
            "exec -l \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n".into(),
            "exec -a name \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n".into(),
            "exec -cla name \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n".into(),
            "exec -- \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n".into(),
            "exec \"$paced\" --account \"$a\" \\\n    --hostname \"$h\" -- \"$@\"\n".into(),
        ];
        for (index, shape) in exec_shapes.iter().enumerate() {
            let directory = temp.path.join(format!("exec{index}"));
            script(&directory.join("gh"), &format!("{V1_HEAD}{shape}"));
            assert!(answers(&directory), "{shape}");
        }
        for (index, shape) in [
            "exec -- \"$paced\" --account \"$a\" --hostname \"$h\" \"$@\"\n",
            "exec -z \"$paced\" --account \"$a\" --hostname \"$h\" -- \"$@\"\n",
            "exec -a\n",
        ]
        .iter()
        .enumerate()
        {
            let directory = temp.path.join(format!("notexec{index}"));
            script(&directory.join("gh"), &format!("{V1_HEAD}{shape}"));
            assert!(!answers(&directory), "{shape}");
        }
        // CRLF is a script; CR-only and U+2028 are one line to a shell.
        let text = format!("{V1_HEAD}{V1_EXEC}");
        script(&temp.path.join("crlf/gh"), &text.replace('\n', "\r\n"));
        assert!(answers(&temp.path.join("crlf")));
        script(&temp.path.join("cr/gh"), &text.replace('\n', "\r"));
        assert!(!answers(&temp.path.join("cr")));
        script(&temp.path.join("u2028/gh"), &text.replace('\n', "\u{2028}"));
        assert!(!answers(&temp.path.join("u2028")));
        // An execute bit this user can't use doesn't answer: any-bit chose
        // a wrapper at 0o001 that os.access skipped.
        let candidate = script(&temp.path.join("bin/gh"), &text);
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o001)).unwrap();
        let real = program(&temp.path.join("real/gh"), "echo active\n");
        if std::process::Command::new(&candidate).status().is_err() {
            let command = resolve(
                None,
                &format!(
                    "{}:{}",
                    temp.path.join("bin").display(),
                    temp.path.join("real").display()
                ),
                None,
                None,
            )
            .unwrap();
            assert_eq!(
                command.argv,
                [std::fs::canonicalize(&real).unwrap().into_os_string()]
            );
        }
    }

    #[test]
    fn a_copied_binary_doesnt_prefer_its_build_checkout() {
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-root-").unwrap();
        let checkout = temp.path.join("checkout");
        std::fs::create_dir_all(checkout.join("rs/gh-paced")).unwrap();
        std::fs::write(checkout.join("rs/gh-paced/Cargo.toml"), "").unwrap();
        let built = checkout.join("rs/target/x86_64-unknown-linux-gnu/release/wrkvizd");
        std::fs::create_dir_all(built.parent().unwrap()).unwrap();
        std::fs::write(&built, "").unwrap();
        assert_eq!(source_root_from_exe(&built), Some(checkout.clone()));
        // The same binary copied out finds no checkout, however long the
        // build one survives, and neither does one sitting in the checkout
        // outside its build tree.
        let copied = temp.path.join("bin/wrkvizd");
        std::fs::create_dir_all(copied.parent().unwrap()).unwrap();
        std::fs::copy(&built, &copied).unwrap();
        assert_eq!(source_root_from_exe(&copied), None);
        assert_eq!(source_root_from_exe(&checkout.join("wrkvizd")), None);
    }

    #[cfg(unix)]
    #[test]
    fn wrkviz_spawns_the_wrapper_with_the_configured_host() {
        // Wrkviz pins github.com in its api line, so a wrapper that lost the
        // host would quietly answer there as the same login name instead of
        // letting gh-paced refuse.
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-spawn-").unwrap();
        let record = temp.path.join("record");
        let wrapper = v1_wrapper(
            &temp.path.join("team"),
            &record,
            "HTTP/2.0 200 OK\\r\\n\\r\\n{}",
        );
        std::fs::rename(wrapper, temp.path.join("team/gh")).unwrap();
        let command = resolve_hosts(
            None,
            &temp.path.join("team").display().to_string(),
            None,
            Some(" example-user "),
            Some("Tenant.GHE.com.:0443"),
            None,
        )
        .unwrap();
        let response = gh_api_get_from(
            command,
            "https://api.github.com/repos/o/r/pulls/1",
            &[],
            5.0,
        )
        .unwrap();
        assert_eq!(response.status, 200);
        let seen = std::fs::read_to_string(&record).unwrap();
        assert!(
            seen.contains(
                "argv=--account example-user --hostname tenant.ghe.com -- api \
                 --hostname github.com --include"
            ),
            "{seen}"
        );
        assert!(
            seen.contains("account=example-user\nhost=tenant.ghe.com\nteam=tenant.ghe.com\n"),
            "{seen}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_bare_override_never_spawns_the_current_directorys_gh() {
        // The guide recommends AGENT_UTILS_GH=gh, and that spelling came
        // back as the word itself: a spawn then read an empty PATH entry
        // as the working directory and ran the planted ./gh. The same
        // cases stand in Python.
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-override-").unwrap();
        let stray = temp.path.join("stray");
        let record = temp.path.join("record");
        recorder(&temp.path.join("work/gh"), &stray, "");
        recorder(&temp.path.join("real/gh"), &record, "");
        for path in ["", ":", ":/nope", "/nope"] {
            if let Ok(command) = resolve(Some("gh"), path, None, None) {
                let _ = std::process::Command::new(&command.argv[0])
                    .args(&command.argv[1..])
                    .args(["pr", "list"])
                    .current_dir(temp.path.join("work"))
                    .env_clear()
                    .env("PATH", path)
                    .status();
                panic!("{path:?} resolved to {command:?}");
            }
            assert!(resolve(Some("gh"), path, None, None)
                .unwrap_err()
                .contains("AGENT_UTILS_GH: gh isn't"));
        }
        assert!(!stray.exists(), "the current directory's gh ran");

        let real = std::fs::canonicalize(temp.path.join("real/gh")).unwrap();
        // An account and a host nobody could validate don't change the
        // choice: the override is the documented escape hatch, and only
        // its file naming got honest.
        let command = resolve_hosts(
            Some("gh"),
            &format!(":{}:", temp.path.join("real").display()),
            None,
            Some("example-user"),
            Some("x.example:8443:"),
            None,
        )
        .unwrap();
        assert_eq!(command.argv, [real.clone().into_os_string()]);
        assert!(command.env.is_empty());
        spawn(&command, &["pr", "list"]);
        assert!(std::fs::read_to_string(&record)
            .unwrap()
            .contains("argv=pr list"));
        assert!(!stray.exists());

        // Only the first word is the program this code spawns. Later words
        // stand verbatim, quoting makes one bare name with a space in it,
        // and with no shell in sight an env-style assignment is the
        // program being looked for.
        recorder(&temp.path.join("real/my gh"), &record, "");
        recorder(&temp.path.join("real/env"), &record, "");
        let path = temp.path.join("real").display().to_string();
        assert_eq!(
            resolve(Some("gh pr gh --flag"), &path, None, None)
                .unwrap()
                .argv,
            [
                real.clone().into_os_string(),
                "pr".into(),
                "gh".into(),
                "--flag".into()
            ]
        );
        assert_eq!(
            resolve(Some("\"my gh\" --x"), &path, None, None)
                .unwrap()
                .argv,
            [
                std::fs::canonicalize(temp.path.join("real/my gh"))
                    .unwrap()
                    .into_os_string(),
                "--x".into()
            ]
        );
        assert_eq!(
            resolve(Some("env FOO=1 gh"), &path, None, None)
                .unwrap()
                .argv,
            [
                std::fs::canonicalize(temp.path.join("real/env"))
                    .unwrap()
                    .into_os_string(),
                "FOO=1".into(),
                "gh".into()
            ]
        );
        assert!(resolve(Some("FOO=1 gh"), &path, None, None)
            .unwrap_err()
            .contains("FOO=1 isn't"));
        for text in ["/no-such/gh --x", "./gh", "tools/gh"] {
            assert_eq!(
                resolve(Some(text), ":/nope", None, None).unwrap().argv[0],
                text.split_whitespace().next().unwrap()
            );
        }

        // A relative entry counts from this process's directory, which
        // tests share, so it's spelled from wherever this process stands.
        let here = std::env::current_dir().unwrap();
        let mut relative = PathBuf::new();
        for _ in here.components().skip(1) {
            relative.push("..");
        }
        relative.push(temp.path.join("real").strip_prefix("/").unwrap());
        assert_eq!(
            resolve(Some("gh"), &relative.display().to_string(), None, None)
                .unwrap()
                .argv,
            [real.into_os_string()]
        );
        // A non-UTF-8 entry runs the judged file rather than its decoy.
        let mut bad = temp.path.clone().into_os_string().into_vec();
        bad.extend_from_slice(b"/bad-\xff");
        let bad = PathBuf::from(OsString::from_vec(bad));
        recorder(&bad.join("gh"), &record, "");
        recorder(&temp.path.join("bad-\u{fffd}/gh"), &stray, "");
        let command = resolve_gh_from(
            Some("gh".into()),
            bad.as_os_str(),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(command.argv[0].as_bytes().ends_with(b"bad-\xff/gh"));
        spawn(&command, &["pr", "list"]);
        assert!(!stray.exists());

        // The spawn seat refuses an empty command before `api` can become
        // the program, as Python's GhCommand does at construction.
        let Err(why) = gh_api_get_from(
            GhCommand {
                argv: Vec::new(),
                env: Vec::new(),
            },
            "https://api.github.com/repos/o/r/pulls/1",
            &[],
            5.0,
        ) else {
            panic!("an empty command spawned something");
        };
        assert!(why.contains("names no program"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn a_bare_configured_real_gh_is_the_judged_file() {
        // Judging Path::new("gh") read ./gh, while gh-paced would have
        // searched PATH for the word it was handed. Identical in Python,
        // where a wrapper planted in the working directory tells the two
        // readings apart; here the judged file itself is the assertion.
        let temp = crate::summarize_core::TempDir::new("wrkviz-gh-real-").unwrap();
        let paced = program(&temp.path.join("paced/gh-paced"), "");
        let real = program(&temp.path.join("real/gh"), "echo active\n");
        let resolve_real = |path: &str, configured: &str| {
            resolve_gh_from(
                None,
                OsStr::new(path),
                Some(paced.clone()),
                Some("example-user".into()),
                None,
                None,
                Some(configured.into()),
            )
        };
        let path = format!(
            ":{}:{}",
            temp.path.join("paced").display(),
            temp.path.join("real").display()
        );
        let command = resolve_real(&path, "gh").unwrap();
        assert_eq!(
            command.argv[command.argv.len() - 3..],
            [
                OsString::from("--real-gh"),
                std::fs::canonicalize(&real).unwrap().into_os_string(),
                OsString::from("--")
            ]
        );
        // No nonempty entry holds it: the resolver refuses by name, where
        // a slash-carrying missing file still stands for gh-paced.
        let why = resolve_real(
            &format!(":{}:/nope", temp.path.join("paced").display()),
            "gh",
        )
        .unwrap_err();
        assert!(why.contains("GH_PACED_REAL_GH: gh isn't"), "{why}");
        let command = resolve_real(&path, "/no-such/gh").unwrap();
        assert!(command.argv.contains(&OsString::from("/no-such/gh")));
        script(
            &temp.path.join("wrap/gh"),
            "#!/bin/bash\nexec gh-paced --account someone -- \"$@\"\n",
        );
        let why = resolve_real(
            &format!(
                "{}:{}",
                temp.path.join("paced").display(),
                temp.path.join("wrap").display()
            ),
            "gh",
        )
        .unwrap_err();
        assert!(why.contains("GH_PACED_REAL_GH names"), "{why}");
    }
}
