use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use tokio::task;

use crate::adapters::opencode_shared::{self, SessionFilter};
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct GoAdapter;

#[async_trait]
impl Adapter for GoAdapter {
    fn id(&self) -> &'static str {
        "go"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("opencode")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let version = detect_version(&binary).await;

        let db_path = opencode_shared::find_db_path();

        let Some(db_path) = db_path else {
            let status = if binary.is_some() {
                AppStatus::InstalledNoSource
            } else {
                AppStatus::NotInstalled
            };
            return Ok(AppInfo {
                id: "go",
                display_name: "OpenCode Go",
                binary_path: binary,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status,
                status_message: "database not found".to_string(),
                plan: Some("Go".to_string()),
                subscription_cost_eur: cfg.subscription_cost_eur,
                last_updated: Utc::now(),
            });
        };

        let source = db_path.to_string_lossy().to_string();
        let (today_start_ms, month_start_ms) = opencode_shared::today_month_start_ms();
        let provider_id = "opencode-go".to_string();

        let (mut today, mut month) = task::spawn_blocking(move || {
            opencode_shared::query_sessions_by_provider(
                &db_path,
                &provider_id,
                today_start_ms,
                month_start_ms,
                SessionFilter::All,
            )
        })
        .await
        .context("spawn_blocking panicked")??;

        // Go is a flat $10/mo subscription — DB cost values are internal usage-budget
        // accounting against the $60/mo limit, not actual charges.
        today.cost_usd = 0.0;
        today.cost_exact = false;
        month.cost_usd = 0.0;
        month.cost_exact = false;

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

        Ok(AppInfo {
            id: "go",
            display_name: "OpenCode Go",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status: AppStatus::Active {
                today: if today.is_empty() { None } else { Some(today) },
                month: if month.is_empty() { None } else { Some(month) },
                session_util: None,
                week_util: None,
                all_utils: vec![],
                source,
                confidence: Confidence::High,
            },
            status_message: String::new(),
            plan: Some("Go".to_string()),
            subscription_cost_eur: cfg.subscription_cost_eur,
            last_updated: Utc::now(),
        })
    }
}

async fn detect_version(binary: &Option<String>) -> Option<String> {
    let bin = binary.as_deref()?;
    let out = tokio::process::Command::new(bin)
        .arg("--version")
        .output()
        .await
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
}
