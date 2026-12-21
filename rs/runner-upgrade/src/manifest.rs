//! The signed release manifest, and everything a caller must prove about
//! it before any byte it names is executed.
//!
//! The manifest travels as strict JSON, because a person should be able
//! to read what a release claims. The signature does not cover that JSON.
//! It covers a canonical binary encoding built from the parsed fields —
//! a domain separator, then each string length-prefixed and each integer
//! at a fixed big-endian width, in one fixed order — so key order,
//! whitespace and number spelling in the transport cannot change what
//! was signed, and no field can borrow bytes from its neighbour. farmd's
//! profile manifest already hashes a canonical encoding for the same
//! reason; this module follows that shape rather than inventing another.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Schema of a signed release manifest.
pub const MANIFEST_SCHEMA: &str = "runner-upgrade/manifest/v1";

/// Domain separator at the head of every canonical manifest encoding.
/// A release key must never produce a signature some other protocol
/// could replay, so the signed bytes name this protocol themselves.
const MANIFEST_DOMAIN: &[u8] = b"runner-upgrade/manifest/v1\n";

/// One file of a release: where it lands inside the version directory,
/// and the exact bytes it must hold.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactFile {
    /// Path relative to the version directory, with `/` separators.
    /// Absolute paths, `..`, empty components and backslashes refuse,
    /// because a manifest is not a reason to write outside the version
    /// directory it describes.
    pub path: String,
    /// SHA-256 of the file, 64 lowercase hexadecimal characters.
    pub sha256: String,
    /// Exact size in bytes. The staged copy must match it before its
    /// digest is even compared, so a source can't stream without bound.
    pub size: u64,
    /// Whether the staged copy is made executable (and read-only,
    /// either way).
    pub executable: bool,
}

/// A release, as the release signer described it. Every field here is
/// inside the signature except `key_id` and `signature` themselves;
/// `key_id` only selects which pinned key judges the rest, so a source
/// that rewrites it picks a different judge and still needs that key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// [`MANIFEST_SCHEMA`], exactly.
    pub schema: String,
    /// The runner this release replaces, as its stable slug. Binding
    /// the runner into the signature stops a release signed for one
    /// daemon from being replayed at another.
    pub runner: String,
    /// The target triple the artifacts were built for, for example
    /// `x86_64-unknown-linux-gnu`. It must equal the triple compiled
    /// into the running binary; nothing here guesses from a file name.
    pub target_triple: String,
    /// Full commit the artifacts were built from, 40 lowercase
    /// hexadecimal characters.
    pub commit: String,
    /// The tool's semantic version. People read this one. No ordering
    /// decision uses it, because versions don't move monotonically
    /// across every commit a release could name.
    pub version: String,
    /// The signer's monotonic release sequence for this runner, across
    /// every target. This is the number the no-downgrade rule compares;
    /// the design document says plainly what trusting it means.
    pub release_sequence: u64,
    /// The exact wire protocol the release speaks, when the runner has
    /// one. A runner whose peers require an exact wire refuses a
    /// release that names any other, or none.
    pub wire: Option<String>,
    /// The durable-state schema the candidate writes, when the runner
    /// has state a candidate could migrate. A change here refuses
    /// unless local policy says an adapter backs state up first,
    /// because rollback restores the binary and never the data.
    pub state_schema: Option<String>,
    /// The file a supervisor starts, relative to the version
    /// directory. It must be one of `files`, and executable.
    pub entrypoint: String,
    /// Every file of the release, sorted by path, with no repeats.
    pub files: Vec<ArtifactFile>,
    /// Which release key signed this manifest.
    pub key_id: String,
    /// Ed25519 signature over [`Manifest::canonical_bytes`], 128
    /// lowercase hexadecimal characters.
    pub signature: String,
}

/// Append one length-prefixed string to a canonical encoding.
fn put_text(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u64).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

impl Manifest {
    /// The exact bytes the release key signs. Release tooling and the
    /// verifier share this one function, so the two can't drift.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = MANIFEST_DOMAIN.to_vec();
        put_text(&mut out, &self.schema);
        put_text(&mut out, &self.runner);
        put_text(&mut out, &self.target_triple);
        put_text(&mut out, &self.commit);
        put_text(&mut out, &self.version);
        out.extend_from_slice(&self.release_sequence.to_be_bytes());
        match &self.wire {
            Some(wire) => {
                out.push(1);
                put_text(&mut out, wire);
            }
            None => out.push(0),
        }
        match &self.state_schema {
            Some(schema) => {
                out.push(1);
                put_text(&mut out, schema);
            }
            None => out.push(0),
        }
        put_text(&mut out, &self.entrypoint);
        out.extend_from_slice(&(self.files.len() as u64).to_be_bytes());
        for file in &self.files {
            put_text(&mut out, &file.path);
            put_text(&mut out, &file.sha256);
            out.extend_from_slice(&file.size.to_be_bytes());
            out.push(u8::from(file.executable));
        }
        out
    }

    /// The directory name this release stages into: sequence first, so
    /// a listing sorts in release order, then enough of the commit to
    /// recognise it. The full commit stands in the manifest inside.
    #[must_use]
    pub fn directory_name(&self) -> String {
        let short = self.commit.get(..12).unwrap_or(&self.commit);
        format!("{}-{short}", self.release_sequence)
    }

    /// Total bytes of every file, checked against the caller's cap
    /// before a source is asked for any of them.
    #[must_use]
    pub fn total_size(&self) -> u64 {
        self.files
            .iter()
            .fold(0u64, |total, file| total.saturating_add(file.size))
    }

    /// Shape checks that don't need local policy: schema, hex fields,
    /// sorted unique safe paths, and an entrypoint the file list
    /// actually carries. The engine runs these before the signature,
    /// because a malformed manifest shouldn't get as far as crypto.
    pub fn validate_shape(&self) -> Result<(), String> {
        if self.schema != MANIFEST_SCHEMA {
            return Err(format!(
                "manifest schema is {:?}, not {MANIFEST_SCHEMA}",
                self.schema
            ));
        }
        if !is_slug(&self.runner) {
            return Err(format!("manifest runner {:?} is not a slug", self.runner));
        }
        if self.target_triple.is_empty()
            || !self
                .target_triple
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(format!(
                "manifest target triple {:?} is malformed",
                self.target_triple
            ));
        }
        if !lowercase_hex(&self.commit, 40) {
            return Err("manifest commit is not 40 lowercase hex".to_owned());
        }
        if self.version.is_empty() || self.version.len() > 64 {
            return Err("manifest version is empty or implausibly long".to_owned());
        }
        if self.release_sequence == 0 {
            return Err(
                "manifest release sequence is 0, which no signer may issue".to_owned(),
            );
        }
        if self.files.is_empty() {
            return Err("manifest names no files".to_owned());
        }
        let mut previous: Option<&str> = None;
        for file in &self.files {
            safe_relative_path(&file.path)?;
            if file.path == "manifest.json" {
                return Err(
                    "manifest.json is where the signed manifest itself stands".to_owned(),
                );
            }
            if !lowercase_hex(&file.sha256, 64) {
                return Err(format!(
                    "manifest file {} has no SHA-256 in 64 lowercase hex",
                    file.path
                ));
            }
            if let Some(previous) = previous {
                if previous >= file.path.as_str() {
                    return Err(
                        "manifest files are not sorted by path without repeats".to_owned(),
                    );
                }
            }
            previous = Some(&file.path);
        }
        match self.files.iter().find(|file| file.path == self.entrypoint) {
            Some(file) if file.executable => Ok(()),
            Some(_) => Err(format!(
                "manifest entrypoint {} is not executable",
                self.entrypoint
            )),
            None => Err(format!(
                "manifest entrypoint {} is not one of its files",
                self.entrypoint
            )),
        }
    }
}

/// Whether `value` is a lowercase slug: letters, digits, single hyphens.
fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('-')
        && !value.ends_with('-')
        && !value.contains("--")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether `value` is exactly `length` lowercase hexadecimal characters.
pub(crate) fn lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Refuse a manifest path that could land outside its version
/// directory, on either platform. Windows separators and drive
/// spellings refuse here rather than at write time, so the Linux
/// verifier and the Windows one judge one manifest the same way.
fn safe_relative_path(path: &str) -> Result<(), String> {
    let bad = path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return Err(format!(
            "manifest path {path:?} is not a plain relative path inside the version directory"
        ));
    }
    Ok(())
}

/// Decode fixed-length lowercase hex, or `None`.
pub(crate) fn unhex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if !lowercase_hex(value, N * 2) {
        return None;
    }
    let mut out = [0u8; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => byte - b'0',
            _ => byte - b'a' + 10,
        };
        out[index] = digit(pair[0]) * 16 + digit(pair[1]);
    }
    Some(out)
}

/// Encode bytes as lowercase hex.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One pinned release key. Release keys are their own keyring: a farm
/// server's identity, a chat bridge's credential and a transport peer
/// are all different principals, and none of them may sign a release
/// just because a runner already trusts it for something else.
#[derive(Clone, Debug)]
pub struct ReleaseKey {
    id: String,
    verifying: ed25519_dalek::VerifyingKey,
}

impl ReleaseKey {
    /// Pin a release key from its 64-hex public key. Weak points
    /// refuse, the way farmd's registration refuses them.
    pub fn from_hex(id: &str, public_key: &str) -> Result<Self, String> {
        if !is_slug(id) {
            return Err(format!("release key id {id:?} is not a slug"));
        }
        let bytes = unhex::<32>(public_key)
            .ok_or_else(|| format!("release key {id} is not 64 lowercase hex"))?;
        let verifying = ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            .map_err(|_| format!("release key {id} is not a valid Ed25519 point"))?;
        if verifying.is_weak() {
            return Err(format!("release key {id} is a weak Ed25519 point"));
        }
        Ok(Self {
            id: id.to_owned(),
            verifying,
        })
    }

    /// The key's identifier, as manifests name it.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The public key bytes, for separation checks against transport
    /// peers.
    #[must_use]
    pub fn public_bytes(&self) -> [u8; 32] {
        *self.verifying.as_bytes()
    }
}

/// The release keys a runner pins, plus the identifiers it has been
/// told never to trust again. Rotation is two active keys for a while:
/// the new one signs, the old one stays pinned until every runner has
/// moved, and only then does it leave the ring. Revocation is a name
/// in `revoked`, judged before the signature, so a revoked key's
/// perfectly valid signature still refuses.
#[derive(Clone, Debug, Default)]
pub struct ReleaseKeyring {
    /// Keys whose signatures count.
    pub active: Vec<ReleaseKey>,
    /// Key identifiers that must never count again, even while an old
    /// pin still lists them as active.
    pub revoked: BTreeSet<String>,
}

impl ReleaseKeyring {
    /// Verify a manifest's signature against the pinned ring, strictly
    /// (`verify_strict`, as farmd's server authentication does, so
    /// small-order and non-canonical spellings don't pass).
    pub fn verify(&self, manifest: &Manifest) -> Result<(), String> {
        if self.revoked.contains(&manifest.key_id) {
            return Err(format!(
                "release key {} is revoked, so its manifest does not count",
                manifest.key_id
            ));
        }
        let key = self
            .active
            .iter()
            .find(|key| key.id == manifest.key_id)
            .ok_or_else(|| {
                format!(
                    "manifest names release key {}, which this runner does not pin",
                    manifest.key_id
                )
            })?;
        let signature = unhex::<64>(&manifest.signature)
            .map(|bytes| ed25519_dalek::Signature::from_bytes(&bytes))
            .ok_or("manifest signature is not 128 lowercase hex")?;
        key.verifying
            .verify_strict(&manifest.canonical_bytes(), &signature)
            .map_err(|_| {
                format!(
                    "manifest signature does not verify under release key {}",
                    key.id
                )
            })
    }
}
