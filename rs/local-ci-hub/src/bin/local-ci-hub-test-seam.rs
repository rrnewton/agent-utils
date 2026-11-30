//! Test-only supervisor-exe seam binary.
//!
//! This binary is built only with the `test-supervisor-exe` feature. It
//! deliberately reads `LOCAL_CI_HUB_SUPERVISOR_EXE` and passes it as an
//! explicit supervisor override to the shared CLI; production
//! `local-ci-hub` never reads that variable.

use local_ci_hub::cli::SupervisorExe;
use std::path::PathBuf;

fn main() {
    let mode = match std::env::var_os(local_ci_hub::run_engine::SUPERVISOR_EXE_ENV) {
        Some(path) => SupervisorExe::Override(PathBuf::from(path)),
        None => SupervisorExe::Production,
    };
    local_ci_hub::cli::run(mode);
}
