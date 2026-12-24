# Repository checks and documentation tooling

These scripts enforce contracts that span otherwise independent packages:

They are repository workflow, evidence, and acquisition helpers rather than commands in the
independently installable paired-tool inventory. The agent-log archive fetcher is acquisition
support for the explicitly Python-only timeline/trace family and is intentionally not exposed
through the top-level `bin/` command surface while that family is still evolving.

| Script | Purpose |
| --- | --- |
| `build_stamped.py` | Build Rust packages with Cargo and leave a hash-bound provenance stamp beside each binary Cargo reports building, refusing a build that raced an edit the snapshots can see; `--json` carries one `build-stamped/v1` document while Cargo speaks on stderr. |
| `embed_userguides.py` | Render shared documentation and verify package links and standalone prose. A refresh judges the whole tree before it writes any of it -- a symlinked directory, a missing link target or a destination that isn't a regular file or a symlink refuses with nothing written -- lands each path by rename so a symlink destination goes instead of the file it named, names the paths, directories and any staging file a stopped refresh left, answers an interrupt wherever it lands without a second document, and has to pass its own check before it claims success; a restrictive umask doesn't break a refresh, a render the check can't read counts as stale and is named as unjudged, and a closed stdout refuses before any work; `--json` prints one `embed-userguides/v1` document, stale documents and violations included (#3406). |
| `check_deps.py` | Smoke every command in a minimal environment to catch import-time dependency failures. |
| `check_dagrun_model_deps.py`, `check_testrun_core_deps.py` | Keep the vendored crates' resolved dependency trees inside their small allowed sets, through one shared judgement in `dependency_check.py`; each crate's direct dependencies count wherever its manifest declares them, `--json` carries the verdict, and Cargo runs from the filesystem root, where a config in the tree being judged can't choose the closure. |
| `check_no_any.py` | Reject explicit `typing.Any` use at typed boundaries. |
| `check_python_packages.py` | Build each wheel and sdist, rebuild from the sdist, then inspect, install, and smoke every Python distribution in isolation. |
| `check_rust_packages.py` | Package and inspect each Rust crate in isolation. |
| `check_standalone.py` | Install one subset of the suite alone, with no other suite command, sibling package, or Herdr visible, and run its quickstart workflow end to end (`--list` names the subsets, `--json` carries the verdict, and a line that contradicts itself installs nothing). |
| `check_site.py` | Check the public website under `site/`: pages parse, every relative and repository link resolves (including `#fragments` into Markdown headings), nothing loads from another origin, every published file is tracked by git, and asset sizes stay within their caps. `--stage DIR` copies the published files (all but `site/demos/` and `site/README.md`) for the Pages workflow. |
| `check_dagrun_examples.py` | Run every shipped DAG example under one dagrun implementation (`--engine python` or `--engine rust`), then the real profile table and default store. A runner below an example's fixed width or memory contract doesn't skip it: the engine's documented pre-spawn refusal is required instead, judged as its own line on stderr, and `--json` carries every result beside the cases that didn't run. |
| `dagrun_profile_chart.py` | Render deterministic, dependency-free SVG speedup and within-step parallelism charts from dagrun model/trace data. The SVG and its optional CSV land together or not at all, one file can't hold two roles, and `--json` names the outputs and the exact points behind them. |
| `agent-log-archive/fetch_agent_logs.py` | Strict-typed, non-deleting local/SSH archive fetcher with manifests, metrics, and immutable receipts; every action answers `--json` with one document, and `--list` judges the archive state a run would meet, read-only (`.sh` is its compatibility launcher). |
| `headless-muse-drill.py` | A disposable live drill for headless Muse (#3091): one throwaway lane in a registry under a root the drill creates itself, with the terminal backend pinned to a dead Herdr binary and inherited terminal, box and agentctl routing dropped, then an echo whose turn has to end completed rather than merely delivered, a busy-turn interrupt with an input queued behind it, the cancelled receipt (waited for when the delivery lock was held), and doctor clean at both ends before it stops the lane. `--clean` removes only that root and only once the stop's archive and asked-or-recorded answer proved this lane stopped; an interrupt or SIGTERM gets the same stop attempt, success is one `headless-muse-drill/v1` JSON document, and `--json` adds the error document for a failure. Run it by hand, gate-free; the live lane isn't part of validation, though a fake agentctl covers its judgements. |
| `headless-slot-drill.py` | A disposable live drill for a headless lane's wrkslots slot (#3328): a throwaway project with two slots, one real Muse lane boxed to the first whose agent runs its own write probe, a unit restart, and a keep-slot stop. Run it by hand, gate-free; it is not part of validation. |
| `host_image.py` | Per-owner sparse ext4 images with fail-closed mount identity (#3111): mount creates and proves the image, doctor reads the row, admit checks image space and a host disk floor together without reserving anything, and unmount verifies the image is gone. The bare row is the default, `--json` names it `host-image/v1` and answers refusals with `host-image-error/v1`, and a bad line refuses before anything writes or runs. Mount and unmount refuse a coordinator box by name, since the child would act in the box's namespace while the proof reads the host's table; doctor and admit read that table fresh there. |
| `irq_survey.py` | Re-derive the per-CPU interrupt numbers the core allocator's ranking rests on: is there a signal, does it change placement, and how far does an independent window drift. Placement and drift rank only the CPUs the process may run on, the set the allocator starts from, a window in which a CPU or a row moved or any single counter went backwards refuses rather than reading a missing core as quiet, and `--json` carries the windows behind the aggregates. |
| `model_smoke.py` | Smoke-probe Muse models with one tiny sum (#3100): one tiny model turn per model, so it's an operator command and never a watcher pass. Listing the catalogue spends no turn, a bad line or catalogue refuses before anything spends, the bare array of rows is the default, and `--json` names the answer `model-smoke/v1` and answers refusals with `model-smoke-error/v1`. |
| `resource_sampler.py` | Read-only slice 0 resource sampler (#2998): btrfs qgroup referenced/exclusive/limits from sysfs, cgroup memory current/peak and CPU per slice/scope, bounded cache bytes, and host memory as timestamped JSONL, with denominators, missing sources named, and the sampler limits (sampled disk maximum is a lower bound; disappeared scopes record a missing final peak) in every record. Caller-named sources only; one-shot or interval mode. `--json` answers a refusal with one `resource-sampler-error/v1` document and leaves the record alone, an empty path or a cadence that isn't positive and finite refuses, and output that can't be written exits 2 (#3393). |
| `memory_floor.py` | The shared host memory floor (#2062): `check` prints one JSON admission verdict (exit 0 admit, 78 not yet, 2 malformed) and `wait` polls until admitted, streaming changed verdicts. `--json` names the verdict `memory-floor-verdict/v1` and answers a refusal with `memory-floor-error/v1`; without it the line is the one callers already parse. |
| `sweep_test_mounts.py` | Find loop mounts and devices that dead tests left behind (#1064), printing every proof for every view a device was observed at; a dry run is the default, and `--apply` re-reads the tables immediately before every command so a swap during one sudo child can't reach the next, runs sudo, umount and losetup by absolute path, and logs an intent line before each child with its outcome after. `--json` prints one `sweep-test-mounts/v1` document, and a sweep refuses to run in a wrkslots box, where the host's loop devices and the box's mount table don't describe the same mounts (#3399). |
| `with-private-tmp` | Run one command with `TMPDIR`, `TMP` and `TEMP` pointing at a private root under `$AGENT_UTILS_TMP_BASE` (default `~/.aut/<pid>`, kept short for Unix socket paths), removed when the command ends, passed, failed or signalled; `validate.py` and `gate.py` give every run the same kind of root, so no step writes to the host temp dir (`AGENT_UTILS_PRIVATE_TMP=0` opts out; #2383). Use it for focused test runs outside a gate. `--host-temp` is the scoped exception for the wrkslots test steps only (interim until #2415): a fresh root under `/tmp/aut-<uid>` with a locked owner record, stopped with a named refusal past 5 GB; `python3 scripts/private_tmp.py sweep` removes such roots whose run is over, beside the private roots untouched for 24 hours whose pid is gone (gate start and the daily tick run it, and the bare form still applies for the tick's sake); `--dry-run` shows the scope first and touches nothing, `--json` prints one `private-tmp-sweep/v1` document, and a sweep that couldn't prove or remove something exits 1 rather than reading as a clean host. |
| `rebase-delta-guard` | Bracket a rebase and prove its complete text and binary delta is unchanged. `record` captures the exact intended onto SHA; recorded series must be linear and descend from their base, while `check` accepts four explicit snapshot revisions. During a stopped rebase, use `conflict-files` instead of raw `git diff --name-only --diff-filter=U`: it reads index modes and omits conflicted submodule gitlinks before file-oriented tools can recurse into them. `--json` makes stdout one versioned document for every command, refusals included, while `--null` stays the exact byte form for conflict paths a caller will open. |
| `wiki.py` | Search the wiki and docs by paragraph, section or article (#3101 dreaming-wiki): standard-library Python over SQLite FTS5, a sliding window by default with archived material one `--all` away, stable rows carrying path, heading trail, date and status. It also regenerates `ai_docs/wiki/INDEX.md`, and its `check` validates every page against the schema, which repository hygiene runs on every change. The index is built in memory per query rather than cached on disk. Repository infrastructure rather than an installable tool, because it only knows how to read this repository; `python3 scripts/wiki.py quickstart` is the introduction. |
| `wiki_eval.py` | The dreaming-wiki retrieval eval (#3101), kept separate so the search tool doesn't carry its own answers: the plan's 30 frozen questions, the committed gold map and scorer, and every arm over one named corpus checkout as JSON -- raw, the simple-filter ablation, the window with and without its link hop, paragraphs, and optional ripgrep baselines. The plan and the eval report are excluded from every arm, so neither finds its own question sheet. |

Run the focused checks directly:

```sh
python3 scripts/embed_userguides.py --check
python3 scripts/check_deps.py
python3 scripts/check_no_any.py .
python3 scripts/check_site.py --self-test && python3 scripts/check_site.py
python3 scripts/irq_survey.py distribution
make check-packages
```

Render one step's fitted speedup curve from a scaling-model sidecar, or its achieved parallelism
over time from an opt-in trace:

```sh
mkdir -p /tmp/dagrun-charts
python3 scripts/dagrun_profile_chart.py speedup \
  --model .dagrun/profiles/scaling_model_MACHINE_CONTAINER.json \
  --step build.app \
  --output /tmp/dagrun-charts/build-speedup.svg \
  --csv-out /tmp/dagrun-charts/build-speedup.csv
python3 scripts/dagrun_profile_chart.py timeline \
  --trace .dagrun/profiles/traces/RUN_ID.csv \
  --step build.app \
  --output /tmp/dagrun-charts/build-timeline.svg \
  --csv-out /tmp/dagrun-charts/build-timeline.csv
```

The renderer validates the expected model or trace schema before selecting rows, and a later trace
column can't repeat an earlier name and shadow it. It does not create missing output directories,
it won't write through a symlink or over its own input, and the SVG and CSV are staged complete
before either rename happens, so a failure leaves the pair as it was rather than describing two
different runs, and an interrupt says what the outputs look like wherever it arrived, the
rollback and the cleanup after a landed chart included. The optional CSV is the exact series
supplied to the SVG, its floats in the shortest spelling that reads back as itself, which makes
the chart reproducible and easy to inspect without an image viewer; `--json` prints those same
points beside the files it wrote.

Publication is ordinary git — `git pull --rebase origin main && git push origin
main`. `main` is protected server-side by a GitHub ruleset (no deletion, no
force-push, no merge commits); see `AGENTS.md`.

Use `make check`, `make test`, and `make cross` for the wider repository contract.
