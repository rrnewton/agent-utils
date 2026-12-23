## Installation and library use

```sh
cargo install tick-hub
```

Rust 1.85 or newer is required. Common health-check wrappers run under python3, and a missing interpreter reads as NO_RESULT rather than healthy. For library use, declare the dependency and
import the crate as `tick_hub`:

```toml
[dependencies]
tick-hub = "0.2"
```

```rust
use tick_hub::{config_from_yaml, config_to_json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = config_from_yaml("reminders: []\n")?;
    println!("{}", config_to_json(&config)?);
    Ok(())
}
```

Public modules expose the validated model, cadence state, line emitters,
filesystem and subprocess probes, and the deterministic `run_tick` engine.
Implement `GateRunner` and `FileAgeProbe` to inject controlled boundaries.

## Planning without a tick

`plan` lists what is due, and nothing more:

```sh
tick-hub plan --config ops.yaml --state host.yaml --now 3600
```

It accepts the tick inputs `--config`, `--state`, `--fired-state`, and
`--now`, loads them read only, and prints the
`[tick-hub: NAME · SCHEDULE]` header of every reminder due and runnable at
that clock, one per line in config order. No gate or health check runs, no
health, state, verdict, or summary line prints, and no state is written: an
existing fired-state file keeps its exact bytes and a missing one stays
missing. That missing case means nothing has fired, so every cadence is due.
`--flush` is refused rather than ignored, as are the other tick-only options
(`--current-tick-min`, `--report-pending`, `--no-header`).

A disabled ops-state prints nothing. A due reminder whose `requires_flags`
are missing or untruthy is not runnable and is excluded, with no suppressed
record. Due and runnable is a planning verdict, not a prediction: a gate may
still be quiet or fail, and deadline and `after`-edge skips belong to
execution, so a listed reminder can still be skipped when the tick runs.

The library form is `plan_due(config, state, now, fired)`. It carries the
ops-state and fired map beside the config because the config alone holds no
last-fired epochs, master switch, or flags; an empty fired map is
never-fired for every reminder. It takes no gate runner or file-age probe
and borrows the fired map shared, so it cannot run a gate or write state.

## Rust toolchain age catalog check

`rust-toolchain-age` reads `toolchain.channel` from `toolchain_file`
(`rust-toolchain.toml`), compares its release date against the current stable
release manifest at `dist_url` (default `https://static.rust-lang.org/dist`),
and relays `HEALTH:` plus `ACTION: rust-toolchain-age` when the lag exceeds
`max_lag_days` (default `90`). Unpinned channels or unreadable manifests exit
75 (`NO_RESULT`).

`plan --json` prints one `tick-hub-plan/v1` document carrying the config path,
the clock it judged at and the due headers in config order, while
`history --json` keeps every field it already had and gains the
`tick-hub-history/v1` schema beside them. A reader or tick whose report would
not write returns 1, without persisting cadence.
