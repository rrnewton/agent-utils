//! Bounded GitHub pull-request metadata: cache records, the
//! `gh api --include` transport, and conditional fetches. The Rust
//! mirror of `wrkviz.github_metadata` + `wrkviz.gh_resolve`.

use crate::json::{as_object, as_string, read_json};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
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
/// The Rust mirror of Python's `GhCommand`. Append gh's own arguments to
/// `argv` and hand `env` to `Command::envs` for the gh child only. The
/// environment lives beside the argv rather than in a `/usr/bin/env`
/// prefix, because allowlists key on the program a wrapper sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhCommand {
    /// The argv prefix; gh's own arguments follow it.
    pub argv: Vec<String>,
    /// Identity pairs for the gh child, empty on the explicit and
    /// no-account routes.
    pub env: Vec<(String, String)>,
}

/// The exact marker line a v1 gh-paced wrapper declares.
pub const WRAPPER_MARKER: &str = "# gh-paced-wrapper/v1";

/// A hostname in the form gh-paced compares: lower case, no trailing dot.
///
/// This mirrors `normalize_hostname` in `rs/gh-paced/src/identity.rs` and
/// in the Python resolver, odd corners included, because all three have to
/// agree on whether `$GH_HOST` and `$GH_TEAM_HOST` name one host.
pub fn normalize_hostname(host: &str) -> String {
    let host = host.trim().to_ascii_lowercase();
    let host = host.strip_suffix(':').map_or(host.clone(), str::to_string);
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            match port.parse::<u32>() {
                Ok(443) => name.to_string(),
                Ok(n) => format!("{name}:{n}"),
                Err(_) => format!("{name}:{port}"),
            }
        }
        _ => host.strip_suffix('.').unwrap_or(&host).to_string(),
    }
}

/// A normalized host as a refusal may show it, or `<invalid host>`.
///
/// Only a hostname keeps its spelling, which is the rule gh-paced's own
/// refusals follow and the Python resolver's `_shown_host` mirrors:
/// `GH_HOST=user:secret@tenant` used to put the secret in the conflict
/// error, and a port spelled with thousands of digits put the whole
/// thing there too. This judges the display only. An invalid host still
/// travels to gh-paced when nothing disagrees with it, because the
/// resolver doesn't keep a second validator for the decision itself,
/// and a huge port already stays as spelled in [`normalize_hostname`]
/// for gh-paced to refuse.
fn shown_host(host: &str) -> &str {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, Some(port))
        }
        _ => (host, None),
    };
    let valid_port = port
        .is_none_or(|p| p.len() <= 5 && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n)));
    let valid_name = !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    if valid_port && valid_name {
        host
    } else {
        "<invalid host>"
    }
}

/// The one host `$GH_HOST` and `$GH_TEAM_HOST` agree on, or a refusal.
fn configured_host(gh_host: Option<&str>, team_host: Option<&str>) -> Result<String, String> {
    let named: Vec<(&str, String)> = [("GH_HOST", gh_host), ("GH_TEAM_HOST", team_host)]
        .into_iter()
        .filter_map(|(variable, value)| {
            value
                .filter(|value| !value.trim().is_empty())
                .map(|value| (variable, normalize_hostname(value)))
        })
        .collect();
    if named.len() > 1 && named[0].1 != named[1].1 {
        let spellings = named
            .iter()
            .map(|(variable, host)| format!("{variable}={}", shown_host(host)))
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

fn which(program: &str, path_env: &str) -> Option<PathBuf> {
    // Empty entries are skipped rather than treated as the current
    // directory the way execvp treats them, so this isn't plain PATH
    // order: it's the first match in a nonempty entry, canonicalized now
    // so a relative entry or a later directory change can't redirect it.
    for directory in path_env.split(':') {
        if directory.is_empty() {
            continue;
        }
        if let Some(resolved) = canonical(&Path::new(directory).join(program)) {
            return Some(resolved);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn source_root() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    if root.join("rs/gh-paced/Cargo.toml").is_file() {
        return Some(root.to_path_buf());
    }
    None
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

fn read_head(path: &Path) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = vec![0u8; 64 * 1024];
    let read = file.read(&mut head).unwrap_or(0);
    head.truncate(read);
    Some(head)
}

/// True for a readable script that names gh-paced anywhere, comments included.
///
/// This broad check answers only "don't wrap this again" when the resolver
/// chooses the real gh. Skipping a script whose whole body is a comment
/// costs a candidate, while wrapping an unmarked custom wrapper proves one
/// account outside and lets the inner wrapper drop those tokens and prove
/// whatever account it hard-codes. Trusting a script to answer alone is
/// the strict question, and [`declared_wrapper`] asks it. A file nobody
/// can read proves neither thing: execute-only is how a real binary can
/// stand, while a script in that state can't even be run by its interpreter.
fn might_wrap_gh_paced(path: &Path) -> bool {
    read_head(path).is_some_and(|head| {
        head.starts_with(b"#!") && head.windows(8).any(|window| window == b"gh-paced")
    })
}

fn shell_shebang(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("#!") else {
        return false;
    };
    let words: Vec<&str> = rest.split_whitespace().collect();
    let Some(first) = words.first() else {
        return false;
    };
    let mut program = first.rsplit('/').next().unwrap_or(first);
    if program == "env" {
        // `env -S bash -e` and `env NAME=value bash` both reach a shell.
        let Some(next) = words[1..]
            .iter()
            .find(|word| !word.starts_with('-') && !word.contains('='))
        else {
            return false;
        };
        program = next.rsplit('/').next().unwrap_or(next);
    }
    ["sh", "bash", "dash", "ksh", "zsh"].contains(&program)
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

/// True for a script that declares the v1 wrapper contract and is shaped like one.
///
/// The shape is a shell shebang, the exact marker line
/// `# gh-paced-wrapper/v1`, gh-paced named in code, and a non-comment
/// `exec` line carrying `--account`, `--hostname`, a standalone `--` and
/// `"$@"`. The marker covers what a shape can't show: read the account and
/// the host from the environment rather than hard-coding them, apply the
/// one host rule, drop the ambient token variables, pin `GH_PATH` to
/// itself, exec gh-paced, and don't dispatch on `argv[0]`. Any script can
/// copy a marker, and a dead exec after `exit 0` still passes, so this
/// doesn't prove the wrapper paces anything; it keeps a plain binary, a
/// stub and a passing comment from answering for a configured account, and
/// it isn't a defence against whoever controls `PATH`.
fn declared_wrapper(path: &Path) -> bool {
    let Some(head) = read_head(path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&head);
    let lines: Vec<&str> = text.lines().collect();
    let Some((shebang, rest)) = lines.split_first() else {
        return false;
    };
    if !shell_shebang(shebang) || !rest.iter().any(|line| line.trim() == WRAPPER_MARKER) {
        return false;
    }
    let code: Vec<&str> = rest
        .iter()
        .map(|line| code_part(line).trim())
        .filter(|line| !line.is_empty())
        .collect();
    if !code.iter().any(|line| line.contains("gh-paced")) {
        return false;
    }
    code.iter().any(|line| {
        let words: Vec<&str> = line
            .split_whitespace()
            .map(|word| word.strip_suffix(';').unwrap_or(word))
            .collect();
        words.first() == Some(&"exec")
            && words[1..]
                .iter()
                .any(|w| *w == "--account" || w.starts_with("--account="))
            && words[1..]
                .iter()
                .any(|w| *w == "--hostname" || w.starts_with("--hostname="))
            && words[1..].contains(&"--")
            && words[1..].contains(&"\"$@\"")
    })
}

fn real_gh(path_env: &str, paced: &Path, configured: Option<&str>) -> Option<String> {
    if let Some(configured) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(configured.to_string());
    }
    for directory in path_env.split(':') {
        if directory.is_empty() {
            continue;
        }
        let Some(resolved) = canonical(&Path::new(directory).join("gh")) else {
            continue;
        };
        if resolved == paced || might_wrap_gh_paced(&resolved) {
            continue;
        }
        return Some(resolved.display().to_string());
    }
    None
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
    host: Option<String>,
    team_host: Option<String>,
) -> Result<(String, String), String> {
    let account = account
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "no GitHub account is configured; set GH_PACED_ACCOUNT to the login this tool \
             should run as (and GH_HOST or GH_TEAM_HOST when it isn't stored for \
             github.com), or set AGENT_UTILS_GH to an explicit wrapper. The active gh \
             login isn't used, because it isn't a configuration"
                .to_string()
        })?;
    let host = configured_host(host.as_deref(), team_host.as_deref())?;
    Ok((account, host))
}

fn split_command(text: &str) -> Vec<String> {
    // Shell-word split sufficient for resolver overrides (quotes honored).
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                current.push(ch);
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Choose the command run as the GitHub CLI (gh-paced preferred).
///
/// `$AGENT_UTILS_GH` wins outright and carries no added environment. Else a
/// gh-paced build in this checkout, then one in a nonempty `PATH` entry,
/// wraps the real gh with the account configured in `$GH_PACED_ACCOUNT`, and
/// no account refuses rather than guessing an active login. With no gh-paced
/// anywhere, an account still isn't dropped quietly: `gh` answers only when
/// the first `gh` in a nonempty `PATH` entry declares the v1 wrapper
/// contract, which is how the sanctioned host setup links `gh-team` as `gh`
/// without necessarily installing gh-paced on `PATH`, and a plain, unmarked
/// or unreadable `gh` refuses instead. Without an account plain `gh` still
/// answers, because gh-paced stays optional for a tool somebody installed
/// alone; that route is neither paced nor identity-proved.
///
/// Every configured route carries `GH_PACED_ACCOUNT`, `GH_HOST` and
/// `GH_TEAM_HOST` in its environment, trimmed and normalized under the one
/// host rule, and candidates come back as canonical absolute paths. A file
/// swapped between the read and the exec remains possible; nothing here pins
/// the bytes.
pub fn resolve_gh() -> Result<GhCommand, String> {
    let path_env = std::env::var("PATH").unwrap_or_default();
    let paced = source_root()
        .and_then(|root| built_gh_paced(&root))
        .or_else(|| which("gh-paced", &path_env));
    resolve_gh_from(
        std::env::var("AGENT_UTILS_GH").ok(),
        &path_env,
        paced,
        std::env::var("GH_PACED_ACCOUNT").ok(),
        std::env::var("GH_HOST").ok(),
        std::env::var("GH_TEAM_HOST").ok(),
        std::env::var("GH_PACED_REAL_GH").ok(),
    )
}

fn resolve_gh_from(
    override_: Option<String>,
    path_env: &str,
    paced: Option<PathBuf>,
    account: Option<String>,
    host: Option<String>,
    team_host: Option<String>,
    configured_real: Option<String>,
) -> Result<GhCommand, String> {
    if let Some(override_) = override_
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let command = split_command(override_);
        if command.is_empty() {
            return Err("AGENT_UTILS_GH names no command".into());
        }
        return Ok(GhCommand {
            argv: command,
            env: Vec::new(),
        });
    }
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
        let real = real_gh(path_env, &paced, configured_real.as_deref());
        let mut command = vec![
            paced.display().to_string(),
            "--account".into(),
            account.clone(),
            "--hostname".into(),
            hostname.clone(),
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
    let candidate = which("gh", path_env);
    let Some(account) = account
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        // The absolute file when there's one; the bare name only when
        // there's nothing to find, where the spawn's own error is honest.
        return Ok(GhCommand {
            argv: vec![candidate
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "gh".into())],
            env: Vec::new(),
        });
    };
    let hostname = configured_host(host.as_deref(), team_host.as_deref())?;
    if let Some(candidate) = candidate.filter(|path| declared_wrapper(path)) {
        return Ok(GhCommand {
            argv: vec![candidate.display().to_string()],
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
    command: Vec<String>,
    path: &str,
    headers: &[(String, String)],
) -> Result<Vec<String>, String> {
    let mut argv: Vec<String> = command;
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
        argv.push(format!("{name}: {value}"));
    }
    argv.push(path.trim_start_matches('/').to_string());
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
        normalize_hostname, resolve_gh_from, GhCommand,
    };
    use std::path::{Path, PathBuf};

    fn program(path: &Path, body: &str) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path.to_path_buf()
    }

    fn script(path: &Path, text: &str) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path.to_path_buf()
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

    fn spawn(command: &GhCommand, args: &[&str]) {
        let status = std::process::Command::new(&command.argv[0])
            .args(&command.argv[1..])
            .args(args)
            .env_clear()
            .envs(command.env.iter().cloned())
            .status()
            .unwrap();
        assert!(status.success(), "{command:?}");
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
            override_.map(str::to_string),
            path,
            paced,
            account.map(str::to_string),
            host.map(str::to_string),
            team_host.map(str::to_string),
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
        // the canonical file; nothing to find keeps the bare name.
        let canonical = std::fs::canonicalize(&real).unwrap();
        assert_eq!(
            resolve(None, &path, None, None).unwrap().argv,
            [canonical.display().to_string()]
        );
        assert_eq!(
            resolve(None, &path, None, Some("  ")).unwrap().argv,
            [canonical.display().to_string()]
        );
        assert_eq!(resolve(None, &empty, None, None).unwrap().argv, ["gh"]);
        assert_eq!(resolve(None, ":", None, None).unwrap().argv, ["gh"]);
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
        // The Python table's hostile hosts: only a hostname keeps its
        // spelling in a conflict, and a huge port stays as spelled in
        // the normaliser for gh-paced to refuse.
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
            let why = configured_host(Some(hostile), Some("other.ghe.com")).unwrap_err();
            assert!(!why.contains("PLANTED9X7"), "{why}");
            assert!(why.contains("GH_HOST=<invalid host>"), "{why}");
            assert!(why.contains("GH_TEAM_HOST=other.ghe.com"), "{why}");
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
            let status = std::process::Command::new(&command.argv[0])
                .args(&command.argv[1..])
                .args(["pr", "list"])
                .current_dir(temp.path.join("work"))
                .env_clear()
                .envs(command.env.iter().cloned())
                .status()
                .unwrap();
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
                .display()
                .to_string()]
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
                .display()
                .to_string()]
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
        std::fs::create_dir_all(temp.path.join("bin")).unwrap();
        std::fs::write(
            temp.path.join("bin/gh"),
            b"\x7fELF\x02\x01\x01\x00# gh-paced-wrapper/v1 gh-paced",
        )
        .unwrap();
        std::fs::set_permissions(
            temp.path.join("bin/gh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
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
                    .display()
                    .to_string()]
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
            assert!(command.argv.contains(
                &std::fs::canonicalize(&candidate)
                    .unwrap()
                    .display()
                    .to_string()
            ));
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
                std::fs::canonicalize(&paced).unwrap().display().to_string(),
                "--account".into(),
                "example-user".into(),
                "--hostname".into(),
                "github.com".into(),
                "--real-gh".into(),
                std::fs::canonicalize(&real).unwrap().display().to_string(),
                "--".into(),
            ]
        );
        // The shipped gh-team declares the contract.
        let gh_team = Path::new(env!("CARGO_MANIFEST_DIR")).join("../gh-paced/gh-team");
        if gh_team.is_file() {
            assert!(declared_wrapper(&gh_team));
        }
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
}
