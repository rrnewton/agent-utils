//! Account and worker-key registration contract (#3130 account-presence).
//! The public keys and fingerprints came from `ssh-keygen` on disposable
//! keypairs whose private halves were deleted, so the parser is pinned
//! to OpenSSH rather than to itself.

// Not on Windows: registration is farm provisioning the client doesn't carry.
#![cfg(not(windows))]

use farmd::registration::*;

const KEY_A: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMbS34ilGca3si4V9Wf64TvtYebl085ctNKTIE9Q/Yll";
const FINGERPRINT_A: &str = "SHA256:RtkKqZaAZ1C1Zs/JDHMmZtK2XnRfctnFGiSOE7TPrFo";
const KEY_B: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJCUniSZdetKqTFP3d30Jvs7gZm2u5gZGE/3o4qy/GlD";
const FINGERPRINT_B: &str = "SHA256:KBU4Tw8c08U7B9b68Pk6pNY2AoR4PyilBWibEGiH0FM";
const KEY_C: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKuNVEF1YMwP2j9cndD9OclpDvIPN+swyTylDiHeR4Aw";

fn machine() -> MachineRegistration {
    MachineRegistration::new(
        "acct-1",
        "machine-1",
        "spare box",
        DataTier::TrustedExternal,
        &format!("{KEY_A} a comment nobody should trust"),
        1_000,
    )
    .unwrap()
}

fn active() -> MachineRegistration {
    let mut record = machine();
    record.prove_pending(FINGERPRINT_A, 1_100).unwrap();
    record
}

#[test]
fn ssh_keygen_keys_parse_to_their_openssh_fingerprints() {
    let a = parse_public_key(&format!("  {KEY_A} test-a\n")).unwrap();
    assert_eq!(a.canonical, KEY_A, "the comment is dropped");
    assert_eq!(a.fingerprint, FINGERPRINT_A);
    assert_eq!(parse_public_key(KEY_B).unwrap().fingerprint, FINGERPRINT_B);
    assert_ne!(a.key, parse_public_key(KEY_B).unwrap().key);
}

#[test]
fn anything_but_a_plain_ed25519_public_key_refuses_without_echoing_it() {
    let blob = KEY_A.split_whitespace().nth(1).unwrap();
    for (why, input) in [
        ("options", format!("restrict,command=\"x\" {KEY_A}")),
        (
            "certificate",
            format!("ssh-ed25519-cert-v01@openssh.com {blob}"),
        ),
        ("rsa", format!("ssh-rsa {blob}")),
        ("two lines", format!("{KEY_A}\n{KEY_B}")),
        ("private", "-----BEGIN OPENSSH PRIVATE KEY-----".into()),
        ("truncated", KEY_A[..KEY_A.len() - 4].into()),
        ("trailing junk in blob", format!("{KEY_A}AAAA")),
        (
            "non-canonical base64",
            format!("ssh-ed25519 {}B", &blob[..blob.len() - 1]),
        ),
        ("empty", String::new()),
        ("no blob", "ssh-ed25519".into()),
    ] {
        let error = parse_public_key(&input).unwrap_err();
        assert!(error.starts_with("bad-worker-key:"), "{why}: {error}");
        assert!(
            !error.contains(blob) && !error.contains("PRIVATE"),
            "{why} echoes the input: {error}"
        );
    }
}

#[test]
fn a_pending_key_takes_no_work_and_proof_activates_only_that_key() {
    let mut record = machine();
    assert!(!record.can_take_work());
    assert_eq!(record.pending_key().unwrap().fingerprint, FINGERPRINT_A);
    let error = record.prove_pending(FINGERPRINT_B, 1_100).unwrap_err();
    assert!(error.starts_with("registration-wrong-key:"), "{error}");
    assert!(!record.can_take_work(), "a refused proof changes nothing");

    record.prove_pending(FINGERPRINT_A, 1_100).unwrap();
    assert!(record.can_take_work());
    assert_eq!(record.active_key().unwrap().proved_ms, Some(1_100));
    assert!(record.prove_pending(FINGERPRINT_A, 1_200).is_err());
}

#[test]
fn rotation_keeps_the_machine_and_never_strands_it() {
    let mut record = active();
    let fingerprint = record.stage_key(KEY_B, 2_000).unwrap();
    assert_eq!(fingerprint, FINGERPRINT_B);
    assert_eq!(
        record.active_key().unwrap().fingerprint,
        FINGERPRINT_A,
        "the old key still works while the new one waits"
    );
    assert!(record.stage_key(KEY_C, 2_100).is_err(), "one pending key");

    record.prove_pending(FINGERPRINT_B, 2_200).unwrap();
    assert_eq!(record.machine_id, "machine-1");
    assert_eq!(record.name, "spare box");
    assert_eq!(record.active_key().unwrap().fingerprint, FINGERPRINT_B);
    assert_eq!(record.keys[0].state, KeyState::Superseded);
    assert_eq!(record.keys[0].ended_ms, Some(2_200));
    assert!(
        record.stage_key(KEY_A, 3_000).is_err(),
        "history doesn't recycle"
    );
}

#[test]
fn revocation_drops_active_and_pending_and_the_machine_stays_named() {
    let mut record = active();
    record.stage_key(KEY_B, 2_000).unwrap();
    record.revoke(2_500).unwrap();
    assert!(!record.can_take_work());
    assert!(record.keys.iter().all(|k| k.state == KeyState::Revoked));
    assert!(record.revoke(2_600).is_err());
    assert!(
        record.stage_key(KEY_B, 3_000).is_err(),
        "a revoked fingerprint stays tombstoned"
    );

    // Somebody has looked at the box, so a fresh key may join the same
    // machine rather than minting a second identity for it.
    let fingerprint = record.stage_key(KEY_C, 3_000).unwrap();
    record.prove_pending(&fingerprint, 3_100).unwrap();
    assert!(record.can_take_work());
    assert_eq!(record.keys.len(), 3);
}

#[test]
fn tiers_say_which_data_may_travel_and_nothing_else() {
    assert!(DataTier::Internal.may_take_internal_only());
    assert!(!DataTier::TrustedExternal.may_take_internal_only());
    assert_eq!(DataTier::Internal.as_str(), "internal");
    assert_eq!(DataTier::TrustedExternal.as_str(), "trusted-external");
    let json = serde_json::to_string(&machine()).unwrap();
    assert!(json.contains("\"tier\":\"trusted-external\""), "{json}");
    assert_eq!(
        serde_json::from_str::<MachineRegistration>(&json).unwrap(),
        machine()
    );
    assert!(
        serde_json::from_str::<MachineRegistration>(&json.replace("trusted-external", "untrusted"))
            .is_err(),
        "there's no untrusted tier to spell"
    );
}

#[test]
fn the_registry_keeps_keys_and_machines_global_and_names_per_account() {
    let first = active();
    let same_name_elsewhere = MachineRegistration::new(
        "acct-2",
        "machine-2",
        "spare box",
        DataTier::Internal,
        KEY_B,
        1_000,
    )
    .unwrap();
    validate_registry(&[first.clone(), same_name_elsewhere]).unwrap();

    let key_again = MachineRegistration::new(
        "acct-2",
        "machine-2",
        "other",
        DataTier::Internal,
        KEY_A,
        1_000,
    )
    .unwrap();
    let error = validate_registry(&[first.clone(), key_again]).unwrap_err();
    assert!(error.contains("two registrations"), "{error}");

    let name_again = MachineRegistration::new(
        "acct-1",
        "machine-2",
        "spare box",
        DataTier::Internal,
        KEY_B,
        1_000,
    )
    .unwrap();
    assert!(validate_registry(&[first.clone(), name_again]).is_err());

    // A revoked key still can't move to another account.
    let mut revoked = first;
    revoked.revoke(2_000).unwrap();
    let recycled = MachineRegistration::new(
        "acct-2",
        "machine-9",
        "fresh name",
        DataTier::Internal,
        KEY_A,
        3_000,
    )
    .unwrap();
    assert!(validate_registry(&[revoked, recycled]).is_err());
}

#[test]
fn stored_records_that_lie_about_keys_or_liveness_refuse() {
    let mut cases = Vec::new();
    let mut record = active();
    record.keys[0].fingerprint = FINGERPRINT_B.into();
    cases.push(("fingerprint", record));

    let mut record = active();
    record.stage_key(KEY_B, 2_000).unwrap();
    record.keys[1].state = KeyState::Active;
    record.keys[1].proved_ms = Some(2_100);
    cases.push(("two active", record));

    let mut record = machine();
    record.keys[0].proved_ms = Some(1_100);
    cases.push(("pending with proof", record));

    // Histories no transition can reach (#3130 review). Revocation
    // drops the active key with the pending one, so a revoked key
    // after an active one would otherwise still take work.
    let mut record = active();
    record.stage_key(KEY_B, 2_000).unwrap();
    record.keys[1].state = KeyState::Revoked;
    record.keys[1].ended_ms = Some(2_100);
    assert!(record.can_take_work(), "the lie this case exists for");
    cases.push(("revoked after active", record));

    let mut record = active();
    record.stage_key(KEY_B, 2_000).unwrap();
    record.keys[0].state = KeyState::PendingProof;
    record.keys[0].proved_ms = None;
    record.keys[1].state = KeyState::Active;
    record.keys[1].proved_ms = Some(2_100);
    cases.push(("pending before active", record));

    let mut record = active();
    record.stage_key(KEY_B, 2_000).unwrap();
    record.keys[0].state = KeyState::PendingProof;
    record.keys[0].proved_ms = None;
    record.keys[1].state = KeyState::Revoked;
    record.keys[1].ended_ms = Some(2_100);
    cases.push(("revoked after pending", record));

    let mut record = active();
    record.keys[0].public_key = format!("{KEY_A} comment");
    cases.push(("non-canonical stored key", record));

    let mut record = active();
    record.account_id = "../elsewhere".into();
    cases.push(("account", record));

    let mut record = active();
    record.schema = "farmd/machine-registration/v9".into();
    cases.push(("schema", record));

    for (why, record) in cases {
        assert!(record.validate().is_err(), "{why} passed");
        assert!(validate_registry(&[record]).is_err(), "{why} passed");
    }
}

#[test]
fn unknown_fields_and_backwards_clocks_refuse() {
    let json = serde_json::to_string(&machine()).unwrap();
    let widened = json.replace("\"tier\":", "\"token\":\"hunter2\",\"tier\":");
    assert!(serde_json::from_str::<MachineRegistration>(&widened).is_err());

    let mut record = active();
    assert!(record.stage_key(KEY_B, 900).is_err());
    record.stage_key(KEY_B, 2_000).unwrap();
    assert!(record.prove_pending(FINGERPRINT_B, 1_900).is_err());
    assert!(record.revoke(1_900).is_err());
    assert!(record.can_take_work(), "refusals leave the record alone");

    let mut late_proof = machine();
    late_proof.prove_pending(FINGERPRINT_A, 5_000).unwrap();
    assert!(
        late_proof.stage_key(KEY_B, 2_000).is_err(),
        "the clock can't go behind a proof stamp either"
    );
    assert_eq!(late_proof.keys.len(), 1);
}

#[test]
fn the_internal_header_admits_only_allowlisted_usernames() {
    let allow = ["alice", "bob-2"];
    let identity = VerifiedIdentity::from_internal_header(Some("alice"), &allow).unwrap();
    assert_eq!(identity.surface(), IdentitySurface::Internal);
    assert_eq!(identity.subject(), "alice");

    for (why, header) in [
        ("missing", None),
        ("empty", Some("  ")),
        ("off the list", Some("carol")),
        ("form-shaped", Some("user=alice")),
        ("two names", Some("alice, bob-2")),
        ("uppercase", Some("Alice")),
        ("path", Some("../alice")),
        ("oversized", Some("a23456789012345678901234567890123")),
    ] {
        assert!(
            VerifiedIdentity::from_internal_header(header, &allow).is_err(),
            "{why} passed"
        );
    }
    assert!(
        VerifiedIdentity::from_internal_header(Some("alice"), &[]).is_err(),
        "an empty allowlist admits nobody"
    );
    assert!(
        VerifiedIdentity::from_internal_header(Some("alice"), &["alice", "not a name"]).is_err(),
        "a malformed allowlist entry is a config error, not a quiet skip"
    );
}

#[test]
fn the_external_subject_must_be_one_verified_email() {
    let identity = VerifiedIdentity::from_verified_email("person@example.com").unwrap();
    assert_eq!(identity.surface(), IdentitySurface::External);
    assert_eq!(identity.subject(), "person@example.com");
    for input in [
        "",
        "alice",
        "a@b",
        "a@@example.com",
        "a b@example.com",
        "@example.com",
        "person@example",
    ] {
        assert!(
            VerifiedIdentity::from_verified_email(input).is_err(),
            "{input:?}"
        );
    }
}
