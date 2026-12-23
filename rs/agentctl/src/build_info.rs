//! Build provenance reported by `agentctl --version` and as the `build` object of
//! `agentctl capabilities`, and the startup check that compares it with a team's pinned checkout.
//!
//! The source fingerprint, commit, and dirty flag are the values `AGENTCTL_SOURCE_FP`,
//! `AGENTCTL_SOURCE_COMMIT`, and `AGENTCTL_SOURCE_DIRTY` held when the binary was built (see
//! `build.rs`); each is null for a build that named none, an empty or malformed embedded
//! value included. The first line of `--version` never
//! changes; a build that names its commit adds `commit ...` (and `source_fp ...`) lines after it.

use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Implementation edition of this binary.
pub(crate) const EDITION: &str = "rust";

/// An embedded hexadecimal value of exactly `length` characters, or absence.
///
/// The stamped checkout build blanks the provenance names it owns rather
/// than dropping them, because an unforced `[env]` entry in a Cargo
/// home config only fills in a name the environment doesn't carry at
/// all, and Cargo passes the inherited environment to rustc. A forced
/// entry still wins even for an owned name. An
/// empty commit therefore reaches `option_env!` on a perfectly ordinary build, and
/// reading it as a commit would print a bare `commit` line and then refuse every
/// state change for a binary that supposedly came from nowhere.
const fn embedded_hex(value: Option<&str>, length: usize) -> Option<&str> {
    let Some(value) = value else { return None };
    let bytes = value.as_bytes();
    if bytes.len() != length {
        return None;
    }
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if !byte.is_ascii_digit() && !matches!(byte, b'a'..=b'f') {
            return None;
        }
        index += 1;
    }
    Some(value)
}

/// The dirty flag that belongs to a named commit, and nothing without one.
const fn embedded_dirty<'a>(commit: Option<&str>, dirty: Option<&'a str>) -> Option<&'a str> {
    let (Some(_), Some(value)) = (commit, dirty) else {
        return None;
    };
    let bytes = value.as_bytes();
    if bytes.len() == 1 && (bytes[0] == b'0' || bytes[0] == b'1') {
        Some(value)
    } else {
        None
    }
}

/// Source fingerprint the binary was built from, when the build named one.
pub(crate) const SOURCE_FINGERPRINT: Option<&str> =
    embedded_hex(option_env!("AGENTCTL_BUILD_SOURCE_FP"), 64);

/// Git commit the binary was built from, when the build named one.
pub(crate) const SOURCE_COMMIT: Option<&str> =
    embedded_hex(option_env!("AGENTCTL_BUILD_SOURCE_COMMIT"), 40);

/// `"1"` when the build's checkout had uncommitted tracked changes, `"0"` when clean.
pub(crate) const SOURCE_DIRTY: Option<&str> =
    embedded_dirty(SOURCE_COMMIT, option_env!("AGENTCTL_BUILD_SOURCE_DIRTY"));

/// Names the source checkout whose HEAD the caller's team pins (set in the team env file).
pub(crate) const CHECKOUT_ENV: &str = "AGENT_UTILS_CHECKOUT";

/// `1` lets a binary built from another commit run commands that write agents' state.
pub(crate) const ALLOW_STALE_ENV: &str = "AGENTCTL_ALLOW_STALE";

/// The `build` object of the capabilities document.
pub(crate) fn document() -> Value {
    json!({
        "edition": EDITION,
        "source_fp": SOURCE_FINGERPRINT,
        "commit": SOURCE_COMMIT,
        "dirty": SOURCE_DIRTY.map(|value| value == "1"),
    })
}

/// The text clap prints after the program name for `--version`.
pub(crate) fn version_text() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        version_lines(
            env!("CARGO_PKG_VERSION"),
            SOURCE_COMMIT,
            SOURCE_DIRTY,
            SOURCE_FINGERPRINT,
        )
    })
}

fn version_lines(
    version: &str,
    commit: Option<&str>,
    dirty: Option<&str>,
    fingerprint: Option<&str>,
) -> String {
    let mut text = version.to_owned();
    if let Some(commit) = commit {
        text.push_str("\ncommit ");
        text.push_str(commit);
        if dirty == Some("1") {
            text.push_str(" (dirty)");
        }
        if let Some(fingerprint) = fingerprint {
            text.push_str("\nsource_fp ");
            text.push_str(fingerprint);
        }
    }
    text
}

/// A binary whose embedded commit differs from the team checkout's HEAD.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Stale {
    pub(crate) built: String,
    pub(crate) pinned: String,
    pub(crate) checkout: PathBuf,
}

impl Stale {
    pub(crate) fn warning(&self) -> String {
        format!(
            "agentctl: warning: this binary was built from source commit {} but {CHECKOUT_ENV} ({}) is at {}; rebuild the team's tools from that checkout",
            short(&self.built),
            self.checkout.display(),
            short(&self.pinned)
        )
    }

    pub(crate) fn refusal(&self) -> String {
        format!(
            "refusing to change agents' state with a binary built from source commit {} while {CHECKOUT_ENV} ({}) is at {}; rebuild, or set {ALLOW_STALE_ENV}=1 to proceed once",
            short(&self.built),
            self.checkout.display(),
            short(&self.pinned)
        )
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// Compare the embedded commit with the team checkout named by [`CHECKOUT_ENV`].
///
/// `Ok(None)` when either is absent or they match; an unreadable checkout is an `Err` the
/// caller reports as a warning. Reads files only: no Git or build process runs.
pub(crate) fn staleness(
    built: Option<&str>,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Stale>, String> {
    let Some(built) = built else {
        return Ok(None);
    };
    let Some(checkout) = environment(CHECKOUT_ENV).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let checkout = PathBuf::from(checkout);
    let pinned = checkout_head(&checkout)?;
    Ok((pinned != built).then(|| Stale {
        built: built.to_owned(),
        pinned,
        checkout,
    }))
}

/// Largest first line read from a Git file: twice the Linux
/// `PATH_MAX`, so any `gitdir:`, `commondir` or ref name the system
/// can open fits (#3033).
const MAX_FIRST_LINE_BYTES: usize = 8 * 1024;
/// Most of one `packed-refs` line kept. The target line always fits,
/// because its name came through [`MAX_FIRST_LINE_BYTES`]; the file
/// itself has no total cap, because it grows with the refs.
const MAX_PACKED_LINE_BYTES: usize = 16 * 1024;
/// `ref:` hops followed in all, `HEAD` included, as Git allows.
const MAX_SYMBOLIC_HOPS: usize = 4;

/// What opening a Git file found.
enum Opened {
    File(fs::File),
    Missing,
    Directory,
}

/// Open `path` once, following links, and judge its type through
/// that descriptor (#3033). This is a checkout, not private registry
/// state, so there is no owner or mode policy; `O_NONBLOCK` means a
/// pipe, device or socket is an error by name and never waits. Only
/// a path with nothing at it is missing: a dangling link is present,
/// and every other error, `NotADirectory` included, propagates. The
/// caller decides what a directory and a missing file mean, because
/// they differ by file.
fn open_checked(path: &Path) -> Result<Opened, String> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && matches!(
                    fs::symlink_metadata(path),
                    Err(absent) if absent.kind() == std::io::ErrorKind::NotFound
                ) =>
        {
            return Ok(Opened::Missing);
        }
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if metadata.is_dir() {
        return Ok(Opened::Directory);
    }
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok(Opened::File(file))
}

/// What reading a Git file's first line found.
enum FirstLine {
    Line(String),
    Missing,
    Directory,
}

/// The trimmed first line of `path`, at most [`MAX_FIRST_LINE_BYTES`]
/// and with a trailing carriage return accepted. A longer first
/// line is an error that names the cap, trailing lines stay unread,
/// as Git ignores them, and non-UTF-8, unreadable and I/O errors
/// keep the path in the message.
fn read_first_line(path: &Path) -> Result<FirstLine, String> {
    let mut file = match open_checked(path)? {
        Opened::File(file) => file,
        Opened::Missing => return Ok(FirstLine::Missing),
        Opened::Directory => return Ok(FirstLine::Directory),
    };
    let mut bytes = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        match file.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                bytes.push(byte[0]);
                if bytes.len() > MAX_FIRST_LINE_BYTES {
                    return Err(format!(
                        "{} holds a first line over the {MAX_FIRST_LINE_BYTES}-byte limit",
                        path.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        }
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("{} holds no UTF-8 first line", path.display()))?;
    Ok(FirstLine::Line(text.trim().to_owned()))
}

/// The first line of a file that must be there and regular.
fn required_line(path: &Path) -> Result<String, String> {
    match read_first_line(path)? {
        FirstLine::Line(line) => Ok(line),
        FirstLine::Missing => Err(format!("cannot read {}: no such file", path.display())),
        FirstLine::Directory => Err(format!("{} is not a regular file", path.display())),
    }
}

fn commit_hex(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Forty hex characters in either case, as Git accepts them,
/// returned lowercase, because `build.rs` embeds lowercase only.
fn lowercase_commit(value: &[u8]) -> Option<String> {
    if value.len() != 40 {
        return None;
    }
    let lower: String = value
        .iter()
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect();
    commit_hex(&lower).then_some(lower)
}

/// Git's `check-ref-format` rules for a full ref name, judged before
/// the name is joined to a directory, so it cannot leave one: it
/// starts `refs/` and has a further component, no component is
/// empty, starts with a dot or ends `.lock`, and there is no `..`,
/// `@{`, `//`, trailing slash or dot, backslash, control character,
/// space, or `~ ^ : ? * [`.
fn valid_ref_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("refs/") else {
        return false;
    };
    !rest.is_empty()
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.bytes().any(|byte| {
            byte < 0x20
                || byte == 0x7f
                || matches!(byte, b' ' | b'\\' | b'~' | b'^' | b':' | b'?' | b'*' | b'[')
        })
        && name.split('/').all(|component| {
            !component.is_empty() && !component.starts_with('.') && !component.ends_with(".lock")
        })
}

/// What `HEAD` or a loose ref holds.
enum Named {
    Commit(String),
    Reference(String),
}

fn parse_ref_line(line: &str, path: &Path) -> Result<Named, String> {
    if let Some(name) = line.strip_prefix("ref:").map(str::trim) {
        return valid_ref_name(name)
            .then(|| Named::Reference(name.to_owned()))
            .ok_or_else(|| format!("{name:?} in {} is not a valid ref name", path.display()));
    }
    lowercase_commit(line.as_bytes())
        .map(Named::Commit)
        .ok_or_else(|| format!("{} holds no commit or symbolic ref", path.display()))
}

/// `target` as named from `base`: itself when absolute, else joined.
fn joined(base: &Path, target: &str) -> PathBuf {
    let target = PathBuf::from(target);
    if target.is_absolute() {
        target
    } else {
        base.join(target)
    }
}

/// The Git directory `.git` names, by its followed type: a directory
/// is the Git directory, and a regular file must hold a nonempty
/// `gitdir:` target.
fn git_directory(checkout: &Path) -> Result<PathBuf, String> {
    let dot_git = checkout.join(".git");
    match read_first_line(&dot_git)? {
        FirstLine::Directory => Ok(dot_git),
        FirstLine::Missing => Err(format!("cannot read {}: no such file", dot_git.display())),
        FirstLine::Line(line) => {
            let target = line
                .strip_prefix("gitdir:")
                .map(str::trim)
                .filter(|target| !target.is_empty())
                .ok_or_else(|| format!("{} does not name a gitdir", dot_git.display()))?;
            Ok(joined(checkout, target))
        }
    }
}

/// The common directory: a missing `commondir` alone means an
/// ordinary checkout, and a present one must be a nonempty regular
/// first line, never a fallback to the worktree directory.
fn common_directory(git_dir: &Path) -> Result<PathBuf, String> {
    let path = git_dir.join("commondir");
    match read_first_line(&path)? {
        FirstLine::Missing => Ok(git_dir.to_owned()),
        FirstLine::Directory => Err(format!("{} is not a regular file", path.display())),
        FirstLine::Line(line) if line.is_empty() => {
            Err(format!("{} names no common directory", path.display()))
        }
        FirstLine::Line(line) => Ok(joined(git_dir, &line)),
    }
}

/// The commit `packed-refs` names for `reference`, streamed as bytes
/// with no total cap (#3033). Missing is empty; a present file goes
/// through the same checked open, so an unreadable, pipe, directory
/// or dangling one is an error by name. At most
/// [`MAX_PACKED_LINE_BYTES`] of one line is kept and the rest of an
/// overlong line is discarded to its newline. Comment and peeled
/// lines and every other ref, non-UTF-8 included, are skipped. A
/// line that names the target as a whitespace-separated word must be
/// forty hex characters, one space, then the exact name, with an
/// optional carriage return: a malformed target line, or a second
/// one, is an error by name rather than a guess at which duplicate
/// Git's search would land on, so the first target never ends the
/// read. No target is `None`.
fn packed_commit(common: &Path, reference: &str) -> Result<Option<String>, String> {
    let path = common.join("packed-refs");
    let mut file = match open_checked(&path)? {
        Opened::File(file) => file,
        Opened::Missing => return Ok(None),
        Opened::Directory => return Err(format!("{} is not a regular file", path.display())),
    };
    let mut found: Option<String> = None;
    let mut judge = |line: &[u8], overlong: bool| -> Result<(), String> {
        if line.is_empty() || matches!(line[0], b'#' | b'^') {
            return Ok(());
        }
        // The last word of an overlong line may run on past what was
        // kept, so it names nothing for certain.
        let judged = if overlong && !line[line.len() - 1].is_ascii_whitespace() {
            match line.iter().rposition(u8::is_ascii_whitespace) {
                Some(space) => &line[..=space],
                None => &[],
            }
        } else {
            line
        };
        if !judged
            .split(|byte| byte.is_ascii_whitespace())
            .any(|word| word == reference.as_bytes())
        {
            return Ok(());
        }
        let exact = line.strip_suffix(b"\r".as_slice()).unwrap_or(line);
        let commit = (!overlong
            && exact.len() == 41 + reference.len()
            && exact[40] == b' '
            && &exact[41..] == reference.as_bytes())
        .then(|| lowercase_commit(&exact[..40]))
        .flatten();
        let Some(commit) = commit else {
            return Err(format!(
                "{} holds a malformed line for {reference}",
                path.display()
            ));
        };
        if found.is_some() {
            return Err(format!(
                "{} names {reference} more than once",
                path.display()
            ));
        }
        found = Some(commit);
        Ok(())
    };
    let mut line = Vec::new();
    let mut overlong = false;
    let mut chunk = [0_u8; 8 * 1024];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        for byte in &chunk[..read] {
            if *byte == b'\n' {
                judge(&line, overlong)?;
                line.clear();
                overlong = false;
            } else if line.len() < MAX_PACKED_LINE_BYTES {
                line.push(*byte);
            } else {
                overlong = true;
            }
        }
    }
    if !line.is_empty() || overlong {
        judge(&line, overlong)?;
    }
    Ok(found)
}

/// The commit a Git checkout's HEAD names, from its files alone, the
/// way Git's files mean it (#3033): `.git` (a directory, or a
/// `gitdir:` file for a submodule or linked worktree), `commondir`,
/// then `HEAD` and each loose ref it names. A symbolic ref is
/// followed, at most [`MAX_SYMBOLIC_HOPS`] hops in all and never a
/// repeated name, and each name is routed again: `refs/bisect/`,
/// `refs/rewritten/` and `refs/worktree/` read from the Git
/// directory and never from `packed-refs`, and every other name
/// reads loose from common, then packed. A present loose ref that
/// cannot be read is an error and packed is not consulted, so an
/// older packed commit never revives; a missing loose ref, or a
/// directory at the ref itself, is the only absence.
pub(crate) fn checkout_head(checkout: &Path) -> Result<String, String> {
    let git_dir = git_directory(checkout)?;
    let common = common_directory(&git_dir)?;
    let head = git_dir.join("HEAD");
    let mut named = parse_ref_line(&required_line(&head)?, &head)?;
    let mut hops = 0;
    let mut seen: Vec<String> = Vec::new();
    loop {
        let reference = match named {
            Named::Commit(commit) => return Ok(commit),
            Named::Reference(reference) => reference,
        };
        hops += 1;
        if hops > MAX_SYMBOLIC_HOPS {
            return Err(format!(
                "{} follows more than {MAX_SYMBOLIC_HOPS} symbolic refs",
                head.display()
            ));
        }
        if seen.contains(&reference) {
            return Err(format!(
                "{reference} is a symbolic ref cycle in {}",
                git_dir.display()
            ));
        }
        seen.push(reference.clone());
        let per_worktree = ["refs/bisect/", "refs/rewritten/", "refs/worktree/"]
            .iter()
            .any(|namespace| reference.starts_with(namespace));
        let directory = if per_worktree { &git_dir } else { &common };
        let path = directory.join(&reference);
        named = match read_first_line(&path)? {
            FirstLine::Line(line) => parse_ref_line(&line, &path)?,
            FirstLine::Missing | FirstLine::Directory if per_worktree => {
                return Err(format!(
                    "cannot resolve {reference} in {}",
                    git_dir.display()
                ));
            }
            FirstLine::Missing | FirstLine::Directory => {
                return packed_commit(&common, &reference)?
                    .ok_or_else(|| format!("cannot resolve {reference} in {}", common.display()));
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    #[test]
    fn build_document_names_the_edition_and_checked_provenance() {
        let document = document();
        assert_eq!(document["edition"], "rust");
        let object = document.as_object().unwrap();
        assert_eq!(object.len(), 4);
        match &document["source_fp"] {
            Value::Null => assert!(SOURCE_FINGERPRINT.is_none()),
            Value::String(fingerprint) => {
                assert_eq!(fingerprint.len(), 64);
                assert!(fingerprint
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')));
            }
            other => panic!("unexpected source_fp {other:?}"),
        }
        match &document["commit"] {
            Value::Null => assert!(document["dirty"].is_null()),
            Value::String(commit) => assert!(commit_hex(commit)),
            other => panic!("unexpected commit {other:?}"),
        }
    }

    #[test]
    fn version_lines_add_provenance_only_for_a_named_commit() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let fingerprint = "a".repeat(64);
        assert_eq!(
            version_lines("1.2.3", None, None, Some(&fingerprint)),
            "1.2.3"
        );
        assert_eq!(
            version_lines("1.2.3", Some(commit), Some("0"), None),
            format!("1.2.3\ncommit {commit}")
        );
        assert_eq!(
            version_lines("1.2.3", Some(commit), Some("1"), Some(&fingerprint)),
            format!("1.2.3\ncommit {commit} (dirty)\nsource_fp {fingerprint}")
        );
    }

    #[test]
    fn an_empty_or_malformed_embedded_value_is_absence() {
        // The stamped build sets these names and empties them, so an
        // ordinary checkout binary really does carry `Some("")` here.
        let commit = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(embedded_hex(Some(commit), 40), Some(commit));
        let upper = "A".repeat(40);
        let not_hex = "g".repeat(40);
        for value in [
            None,
            Some(""),
            Some("abc"),
            Some(upper.as_str()),
            Some(not_hex.as_str()),
        ] {
            assert_eq!(embedded_hex(value, 40), None, "{value:?}");
        }
        assert_eq!(embedded_hex(Some(commit), 64), None);
        assert_eq!(embedded_dirty(Some(commit), Some("1")), Some("1"));
        assert_eq!(embedded_dirty(Some(commit), Some("0")), Some("0"));
        for dirty in [None, Some(""), Some("yes")] {
            assert_eq!(embedded_dirty(Some(commit), dirty), None);
            assert_eq!(embedded_dirty(None, dirty), None);
        }
        assert_eq!(embedded_dirty(None, Some("1")), None);
        // And the surfaces agree: no commit line, and no staleness refusal.
        assert_eq!(
            version_lines("1.2.3", embedded_hex(Some(""), 40), None, None),
            "1.2.3"
        );
    }

    fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "agentctl-build-info-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn checkout_head_reads_detached_loose_packed_and_gitdir_layouts() {
        let a = "1111111111111111111111111111111111111111";
        let b = "2222222222222222222222222222222222222222";
        let root = scratch("heads");
        // A detached submodule-style checkout: `.git` names a separate gitdir.
        fs::create_dir_all(root.join("modules/sub")).unwrap();
        fs::write(root.join("modules/sub/HEAD"), format!("{a}\n")).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/.git"), "gitdir: ../modules/sub\n").unwrap();
        assert_eq!(checkout_head(&root.join("sub")).unwrap(), a);
        // A branch checkout with a loose ref.
        fs::create_dir_all(root.join("main/.git/refs/heads")).unwrap();
        fs::write(root.join("main/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(root.join("main/.git/refs/heads/main"), format!("{b}\n")).unwrap();
        assert_eq!(checkout_head(&root.join("main")).unwrap(), b);
        // A linked worktree whose branch lives only in the common directory's packed-refs.
        fs::create_dir_all(root.join("main/.git/worktrees/w")).unwrap();
        fs::write(
            root.join("main/.git/worktrees/w/HEAD"),
            "ref: refs/heads/topic\n",
        )
        .unwrap();
        fs::write(root.join("main/.git/worktrees/w/commondir"), "../..\n").unwrap();
        fs::write(
            root.join("main/.git/packed-refs"),
            format!("# pack-refs with: peeled\n{a} refs/heads/topic\n^{b}\n"),
        )
        .unwrap();
        fs::create_dir_all(root.join("w")).unwrap();
        fs::write(
            root.join("w/.git"),
            format!("gitdir: {}\n", root.join("main/.git/worktrees/w").display()),
        )
        .unwrap();
        assert_eq!(checkout_head(&root.join("w")).unwrap(), a);
        assert!(checkout_head(&root.join("absent")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn staleness_compares_only_when_both_sides_are_known() {
        let a = "1111111111111111111111111111111111111111";
        let b = "2222222222222222222222222222222222222222";
        let root = scratch("stale");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/HEAD"), format!("{a}\n")).unwrap();
        let named = root.display().to_string();
        let environment = move |name: &str| (name == CHECKOUT_ENV).then(|| named.clone());
        assert_eq!(staleness(None, &environment).unwrap(), None);
        assert_eq!(staleness(Some(a), &|_| None).unwrap(), None);
        assert_eq!(staleness(Some(a), &environment).unwrap(), None);
        let stale = staleness(Some(b), &environment).unwrap().unwrap();
        assert_eq!(stale.pinned, a);
        assert!(stale.warning().contains("222222222222"));
        assert!(stale.refusal().contains(ALLOW_STALE_ENV));
        fs::remove_dir_all(&root).unwrap();
    }

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";
    const UPPER: &str = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";

    fn put(path: &Path, contents: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn link(target: &Path, path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
    }

    /// A checkout whose `.git/HEAD` holds `head`, and nothing else.
    fn plain(root: &Path, label: &str, head: &str) -> PathBuf {
        let checkout = root.join(label);
        put(&checkout.join(".git/HEAD"), head);
        checkout
    }

    /// A checkout on `main`, packed at [`A`], with no loose ref.
    fn packed_main(root: &Path, label: &str) -> PathBuf {
        let checkout = plain(root, label, "ref: refs/heads/main\n");
        put(
            &checkout.join(".git/packed-refs"),
            format!("{A} refs/heads/main\n"),
        );
        checkout
    }

    /// A linked worktree, as (checkout, its Git directory, common).
    fn linked(root: &Path, label: &str, head: &str) -> (PathBuf, PathBuf, PathBuf) {
        let common = root.join(label).join("main/.git");
        let git_dir = common.join("worktrees/w");
        put(&git_dir.join("HEAD"), head);
        put(&git_dir.join("commondir"), "../..\n");
        let checkout = root.join(label).join("w");
        put(
            &checkout.join(".git"),
            format!("gitdir: {}\n", git_dir.display()),
        );
        (checkout, git_dir, common)
    }

    fn make_fifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// `work` on a thread, so an open that waits on a pipe is a red
    /// test in five seconds instead of a hung suite.
    fn without_hanging<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the guard did not wait on a pipe")
    }

    fn head_of(checkout: &Path) -> Result<String, String> {
        let checkout = checkout.to_owned();
        without_hanging(move || checkout_head(&checkout))
    }

    #[test]
    fn symbolic_refs_are_followed_four_hops_and_no_further() {
        let root = scratch("symbolic");
        // An alias over its own older packed copy: the packed commit
        // is not the checkout's, with or without that copy.
        let checkout = plain(&root, "alias", "ref: refs/heads/alias\n");
        let git = checkout.join(".git");
        put(&git.join("refs/heads/alias"), "ref: refs/heads/main\n");
        put(&git.join("refs/heads/main"), format!("{B}\n"));
        put(&git.join("packed-refs"), format!("{A} refs/heads/alias\n"));
        assert_eq!(head_of(&checkout).unwrap(), B);
        fs::remove_file(git.join("packed-refs")).unwrap();
        assert_eq!(head_of(&checkout).unwrap(), B);
        // Four `ref:` hops in all, HEAD included, as Git allows; a
        // fifth, a two-ref cycle and a self-reference do not resolve.
        let chain = |label: &str, hops: &[&str]| {
            let checkout = plain(&root, label, &format!("ref: refs/heads/{}\n", hops[0]));
            for pair in hops.windows(2) {
                put(
                    &checkout.join(format!(".git/refs/heads/{}", pair[0])),
                    format!("ref: refs/heads/{}\n", pair[1]),
                );
            }
            put(
                &checkout.join(format!(".git/refs/heads/{}", hops[hops.len() - 1])),
                format!("{B}\n"),
            );
            checkout
        };
        assert_eq!(
            head_of(&chain("four", &["c3", "c2", "c1", "main"])).unwrap(),
            B
        );
        let error = head_of(&chain("five", &["c4", "c3", "c2", "c1", "main"])).unwrap_err();
        assert!(error.contains("symbolic"), "{error}");
        let checkout = plain(&root, "cycle", "ref: refs/heads/a\n");
        put(&checkout.join(".git/refs/heads/a"), "ref: refs/heads/b\n");
        put(&checkout.join(".git/refs/heads/b"), "ref: refs/heads/a\n");
        assert!(head_of(&checkout).unwrap_err().contains("refs/heads/a"));
        let checkout = plain(&root, "self", "ref: refs/heads/a\n");
        put(&checkout.join(".git/refs/heads/a"), "ref: refs/heads/a\n");
        assert!(head_of(&checkout).is_err());
        // A name a loose ref names is judged too, not only HEAD's.
        let checkout = plain(&root, "escape", "ref: refs/heads/main\n");
        put(
            &checkout.join(".git/refs/heads/main"),
            "ref: ../../outside\n",
        );
        put(&root.join("outside"), format!("{C}\n"));
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains("not a valid ref name"));
        // No space after `ref:`, a trailing space and a garbage
        // second line all resolve, as they do in Git; so does a
        // detached uppercase commit, returned lowercase.
        let checkout = plain(&root, "tight", "ref:refs/heads/main\n");
        put(
            &checkout.join(".git/refs/heads/main"),
            format!("{B} \ngarbage\n"),
        );
        assert_eq!(head_of(&checkout).unwrap(), B);
        let checkout = plain(&root, "detached", &format!("{UPPER}\n"));
        assert_eq!(head_of(&checkout).unwrap(), UPPER.to_ascii_lowercase());
        // A SHA-256 commit could never match the embedded forty
        // characters, so it errors rather than comparing in part.
        let checkout = plain(&root, "sha256", &format!("{}\n", "a".repeat(64)));
        assert!(head_of(&checkout).is_err());
        // Each hop is routed again: a common symbolic ref can name a
        // per-worktree ref, and the worktree's copy is the one read.
        let (checkout, git_dir, common) = linked(&root, "routed", "ref: refs/heads/alias\n");
        put(
            &common.join("refs/heads/alias"),
            "ref: refs/worktree/mine\n",
        );
        put(&common.join("refs/worktree/mine"), format!("{A}\n"));
        put(&git_dir.join("refs/worktree/mine"), format!("{B}\n"));
        assert_eq!(head_of(&checkout).unwrap(), B);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_present_loose_ref_never_revives_the_packed_commit() {
        let root = scratch("loose");
        // Corrupt, empty and non-UTF-8 loose refs over packed A.
        for (label, contents) in [
            ("corrupt", b"garbage\n".to_vec()),
            ("empty", Vec::new()),
            ("blank", b"\n".to_vec()),
            ("non-utf8", vec![0xff, b'\n']),
            ("short", b"abc123\n".to_vec()),
            ("oversize", "x".repeat(8193).into_bytes()),
        ] {
            let checkout = packed_main(&root, label);
            let loose = checkout.join(".git/refs/heads/main");
            put(&loose, contents);
            let error = head_of(&checkout).unwrap_err();
            assert!(
                error.contains(&loose.display().to_string()),
                "{label}: {error}"
            );
            if label == "oversize" {
                assert!(error.contains("8192"), "{error}");
            }
        }
        // Unreadable, a pipe and a dangling link are present too.
        let checkout = packed_main(&root, "unreadable");
        let loose = checkout.join(".git/refs/heads/main");
        put(&loose, format!("{B}\n"));
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&loose.display().to_string()));
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o644)).unwrap();
        let checkout = packed_main(&root, "pipe");
        let loose = checkout.join(".git/refs/heads/main");
        make_fifo(&loose);
        let error = head_of(&checkout).unwrap_err();
        assert!(error.contains(&loose.display().to_string()), "{error}");
        let checkout = packed_main(&root, "dangling");
        link(
            &root.join("nowhere"),
            &checkout.join(".git/refs/heads/main"),
        );
        assert!(head_of(&checkout).is_err(), "a dangling link is present");
        let checkout = packed_main(&root, "device");
        link(
            Path::new("/dev/null"),
            &checkout.join(".git/refs/heads/main"),
        );
        assert!(head_of(&checkout).is_err(), "a device is present");
        // `refs/heads` as a regular file is not absence either.
        let checkout = packed_main(&root, "not-a-directory");
        put(&checkout.join(".git/refs/heads"), "x\n");
        assert!(head_of(&checkout).is_err());
        // Uppercase resolves lowercase, and only a missing loose
        // ref or a directory at the ref itself falls to packed.
        let checkout = packed_main(&root, "upper");
        put(&checkout.join(".git/refs/heads/main"), format!("{UPPER}\n"));
        assert_eq!(head_of(&checkout).unwrap(), UPPER.to_ascii_lowercase());
        let checkout = packed_main(&root, "directory");
        fs::create_dir_all(checkout.join(".git/refs/heads/main")).unwrap();
        assert_eq!(head_of(&checkout).unwrap(), A);
        assert_eq!(head_of(&packed_main(&root, "missing")).unwrap(), A);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_linked_worktree_reads_each_ref_from_its_own_directory() {
        let root = scratch("worktree");
        let (checkout, git_dir, common) = linked(&root, "w", "ref: refs/heads/topic\n");
        // A stray worktree `refs/heads/` never shadows common.
        put(&git_dir.join("refs/heads/topic"), format!("{A}\n"));
        put(&common.join("refs/heads/topic"), format!("{B}\n"));
        assert_eq!(head_of(&checkout).unwrap(), B);
        // Each per-worktree namespace reads the worktree copy, and a
        // per-worktree name only in packed-refs does not resolve,
        // because those refs are never packed.
        for namespace in ["bisect", "rewritten", "worktree"] {
            put(
                &git_dir.join("HEAD"),
                format!("ref: refs/{namespace}/mine\n"),
            );
            put(
                &git_dir.join(format!("refs/{namespace}/mine")),
                format!("{B}\n"),
            );
            put(
                &common.join(format!("refs/{namespace}/mine")),
                format!("{A}\n"),
            );
            assert_eq!(head_of(&checkout).unwrap(), B, "{namespace}");
        }
        put(&git_dir.join("HEAD"), "ref: refs/worktree/only\n");
        put(
            &common.join("packed-refs"),
            format!("{B} refs/worktree/only\n"),
        );
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains("refs/worktree/only"));
        // A present `commondir` that cannot be read is an error,
        // never a fallback to the worktree directory, detached HEAD
        // included, as Git refuses it there too.
        let (checkout, git_dir, _) = linked(&root, "common", &format!("{B}\n"));
        let commondir = git_dir.join("commondir");
        put(&commondir, "");
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&commondir.display().to_string()));
        put(&commondir, "x".repeat(8193));
        assert!(head_of(&checkout).unwrap_err().contains("8192"));
        put(&commondir, "../..\n");
        fs::set_permissions(&commondir, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(head_of(&checkout).is_err());
        fs::set_permissions(&commondir, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_file(&commondir).unwrap();
        make_fifo(&commondir);
        assert!(head_of(&checkout).is_err(), "a pipe commondir");
        fs::remove_file(&commondir).unwrap();
        fs::create_dir(&commondir).unwrap();
        assert!(head_of(&checkout).is_err(), "a directory commondir");
        fs::remove_dir(&commondir).unwrap();
        link(&root.join("nowhere"), &commondir);
        assert!(head_of(&checkout).is_err(), "a dangling commondir");
        fs::remove_file(&commondir).unwrap();
        assert_eq!(head_of(&checkout).unwrap(), B, "missing is ordinary");
        // Missing means the Git directory itself is common.
        let (checkout, git_dir, common) = linked(&root, "ordinary", "ref: refs/heads/topic\n");
        fs::remove_file(git_dir.join("commondir")).unwrap();
        put(&git_dir.join("refs/heads/topic"), format!("{A}\n"));
        put(&common.join("refs/heads/topic"), format!("{B}\n"));
        assert_eq!(head_of(&checkout).unwrap(), A);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_ref_name_cannot_leave_the_git_directory() {
        let root = scratch("names");
        put(&root.join("outside"), format!("{C}\n"));
        let mut invalid = vec![
            root.join("outside").display().to_string(),
            "../../outside".to_owned(),
            String::new(),
            "refs".to_owned(),
            "refs/".to_owned(),
            "heads/main".to_owned(),
            "refs//x".to_owned(),
            "refs/heads/../x".to_owned(),
            "refs/heads/x.lock".to_owned(),
            "refs/heads/x.lock/y".to_owned(),
            "refs/heads/.x".to_owned(),
            "refs/heads/.invalid".to_owned(),
            "refs/heads/a..b".to_owned(),
            "refs/heads/a@{b".to_owned(),
            "refs/heads/x/".to_owned(),
            "refs/heads/x.".to_owned(),
            "refs/heads/a\u{1}b".to_owned(),
            "refs/heads/a\u{7f}b".to_owned(),
        ];
        for character in [' ', '\t', '\\', '~', '^', ':', '?', '*', '['] {
            invalid.push(format!("refs/heads/a{character}b"));
        }
        for (index, name) in invalid.iter().enumerate() {
            let checkout = plain(&root, &format!("bad-{index}"), &format!("ref: {name}\n"));
            let error = head_of(&checkout).unwrap_err();
            assert!(error.contains("not a valid ref name"), "{name:?}: {error}");
        }
        // Names Git accepts still resolve, unicode included.
        for (index, name) in [
            "refs/x",
            "refs/heads/-x",
            "refs/heads/@",
            "refs/heads/a.b",
            "refs/heads/x./y",
            "refs/heads/x.LOCK",
            "refs/heads/a]b",
            "refs/heads/café-λ",
        ]
        .iter()
        .enumerate()
        {
            let checkout = plain(&root, &format!("good-{index}"), &format!("ref: {name}\n"));
            put(&checkout.join(".git").join(name), format!("{B}\n"));
            assert_eq!(head_of(&checkout).unwrap(), B, "{name}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn git_directories_are_named_honestly_and_links_are_followed() {
        let root = scratch("directories");
        // An empty `gitdir:` names no directory, however stray a
        // HEAD in the checkout root; garbage and absence likewise.
        let checkout = root.join("empty-gitdir");
        put(&checkout.join(".git"), "gitdir: \n");
        put(&checkout.join("HEAD"), format!("{C}\n"));
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&checkout.join(".git").display().to_string()));
        let checkout = root.join("garbage-git");
        put(&checkout.join(".git"), "elsewhere\n");
        assert!(head_of(&checkout).is_err());
        let checkout = root.join("missing-git");
        fs::create_dir_all(&checkout).unwrap();
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&checkout.join(".git").display().to_string()));
        // Pipes error promptly, at `.git` and at HEAD.
        let checkout = root.join("pipe-git");
        make_fifo(&checkout.join(".git"));
        assert!(head_of(&checkout).is_err());
        let checkout = root.join("pipe-head");
        make_fifo(&checkout.join(".git/HEAD"));
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&checkout.join(".git/HEAD").display().to_string()));
        let checkout = root.join("directory-head");
        fs::create_dir_all(checkout.join(".git/HEAD")).unwrap();
        assert!(head_of(&checkout).is_err());
        let checkout = plain(&root, "unborn", "ref: refs/heads/main\n");
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains("cannot resolve refs/heads/main"));
        // This is a checkout, not private state: a symlinked loose
        // ref and a symlinked `.git` resolve, and a shared mode-644
        // checkout is not refused for its mode.
        let checkout = plain(&root, "linked-ref", "ref: refs/heads/main\n");
        put(&root.join("real-main"), format!("{B}\n"));
        link(
            &root.join("real-main"),
            &checkout.join(".git/refs/heads/main"),
        );
        assert_eq!(head_of(&checkout).unwrap(), B);
        let real = root.join("real-git");
        put(&real.join("HEAD"), "ref: refs/heads/main\n");
        put(&real.join("refs/heads/main"), format!("{B}\n"));
        let checkout = root.join("linked-git");
        fs::create_dir_all(&checkout).unwrap();
        link(&real, &checkout.join(".git"));
        assert_eq!(head_of(&checkout).unwrap(), B);
        let checkout = plain(&root, "shared", "ref: refs/heads/main\n");
        put(&checkout.join(".git/refs/heads/main"), format!("{B}\n"));
        for path in [
            checkout.join(".git/HEAD"),
            checkout.join(".git/refs/heads/main"),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(head_of(&checkout).unwrap(), B);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn packed_refs_are_bytes_without_a_total_cap() {
        let root = scratch("packed");
        let staged = |label: &str, packed: Vec<u8>| {
            let checkout = plain(&root, label, "ref: refs/heads/main\n");
            put(&checkout.join(".git/packed-refs"), packed);
            checkout
        };
        // A non-UTF-8 other ref, an overlong other line, comments,
        // peeled lines, look-alike names and CRLF do not hide the
        // target, and no final newline is needed.
        let mut packed = format!("# pack-refs with: peeled\r\n{A} refs/heads/").into_bytes();
        packed.extend_from_slice(b"\xff\xfe\r\n");
        packed.extend_from_slice(format!("^{C}\r\n{A} refs/heads/").as_bytes());
        packed.extend_from_slice("x".repeat(20_000).as_bytes());
        packed.extend_from_slice(
            format!(
                "\n# {A} refs/heads/main\n^{A} refs/heads/main\n\n\
                 {A} refs/heads/main2\n{A} refs/heads/xrefs/heads/main\n{B} refs/heads/main"
            )
            .as_bytes(),
        );
        assert_eq!(head_of(&staged("bytes", packed)).unwrap(), B);
        let checkout = staged(
            "crlf",
            format!("{A} refs/heads/other\r\n{B} refs/heads/main\r\n").into_bytes(),
        );
        assert_eq!(head_of(&checkout).unwrap(), B);
        let checkout = staged("upper", format!("{UPPER} refs/heads/main\n").into_bytes());
        assert_eq!(head_of(&checkout).unwrap(), UPPER.to_ascii_lowercase());
        // No total cap is pinned by accident: the target sits past
        // many other refs.
        let mut packed = String::new();
        for index in 0..5_000 {
            packed.push_str(&format!("{A} refs/heads/other-{index:05}\n"));
        }
        packed.push_str(&format!("{B} refs/heads/main\n"));
        assert_eq!(head_of(&staged("many", packed.into_bytes())).unwrap(), B);
        // An other name that runs on past the kept line bound, where
        // what was kept ends with the target's name, is still other.
        let packed = format!(
            "{} refs/heads/mainx\n{B} refs/heads/main\n",
            "x".repeat(16_384 - 16)
        );
        assert_eq!(
            head_of(&staged("boundary", packed.into_bytes())).unwrap(),
            B
        );
        // A second target line, after a valid first one, is an error
        // by name rather than a guess at Git's search.
        let checkout = staged(
            "duplicate",
            format!("{A} refs/heads/main\n{B} refs/heads/main\n").into_bytes(),
        );
        let error = head_of(&checkout).unwrap_err();
        assert!(
            error.contains(&checkout.join(".git/packed-refs").display().to_string()),
            "{error}"
        );
        // A line that names the target any other way is malformed,
        // even before a valid line and even past the line bound.
        for (index, line) in [
            "garbage refs/heads/main".to_owned(),
            "refs/heads/main".to_owned(),
            "abc refs/heads/main".to_owned(),
            format!("{} refs/heads/main", "z".repeat(40)),
            format!("{A}1 refs/heads/main"),
            format!("{A}  refs/heads/main"),
            format!("{A}\trefs/heads/main"),
            format!("{A} refs/heads/main extra"),
            format!("{A} refs/heads/main "),
            format!("{A} refs/heads/main {}", "x".repeat(20_000)),
        ]
        .iter()
        .enumerate()
        {
            let checkout = staged(
                &format!("malformed-{index}"),
                format!("{line}\n{B} refs/heads/main\n").into_bytes(),
            );
            let error = head_of(&checkout).unwrap_err();
            assert!(error.contains("packed-refs"), "{index}: {error}");
            assert!(error.contains("malformed"), "{index}: {error}");
        }
        // Present but unreadable, a pipe, a directory or a dangling
        // link is an error by name; only missing is empty.
        let checkout = staged("unreadable", format!("{B} refs/heads/main\n").into_bytes());
        let packed = checkout.join(".git/packed-refs");
        fs::set_permissions(&packed, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&packed.display().to_string()));
        fs::set_permissions(&packed, fs::Permissions::from_mode(0o644)).unwrap();
        for label in ["pipe", "directory", "dangling"] {
            let checkout = plain(&root, label, "ref: refs/heads/main\n");
            let packed = checkout.join(".git/packed-refs");
            match label {
                "pipe" => make_fifo(&packed),
                "directory" => fs::create_dir_all(&packed).unwrap(),
                _ => link(&root.join("nowhere"), &packed),
            }
            assert!(
                head_of(&checkout)
                    .unwrap_err()
                    .contains(&packed.display().to_string()),
                "{label}"
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_first_line_is_bounded_and_the_rest_is_not_read() {
        let root = scratch("first-line");
        // Exactly 8 KiB of first line, staged on a `gitdir:` line
        // padded with the spaces trimming drops; one byte more
        // errors, naming the cap.
        put(&root.join("real/HEAD"), format!("{B}\n"));
        let line = "gitdir: ../real";
        for (label, bytes) in [("at-cap", 8192), ("past-cap", 8193)] {
            let checkout = root.join(label);
            put(
                &checkout.join(".git"),
                format!("{line}{}\n", " ".repeat(bytes - line.len())),
            );
            if bytes == 8192 {
                assert_eq!(head_of(&checkout).unwrap(), B);
            } else {
                let error = head_of(&checkout).unwrap_err();
                assert!(error.contains("8192"), "{error}");
                assert!(
                    error.contains(&checkout.join(".git").display().to_string()),
                    "{error}"
                );
            }
        }
        // Trailing lines stay unread, however long or non-UTF-8, as
        // Git ignores them; a non-UTF-8 first line errors by name,
        // and CRLF resolves.
        let checkout = plain(&root, "trailing", "");
        let mut head = format!("{B}\n").into_bytes();
        head.extend_from_slice(&[0xff; 20_000]);
        put(&checkout.join(".git/HEAD"), head);
        assert_eq!(head_of(&checkout).unwrap(), B);
        let checkout = plain(&root, "non-utf8", "");
        put(&checkout.join(".git/HEAD"), [0xff, b'\n']);
        assert!(head_of(&checkout)
            .unwrap_err()
            .contains(&checkout.join(".git/HEAD").display().to_string()));
        let checkout = plain(&root, "crlf", "ref: refs/heads/main\r\n");
        put(&checkout.join(".git/refs/heads/main"), format!("{B}\r\n"));
        assert_eq!(head_of(&checkout).unwrap(), B);
        fs::remove_dir_all(&root).unwrap();
    }
}
