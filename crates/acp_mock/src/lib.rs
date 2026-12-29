//! A pretend agent for integration tests. See `AGENTS.md`.

pub mod agent;
pub mod script;

use std::{path::PathBuf, process::Command, sync::OnceLock};

/// The path of the `acp_mock` program, built first if needed.
///
/// # Panics
/// If the program does not build.
pub fn binary() -> PathBuf {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(build).clone()
}

fn build() -> PathBuf {
    let output = Command::new("cargo")
        .args(["build", "--quiet", "--offline", "--message-format=json"])
        .args(["--package", "acp_mock", "--bin", "acp_mock"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo should be on PATH in tests");
    assert!(
        output.status.success(),
        "acp_mock did not build: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .expect("cargo should report the program it built")
}
