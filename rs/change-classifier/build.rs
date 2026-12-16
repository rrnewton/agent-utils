//! Records a source revision a deliberate build named, for `change-classifier --version`.
//!
//! `CHANGE_CLASSIFIER_SOURCE_COMMIT` (a 40-character lowercase hexadecimal Git commit) and
//! `CHANGE_CLASSIFIER_SOURCE_DIRTY` (`0` or `1`, which requires the commit) cover builds that have no
//! checkout to stamp, such as one from an archive. A malformed value fails the build
//! rather than publishing a revision nobody can match.
//!
//! Nothing is read from Git here, and that's the point (#3199 head-provenance-stamping).
//! A build script that watches HEAD makes every commit a rebuild of its package and
//! everything above it, including commits that touch nothing this binary is built from.
//! A checkout build gets its exact commit from the hash-bound stamp the builder leaves
//! beside the executable, which `build_stamp` reads at runtime; builds stay reproducible
//! either way, because nothing time-dependent is recorded.

use std::env::{self, VarError};

const SOURCE_COMMIT: &str = "CHANGE_CLASSIFIER_SOURCE_COMMIT";
const SOURCE_DIRTY: &str = "CHANGE_CLASSIFIER_SOURCE_DIRTY";

fn commit_hex(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// The variable's nonempty value; `None` when it is unset or empty.
fn read(name: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={name}");
    match env::var(name) {
        Ok(value) if value.is_empty() => None,
        Ok(value) => Some(value),
        Err(VarError::NotPresent) => None,
        Err(VarError::NotUnicode(value)) => panic!("{name} is not valid Unicode: {value:?}"),
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let commit = read(SOURCE_COMMIT);
    let dirty = read(SOURCE_DIRTY);
    if let Some(value) = &dirty {
        assert!(
            value == "0" || value == "1",
            "{SOURCE_DIRTY} must be 0 or 1, got {value:?}"
        );
        assert!(
            commit.is_some(),
            "{SOURCE_DIRTY} describes {SOURCE_COMMIT}; set both or neither"
        );
    }
    if let Some(commit) = commit {
        assert!(
            commit_hex(&commit),
            "{SOURCE_COMMIT} must be a 40-character lowercase hexadecimal Git commit, got {commit:?}"
        );
        println!("cargo:rustc-env=CHANGE_CLASSIFIER_BUILD_COMMIT={commit}");
        println!(
            "cargo:rustc-env=CHANGE_CLASSIFIER_BUILD_DIRTY={}",
            if dirty.as_deref() == Some("1") {
                "1"
            } else {
                "0"
            }
        );
    }
}
