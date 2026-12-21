# The pytest/Sapling image and its dark profile terms (#3188 farmd-pytest-sapling-image)

Dark. Nothing here is added to a standing worker, and no standing profile, veto, or token changes because this directory exists. It's disposable-farm equipment a coordinator can bake into a disposable store, judge Python suites that need real Sapling with, and tear down again. An operator who wants it standing says so separately, and that conversation starts from these terms rather than from archaeology.

The image exists because the alternative manufactures evidence. The disposable Cargo image carries Python but no pytest and no `sl`, and the Eden salvage suite skips itself entirely without `sl`, so a pytest runner alone would have reported green over a suite that never ran.

## What's pinned

The base is `localhost/rust-cargo-focused-v6@sha256:9b71a93c036751fab57d119e02d4ebd8ba2f7e074e63d8d16f728db154f8c948`, Ubuntu 24.04.3 LTS with Python 3.12.3. Git comes from that base and from nowhere else, at 2.43.0 (`git 1:2.43.0-1ubuntu7.5`), which corrects the issue's premise: an earlier image had no git, this one does, and adding a deb closure would have been work in service of a stale sentence. The install step asserts the Python and git versions anyway, and both it and the Containerfile insist that `/etc/machine-id` is a real file rather than a symlink, since a wrong base should fail at the bake rather than at a job.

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

- Baked image: `localhost/pytest-sapling-v1@sha256:ad6705b7707d5ac1291ae1de7aae7ef35c68999a25543ba37e85dad26be3c14a` (id `4797437a98bac5c090d5f5404acd036b489bb0f2e41dd9e3fe80aac9e94a550d`, 2026-12-20, in a disposable store that already held the base)
- Baked size: 6,141,920,584 bytes, against the base's 6,002,278,534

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

**The container needs a machine identity, and farmd mounts the host's.** The base's `/etc/machine-id` is empty, so code that records which host owns a slot refuses, quite rightly, to invent one. Baking a synthetic id would be worse, because every worker would then claim to be the same host. A profile names `"host_machine_id": true` instead, off by default, and farmd binds the host file read-only for named trusted submitters at network none. There's no network to send the id over, while artifacts remain the trusted-code boundary, since a job can copy the id into a declared output. The runner mirrors farmd's shape check — 32 lowercase hex digits and an optional newline — so a profile that forgot the grant, or a future image that baked a shared name, refuses by name instead of failing somewhere inside a fixture. Shape can't prove provenance, though, and the bake's terms are what rule out a well-formed baked id.

## The runner

`pytest-focused` takes its terms from the profile's argv, never from the bundle:

```text
pytest-focused [-k EXPRESSION] TARGET [TARGET ...]
```

A target is a path or node id under `/checkout`, and one leading `-k` is the only option that passes through, so the bundle can't choose the command. That's an argv boundary, not a code one: pytest loads the checkout's `conftest.py` and its ini `addopts` by design, and `addopts = -p something` reaches pluggy just as a conftest quarantine deselects cases. Job code therefore stays trusted code, and the deselected count exists precisely because collection isn't the runner's alone. The suite runs with `/work` as its directory and the targets spelled absolute, which the first real job earned: Sapling sniffs the repository it's standing in before it honours the path it was given, so `sl init` from inside a read-only git checkout tried to create `/checkout/.git/sl` and aborted most of the salvage suite.

Refusals are the point, and each one has its own exit code. A missing or broken `sl`, `git`, or pytest is 78 and names the binary — resolving on `PATH` doesn't prove a binary runs, so each `--version` has to exit 0 and say something. Zero JUnit tests is 79, any skip at all is 80, absent, unreadable, or self-contradicting JUnit is 81, a malformed machine identity is 82, and argv the runner won't accept is 83. The skip refusal catches expected failures too, since an `xfailed` case lands in JUnit's skipped count, so don't point this runner at a suite that carries one and expect green. A plain test failure keeps pytest's own code, because that one is real evidence, and so does a collection error, which collects nothing but leaves one JUnit error row. Where the records disagree the other way — pytest exiting 0 beside failures or errors in its own JUnit — the runner refuses 81 instead of taking the greener one.

When pytest ran and left readable JUnit, `out/result.txt` carries a `COUNTS` line beside the inputs manifest's hash, the toolchain, the declared Sapling conditions, the checkout head, and the targets, whether the run passed or not. The total says `junit_tests`, because it isn't collection: a filter leaves it below the collected figure, while one failing test beside its teardown error leaves two JUnit rows for one collected test. Deselected still matters beside it, since a filter or a conftest quarantine that removed most of a suite shouldn't read as the whole suite, and the runner takes that number only from the first anchored collection line pytest prints before any test runs. Captured test output can print anything later in the log, and it isn't evidence. A refusal before the run writes the result and an empty `out/pytest.log` but no counts, and it leaves `out/junit.xml` absent, so a profile that declares that output sees it missing on exactly the jobs that never ran. Unreadable JUnit after a run — a disk that filled, a process killed mid-write — writes the result with its named refusal and no counts either. On a run that happens, `out/pytest.log` holds `-rs -v` output and `out/junit.xml` the machine-readable record.

## The dark profile

One profile per leg, disposable, sharing the one image. Governed or not, the shape the recipe was judged in is rootless Podman at network none with a cpuset, pids 2,048, class `ci`, named trusted submitters, and declared outputs `out/result.txt`, `out/pytest.log`, and `out/junit.xml`:

```json
{"argv": ["/usr/local/bin/pytest-focused", "-k",
          "not test_hidden_and_merge_drafts_salvaged and not test_verification_scratch_is_store_isolated_from_siblings",
          "py/wrkslots/tests/test_eden_salvage.py"],
 "classes": ["ci"], "network": "none", "cpuset": true,
 "executor": {"kind": "podman",
              "image": "localhost/pytest-sapling-v1@sha256:ad6705b7707d5ac1291ae1de7aae7ef35c68999a25543ba37e85dad26be3c14a",
              "pids": 2048, "host_machine_id": true,
              "storage_root": "/path/to/a/disposable/podman"}}
```

Resources start where the Cargo legs start, and a Python suite that spawns `sl` per case wants the width more than the memory: 16 CPUs, 32,000,000,000 bytes of memory, 24,000,000,000 of disk, timeout 3,600 s, one attempt. The checkout sits outside the disk declaration, which the box budget has to say out loud.

There's no manifest for this profile, and that's a decision rather than a gap: the producer refuses it as `manifest-host-machine-id-unmodelled`, even though the profile also names a cpuset the manifest doesn't model yet, because the identity check speaks before gaps that may close one day. The machine identity is an undeclared host input a job can read into its outputs, so hashing a bool would let two boxes share a fingerprint, while hashing the value would advertise a stable correlator for the box. HTCondor refuses the grant on both its surfaces for the same family of reasons.

## The bake that was judged

On 2026-12-20 the image was baked into a disposable store that already held the base, and a real loopback farmd job ran it. The farm was disposable end to end — its own server, worker, state, and throwaway tokens, torn down the same run — and the standing worker kept running throughout, untouched. Doctor was clean beforehand and named the machine identity line itself.

The whole Eden salvage suite collected 33, passed 31, failed 2, and skipped none, in 260.63 s of pytest. Both failures are one boundary rather than two bugs: public Sapling has no `hide` command, and no extension in the release provides one, so `test_hidden_and_merge_drafts_salvaged` and `test_verification_scratch_is_store_isolated_from_siblings` stop at `unknown command 'hide'` in their own fixtures. The profile above therefore deselects those two by name, and that job's counts were `junit_tests=31 passed=31 failed=0 errors=0 skipped=0 deselected=2` in the labels the runner uses now. At the time it mislabelled the first number as collected, beside its own deselected count, which is how a cold review caught it. Deselection is in the counts precisely so nobody has to take the profile's word for how much ran.

Two refusals were shown in the baked image itself, since a runner that only ever sees a good box hasn't proved its names. With the Sapling tree masked by an empty mount the runner exits 78, `REFUSED unevaluated: missing required binary: sl`, and without the identity bind it exits 82, naming the grant the profile forgot.

That digest doesn't contain the review's fixes, because they changed the runner, the install step, and the Containerfile after the bake. The profile above therefore names the image that was judged, not one an operator should adopt as it stands: rebake from the same pinned inputs, record the new digest here and in the profile, and rerun the disposable job before judging anything with the fixed runner.

## What a green leg means

Focused evidence, not gate credit. It says the named targets ran for real under public Sapling in its test mode, with counts and no skips. It doesn't say the suite passes on an internal host with an internal `sl`, it says nothing about cases that need commands public Sapling hasn't got, and it doesn't cover anything the profile didn't name.
