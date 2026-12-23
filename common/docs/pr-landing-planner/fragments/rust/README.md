## Install

```sh
cargo install pr-landing-planner
```

Rust 1.85 or newer is required. Live collection runs `gh` by default, resolved
from a nonempty `PATH` entry or refused by name, since this edition resolves no
identity and reads no account or host; a wrapper in a nonempty entry before
any other entry holding `gh` is what covers it. Its host resolver still
canonicalizes its `gh`, `git`, wrapper and `bash`, so a dispatching shim
there loses the name it dispatches on.

Add the crate as a dependency when planning belongs inside an application:

```toml
[dependencies]
pr-landing-planner = "0.10"
```

## Rust API

The crate exposes `FakeHost` and the `VcsHost` trait alongside collection,
classification, graph, planning, priority, and rendering modules. The pure core
accepts already-collected models, making deterministic fixture tests and custom
host adapters straightforward.
