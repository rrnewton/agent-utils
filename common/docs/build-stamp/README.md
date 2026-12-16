# build-stamp

A binary should be able to say exactly which commit it was built from, and a build
system shouldn't have to recompile the world every time an unrelated commit lands. A
build script that reads the checkout's HEAD gives you the first and costs you the
second, because Cargo recompiles the owning package and everything above it whenever
the script reruns — even when its output hasn't changed by a byte.

This small library splits the two jobs. Compilation only ever sees a commit that a
deliberate build named in its environment, which is what an archive or registry build
has. A checkout build leaves a stamp beside the executable after Cargo has judged
freshness, and the binary reads that stamp at runtime.

## The stamp

The stamp is `<executable>.provenance`, one `key=value` per line:

```text
binary_sha256=<64 lowercase hex>
git_head=<full commit>
dirty=0
```

Other fields may ride along for the builder's own bookkeeping. The reader hashes the
executable before it believes anything else in the file, so a binary swapped under an
old stamp reports no revision instead of inheriting one. A missing or malformed stamp
reads the same way, and nothing here runs Git or trusts the runtime environment, since
a revision the caller can set isn't provenance.

## Example

```rust,no_run
fn main() {
    println!(
        "tool {}\ncommit {}",
        env!("CARGO_PKG_VERSION"),
        build_stamp::commit_text(option_env!("TOOL_BUILD_COMMIT"), option_env!("TOOL_BUILD_DIRTY"))
    );
}
```

Semver stays compiled in from the manifest, so it can't drift from the code. Callers
that also need the dirty flag — anything that matches two binaries to each other, for
example — use `build_stamp::revision` and get all three answers or an honest absence.

## Dependencies

`sha2`, and nothing else. The crate has no build script of its own, which would be a
poor joke.
