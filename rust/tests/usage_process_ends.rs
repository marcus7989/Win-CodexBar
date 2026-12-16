//! A hanging Claude CLI probe runs in `spawn_blocking`. With several providers
//! the process must still end once the command deadline has answered, before a
//! caller's 40 s.

use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn usage_ends_while_a_claude_probe_still_hangs() {
    let home = tempfile::tempdir().unwrap();
    // It keeps printing, so no idle timeout ends the probe early.
    #[cfg(unix)]
    let claude = {
        use std::os::unix::fs::PermissionsExt;
        let path = home.path().join("claude");
        let script = "#!/bin/sh\nwhile :; do echo 'Loading usage data'; sleep 1; done\n";
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    #[cfg(windows)]
    let claude = {
        let path = home.path().join("claude.cmd");
        let script = "@echo off\r\n:loop\r\necho Loading usage data\r\nping -n 2 127.0.0.1 >nul\r\ngoto loop\r\n";
        std::fs::write(&path, script).unwrap();
        path
    };

    // Two providers; Z.ai has no CLI source and fails at once.
    let settings = home.path().join("settings.json");
    std::fs::write(&settings, r#"{"enabled_providers":["claude","zai"]}"#).unwrap();

    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_codexbar"))
        .args(["usage", "--source", "cli", "--format", "json"])
        .env("CLAUDE_BINARY", &claude)
        .env("HOME", home.path())
        .env("CODEXBAR_CONFIG", &settings)
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    let took = started.elapsed();

    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("\"timeout\""), "{text}");
    assert!(text.contains("\"zai\""), "{text}");
    assert!(
        took < Duration::from_secs(40),
        "the process ran for {took:?}"
    );
}
