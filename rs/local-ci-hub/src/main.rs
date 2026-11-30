//! Production `local-ci-hub` binary: the shared CLI with
//! the production supervisor choice. This binary contains
//! no supervisor-exe override seam.

fn main() {
    local_ci_hub::cli::run(local_ci_hub::cli::SupervisorExe::Production);
}
