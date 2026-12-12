//! `farmd` executable entry point.

fn main() {
    std::process::exit(farmd::cli::main(std::env::args().skip(1).collect()));
}
