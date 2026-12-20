//! Exercise the app's config commands in a disposable profile. No provider fetch.
use codexbar::{
    core::{ProviderAccountData, ProviderId, TokenAccount, TokenAccountStore},
    secure_file,
    settings::{ApiKeys, Settings},
};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const ACTIVATE: &[&str] = &["set-api-key", "--provider", "mistral", "--stdin"];
const CLEAR: &[&str] = &["clear-credential", "--provider", "mistral", "--api-key"];
const WEB: &[&str] = &["set-source", "--provider", "mistral", "--source", "web"];

fn config(home: &Path, args: &[&str]) -> Result<Settings, ()> {
    let file = home.join("settings.json");
    assert!(file.is_file() && file.parent() == Some(home));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_codexbar"));
    cmd.env_clear().env("CODEXBAR_CONFIG", &file);
    for var in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "CODEX_HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
    ] {
        cmd.env(var, home);
    }
    let mut child = cmd
        .arg("config")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    if args.contains(&"--stdin") {
        child.stdin.take().unwrap().write_all(b"synthetic").unwrap();
    }
    if !child.wait().unwrap().success() {
        return Err(());
    }
    Ok(serde_json::from_str(&secure_file::read_string(&file).unwrap()).unwrap())
}

#[test]
fn mistral_activation_selects_the_key_and_preserves_named_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::write(home.join("settings.json"), "{}").unwrap();
    let id = ProviderId::Mistral;
    let store = TokenAccountStore::with_path(home.join("token-accounts.json"));
    let mut accounts = ProviderAccountData::new();
    accounts.add_account(TokenAccount::new("A", "fake=a"));
    accounts.add_account(TokenAccount::new("B", "fake=b"));
    accounts.set_active(1);
    store.save_provider(id, &accounts).unwrap();
    let before = std::fs::read(home.join("token-accounts.json")).unwrap();
    let run = |args: &[&str]| config(home, args).unwrap();
    run(WEB);
    let stored = run(&["set-api-key", "mistral", "--stdin", "--no-enable"]);
    assert_eq!(stored.usage_source(id), "web");
    assert!(!stored.is_provider_enabled(id));
    run(&["enable", "mistral"]);
    let active = run(ACTIVATE);
    assert!(active.is_provider_enabled(id));
    assert_eq!(active.usage_source(id), "oauth");
    assert_eq!(run(CLEAR).usage_source(id), "auto");
    assert_eq!(run(ACTIVATE).usage_source(id), "oauth");
    assert_eq!(run(WEB).usage_source(id), "web");
    assert_eq!(run(CLEAR).usage_source(id), "web");
    run(&["set-source", "commandcode", "--source", "web"]);
    let other = run(&["set-api-key", "commandcode", "--stdin"]);
    assert_eq!(other.usage_source(ProviderId::CommandCode), "web");
    assert_eq!(other.usage_source(id), "web");
    run(ACTIVATE);
    let keys: ApiKeys =
        serde_json::from_str(&secure_file::read_string(&home.join("api_keys.json")).unwrap())
            .unwrap();
    assert!(keys.has_key("commandcode") && keys.has_key("mistral"));
    assert!(before == std::fs::read(home.join("token-accounts.json")).unwrap());
}

#[test]
fn mistral_activation_never_replaces_unreadable_stores() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let settings = home.join("settings.json");
    let keys = home.join("api_keys.json");
    std::fs::write(&settings, "{}").unwrap();
    let malformed = r#"{"keys":{"openrouter":{"api_key":"fixture","saved_at":"now"},"other":0}}"#;
    secure_file::write_string(&keys, malformed).unwrap();
    let before = std::fs::read(&keys).unwrap();
    assert!(config(home, ACTIVATE).is_err());
    assert!(config(home, &["set-api-key", "mistral", "--stdin", "--no-enable"]).is_err());
    assert!(before == std::fs::read(&keys).unwrap());
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{}");
    std::fs::remove_file(&keys).unwrap();
    std::fs::write(&settings, "{").unwrap();
    assert!(config(home, ACTIVATE).is_err());
    assert!(!keys.exists());
}
