//! Manifest identity, quorum, and cache-hit contract. The golden vectors
//! were produced by an independent Python implementation of the design
//! doc's encoding, not by this code, so they pin the format rather than
//! ratifying whatever the encoder happened to do.

use farmd::manifest::*;

fn profile() -> ProfileManifest {
    ProfileManifest {
        schema: PROFILE_SCHEMA.into(),
        sandbox_version: SANDBOX_VERSION,
        executor: "podman".into(),
        platform: "linux/amd64".into(),
        image_digest: "11".repeat(32),
        argv: ["/usr/bin/build", "--in", "/checkout", "--out", "/work/out"]
            .map(String::from)
            .into(),
        env: vec![
            EnvVar {
                key: "TZ".into(),
                value: "UTC".into(),
            },
            EnvVar {
                key: "LANG".into(),
                value: "C".into(),
            },
        ],
        network: "none".into(),
        pids: 512,
        devices: vec![],
        capabilities: vec![],
        identity: None,
        build_mount: false,
        empty_mounts: vec![],
        writable_rootfs: false,
        governed: false,
        seccomp: SeccompPolicy::runtime_default(),
        unmask_proc: false,
        systempaths_unconfined: false,
        delegated_cgroup: false,
        limits: "cgroup".into(),
        mode: RunMode::hermetic(),
    }
}

fn job() -> JobManifest {
    JobManifest {
        schema: JOB_MANIFEST_SCHEMA.into(),
        profile_fingerprint: profile().fingerprint().unwrap(),
        network: "none".into(),
        mode: "hermetic".into(),
        executor: "podman".into(),
        requirements: vec!["arch:amd64".into()],
        inputs: vec![
            InputRef {
                mount: "/inputs/data".into(),
                kind: "content".into(),
                sha256: "33".repeat(32),
                bytes: 999,
                commit: None,
                tree: None,
            },
            InputRef {
                mount: "/checkout".into(),
                kind: "git-bundle".into(),
                sha256: "22".repeat(32),
                bytes: 12345,
                commit: Some("a".repeat(40)),
                tree: Some("b".repeat(40)),
            },
        ],
        resources: ManifestResources {
            cpu_millicores: 2500,
            memory_bytes: 8 << 30,
            disk_bytes: 20 << 30,
        },
        timeout_secs: 3600,
        outputs: vec![
            OutputDecl {
                path: "out/report.txt".into(),
                required: false,
                large: false,
                max_bytes: None,
            },
            OutputDecl {
                path: "out/model.bin".into(),
                required: true,
                large: true,
                max_bytes: Some(1 << 30),
            },
        ],
    }
}

fn result() -> ResultManifest {
    ResultManifest {
        schema: RESULT_SCHEMA.into(),
        exit_code: 0,
        outputs: vec![
            OutputResult {
                path: "out/report.txt".into(),
                sha256: "55".repeat(32),
                bytes: 12,
                executable: true,
                storage: StorageRef {
                    kind: "inline".into(),
                    manifest_sha256: None,
                },
            },
            OutputResult {
                path: "out/model.bin".into(),
                sha256: "44".repeat(32),
                bytes: 4096,
                executable: false,
                storage: StorageRef {
                    kind: "cas".into(),
                    manifest_sha256: Some("66".repeat(32)),
                },
            },
        ],
        missing: vec![],
    }
}

#[test]
fn golden_vectors_match_independent_encoder() {
    // v7 / sandbox 10 (#3172 limits policy; the encoder reproduced every v6/sandbox-9 vector and the job hash exactly before the limits string went in, and v6 was #3113 delegated cgroup over unconfined system paths), recomputed by the independent encoder (checked
    // against the v2 vectors, the v3 vectors the empty mounts
    // superseded before v3 landed, and the sandbox 3 and 4 vectors,
    // each reproduced exactly before the next was taken): `/build`
    // moved from the FUSE bind sandbox 3 landed with to kernel tmpfs
    // in 4, and its cap moved below the payload by a heap-and-init
    // reserve in 5, so the identity vector below can't stay where
    // either put it. The default encodes no identity, a false for
    // /build, the writable root, the governor and every #3113 grant,
    // and a zero empty-mount count, and its argv didn't move for 4 or
    // 5, but the version is in the encoding, so its fingerprint did.
    assert_eq!(SANDBOX_VERSION, 10);
    assert_eq!(
        profile().fingerprint().unwrap(),
        "c07c9b3726e4f6bbed7ea5a6cd47457664455057b2bb59718a7be55a89ffbf12"
    );
    let mut p = profile();
    p.devices = vec![farmd::executor::DeviceGrant {
        path: "/dev/kvm".into(),
        access: "rw".into(),
    }];
    assert_eq!(
        p.fingerprint().unwrap(),
        "f1ce5496a25c10767232397c17db415a584d07611d1480776384842a11352c43",
        "a device job can never inherit a non-device result"
    );
    let mut p = profile();
    p.identity = Some(farmd::executor::Identity {
        size: 65_536,
        uid: 0,
        gid: 0,
    });
    p.capabilities = vec!["SETUID".into(), "CHOWN".into()];
    p.build_mount = true;
    p.writable_rootfs = true;
    p.governed = true;
    assert_eq!(
        p.fingerprint().unwrap(),
        "f2eedf6e5a4f6b57dc44180c98281b88cf3343e745f26068be0d10ea0c9a14fa",
        "an identity job can never inherit a keep-id result"
    );
    let mut p = profile();
    p.empty_mounts = vec!["/test".into()];
    assert_eq!(
        p.fingerprint().unwrap(),
        "2446f08cce449dbeaffe8c4bf22082065760b9282813eaad6739c822493d25f6",
        "a job with /test can never inherit a result run without it"
    );
    let mut p = profile();
    p.seccomp = SeccompPolicy {
        kind: "unconfined".into(),
        sha256: None,
    };
    assert_eq!(
        p.fingerprint().unwrap(),
        "731ee4954970c9f2172f66ecdecd99ae4b1f20a240dea2d34f9bb1a403d775a6",
        "an unconfined job can never inherit a filtered result"
    );
    let mut p = profile();
    p.unmask_proc = true;
    assert_eq!(
        p.fingerprint().unwrap(),
        "bf3b2c088d27b20d22e889bfbf4dcd1f459a81a689366c6492585a4df985a100"
    );
    let mut p = profile();
    p.systempaths_unconfined = true;
    assert_eq!(
        p.fingerprint().unwrap(),
        "c1e79453b8e5f904e46e85e3176e41fb7ddb73e0f6553425099b10fe61ff1033"
    );
    let mut p = profile();
    p.delegated_cgroup = true;
    p.governed = true;
    // The probed combination, because a delegated-only manifest is a
    // shape config and plan refuse and mustn't hash either.
    p.seccomp = SeccompPolicy {
        kind: "unconfined".into(),
        sha256: None,
    };
    p.systempaths_unconfined = true;
    assert_eq!(
        p.fingerprint().unwrap(),
        "4c51f2e93f29f4f21588eac352a9fcc982455496e75077dcbf0f42c7f4038e41"
    );
    let mut p = profile();
    p.limits = "wall-timeout-only".into();
    assert_eq!(
        p.fingerprint().unwrap(),
        "ace902205018f87d46f2077b10b53b6244a30e4f8189430ff949dc61714d4fea",
        "an uncapped job can never inherit a cgroup-limited result"
    );
    assert_eq!(
        job().hash().unwrap(),
        "3ff92ee233f834634addfbf1a582f75aa78a9b29ce74147e9fe22453ae7703d9"
    );
    assert_eq!(
        result().hash(&job()).unwrap(),
        "3da99faacbb95acbaa7cfb3b16ca2b369eb62e5195cd2e55a68116b00c30677f"
    );
}

#[test]
fn set_order_and_storage_shape_do_not_change_identity() {
    let (mut p, mut j, mut r) = (profile(), job(), result());
    p.env.reverse();
    j.requirements.push("a-label".into());
    let mut j2 = j.clone();
    j2.requirements.reverse();
    j.inputs.reverse();
    j.outputs.reverse();
    r.outputs.reverse();
    // Same content re-chunked in the CAS is the same result.
    r.outputs[0].storage.manifest_sha256 = Some("77".repeat(32));
    assert_eq!(p.fingerprint().unwrap(), profile().fingerprint().unwrap());
    assert_eq!(j.hash().unwrap(), j2.hash().unwrap());
    assert_ne!(j.hash().unwrap(), job().hash().unwrap(), "a label is keyed");
    assert_eq!(r.hash(&job()).unwrap(), result().hash(&job()).unwrap());
    // Stored as JSON, hashed from the validated record: a round trip and
    // an unknown field (refused, never silently unkeyed).
    let text = serde_json::to_string(&job()).unwrap();
    let back: JobManifest = serde_json::from_str(&text).unwrap();
    assert_eq!(back.hash().unwrap(), job().hash().unwrap());
    let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["surprise"] = 1.into();
    assert!(serde_json::from_value::<JobManifest>(v).is_err());
}

#[test]
fn everything_observable_changes_the_hash() {
    let base = profile().fingerprint().unwrap();
    let mut variants = vec![];
    let mut p = profile();
    p.argv = ["/usr/bin/build", "ab", "c"].map(String::from).into();
    let mut q = profile();
    q.argv = ["/usr/bin/build", "a", "bc"].map(String::from).into();
    assert_ne!(
        p.fingerprint().unwrap(),
        q.fingerprint().unwrap(),
        "argv boundaries"
    );
    for f in [
        (|p: &mut ProfileManifest| p.executor = "docker".into()) as fn(&mut ProfileManifest),
        |p| p.platform = "linux/arm64".into(),
        |p| p.image_digest = "99".repeat(32),
        |p| p.env[0].value = "Europe/Paris".into(),
        |p| p.network = "egress".into(),
        |p| p.pids = 513,
    ] {
        let mut p = profile();
        f(&mut p);
        variants.push(p.fingerprint().unwrap());
    }
    assert!(variants.iter().all(|v| *v != base));

    let base = job().hash().unwrap();
    for f in [
        (|j: &mut JobManifest| j.inputs[0].sha256 = "99".repeat(32)) as fn(&mut JobManifest),
        // Same commit and tree, different bundle bytes: .git is observable.
        |j| j.inputs[1].sha256 = "99".repeat(32),
        |j| j.inputs[1].commit = Some("c".repeat(40)),
        |j| j.resources.cpu_millicores = 2501,
        |j| j.resources.memory_bytes += 1,
        |j| j.resources.disk_bytes += 1,
        |j| j.timeout_secs += 1,
        |j| j.network = "host".into(),
        |j| j.outputs[0].required = true,
        |j| j.outputs[1].max_bytes = Some(2 << 30),
        |j| j.profile_fingerprint = "99".repeat(32),
    ] {
        let mut j = job();
        f(&mut j);
        assert_ne!(j.hash().unwrap(), base);
    }
    let mut r = result();
    r.outputs[0].executable = false;
    assert_ne!(r.hash(&job()).unwrap(), result().hash(&job()).unwrap());
}

#[test]
fn unhermetic_profiles_and_bad_records_have_no_hash() {
    for f in [
        (|p: &mut ProfileManifest| p.executor = "host".into()) as fn(&mut ProfileManifest),
        |p| p.argv.push("{job_id}".into()),
        |p| p.argv.push("{checkout}".into()),
        |p| p.image_digest = format!("img@sha256:{}", "11".repeat(32)),
        |p| p.env.push(p.env[0].clone()),
        |p| p.argv[0] = "build".into(),
        // Landed executor: egress is pinned podman/pasta only.
        |p| {
            p.executor = "docker".into();
            p.network = "egress".into();
        },
        // Per-job thread caps derive from keyed millicores.
        |p| {
            p.env.push(EnvVar {
                key: "OMP_NUM_THREADS".into(),
                value: "64".into(),
            })
        },
    ] {
        let mut p = profile();
        f(&mut p);
        assert!(p.fingerprint().is_err(), "{p:?}");
    }
    // Devices, capabilities, seccomp, and the old recipe: a shape
    // the executor refuses has no hash, by name. (Access and seccomp
    // kind cannot move a valid hash today — `rw` and
    // `runtime-default` are the only valid values — so they refuse
    // instead; the fields are in the encoding for when they widen.)
    fn kvm() -> farmd::executor::DeviceGrant {
        farmd::executor::DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }
    }
    for (f, why) in [
        (
            (|p: &mut ProfileManifest| {
                p.devices = vec![kvm()];
                p.executor = "docker".into();
            }) as fn(&mut ProfileManifest),
            "device-executor-unproven",
        ),
        (
            |p| {
                p.devices = vec![kvm()];
                p.network = "egress".into();
            },
            "device-network-unproven",
        ),
        (
            |p| {
                p.devices = vec![farmd::executor::DeviceGrant {
                    path: "/dev/mem".into(),
                    access: "rw".into(),
                }]
            },
            "device-not-allowlisted",
        ),
        (
            |p| {
                p.devices = vec![farmd::executor::DeviceGrant {
                    path: "/dev/kvm".into(),
                    access: "rwm".into(),
                }]
            },
            "device-access-refused",
        ),
        (|p| p.devices = vec![kvm(), kvm()], "device-duplicate"),
        (
            |p| p.capabilities = vec!["SYS_ADMIN".into()],
            "capabilities-not-allowlisted",
        ),
        (
            |p| {
                p.identity = Some(farmd::executor::Identity {
                    size: 65_536,
                    uid: 0,
                    gid: 0,
                })
            },
            "identity-ungoverned-unproven",
        ),
        (
            |p| p.writable_rootfs = true,
            "writable-rootfs-without-identity",
        ),
        (
            |p| {
                p.build_mount = true;
                p.executor = "docker".into();
            },
            "build-mount-executor-unproven",
        ),
        // The executor's shared check verbatim, so an unlisted,
        // duplicated, over-long, or wrong-executor empty mount has no
        // hash under a manifest-only promise.
        (
            |p| p.empty_mounts = vec!["/etc".into()],
            "empty-mount-not-allowlisted",
        ),
        (
            |p| p.empty_mounts = vec!["/test/".into()],
            "empty-mount-not-allowlisted",
        ),
        (
            |p| p.empty_mounts = vec!["/test".into(), "/test".into()],
            "empty-mount-duplicate",
        ),
        (
            |p| p.empty_mounts = vec!["/test".to_string(); 5],
            "empty-mount-too-many",
        ),
        (
            |p| {
                p.empty_mounts = vec!["/test".into()];
                p.executor = "docker".into();
            },
            "empty-mount-executor-unproven",
        ),
        // Governed on its own, with no device or identity riding
        // along to refuse it first: the manifest must not hash a
        // shape the executor refuses.
        (
            |p| {
                p.governed = true;
                p.executor = "docker".into();
            },
            "governor-container-nesting-unproven",
        ),
        (
            |p| {
                p.governed = true;
                p.network = "egress".into();
            },
            "governor-container-network-unproven",
        ),
        (
            |p| {
                p.governed = true;
                p.network = "host".into();
            },
            "governor-container-network-unproven",
        ),
        (
            |p| {
                p.governed = true;
                p.network = "re-gateway".into();
            },
            "governor-container-network-unproven",
        ),
        (
            |p| {
                p.executor = "docker".into();
                p.seccomp = SeccompPolicy {
                    kind: "unconfined".into(),
                    sha256: None,
                };
            },
            "seccomp-executor-unproven",
        ),
        (
            |p| {
                p.network = "egress".into();
                p.seccomp = SeccompPolicy {
                    kind: "unconfined".into(),
                    sha256: None,
                };
            },
            "seccomp-network-unproven",
        ),
        (
            |p| {
                p.devices = vec![farmd::executor::DeviceGrant {
                    path: "/dev/kvm".into(),
                    access: "rw".into(),
                }];
                p.seccomp = SeccompPolicy {
                    kind: "unconfined".into(),
                    sha256: None,
                };
            },
            "seccomp-device-unproven",
        ),
        (
            |p| {
                p.seccomp = SeccompPolicy {
                    kind: "profile".into(),
                    sha256: Some("ab".repeat(32)),
                }
            },
            "seccomp-unproven",
        ),
        (
            |p| {
                p.executor = "docker".into();
                p.unmask_proc = true;
            },
            "unmask-executor-unproven",
        ),
        (
            |p| {
                p.network = "egress".into();
                p.unmask_proc = true;
            },
            "unmask-network-unproven",
        ),
        (
            |p| {
                p.network = "re-gateway".into();
                p.unmask_proc = true;
            },
            "unmask-network-unproven",
        ),
        (
            |p| {
                p.devices = vec![farmd::executor::DeviceGrant {
                    path: "/dev/kvm".into(),
                    access: "rw".into(),
                }];
                p.unmask_proc = true;
            },
            "unmask-device-unproven",
        ),
        (
            |p| {
                p.executor = "docker".into();
                p.systempaths_unconfined = true;
            },
            "systempaths-executor-unproven",
        ),
        (
            |p| {
                p.network = "egress".into();
                p.systempaths_unconfined = true;
            },
            "systempaths-network-unproven",
        ),
        (
            |p| {
                p.network = "re-gateway".into();
                p.systempaths_unconfined = true;
            },
            "systempaths-network-unproven",
        ),
        (
            |p| {
                p.devices = vec![farmd::executor::DeviceGrant {
                    path: "/dev/kvm".into(),
                    access: "rw".into(),
                }];
                p.systempaths_unconfined = true;
            },
            "systempaths-device-unproven",
        ),
        (|p| p.sandbox_version = 1, "bad-manifest"),
        (|p| p.sandbox_version = 2, "bad-manifest"),
        (|p| p.sandbox_version = 3, "bad-manifest"),
        (|p| p.sandbox_version = 4, "bad-manifest"),
        (|p| p.sandbox_version = 5, "bad-manifest"),
        (
            |p| {
                p.governed = true;
                p.identity = Some(farmd::executor::Identity {
                    size: 65_536,
                    uid: 0,
                    gid: 0,
                });
                p.systempaths_unconfined = true;
            },
            "systempaths-identity-unproven",
        ),
        (
            |p| {
                p.governed = true;
                p.delegated_cgroup = true;
            },
            "delegated-cgroup-combination-unproven",
        ),
        (
            |p| {
                p.delegated_cgroup = true;
                p.seccomp.kind = "unconfined".into();
                p.systempaths_unconfined = true;
            },
            "delegated-cgroup-ungoverned-unproven",
        ),
        // The limits policy keeps the executor's names here too: a
        // manifest mustn't hash an uncapped shape plan refuses.
        (|p| p.limits = "partial".into(), "limits-not-allowlisted"),
        (
            |p| {
                p.limits = "wall-timeout-only".into();
                p.executor = "docker".into();
            },
            "limits-executor-unproven",
        ),
        (
            |p| {
                p.limits = "wall-timeout-only".into();
                p.network = "egress".into();
            },
            "limits-network-unproven",
        ),
        (
            |p| {
                p.limits = "wall-timeout-only".into();
                p.network = "re-gateway".into();
            },
            "limits-network-unproven",
        ),
        (
            |p| {
                p.limits = "wall-timeout-only".into();
                p.governed = true;
            },
            "limits-governed-refused",
        ),
        (
            |p| {
                p.limits = "wall-timeout-only".into();
                p.devices = vec![farmd::executor::DeviceGrant {
                    path: "/dev/kvm".into(),
                    access: "rw".into(),
                }];
            },
            "limits-device-unproven",
        ),
        (
            |p| {
                p.limits = "wall-timeout-only".into();
                p.seccomp.kind = "unconfined".into();
            },
            "limits-widening-unproven",
        ),
        (|p| p.sandbox_version = 6, "bad-manifest"),
        (|p| p.sandbox_version = 7, "bad-manifest"),
        (|p| p.sandbox_version = 8, "bad-manifest"),
        (|p| p.sandbox_version = 9, "bad-manifest"),
        (|p| p.sandbox_version = 11, "bad-manifest"),
        (
            |p| p.schema = "farmd/profile-manifest/v6".into(),
            "bad-manifest",
        ),
    ] {
        let mut p = profile();
        f(&mut p);
        let e = p.fingerprint().unwrap_err();
        assert!(e.starts_with(why), "{why}: {e}");
    }
    // The governed shape the executor does run still hashes, and
    // apart from the ungoverned one.
    let mut p = profile();
    p.governed = true;
    assert_ne!(p.fingerprint().unwrap(), profile().fingerprint().unwrap());
    // An empty mount narrows neither the network nor the governor,
    // so the governed, network-none shape hashes with one, apart
    // from both the governed default and the ungoverned mount.
    let mut q = p.clone();
    q.empty_mounts = vec!["/test".into()];
    assert_ne!(q.fingerprint().unwrap(), p.fingerprint().unwrap());
    let mut r = profile();
    r.empty_mounts = vec!["/test".into()];
    assert_ne!(q.fingerprint().unwrap(), r.fingerprint().unwrap());
    // No serde default lets an old record hash under the new scheme.
    let mut v: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&profile()).unwrap()).unwrap();
    for field in [
        "devices",
        "capabilities",
        "identity",
        "build_mount",
        "empty_mounts",
        "writable_rootfs",
        "governed",
        "seccomp",
    ] {
        let mut old = v.clone();
        old.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<ProfileManifest>(old).is_err(),
            "{field} optional"
        );
    }
    v["privileged"] = true.into();
    assert!(serde_json::from_value::<ProfileManifest>(v).is_err());
    let mut j = job();
    j.inputs[0].mount = "/checkout/data".into(); // nested under /checkout
    assert!(j.hash().is_err());
    // Inputs land only where the sandbox expects them: no system tree,
    // cache, or output root is shadowed by submitter content.
    for mount in [
        "/usr", "/etc", "/proc", "/sys", "/dev", "/work", "/cache", "/inputs",
    ] {
        let mut j = job();
        j.inputs[0].mount = mount.into();
        assert!(j.hash().is_err(), "{mount}");
    }
    // A file and its own child cannot both be declared outputs.
    let mut j = job();
    j.outputs[0].path = "out/model.bin/child".into();
    assert!(j.hash().is_err());
    let mut j = job();
    j.inputs[0].commit = Some("a".repeat(40)); // content with a commit
    assert!(j.hash().is_err());
    // Result must partition declarations, honour ceilings and required
    // outputs on success, and store large outputs in the CAS.
    let mut r = result();
    r.missing.push("out/report.txt".into());
    assert!(r.hash(&job()).is_err());
    let mut r = result();
    r.outputs.retain(|o| o.path != "out/model.bin");
    r.missing.push("out/model.bin".into());
    assert!(r.hash(&job()).is_err(), "required missing on exit 0");
    r.exit_code = 1;
    assert!(r.hash(&job()).is_ok(), "a failure may produce nothing");
    let mut r = result();
    r.outputs[1].bytes = (1 << 30) + 1;
    assert!(r.hash(&job()).is_err());
    let mut r = result();
    r.outputs[1].storage = StorageRef {
        kind: "inline".into(),
        manifest_sha256: None,
    };
    assert!(r.hash(&job()).is_err());
}

fn policy(replicas: u64, quorum: u64) -> VerificationPolicy {
    VerificationPolicy {
        replicas,
        quorum,
        distinct_hosts: false,
        serve_failures: false,
    }
}
fn obs(worker: &str, host: &str, vote: Option<&str>) -> Observation {
    Observation {
        by: Evidence {
            worker: worker.into(),
            host: host.into(),
        },
        result_sha256: vote.map(|v| v.repeat(32)),
    }
}

#[test]
fn quorum_allows_non_votes_never_dissent() {
    let p = policy(3, 2);
    assert_eq!(
        assess_quorum(&job(), &p, &[obs("w1", "h1", Some("aa"))]).unwrap(),
        Quorum::Pending { agreeing: 1 }
    );
    // A timeout spends budget without voting; two agreeing still verify.
    let seen = [
        obs("w1", "h1", Some("aa")),
        obs("w2", "h2", None),
        obs("w3", "h3", Some("aa")),
    ];
    assert!(matches!(assess_quorum(&job(), &p, &seen).unwrap(),
                     Quorum::Verified { evidence, .. } if evidence.len() == 2));
    // A 2-1 majority of a nondeterministic job is a conflict, not a win.
    let seen = [
        obs("w1", "h1", Some("aa")),
        obs("w2", "h2", Some("aa")),
        obs("w3", "h3", Some("bb")),
    ];
    assert!(matches!(assess_quorum(&job(), &p, &seen).unwrap(),
                     Quorum::Conflict { digests } if digests.len() == 2));
    let seen = [
        obs("w1", "h1", Some("aa")),
        obs("w2", "h2", None),
        obs("w3", "h3", None),
    ];
    assert_eq!(
        assess_quorum(&job(), &p, &seen).unwrap(),
        Quorum::Exhausted { agreeing: 1 }
    );
    // One worker cannot be two replicas, and budget is a bound.
    assert!(assess_quorum(
        &job(),
        &p,
        &[obs("w1", "h1", Some("aa")), obs("w1", "h1", Some("aa"))]
    )
    .is_err());
    assert!(assess_quorum(
        &job(),
        &policy(1, 1),
        &[obs("w1", "h1", Some("aa")), obs("w2", "h2", Some("aa"))]
    )
    .is_err());
    // Distinct hosts: two workers on one asserted host count once.
    let mut p = policy(3, 2);
    p.distinct_hosts = true;
    let seen = [obs("w1", "h1", Some("aa")), obs("w2", "h1", Some("aa"))];
    assert_eq!(
        assess_quorum(&job(), &p, &seen).unwrap(),
        Quorum::Pending { agreeing: 1 }
    );
    assert!(policy(2, 3).validate().is_err());
    let mut p = policy(1, 1);
    p.serve_failures = true;
    assert!(
        p.validate().is_err(),
        "one flaky failure must not poison a commit"
    );
}

fn entry(evidence: Vec<Evidence>) -> CacheEntry {
    CacheEntry {
        action_sha256: job().hash().unwrap(),
        submitter: "alice".into(),
        result_sha256: result().hash(&job()).unwrap(),
        result: result(),
        evidence,
        log_sha256: Some("88".repeat(32)),
        expires_ms: Some(10_000),
    }
}
fn ev(w: &str, h: &str) -> Evidence {
    Evidence {
        worker: w.into(),
        host: h.into(),
    }
}

#[test]
fn cache_hit_is_network_off_verified_and_owned() {
    let e = entry(vec![ev("w1", "h1"), ev("w2", "h1")]);
    assert!(cache_hit(&job(), "alice", &policy(2, 2), &e, 9_999).is_ok());
    // A store fetch runs the same index check: knowing the hash gives
    // another submitter no read, and an inline output is not in the store.
    let read = |who, path| {
        farmd::host_store::AuthorisedRead::for_cache_hit(
            &job(),
            who,
            &policy(2, 2),
            &e,
            path,
            9_999,
        )
    };
    assert_eq!(
        read("alice", "out/model.bin").unwrap().object().bytes(),
        4096
    );
    assert!(read("bob", "out/model.bin")
        .unwrap_err()
        .starts_with("cache-submitter:"));
    assert!(read("alice", "out/report.txt")
        .unwrap_err()
        .starts_with("host-store-not-large:"));
    // Network-off is the whole ballgame, named for each other mode.
    for mode in ["egress", "host"] {
        let mut j = job();
        j.network = mode.into();
        let mut e = e.clone();
        e.action_sha256 = j.hash().unwrap();
        assert!(cache_hit(&j, "alice", &policy(2, 2), &e, 0)
            .unwrap_err()
            .starts_with("cache-network-not-none"));
    }
    assert!(cache_hit(&job(), "bob", &policy(2, 2), &e, 0)
        .unwrap_err()
        .starts_with("cache-submitter"));
    assert!(cache_hit(&job(), "alice", &policy(2, 2), &e, 10_000)
        .unwrap_err()
        .starts_with("cache-expired"));
    // Proof is topped up, never assumed: stricter quorum, distinct hosts.
    assert!(cache_hit(&job(), "alice", &policy(3, 3), &e, 0)
        .unwrap_err()
        .starts_with("cache-unverified"));
    let mut p = policy(2, 2);
    p.distinct_hosts = true;
    assert!(cache_hit(&job(), "alice", &p, &e, 0)
        .unwrap_err()
        .starts_with("cache-unverified"));
    let mut bad = e.clone();
    bad.result.outputs[0].bytes = 13;
    assert!(cache_hit(&job(), "alice", &policy(2, 2), &bad, 0)
        .unwrap_err()
        .starts_with("cache-result-mismatch"));
    // Failures: only when the policy asks, which needs agreement.
    let mut f = e.clone();
    f.result.exit_code = 1;
    f.result_sha256 = f.result.hash(&job()).unwrap();
    assert!(cache_hit(&job(), "alice", &policy(2, 2), &f, 0)
        .unwrap_err()
        .starts_with("cache-failure-not-served"));
    let mut p = policy(2, 2);
    p.serve_failures = true;
    assert!(cache_hit(&job(), "alice", &p, &f, 0).is_ok());
}

fn cached_profile() -> ProfileManifest {
    let mut p = profile();
    for (key, value) in [
        ("RUSTC_WRAPPER", "/usr/bin/kache"),
        ("KACHE_RUSTC_PATH_NORMALIZE", "0"),
        ("KACHE_CC_PATH_NORMALIZE", "0"),
        ("KACHE_BUILD_SCRIPT_CACHE", "0"),
        ("KACHE_CACHE_DIR", "/cache/kache"),
        ("KACHE_CONFIG", "/cache/kache/kache.toml"),
        ("KACHE_RUNTIME_DIR", "/cache/kache/run"),
        ("CARGO_TARGET_DIR", "/cache/target"),
    ] {
        p.env.push(EnvVar {
            key: key.into(),
            value: value.into(),
        });
    }
    p.mode = RunMode {
        kind: "cached".into(),
        kache: Some(KacheStore {
            id: "shared-a".into(),
            mount: "/cache/kache".into(),
            daemon_unit: "kache-engine.service".into(),
        }),
        target: Some(TargetCache {
            mount: "/cache/target".into(),
            max_bytes: 50 << 30,
        }),
        gateway: None,
    };
    p
}

fn target_only_profile() -> ProfileManifest {
    let mut p = cached_profile();
    p.mode.kache = None;
    p.env
        .retain(|e| !e.key.starts_with("KACHE_") && e.key != "RUSTC_WRAPPER");
    p
}

fn kache_only_profile() -> ProfileManifest {
    let mut p = cached_profile();
    p.mode.target = None;
    p.env
        .iter_mut()
        .find(|e| e.key == "CARGO_TARGET_DIR")
        .unwrap()
        .value = "/work/target".into();
    p
}

fn receipt_env(kache: bool, target_dir: &str) -> Vec<EnvVar> {
    let mut env = vec![
        ("CARGO_TARGET_DIR", target_dir),
        ("CARGO_INCREMENTAL", "0"),
        ("RUSTFLAGS", "-C debuginfo=2"),
    ];
    if kache {
        env.extend([
            ("RUSTC_WRAPPER", "/usr/bin/kache"),
            ("KACHE_CACHE_DIR", "/cache/kache"),
            ("KACHE_CONFIG", "/cache/kache/kache.toml"),
            ("KACHE_RUNTIME_DIR", "/cache/kache/run"),
            ("KACHE_RUSTC_PATH_NORMALIZE", "0"),
            ("KACHE_CC_PATH_NORMALIZE", "0"),
            ("KACHE_BUILD_SCRIPT_CACHE", "0"),
        ]);
    }
    env.into_iter()
        .map(|(key, value)| EnvVar {
            key: key.into(),
            value: value.into(),
        })
        .collect()
}

fn warm_receipt() -> CacheReceipt {
    CacheReceipt {
        schema: CACHE_RECEIPT_SCHEMA.into(),
        mode: "cached".into(),
        target: Some(TargetProvenance {
            id: "slot-a-target".into(),
            origin: "slot".into(),
            owner_before: "slot-a".into(),
            job_owner: "worker-1".into(),
            lease_id: "lease-7".into(),
            handoff: "quiesced".into(),
            marker_mode: "kache".into(),
            repository: "repo-a".into(),
            checkout: "quiesced".into(),
            target_state: "retained".into(),
            commit: "a".repeat(40),
            previous_commit: Some("c".repeat(40)),
        }),
        target_unused_reason: None,
        kache: Some(KacheProvenance {
            store_id: "shared-a".into(),
            daemon_unit: "kache-engine.service".into(),
            identity_basis: "fd+env".into(),
            same_filesystem_basis: "mount-source".into(),
        }),
        kache_unused_reason: None,
        cargo_version: "cargo 1.97.1".into(),
        rustc_version: "rustc 1.97.1".into(),
        kache_version: Some("kache 0.4.0".into()),
        flags: vec![
            "--locked".into(),
            "--offline".into(),
            "-p".into(),
            "farmd".into(),
        ],
        env: receipt_env(true, "/cache/target"),
    }
}

fn target_only_receipt() -> CacheReceipt {
    let mut r = warm_receipt();
    r.kache = None;
    r.kache_version = None;
    r.kache_unused_reason = Some("profile-target-only".into());
    r.target.as_mut().unwrap().marker_mode = "plain".into();
    r.env = receipt_env(false, "/cache/target");
    r
}

fn kache_only_receipt() -> CacheReceipt {
    let mut r = warm_receipt();
    r.target = None;
    r.target_unused_reason = Some("profile-kache-only".into());
    r.env = receipt_env(true, "/work/target");
    r
}

fn buck_profile() -> ProfileManifest {
    let mut p = profile();
    p.network = "re-gateway".into();
    p.mode = RunMode {
        kind: "buck-re".into(),
        kache: None,
        target: None,
        gateway: Some(BuckReGateway {
            id: "re-a".into(),
            destinations: vec!["cas.example:443".into(), "[2001:db8::1]:8443".into()],
            ca_sha256: "ab".repeat(32),
        }),
    };
    p
}

fn mode_job(p: &ProfileManifest) -> JobManifest {
    let mut j = job();
    j.profile_fingerprint = p.fingerprint().unwrap();
    j.network = p.network.clone();
    j.mode = p.mode.kind.clone();
    j
}

#[test]
fn warm_caches_earn_full_ci_credit_without_claiming_reproducibility() {
    // Both halves, and either half alone, count exactly as the
    // hermetic run does. Hermetic isn't required for ordinary CI.
    for (p, r, holes) in [
        (cached_profile(), warm_receipt(), vec!["target", "kache"]),
        (target_only_profile(), target_only_receipt(), vec!["target"]),
        (kache_only_profile(), kache_only_receipt(), vec!["kache"]),
    ] {
        let j = mode_job(&p);
        assert_eq!(r.holes(), holes);
        r.check_profile(&p).unwrap();
        assert_eq!(
            j.earns_full_ci_credit(Some(&r)).unwrap(),
            job().earns_full_ci_credit(None).unwrap(),
            "{holes:?} counts as the hermetic run does"
        );
        assert!(j.earns_full_ci_credit(Some(&r)).unwrap());
        assert_eq!(j.credit().unwrap(), ResultCredit::NonHermeticCached);
        // The receipt isn't optional decoration on the way to credit.
        assert!(j
            .earns_full_ci_credit(None)
            .unwrap_err()
            .starts_with("cache-receipt-missing"));
        assert!(!j.cacheable(), "a warm result is never served onward");
    }
    let j = mode_job(&cached_profile());
    assert_ne!(j.hash().unwrap(), job().hash().unwrap(), "mode is keyed");
    let mut e = entry(vec![ev("w1", "h1"), ev("w2", "h2")]);
    e.action_sha256 = j.hash().unwrap();
    assert!(cache_hit(&j, "alice", &policy(2, 2), &e, 0)
        .unwrap_err()
        .starts_with("cache-cached"));
    // Agreement through one shared store is one answer, not
    // verification. That bounds what replicas prove, not the green.
    let seen = [obs("w1", "h1", Some("aa")), obs("w2", "h2", Some("aa"))];
    assert!(assess_quorum(&j, &policy(2, 2), &seen)
        .unwrap_err()
        .starts_with("quorum-not-reproducible"));
    // A plain fallback under a both-halves profile still counts, with
    // the named reason, because actual use may be narrower than
    // permission.
    let mut r = target_only_receipt();
    r.kache_unused_reason = Some("daemon-inactive".into());
    r.check_profile(&cached_profile()).unwrap();
    assert!(j.earns_full_ci_credit(Some(&r)).unwrap());
    // A wrapped target whose store is down pokes neither hole. That's
    // a plain run under a cached profile, it says so, and it counts:
    // refusing it would punish the only honest fallback cargo has.
    let mut r = target_only_receipt();
    r.mode = "plain-fallback".into();
    r.target = None;
    r.target_unused_reason = Some("wrapped-target-store-down".into());
    r.kache_unused_reason = Some("daemon-inactive".into());
    r.env = receipt_env(false, "/work/target");
    assert!(r.holes().is_empty());
    r.check_profile(&cached_profile()).unwrap();
    assert!(j.earns_full_ci_credit(Some(&r)).unwrap());
    let mut bad = r.clone();
    bad.mode = "cached".into();
    assert!(bad
        .validate(&j)
        .unwrap_err()
        .starts_with("cache-receipt-mode"));
    assert_eq!(job().credit().unwrap(), ResultCredit::Reproducible);
    assert!(job()
        .earns_full_ci_credit(Some(&warm_receipt()))
        .unwrap_err()
        .starts_with("cache-receipt-unexpected"));
    let mut j = job();
    j.network = "egress".into();
    assert_eq!(j.credit().unwrap(), ResultCredit::UndeclaredNetwork);
    assert!(!j.earns_full_ci_credit(None).unwrap());
    assert!(assess_quorum(&j, &policy(1, 1), &seen[..1])
        .unwrap_err()
        .starts_with("quorum-not-reproducible"));
}

#[test]
fn cache_receipt_carries_the_assumptions_and_refuses_the_rest() {
    let j = mode_job(&cached_profile());
    let r = warm_receipt();
    // The ledger row keeps every assumption the credit was granted
    // under, under its own schema. ResultManifest doesn't grow the
    // field, so nothing here can move a hash replicas vote on.
    let wire = serde_json::to_value(&r).unwrap();
    assert_eq!(wire["schema"], CACHE_RECEIPT_SCHEMA);
    assert_eq!(wire["mode"], "cached");
    assert_eq!(wire["target"]["id"], "slot-a-target");
    assert_eq!(wire["target"]["owner_before"], "slot-a");
    assert_eq!(wire["target"]["job_owner"], "worker-1");
    assert_eq!(wire["target"]["lease_id"], "lease-7");
    assert_eq!(wire["kache"]["store_id"], "shared-a");
    assert_eq!(wire["kache"]["identity_basis"], "fd+env");
    assert_eq!(wire["cargo_version"], "cargo 1.97.1");
    assert_eq!(wire["kache_version"], "kache 0.4.0");
    assert_eq!(wire["rustc_version"], "rustc 1.97.1");
    assert_eq!(wire["flags"][0], "--locked");
    assert!(wire["env"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["key"] == "CARGO_TARGET_DIR" && e["value"] == "/cache/target"));
    assert_eq!(serde_json::from_value::<CacheReceipt>(wire).unwrap(), r);
    let mut wire = serde_json::to_value(&r).unwrap();
    wire["host_path"] = "/home/someone/kache".into();
    assert!(
        serde_json::from_value::<CacheReceipt>(wire).is_err(),
        "no field can smuggle a host path into the row"
    );

    let err = |r: &CacheReceipt| r.validate(&j).unwrap_err();
    // Neither hole has to be labelled plain, and each absent half
    // still owes its closed reason.
    let mut bad = warm_receipt();
    bad.target = None;
    bad.kache = None;
    bad.kache_version = None;
    bad.kache_unused_reason = Some("daemon-inactive".into());
    assert!(err(&bad).starts_with("cache-receipt-mode"));
    bad.mode = "plain-fallback".into();
    assert!(err(&bad).starts_with("cache-receipt-target"));
    let mut bad = kache_only_receipt();
    bad.target_unused_reason = Some("wrapped-target-store-down".into());
    assert!(
        err(&bad).starts_with("cache-receipt-target"),
        "the store can't be both down and answering"
    );
    // Versions for exactly the tools that ran, and a closed reason
    // where kache didn't.
    for f in [
        (|r: &mut CacheReceipt| r.kache_version = None) as fn(&mut CacheReceipt),
        |r| r.cargo_version.clear(),
        |r| r.rustc_version = "rustc\n1.97".into(),
        |r| r.kache_unused_reason = Some("daemon-inactive".into()),
    ] {
        let mut bad = warm_receipt();
        f(&mut bad);
        assert!(err(&bad).starts_with("cache-receipt-toolchain"));
    }
    let mut bad = target_only_receipt();
    bad.kache_unused_reason = Some("custody-mismatch-but-we-ran-anyway".into());
    assert!(err(&bad).starts_with("cache-receipt-toolchain"));
    // A prefix rule would admit the registry token; the allowlist
    // doesn't, and neither do secret-shaped flags.
    let mut bad = warm_receipt();
    bad.env.push(EnvVar {
        key: "CARGO_REGISTRY_TOKEN".into(),
        value: "hunter2".into(),
    });
    assert!(err(&bad).starts_with("cache-receipt-env"));
    let mut bad = warm_receipt();
    bad.flags.push("--registry-token=hunter2".into());
    assert!(err(&bad).starts_with("cache-receipt-env"));
    // The one control character a real value holds still passes.
    let mut good = warm_receipt();
    good.env.push(EnvVar {
        key: "CARGO_ENCODED_RUSTFLAGS".into(),
        value: "-C\u{1f}debuginfo=2".into(),
    });
    good.validate(&j).unwrap();
    // Values are judged as well as keys. The allowlist stops the
    // registry token's name; these are the ways its value, or a host
    // path, would otherwise ride into a row that gets copied under an
    // allowed name instead.
    for (key, value) in [
        ("RUSTFLAGS", "--cfg token=hunter2 -L /home/someone/private"),
        ("RUSTFLAGS", "-L /home/someone/private"),
        ("RUSTFLAGS", "-C linker=/data/users/someone/ld"),
        ("RUSTFLAGS", "-L $HOME/private"),
        ("RUSTFLAGS", "-L ~/private"),
        ("RUSTFLAGS", "-L /work/../../home/someone"),
        ("RUSTFLAGS", "--index https://user:hunter2@example.invalid/"),
        ("CFLAGS", "-I/home/someone/include"),
        ("CFLAGS", "-isystem/home/someone/include"),
        ("CFLAGS", "-DAUTH=hunter2"),
        ("RUSTFLAGS", "-L/home/someone/private"),
        ("RUSTFLAGS", "-C link-arg=-Wl,-rpath,/home/someone/lib"),
        ("CARGO_ENCODED_RUSTFLAGS", "-L\u{1f}/home/someone/private"),
        ("LDFLAGS", "-Wl,-rpath,/home/someone/lib"),
        ("CC", "/home/someone/private/cc"),
        ("CC", "sccache clang"),
        ("CC", "sccache"),
        ("CXX", "/usr/bin/ccache"),
        ("CXX", "./g++"),
        ("CARGO_BUILD_TARGET", "/home/someone/target.json"),
        ("CARGO_INCREMENTAL", "maybe"),
        ("SOURCE_DATE_EPOCH", "/home/someone"),
        ("RUSTC_WRAPPER", "/home/someone/kache"),
        ("RUSTC_WRAPPER", "/root/kache"),
    ] {
        let mut bad = warm_receipt();
        match bad.env.iter_mut().find(|e| e.key == key) {
            Some(e) => e.value = value.into(),
            None => bad.env.push(EnvVar {
                key: key.into(),
                value: value.into(),
            }),
        }
        assert!(err(&bad).starts_with("cache-receipt-env"), "{key}={value}");
        assert!(
            j.earns_full_ci_credit(Some(&bad)).is_err(),
            "{key}={value} earns nothing"
        );
    }
    for flag in [
        "--sysroot=/home/someone/private",
        "--auth=hunter2",
        "@/home/someone/args",
        "--manifest-path=/Users/someone/Cargo.toml",
    ] {
        let mut bad = warm_receipt();
        bad.flags.push(flag.into());
        assert!(err(&bad).starts_with("cache-receipt-env"), "{flag}");
    }
    for f in [
        (|r: &mut CacheReceipt| r.cargo_version = "cargo 1.97.1 token=hunter2".into())
            as fn(&mut CacheReceipt),
        |r| r.rustc_version = "rustc /home/someone/rustc".into(),
        |r| r.kache_version = Some("kache hunter2".into()),
    ] {
        let mut bad = warm_receipt();
        f(&mut bad);
        assert!(err(&bad).starts_with("cache-receipt-toolchain"));
    }
    // Ordinary container values still pass: image tools, the mounts a
    // job actually gets, a relative include, and a feature that merely
    // happens to be called auth.
    let mut good = warm_receipt();
    good.cargo_version = "cargo 1.97.1 (c980f4866 2026-06-30)".into();
    good.rustc_version = "rustc 1.97.1 (8bab26f4f 2026-07-14)".into();
    good.flags.push("--features=auth,cli".into());
    good.env
        .iter_mut()
        .find(|e| e.key == "RUSTFLAGS")
        .unwrap()
        .value =
        "-C debuginfo=2 -L /usr/lib -C linker=/usr/bin/ld --remap-path-prefix=/checkout=/work/src"
            .into();
    for (key, value) in [
        ("CC", "/usr/bin/clang"),
        ("CXX", "g++"),
        (
            "CFLAGS",
            "-O2 -I/checkout/include -Isrc/include -isystem/usr/include",
        ),
        ("LDFLAGS", "-Wl,-rpath,/work/lib"),
        ("CARGO_BUILD_TARGET", "x86_64-unknown-linux-gnu"),
        ("SOURCE_DATE_EPOCH", "1700000000"),
    ] {
        good.env.push(EnvVar {
            key: key.into(),
            value: value.into(),
        });
    }
    good.validate(&j).unwrap();
    // Marker disagreements are stale answers in both directions.
    let mut bad = warm_receipt();
    bad.target.as_mut().unwrap().marker_mode = "plain".into();
    assert!(err(&bad).starts_with("cache-receipt-marker"));
    let mut bad = target_only_receipt();
    bad.target.as_mut().unwrap().marker_mode = "kache".into();
    assert!(err(&bad).starts_with("cache-receipt-marker"));
    // Provenance stays logical and leased, and identity stays the
    // doctor's vocabulary rather than a self-asserted yes.
    for (name, f) in [
        (
            "cache-receipt-target",
            (|r: &mut CacheReceipt| r.target.as_mut().unwrap().lease_id.clear())
                as fn(&mut CacheReceipt),
        ),
        ("cache-receipt-target", |r| {
            r.target.as_mut().unwrap().id = "/home/someone/target".into()
        }),
        ("cache-receipt-target", |r| {
            r.target.as_mut().unwrap().handoff = "farmd-root".into()
        }),
        ("cache-receipt-kache", |r| {
            r.kache.as_mut().unwrap().identity_basis = "profile-says-so".into()
        }),
        ("cache-receipt-kache", |r| {
            r.kache.as_mut().unwrap().same_filesystem_basis = "st-dev".into()
        }),
        ("cache-receipt-env", |r| {
            r.env
                .iter_mut()
                .find(|e| e.key == "KACHE_BUILD_SCRIPT_CACHE")
                .unwrap()
                .value = "1".into()
        }),
        ("cache-receipt-env", |r| {
            r.env
                .iter_mut()
                .find(|e| e.key == "RUSTC_WRAPPER")
                .unwrap()
                .value = "/cache/kache/kache".into()
        }),
    ] {
        let mut bad = warm_receipt();
        f(&mut bad);
        assert!(err(&bad).starts_with(name), "{name}");
    }
    // A plain fallback can't keep the wrapper, and a fresh target
    // can't quietly persist under /cache.
    let mut bad = target_only_receipt();
    bad.env.push(EnvVar {
        key: "RUSTC_WRAPPER".into(),
        value: "/usr/bin/kache".into(),
    });
    assert!(err(&bad).starts_with("cache-receipt-env"));
    let mut bad = kache_only_receipt();
    bad.env
        .iter_mut()
        .find(|e| e.key == "CARGO_TARGET_DIR")
        .unwrap()
        .value = "/cache/target".into();
    assert!(err(&bad).starts_with("cache-receipt-target-dir"));
    // The worker's half: use may be narrower than permission, never
    // wider, and the store named is the store the profile named.
    assert!(warm_receipt()
        .check_profile(&target_only_profile())
        .unwrap_err()
        .starts_with("cache-receipt-profile"));
    assert!(warm_receipt()
        .check_profile(&kache_only_profile())
        .unwrap_err()
        .starts_with("cache-receipt-profile"));
    let mut bad = warm_receipt();
    bad.kache.as_mut().unwrap().store_id = "shared-b".into();
    assert!(bad
        .check_profile(&cached_profile())
        .unwrap_err()
        .starts_with("cache-receipt-profile"));
    // The worker's half is the check before the receipt leaves the
    // box, so it runs the internal consistency itself rather than
    // trusting a caller to remember a second call.
    let mut bad = warm_receipt();
    bad.schema = "junk".into();
    assert!(bad
        .check_profile(&cached_profile())
        .unwrap_err()
        .starts_with("cache-receipt-mode"));
    let mut bad = warm_receipt();
    bad.mode = "plain-fallback".into();
    bad.target_unused_reason = Some("lease-unavailable".into());
    bad.kache_unused_reason = Some("daemon-inactive".into());
    bad.cargo_version.clear();
    assert!(bad.check_profile(&cached_profile()).is_err());
    // A store the profile configures wasn't "not configured", and a
    // target-only profile already has its own reason, so no worker
    // could legitimately emit that one at all.
    let mut bad = target_only_receipt();
    bad.kache_unused_reason = Some("not-configured".into());
    assert!(err(&bad).starts_with("cache-receipt-toolchain"));
    assert!(bad.check_profile(&cached_profile()).is_err());
    assert!(bad.check_profile(&target_only_profile()).is_err());
}

#[test]
fn a_target_receipt_tells_one_pair_story() {
    let j = mode_job(&cached_profile());
    // Every shape the lease can actually hand a job: a cold pair, a
    // reused one (retained, or empty after its ceiling discarded the
    // target), a reflink reserve, and the quiesced slot pair the
    // fixture already carries. All count the same for ordinary CI.
    let shapes = [
        ("farmd", "farmd-root", "cold-clone", "empty", None),
        (
            "farmd",
            "farmd-root",
            "reused-in-place",
            "retained",
            Some("c".repeat(40)),
        ),
        (
            "farmd",
            "farmd-root",
            "reused-in-place",
            "empty",
            Some("c".repeat(40)),
        ),
        (
            "farmd",
            "reflink-snapshot",
            "reflink-snapshot",
            "retained",
            Some("c".repeat(40)),
        ),
        (
            "slot",
            "quiesced",
            "quiesced",
            "retained",
            Some("c".repeat(40)),
        ),
        // A rerun names its own commit as the previous one.
        (
            "farmd",
            "farmd-root",
            "reused-in-place",
            "retained",
            Some("a".repeat(40)),
        ),
    ];
    for (origin, handoff, checkout, state, previous) in &shapes {
        let mut r = warm_receipt();
        let t = r.target.as_mut().unwrap();
        t.origin = (*origin).into();
        t.handoff = (*handoff).into();
        t.checkout = (*checkout).into();
        t.target_state = (*state).into();
        t.previous_commit = previous.clone();
        assert!(
            j.earns_full_ci_credit(Some(&r)).unwrap(),
            "{checkout}/{state}"
        );
    }
    // The rejected shape can't be recorded as a cached run at all:
    // a retained target under a fresh clone measured at 97% of plain,
    // and crediting it as warm would hide exactly that. The rest are
    // stories no lease can have lived.
    let bad = [
        ("farmd", "farmd-root", "cold-clone", "retained", None),
        (
            "farmd",
            "farmd-root",
            "cold-clone",
            "empty",
            Some("c".repeat(40)),
        ),
        ("farmd", "farmd-root", "reused-in-place", "retained", None),
        (
            "farmd",
            "farmd-root",
            "reflink-snapshot",
            "retained",
            Some("c".repeat(40)),
        ),
        (
            "slot",
            "quiesced",
            "reused-in-place",
            "retained",
            Some("c".repeat(40)),
        ),
        (
            "farmd",
            "farmd-root",
            "reused-in-place",
            "warm",
            Some("c".repeat(40)),
        ),
        (
            "farmd",
            "farmd-root",
            "reused-in-place",
            "retained",
            Some("short".into()),
        ),
    ];
    for (origin, handoff, checkout, state, previous) in &bad {
        let mut r = warm_receipt();
        let t = r.target.as_mut().unwrap();
        t.origin = (*origin).into();
        t.handoff = (*handoff).into();
        t.checkout = (*checkout).into();
        t.target_state = (*state).into();
        t.previous_commit = previous.clone();
        assert!(
            r.validate(&j)
                .unwrap_err()
                .starts_with("cache-receipt-target"),
            "{checkout}/{state} refused"
        );
    }
    // The pair held this job's commit, judged against the job. A
    // receipt copied from another commit, or a target with no git
    // checkout beside it, doesn't ride the row.
    let mut r = warm_receipt();
    r.target.as_mut().unwrap().commit = "d".repeat(40);
    assert!(r
        .validate(&j)
        .unwrap_err()
        .starts_with("cache-receipt-checkout"));
    let mut no_checkout = j.clone();
    no_checkout.inputs.retain(|i| i.mount != "/checkout");
    assert!(warm_receipt()
        .validate(&no_checkout)
        .unwrap_err()
        .starts_with("cache-receipt-checkout"));
    let mut r = warm_receipt();
    r.target.as_mut().unwrap().repository = "../escape".into();
    assert!(r
        .validate(&j)
        .unwrap_err()
        .starts_with("cache-receipt-target"));
}

#[test]
fn kache_store_rules_refuse_by_name() {
    let base = cached_profile().fingerprint().unwrap();
    let err = |p: &ProfileManifest| p.fingerprint().unwrap_err();
    // Every settled off switch, set wrong and omitted.
    for var in KACHE_OFF_VARS {
        let mut p = cached_profile();
        p.env.iter_mut().find(|e| e.key == var).unwrap().value = "1".into();
        assert!(err(&p).starts_with("mode-kache-env"), "{var}=1");
        let mut p = cached_profile();
        p.env.retain(|e| e.key != var);
        assert!(err(&p).starts_with("mode-kache-env"), "{var} omitted");
    }
    for (key, value) in [
        ("KACHE_SURPRISE", "1"),
        ("KACHE_CACHE_DIR", "/root/.cache/kache"), // the default store
        ("KACHE_CONFIG", "/cache/other.toml"),
        ("RUSTC_WRAPPER", "sccache"),
        // The wrapper is image code, never a PATH lookup or a binary a
        // submitter or an earlier job could have planted.
        ("RUSTC_WRAPPER", "kache"),
        ("RUSTC_WRAPPER", "/cache/kache/kache"),
        ("RUSTC_WRAPPER", "/checkout/kache"),
        ("RUSTC_WRAPPER", "/inputs/data/kache"),
        ("RUSTC_WRAPPER", "/work/kache"),
        ("RUSTC_WRAPPER", "/tmp/kache"),
    ] {
        let mut p = cached_profile();
        match p.env.iter_mut().find(|e| e.key == key) {
            Some(e) => e.value = value.into(),
            None => p.env.push(EnvVar {
                key: key.into(),
                value: value.into(),
            }),
        }
        assert!(err(&p).starts_with("mode-kache-env"), "{key}={value}");
    }
    let mut p = cached_profile();
    p.mode.kache.as_mut().unwrap().daemon_unit = "kache-engine".into();
    assert!(err(&p).starts_with("mode-kache-daemon"));
    for mount in ["/kache", "/cache/target", "/cache/target/kache"] {
        let mut p = cached_profile();
        p.mode.kache.as_mut().unwrap().mount = mount.into();
        assert!(err(&p).starts_with("mode-cache-mount"), "{mount}");
    }
    let mut p = cached_profile();
    p.mode.target.as_mut().unwrap().max_bytes = 0;
    assert!(err(&p).starts_with("mode-target:"));
    let mut p = cached_profile();
    p.env
        .iter_mut()
        .find(|e| e.key == "CARGO_TARGET_DIR")
        .unwrap()
        .value = "/work/target".into();
    assert!(err(&p).starts_with("mode-target-env"));
    // Either half alone validates, and each half keeps the checks it
    // had beside the other: the target ceiling and its environment,
    // kache's wrapper and off switches.
    assert!(target_only_profile().fingerprint().is_ok());
    assert!(kache_only_profile().fingerprint().is_ok());
    let mut p = target_only_profile();
    p.mode.target.as_mut().unwrap().max_bytes = 0;
    assert!(err(&p).starts_with("mode-target:"));
    let mut p = target_only_profile();
    p.env.retain(|e| e.key != "CARGO_TARGET_DIR");
    assert!(err(&p).starts_with("mode-target-env"));
    let mut p = target_only_profile();
    p.env.push(EnvVar {
        key: "RUSTC_WRAPPER".into(),
        value: "/usr/bin/kache".into(),
    });
    assert!(err(&p).starts_with("mode-ambient-cache"));
    // A kache-only profile can't leave a persistent target under
    // /cache without declaring it, which was the shape an early
    // either-half draft let through.
    let mut p = kache_only_profile();
    p.env
        .iter_mut()
        .find(|e| e.key == "CARGO_TARGET_DIR")
        .unwrap()
        .value = "/cache/target".into();
    assert!(err(&p).starts_with("mode-target-env"));
    let mut p = kache_only_profile();
    p.env.retain(|e| e.key != "CARGO_TARGET_DIR");
    assert!(p.fingerprint().is_ok(), "the attempt's default is fine");
    let mut p = cached_profile();
    p.mode.target = None;
    p.mode.kache = None;
    assert!(err(&p).starts_with("mode-payload"));
    let mut p = cached_profile();
    p.network = "egress".into();
    assert!(err(&p).starts_with("mode-network"));
    // The old spelling refuses rather than hashing beside the new one.
    let mut p = cached_profile();
    p.mode.kind = "cached-dev".into();
    assert!(err(&p).starts_with("mode-unknown"));
    // A compiler cache smuggled into hermetic env is cached unsaid.
    let mut p = profile();
    p.env.push(EnvVar {
        key: "RUSTC_WRAPPER".into(),
        value: "kache".into(),
    });
    assert!(err(&p).starts_with("mode-ambient-cache"));
    // Cargo spells the compiler, its wrappers, and the target
    // directory several ways, and each unmodelled spelling would let
    // a profile wrap crates or move the target while its mode and
    // receipt say otherwise. The one declared RUSTC_WRAPPER in a
    // cached profile is the only wrapper any profile may name.
    for key in [
        "RUSTC",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTDOC",
        "CARGO_BUILD_RUSTC",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTDOC",
        "CARGO_BUILD_TARGET_DIR",
    ] {
        let value = if key == "CARGO_BUILD_TARGET_DIR" {
            "/cache/target"
        } else {
            "/usr/bin/kache"
        };
        for (name, mut p) in [
            ("hermetic", profile()),
            ("cached", cached_profile()),
            ("target-only", target_only_profile()),
            ("kache-only", kache_only_profile()),
            ("buck-re", buck_profile()),
        ] {
            p.env.push(EnvVar {
                key: key.into(),
                value: value.into(),
            });
            assert!(
                err(&p).starts_with("mode-unmodelled-cargo-env"),
                "{name} {key}"
            );
        }
        // Presence is the refusal, not the value: an empty spelling
        // is still cargo configuration the profile didn't model.
        let mut p = profile();
        p.env.push(EnvVar {
            key: key.into(),
            value: String::new(),
        });
        assert!(err(&p).starts_with("mode-unmodelled-cargo-env"), "{key}=");
        let mut r = warm_receipt();
        r.env.push(EnvVar {
            key: key.into(),
            value: value.into(),
        });
        assert!(
            r.validate(&mode_job(&cached_profile()))
                .unwrap_err()
                .starts_with("cache-receipt-env"),
            "receipt {key}"
        );
    }
    // A C compiler cache is a second store beside the declared one,
    // whichever mode names it.
    for (key, value) in [
        ("CC", "sccache"),
        ("CC", "sccache clang"),
        ("CXX", "/usr/bin/ccache"),
        ("CC", "/usr/bin/kache"),
    ] {
        for (name, mut p) in [
            ("hermetic", profile()),
            ("cached", cached_profile()),
            ("target-only", target_only_profile()),
            ("buck-re", buck_profile()),
        ] {
            p.env.push(EnvVar {
                key: key.into(),
                value: value.into(),
            });
            assert!(
                err(&p).starts_with("mode-ambient-cache"),
                "{name} {key}={value}"
            );
        }
    }
    let mut p = cached_profile();
    p.env.push(EnvVar {
        key: "CC".into(),
        value: "/usr/bin/clang".into(),
    });
    assert!(p.fingerprint().is_ok(), "an ordinary compiler is fine");
    // Store, custody unit, and ceiling are identity.
    for f in [
        (|p: &mut ProfileManifest| p.mode.kache.as_mut().unwrap().id = "shared-b".into())
            as fn(&mut ProfileManifest),
        |p| p.mode.kache.as_mut().unwrap().daemon_unit = "other.service".into(),
        |p| p.mode.target.as_mut().unwrap().max_bytes += 1,
    ] {
        let mut p = cached_profile();
        f(&mut p);
        assert_ne!(p.fingerprint().unwrap(), base);
    }
}

#[test]
fn buck_re_gets_the_gateway_and_no_general_egress() {
    let j = mode_job(&buck_profile());
    assert_eq!(j.credit().unwrap(), ResultCredit::RemoteExecution);
    assert!(!j.cacheable());
    // Remote execution is neither reproducible nor worthless, so the
    // boolean question refuses it by name instead of answering false
    // and letting a caller read that as "doesn't count".
    assert!(j
        .earns_full_ci_credit(None)
        .unwrap_err()
        .starts_with("full-ci-credit-buck-re"));
    let mut e = entry(vec![ev("w1", "h1")]);
    e.action_sha256 = j.hash().unwrap();
    assert!(cache_hit(&j, "alice", &policy(1, 1), &e, 0)
        .unwrap_err()
        .starts_with("cache-buck-re"));
    assert!(
        assess_quorum(&j, &policy(1, 1), &[obs("w1", "h1", Some("aa"))])
            .unwrap_err()
            .starts_with("quorum-not-reproducible")
    );
    let err = |p: &ProfileManifest| p.fingerprint().unwrap_err();
    for network in ["none", "egress", "host"] {
        let mut p = buck_profile();
        p.network = network.into();
        assert!(err(&p).starts_with("mode-network"), "{network}");
        let mut j = mode_job(&buck_profile());
        j.network = network.into();
        assert!(j.hash().unwrap_err().starts_with("mode-network"));
    }
    let mut p = profile();
    p.network = "re-gateway".into();
    assert!(
        err(&p).starts_with("mode-network"),
        "gateway is buck-re only"
    );
    for dest in [
        "*.example:443",
        "https://cas.example:443",
        "user@cas.example:443",
        "cas.example:443/cas",
        "cas.example:0",
        "cas.example:65536",
        "cas.example:0443",
        "cas.example",
        "[not-v6]:443",
    ] {
        let mut p = buck_profile();
        p.mode.gateway.as_mut().unwrap().destinations = vec![dest.into()];
        assert!(err(&p).starts_with("mode-re-gateway"), "{dest}");
    }
    let mut p = buck_profile();
    p.mode.gateway.as_mut().unwrap().destinations.clear();
    assert!(err(&p).starts_with("mode-re-gateway"));
    let mut p = buck_profile();
    let d = p.mode.gateway.as_ref().unwrap().destinations[0].clone();
    p.mode.gateway.as_mut().unwrap().destinations.push(d);
    assert!(err(&p).starts_with("mode-re-gateway"), "duplicate");
    let mut p = buck_profile();
    p.mode.gateway.as_mut().unwrap().ca_sha256 = "pinned".into();
    assert!(err(&p).starts_with("mode-re-gateway"));
    let mut p = buck_profile();
    p.mode.target = cached_profile().mode.target;
    assert!(
        err(&p).starts_with("mode-payload"),
        "no local cache beside RE"
    );
    // Destination order is a set; the destinations themselves are identity.
    let mut p = buck_profile();
    p.mode.gateway.as_mut().unwrap().destinations.reverse();
    assert_eq!(
        p.fingerprint().unwrap(),
        buck_profile().fingerprint().unwrap()
    );
    p.mode.gateway.as_mut().unwrap().destinations[0] = "other.example:443".into();
    assert_ne!(
        p.fingerprint().unwrap(),
        buck_profile().fingerprint().unwrap()
    );
    let mut j = job();
    j.inputs[0].mount = "/cache/target".into();
    assert!(j.hash().is_err(), "/cache is the mode's, never an input");
    let mut j = job();
    j.mode = "fast".into();
    assert!(j.hash().unwrap_err().starts_with("mode-unknown"));
}

#[test]
fn machine_identity_and_credit_refuse() {
    use farmd::executor::MachineShape;
    let shape = MachineShape {
        guest_sha256: "a".repeat(64),
        kernel_sha256: "b".repeat(64),
        platform: "linux/amd64".into(),
        cpus: 16,
        memory_bytes: 1 << 32,
        disk_bytes: 1 << 33,
    };
    let fp = machine_fingerprint(&shape, &["/bin/true".into()]);
    type M = fn(&mut MachineShape);
    let mutations: Vec<M> = vec![
        |m| m.guest_sha256 = "c".repeat(64),
        |m| m.kernel_sha256 = "c".repeat(64),
        |m| m.platform = "linux/arm64".into(),
        |m| m.cpus = 8,
        |m| m.memory_bytes = 1 << 31,
        |m| m.disk_bytes = 1 << 32,
    ];
    for mutate in mutations {
        let mut m = shape.clone();
        mutate(&mut m);
        assert_ne!(machine_fingerprint(&m, &["/bin/true".into()]), fp);
    }
    assert_ne!(machine_fingerprint(&shape, &["/bin/false".into()]), fp);
    assert_eq!(
        (
            machine_invocation(&shape).unwrap().steps,
            machine_invocation(&shape).unwrap().cpus
        ),
        (16, 16)
    );
    assert_eq!(
        (
            machine_invocation(&MachineShape {
                cpus: 64,
                ..shape.clone()
            })
            .unwrap()
            .steps,
            machine_invocation(&MachineShape {
                cpus: 64,
                ..shape.clone()
            })
            .unwrap()
            .cpus
        ),
        (24, 32)
    );
    assert!(machine_invocation(&shape).unwrap().extra_flags.is_empty());
    assert!(machine_invocation(&MachineShape {
        cpus: 7,
        ..shape.clone()
    })
    .is_err());
    assert!(machine_job_fits(
        &shape,
        &ManifestResources {
            cpu_millicores: 99000,
            memory_bytes: 1,
            disk_bytes: 1
        }
    )
    .is_err());
    for (executor, mode, network) in [
        ("machine", "cached", "none"),
        ("machine", "buck-re", "re-gateway"),
        ("machin", "hermetic", "none"),
        ("", "hermetic", "none"),
    ] {
        let mut j = job();
        j.executor = executor.into();
        j.mode = mode.into();
        j.network = network.into();
        assert!(j.hash().is_err(), "{executor} {mode}");
        assert!(j.earns_full_ci_credit(None).is_err());
    }
    let mut j = job();
    j.executor = "machine".into();
    assert!(!j.cacheable());
    assert_ne!(j.hash().unwrap(), job().hash().unwrap());
    assert!(machine_job_fits(
        &shape,
        &ManifestResources {
            cpu_millicores: 1000,
            memory_bytes: 1 << 30,
            disk_bytes: 1 << 30
        }
    )
    .is_ok());
    assert!(machine_job_fits(
        &shape,
        &ManifestResources {
            cpu_millicores: 1000,
            memory_bytes: 1 << 40,
            disk_bytes: 1
        }
    )
    .is_err());
    assert!(machine_job_fits(
        &shape,
        &ManifestResources {
            cpu_millicores: 1000,
            memory_bytes: 1,
            disk_bytes: 1 << 40
        }
    )
    .is_err());
}
