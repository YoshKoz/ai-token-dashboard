use ai_token_dashboard::config::{expand_tilde, load};
use tempfile::TempDir;

#[test]
fn test_default_written_on_first_run() {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("config.toml");

    assert!(!config_path.exists());
    let config = load(Some(&config_path)).unwrap();
    assert!(config_path.exists(), "default config should be written");
    assert_eq!(config.refresh_seconds, 5);
}

#[test]
fn test_loads_existing_config() {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("config.toml");

    std::fs::write(
        &config_path,
        r#"
refresh_seconds = 10

[apps.claude_code]
enabled = true
daily_limit_tokens = 500000
"#,
    )
    .unwrap();

    let config = load(Some(&config_path)).unwrap();
    assert_eq!(config.refresh_seconds, 10);
    let cc = config.app("claude_code");
    assert_eq!(cc.daily_limit_tokens, Some(500_000));
}

#[test]
fn test_tilde_expansion() {
    let home = dirs::home_dir().unwrap();
    let expanded = expand_tilde("~/.claude/projects");
    assert!(expanded.starts_with(&home));
    assert!(expanded.ends_with(".claude/projects"));
}

#[test]
fn test_no_tilde_unchanged() {
    let path = "/absolute/path/here";
    let expanded = expand_tilde(path);
    assert_eq!(expanded, std::path::PathBuf::from(path));
}
