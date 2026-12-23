## Install

```sh
cargo install pr-landing-planner
```

Rust 1.85 or newer is required. Live collection runs `gh` from `PATH` by
default, since this edition doesn't resolve gh-paced; a wrapper first on
`PATH` is what covers it.

Add the crate as a dependency when planning belongs inside an application:

```toml
[dependencies]
pr-landing-planner = "0.4"
```

## Rust API

The crate exposes `FakeHost` and the `VcsHost` trait alongside collection,
classification, graph, planning, priority, and rendering modules. The pure core
accepts already-collected models, making deterministic fixture tests and custom
host adapters straightforward.
