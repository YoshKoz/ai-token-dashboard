use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use dirs::home_dir;
use serde::Deserialize;
use std::path::PathBuf;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, TokenBreakdown, Confidence};

pub struct QwenCodeAdapter;

#[async_trait]
impl Adapter for QwenCodeAdapter {
    fn id(&self) -> &'static str {
        "qwen_code"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary_path = which::which("qwen-code")
            .or_else(|_| which::which("qwen_code"))
            .or_else(|_| which::which("qwen"))
            .ok()
            .or_else(find_vscode_companion_binary);
        let version = binary_path.as_ref().and_then(detect_package_version);
        let binary = binary_path.map(|p| p.to_string_lossy().into_owned());

        let data_dir_exists = home_dir()
            .map(|h| h.join(".qwen").exists() || h.join(".config").join("qwen").exists())
            .unwrap_or(false);

        let mut today = TokenBreakdown::default();
        let mut month = TokenBreakdown::default();

        // Apply manual overrides if present
        if let Some(manual_today) = cfg.manual_today_tokens {
            today = TokenBreakdown {
                input: manual_today,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost_usd: 0.0,
                cost_exact: false,
            };
        }
        if let Some(manual_month) = cfg.manual_month_tokens {
            month = TokenBreakdown {
                input: manual_month,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost_usd: 0.0,
                cost_exact: false,
            };
        }

        let (status, msg) = if !today.is_empty() || !month.is_empty() {
            (
                AppStatus::Active {
                    today: if today.is_empty() { None } else { Some(today) },
                    month: if month.is_empty() { None } else { Some(month) },
                    session_util: None,
                    week_util: None,
                    all_utils: vec![],
                    source: "manual override".to_string(),
                    confidence: Confidence::High,
                },
                String::new(),
            )
        } else if binary.is_some() {
            (
                AppStatus::InstalledNoSource,
                "installed — no local token usage data found".to_string(),
            )
        } else if data_dir_exists {
            (
                AppStatus::InstalledNoSource,
                "data dir found but no binary in PATH".to_string(),
            )
        } else {
            (AppStatus::NotInstalled, "not installed".to_string())
        };

        Ok(AppInfo {
            id: "qwen_code",
            display_name: "Qwen Code",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message: msg,
            plan: None,
            subscription_cost_eur: cfg.subscription_cost_eur,
            last_updated: Utc::now(),
        })
    }
}

fn find_vscode_companion_binary() -> Option<PathBuf> {
    let home = home_dir()?;
    let extensions = home.join(".vscode").join("extensions");
    for entry in std::fs::read_dir(extensions).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("qwenlm.qwen-code-vscode-ide-companion-") {
            continue;
        }
        let candidate = entry.path().join("dist").join("qwen-cli").join("cli.js");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

#[derive(Deserialize)]
struct PackageJson {
    version: Option<String>,
}

fn detect_package_version(binary_path: &PathBuf) -> Option<String> {
    let package_path = if binary_path.file_name().and_then(|n| n.to_str()) == Some("cli.js") {
        binary_path.parent()?.join("package.json")
    } else {
        binary_path.parent()?.join("package.json")
    };
    let content = std::fs::read_to_string(package_path).ok()?;
    let package: PackageJson = serde_json::from_str(&content).ok()?;
    package.version
}
