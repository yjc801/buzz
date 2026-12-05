//! Keep-awake hold contract (`src/assets/keepawake.sh`, and the probe's
//! reading of the hold in `src/assets/probe.sh`).
//!
//! The scenario lives in `tests/keepawake.test.sh`: the production scripts
//! under a private `HOME`, a real process named `buzz-acp` standing in for
//! the harness, a stub `curl` standing in for a Sprites 1 sprite's Tasks API
//! and a stub `sprite-env` standing in for a Sprites 2 sprite's guest CLI.
//! Linux only — the scripts read `/proc` and use `setsid`, `flock`, and
//! `/dev/shm`, which is also the only place they ever run.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;

#[test]
fn the_keep_awake_contract_holds() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/keepawake.test.sh");
    let out = Command::new("bash")
        .arg(&script)
        .output()
        .expect("bash is required to run the keep-awake contract");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "keepawake.test.sh failed\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
    );
    assert!(
        stdout.contains(" passed, 0 failed"),
        "the contract test did not report a clean run:\n{stdout}"
    );
}
