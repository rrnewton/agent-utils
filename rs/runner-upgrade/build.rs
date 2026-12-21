//! Compile the target triple in, because the standard library
//! doesn't expose it and a release manifest must be judged against
//! the triple this binary actually is. Cargo sets `TARGET` for every
//! build script; nothing here reads the checkout, so no commit can
//! make this script rerun.

fn main() {
    let target = std::env::var("TARGET").expect("Cargo sets TARGET for build scripts");
    println!("cargo:rustc-env=RUNNER_UPGRADE_TARGET={target}");
}
