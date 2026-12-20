//! Where release bytes come from, and why an unauthenticated fetch
//! isn't expressible here.
//!
//! The release signature is the root of trust, so in principle the
//! transport could be anything: a source that lies still can't forge a
//! manifest. This crate doesn't lean on that. An unauthenticated
//! source can waste a runner's disk and attention, learn which runners
//! exist and when they ask, and hold an old signed manifest in front
//! of a runner that would otherwise move on. So the engine only talks
//! to an [`AuthenticatedSource`], every such source must present an
//! [`AuthenticatedPeer`], and the only way to build one of those is to
//! verify a fresh challenge signature under a pinned key. There is no
//! plain-HTTP fetcher in this crate, and adding one would mean
//! deliberately forging that proof.
//!
//! A challenge signature authenticates the peer; it doesn't bind the
//! channel, exactly as farmd's server authentication notes about its
//! own. A transport slice that carries these bytes over a network
//! still owes SSH, TLS, or something with the same job. The signature
//! on the manifest is what keeps a relayed or substituted channel
//! from becoming code execution in the meantime.

use std::io::Write;

use crate::manifest::{unhex, ArtifactFile};

/// Domain separator for a source peer's challenge signature. Distinct
/// from the manifest domain, so a peer proof and a release signature
/// can never be each other.
const PEER_DOMAIN: &[u8] = b"runner-upgrade/source-peer/v1\n";

/// A transport peer whose pinned key just signed a fresh challenge.
/// The fields are private on purpose: holding this value is the proof.
#[derive(Clone, Debug)]
pub struct AuthenticatedPeer {
    name: String,
    public_bytes: [u8; 32],
}

impl AuthenticatedPeer {
    /// Verify that the peer holding `pinned_public_key` (64 lowercase
    /// hex) signed `nonce`, the fresh challenge the caller sent it.
    /// The caller owns generating the nonce from a real random source
    /// and never reusing one, the way farmd's client reads 32 bytes
    /// from the operating system per connection.
    pub fn verify(
        name: &str,
        pinned_public_key: &str,
        nonce: &[u8; 32],
        signature: &str,
    ) -> Result<Self, String> {
        let public_bytes = unhex::<32>(pinned_public_key)
            .ok_or_else(|| format!("source peer {name} pin is not 64 lowercase hex"))?;
        let verifying = ed25519_dalek::VerifyingKey::from_bytes(&public_bytes)
            .map_err(|_| format!("source peer {name} pin is not a valid Ed25519 point"))?;
        if verifying.is_weak() {
            return Err(format!("source peer {name} pin is a weak Ed25519 point"));
        }
        let signature = unhex::<64>(signature)
            .map(|bytes| ed25519_dalek::Signature::from_bytes(&bytes))
            .ok_or_else(|| format!("source peer {name} proof is not 128 lowercase hex"))?;
        verifying
            .verify_strict(&peer_challenge_message(nonce), &signature)
            .map_err(|_| {
                format!("source peer {name} did not sign the challenge with its pinned key")
            })?;
        Ok(Self {
            name: name.to_owned(),
            public_bytes,
        })
    }

    /// The peer's name, for reports.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The pinned public key, so the engine can refuse a configuration
    /// where the transport peer and the release signer are one key.
    #[must_use]
    pub fn public_bytes(&self) -> [u8; 32] {
        self.public_bytes
    }
}

/// The bytes a source peer signs to prove itself: the domain, then the
/// caller's fresh nonce. Release tooling for a source and the verifier
/// share this one function.
#[must_use]
pub fn peer_challenge_message(nonce: &[u8; 32]) -> Vec<u8> {
    let mut out = PEER_DOMAIN.to_vec();
    out.extend_from_slice(nonce);
    out
}

/// A release source the engine is willing to talk to. Implementations
/// fetch bytes however their transport works — a content-addressed
/// store, a farm server that already authenticates its workers, an
/// operator's staged directory behind an authenticated channel — but
/// they all present the peer they authenticated first.
pub trait AuthenticatedSource {
    /// The peer this source authenticated before fetching anything.
    fn peer(&self) -> &AuthenticatedPeer;

    /// The signed manifest bytes currently offered for one runner and
    /// target. `Ok(None)` means the source offers nothing, which isn't
    /// an error; a runner with no release waiting is the normal case.
    fn fetch_manifest(
        &mut self,
        runner: &str,
        target_triple: &str,
    ) -> Result<Option<Vec<u8>>, String>;

    /// Stream one artifact into `sink`. The engine hashes and counts
    /// as bytes arrive and stops the transfer the moment a file grows
    /// past its signed size, so an implementation doesn't need its own
    /// bound — though its transport should have one anyway.
    fn fetch_file(&mut self, file: &ArtifactFile, sink: &mut dyn Write) -> Result<(), String>;
}
