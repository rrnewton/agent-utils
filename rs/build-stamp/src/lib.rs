//! The exact source revision of the running binary, without making that revision a
//! compile-time input.
//!
//! A build script that reads the checkout's HEAD turns every commit into a rebuild of
//! its package and everything above it, including commits that touch nothing the binary
//! is built from. This crate splits the two jobs apart. Compilation only ever sees a
//! commit a deliberate build named in its environment, which is what an archive build
//! has. A checkout build instead leaves a small stamp beside the executable once Cargo
//! has judged freshness, and the binary reads that stamp at runtime.
//!
//! The stamp is `<executable>.provenance`, one `key=value` per line. Three fields
//! matter here:
//!
//! - `binary_sha256`: the executable's SHA-256, lowercase hexadecimal;
//! - `git_head`: the full commit the checkout named when the builder stamped it;
//! - `dirty`: `0` or `1`, whether the binary's inputs had uncommitted changes.
//!
//! Other fields may ride along for the builder's own bookkeeping. The reader hashes the
//! executable before it believes any of the rest, so a binary swapped under an old stamp
//! reports no revision instead of inheriting one. A missing, oversized or malformed
//! stamp reads the same way. Nothing here runs Git or reads the environment at runtime,
//! because a revision the caller can set is not provenance.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Largest stamp the reader will open. Real stamps are a few hundred bytes; the cap only
/// keeps a stray large file beside an executable from becoming a memory problem.
const MAX_STAMP_BYTES: u64 = 64 * 1024;

/// A binary's source revision: the commit it was built from, and whether its inputs had
/// uncommitted changes at the time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Revision {
    /// Full lowercase hexadecimal commit.
    pub commit: String,
    /// The build's inputs had uncommitted or untracked changes, so the commit alone
    /// doesn't describe what runs.
    pub dirty: bool,
}

impl Revision {
    /// `commit`, or `commit (dirty)` when the inputs weren't clean.
    pub fn describe(&self) -> String {
        if self.dirty {
            format!("{} (dirty)", self.commit)
        } else {
            self.commit.clone()
        }
    }
}

/// Whether `value` is exactly `length` lowercase hexadecimal characters.
fn lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// The revision of the running binary, when one is known.
///
/// `embedded_commit` and `embedded_dirty` are the values the caller's build script
/// passed through from a deliberate build's environment, usually
/// `option_env!("<TOOL>_BUILD_COMMIT")` and its dirty sibling. An embedded commit wins,
/// because the builder named it for these exact bytes. Otherwise the stamp beside the
/// executable answers, if there is one and its hash matches.
pub fn revision(embedded_commit: Option<&str>, embedded_dirty: Option<&str>) -> Option<Revision> {
    if let Some(commit) = embedded_commit.filter(|commit| lowercase_hex(commit, 40)) {
        return Some(Revision {
            commit: commit.to_owned(),
            dirty: embedded_dirty == Some("1"),
        });
    }
    stamped().clone()
}

/// The commit of the running binary, or `unknown` when nothing records one.
///
/// This is the text most `--version` lines want. Callers that also print or compare the
/// dirty flag use [`revision`] instead.
pub fn commit_text(embedded_commit: Option<&str>, embedded_dirty: Option<&str>) -> String {
    revision(embedded_commit, embedded_dirty)
        .map(|revision| revision.commit)
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The two lines a `--version` flag prints after the program name: the semver compiled
/// in from the manifest, then `commit <commit>` or `commit unknown`.
///
/// The text is cached and leaked once per distinct input, because argument parsers want
/// a `&'static str` and a process only ever asks about its own binary.
pub fn version_text(
    semver: &str,
    embedded_commit: Option<&str>,
    embedded_dirty: Option<&str>,
) -> &'static str {
    type Cached = (String, Option<String>, Option<String>, &'static str);
    static TEXTS: Mutex<Vec<Cached>> = Mutex::new(Vec::new());
    let key = (
        semver.to_owned(),
        embedded_commit.map(str::to_owned),
        embedded_dirty.map(str::to_owned),
    );
    let mut texts = TEXTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, _, _, text)) = texts
        .iter()
        .find(|(a, b, c, _)| (a, b, c) == (&key.0, &key.1, &key.2))
    {
        return text;
    }
    let text: &'static str = Box::leak(
        format!(
            "{semver}\ncommit {}",
            commit_text(embedded_commit, embedded_dirty)
        )
        .into_boxed_str(),
    );
    texts.push((key.0, key.1, key.2, text));
    text
}

/// The stamp beside this executable, read once per process. Hashing the executable on
/// every call would make a revision check in a hot path cost real I/O for an answer that
/// cannot change while the process runs.
fn stamped() -> &'static Option<Revision> {
    static STAMPED: OnceLock<Option<Revision>> = OnceLock::new();
    STAMPED.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| read_stamp(&exe))
    })
}

/// The stamp path for `executable`: its own name with `.provenance` appended, so a binary
/// called `tool.d` gets `tool.d.provenance` rather than losing a suffix.
fn stamp_path(executable: &Path) -> PathBuf {
    let mut name = executable.as_os_str().to_owned();
    name.push(".provenance");
    PathBuf::from(name)
}

/// Read and verify the stamp beside `executable`. Every failure — no file, a duplicate or
/// malformed field, a hash that doesn't match these bytes — is `None`, because the caller
/// needs a revision it can trust or an honest absence, never a reason to guess.
fn read_stamp(executable: &Path) -> Option<Revision> {
    let path = stamp_path(executable);
    if fs::metadata(&path).ok()?.len() > MAX_STAMP_BYTES {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let mut binary_sha256: Option<&str> = None;
    let mut git_head: Option<&str> = None;
    let mut dirty: Option<&str> = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let slot = match key {
            "binary_sha256" => &mut binary_sha256,
            "git_head" => &mut git_head,
            "dirty" => &mut dirty,
            _ => continue,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(value);
    }
    let commit = git_head.filter(|commit| lowercase_hex(commit, 40))?;
    let expected = binary_sha256.filter(|hash| lowercase_hex(hash, 64))?;
    let dirty = match dirty {
        Some("0") => false,
        Some("1") => true,
        _ => return None,
    };
    if sha256_of(executable).as_deref() != Some(expected) {
        return None;
    }
    Some(Revision {
        commit: commit.to_owned(),
        dirty,
    })
}

/// The SHA-256 of a file's bytes, lowercase hexadecimal.
fn sha256_of(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Some(
        digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "build-stamp-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    /// An executable with `bytes`, stamped for `COMMIT` unless `stamp` says otherwise.
    fn stamped_binary(root: &Path, bytes: &[u8], stamp: Option<String>) -> PathBuf {
        let executable = root.join("tool.d");
        fs::write(&executable, bytes).unwrap();
        let stamp = stamp.unwrap_or_else(|| {
            format!(
                "source_fp={}\nbinary_sha256={}\ngit_head={COMMIT}\ndirty=1\ntoolchain_fp={}\n",
                "a".repeat(64),
                sha256_of(&executable).unwrap(),
                "b".repeat(64)
            )
        });
        fs::write(stamp_path(&executable), stamp).unwrap();
        executable
    }

    #[test]
    fn a_matching_stamp_names_the_commit_and_dirty_flag() {
        let root = scratch("matching");
        let executable = stamped_binary(&root, b"binary bytes", None);
        // The suffix is appended, never replaced.
        assert!(root.join("tool.d.provenance").is_file());
        assert_eq!(
            read_stamp(&executable),
            Some(Revision {
                commit: COMMIT.to_owned(),
                dirty: true
            })
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_swapped_binary_or_broken_stamp_reads_as_no_revision() {
        let root = scratch("broken");
        // Same stamp, different bytes: the hash is what binds them.
        let executable = stamped_binary(&root, b"first build", None);
        fs::write(&executable, b"second build, never stamped").unwrap();
        assert_eq!(read_stamp(&executable), None);

        let hash = sha256_of(&executable).unwrap();
        for stamp in [
            format!("binary_sha256={hash}\ngit_head={COMMIT}\n"), // no dirty flag
            format!("binary_sha256={hash}\ngit_head=\ndirty=0\n"),
            format!(
                "binary_sha256={hash}\ngit_head={}\ndirty=0\n",
                "A".repeat(40)
            ),
            format!("binary_sha256={hash}\ngit_head={COMMIT}\ndirty=maybe\n"),
            format!("binary_sha256={hash}\ngit_head={COMMIT}\ngit_head={COMMIT}\ndirty=0\n"),
            format!("git_head={COMMIT}\ndirty=0\n"),
            "not a stamp at all\n".to_owned(),
        ] {
            fs::write(stamp_path(&executable), &stamp).unwrap();
            assert_eq!(read_stamp(&executable), None, "{stamp:?}");
        }
        fs::remove_file(stamp_path(&executable)).unwrap();
        assert_eq!(read_stamp(&executable), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_embedded_commit_wins_and_malformed_ones_fall_through() {
        assert_eq!(
            revision(Some(COMMIT), Some("1")),
            Some(Revision {
                commit: COMMIT.to_owned(),
                dirty: true
            })
        );
        assert!(!revision(Some(COMMIT), None).unwrap().dirty);
        assert_eq!(commit_text(Some(COMMIT), Some("0")), COMMIT);
        // The test binary itself carries no stamp, so a malformed embedded value has
        // nothing to fall back to and the answer stays honest.
        assert_eq!(revision(Some("unknown"), Some("1")), stamped().clone());
        assert_eq!(
            Revision {
                commit: COMMIT.to_owned(),
                dirty: true
            }
            .describe(),
            format!("{COMMIT} (dirty)")
        );
    }
}
