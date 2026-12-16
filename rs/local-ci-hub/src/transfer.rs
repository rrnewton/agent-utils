//! Immutable-content manifests and classification-gated route selection.
//!
//! This module moves no bytes. It is the pure policy half of a bulk
//! transfer: a validated manifest names exact, digest-addressed bytes and
//! their classification, and [`select_route`] decides which route may
//! carry them from caller-supplied facts about the two machines. Claims,
//! leases, ledgers, receipts and grants stay in their current control
//! paths, because no bulk route supplies their atomicity, and the
//! manifest itself carries no filename, path, bucket or object key. Its
//! external approval is an opaque digest reference for the same reason,
//! because readable text would go wherever the canonical bytes go.
//!
//! The downstream-connector boundary of `ci-hub-store-wire/v1` is the
//! shape a later connector keeps: the upstream binary owns semantics,
//! the downstream process owns transport and credentials, limits arrive
//! in a `hello` exchange, and refusals stay disjoint from test results.
//! Version 1 itself is not stretched. Its [`crate::store::Store`] trait
//! appends ledger events and fetches bounded base64 evidence; it has no
//! object upload, existence check, time to live or delete, so a bulk
//! connector needs its own versioned contract that passes local file
//! paths, digests, lengths and expiry rather than bytes in JSON. Nothing
//! here adds a variant to the frozen v1 refusal classes either. Route
//! refusals carry their own stable names, because a policy refusal such
//! as "this classification forbids an external route" is not a malformed
//! request and must not be recorded as one.
//!
//! Classification gates selection before availability does, and every
//! skipped route returns its refusal beside the winner. A fallback is
//! therefore never silent, and a route failure never changes the trust
//! boundary on its own: an internal-only payload cannot reach the
//! external route however broken the internal routes are, while an
//! external-approved payload still needs consent for this transfer
//! before the external route is even judged on its facts.
//!
//! The selector is policy, not a probe and not an authorization. Callers
//! build the facts from configuration and probes, so the facts are
//! claims, and a connector still has to prove each one itself at both
//! ends: both pinned device keys in a handshake, enrollment and the
//! grant record rather than a boolean, a bucket authorization check,
//! and encryption for the receiver before an upload starts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// The only manifest version this module writes or reads.
pub const MANIFEST_VERSION: &str = "store-transfer-manifest/v1";

/// The most chunks one manifest may name.
///
/// At an average chunk of about 512 KiB this covers roughly 512 GiB,
/// while the manifest stays a control-plane message rather than a bulk
/// payload of its own. Any other size bound belongs to a connector's
/// negotiated limits, not to the manifest format.
pub const MAX_MANIFEST_CHUNKS: usize = 1_048_576;

// Domain separation for [`ApprovalRef::for_record`], so an approval
// reference never doubles as a content or manifest digest of the same
// bytes. The manifest version pins it.
const APPROVAL_DOMAIN: &[u8] = b"store-transfer-approval/v1\0";

/// How a manifest's bytes are addressed.
///
/// New large blobs should use BLAKE3-256, computed in parallel by the
/// hasher that produces the manifest. SHA-256 stays available for
/// content that an existing digest vocabulary already addresses that
/// way, such as CI evidence. This module hashes no payload; it validates
/// the digests a caller supplies, and a connector must recompute and
/// reject a mismatch before bytes enter a local store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DigestAlgorithm {
    /// BLAKE3 with a 256-bit output.
    #[serde(rename = "blake3-256")]
    Blake3_256,
    /// SHA-256.
    #[serde(rename = "sha256")]
    Sha256,
}

/// One 256-bit digest as 64 lowercase hex characters.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct DigestHex(String);

impl DigestHex {
    /// Validate `text` as 64 lowercase hex characters.
    ///
    /// Uppercase refuses rather than normalizing, so one digest has one
    /// spelling in a manifest, a key and a ledger.
    pub fn new(text: impl Into<String>) -> Result<Self, ManifestError> {
        let text = text.into();
        if text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            Ok(Self(text))
        } else {
            Err(ManifestError::MalformedDigest { digest: text })
        }
    }

    /// The digest text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for DigestHex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Self::new(text).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for DigestHex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The address of the exact bytes a manifest transfers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentAddress {
    /// Which algorithm produced `hex` and every chunk digest.
    pub algorithm: DigestAlgorithm,
    /// The digest of the exact transferred bytes.
    pub hex: DigestHex,
}

/// An opaque reference to an external approval record.
///
/// The manifest admits no approval text to leak, because canonical bytes
/// go wherever the manifest goes and a caller could put a private name in
/// even a bounded, normalized string. Screening that text would only
/// catch names somebody already listed, so there's no text here to
/// screen. The honest constructor is [`ApprovalRef::for_record`], which
/// keeps only a domain-separated SHA-256 of the record; the wire and
/// [`ApprovalRef::parse`] accept exactly 64 lowercase hex characters,
/// and a refusal never echoes the input it refused.
///
/// A reference isn't an authorization. This module can't know that a
/// record exists or that it approves this content, so the control plane
/// or connector that later moves bytes has to resolve the reference to a
/// record it holds and check that record first. A hash also can't hide a
/// guessable record from someone who guesses it exactly, which is why
/// callers hash the full record the control plane holds rather than a
/// bare label.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ApprovalRef(DigestHex);

impl ApprovalRef {
    /// Reference the exact approval-record bytes the control plane holds,
    /// keeping only their domain-separated SHA-256.
    ///
    /// An empty record refuses, because it names no decision.
    pub fn for_record(record: &[u8]) -> Result<Self, ManifestError> {
        if record.is_empty() {
            return Err(ManifestError::MalformedApproval);
        }
        let mut bytes = Vec::with_capacity(APPROVAL_DOMAIN.len() + record.len());
        bytes.extend_from_slice(APPROVAL_DOMAIN);
        bytes.extend_from_slice(record);
        Ok(Self(DigestHex(crate::digest::sha256_of(&bytes))))
    }

    /// Parse a stored or wire reference as exactly 64 lowercase hex
    /// characters. Free text refuses, and the error carries no
    /// copy of it into a log.
    pub fn parse(text: impl Into<String>) -> Result<Self, ManifestError> {
        DigestHex::new(text)
            .map(Self)
            .map_err(|_| ManifestError::MalformedApproval)
    }

    /// The reference text: 64 lowercase hex characters, nothing else.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl<'de> Deserialize<'de> for ApprovalRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Self::parse(text).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for ApprovalRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a payload may cross, asserted by the sender and bound into the
/// manifest digest so a receiver cannot downgrade it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Classification {
    /// Internal content. Both machines and every route stay internal.
    InternalOnly,
    /// Content approved for an external service, referencing the decision.
    ExternalApproved {
        /// The opaque reference to the approval record. Never its text.
        approval_ref: ApprovalRef,
    },
    /// No data decision yet, as raw transcripts and worker logs need one.
    /// The selector refuses every route until a decision exists.
    Undecided,
}

impl Classification {
    /// Stable name for audit records.
    pub fn as_str(&self) -> &'static str {
        match self {
            Classification::InternalOnly => "internal-only",
            Classification::ExternalApproved { .. } => "external-approved",
            Classification::Undecided => "undecided",
        }
    }
}

/// Which FastCDC, from a closed list.
///
/// Sizes alone let a receiver judge a chunk list, but they don't let two
/// senders produce the same list, because the algorithm revision, the
/// normalization level and the seed would stay out of the manifest.
/// Dedup would then evaporate quietly whenever two machines disagreed,
/// which is the failure the public REAPI recommendation warns about. A
/// profile name therefore rides beside the sizes, and it isn't free
/// text: the reader refuses a profile it doesn't know rather than
/// carrying a private variant it can't judge. The sizes stay explicit
/// beside it, since a measurement may still choose them per payload
/// class and disagreement about them shouldn't hide inside a name.
///
/// This module chunks nothing, so the name doesn't come with test
/// vectors yet. The slice that implements chunking owes those vectors
/// before it produces a manifest, and it may not change what this name
/// means afterwards. A different revision, normalization level, seed or
/// gear table is a new variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum FastCdcProfile {
    /// FastCDC 2020, normalization level 2, seed 0.
    #[serde(rename = "fastcdc-2020-nc2-seed0")]
    Revision2020Nc2Seed0,
}

impl FastCdcProfile {
    /// Stable name for audit records, which is also its wire name.
    pub fn as_str(&self) -> &'static str {
        match self {
            FastCdcProfile::Revision2020Nc2Seed0 => "fastcdc-2020-nc2-seed0",
        }
    }
}

impl<'de> Deserialize<'de> for FastCdcProfile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // By hand, so an unknown profile doesn't echo a private variant
        // name into a log the way a derived unknown-variant error would.
        match String::deserialize(deserializer)?.as_str() {
            "fastcdc-2020-nc2-seed0" => Ok(FastCdcProfile::Revision2020Nc2Seed0),
            _ => Err(serde::de::Error::custom("unknown FastCDC profile")),
        }
    }
}

/// How the transferred bytes were split, with the parameters a receiver
/// needs to judge the chunk list and a sender needs to reproduce it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Chunker {
    /// One chunk holding the whole object, however large it is.
    Whole,
    /// Chunks of one size, with only the last allowed to run short.
    Fixed {
        /// The size of every chunk but the last.
        chunk_size: u64,
    },
    /// Content-defined chunks between bounds. Only the last chunk may
    /// fall below `min_size`, because the content simply ran out.
    FastCdc {
        /// Which FastCDC cut the boundaries, from the closed list.
        profile: FastCdcProfile,
        /// The smallest chunk but the last.
        min_size: u64,
        /// The average size the chunker aimed at.
        average_size: u64,
        /// The largest chunk.
        max_size: u64,
    },
}

// Serde can't deny unknown fields on an internally tagged enum, and it
// doesn't say so. These readers therefore name the exact fields of each
// kind themselves, because a bucket or a path smuggled beside a
// classification is exactly what the manifest shape exists to refuse.
// A field present as null counts as present, which is why the raw forms
// nest their options.

impl<'de> Deserialize<'de> for Classification {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            kind: String,
            #[serde(default, deserialize_with = "present")]
            approval_ref: Option<Option<ApprovalRef>>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match (raw.kind.as_str(), raw.approval_ref) {
            ("internal-only", None) => Ok(Classification::InternalOnly),
            ("undecided", None) => Ok(Classification::Undecided),
            ("external-approved", Some(Some(approval_ref))) => {
                Ok(Classification::ExternalApproved { approval_ref })
            }
            _ => Err(serde::de::Error::custom(format!(
                "classification kind {:?} doesn't carry exactly its own fields",
                raw.kind
            ))),
        }
    }
}

impl<'de> Deserialize<'de> for Chunker {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            kind: String,
            #[serde(default, deserialize_with = "present")]
            chunk_size: Option<Option<u64>>,
            #[serde(default, deserialize_with = "present")]
            profile: Option<Option<FastCdcProfile>>,
            #[serde(default, deserialize_with = "present")]
            min_size: Option<Option<u64>>,
            #[serde(default, deserialize_with = "present")]
            average_size: Option<Option<u64>>,
            #[serde(default, deserialize_with = "present")]
            max_size: Option<Option<u64>>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let fields = (
            raw.chunk_size,
            raw.profile,
            raw.min_size,
            raw.average_size,
            raw.max_size,
        );
        match (raw.kind.as_str(), fields) {
            ("whole", (None, None, None, None, None)) => Ok(Chunker::Whole),
            ("fixed", (Some(Some(chunk_size)), None, None, None, None)) => {
                Ok(Chunker::Fixed { chunk_size })
            }
            (
                "fast-cdc",
                (
                    None,
                    Some(Some(profile)),
                    Some(Some(min_size)),
                    Some(Some(average_size)),
                    Some(Some(max_size)),
                ),
            ) => Ok(Chunker::FastCdc {
                profile,
                min_size,
                average_size,
                max_size,
            }),
            _ => Err(serde::de::Error::custom(format!(
                "chunker kind {:?} doesn't carry exactly its own fields",
                raw.kind
            ))),
        }
    }
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

/// The encoding of the transferred bytes themselves.
///
/// The manifest addresses exact transferred bytes, so a zstd payload's
/// digest covers the compressed bytes. Decompressing after verification,
/// and judging the result, stays with the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Compression {
    /// The transferred bytes are the payload as it stood.
    None,
    /// The transferred bytes are a zstd frame.
    Zstd,
}

/// One ordered chunk. A digest may repeat when content repeats, but a
/// repeated digest must always name the same size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chunk {
    digest: DigestHex,
    size: u64,
}

impl Chunk {
    /// One chunk of `size` bytes. The manifest validates the whole list,
    /// including that no chunk is empty.
    pub fn new(digest: DigestHex, size: u64) -> Self {
        Self { digest, size }
    }

    /// The chunk digest, under the manifest's algorithm.
    pub fn digest(&self) -> &DigestHex {
        &self.digest
    }

    /// The chunk size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }
}

/// Everything a caller supplies to build a manifest. The total size is
/// derived from the chunks, so Rust construction cannot disagree with
/// itself; the wire form carries it and reading checks it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestSpec {
    /// The address of the exact transferred bytes.
    pub address: ContentAddress,
    /// A SHA-256 of the same bytes, only where an existing content
    /// vocabulary needs one beside a BLAKE3 address. It is never the
    /// route's object key, and a SHA-256 manifest may not carry one.
    pub sha256_interop: Option<DigestHex>,
    /// What the payload may cross.
    pub classification: Classification,
    /// How the bytes were split.
    pub chunker: Chunker,
    /// The encoding of the transferred bytes.
    pub compression: Compression,
    /// Ordered chunks. An empty payload has none.
    pub chunks: Vec<Chunk>,
    /// When the sender created the manifest, as Unix seconds.
    pub created_at_unix: i64,
    /// When the content stops being transferable, or `None` for content
    /// a durable record cites and no route may expire on a job's terms.
    pub expires_at_unix: Option<i64>,
}

/// Why a manifest is not a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// A wire manifest named a version this module does not read.
    UnsupportedVersion {
        /// The version the manifest named.
        version: String,
    },
    /// A digest was not 64 lowercase hex characters.
    MalformedDigest {
        /// The text that refused.
        digest: String,
    },
    /// A SHA-256 manifest also carried a SHA-256 interop digest.
    RedundantSha256Interop,
    /// An external approval record was empty, or its reference wasn't
    /// exactly 64 lowercase hex characters. It carries no copy of the
    /// refused input, because that input may be the private text itself.
    MalformedApproval,
    /// The creation time fell before the Unix epoch.
    NegativeCreatedAt,
    /// The expiry did not fall after the creation time.
    ExpiryNotAfterCreation,
    /// The chunk list passed [`MAX_MANIFEST_CHUNKS`].
    TooManyChunks {
        /// How many chunks the manifest named.
        count: usize,
    },
    /// A chunk held no bytes.
    EmptyChunk {
        /// The chunk's position in the ordered list.
        index: usize,
    },
    /// One digest named two sizes, which one chunk of content cannot do.
    ConflictingChunkSize {
        /// The digest that disagreed with itself.
        digest: DigestHex,
    },
    /// The chunk sizes summed past a `u64`.
    ChunkSumOverflow,
    /// The wire total size differed from the chunk sum.
    TotalSizeMismatch {
        /// The total the manifest declared.
        declared: u64,
        /// The total its chunks sum to.
        summed: u64,
    },
    /// A whole-object manifest did not hold exactly its one chunk.
    WholeChunkCount {
        /// How many chunks it held.
        count: usize,
    },
    /// A whole object's chunk digest differed from its address.
    WholeDigestDiffers,
    /// Chunker parameters could not describe any chunk list.
    MalformedChunker,
    /// A chunk broke the parameters of the chunker that named it.
    ChunkBreaksChunker {
        /// The chunk's position in the ordered list.
        index: usize,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::UnsupportedVersion { version } => {
                write!(f, "unsupported manifest version {version:?}")
            }
            ManifestError::MalformedDigest { digest } => {
                write!(f, "digest {digest:?} is not 64 lowercase hex characters")
            }
            ManifestError::RedundantSha256Interop => {
                write!(f, "a sha256 manifest may not carry a sha256 interop digest")
            }
            ManifestError::MalformedApproval => {
                write!(
                    f,
                    "external approval must be an opaque reference of 64 lowercase hex characters"
                )
            }
            ManifestError::NegativeCreatedAt => write!(f, "created_at_unix falls before the epoch"),
            ManifestError::ExpiryNotAfterCreation => {
                write!(f, "expires_at_unix does not fall after created_at_unix")
            }
            ManifestError::TooManyChunks { count } => {
                write!(f, "{count} chunks pass the {MAX_MANIFEST_CHUNKS} bound")
            }
            ManifestError::EmptyChunk { index } => write!(f, "chunk {index} holds no bytes"),
            ManifestError::ConflictingChunkSize { digest } => {
                write!(f, "chunk digest {digest} names two sizes")
            }
            ManifestError::ChunkSumOverflow => write!(f, "chunk sizes sum past a u64"),
            ManifestError::TotalSizeMismatch { declared, summed } => {
                write!(
                    f,
                    "declared total size {declared} differs from chunk sum {summed}"
                )
            }
            ManifestError::WholeChunkCount { count } => {
                write!(f, "a whole-object manifest holds {count} chunks, not one")
            }
            ManifestError::WholeDigestDiffers => {
                write!(f, "a whole object's chunk digest differs from its address")
            }
            ManifestError::MalformedChunker => {
                write!(f, "chunker parameters describe no chunk list")
            }
            ManifestError::ChunkBreaksChunker { index } => {
                write!(f, "chunk {index} breaks its chunker's parameters")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

/// A validated manifest for exact, immutable bytes.
///
/// Fields stay private and every construction path validates the whole
/// list, so holding one of these proves the chunker, the chunk sizes,
/// the total and the classification agree. It does not prove the sender
/// was honest or that the bytes hash as claimed. The control plane has
/// to authenticate [`ImmutableManifest::manifest_sha256`] before a
/// receiver trusts a manifest it did not create, and a connector has
/// to verify each chunk before committing it. Neither exists yet, which
/// is why this slice selects routes and moves nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImmutableManifest {
    version: String,
    address: ContentAddress,
    sha256_interop: Option<DigestHex>,
    classification: Classification,
    chunker: Chunker,
    compression: Compression,
    total_size: u64,
    chunks: Vec<Chunk>,
    created_at_unix: i64,
    expires_at_unix: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    version: String,
    address: ContentAddress,
    sha256_interop: Option<DigestHex>,
    classification: Classification,
    chunker: Chunker,
    compression: Compression,
    total_size: u64,
    chunks: Vec<Chunk>,
    created_at_unix: i64,
    expires_at_unix: Option<i64>,
}

impl<'de> Deserialize<'de> for ImmutableManifest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawManifest::deserialize(deserializer)?;
        Self::from_raw(raw).map_err(serde::de::Error::custom)
    }
}

impl ImmutableManifest {
    /// Validate `spec` into a manifest.
    pub fn new(spec: ManifestSpec) -> Result<Self, ManifestError> {
        let total_size = validate(&spec)?;
        Ok(Self {
            version: MANIFEST_VERSION.to_owned(),
            address: spec.address,
            sha256_interop: spec.sha256_interop,
            classification: spec.classification,
            chunker: spec.chunker,
            compression: spec.compression,
            total_size,
            chunks: spec.chunks,
            created_at_unix: spec.created_at_unix,
            expires_at_unix: spec.expires_at_unix,
        })
    }

    fn from_raw(raw: RawManifest) -> Result<Self, ManifestError> {
        if raw.version != MANIFEST_VERSION {
            return Err(ManifestError::UnsupportedVersion {
                version: raw.version,
            });
        }
        let declared = raw.total_size;
        let manifest = Self::new(ManifestSpec {
            address: raw.address,
            sha256_interop: raw.sha256_interop,
            classification: raw.classification,
            chunker: raw.chunker,
            compression: raw.compression,
            chunks: raw.chunks,
            created_at_unix: raw.created_at_unix,
            expires_at_unix: raw.expires_at_unix,
        })?;
        if declared != manifest.total_size {
            return Err(ManifestError::TotalSizeMismatch {
                declared,
                summed: manifest.total_size,
            });
        }
        Ok(manifest)
    }

    /// The address of the exact transferred bytes.
    pub fn address(&self) -> &ContentAddress {
        &self.address
    }

    /// The SHA-256 kept for an existing content vocabulary, if any.
    pub fn sha256_interop(&self) -> Option<&DigestHex> {
        self.sha256_interop.as_ref()
    }

    /// What the payload may cross.
    pub fn classification(&self) -> &Classification {
        &self.classification
    }

    /// How the bytes were split.
    pub fn chunker(&self) -> Chunker {
        self.chunker
    }

    /// The encoding of the transferred bytes.
    pub fn compression(&self) -> Compression {
        self.compression
    }

    /// The exact transferred size in bytes.
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    /// Ordered chunks, in content order.
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// When the sender created the manifest, as Unix seconds.
    pub fn created_at_unix(&self) -> i64 {
        self.created_at_unix
    }

    /// When the content stops being transferable, if it does.
    pub fn expires_at_unix(&self) -> Option<i64> {
        self.expires_at_unix
    }

    /// The manifest's canonical bytes: compact JSON in declaration
    /// order, with no map or float anywhere to make that ambiguous.
    /// The version pins this form; a later version may not reorder it
    /// under the same name.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("a validated manifest always encodes")
    }

    /// SHA-256 hex of [`ImmutableManifest::canonical_bytes`].
    ///
    /// A manifest is small, so this stays SHA-256 whatever addresses
    /// the payload. This digest is what an authenticated control plane
    /// should carry, because it binds the classification and the chunk
    /// list as firmly as the address.
    pub fn manifest_sha256(&self) -> String {
        crate::digest::sha256_of(&self.canonical_bytes())
    }
}

fn validate(spec: &ManifestSpec) -> Result<u64, ManifestError> {
    if spec.address.algorithm == DigestAlgorithm::Sha256 && spec.sha256_interop.is_some() {
        return Err(ManifestError::RedundantSha256Interop);
    }
    // The approval needs no check here. Holding an `ApprovalRef` already
    // proves no free text reached the spec, on either path.
    if spec.created_at_unix < 0 {
        return Err(ManifestError::NegativeCreatedAt);
    }
    if let Some(expires) = spec.expires_at_unix {
        if expires <= spec.created_at_unix {
            return Err(ManifestError::ExpiryNotAfterCreation);
        }
    }
    if spec.chunks.len() > MAX_MANIFEST_CHUNKS {
        return Err(ManifestError::TooManyChunks {
            count: spec.chunks.len(),
        });
    }
    let mut sizes: BTreeMap<&DigestHex, u64> = BTreeMap::new();
    let mut total: u64 = 0;
    for (index, chunk) in spec.chunks.iter().enumerate() {
        if chunk.size == 0 {
            return Err(ManifestError::EmptyChunk { index });
        }
        match sizes.insert(&chunk.digest, chunk.size) {
            Some(previous) if previous != chunk.size => {
                return Err(ManifestError::ConflictingChunkSize {
                    digest: chunk.digest.clone(),
                });
            }
            _ => {}
        }
        total = total
            .checked_add(chunk.size)
            .ok_or(ManifestError::ChunkSumOverflow)?;
    }
    match spec.chunker {
        Chunker::Whole => {
            // An empty payload is the one case with no chunk to hold.
            let expected = usize::from(total > 0);
            if spec.chunks.len() != expected {
                return Err(ManifestError::WholeChunkCount {
                    count: spec.chunks.len(),
                });
            }
            if let Some(chunk) = spec.chunks.first() {
                if chunk.digest != spec.address.hex {
                    return Err(ManifestError::WholeDigestDiffers);
                }
            }
        }
        Chunker::Fixed { chunk_size } => {
            if chunk_size == 0 {
                return Err(ManifestError::MalformedChunker);
            }
            for (index, chunk) in spec.chunks.iter().enumerate() {
                let last = index + 1 == spec.chunks.len();
                let ok = if last {
                    chunk.size <= chunk_size
                } else {
                    chunk.size == chunk_size
                };
                if !ok {
                    return Err(ManifestError::ChunkBreaksChunker { index });
                }
            }
        }
        Chunker::FastCdc {
            // The closed list already judged the profile; sizes judge the list.
            profile: _,
            min_size,
            average_size,
            max_size,
        } => {
            if min_size == 0 || min_size > average_size || average_size > max_size {
                return Err(ManifestError::MalformedChunker);
            }
            for (index, chunk) in spec.chunks.iter().enumerate() {
                let last = index + 1 == spec.chunks.len();
                let ok = chunk.size <= max_size && (last || chunk.size >= min_size);
                if !ok {
                    return Err(ManifestError::ChunkBreaksChunker { index });
                }
            }
        }
    }
    Ok(total)
}

/// Which side of the trust boundary a machine sits on.
///
/// A trusted external machine is one whose device identity is enrolled
/// and pinned; it still isn't internal. There is no untrusted variant,
/// because no route here serves a machine nobody can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    /// A machine inside the internal boundary.
    Internal,
    /// An enrolled machine outside that boundary.
    TrustedExternal,
}

/// The bulk routes, in the order the selector judges them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferRoute {
    /// A managed internal object store, reached through a downstream
    /// connector that owns the bucket and the credentials. Its name and
    /// configuration stay in private deployment configuration, so this
    /// binary gains no internal dependency.
    InternalObjectStore,
    /// A direct content-addressed pull between two trusted machines.
    DirectLan,
    /// Private Cloudflare R2 staging, for approved content only.
    ExternalR2,
}

impl TransferRoute {
    /// Stable name for audit records.
    pub fn as_str(&self) -> &'static str {
        match self {
            TransferRoute::InternalObjectStore => "internal-object-store",
            TransferRoute::DirectLan => "direct-lan",
            TransferRoute::ExternalR2 => "external-r2",
        }
    }

    /// Every route in selection order.
    pub const ORDER: [TransferRoute; 3] = [
        TransferRoute::InternalObjectStore,
        TransferRoute::DirectLan,
        TransferRoute::ExternalR2,
    ];
}

/// How a route carries the manifest's bytes. One logical design still
/// packages differently per route, and the selection says which.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packaging {
    /// One whole bundle under its digest. A managed store with a modest
    /// request quota should not spend it on thousands of small objects.
    WholeObject,
    /// Only the chunks the receiver lacks, pulled directly.
    MissingChunks,
    /// One bundle of the chunks the receiver lacks, encrypted for the
    /// receiver before upload, for a receiver whose inventory is known.
    EncryptedMissingChunkBundle,
    /// One full bundle, encrypted for the receiver before upload, for a
    /// receiver whose inventory nobody knows yet.
    EncryptedFullBundle,
}

impl Packaging {
    /// Stable name for audit records.
    pub fn as_str(&self) -> &'static str {
        match self {
            Packaging::WholeObject => "whole-object",
            Packaging::MissingChunks => "missing-chunks",
            Packaging::EncryptedMissingChunkBundle => "encrypted-missing-chunk-bundle",
            Packaging::EncryptedFullBundle => "encrypted-full-bundle",
        }
    }
}

/// Whether this transfer may use the external route at all.
///
/// Classification says a payload may go external; this says the caller
/// meant this attempt to. Keeping both is what stops a broken bucket or
/// a sleeping laptop from quietly turning into an external upload, even
/// for content somebody approved in the abstract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalConsent {
    /// Nobody consented to an external route for this transfer. This is
    /// the honest starting point for a caller that hasn't decided.
    NotGiven,
    /// The caller consented to the external route for this transfer,
    /// knowing the classification already approved the content.
    GivenForThisTransfer,
}

/// Facts about a configured internal object store. Supplying these at
/// all asserts an owned bucket and a downstream connector exist; a
/// sandbox or a bucket nobody owns is `None`, not a fact struct full of
/// optimistic booleans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InternalObjectStoreFacts {
    /// Bucket-wide read fits this payload. A bucket authorization list
    /// can't follow a per-job lease, so anyone who can read the bucket
    /// can read a bundle whose digest they learn. Where that isn't
    /// acceptable, the bundle stays on a direct route.
    pub shared_read_acceptable: bool,
    /// The sender's identity may write the bucket.
    pub sender_authorized: bool,
    /// The receiver's identity may read the bucket, awake or not.
    pub receiver_authorized: bool,
    /// The largest object the connector will carry, from its limits.
    pub max_object_bytes: u64,
    /// The shortest per-object time to live the store accepts. Content
    /// expiring sooner can't ride it, because the store would keep the
    /// bytes longer than the manifest allows.
    pub minimum_object_ttl_seconds: u64,
    /// The sender reached the store when it last probed it.
    pub sender_can_reach_store: bool,
}

/// Facts about a known direct path, where the receiver pulls.
///
/// Only the receiver knows its inventory, so it's the machine that
/// dials, and the sender listens for one grant and then exits. The first
/// cut of these facts pointed the dial the wrong way and pinned one key,
/// which a review caught before a caller existed. Both pins matter, for
/// different reasons, and the route carries an object bound like the
/// other two rather than accepting a manifest of any size.
///
/// Discovery only proposes addresses. Pinned device keys decide
/// identity in the handshake, and a grant scopes each connection to one
/// manifest and deadline, because serving any chunk by hash would turn
/// leaked hashes into capabilities. These booleans stay caller claims:
/// the connector has to recheck them from enrollment and the grant
/// record at both ends, so a lying caller can't widen a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectLanFacts {
    /// The receiver holds the sender's enrolled device key, and will
    /// accept exactly that key. An impostor therefore never learns the
    /// receiver's inventory or wastes its disk.
    pub sender_identity_pinned: bool,
    /// The sender holds the receiver's enrolled device key, and will
    /// accept exactly that key. Nobody else can spend the grant.
    pub receiver_identity_pinned: bool,
    /// The sender can record a grant that scopes this receiver to this
    /// manifest and its deadline, stateful at the sender rather than a
    /// bearer token a leak could spend.
    pub scoped_grant_available: bool,
    /// The largest manifest total the connector will carry, from its
    /// negotiated limits. The receiver's quotas belong to the connector;
    /// this is the bound the selector can judge before anyone dials.
    pub max_object_bytes: u64,
    /// The receiver is awake and can dial the sender, from a recent
    /// authenticated dial or a fresh address hint. The sender is the
    /// machine that must be reachable, since it listens.
    pub receiver_can_dial_sender: bool,
}

/// Facts about configured private external staging. Supplying these at
/// all asserts a private bucket, with no public subdomain or custom
/// domain, and a connector or broker that owns the parent credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalR2Facts {
    /// The sender can encrypt for this receiver before any upload.
    /// Encryption at rest wouldn't do, since the service still sees
    /// plaintext during the request.
    pub encryption_for_receiver_ready: bool,
    /// Credentials can be scoped to one bucket, one random transfer
    /// prefix and named read actions, for a short life.
    pub scoped_temporary_credentials_available: bool,
    /// The largest manifest total the connector will stage. The caller
    /// derives it from its limits with encryption and bundling overhead
    /// already accounted for, since the staged bundle runs larger.
    pub max_object_bytes: u64,
    /// The receiver's chunk inventory is known well enough to stage
    /// only what it lacks. This chooses packaging and gates nothing.
    pub receiver_inventory_known: bool,
    /// The sender reached the store when it last probed it.
    pub sender_can_reach_store: bool,
}

/// Everything the selector judges, supplied by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteContext {
    /// The caller's clock, as Unix seconds. The selector reads no clock.
    pub now_unix: i64,
    /// Where the sending machine sits.
    pub sender: Boundary,
    /// Where the receiving machine sits.
    pub receiver: Boundary,
    /// Whether this attempt may use the external route.
    pub external_consent: ExternalConsent,
    /// The internal store, where one is owned and configured.
    pub internal_object_store: Option<InternalObjectStoreFacts>,
    /// A known direct path, where one exists.
    pub direct_lan: Option<DirectLanFacts>,
    /// Private external staging, where it's configured.
    pub external_r2: Option<ExternalR2Facts>,
}

/// Why one route didn't carry the content. The selector reports the
/// first reason in a fixed order, policy before configuration before
/// trust preconditions before availability, so a record names the
/// deepest problem rather than the most recent probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteRefusalReason {
    /// The classification forbids an external route for this payload.
    ClassificationForbidsExternal,
    /// The caller didn't consent to an external route this time.
    ExternalConsentNotGiven,
    /// The internal store needs both machines inside the boundary.
    InternalStoreRequiresBothInternal,
    /// Nobody configured this route, or nobody owns what it needs.
    NotConfigured,
    /// Bucket-wide read doesn't fit this payload.
    SharedReadNotAcceptable,
    /// The sender's identity may not use the store.
    SenderNotAuthorized,
    /// The receiver's identity may not use the store.
    ReceiverNotAuthorized,
    /// The receiver doesn't hold the sender's enrolled device key.
    SenderIdentityNotPinned,
    /// The sender doesn't hold the receiver's enrolled device key.
    ReceiverIdentityNotPinned,
    /// No grant can scope a connection to this manifest.
    ScopedGrantUnavailable,
    /// The sender can't encrypt for this receiver before upload.
    EncryptionNotReady,
    /// Credentials can't be scoped to one transfer prefix.
    ScopedCredentialsUnavailable,
    /// The content passes the connector's object bound.
    ObjectTooLarge {
        /// The bound it passed, in bytes.
        max_object_bytes: u64,
    },
    /// The content expires sooner than the store's shortest life.
    ExpiryBelowStoreMinimum {
        /// The shortest life the store accepts, in seconds.
        minimum_object_ttl_seconds: u64,
    },
    /// The route didn't answer when the caller probed it.
    Unreachable,
}

impl RouteRefusalReason {
    /// Stable name for audit records. These names are this module's own;
    /// the frozen `ci-hub-store-wire/v1` classes describe a connector's
    /// answers, not a selector's policy.
    pub fn as_str(&self) -> &'static str {
        match self {
            RouteRefusalReason::ClassificationForbidsExternal => "classification-forbids-external",
            RouteRefusalReason::ExternalConsentNotGiven => "external-consent-not-given",
            RouteRefusalReason::InternalStoreRequiresBothInternal => {
                "internal-store-requires-both-internal"
            }
            RouteRefusalReason::NotConfigured => "not-configured",
            RouteRefusalReason::SharedReadNotAcceptable => "shared-read-not-acceptable",
            RouteRefusalReason::SenderNotAuthorized => "sender-not-authorized",
            RouteRefusalReason::ReceiverNotAuthorized => "receiver-not-authorized",
            RouteRefusalReason::SenderIdentityNotPinned => "sender-identity-not-pinned",
            RouteRefusalReason::ReceiverIdentityNotPinned => "receiver-identity-not-pinned",
            RouteRefusalReason::ScopedGrantUnavailable => "scoped-grant-unavailable",
            RouteRefusalReason::EncryptionNotReady => "encryption-not-ready",
            RouteRefusalReason::ScopedCredentialsUnavailable => "scoped-credentials-unavailable",
            RouteRefusalReason::ObjectTooLarge { .. } => "object-too-large",
            RouteRefusalReason::ExpiryBelowStoreMinimum { .. } => "expiry-below-store-minimum",
            RouteRefusalReason::Unreachable => "unreachable",
        }
    }
}

/// One route's refusal, kept beside the winner or in the whole report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteRefusal {
    /// The route that didn't carry the content.
    pub route: TransferRoute,
    /// The first reason it didn't, in the selector's fixed order.
    pub reason: RouteRefusalReason,
}

impl fmt::Display for RouteRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.route.as_str(), self.reason.as_str())
    }
}

/// A chosen route and what the caller owes its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteSelection {
    /// The route that may carry the content.
    pub route: TransferRoute,
    /// How that route packages the bytes.
    pub packaging: Packaging,
    /// Every route judged before the winner, with its refusal. Persist
    /// these beside the attempt, because a fallback nobody recorded is
    /// how broken discovery and a broken bucket stay hidden.
    pub skipped: Vec<RouteRefusal>,
    /// Seconds until the manifest expires, where it does. A connector
    /// sets its per-object life from this, never from a job default.
    pub remaining_ttl_seconds: Option<u64>,
}

/// Why no route may carry the content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionRefusal {
    /// The payload has no data decision yet, so no route is judged.
    ClassificationUndecided,
    /// Internal-only content named a machine outside the boundary. No
    /// route can fix the receiver, and a direct path isn't a loophole.
    InternalPayloadOutsideBoundary {
        /// Where the sending machine sits.
        sender: Boundary,
        /// Where the receiving machine sits.
        receiver: Boundary,
    },
    /// The manifest expired at or before the caller's clock.
    ManifestExpired {
        /// When it expired, as Unix seconds.
        expires_at_unix: i64,
        /// The caller's clock, as Unix seconds.
        now_unix: i64,
    },
    /// Every route refused, one refusal per route in selection order.
    NoEligibleRoute {
        /// Exactly three refusals, in [`TransferRoute::ORDER`].
        refusals: Vec<RouteRefusal>,
    },
}

impl fmt::Display for SelectionRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SelectionRefusal::ClassificationUndecided => {
                write!(
                    f,
                    "classification-undecided: the payload has no data decision"
                )
            }
            SelectionRefusal::InternalPayloadOutsideBoundary { sender, receiver } => write!(
                f,
                "internal-payload-outside-boundary: sender {sender:?}, receiver {receiver:?}"
            ),
            SelectionRefusal::ManifestExpired {
                expires_at_unix,
                now_unix,
            } => write!(
                f,
                "manifest-expired: expired at {expires_at_unix}, now {now_unix}"
            ),
            SelectionRefusal::NoEligibleRoute { refusals } => {
                let named: Vec<String> = refusals.iter().map(ToString::to_string).collect();
                write!(f, "no-eligible-route: {}", named.join("; "))
            }
        }
    }
}

impl std::error::Error for SelectionRefusal {}

/// Choose the route that may carry `manifest`, or refuse by name.
///
/// The order is the managed internal store, then a direct pull, then
/// private external staging. The internal store goes first because it
/// stops the coordinator being the shared bandwidth bottleneck and it
/// works while the receiver sleeps. The direct path follows because it
/// keeps bytes on the local network and moves only missing chunks.
/// External staging comes last, for approved content whose receiver may
/// be offline, and it is never an automatic fallback for internal
/// content.
///
/// Classification is judged first, then the boundary, then expiry, and
/// only then any route's availability. The caller still owns the donor
/// command route as its fallback where one exists, since a new bucket
/// must not become a queue dependency; a refusal here means these three
/// routes can't carry the content, never that the job failed.
pub fn select_route(
    manifest: &ImmutableManifest,
    context: &RouteContext,
) -> Result<RouteSelection, SelectionRefusal> {
    if manifest.classification == Classification::Undecided {
        return Err(SelectionRefusal::ClassificationUndecided);
    }
    if manifest.classification == Classification::InternalOnly
        && (context.sender != Boundary::Internal || context.receiver != Boundary::Internal)
    {
        return Err(SelectionRefusal::InternalPayloadOutsideBoundary {
            sender: context.sender,
            receiver: context.receiver,
        });
    }
    let remaining_ttl_seconds = match manifest.expires_at_unix {
        Some(expires) if context.now_unix >= expires => {
            return Err(SelectionRefusal::ManifestExpired {
                expires_at_unix: expires,
                now_unix: context.now_unix,
            });
        }
        // The check above proves the difference is positive. Widening
        // first keeps an absurd clock from overflowing the subtraction.
        Some(expires) => Some((i128::from(expires) - i128::from(context.now_unix)) as u64),
        None => None,
    };

    let mut skipped = Vec::new();
    for route in TransferRoute::ORDER {
        match judge(route, manifest, context, remaining_ttl_seconds) {
            Ok(packaging) => {
                return Ok(RouteSelection {
                    route,
                    packaging,
                    skipped,
                    remaining_ttl_seconds,
                });
            }
            Err(reason) => skipped.push(RouteRefusal { route, reason }),
        }
    }
    Err(SelectionRefusal::NoEligibleRoute { refusals: skipped })
}

fn judge(
    route: TransferRoute,
    manifest: &ImmutableManifest,
    context: &RouteContext,
    remaining_ttl_seconds: Option<u64>,
) -> Result<Packaging, RouteRefusalReason> {
    use RouteRefusalReason as Reason;
    match route {
        TransferRoute::InternalObjectStore => {
            if context.sender != Boundary::Internal || context.receiver != Boundary::Internal {
                return Err(Reason::InternalStoreRequiresBothInternal);
            }
            let Some(facts) = context.internal_object_store else {
                return Err(Reason::NotConfigured);
            };
            if !facts.shared_read_acceptable {
                return Err(Reason::SharedReadNotAcceptable);
            }
            if !facts.sender_authorized {
                return Err(Reason::SenderNotAuthorized);
            }
            if !facts.receiver_authorized {
                return Err(Reason::ReceiverNotAuthorized);
            }
            if manifest.total_size > facts.max_object_bytes {
                return Err(Reason::ObjectTooLarge {
                    max_object_bytes: facts.max_object_bytes,
                });
            }
            if let Some(remaining) = remaining_ttl_seconds {
                if remaining < facts.minimum_object_ttl_seconds {
                    return Err(Reason::ExpiryBelowStoreMinimum {
                        minimum_object_ttl_seconds: facts.minimum_object_ttl_seconds,
                    });
                }
            }
            if !facts.sender_can_reach_store {
                return Err(Reason::Unreachable);
            }
            Ok(Packaging::WholeObject)
        }
        TransferRoute::DirectLan => {
            let Some(facts) = context.direct_lan else {
                return Err(Reason::NotConfigured);
            };
            // Both pins before the grant, and the bound before the dial,
            // in the same order the other routes judge trust before size
            // before availability.
            if !facts.sender_identity_pinned {
                return Err(Reason::SenderIdentityNotPinned);
            }
            if !facts.receiver_identity_pinned {
                return Err(Reason::ReceiverIdentityNotPinned);
            }
            if !facts.scoped_grant_available {
                return Err(Reason::ScopedGrantUnavailable);
            }
            if manifest.total_size > facts.max_object_bytes {
                return Err(Reason::ObjectTooLarge {
                    max_object_bytes: facts.max_object_bytes,
                });
            }
            if !facts.receiver_can_dial_sender {
                return Err(Reason::Unreachable);
            }
            Ok(Packaging::MissingChunks)
        }
        TransferRoute::ExternalR2 => {
            // Classification before configuration, on purpose: the record
            // should say the payload may not go external, not that nobody
            // happened to configure a bucket for it.
            if !matches!(
                manifest.classification,
                Classification::ExternalApproved { .. }
            ) {
                return Err(Reason::ClassificationForbidsExternal);
            }
            if context.external_consent != ExternalConsent::GivenForThisTransfer {
                return Err(Reason::ExternalConsentNotGiven);
            }
            let Some(facts) = context.external_r2 else {
                return Err(Reason::NotConfigured);
            };
            if !facts.encryption_for_receiver_ready {
                return Err(Reason::EncryptionNotReady);
            }
            if !facts.scoped_temporary_credentials_available {
                return Err(Reason::ScopedCredentialsUnavailable);
            }
            if manifest.total_size > facts.max_object_bytes {
                return Err(Reason::ObjectTooLarge {
                    max_object_bytes: facts.max_object_bytes,
                });
            }
            if !facts.sender_can_reach_store {
                return Err(Reason::Unreachable);
            }
            Ok(if facts.receiver_inventory_known {
                Packaging::EncryptedMissingChunkBundle
            } else {
                Packaging::EncryptedFullBundle
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(n: u64) -> DigestHex {
        DigestHex::new(format!("{n:064x}")).unwrap()
    }

    fn spec(classification: Classification) -> ManifestSpec {
        ManifestSpec {
            address: ContentAddress {
                algorithm: DigestAlgorithm::Blake3_256,
                hex: digest(9),
            },
            sha256_interop: None,
            classification,
            chunker: Chunker::Fixed { chunk_size: 100 },
            compression: Compression::Zstd,
            chunks: vec![Chunk::new(digest(1), 100), Chunk::new(digest(2), 40)],
            created_at_unix: 1_000,
            expires_at_unix: Some(1_000 + 86_400),
        }
    }

    fn internal_manifest() -> ImmutableManifest {
        ImmutableManifest::new(spec(Classification::InternalOnly)).unwrap()
    }

    // The record stays with the control plane. Only its reference may
    // reach a manifest, so the tests can hunt for this marker.
    const APPROVAL_RECORD: &[u8] = b"private-example-name approval record 123";
    const APPROVAL_REF: &str = "84556a75ff2b41bdd83677b9d7d551b99262e2bde631046fa5f46f34874ff346";

    fn approved_manifest() -> ImmutableManifest {
        ImmutableManifest::new(spec(Classification::ExternalApproved {
            approval_ref: ApprovalRef::for_record(APPROVAL_RECORD).unwrap(),
        }))
        .unwrap()
    }

    fn context() -> RouteContext {
        RouteContext {
            now_unix: 2_000,
            sender: Boundary::Internal,
            receiver: Boundary::Internal,
            external_consent: ExternalConsent::NotGiven,
            internal_object_store: Some(InternalObjectStoreFacts {
                shared_read_acceptable: true,
                sender_authorized: true,
                receiver_authorized: true,
                max_object_bytes: 1 << 30,
                minimum_object_ttl_seconds: 300,
                sender_can_reach_store: true,
            }),
            direct_lan: Some(DirectLanFacts {
                sender_identity_pinned: true,
                receiver_identity_pinned: true,
                scoped_grant_available: true,
                max_object_bytes: 1 << 30,
                receiver_can_dial_sender: true,
            }),
            external_r2: Some(ExternalR2Facts {
                encryption_for_receiver_ready: true,
                scoped_temporary_credentials_available: true,
                max_object_bytes: 1 << 30,
                receiver_inventory_known: true,
                sender_can_reach_store: true,
            }),
        }
    }

    fn refusals(result: Result<RouteSelection, SelectionRefusal>) -> Vec<RouteRefusal> {
        match result.unwrap_err() {
            SelectionRefusal::NoEligibleRoute { refusals } => refusals,
            other => panic!("expected no eligible route, got {other:?}"),
        }
    }

    #[test]
    fn manifest_round_trips_and_its_digest_binds_the_classification() {
        let manifest = approved_manifest();
        assert_eq!(manifest.total_size(), 140);
        assert_eq!(manifest.chunks().len(), 2);
        let wire = serde_json::to_string(&manifest).unwrap();
        let read: ImmutableManifest = serde_json::from_str(&wire).unwrap();
        assert_eq!(read, manifest);
        assert_eq!(read.manifest_sha256(), manifest.manifest_sha256());
        // The exact field set is the point: no filename, path, bucket or
        // object key can ride a manifest that doesn't have one.
        let value: serde_json::Value = serde_json::from_str(&wire).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "address",
                "chunker",
                "chunks",
                "classification",
                "compression",
                "created_at_unix",
                "expires_at_unix",
                "sha256_interop",
                "total_size",
                "version"
            ]
        );
        assert_eq!(value["version"], MANIFEST_VERSION);
        assert_eq!(value["address"]["algorithm"], "blake3-256");
        // Downgrading the classification changes the digest a control
        // plane authenticates, even though every chunk stands.
        assert_ne!(
            internal_manifest().manifest_sha256(),
            manifest.manifest_sha256()
        );
    }

    #[test]
    fn every_kind_round_trips_under_its_wire_name() {
        let mut whole = spec(Classification::Undecided);
        whole.chunker = Chunker::Whole;
        whole.chunks = vec![Chunk::new(digest(9), 10)];
        whole.compression = Compression::None;
        let mut cdc = spec(Classification::InternalOnly);
        cdc.chunker = Chunker::FastCdc {
            profile: FastCdcProfile::Revision2020Nc2Seed0,
            min_size: 50,
            average_size: 100,
            max_size: 200,
        };
        cdc.chunks = vec![Chunk::new(digest(1), 80), Chunk::new(digest(2), 10)];
        for manifest in [
            ImmutableManifest::new(whole).unwrap(),
            ImmutableManifest::new(cdc).unwrap(),
            approved_manifest(),
        ] {
            let wire = serde_json::to_string(&manifest).unwrap();
            assert_eq!(
                serde_json::from_str::<ImmutableManifest>(&wire).unwrap(),
                manifest,
                "{wire}"
            );
        }
    }

    #[test]
    fn fastcdc_names_a_closed_profile() {
        let mut cdc = spec(Classification::InternalOnly);
        cdc.chunker = Chunker::FastCdc {
            profile: FastCdcProfile::Revision2020Nc2Seed0,
            min_size: 50,
            average_size: 100,
            max_size: 200,
        };
        cdc.chunks = vec![Chunk::new(digest(1), 80), Chunk::new(digest(2), 10)];
        let manifest = ImmutableManifest::new(cdc).unwrap();
        let wire = serde_json::to_value(&manifest).unwrap();
        assert_eq!(
            wire["chunker"]["profile"], "fastcdc-2020-nc2-seed0",
            "sizes alone don't let two senders reproduce a chunk list"
        );
        assert_eq!(
            FastCdcProfile::Revision2020Nc2Seed0.as_str(),
            "fastcdc-2020-nc2-seed0"
        );
        let mut keys: Vec<&str> = wire["chunker"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["average_size", "kind", "max_size", "min_size", "profile"]
        );
        assert_eq!(
            serde_json::from_value::<ImmutableManifest>(wire.clone()).unwrap(),
            manifest
        );

        // The list is closed, so another seed, another normalization
        // level, a private name and a missing profile all refuse
        // instead of drifting into a variant nobody can reproduce.
        for profile in [
            serde_json::json!("fastcdc-2020-nc2-seed1"),
            serde_json::json!("fastcdc-2020-nc1-seed0"),
            serde_json::json!("fastcdc-2016-nc2-seed0"),
            serde_json::json!("our-own-chunker"),
            serde_json::json!(""),
            serde_json::Value::Null,
            serde_json::json!(2),
        ] {
            let mut bad = wire.clone();
            bad["chunker"]["profile"] = profile;
            let err = serde_json::from_value::<ImmutableManifest>(bad).unwrap_err();
            assert!(
                !err.to_string().contains("our-own-chunker"),
                "an unlisted profile refuses without echoing it: {err}"
            );
        }
        let mut missing = wire;
        missing["chunker"]
            .as_object_mut()
            .unwrap()
            .remove("profile");
        assert!(
            serde_json::from_value::<ImmutableManifest>(missing).is_err(),
            "the sizes-only shape doesn't read"
        );

        // A profile belongs to FastCDC alone, null included.
        for value in [
            serde_json::json!("fastcdc-2020-nc2-seed0"),
            serde_json::Value::Null,
        ] {
            let mut crossed = serde_json::to_value(internal_manifest()).unwrap();
            crossed["chunker"]["profile"] = value;
            assert!(serde_json::from_value::<ImmutableManifest>(crossed).is_err());
        }
    }

    #[test]
    fn digests_and_interop_stay_honest() {
        assert!(DigestHex::new("A".repeat(64)).is_err(), "uppercase refuses");
        assert!(DigestHex::new("a".repeat(63)).is_err());
        assert!(DigestHex::new("g".repeat(64)).is_err());
        let mut blake3 = spec(Classification::InternalOnly);
        blake3.sha256_interop = Some(digest(7));
        assert_eq!(
            ImmutableManifest::new(blake3).unwrap().sha256_interop(),
            Some(&digest(7))
        );
        let mut sha256 = spec(Classification::InternalOnly);
        sha256.address.algorithm = DigestAlgorithm::Sha256;
        sha256.sha256_interop = Some(digest(7));
        assert_eq!(
            ImmutableManifest::new(sha256).unwrap_err(),
            ManifestError::RedundantSha256Interop
        );
    }

    #[test]
    fn an_approval_reference_is_a_domain_separated_digest() {
        let reference = ApprovalRef::for_record(APPROVAL_RECORD).unwrap();
        // Known vector, computed outside this crate: SHA-256 of
        // "store-transfer-approval/v1\0" followed by the record.
        assert_eq!(reference.as_str(), APPROVAL_REF);
        assert_ne!(
            reference.as_str(),
            crate::digest::sha256_of(APPROVAL_RECORD),
            "a reference must not double as a content digest of the record"
        );
        assert_eq!(ApprovalRef::for_record(APPROVAL_RECORD).unwrap(), reference);
        assert_ne!(
            ApprovalRef::for_record(b"another approval record").unwrap(),
            reference
        );
        assert_eq!(ApprovalRef::parse(reference.as_str()).unwrap(), reference);
        assert_eq!(
            ApprovalRef::for_record(&[]).unwrap_err(),
            ManifestError::MalformedApproval,
            "an empty record names no decision"
        );
    }

    #[test]
    fn free_text_approval_never_enters_a_manifest() {
        // A known-name screen would miss every name nobody listed yet, so
        // the grammar itself admits no text: names, issue references,
        // paths and URLs refuse beside the near-miss digests.
        let hex = "a".repeat(64);
        for text in [
            String::new(),
            "  ".to_owned(),
            "private-example-name approval record 123".to_owned(),
            "agent-utils-3119".to_owned(),
            "/private/approvals/123".to_owned(),
            "https://example.invalid/approvals/123".to_owned(),
            "line\nbreak".to_owned(),
            "x".repeat(257),
            "A".repeat(64),
            "a".repeat(63),
            "a".repeat(65),
            "g".repeat(64),
            format!("sha256:{hex}"),
            format!(" {hex}"),
            format!("{hex}\n"),
        ] {
            let err = ApprovalRef::parse(text.as_str()).unwrap_err();
            assert_eq!(err, ManifestError::MalformedApproval, "approval {text:?}");
            if !text.trim().is_empty() {
                assert!(
                    !err.to_string().contains(text.trim())
                        && !format!("{err:?}").contains(text.trim()),
                    "a refusal must not copy private text into a log"
                );
            }
        }

        let manifest = approved_manifest();
        let canonical = String::from_utf8(manifest.canonical_bytes()).unwrap();
        assert!(
            !canonical.contains("private-example-name"),
            "canonical bytes go wherever the manifest goes: {canonical}"
        );
        let wire = serde_json::to_value(&manifest).unwrap();
        let mut keys: Vec<&str> = wire["classification"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["approval_ref", "kind"]);
        assert_eq!(wire["classification"]["approval_ref"], APPROVAL_REF);

        // The wire path refuses the same text, under either field name,
        // and serde's error doesn't echo it either.
        let mut text = wire.clone();
        text["classification"]["approval_ref"] =
            serde_json::json!("private-example-name approval record 123");
        let err = serde_json::from_value::<ImmutableManifest>(text).unwrap_err();
        assert!(!err.to_string().contains("private-example-name"), "{err}");
        let mut beside = wire.clone();
        beside["classification"]["approval"] =
            serde_json::json!("private-example-name approval record 123");
        assert!(serde_json::from_value::<ImmutableManifest>(beside).is_err());
        let mut old_shape = wire.clone();
        let classification = old_shape["classification"].as_object_mut().unwrap();
        classification.remove("approval_ref");
        classification.insert(
            "approval".to_owned(),
            serde_json::json!("agent-utils-3119 example approval"),
        );
        assert!(
            serde_json::from_value::<ImmutableManifest>(old_shape).is_err(),
            "the free-text shape doesn't read"
        );
        let mut missing = wire.clone();
        missing["classification"]
            .as_object_mut()
            .unwrap()
            .remove("approval_ref");
        assert!(serde_json::from_value::<ImmutableManifest>(missing).is_err());
        for value in [serde_json::Value::Null, serde_json::json!(123)] {
            let mut bad = wire.clone();
            bad["classification"]["approval_ref"] = value;
            assert!(serde_json::from_value::<ImmutableManifest>(bad).is_err());
        }

        // Swapping the approval still changes what a control plane
        // authenticates, even though neither record's text is present.
        let other = ImmutableManifest::new(spec(Classification::ExternalApproved {
            approval_ref: ApprovalRef::for_record(b"another approval record").unwrap(),
        }))
        .unwrap();
        assert_ne!(other.manifest_sha256(), manifest.manifest_sha256());
    }

    #[test]
    fn stamps_must_describe_a_life() {
        let mut bad = spec(Classification::InternalOnly);
        bad.created_at_unix = -1;
        assert_eq!(
            ImmutableManifest::new(bad).unwrap_err(),
            ManifestError::NegativeCreatedAt
        );
        for expires in [999, 1_000] {
            let mut bad = spec(Classification::InternalOnly);
            bad.expires_at_unix = Some(expires);
            assert_eq!(
                ImmutableManifest::new(bad).unwrap_err(),
                ManifestError::ExpiryNotAfterCreation
            );
        }
        let mut durable = spec(Classification::InternalOnly);
        durable.expires_at_unix = None;
        assert!(ImmutableManifest::new(durable).is_ok());
    }

    #[test]
    fn chunk_lists_must_agree_with_themselves() {
        let mut repeated = spec(Classification::InternalOnly);
        repeated.chunks = vec![Chunk::new(digest(1), 100), Chunk::new(digest(1), 100)];
        assert_eq!(ImmutableManifest::new(repeated).unwrap().total_size(), 200);

        let mut conflicting = spec(Classification::InternalOnly);
        conflicting.chunks = vec![Chunk::new(digest(1), 100), Chunk::new(digest(1), 40)];
        assert_eq!(
            ImmutableManifest::new(conflicting).unwrap_err(),
            ManifestError::ConflictingChunkSize { digest: digest(1) }
        );

        let mut empty = spec(Classification::InternalOnly);
        empty.chunks = vec![Chunk::new(digest(1), 100), Chunk::new(digest(2), 0)];
        assert_eq!(
            ImmutableManifest::new(empty).unwrap_err(),
            ManifestError::EmptyChunk { index: 1 }
        );

        let mut overflow = spec(Classification::InternalOnly);
        overflow.chunker = Chunker::Fixed {
            chunk_size: u64::MAX,
        };
        overflow.chunks = vec![Chunk::new(digest(1), u64::MAX), Chunk::new(digest(2), 1)];
        assert_eq!(
            ImmutableManifest::new(overflow).unwrap_err(),
            ManifestError::ChunkSumOverflow
        );
    }

    #[test]
    fn each_chunker_judges_its_own_list() {
        let mut whole = spec(Classification::InternalOnly);
        whole.chunker = Chunker::Whole;
        whole.chunks = vec![Chunk::new(digest(9), 256 << 20)];
        assert!(
            ImmutableManifest::new(whole).is_ok(),
            "a whole bundle stays whole"
        );
        let mut wrong = spec(Classification::InternalOnly);
        wrong.chunker = Chunker::Whole;
        wrong.chunks = vec![Chunk::new(digest(1), 10)];
        assert_eq!(
            ImmutableManifest::new(wrong).unwrap_err(),
            ManifestError::WholeDigestDiffers
        );
        let mut split = spec(Classification::InternalOnly);
        split.chunker = Chunker::Whole;
        assert_eq!(
            ImmutableManifest::new(split).unwrap_err(),
            ManifestError::WholeChunkCount { count: 2 }
        );
        let mut empty = spec(Classification::InternalOnly);
        empty.chunker = Chunker::Whole;
        empty.chunks = Vec::new();
        assert_eq!(ImmutableManifest::new(empty).unwrap().total_size(), 0);

        let mut short = spec(Classification::InternalOnly);
        short.chunks = vec![Chunk::new(digest(1), 40), Chunk::new(digest(2), 40)];
        assert_eq!(
            ImmutableManifest::new(short).unwrap_err(),
            ManifestError::ChunkBreaksChunker { index: 0 }
        );
        let mut over = spec(Classification::InternalOnly);
        over.chunks = vec![Chunk::new(digest(1), 101)];
        assert_eq!(
            ImmutableManifest::new(over).unwrap_err(),
            ManifestError::ChunkBreaksChunker { index: 0 }
        );
        let mut zero = spec(Classification::InternalOnly);
        zero.chunker = Chunker::Fixed { chunk_size: 0 };
        assert_eq!(
            ImmutableManifest::new(zero).unwrap_err(),
            ManifestError::MalformedChunker
        );

        let cdc = |chunks: Vec<Chunk>| {
            let mut s = spec(Classification::InternalOnly);
            s.chunker = Chunker::FastCdc {
                profile: FastCdcProfile::Revision2020Nc2Seed0,
                min_size: 50,
                average_size: 100,
                max_size: 200,
            };
            s.chunks = chunks;
            ImmutableManifest::new(s)
        };
        assert!(cdc(vec![Chunk::new(digest(1), 80), Chunk::new(digest(2), 10)]).is_ok());
        assert_eq!(
            cdc(vec![Chunk::new(digest(1), 10), Chunk::new(digest(2), 80)]).unwrap_err(),
            ManifestError::ChunkBreaksChunker { index: 0 }
        );
        assert_eq!(
            cdc(vec![Chunk::new(digest(1), 201)]).unwrap_err(),
            ManifestError::ChunkBreaksChunker { index: 0 }
        );
        let mut inverted = spec(Classification::InternalOnly);
        inverted.chunker = Chunker::FastCdc {
            profile: FastCdcProfile::Revision2020Nc2Seed0,
            min_size: 100,
            average_size: 50,
            max_size: 200,
        };
        assert_eq!(
            ImmutableManifest::new(inverted).unwrap_err(),
            ManifestError::MalformedChunker
        );
    }

    #[test]
    fn wire_manifests_refuse_versions_fields_and_totals() {
        let wire = serde_json::to_value(internal_manifest()).unwrap();
        let mut version = wire.clone();
        version["version"] = serde_json::json!("store-transfer-manifest/v99");
        assert!(serde_json::from_value::<ImmutableManifest>(version).is_err());
        let mut extra = wire.clone();
        extra["filename"] = serde_json::json!("bundle.tar");
        assert!(serde_json::from_value::<ImmutableManifest>(extra).is_err());
        let mut total = wire.clone();
        total["total_size"] = serde_json::json!(141);
        assert!(serde_json::from_value::<ImmutableManifest>(total).is_err());
        let mut nested = wire.clone();
        nested["classification"]["bucket"] = serde_json::json!("somewhere");
        assert!(
            serde_json::from_value::<ImmutableManifest>(nested).is_err(),
            "nested unknown fields refuse too"
        );
        for (path, value) in [
            ("approval_ref", serde_json::json!(APPROVAL_REF)),
            ("approval_ref", serde_json::Value::Null),
            ("approval", serde_json::json!("not mine")),
        ] {
            let mut crossed = wire.clone();
            crossed["classification"][path] = value;
            assert!(
                serde_json::from_value::<ImmutableManifest>(crossed).is_err(),
                "another kind's field refuses, null included"
            );
        }
        let mut chunker = wire.clone();
        chunker["chunker"]["min_size"] = serde_json::json!(1);
        assert!(serde_json::from_value::<ImmutableManifest>(chunker).is_err());
        let mut kind = wire.clone();
        kind["classification"]["kind"] = serde_json::json!("public");
        assert!(serde_json::from_value::<ImmutableManifest>(kind).is_err());
        let mut chunks = wire;
        chunks["chunks"][0]["size"] = serde_json::json!(40);
        chunks["total_size"] = serde_json::json!(80);
        assert!(
            serde_json::from_value::<ImmutableManifest>(chunks).is_err(),
            "deserialization revalidates the chunker, not just the total"
        );
    }

    #[test]
    fn the_internal_store_goes_first_and_the_direct_path_is_recorded() {
        let chosen = select_route(&internal_manifest(), &context()).unwrap();
        assert_eq!(chosen.route, TransferRoute::InternalObjectStore);
        assert_eq!(chosen.packaging, Packaging::WholeObject);
        assert!(chosen.skipped.is_empty());
        assert_eq!(chosen.remaining_ttl_seconds, Some(85_400));

        // A store the sender can't reach falls to the direct path, and
        // the selection carries the refusal rather than hiding it.
        let mut ctx = context();
        ctx.internal_object_store
            .as_mut()
            .unwrap()
            .sender_can_reach_store = false;
        let chosen = select_route(&internal_manifest(), &ctx).unwrap();
        assert_eq!(chosen.route, TransferRoute::DirectLan);
        assert_eq!(chosen.packaging, Packaging::MissingChunks);
        assert_eq!(
            chosen.skipped,
            [RouteRefusal {
                route: TransferRoute::InternalObjectStore,
                reason: RouteRefusalReason::Unreachable,
            }]
        );

        // So does a payload bucket-wide read doesn't fit, however
        // healthy the bucket is.
        let mut ctx = context();
        ctx.internal_object_store
            .as_mut()
            .unwrap()
            .shared_read_acceptable = false;
        let chosen = select_route(&internal_manifest(), &ctx).unwrap();
        assert_eq!(chosen.route, TransferRoute::DirectLan);
        assert_eq!(
            chosen.skipped[0].reason,
            RouteRefusalReason::SharedReadNotAcceptable
        );
    }

    #[test]
    fn a_route_failure_never_carries_internal_content_external() {
        // Everything internal is broken, external staging is ready and
        // the caller even consented. The classification still wins.
        let mut ctx = context();
        ctx.external_consent = ExternalConsent::GivenForThisTransfer;
        ctx.internal_object_store
            .as_mut()
            .unwrap()
            .sender_can_reach_store = false;
        ctx.direct_lan.as_mut().unwrap().receiver_can_dial_sender = false;
        let report = refusals(select_route(&internal_manifest(), &ctx));
        assert_eq!(
            report.iter().map(|r| r.route).collect::<Vec<_>>(),
            TransferRoute::ORDER,
            "one refusal per route, in order"
        );
        assert_eq!(
            report[2].reason,
            RouteRefusalReason::ClassificationForbidsExternal
        );

        // Classification also outranks configuration in the record: no
        // bucket at all still reads as a policy refusal, not a missing
        // bucket somebody could fix into a boundary crossing.
        let mut ctx = context();
        ctx.internal_object_store = None;
        ctx.direct_lan = None;
        ctx.external_r2 = None;
        let report = refusals(select_route(&internal_manifest(), &ctx));
        assert_eq!(report[0].reason, RouteRefusalReason::NotConfigured);
        assert_eq!(report[1].reason, RouteRefusalReason::NotConfigured);
        assert_eq!(
            report[2].reason,
            RouteRefusalReason::ClassificationForbidsExternal
        );
    }

    #[test]
    fn external_content_needs_approval_and_this_transfers_consent() {
        let mut ctx = context();
        ctx.internal_object_store = None;
        ctx.direct_lan.as_mut().unwrap().receiver_can_dial_sender = false;
        // Approved in the abstract isn't consent for this attempt.
        let report = refusals(select_route(&approved_manifest(), &ctx));
        assert_eq!(
            report[2].reason,
            RouteRefusalReason::ExternalConsentNotGiven
        );

        ctx.external_consent = ExternalConsent::GivenForThisTransfer;
        let chosen = select_route(&approved_manifest(), &ctx).unwrap();
        assert_eq!(chosen.route, TransferRoute::ExternalR2);
        assert_eq!(chosen.packaging, Packaging::EncryptedMissingChunkBundle);
        assert_eq!(chosen.skipped.len(), 2, "the fallbacks stay on the record");

        ctx.external_r2.as_mut().unwrap().receiver_inventory_known = false;
        let chosen = select_route(&approved_manifest(), &ctx).unwrap();
        assert_eq!(chosen.packaging, Packaging::EncryptedFullBundle);
    }

    #[test]
    fn undecided_and_outside_the_boundary_judge_no_routes() {
        let undecided = ImmutableManifest::new(spec(Classification::Undecided)).unwrap();
        let mut ctx = context();
        ctx.external_consent = ExternalConsent::GivenForThisTransfer;
        assert_eq!(
            select_route(&undecided, &ctx).unwrap_err(),
            SelectionRefusal::ClassificationUndecided
        );
        // Classification comes first even when the manifest also expired.
        ctx.now_unix = 9_999_999;
        assert_eq!(
            select_route(&undecided, &ctx).unwrap_err(),
            SelectionRefusal::ClassificationUndecided
        );

        // A direct path to a trusted external machine isn't a loophole
        // for internal-only content, in either direction.
        for (sender, receiver) in [
            (Boundary::Internal, Boundary::TrustedExternal),
            (Boundary::TrustedExternal, Boundary::Internal),
        ] {
            let mut ctx = context();
            ctx.sender = sender;
            ctx.receiver = receiver;
            assert_eq!(
                select_route(&internal_manifest(), &ctx).unwrap_err(),
                SelectionRefusal::InternalPayloadOutsideBoundary { sender, receiver }
            );
        }
    }

    #[test]
    fn approved_content_to_an_external_machine_skips_the_internal_store() {
        let mut ctx = context();
        ctx.receiver = Boundary::TrustedExternal;
        let chosen = select_route(&approved_manifest(), &ctx).unwrap();
        assert_eq!(chosen.route, TransferRoute::DirectLan);
        assert_eq!(
            chosen.skipped[0].reason,
            RouteRefusalReason::InternalStoreRequiresBothInternal
        );
    }

    #[test]
    fn expiry_binds_every_route_and_the_stores_minimum_binds_it_alone() {
        let manifest = internal_manifest();
        let expires = manifest.expires_at_unix().unwrap();
        let mut ctx = context();
        ctx.now_unix = expires;
        assert_eq!(
            select_route(&manifest, &ctx).unwrap_err(),
            SelectionRefusal::ManifestExpired {
                expires_at_unix: expires,
                now_unix: expires,
            },
            "the expiry instant itself is expired"
        );

        // One minute left can't ride a store whose shortest life is five
        // minutes, because the store would outkeep the manifest. The
        // direct path can still carry it under a grant that ends there.
        ctx.now_unix = expires - 60;
        let chosen = select_route(&manifest, &ctx).unwrap();
        assert_eq!(chosen.route, TransferRoute::DirectLan);
        assert_eq!(chosen.remaining_ttl_seconds, Some(60));
        assert_eq!(
            chosen.skipped[0].reason,
            RouteRefusalReason::ExpiryBelowStoreMinimum {
                minimum_object_ttl_seconds: 300
            }
        );

        // Cited evidence with no expiry owes no life at all.
        let mut durable = spec(Classification::InternalOnly);
        durable.expires_at_unix = None;
        let durable = ImmutableManifest::new(durable).unwrap();
        let chosen = select_route(&durable, &context()).unwrap();
        assert_eq!(chosen.route, TransferRoute::InternalObjectStore);
        assert_eq!(chosen.remaining_ttl_seconds, None);
    }

    #[test]
    fn trust_preconditions_refuse_by_name_before_availability() {
        // Each case breaks one precondition on the route that would
        // otherwise win, with availability also broken where the route
        // has any, so the record has to name the deeper problem.
        let internal = internal_manifest();
        let mut ctx = context();
        ctx.internal_object_store
            .as_mut()
            .unwrap()
            .sender_authorized = false;
        ctx.internal_object_store
            .as_mut()
            .unwrap()
            .sender_can_reach_store = false;
        ctx.direct_lan = None;
        assert_eq!(
            refusals(select_route(&internal, &ctx))[0].reason,
            RouteRefusalReason::SenderNotAuthorized
        );
        let mut ctx = context();
        ctx.internal_object_store
            .as_mut()
            .unwrap()
            .receiver_authorized = false;
        ctx.direct_lan = None;
        assert_eq!(
            refusals(select_route(&internal, &ctx))[0].reason,
            RouteRefusalReason::ReceiverNotAuthorized
        );
        let mut ctx = context();
        ctx.internal_object_store.as_mut().unwrap().max_object_bytes = 139;
        ctx.direct_lan = None;
        assert_eq!(
            refusals(select_route(&internal, &ctx))[0].reason,
            RouteRefusalReason::ObjectTooLarge {
                max_object_bytes: 139
            }
        );

        // The receiver pulls, so each pin refuses by its own name with
        // everything after it also broken, and the grant and the object
        // bound both outrank a dial that can't happen. A route that
        // accepted a manifest of any size, or one pin for two machines,
        // would pass the happy path and fail here.
        let direct = |break_it: &dyn Fn(&mut DirectLanFacts)| {
            let mut ctx = context();
            ctx.internal_object_store = None;
            break_it(ctx.direct_lan.as_mut().unwrap());
            refusals(select_route(&internal, &ctx))[1].reason
        };
        assert_eq!(
            direct(&|facts| {
                facts.sender_identity_pinned = false;
                facts.receiver_identity_pinned = false;
                facts.scoped_grant_available = false;
                facts.max_object_bytes = 0;
                facts.receiver_can_dial_sender = false;
            }),
            RouteRefusalReason::SenderIdentityNotPinned,
            "the receiver won't dial a sender it can't pin, whatever else is broken"
        );
        assert_eq!(
            direct(&|facts| {
                facts.receiver_identity_pinned = false;
                facts.scoped_grant_available = false;
                facts.max_object_bytes = 0;
                facts.receiver_can_dial_sender = false;
            }),
            RouteRefusalReason::ReceiverIdentityNotPinned,
            "the sender won't listen for a receiver it can't pin"
        );
        assert_eq!(
            direct(&|facts| {
                facts.scoped_grant_available = false;
                facts.max_object_bytes = 0;
                facts.receiver_can_dial_sender = false;
            }),
            RouteRefusalReason::ScopedGrantUnavailable
        );
        assert_eq!(
            direct(&|facts| {
                facts.max_object_bytes = 139;
                facts.receiver_can_dial_sender = false;
            }),
            RouteRefusalReason::ObjectTooLarge {
                max_object_bytes: 139
            },
            "the direct route has a bound like the other two, judged before the dial"
        );
        assert_eq!(
            direct(&|facts| facts.receiver_can_dial_sender = false),
            RouteRefusalReason::Unreachable,
            "a sender the receiver can't dial is availability, and it comes last"
        );
        // The bound itself fits, pins and grant in place, and a manifest
        // one byte past it doesn't ride the route on a good dial either.
        let mut ctx = context();
        ctx.internal_object_store = None;
        ctx.direct_lan.as_mut().unwrap().max_object_bytes = 140;
        assert_eq!(
            select_route(&internal, &ctx).unwrap().route,
            TransferRoute::DirectLan
        );
        ctx.direct_lan.as_mut().unwrap().max_object_bytes = 139;
        assert_eq!(
            refusals(select_route(&internal, &ctx))[1].reason,
            RouteRefusalReason::ObjectTooLarge {
                max_object_bytes: 139
            }
        );

        // The external route answers to encryption and scoped
        // credentials before it answers to a probe.
        let approved = approved_manifest();
        let external = |ctx: &mut RouteContext| {
            ctx.internal_object_store = None;
            ctx.direct_lan = None;
            ctx.external_consent = ExternalConsent::GivenForThisTransfer;
        };
        let mut ctx = context();
        external(&mut ctx);
        ctx.external_r2
            .as_mut()
            .unwrap()
            .encryption_for_receiver_ready = false;
        ctx.external_r2.as_mut().unwrap().sender_can_reach_store = false;
        assert_eq!(
            refusals(select_route(&approved, &ctx))[2].reason,
            RouteRefusalReason::EncryptionNotReady
        );
        let mut ctx = context();
        external(&mut ctx);
        ctx.external_r2
            .as_mut()
            .unwrap()
            .scoped_temporary_credentials_available = false;
        assert_eq!(
            refusals(select_route(&approved, &ctx))[2].reason,
            RouteRefusalReason::ScopedCredentialsUnavailable
        );
        let mut ctx = context();
        external(&mut ctx);
        ctx.external_r2.as_mut().unwrap().max_object_bytes = 139;
        assert_eq!(
            refusals(select_route(&approved, &ctx))[2].reason,
            RouteRefusalReason::ObjectTooLarge {
                max_object_bytes: 139
            }
        );
        let mut ctx = context();
        external(&mut ctx);
        ctx.external_r2 = None;
        assert_eq!(
            refusals(select_route(&approved, &ctx))[2].reason,
            RouteRefusalReason::NotConfigured
        );
    }

    #[test]
    fn stable_names_cover_every_route_and_reason() {
        assert_eq!(
            TransferRoute::ORDER.map(|r| r.as_str()),
            ["internal-object-store", "direct-lan", "external-r2"]
        );
        assert_eq!(Classification::InternalOnly.as_str(), "internal-only");
        assert_eq!(Packaging::WholeObject.as_str(), "whole-object");
        assert_eq!(
            RouteRefusalReason::ClassificationForbidsExternal.as_str(),
            "classification-forbids-external"
        );
        assert_eq!(
            [
                RouteRefusalReason::SenderIdentityNotPinned.as_str(),
                RouteRefusalReason::ReceiverIdentityNotPinned.as_str(),
                RouteRefusalReason::ObjectTooLarge {
                    max_object_bytes: 1
                }
                .as_str(),
            ],
            [
                "sender-identity-not-pinned",
                "receiver-identity-not-pinned",
                "object-too-large"
            ],
            "each pin keeps its own name, and the direct bound shares the other routes' name"
        );
        let report = SelectionRefusal::NoEligibleRoute {
            refusals: vec![RouteRefusal {
                route: TransferRoute::ExternalR2,
                reason: RouteRefusalReason::ClassificationForbidsExternal,
            }],
        };
        assert!(report.to_string().contains("external-r2: classification"));
    }
}
