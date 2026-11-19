use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{Local, Utc};
use tokio::task;

use crate::adapters::opencode_shared;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct OpenCodeOtherAdapter;

#[async_trait]
impl Adapter for OpenCodeOtherAdapter {
    fn id(&self) -> &'static str {
        "opencode_other"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("opencode")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let version = opencode_shared::detect_version(&binary).await;

        let db_path = opencode_shared::find_db_path();

        let Some(db_path) = db_path else {
            return Ok(AppInfo {
                id: "opencode_other",
                display_name: "OpenCode (Other)",
                binary_path: binary,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status: AppStatus::NotInstalled,
                status_message: "database not found".to_string(),
                plan: None,
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        };

        let source = db_path.to_string_lossy().to_string();
        let (today_start_ms, month_start_ms) = opencode_shared::today_month_start_ms();

        let db_for_query = db_path.clone();
        let (mut today, mut month) = task::spawn_blocking(move || {
            opencode_shared::stats_other_provider_sessions(
                &db_for_query,
                today_start_ms,
                month_start_ms,
            )
        })
        .await
        .context("spawn_blocking panicked")??;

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

        let is_empty = today.is_empty() && month.is_empty();

        // Server-side rate-limit wall from the opencode log, if any — takes
        // precedence so a live quota wall is never hidden behind token sums.
        let hits = opencode_shared::recent_quota_hits(&db_path);
        let is_other =
            |h: &opencode_shared::QuotaHit| !opencode_shared::provider_is_known(&h.provider_id);
        let active = opencode_shared::active_hit(&hits, is_other);

        let status = if let Some(hit) = active {
            AppStatus::QuotaExhausted {
                reset_at: Some(hit.reset_at),
                source: format!("opencode.log ({})", hit.session_id),
            }
        } else if is_empty {
            AppStatus::InstalledNoSource
        } else {
            AppStatus::Active {
                today: if today.is_empty() { None } else { Some(today) },
                month: if month.is_empty() { None } else { Some(month) },
                session_util: None,
                week_util: None,
                all_utils: vec![],
                source,
                confidence: Confidence::High,
            }
        };
        let status_message = if let Some(hit) = active {
            format!(
                "rate-limited at {} — retrying",
                hit.hit_at.with_timezone(&Local).format("%H:%M")
            )
        } else if is_empty {
            "no sessions with custom providers".to_string()
        } else {
            opencode_shared::latest_hit(&hits, is_other)
                .map(|h| {
                    format!(
                        "quota hit {} (recovered)",
                        h.hit_at.with_timezone(&Local).format("%H:%M")
                    )
                })
                .unwrap_or_default()
        };

        Ok(AppInfo {
            id: "opencode_other",
            display_name: "OpenCode (Other)",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message,
            plan: None,
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}
