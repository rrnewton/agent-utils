//! Account, machine, and worker-key registration (#3130 account-presence;
//! design in `ai_docs/plans/2026-12-16-account-presence-worker-keys.md`).
//!
//! Registration is the one ceremony, and the page for it lives outside
//! this repository with another team. Farmd keeps an adapter rather than
//! a rival: the page owns who a user is and which machines belong to
//! them, tiers arrive as signed registration facts, and this module holds
//! the records below that line. The user names a machine under an
//! account, chooses its data tier, and uploads the Ed25519 public SSH
//! key the worker generated on that machine; the private key never
//! leaves it. Presence has no tiers — a registered machine is named and
//! its account knows about it — while the data tier here says only which
//! data may travel to the box. The tier comes from the registration,
//! never from a worker advertisement.
//!
//! Nothing calls this module yet. Like [`crate::manifest`], it's the pure
//! contract first: strict key parsing, the record, and the rotation and
//! revocation transitions, so the registry, challenge-auth, and
//! forced-command slices argue about wiring rather than identity. When
//! the store-transfer crate moves to a shared library, its boundary fact
//! should come from this record instead of a second tier enum.

use crate::*;
use std::collections::BTreeSet;

/// Registration record schema name.
pub const REGISTRATION_SCHEMA: &str = "farmd/machine-registration/v1";
/// Key-history bound for one record. Generous for real rotations, small
/// enough that a record loader never carries an unbounded history.
pub const KEY_HISTORY_CAP: usize = 64;

/// Which data may travel to a machine. Two tiers exist, and neither is
/// a trust verdict: cooperation is assumed, HTCondor is a trusted
/// scheduler for both, and a trusted-external machine is still fully
/// named in its account roster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DataTier {
    /// Inside the internal boundary; internal-only jobs may land here.
    Internal,
    /// An enrolled machine outside that boundary. It takes work whose
    /// classification allows it, and never internal-only inputs.
    TrustedExternal,
}

impl DataTier {
    /// Stable name, as serialized and as a scheduler Requirement spells it.
    pub fn as_str(&self) -> &'static str {
        match self {
            DataTier::Internal => "internal",
            DataTier::TrustedExternal => "trusted-external",
        }
    }

    /// Whether internal-only data may be matched to this tier at all.
    /// Classification is judged before warmth or load, so a warm store
    /// can move a job inside its tier and never across it.
    pub fn may_take_internal_only(&self) -> bool {
        matches!(self, DataTier::Internal)
    }
}

/// Where one worker key stands in its registration's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyState {
    /// Uploaded, but the machine hasn't proved it holds the private
    /// half. A pending key claims no work and connects to nothing.
    PendingProof,
    /// Proved and current. At most one key per registration is active.
    Active,
    /// Replaced by a proved successor during rotation.
    Superseded,
    /// Revoked, pending keys included. The fingerprint stays tombstoned
    /// in the history, so the key can't be registered again.
    Revoked,
}

/// One public key in a registration's history. Public material only;
/// no field here can hold a private key or a token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerKey {
    /// Canonical `ssh-ed25519 <base64>`, with any comment dropped.
    pub public_key: String,
    /// OpenSSH fingerprint, `SHA256:<base64>`, recomputed on validation.
    pub fingerprint: String,
    /// Current state in the history.
    pub state: KeyState,
    /// When the key was staged, server-clock milliseconds.
    pub added_ms: u64,
    /// When the machine proved possession, when it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proved_ms: Option<u64>,
    /// When the key stopped being usable, when it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<u64>,
}

/// One machine registered under one account. The machine identity is
/// minted at registration and survives renames and key rotations, so
/// roster entries, routes, and mail have something stable to name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineRegistration {
    /// [`REGISTRATION_SCHEMA`].
    pub schema: String,
    /// The user account that owns this machine.
    pub account_id: String,
    /// Globally unique machine identity, never reused.
    pub machine_id: String,
    /// The name the user chose, unique inside the account.
    pub name: String,
    /// Which data may travel here, from the signed registration fact.
    pub tier: DataTier,
    /// Key history, oldest first: terminal keys, then at most one
    /// active key, then at most one pending key.
    pub keys: Vec<WorkerKey>,
}

/// A strictly parsed Ed25519 public SSH key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    /// Canonical `ssh-ed25519 <base64>`, comment dropped.
    pub canonical: String,
    /// OpenSSH fingerprint, `SHA256:<base64>` without padding.
    pub fingerprint: String,
    /// The raw 32-byte verifying key.
    pub key: [u8; 32],
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let mut value = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            value |= (*b as u32) << (16 - 8 * i);
        }
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(BASE64[(value >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    for (n, chunk) in bytes.chunks(4).enumerate() {
        let last = (n + 1) * 4 == bytes.len();
        let padding = chunk.iter().filter(|b| **b == b'=').count();
        if padding > 0 && (!last || padding > 2 || chunk[4 - padding..].iter().any(|b| *b != b'='))
        {
            return None;
        }
        let mut value = 0u32;
        for b in chunk {
            let digit = if *b == b'=' {
                0
            } else {
                BASE64.iter().position(|c| c == b)? as u32
            };
            value = (value << 6) | digit;
        }
        out.push((value >> 16) as u8);
        if padding < 2 {
            out.push((value >> 8) as u8);
        }
        if padding < 1 {
            out.push(value as u8);
        }
    }
    // Canonical spelling only: trailing bits a lenient decoder would
    // ignore must not give one key two accepted spellings.
    (base64_encode(&out) == text).then_some(out)
}

/// Parse an uploaded public key strictly.
///
/// Only a plain `ssh-ed25519` key passes: no certificates, no other
/// algorithms, no authorized_keys options in front of the key, and no
/// second line. Errors never echo the input, because the input a user
/// pastes by mistake may be a private key.
pub fn parse_public_key(input: &str) -> Result<PublicKey, String> {
    let refuse = |why: &str| format!("bad-worker-key: {why}");
    let text = input.trim();
    if text.contains('\n') || text.contains('\r') {
        return Err(refuse("more than one line; upload one public key"));
    }
    let mut parts = text.split_whitespace();
    let (Some(kind), Some(encoded)) = (parts.next(), parts.next()) else {
        return Err(refuse("want `ssh-ed25519 <base64> [comment]`"));
    };
    if kind != "ssh-ed25519" {
        return Err(refuse(
            "only ssh-ed25519 passes, without options or a certificate",
        ));
    }
    if parts.any(|p| p.chars().any(char::is_control)) || encoded.len() > 1024 {
        return Err(refuse("control characters or an oversized key"));
    }
    let blob = base64_decode(encoded).ok_or_else(|| refuse("the key isn't canonical base64"))?;
    // The OpenSSH wire blob is exact: a length-prefixed algorithm name
    // and a length-prefixed 32-byte key, with nothing after either.
    let mut expected = Vec::new();
    expected.extend((b"ssh-ed25519".len() as u32).to_be_bytes());
    expected.extend(b"ssh-ed25519");
    expected.extend(32u32.to_be_bytes());
    if blob.len() != expected.len() + 32 || blob[..expected.len()] != expected[..] {
        return Err(refuse("the blob isn't one ssh-ed25519 key"));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&blob[expected.len()..]);
    let verifying = ed25519_dalek::VerifyingKey::from_bytes(&key)
        .map_err(|_| refuse("the key bytes aren't a valid Ed25519 point"))?;
    if verifying.is_weak() {
        return Err(refuse("the key is a weak Ed25519 point"));
    }
    Ok(PublicKey {
        canonical: format!("ssh-ed25519 {encoded}"),
        fingerprint: format!(
            "SHA256:{}",
            base64_encode(&Sha256::digest(&blob)).trim_end_matches('=')
        ),
        key,
    })
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

impl MachineRegistration {
    /// A new registration with its first key pending proof. Uploading a
    /// public key proves nothing on its own, so nothing here can claim
    /// work until [`Self::prove_pending`] has run.
    pub fn new(
        account_id: &str,
        machine_id: &str,
        name: &str,
        tier: DataTier,
        public_key: &str,
        now_ms: u64,
    ) -> Result<Self, String> {
        let parsed = parse_public_key(public_key)?;
        let record = Self {
            schema: REGISTRATION_SCHEMA.into(),
            account_id: account_id.into(),
            machine_id: machine_id.into(),
            name: name.into(),
            tier,
            keys: vec![WorkerKey {
                public_key: parsed.canonical,
                fingerprint: parsed.fingerprint,
                state: KeyState::PendingProof,
                added_ms: now_ms,
                proved_ms: None,
                ended_ms: None,
            }],
        };
        record.validate()?;
        Ok(record)
    }

    /// The proved, current key, when the machine has one.
    pub fn active_key(&self) -> Option<&WorkerKey> {
        self.keys.iter().find(|k| k.state == KeyState::Active)
    }

    /// The staged key still waiting for proof, when there is one.
    pub fn pending_key(&self) -> Option<&WorkerKey> {
        self.keys.iter().find(|k| k.state == KeyState::PendingProof)
    }

    /// Whether dispatch may consider this machine at all. A keyless
    /// machine stays named in the roster; it just takes no work.
    pub fn can_take_work(&self) -> bool {
        self.active_key().is_some()
    }

    fn check_clock(&self, now_ms: u64) -> Result<(), String> {
        let latest = self
            .keys
            .iter()
            .flat_map(|k| [Some(k.added_ms), k.proved_ms, k.ended_ms])
            .flatten()
            .max()
            .unwrap_or(0);
        if now_ms < latest {
            return Err("registration-bad-time: the server clock moved backwards".into());
        }
        Ok(())
    }

    /// Stage a successor key for rotation, or a fresh key after
    /// revocation. The current key keeps working until the new one
    /// proves possession, so rotation never strands the worker.
    pub fn stage_key(&mut self, public_key: &str, now_ms: u64) -> Result<String, String> {
        self.validate()?;
        if self.pending_key().is_some() {
            return Err(
                "registration-key-pending: a key already waits for proof; prove or revoke it first"
                    .into(),
            );
        }
        if self.keys.len() >= KEY_HISTORY_CAP {
            return Err(format!(
                "registration-key-history-full: {KEY_HISTORY_CAP} keys; an operator archives the record first"
            ));
        }
        let parsed = parse_public_key(public_key)?;
        if self
            .keys
            .iter()
            .any(|k| k.fingerprint == parsed.fingerprint)
        {
            return Err(
                "registration-key-known: this key already stands in the history, revoked keys included"
                    .into(),
            );
        }
        self.check_clock(now_ms)?;
        self.keys.push(WorkerKey {
            public_key: parsed.canonical,
            fingerprint: parsed.fingerprint.clone(),
            state: KeyState::PendingProof,
            added_ms: now_ms,
            proved_ms: None,
            ended_ms: None,
        });
        self.validate()?;
        Ok(parsed.fingerprint)
    }

    /// Activate the pending key the caller has just authenticated, by
    /// restricted SSH or by a signed challenge naming this fingerprint.
    /// A replaced key becomes superseded in the same write.
    pub fn prove_pending(&mut self, fingerprint: &str, now_ms: u64) -> Result<(), String> {
        self.validate()?;
        let Some(pending) = self.pending_key() else {
            return Err("registration-no-pending-key: nothing waits for proof".into());
        };
        if pending.fingerprint != fingerprint {
            return Err("registration-wrong-key: the proved key isn't the pending key".into());
        }
        self.check_clock(now_ms)?;
        for key in &mut self.keys {
            match key.state {
                KeyState::Active => {
                    key.state = KeyState::Superseded;
                    key.ended_ms = Some(now_ms);
                }
                KeyState::PendingProof => {
                    key.state = KeyState::Active;
                    key.proved_ms = Some(now_ms);
                }
                KeyState::Superseded | KeyState::Revoked => {}
            }
        }
        self.validate()
    }

    /// Revoke every live key at once, pending included. New connections
    /// refuse immediately; stopping a running attempt is the operator
    /// sequence that follows, since the box holding it just lost its
    /// credential.
    pub fn revoke(&mut self, now_ms: u64) -> Result<(), String> {
        self.validate()?;
        if self.active_key().is_none() && self.pending_key().is_none() {
            return Err("registration-no-live-key: nothing here can be revoked".into());
        }
        self.check_clock(now_ms)?;
        for key in &mut self.keys {
            if matches!(key.state, KeyState::Active | KeyState::PendingProof) {
                key.state = KeyState::Revoked;
                key.ended_ms = Some(now_ms);
            }
        }
        self.validate()
    }

    /// Semantic validation for a stored or received record. The shape
    /// alone can't say that fingerprints match their keys or that the
    /// history is one the transitions can reach, so this re-derives
    /// both. Counting live keys isn't enough there: revocation drops
    /// the active key with the pending one and proof supersedes the
    /// old key in the same write, so a revoked key after an active
    /// one, or an active one after a pending one, is a history no
    /// transition produces — and the first of those would still take
    /// work if it passed.
    pub fn validate(&self) -> Result<(), String> {
        let bad = |why: &str| format!("corrupt-record: machine registration {why}");
        if self.schema != REGISTRATION_SCHEMA
            || !safe_id(&self.account_id)
            || !safe_id(&self.machine_id)
            || !valid_name(&self.name)
        {
            return Err(bad("identity"));
        }
        if self.keys.is_empty() || self.keys.len() > KEY_HISTORY_CAP {
            return Err(bad("key history size"));
        }
        let count = |state: KeyState| self.keys.iter().filter(|k| k.state == state).count();
        if count(KeyState::Active) > 1 || count(KeyState::PendingProof) > 1 {
            return Err(bad("more than one active or pending key"));
        }
        // Terminal keys first, then the active key, then the pending
        // one: staging appends the only pending key, proof turns the
        // active key terminal as the pending one activates, and
        // revocation ends every live key at once.
        let rank = |state: KeyState| match state {
            KeyState::Superseded | KeyState::Revoked => 0,
            KeyState::Active => 1,
            KeyState::PendingProof => 2,
        };
        if self
            .keys
            .windows(2)
            .any(|pair| rank(pair[0].state) > rank(pair[1].state))
        {
            return Err(bad("key history shape"));
        }
        let mut fingerprints = BTreeSet::new();
        let mut previous_added = 0;
        for key in &self.keys {
            let parsed = parse_public_key(&key.public_key).map_err(|_| bad("worker key"))?;
            if parsed.canonical != key.public_key
                || parsed.fingerprint != key.fingerprint
                || !fingerprints.insert(&key.fingerprint)
                || key.added_ms < previous_added
            {
                return Err(bad("worker key"));
            }
            previous_added = key.added_ms;
            let stamps_ok = match key.state {
                KeyState::PendingProof => key.proved_ms.is_none() && key.ended_ms.is_none(),
                KeyState::Active => {
                    key.proved_ms.is_some_and(|p| p >= key.added_ms) && key.ended_ms.is_none()
                }
                KeyState::Superseded => key
                    .proved_ms
                    .is_some_and(|p| p >= key.added_ms && key.ended_ms.is_some_and(|e| e >= p)),
                KeyState::Revoked => {
                    key.ended_ms.is_some_and(|e| e >= key.added_ms)
                        && key.proved_ms.is_none_or(|p| {
                            p >= key.added_ms && key.ended_ms.is_some_and(|e| e >= p)
                        })
                }
            };
            if !stamps_ok {
                return Err(bad("key timestamps"));
            }
        }
        Ok(())
    }
}

/// Validate a whole registry: machine identities and key fingerprints
/// are global, and names are unique where people use them, inside an
/// account. A fingerprint in any history, revoked included, can't serve
/// a second machine or return under a fresher name.
pub fn validate_registry(records: &[MachineRegistration]) -> Result<(), String> {
    let mut machines = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut fingerprints = BTreeSet::new();
    for record in records {
        record.validate()?;
        if !machines.insert(&record.machine_id) {
            return Err(format!(
                "corrupt-record: machine {} is registered twice",
                record.machine_id
            ));
        }
        if !names.insert((&record.account_id, &record.name)) {
            return Err(format!(
                "corrupt-record: account {} holds two machines named {:?}",
                record.account_id, record.name
            ));
        }
        for key in &record.keys {
            if !fingerprints.insert(&key.fingerprint) {
                return Err("corrupt-record: one worker key stands in two registrations".into());
            }
        }
    }
    Ok(())
}

/// Which surface authenticated a person. Both produce the same account,
/// machine, key, and tier records below the adapter; the surface is kept
/// only so an audit can say how somebody arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentitySurface {
    /// External registration, where the page verified a Cloudflare
    /// identity and its email is the subject.
    External,
    /// Internal registration behind an identity proxy, where the subject
    /// is an allowlisted unix username from the injected header.
    Internal,
}

/// A person an authentication surface has already verified.
///
/// The fields stay private because construction is the check: there's no
/// constructor that takes a form field, and neither surface accepts a
/// subject somebody merely typed. These functions can't prove where a
/// header came from, so only a header the identity proxy injected, after
/// stripping any copy a client sent, may reach
/// [`Self::from_internal_header`]. Farmd receives an account identity
/// from the account service rather than deriving one here, since an email
/// whose local part matches a username is a coincidence until that
/// service links them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    surface: IdentitySurface,
    subject: String,
}

fn valid_unix_username(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
}

impl VerifiedIdentity {
    /// The internal identity from the proxy-injected header, admitted
    /// only where an explicit allowlist of unix usernames holds it. A
    /// missing header, a malformed name, and a name off the list all
    /// refuse, and an empty allowlist admits nobody.
    pub fn from_internal_header(header: Option<&str>, allowlist: &[&str]) -> Result<Self, String> {
        if allowlist.iter().any(|name| !valid_unix_username(name)) {
            return Err(
                "registration-bad-allowlist: every entry must be a plain unix username".into(),
            );
        }
        let Some(name) = header.map(str::trim).filter(|name| !name.is_empty()) else {
            return Err(
                "registration-identity-missing: the identity proxy sent no authenticated header"
                    .into(),
            );
        };
        if !valid_unix_username(name) {
            return Err(
                "registration-identity-malformed: the header doesn't hold one unix username".into(),
            );
        }
        if !allowlist.contains(&name) {
            return Err(
                "registration-identity-not-allowed: this username isn't on the registration allowlist"
                    .into(),
            );
        }
        Ok(Self {
            surface: IdentitySurface::Internal,
            subject: name.into(),
        })
    }

    /// The external identity from an email the page has already verified
    /// through Cloudflare. This checks the shape of that claim; the
    /// verification itself belongs to the page.
    pub fn from_verified_email(email: &str) -> Result<Self, String> {
        let email = email.trim();
        let shape_ok = email.len() <= 254
            && !email.chars().any(|c| c.is_control() || c.is_whitespace())
            && email.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty()
                    && !domain.contains('@')
                    && domain
                        .rsplit_once('.')
                        .is_some_and(|(host, tld)| !host.is_empty() && tld.len() >= 2)
            });
        if !shape_ok {
            return Err(
                "registration-identity-malformed: the verified claim doesn't hold one email".into(),
            );
        }
        Ok(Self {
            surface: IdentitySurface::External,
            subject: email.into(),
        })
    }

    /// Which surface authenticated this person.
    pub fn surface(&self) -> IdentitySurface {
        self.surface
    }

    /// The verified subject: an email externally, a unix username within.
    pub fn subject(&self) -> &str {
        &self.subject
    }
}
