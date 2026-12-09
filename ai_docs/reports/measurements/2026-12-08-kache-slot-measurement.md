# kache one-slot measurement (#2946 slot-build-cache-roots)

Measured 2026-12-08 on this host, `cargo test -p wrkslotsd --no-run`
(debug) in fresh target roots under the scratch image. Remeasured
2026-12-09 under the shared setup only (`LANE_KACHE=1` +
`~/bin/kache-lane-env.sh`: wrapper `/home/newton/bin/kache`,
`KACHE_RUSTC_PATH_NORMALIZE=0`, `KACHE_CC_PATH_NORMALIZE=0`, store
`~/agent_scratch/kache-store`; `KACHE_BASE_DIR` never set), replacing
the 2026-12-08 numbers, which predated the shared-setup correction.
The fleet gate was running concurrently, so wall times are
hot-machine; CPU times are the comparable column.

| Run | Wall | CPU (user+sys) | Target apparent |
|---|---|---|---|
| kache off, cold root | 28.6 s | 106.3 s | 1.4 GB |
| kache on, cold root (populates store) | 36.9 s | 99.2 s | 811 MB |
| kache on, clean-target rebuild, same root | 0.83 s | 2.4 s | 812 MB |
| kache on, fresh second root, same checkout | 24.4 s | 96.1 s | 811 MB |

- Same-slot rebuilds after a clean save ~98% of compile CPU (60
  units restored from the shared store).
- A fresh slot root still pays workspace-crate compile (path-local
  keys with remap off; registry crates hit via CARGO_HOME), matching
  the host README's stated cost.
- Kache-built roots are ~42% smaller on disk (reflink dedup into
  the shared store).

Design consequences recorded in agent-utils-2946: per-slot target
roots on the scratch image regardless of kache; one shared store;
kache opt-in per project config (default off, host policy decides
the fleet default); a kache-mode marker per target root so toggling
the wrapper without cleaning is refused by name.
