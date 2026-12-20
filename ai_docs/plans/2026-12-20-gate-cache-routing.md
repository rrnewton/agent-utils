# Gate cache routing (#3333)

Status: design and fixture tests only. Gate implementation waits for the
detector/Eden/slot-type replay or a lane from lead-449.

## Evidence

Nested gate trees left about 70 GB in `rs/target` and `vibe-talk/target`
inside one slot image while `/mnt/build-out` stayed nearly empty. Exporting
one `CARGO_TARGET_DIR` for the changelog gate then broke both issue-parse
steps: cargo built pinned minibeads successfully, but
`scripts/check_issue_parse.py` looked for `ext/minibeads/target/release/mb`.
Validation also names `rs/target/validation-tests` explicitly, so an
environment variable alone can't route the suite.

## Contract

Wrkslots supplies the configured build-cache base, project slug, and slot.
Gate.py asks wrkslots rather than parsing `.wrkslots.yml`, then
`scripts/gate_cache.py` derives
`<base>/<slug>/<slot>/gates/<tree-hash>/`. Nested trees keep the slot
identity but don't share targets whose manifests may disagree.

| Consumer | Path | Adoption |
|---|---|---|
| Rust workspace | `cargo-rs` | Replace explicit `rs/target` in DAG/build helpers with the contract variable |
| Vibe-talk | `cargo-vibe-talk` | Its build commands take `AGENT_UTILS_VIBE_TARGET_DIR` |
| Pinned minibeads | `minibeads-<commit>` | Checker passes `--target-dir` and reads that binary |
| Node | `node-<manifest-hash>` | Provisioner links or installs by manifest hash |
| Private temp | `tmp` | Private-tmp helper accepts the gate root, keeping socket-length checks |

No configured cache means today's checkout behavior, named in the gate
header. A configured but unmounted or unwritable cache refuses before
preflight; silently falling back to home would recreate the leak. Pruning
follows these exact paths and reports host allocation separately from
directory bytes.

## Files the replay may move

`scripts/gate.py`, `scripts/validate.py`, `scripts/private_tmp.py`,
`scripts/check_issue_parse.py`, `scripts/build_stamped.py`,
`scripts/check_rust_packages.py`, `scripts/provision-node-packages`,
`validation/repository.dag.yaml`, `validation/rust.dag.yaml`,
`validation/timeline.dag.yaml`, `validation/components.json`, and vibe-talk
build commands. This branch touches none of them. Adoption should land as one
reviewed lane with a real gate proving no `rs/target`, `vibe-talk/target`, or
`ext/minibeads/target` appears in a clean nested tree.

The current explicit consumers are 44 references across gate, build-stamped,
case timings, repository/Rust/Python component DAGs, the rust-only container
smoke, node provisioning, component tests, and timeline. Adoption isn't done
when the environment looks right: its gate must start from a clean nested
tree, run representative Rust, vibe-talk, browser, package, and issue-parse
steps, then prove none of `rs/target`, `vibe-talk/target`,
`ext/minibeads/target`, or in-tree `node_modules` appeared. It should also
prove an unmounted configured cache refuses before preflight.

Mount proof requires the longest containing mount to equal the expected root wrkslots supplies. Root or /data alone never proves a
build image, sibling text prefixes don't count, and the nearest existing
cache ancestor must be writable. Routing is named per consumer: only rs
receives `CARGO_TARGET_DIR`, hostile parent cache variables are stripped,
and an unrouted consumer refuses instead of quietly sharing cargo-rs.

A deeper bind mount inside the expected image also refuses today, because
longest match must equal the expected root. That's safe, but wrkslots must
say during adoption whether it can supply such a layout; if it can, the
expected root has to name the bind, not the image above it. Routing takes a
consumer set for each step, since applying node after vibe-talk would strip
vibe-talk again. Unknown-consumer refusal still won't catch a step that
bypasses `apply`, so adoption needs an inventory proof that every target
consumer routes through it.

Wrkslots must supply the actual slot mount, including a nested bind when one
exists, because anything else fails closed. The resolver canonicalizes the
configured build-cache root before deriving paths, so symlinks can't make
the cache and its mount proof disagree.
