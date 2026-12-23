## Installation and library use

```sh
cargo install pr-landing-planner
```

Rust 1.85 or newer is required. Live collection also requires `git`, and it
runs `gh` from `PATH` by default: this edition doesn't resolve gh-paced, so a
declared wrapper such as `gh-team` first on `PATH` is what covers it, unless
`--gh-cmd` names something else. Every bare program resolves to the canonical
first executable in a nonempty `PATH` entry before the spawn, the gh or git
behind a `--net-wrapper` and a bare `bash` included, so an empty entry can't
run the working directory's `./gh` or `./git`; a name no nonempty entry holds
refuses instead. Its git spawns drop the four GitHub token
variables all the same, so an ambient token can't reach a credential helper,
while the account and host stay ambient and a wrapper helper keeps working. For library use, declare the dependency and import it as
`pr_landing_planner`:

```toml
[dependencies]
pr-landing-planner = "0.5"
```

The crate exports `FakeHost`, `GitHubHost`, the `VcsHost` trait, collection
options, CI classifiers, graph builders, planning functions, typed models, and
deterministic renderers. The host boundary is a trait so applications can feed
saved snapshots or another repository service into the pure planning core.
