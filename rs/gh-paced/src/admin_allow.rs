//! Host-local allowlist for admin-only `gh api` calls.
//!
//! The file is consumer data: this crate ships only the format, documentation and an
//! example with placeholder names. The file itself lives outside the checkout (default
//! `~/.local/etc/gh-paced/admin-allow`) and is never read from the repository or a synced
//! directory unless the caller explicitly points [`GH_PACED_ADMIN_ALLOW_FILE`] or
//! `--admin-allow-file` there.
//!
//! Format, one entry per line; blank lines and `#` comments are ignored:
//!
//! ```text
//! PATCH repos/OWNER/REPO fields=default_branch,allow_merge_commit
//! POST repos/OWNER/REPO/rulesets
//! PUT repos/OWNER/REPO/rulesets/{id}
//! DELETE repos/OWNER/REPO/rulesets/{id}
//! ```
//!
//! * `METHOD` is an HTTP method (`PATCH`, `POST`, ...), case-insensitive.
//! * The path is an exact API path with no scheme, host, leading slash or query. It goes
//!   through `classify::canonical_endpoint_segments`, the one reading a request gets too
//!   (escapes decoded, dot and matrix segments cleaned, any Enterprise prefix dropped,
//!   and a structural word in a structural place read as itself whatever case or suffix
//!   it carries), and it's then compared exactly. An owner, a repository, an organization
//!   and a collaborator fold case, because GitHub doesn't tell those apart; a branch, a
//!   ruleset or hook id and an unnamed tail word don't, so `branches/Main/protection`
//!   admits `Main` and neither `main` nor `MAIN`. No globs:
//!   `*`, `?` and any `{...}` other than the single ruleset form below are malformed.
//! * `/{id}` is allowed only as the final segment of a `PUT` or `DELETE` on a
//!   `.../rulesets` path; it matches exactly one further non-empty segment.
//! * `fields=a,b` (only as a third token) restricts every field that endpoint reading
//!   sends, not the body alone: `-f`/`-F`/`--raw-field`/`--field` keys, top-level
//!   `--input` JSON keys, and the parameters the whole endpoint carries, in a query, a
//!   fragment or a matrix suffix alike, must all be listed. An innocent `?per_page=100`
//!   therefore refuses beside a restricted entry unless the entry names `per_page` too,
//!   and a `=` inside a branch name counts as a field in the same way. The parameters
//!   answer per endpoint rather than pooling across the line, so one reading's query
//!   doesn't sink another's entry. A call whose body cannot be inspected is refused when
//!   the entry restricts fields (fail closed). Several entries may name one method and
//!   path with different fields, and any one of them may admit the call on its own; their
//!   fields don't pool, so a call that needs two entries between them stays refused.
//!
//! A missing file means no entries (every admin call stays refused). A malformed,
//! non-regular, symlinked, wrongly-owned or wrongly-moded file yields no entries and a
//! stored error that refuses every admin call; non-admin calls are unaffected.

use crate::classify::{canonical_endpoint_segments, ApiArgs, MAX_INSPECT_BYTES};
use crate::identity::{shown_field_name, strip_credentials};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Environment variable naming the allowlist file.
pub const ENV_VAR: &str = "GH_PACED_ADMIN_ALLOW_FILE";

/// One allowlist entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowEntry {
    /// HTTP method, upper case.
    pub method: String,
    /// The path as [`normalize_for_match`] reads it, which is what a request is compared
    /// against exactly. For a ruleset-id entry this is the base before `/{id}`.
    pub path: String,
    /// True when the entry ended in `/{id}` (PUT/DELETE on `.../rulesets` only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_ruleset_id: bool,
    /// Allowed body fields when the entry named `fields=...`; `None` = unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl AllowEntry {
    /// Display form (`METHOD path[/{id}][ fields=...]`).
    pub fn display(&self) -> String {
        // The method came from the parser's own list, but the path and
        // the field names are file text, so they get the same scrubbing
        // and shape check a caller's would.
        let mut s = format!("{} {}", self.method, strip_credentials(&self.path));
        if self.is_ruleset_id {
            s.push_str("/{id}");
        }
        if let Some(f) = &self.fields {
            let shown: Vec<String> = f.iter().map(|n| shown_field_name(n)).collect();
            s.push_str(&format!(" fields={}", shown.join(",")));
        }
        s
    }

    fn matches(&self, method: &str, normalized_path: &str) -> bool {
        if self.method != method {
            return false;
        }
        if self.is_ruleset_id {
            let Some(rest) = normalized_path.strip_prefix(&format!("{}/", self.path)) else {
                return false;
            };
            !rest.is_empty() && !rest.contains('/')
        } else {
            self.path == normalized_path
        }
    }
}

/// A call the allowlist admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminAllow {
    /// HTTP method, upper case.
    pub method: String,
    /// Request path as normalised for display (endpoint with scheme/host/slash/query dropped).
    pub path: String,
    /// Body fields the call sends (sorted, de-duplicated; empty when it sends none).
    pub fields: Vec<String>,
    /// The entry that admitted it, in display form.
    pub entry: String,
}

/// Body fields a call sends, or why they cannot be known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldSet {
    /// Every field name, in first-seen order.
    Known(Vec<String>),
    /// The body cannot be inspected without consuming stdin or reading an unusable file.
    Unknown(String),
}

impl FieldSet {
    /// Sorted, de-duplicated field list for logging; `None` when unknown.
    pub fn sorted_unique(&self) -> Option<Vec<String>> {
        match self {
            FieldSet::Known(v) => {
                let mut out = v.clone();
                out.sort();
                out.dedup();
                Some(out)
            }
            FieldSet::Unknown(_) => None,
        }
    }
}

/// Default allowlist path for a home directory: `~/.local/etc/gh-paced/admin-allow`.
pub fn default_path(home: &str) -> PathBuf {
    PathBuf::from(home).join(".local/etc/gh-paced/admin-allow")
}

/// Normalise an entry or request path for exact comparison: the
/// canonical segments both sides share, with case folded only where
/// GitHub itself doesn't tell two spellings apart.
///
/// Lower-casing the whole path was the old rule, and it made one entry
/// for `branches/Main/protection` admit `main` and `MAIN` as well,
/// although branch names aren't case-insensitive and those may be
/// three branches. It couldn't simply go, either, since an entry
/// spelling `repos/OWNER/REPO` has to admit the request that spells
/// them lower case. So an owner, a repository, an organization and a
/// collaborator fold, a structural word has already been read as
/// itself by the canonical segments, and everything else — a branch
/// however many slashes it holds, a ruleset or hook id, a tail word
/// nobody named — stays exact. An escaped or suffixed spelling of a
/// structural word therefore matches the entry that names the call,
/// while `hooks/1.json` doesn't match `hooks/1`, because the id is
/// data and an allowlist shouldn't guess at data.
pub fn normalize_for_match(raw: &str) -> String {
    normalize_segments_for_match(&canonical_endpoint_segments(raw))
}

/// [`normalize_for_match`] over segments a caller already read.
fn normalize_segments_for_match(read: &[String]) -> String {
    let mut segments = read.to_vec();
    let fold = |segments: &mut [String], at: usize| {
        if let Some(segment) = segments.get_mut(at) {
            *segment = segment.to_ascii_lowercase();
        }
    };
    match segments.first().cloned().as_deref() {
        Some("repos") => {
            fold(&mut segments, 1);
            fold(&mut segments, 2);
            if segments.get(3).is_some_and(|s| s == "collaborators") {
                fold(&mut segments, 4);
            }
        }
        Some("orgs") => fold(&mut segments, 1),
        _ => {}
    }
    segments.join("/")
}

/// Normalise for display: the canonical segments, case and data
/// preserved, with no scheme, host, query or Enterprise prefix.
///
/// There was a copy here, and it cleaned a different amount from the
/// classifier's each time either one learned something. First this one
/// knew only `https://` and `http://`, so an `ssh://` or half-spelled
/// endpoint reached the admin check — and the refusal that prints this
/// path — with its userinfo standing. Then this copy turned a plain
/// path's backslashes into slashes while the classifier's didn't, and
/// neither resolved a dot segment, so `./repos/o/r/hooks` walked past
/// the check that was supposed to refuse it. Later still, the
/// Enterprise prefix dropped here by one rule and in the admin check
/// by another, while search didn't drop it at all. All of them read
/// [`canonical_endpoint_segments`] now, so the path a refusal prints
/// is the path the check judged.
pub fn normalize_display(raw: &str) -> String {
    // The canonical segments haven't met the scrubber, since a
    // judgment can't let it delete a segment. A path a refusal
    // prints has to.
    strip_credentials(&canonical_endpoint_segments(raw).join("/"))
}

fn valid_field_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// Parse allowlist contents. `source` names the file in error messages.
pub fn parse_contents(text: &str, source: &str) -> Result<Vec<AllowEntry>, String> {
    let source = strip_credentials(source);
    let mut entries = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // The line number locates the problem on its own. Quoting the
        // line put whatever the file held — a path, a field name, a
        // credential somebody pasted there by mistake — into a refusal
        // and the audit detail beside it.
        let bad = |msg: &str| format!("{source}:{line_no}: {msg}");
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 2 || tokens.len() > 3 {
            return Err(bad("expected `METHOD PATH [fields=a,b]`"));
        }
        let method = tokens[0].to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "GET" | "POST" | "PATCH" | "PUT" | "DELETE" | "HEAD" | "OPTIONS"
        ) {
            return Err(bad("unknown HTTP method"));
        }
        let raw_path = tokens[1];
        if raw_path.contains('*') {
            return Err(bad("globs are not allowed; name an exact path"));
        }
        let (is_ruleset_id, base_raw) = if let Some(base) = raw_path.strip_suffix("/{id}") {
            if raw_path.matches("{id}").count() != 1 || base.contains(['{', '}']) {
                return Err(bad("only a single trailing `/{id}` is allowed"));
            }
            if !matches!(method.as_str(), "PUT" | "DELETE") {
                return Err(bad("`/{id}` is allowed only for PUT or DELETE"));
            }
            (true, base)
        } else if raw_path.contains(['{', '}']) {
            return Err(bad("only a trailing `/{id}` on a rulesets path is allowed"));
        } else {
            (false, raw_path)
        };
        if raw_path.contains(['?', '#', ':']) {
            return Err(bad("path must not carry a scheme, host or query"));
        }
        // An entry is the owner's own file, so an empty segment in one
        // is a typo worth naming rather than a spelling to clean away
        // silently. A request gets no such courtesy: it collapses, and
        // the admin check sees the endpoint it spells.
        if base_raw.contains("//") {
            return Err(bad("path must not contain empty segments"));
        }
        let display = normalize_display(base_raw);
        if display.is_empty() {
            return Err(bad("empty path"));
        }
        let path = normalize_for_match(base_raw);
        if is_ruleset_id {
            let last = path.rsplit('/').next().unwrap_or("");
            if last != "rulesets" {
                return Err(bad("`/{id}` is allowed only on a `.../rulesets` path"));
            }
        }
        let fields = if tokens.len() == 3 {
            let Some(list) = tokens[2].strip_prefix("fields=") else {
                return Err(bad("third token must be `fields=a,b`"));
            };
            if list.is_empty() {
                return Err(bad("`fields=` names no fields"));
            }
            let mut fs = Vec::new();
            for name in list.split(',') {
                let name = name.trim();
                if !valid_field_name(name) {
                    return Err(bad("invalid field name in `fields=`"));
                }
                fs.push(name.to_string());
            }
            Some(fs)
        } else {
            None
        };
        entries.push(AllowEntry {
            method,
            path,
            is_ruleset_id,
            fields,
        });
    }
    Ok(entries)
}

/// Load and validate the allowlist at `path` (permissions, ownership, then contents).
/// Any failure is an error string that refuses every admin call (fail closed).
pub fn load_file(path: &Path) -> Result<Vec<AllowEntry>, String> {
    let shown = strip_credentials(&path.display().to_string());
    let link_meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("admin allowlist {shown}: {e}"))?;
    if link_meta.file_type().is_symlink() {
        return Err(format!(
            "admin allowlist {shown} is a symlink; name the file itself"
        ));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("admin allowlist {shown}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("admin allowlist {shown} is not a regular file"));
    }
    check_permissions(path, &meta)?;
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("admin allowlist {shown}: {e}"))?;
    parse_contents(&text, &shown)
}

fn check_permissions(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 && mode != 0o644 {
            return Err(format!(
                "admin allowlist {} has mode {:03o}; it must be 0600 or 0644",
                strip_credentials(&path.display().to_string()),
                mode
            ));
        }
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(format!(
                "admin allowlist {} is owned by uid {}, not by the current user (uid {euid})",
                strip_credentials(&path.display().to_string()),
                meta.uid()
            ));
        }
    }
    Ok(())
}

/// The body field name a `-f`/`-F` pair sends: the key before `=`, up to any `[`.
pub fn field_key(pair: &str) -> &str {
    let key = pair.split('=').next().unwrap_or("");
    key.split('[').next().unwrap_or("")
}

fn read_small_text(path: &str) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INSPECT_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_INSPECT_BYTES + 1)
        .read_to_string(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_INSPECT_BYTES {
        return None;
    }
    Some(buf)
}

/// Every body field a `gh api` call sends, or why they cannot be known.
pub fn extract_fields(a: &ApiArgs) -> FieldSet {
    body_fields(a)
}

/// The body half of [`extract_fields_for`], which a whole line shares.
///
/// [`extract_fields_for`] adds one endpoint reading's parameters to it.
///
/// Gh moves fields into the URL for a read and beside `--input`, so a
/// parameter is a field in another spelling. Reading only the body
/// let `repos/o/r?private=true` ride an entry that admitted
/// `default_branch` alone, and anchoring the reader on a query mark
/// then let `hooks;private=true` do the same work, which is why the
/// shared scan reads the whole decoded endpoint. It answers per
/// endpoint rather than pooling across the line, because readings are
/// alternatives for the one call gh makes and one endpoint's
/// parameters shouldn't widen or sink another's; GraphQL documents
/// pool deliberately, since a body can't be assigned to a reading.
pub(crate) fn body_fields(a: &ApiArgs) -> FieldSet {
    let mut fields: Vec<String> = Vec::new();
    for pair in a.raw_fields.iter().chain(a.typed_fields.iter()) {
        let key = field_key(pair);
        if key.is_empty() {
            // The pair is `=value` here, so quoting it would quote the
            // value itself.
            return FieldSet::Unknown("a body field has an empty key".to_string());
        }
        fields.push(key.to_string());
    }
    // Every `--input`, not the last one the parser happened to keep: a file standing
    // after another one can't vouch for its fields, and stdin anywhere on the line
    // makes the body uninspectable.
    for input in a.all_inputs() {
        if input == "-" {
            return FieldSet::Unknown("the request body is on stdin (--input -)".to_string());
        }
        let shown = strip_credentials(input);
        let Some(text) = read_small_text(input) else {
            return FieldSet::Unknown(format!(
                "the --input file {shown:?} cannot be read for inspection"
            ));
        };
        let Some(value) = crate::identity::Json::parse(text.as_bytes()) else {
            return FieldSet::Unknown(format!("the --input file {shown:?} is not valid JSON"));
        };
        let crate::identity::Json::Object(pairs) = value else {
            return FieldSet::Unknown(format!("the --input file {shown:?} is not a JSON object"));
        };
        for (key, _) in pairs {
            fields.push(key);
        }
    }
    FieldSet::Known(fields)
}

/// [`extract_fields_for`]'s endpoint half, over parameters the
/// classifier already read and body fields it read once for the
/// whole line. Extracting both again for every endpoint meant a
/// line naming many endpoints beside a megabyte of `--input` read
/// and parsed that file once per endpoint, including the endpoints
/// nobody had yet asked whether they were admin ones.
pub(crate) fn fields_with_parameters(
    body: &FieldSet,
    parameters: Option<&crate::classify::DecodedParameters>,
) -> FieldSet {
    let FieldSet::Known(body) = body else {
        return body.clone();
    };
    let Some(parameters) = parameters else {
        return FieldSet::Unknown(
            "the endpoint's escapes nest too deeply to read its parameters".to_string(),
        );
    };
    let mut fields = body.clone();
    for key in parameters.field_names() {
        let key = key.split('[').next().unwrap_or("").to_string();
        if key.is_empty() {
            return FieldSet::Unknown("a query parameter has an empty key".to_string());
        }
        fields.push(key);
    }
    FieldSet::Known(fields)
}

/// [`extract_fields`] for one endpoint reading, its parameters included.
pub fn extract_fields_for(a: &ApiArgs, endpoint: Option<&str>) -> FieldSet {
    let body = body_fields(a);
    match endpoint {
        Some(endpoint) => fields_with_parameters(
            &body,
            crate::classify::decoded_endpoint_parameters(endpoint).as_ref(),
        ),
        None => body,
    }
}
/// Whether the allowlist admits `method` on `endpoint` with body `fields`.
/// On success the admitted call; on failure a refusal detail naming why not.
pub fn check(
    entries: &[AllowEntry],
    load_error: Option<&str>,
    method: &str,
    endpoint: &str,
    fields: &FieldSet,
) -> Result<AdminAllow, String> {
    check_segments(
        entries,
        load_error,
        method,
        &canonical_endpoint_segments(endpoint),
        fields,
    )
}

/// [`check`] over segments the classifier already read, so an admin
/// endpoint isn't canonicalised again for the match and then again
/// for the display, once per method standing on the line.
pub(crate) fn check_segments(
    entries: &[AllowEntry],
    load_error: Option<&str>,
    method: &str,
    segments: &[String],
    fields: &FieldSet,
) -> Result<AdminAllow, String> {
    if let Some(e) = load_error {
        return Err(format!("the admin allowlist cannot be used: {e}"));
    }
    // An unrecognised method is caller text and matches no entry either
    // way, so it isn't worth printing back.
    let method_up = match method.to_ascii_uppercase().as_str() {
        "GET" | "POST" | "PATCH" | "PUT" | "DELETE" | "HEAD" | "OPTIONS" => {
            method.to_ascii_uppercase()
        }
        _ => "<method>".to_string(),
    };
    let normalized = normalize_segments_for_match(segments);
    let display = strip_credentials(&segments.join("/"));
    let matched: Vec<&AllowEntry> = entries
        .iter()
        .filter(|e| e.matches(&method_up, &normalized))
        .collect();
    if matched.is_empty() {
        return Err(format!(
            "no admin allowlist entry matches {method_up} {display} (an entry must name the method and the exact path; add one to the host-local allowlist file or set GH_PACED_ALLOW_ADMIN_API=1)"
        ));
    }
    // Every entry naming this method and path gets its turn, rather
    // than the first one deciding alone: a file listing
    // `fields=default_branch` beside `fields=description` refused a
    // description-only call, and the order somebody wrote two lines in
    // isn't a policy. Each entry still has to admit the call on its
    // own, though, so their fields don't pool into a wider entry the
    // file never wrote, and a body nobody can inspect still needs an
    // entry that restricts nothing. When none of them admits it, the
    // refusal carries every reason, since naming only the first would
    // send the reader to widen the wrong line.
    let mut entry = None;
    let mut refusals: Vec<String> = Vec::new();
    for candidate in matched {
        let Some(allowed) = &candidate.fields else {
            entry = Some(candidate);
            break;
        };
        let shown_allowed: Vec<String> = allowed.iter().map(|n| shown_field_name(n)).collect();
        match fields {
            FieldSet::Unknown(why) => refusals.push(format!(
                "entry `{}` restricts the body to fields={}, but {why}, so the fields cannot be checked",
                candidate.display(),
                shown_allowed.join(",")
            )),
            FieldSet::Known(sent) => {
                // Every name the entry would need, rather than the
                // first one standing there. An endpoint name stands
                // whole and under its last dotted piece, so
                // `?name=api.example.com:8443` needs `api.example.com`
                // and `com` alike, and naming only the first sent the
                // reader to widen the entry and meet a second refusal
                // for a name nobody had mentioned.
                let allowed: std::collections::HashSet<&str> =
                    allowed.iter().map(String::as_str).collect();
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let missing: Vec<String> = sent
                    .iter()
                    .filter(|f| !allowed.contains(f.as_str()) && seen.insert(f.as_str()))
                    .map(|f| shown_field_name(f))
                    .collect();
                if missing.is_empty() {
                    entry = Some(candidate);
                    break;
                }
                refusals.push(format!(
                    "the call sends fields {:?}, which the allowlisted fields={} for {} {} don't list",
                    missing.join(","),
                    shown_allowed.join(","),
                    method_up,
                    display
                ));
            }
        }
    }
    let Some(entry) = entry else {
        return Err(refusals.join("; and "));
    };
    // Field names reach the audit and `classify --json` from here, so an
    // implausible one becomes `<field>` even when no entry restricted
    // the body and nothing refused it.
    let mut sent: Vec<String> = fields
        .sorted_unique()
        .unwrap_or_default()
        .iter()
        .map(|n| shown_field_name(n))
        .collect();
    sent.sort();
    sent.dedup();
    Ok(AdminAllow {
        method: method_up,
        path: display,
        fields: sent,
        entry: entry.display(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(text: &str) -> Vec<AllowEntry> {
        parse_contents(text, "test-allow").unwrap()
    }

    fn known(fields: &[&str]) -> FieldSet {
        FieldSet::Known(fields.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn exact_match_and_ruleset_id() {
        let es = entries(
            "PATCH repos/OWNER/REPO fields=default_branch,allow_merge_commit\n\
             POST repos/OWNER/REPO/rulesets\n\
             PUT repos/OWNER/REPO/rulesets/{id}\n",
        );
        assert!(check(
            &es,
            None,
            "PATCH",
            "repos/owner/repo",
            &known(&["default_branch"])
        )
        .is_ok());
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/owner/repo/rulesets/42",
            &known(&[])
        )
        .is_ok());
        // No id, extra segment, wrong method and non-listed paths all miss.
        assert!(check(&es, None, "PUT", "repos/owner/repo/rulesets", &known(&[])).is_err());
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/owner/repo/rulesets/42/extra",
            &known(&[])
        )
        .is_err());
        assert!(check(
            &es,
            None,
            "POST",
            "repos/owner/repo/rulesets/42",
            &known(&[])
        )
        .is_err());
        assert!(check(&es, None, "DELETE", "repos/owner/repo", &known(&[])).is_err());
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/owner/repo/branches/main/protection",
            &known(&[])
        )
        .is_err());
    }

    #[test]
    fn fields_restriction_and_unknown_body() {
        let es = entries("PATCH repos/OWNER/REPO fields=default_branch,allow_merge_commit\n");
        let extra = check(
            &es,
            None,
            "PATCH",
            "repos/owner/repo",
            &known(&["default_branch", "description"]),
        )
        .unwrap_err();
        assert!(extra.contains("description"), "{extra}");
        assert!(check(
            &es,
            None,
            "PATCH",
            "repos/owner/repo",
            &FieldSet::Unknown("stdin".into())
        )
        .is_err());
        let ok = check(
            &es,
            None,
            "PATCH",
            "repos/owner/repo",
            &known(&["allow_merge_commit", "default_branch"]),
        )
        .unwrap();
        assert_eq!(ok.fields, ["allow_merge_commit", "default_branch"]);
    }

    #[test]
    fn malformed_lines_are_rejected() {
        for text in [
            "PATCH\n",
            "PATCH repos/o/r fields=\n",
            "PATCH repos/o/r extra=1\n",
            "FLY repos/o/r\n",
            "GET repos/o/r/*\n",
            "PATCH repos/o/r/{id}\n",
            "POST repos/o/r/rulesets/{id}\n",
            "PUT repos/o/r/hooks/{id}\n",
            "PUT repos/o/r/rulesets/{id} fields=a b\n",
            "PATCH https://api.github.com/repos/o/r\n",
            "PATCH repos/o/r?x=1\n",
        ] {
            assert!(parse_contents(text, "t").is_err(), "accepted {text:?}");
        }
        // Comments, blanks and an api/v3 prefix are fine.
        let es = entries("# note\n\nPATCH /api/v3/repos/o/r\n");
        assert_eq!(es[0].path, "repos/o/r");
    }

    #[test]
    fn load_error_refuses_everything() {
        let es = entries("PATCH repos/o/r fields=default_branch\n");
        assert!(check(&es, Some("bad file"), "PATCH", "repos/o/r", &known(&[])).is_err());
    }

    #[test]
    fn every_endpoint_spelling_normalises_the_same_way() {
        for raw in [
            "https://api.github.com/repos/o/r/hooks",
            "https:api.github.com/repos/o/r/hooks",
            "https:///api.github.com/repos/o/r/hooks",
            "//api.github.com/repos/o/r/hooks",
            "ssh://user:CANARY-X@tenant/repos/o/r/hooks",
            "custom://tenant/repos/o/r/hooks",
            "/api/v3/repos/o/r/hooks",
            "repos\\o\\r\\hooks?access_token=CANARY-X",
            "repos/o/r/hooks/",
            // The dot, empty and escaped spellings, which this copy used
            // to clean differently from the classifier's.
            "./repos/o/r/hooks",
            "repos/./o/r/hooks",
            "x/../repos/o/r/hooks",
            "x/%2e%2e/repos/o/r/hooks",
            "repos//o/r/hooks",
            "repos%2fo%2fr%2fhooks",
            "api/./v3/repos/o/r/hooks",
            r"\\api.github.com\repos\o\r\hooks",
        ] {
            assert_eq!(normalize_display(raw), "repos/o/r/hooks", "{raw:?}");
        }
        // A plain path can carry userinfo too, and it doesn't survive.
        assert_eq!(
            normalize_display("user:CANARY-X@tenant/repos/o/r"),
            "tenant/repos/o/r"
        );
        // Which means a half-spelled endpoint reaches the check in the
        // shape an entry names, rather than missing it.
        let es = entries("PATCH repos/o/r fields=default_branch\n");
        assert!(check(
            &es,
            None,
            "PATCH",
            "https:api.github.com/repos/o/r",
            &known(&["default_branch"])
        )
        .is_ok());
    }

    /// #3381 gh-identity: lower-casing the whole path made one entry
    /// admit three branches, and taking the first entry that matched
    /// made the order of two lines a policy.
    #[test]
    fn a_branch_keeps_its_case_and_every_entry_gets_its_turn() {
        let es = entries("PUT repos/OWNER/REPO/branches/Main/protection\n");
        // The owner and repository fold, and so does a structural
        // word however it's spelled. The branch doesn't.
        for endpoint in [
            "repos/owner/repo/branches/Main/protection",
            "repos/Owner/Repo/BRANCHES/Main/%70rotection.json",
            "https://tenant.ghe.com/api/v3/repos/owner/repo/branches/Main/protection",
        ] {
            assert!(
                check(&es, None, "PUT", endpoint, &known(&[])).is_ok(),
                "{endpoint:?}"
            );
        }
        for endpoint in [
            "repos/owner/repo/branches/main/protection",
            "repos/owner/repo/branches/MAIN/protection",
            "repos/owner/repo/branches/Main.json/protection",
            "repos/owner/repo/branches/Feat/Main/protection",
        ] {
            assert!(
                check(&es, None, "PUT", endpoint, &known(&[])).is_err(),
                "{endpoint:?}"
            );
        }
        // A branch with slashes and a dot in it is still one exact
        // name, and data behind a structural word isn't guessed at.
        let es = entries(
            "PUT repos/o/r/branches/Feat/X.1/protection\n\
             DELETE repos/o/r/hooks/1\n\
             PUT repos/o/r/collaborators/Someone\n",
        );
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/o/r/branches/Feat/X.1/protection",
            &known(&[])
        )
        .is_ok());
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/o/r/branches/feat/X.1/protection",
            &known(&[])
        )
        .is_err());
        assert!(check(&es, None, "DELETE", "repos/o/r/%68ooks/1", &known(&[])).is_ok());
        assert!(check(&es, None, "DELETE", "repos/o/r/hooks/1.json", &known(&[])).is_err());
        // A collaborator folds, as an owner does.
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/o/r/collaborators/someone",
            &known(&[])
        )
        .is_ok());

        // Two lines for one call, in either order: whichever line
        // admits the body on its own admits it, and the entry that
        // did is the one recorded.
        for text in [
            "PATCH repos/o/r fields=default_branch\nPATCH repos/o/r fields=description\n",
            "PATCH repos/o/r fields=description\nPATCH repos/o/r fields=default_branch\n",
        ] {
            let es = entries(text);
            let ok = check(&es, None, "PATCH", "repos/o/r", &known(&["description"])).unwrap();
            assert!(ok.entry.contains("fields=description"), "{ok:?}");
            assert!(check(&es, None, "PATCH", "repos/o/r", &known(&["default_branch"])).is_ok());
            // Their fields don't pool, and the refusal names both lines
            // rather than sending the reader to widen the first one.
            let why = check(
                &es,
                None,
                "PATCH",
                "repos/o/r",
                &known(&["default_branch", "description"]),
            )
            .unwrap_err();
            assert!(why.contains("fields=default_branch"), "{why}");
            assert!(why.contains("fields=description"), "{why}");
            // A body nobody can inspect needs a line that restricts
            // nothing, however many restricted lines stand there.
            assert!(check(
                &es,
                None,
                "PATCH",
                "repos/o/r",
                &FieldSet::Unknown("stdin".into())
            )
            .is_err());
        }
        let es = entries("PATCH repos/o/r fields=default_branch\nPATCH repos/o/r\n");
        assert!(check(
            &es,
            None,
            "PATCH",
            "repos/o/r",
            &FieldSet::Unknown("stdin".into())
        )
        .is_ok());
        // A ruleset id finds its entry behind a restricted line for
        // the same path too.
        let es = entries(
            "PUT repos/o/r/rulesets/{id} fields=name\nPUT repos/o/r/rulesets/{id} fields=target\n",
        );
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/o/r/%72ulesets/42",
            &known(&["target"])
        )
        .is_ok());
    }

    #[test]
    fn a_refusal_echoes_no_caller_or_file_text() {
        let es = entries("PATCH repos/o/r fields=default_branch\n");
        let why = check(&es, None, "PATCH", "repos/o/r", &known(&["CANARY-X"])).unwrap_err();
        assert!(!why.contains("CANARY"), "{why}");
        assert!(why.contains("<field>"), "{why}");
        let why = check(&es, None, "CANARY-X", "repos/o/r", &known(&[])).unwrap_err();
        assert!(!why.contains("CANARY"), "{why}");
        assert!(why.contains("<method>"), "{why}");
        // An empty key makes the pair itself the value.
        let a = ApiArgs {
            raw_fields: vec!["=CANARY-X".into()],
            ..ApiArgs::default()
        };
        let FieldSet::Unknown(why) = extract_fields(&a) else {
            panic!("an empty key isn't a known field set");
        };
        assert!(!why.contains("CANARY"), "{why}");
        // The offending line stays in the file; the number locates it.
        let why = parse_contents("# note\nFLY repos/CANARY-X/r\n", "t").unwrap_err();
        assert!(why.starts_with("t:2:"), "{why}");
        assert!(!why.contains("CANARY"), "{why}");
        // An unrestricted entry still doesn't put an implausible field
        // name in the admitted call.
        let es = entries("POST repos/o/r/rulesets\n");
        let ok = check(
            &es,
            None,
            "POST",
            "repos/o/r/rulesets",
            &known(&["CANARY-X"]),
        )
        .unwrap();
        assert_eq!(ok.fields, ["<field>"]);
    }

    /// Every `--input` on the line sends fields a restricted entry has to answer for.
    /// Keeping only the last file let a second one vouch for the first, in either order.
    #[test]
    fn every_input_file_counts_toward_the_fields() {
        let dir = std::env::temp_dir().join(format!("gh-paced-allow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let named = dir.join("named.json");
        std::fs::write(&named, r#"{"default_branch": "main"}"#).unwrap();
        let extra = dir.join("extra.json");
        std::fs::write(&extra, r#"{"description": "x"}"#).unwrap();
        let parse = |args: &[&str]| {
            crate::classify::parse_api(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        let named = named.display().to_string();
        let extra = extra.display().to_string();
        for args in [
            vec![
                "-X",
                "PATCH",
                "repos/o/r",
                "--input",
                &extra,
                "--input",
                &named,
            ],
            vec![
                "-X",
                "PATCH",
                "repos/o/r",
                "--input",
                &named,
                "--input",
                &extra,
            ],
        ] {
            let a = parse(&args);
            let FieldSet::Known(fields) = extract_fields(&a) else {
                panic!("both files are readable: {args:?}");
            };
            assert!(fields.contains(&"description".to_string()), "{fields:?}");
            assert!(fields.contains(&"default_branch".to_string()), "{fields:?}");
            let es = entries("PATCH repos/o/r fields=default_branch\n");
            assert!(
                check(&es, None, "PATCH", "repos/o/r", &extract_fields(&a)).is_err(),
                "{args:?}"
            );
        }
        // Stdin or an unreadable file anywhere on the line makes the body uninspectable,
        // whatever stands after it.
        for args in [
            vec!["repos/o/r", "--input", "-", "--input", &named],
            vec!["repos/o/r", "--input", &named, "--input", "-"],
            vec!["repos/o/r", "--input", "missing.json", "--input", &named],
        ] {
            assert!(
                matches!(extract_fields(&parse(&args)), FieldSet::Unknown(_)),
                "{args:?}"
            );
        }
        // One readable file, repeated, is still just its fields.
        let a = parse(&["repos/o/r", "--input", &named, "--input", &named]);
        assert_eq!(
            extract_fields(&a).sorted_unique(),
            Some(vec!["default_branch".to_string()])
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `fields=` restricts the whole reading, so a parameter in a
    /// matrix suffix, an innocent `per_page` and a `=` inside a branch
    /// name all answer to it, each endpoint on its own.
    #[test]
    fn endpoint_parameters_are_fields_for_that_reading() {
        let a = ApiArgs {
            raw_fields: vec!["name=x".to_string()],
            ..ApiArgs::default()
        };
        for endpoint in [
            "repos/o/r/hooks;private=true",
            "repos/o/r/hooks|private=true",
            "repos/o/r/hooks%00private=true",
            "repos/o/r/hooks;private",
            "repos/o/r/hooks?nested[private]=true",
        ] {
            let fields = extract_fields_for(&a, Some(endpoint));
            let known = fields.sorted_unique().unwrap();
            assert!(
                known.contains(&"private".to_string()),
                "{endpoint:?}: {known:?}"
            );
            assert!(known.contains(&"name".to_string()), "{endpoint:?}");
        }
        // The cost the example names: a restricted entry has to list
        // `per_page` before an innocent one runs beside it.
        let es = entries("POST repos/o/r/hooks fields=name\n");
        assert!(check(
            &es,
            None,
            "POST",
            "repos/o/r/hooks?per_page=100",
            &extract_fields_for(&a, Some("repos/o/r/hooks?per_page=100")),
        )
        .is_err());
        let es = entries("POST repos/o/r/hooks fields=name,per_page\n");
        assert!(check(
            &es,
            None,
            "POST",
            "repos/o/r/hooks?per_page=100",
            &extract_fields_for(&a, Some("repos/o/r/hooks?per_page=100")),
        )
        .is_ok());
        // Per reading: the ordinary endpoint's parameters aren't in
        // the admitted one's field set at all.
        assert_eq!(
            extract_fields_for(&a, Some("repos/o/r/hooks")).sorted_unique(),
            Some(vec!["name".to_string()])
        );
        // A `=` inside a branch name is a field to the superset scan,
        // which is the price of not knowing which suffixes a front end
        // honours; an unrestricted entry still admits the call.
        let fields = extract_fields_for(&a, Some("repos/o/r/branches/feat=x/protection"));
        assert!(
            fields
                .sorted_unique()
                .unwrap()
                .contains(&"feat".to_string()),
            "{fields:?}"
        );
        let es = entries("PUT repos/o/r/branches/feat=x/protection\n");
        assert!(check(
            &es,
            None,
            "PUT",
            "repos/o/r/branches/feat=x/protection",
            &fields,
        )
        .is_ok());
    }

    /// A colon and a control character don't make a parameter
    /// disappear, and the prices beside them are exact. No
    /// convention anyone here knows assigns with a colon, so this
    /// is hygiene rather than a claim about GitHub; a superset that
    /// silently dropped a parameter wasn't one, though.
    #[test]
    fn a_colon_or_a_control_character_still_names_a_field() {
        let a = ApiArgs {
            raw_fields: vec!["name=x".to_string()],
            ..ApiArgs::default()
        };
        let es = entries("POST repos/o/r/hooks fields=name\n");
        for endpoint in [
            "repos/o/r/hooks;private:true",
            "repos/o/r/hooks?private:true",
            "repos/o/r/hooks/private:true",
            "repos/o/r/hooks;private=1",
            "repos/o/r/hooks:private%0C=true",
            "repos/o/r/hooks;private%0B=true",
            "repos/o/r/hooks;private%1F=true",
            "repos/o/r/hooks;private%7F=true",
            "repos/o/r/hooks;privateé=true",
            "repos/o/r/hooks;é=true",
            "repos/o/r/hooks;=x",
            "repos/o/r/hooks;!!!=x",
            "repos/o/r/hooks@private",
            "repos/o/r/hooks!private",
            "repos/o/r/hooks(private)",
            "repos/o/r/hooks;private",
            "repos/o/r/hooks;pri vate=true",
            "repos/o/r/hooks;name.private=1",
            "repos/o/r/hooks;name[private]=1",
            // The stated prices: a label or a custom scheme in a
            // value, and an innocent page size, name fields a
            // restricted entry has to list.
            "repos/o/r/hooks?name=priority:high",
            "repos/o/r/hooks?name=custom:tenant/x",
            "repos/o/r/hooks?per_page=30",
        ] {
            assert!(
                check(
                    &es,
                    None,
                    "POST",
                    endpoint,
                    &extract_fields_for(&a, Some(endpoint))
                )
                .is_err(),
                "{endpoint:?}"
            );
        }
        // A colon's ordinary jobs don't name one, so the admitted
        // call stays admitted in every shape gh would spell it.
        for endpoint in [
            "repos/o/r/hooks",
            "https://api.github.com/repos/o/r/hooks",
            "https://api.github.com:8443/repos/o/r/hooks",
            "https://[::1]/repos/o/r/hooks",
            "repos/o/r/hooks?name=12:30",
            "repos/o/r/hooks?name=2020-01-01T00:00:00Z",
            "repos/o/r/hooks?name=16:9",
            "repos/o/r/hooks?name=https://example.com/x",
        ] {
            assert!(
                check(
                    &es,
                    None,
                    "POST",
                    endpoint,
                    &extract_fields_for(&a, Some(endpoint))
                )
                .is_ok(),
                "{endpoint:?}"
            );
        }
        // An empty name makes the set unknown rather than dropping
        // it, and an unrestricted entry still admits the call.
        assert!(matches!(
            extract_fields_for(&a, Some("repos/o/r/hooks;=x")),
            FieldSet::Unknown(_)
        ));
        let open = entries("POST repos/o/r/hooks\n");
        assert!(check(
            &open,
            None,
            "POST",
            "repos/o/r/hooks;=x",
            &extract_fields_for(&a, Some("repos/o/r/hooks;=x")),
        )
        .is_ok());
        // A body bracket is its top-level field, because
        // `config[url]=…` is how gh spells a webhook; the endpoint
        // spelling above names the piece behind the bracket too,
        // and that difference is deliberate.
        let body = ApiArgs {
            raw_fields: vec!["name=x".into(), "config[url]=https://example.com".into()],
            ..ApiArgs::default()
        };
        let es = entries("POST repos/o/r/hooks fields=name,config\n");
        assert!(check(
            &es,
            None,
            "POST",
            "repos/o/r/hooks",
            &extract_fields_for(&body, Some("repos/o/r/hooks"))
        )
        .is_ok());
    }

    /// What a branch name's `=` really costs, since it's the price
    /// a person editing the example is most likely to meet.
    #[test]
    fn a_branch_equals_names_a_field_a_restricted_entry_must_list() {
        let a = ApiArgs {
            raw_fields: vec!["required_status_checks=1".to_string()],
            ..ApiArgs::default()
        };
        let endpoint = "repos/o/r/branches/feat=x/protection";
        let fields = extract_fields_for(&a, Some(endpoint));
        assert_eq!(
            fields.sorted_unique(),
            Some(vec![
                "feat".to_string(),
                "required_status_checks".to_string()
            ])
        );
        // Restricted without `feat` it refuses; naming `feat`
        // beside the real field admits it, and so does an entry
        // that restricts nothing. The entry has to spell the exact
        // branch either way.
        for (text, ok) in [
            (
                "PUT repos/o/r/branches/feat=x/protection fields=required_status_checks\n",
                false,
            ),
            (
                "PUT repos/o/r/branches/feat=x/protection fields=required_status_checks,feat\n",
                true,
            ),
            ("PUT repos/o/r/branches/feat=x/protection\n", true),
            ("PUT repos/o/r/branches/main/protection\n", false),
        ] {
            assert_eq!(
                check(&entries(text), None, "PUT", endpoint, &fields).is_ok(),
                ok,
                "{text}"
            );
        }
        // A valueless suffix and a colon change the path itself, so
        // neither rides the plain branch's entry, and a colon can't
        // even stand in an entry's path — the parser reads it as a
        // scheme and refuses the file, which the example should say.
        let es = entries("PUT repos/o/r/branches/main/protection\n");
        for endpoint in [
            "repos/o/r/branches/main;extra/protection",
            "repos/o/r/branches/main:extra/protection",
            "repos/o/r/branches/main/protection?per_page=1",
        ] {
            let fields = extract_fields_for(&a, Some(endpoint));
            // The page size is a field on the same path, so only a
            // restricted entry would refuse it.
            let want = endpoint.contains("per_page");
            assert_eq!(
                check(&es, None, "PUT", endpoint, &fields).is_ok(),
                want,
                "{endpoint}"
            );
        }
        assert!(
            parse_contents("PUT repos/o/r/branches/feat:x/protection\n", "test-allow").is_err()
        );
        // Per endpoint, not pooled: another reading's parameters
        // aren't in this one's field set at all.
        assert_eq!(
            extract_fields_for(&a, Some("repos/o/r/branches/main/protection")).sorted_unique(),
            Some(vec!["required_status_checks".to_string()])
        );
    }
}
