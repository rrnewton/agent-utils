# The pytest/Sapling image and its dark profile terms (#3188 farmd-pytest-sapling-image)

Dark. Nothing here is added to a standing worker, and no standing profile, veto, or token changes because this directory exists. It's disposable-farm equipment a coordinator can bake into a disposable store, judge Python suites that need real Sapling with, and tear down again. An operator who wants it standing says so separately, and that conversation starts from these terms rather than from archaeology.

The image exists because the alternative manufactures evidence. The disposable Cargo image carries Python but no pytest and no `sl`, and the Eden salvage suite skips itself entirely without `sl`, so a pytest runner alone would have reported green over a suite that never ran.

## What's pinned

The base is `localhost/rust-cargo-focused-v6@sha256:9b71a93c036751fab57d119e02d4ebd8ba2f7e074e63d8d16f728db154f8c948`, Ubuntu 24.04.3 LTS with Python 3.12.3. Git comes from that base and from nowhere else, at 2.43.0 (`git 1:2.43.0-1ubuntu7.5`), which corrects the issue's premise: an earlier image had no git, this one does, and adding a deb closure would have been work in service of a stale sentence. The install step asserts the Python and git versions anyway, since a wrong base should fail at the bake rather than at a job.

`inputs.json` is the manifest, and every hash in it is the one the publisher published, re-verified on the host that staged the bytes and again inside the build.

| Input | Version | Bytes | sha256 |
|---|---|---:|---|
| pytest | 9.2.0 | 411,776 | `07acdcf88ec174f907dc01af70bf52d49b014bbab03faeeade31c96b18c2e588` |
| iniconfig | 2.3.1 | 7,552 | `9121e2c1fdb355232495be3194c8dfe87ccc2d5dee45947b78e68f499790d7a7` |
| packaging | 26.4 | 140,049 | `81383611a09c1bc0b08b76e0fd5829d7c6824c65b27a6aee339da133f4233ea2` |
| pluggy | 1.7.0 | 27,082 | `7dd7b0d8832ba3cb632c306926ded123429211b83641b35dc5c41ad2d34f9bec` |
| pygments | 2.21.0 | 1,250,147 | `2363c69b61c4a97c838da3b130dcd6468f4848992b21a82f2a63ec34377137d9` |
| pip, build bootstrap only | 26.3.1 | 1,951,159 | `5a08f47025d7d2502ca1434017098ba9ad26ab253cbfde8065aa4accc0d22afb` |
| Sapling, linux-x64 | 0.2.20261103-145137+6282ac56 | 36,792,204 | `682f965b3abeae0a5ca0e1d64f35558679bad2fc79d5f6df34c7e82a52f9788c` |

The four wheels beside pytest are its whole runtime closure on Python 3.12, and pip resolves that closure itself from `--find-links` rather than taking `--no-deps`, so a closure that grew shows up as a refusal instead of a thinner install. Wheels come from PyPI's JSON metadata. Sapling doesn't, because PyPI's `sapling` is an unrelated subtree tool; it's the official GitHub release asset, with GitHub's published digest, and it carries its own Python 3.12.

- Baked image: `localhost/pytest-sapling-v1@sha256:2481059b9c4e1313a4441334686779dc2d883c284eb4f14be53b02aa352a76c0` (id `21928839cf8d4eced49d693afb6258b0e96278bf893e59c657cd6c5e56487a56`, 2026-12-20, in a disposable store that already held the base, baked from the recipe at `c8da5bbfc1caa4fa1162b84c12a7541d386936e0`)
- Baked size: 6,141,926,216 bytes, against the base's 6,002,278,534

A digest copied from another box doesn't count, and a rebuild records the digest its own store holds. Layer timestamps alone can move it, so the number above names the bake that was actually judged, not a promise that every bake reproduces it.

## Baking it

Fetching is the operator's step, deliberately. Farm hosts have no general network route for image builds, and where wheels may come from is a policy decision, so `build_image.py` fetches nothing and pulls nothing. Put the manifest's seven files in a directory, through whatever route your own policy sanctions, then:

```sh
python3 rs/farmd/images/pytest-sapling/build_image.py \
    --storage-root /path/to/a/disposable/podman --inputs /path/to/inputs
```

The script refuses a directory holding extra bytes as firmly as wrong ones, because an unlisted wheel beside the pinned closure is a package the manifest never agreed to. It also refuses before the build where the pinned base isn't in that store, since `--pull=never` would only say the same thing later and in Podman's words. The build runs at `--network=none`, the install stage verifies the hashes again and installs with `--no-index`, and only `/opt/pytest-sapling` rides into the final image. Pip doesn't, and neither do the wheels. A test image that can install a package at job time is a wider thing than one that can't, even with no network to install from.

Budget the disk before starting. The base is about 6 GB, the inputs are 40,579,969 bytes, and the installed tree is roughly 140 MB, most of it Sapling. A disposable store that already holds the base grows by the layer alone.

## Two conditions the terms declare

**Public Sapling won't make `.hg` repositories outside its test mode.** It offers only the `sl` repo identity unless `TESTTMP` is set, so `sl init` creates `.sl` and a fixture that mimics a real internal checkout looks for `.hg/store` and doesn't find it. The runner therefore sets `TESTTMP=/work/testtmp` and `SL_REPO_IDENTITY=hg` on every run, and names both in the result file. That's defensible in a test image, and an operator should still accept it with their eyes open, because `TESTTMP` is Sapling's test mode and may change more than the dot directory. Making the fixtures dotdir-agnostic is the cleaner long-term fix, and it belongs to the suite rather than to this image.

**The container needs a machine identity, and farmd mounts the host's.** The base's `/etc/machine-id` is empty, so code that records which host owns a slot refuses, quite rightly, to invent one. Baking a synthetic id would be worse, because every worker would then claim to be the same host. A profile names `"host_machine_id": true` instead, off by default, and farmd binds the host file read-only for named trusted submitters at network none. The runner refuses an identity that isn't 32 lowercase hex digits and an optional newline, mirroring farmd's own probe, so a profile that forgot the grant doesn't fail somewhere inside a fixture and a placeholder baked into a future image refuses instead of naming every worker the same host. That mirror has a limit: a baked id that already has the systemd shape looks exactly like the host's file from inside the container, so keeping synthetic ids out of images stays with the recipe and whoever bakes it.

## The runner

`pytest-focused` takes its terms from the profile's argv, never from the bundle:

```text
pytest-focused [-k EXPRESSION] TARGET [TARGET ...]
```

A target is a path or node id under `/checkout`, and one leading `-k` is the only option that passes through. That's the whole argv boundary, though, and it isn't a boundary over what pytest loads. The checkout's `conftest.py` and its ini `addopts` run by design, so trusted job code can add a plugin, widen its own options, and deselect cases the profile named; this repository's own conftests quarantine cases exactly that way. A bundle can't choose the command or reach a network the profile didn't give it. The suite runs with `/work` as its directory and the targets spelled absolute, which the first real job earned: Sapling sniffs the repository it's standing in before it honours the path it was given, so `sl init` from inside a read-only git checkout tried to create `/checkout/.git/sl` and aborted most of the salvage suite.

Refusals are the point, and each one has its own exit code. A missing `sl` or `git` is 78 and names the binary, an empty JUnit is 79, any skip at all is 80, a record the runner can't read or can't reconcile is 81, a machine identity that isn't 32 lowercase hex digits is 82 (empty included, and the value it read isn't reported), and argv the runner won't accept is 83. The 81 covers more than an absent JUnit: an empty, truncated, or malformed one, counts that don't add up, a log with no collection line, and a green pytest exit beside failures or errors in the JUnit all refuse by name with `result.txt` still written. An `xfail` lands in JUnit's skipped count, so a suite carrying one refuses at 80. A plain test failure keeps pytest's own code, since that one is real evidence. `out/result.txt` carries the inputs manifest's hash, the toolchain, the declared Sapling conditions, the checkout head, the targets, and a `COUNTS` line. `collected` and `deselected` come from pytest's own collection line, while `junit_tests`, `passed`, `failed`, `errors`, and `skipped` come from the JUnit, because JUnit's test count isn't a collected count: deselected cases aren't in it, and a teardown error adds a testcase of its own. Deselected matters beside collected, since a filter or a conftest quarantine that removed most of a suite shouldn't read as the whole suite. `out/pytest.log` holds `-rs -v` output and `out/junit.xml` the machine-readable record.

## The dark profile

One profile per leg, disposable, sharing the one image. Governed or not, the shape the recipe was judged in is rootless Podman at network none with a cpuset, pids 2,048, class `ci`, named trusted submitters, and declared outputs `out/result.txt`, `out/pytest.log`, and `out/junit.xml`:

```json
{"argv": ["/usr/local/bin/pytest-focused", "-k",
          "not test_hidden_and_merge_drafts_salvaged and not test_verification_scratch_is_store_isolated_from_siblings",
          "py/wrkslots/tests/test_eden_salvage.py"],
 "classes": ["ci"], "network": "none", "cpuset": true,
 "executor": {"kind": "podman",
              "image": "localhost/pytest-sapling-v1@sha256:2481059b9c4e1313a4441334686779dc2d883c284eb4f14be53b02aa352a76c0",
              "pids": 2048, "host_machine_id": true,
              "storage_root": "/path/to/a/disposable/podman"}}
```

Resources start where the Cargo legs start, and a Python suite that spawns `sl` per case wants the width more than the memory: 16 CPUs, 32,000,000,000 bytes of memory, 24,000,000,000 of disk, timeout 3,600 s, one attempt. The checkout sits outside the disk declaration, which the box budget has to say out loud.

There's no manifest for this profile, and that's a decision rather than a gap. The machine identity is an undeclared host input a job can read into its outputs, so hashing a bool would let two boxes share a fingerprint, while hashing the value would advertise a stable correlator for the box. HTCondor refuses the grant on both its surfaces for the same family of reasons. The profile as written speaks as `manifest-cpuset-unmodelled` in doctor, because the cpuset check comes before the identity one; either reason alone withholds the claim, and the judged job's doctor line said exactly that name.

## The bake that was judged

Three bakes ran on 2026-12-20, and only the last one is the digest above. Each runner fix changed a file the image bakes, so each fix earned its own bake and its own job rather than borrowing the previous one's evidence.

The first bake is where the terms learned their shape. A real loopback farmd job ran the whole Eden salvage suite in it: 33 collected, 31 passed, 2 failed, and none skipped, in 260.63 s of pytest. Both failures are one boundary rather than two bugs, since public Sapling has no `hide` command and no extension in the release provides one, so `test_hidden_and_merge_drafts_salvaged` and `test_verification_scratch_is_store_isolated_from_siblings` stop at `unknown command 'hide'` in their own fixtures. The profile above therefore deselects those two by name. That bake's runner also called JUnit's test count `collected` and accepted any non-empty machine identity, so its deselected job recorded `collected=31` beside `deselected=2`. Its review asked for both fixes, and its digest went stale with the first of them. The whole-suite run wasn't repeated on the later bakes, because what it proved — which two cases public Sapling can't serve — isn't something a runner counting fix changes.

A rebake after the counting fix, `sha256:8a03b248b565fd4902d7598e004073ae82cf84c73757bf14926cc537d7bcfcac`, ran the deselected profile for real at `collected=33 junit_tests=31 passed=31 failed=0 errors=0 skipped=0 deselected=2 pytest_rc=0`. Then the identity-shape fix changed the baked runner again, and that digest went stale in its turn.

The digest in the terms and the profile is the bake after both fixes, from the recipe at `c8da5bbfc1caa4fa1162b84c12a7541d386936e0`, with the seven inputs re-verified against the manifest and the runner inside the image hashing to the committed recipe's runner. The terms recorded that digest before the job ran, so the checkout the job judged is the one naming the image it ran in. Doctor was clean beforehand: it named the image and its size, probed the host identity as 32 lowercase hex digits, and said the profile has no manifest claim. The farm was disposable end to end — its own server, worker built from the recipe's commit, state, and throwaway tokens, torn down the same run — and the standing worker wasn't touched.

That job succeeded on its one attempt, with the profile exactly as written above:

```text
checkout_head=1e62d6d49e906268778ba72c2f684c55891a17b8
inputs_manifest_sha256=3436a297c099daff4e5e9bf74dc71e2e8c0ac154617b3c74ca6cfec26592af2c
host_machine_id=present (the value isn't reported)
COUNTS collected=33 junit_tests=31 passed=31 failed=0 errors=0 skipped=0 deselected=2 pytest_rc=0
runner_rc=0
```

Pytest took 256.74 s of a 269,779 ms attempt, and the collected artifacts were `out/result.txt` (`e70e6dda…`), `out/pytest.log` (`8f9c2bdc…`), and `out/junit.xml` (`0464a0fc…`), with nothing missing. Collected and deselected say how much of the suite ran, so nobody has to take the profile's word for it.

The refusals were shown in this baked image too, since a runner that only ever sees a good box hasn't proved its names. With the Sapling tree masked by an empty mount it exits 78, `REFUSED unevaluated: missing required binary: sl`. Without the identity bind it exits 82 on the empty mountpoint, and with `synthetic-shared-id` mounted there instead it also exits 82 — the file holds 20 bytes where 32 lowercase hex digits belong, and the refusal doesn't carry the value it read.

One piece of bookkeeping deserves stating plainly. The evidence above was recorded in a commit after the job, so that commit changed the tree the job had run. It can't have moved the digest, though, because the Containerfile bakes the inputs, the install scripts, and the runner, and a record-only commit touches none of them. A commit that does touch one owes a new bake and a new job, which is the whole lesson of the three bakes.

## What a green leg means

Focused evidence, not gate credit. It says the named targets ran for real under public Sapling in its test mode, with counts and no skips. It doesn't say the suite passes on an internal host with an internal `sl`, it says nothing about cases that need commands public Sapling hasn't got, and it doesn't cover anything the profile didn't name.
