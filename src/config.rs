use anyhow::{Context, Result};
use dirs::{config_dir, home_dir};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub enabled: bool,
    pub hourly_limit_tokens: Option<u64>,
    pub daily_limit_tokens: Option<u64>,
    pub weekly_limit_tokens: Option<u64>,
    pub monthly_limit_tokens: Option<u64>,
    pub manual_today_tokens: Option<u64>,
    pub manual_month_tokens: Option<u64>,
    pub custom_log_paths: Vec<String>,
    /// Monthly subscription cost in EUR. When set, shown in cost column for subscription-based services.
    pub subscription_cost_eur: Option<f64>,
    /// Monthly spend budget in USD for usage-budget quota bars (e.g. OpenCode Go).
    pub monthly_budget_usd: Option<f64>,
    /// Env-style file holding this provider's API key, for providers with no
    /// CLI of their own (e.g. `~/code/mine/claude-tts/.env`).
    pub api_key_file: Option<String>,
    /// Day of month the subscription renews (from receipts), for monthly resets.
    pub billing_day: Option<u32>,
    /// Plan name override when the provider exposes none locally (e.g. `Go Plus`).
    pub plan: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            enabled: true,
            hourly_limit_tokens: None,
            daily_limit_tokens: None,
            weekly_limit_tokens: None,
            monthly_limit_tokens: None,
            manual_today_tokens: None,
            manual_month_tokens: None,
            custom_log_paths: vec![],
            subscription_cost_eur: None,
            monthly_budget_usd: None,
            api_key_file: None,
            billing_day: None,
            plan: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub refresh_seconds: u64,
    pub apps: HashMap<String, AppConfig>,
}

impl Default for Config {
    fn default() -> Self {
        let mut apps = HashMap::new();
        for id in &[
            "claude_code",
            "opencode",
            "go",
            "zen",
            "opencode_other",
            "gemini",
            "codex",
            "hermes",
            "llama_cpp",
            "cursor",
            "antigravity",
            "copilot",
            "deepseek",
            "elevenlabs",
            "anthropic_api",
            "desktop",
        ] {
            apps.insert(id.to_string(), AppConfig::default());
        }
        // Sensible defaults
        if let Some(app) = apps.get_mut("claude_code") {
            app.custom_log_paths = vec!["~/.claude/projects".to_string()];
            app.subscription_cost_eur = Some(20.0);
        }
        if let Some(app) = apps.get_mut("go") {
            app.subscription_cost_eur = Some(8.65); // $10/mo flat subscription
        }
        if let Some(app) = apps.get_mut("codex") {
            app.subscription_cost_eur = Some(18.40); // ChatGPT Plus ($20/mo)
        }
        if let Some(app) = apps.get_mut("elevenlabs") {
            app.subscription_cost_eur = Some(5.28);
        }
        Config {
            refresh_seconds: 5,
            apps,
        }
    }
}

impl Config {
    pub fn app(&self, id: &str) -> AppConfig {
        self.apps.get(id).cloned().unwrap_or_default()
    }
}

/// Folder for quota and state caches; `AI_TOKEN_DASHBOARD_CACHE` overrides the OS cache dir.
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AI_TOKEN_DASHBOARD_CACHE").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    dirs::cache_dir().map(|d| d.join("ai-token-dashboard"))
}

pub fn expand_tilde(path: &str) -> PathBuf {
    if let Some(stripped) = path.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(stripped);
        }
    }
    if path == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    }
    PathBuf::from(path)
}

pub fn load(override_path: Option<&Path>) -> Result<Config> {
    let path = match override_path {
        Some(p) => p.to_path_buf(),
        None => default_config_path(),
    };

    if !path.exists() {
        let config = Config::default();
        write_default(&path, &config)?;
        return Ok(config);
    }

    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("reading config {}", path.display()))?;
    let config: Config =
        toml::from_str(&content).with_context(|| format!("parsing config {}", path.display()))?;
    Ok(config)
}

fn write_default(path: &Path, config: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating config dir {}", parent.display()))?;
    }
    let content = toml::to_string_pretty(config).context("serializing default config")?;
    std::fs::write(path, content).with_context(|| format!("writing config {}", path.display()))?;
    tracing::info!("wrote default config to {}", path.display());
    Ok(())
}

fn default_config_path() -> PathBuf {
    config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join("ai-token-dashboard")
        .join("config.toml")
}
