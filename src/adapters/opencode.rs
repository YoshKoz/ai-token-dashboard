use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{Local, Utc};
use tokio::task;

use crate::adapters::opencode_shared::{self, SessionFilter};
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct OpenCodeAdapter;

#[async_trait]
impl Adapter for OpenCodeAdapter {
    fn id(&self) -> &'static str {
        "opencode"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("opencode")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let version = opencode_shared::detect_version(&binary).await;

        let db_path = opencode_shared::find_db_path();

        let Some(db_path) = db_path else {
            let status = if binary.is_some() {
                AppStatus::InstalledNoSource
            } else {
                AppStatus::NotInstalled
            };
            return Ok(AppInfo {
                id: "opencode",
                display_name: "OpenCode (Free)",
                binary_path: binary,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status,
                status_message: "database not found".to_string(),
                plan: Some("Free".to_string()),
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        };

        let source = db_path.to_string_lossy().to_string();
        let (today_start_ms, month_start_ms) = opencode_shared::today_month_start_ms();
        let provider_id = "opencode".to_string();

        let db_for_query = db_path.clone();
        let (mut today, mut month) = task::spawn_blocking(move || {
            opencode_shared::stats_sessions_by_provider(
                &db_for_query,
                &provider_id,
                today_start_ms,
                month_start_ms,
                SessionFilter::FreeOnly,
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

        // Server-side rate-limit wall from the opencode log, if any.
        let hits = opencode_shared::recent_quota_hits(&db_path);
        let is_free = |h: &opencode_shared::QuotaHit| {
            h.provider_id == "opencode" && opencode_shared::model_is_free(&h.model_id)
        };
        let (status, status_message) =
            if let Some(hit) = opencode_shared::active_hit(&hits, is_free) {
                (
                    AppStatus::QuotaExhausted {
                        reset_at: Some(hit.reset_at),
                        source: format!("opencode.log ({})", hit.session_id),
                    },
                    format!(
                        "rate-limited at {} — retrying",
                        hit.hit_at.with_timezone(&Local).format("%H:%M")
                    ),
                )
            } else {
                let msg = opencode_shared::latest_hit(&hits, is_free)
                    .map(|h| {
                        format!(
                            "quota hit {} (recovered)",
                            h.hit_at.with_timezone(&Local).format("%H:%M")
                        )
                    })
                    .unwrap_or_default();
                (
                    AppStatus::Active {
                        today: Some(today),
                        month: Some(month),
                        session_util: None,
                        week_util: None,
                        all_utils: vec![],
                        source,
                        confidence: Confidence::High,
                    },
                    msg,
                )
            };

        Ok(AppInfo {
            id: "opencode",
            display_name: "OpenCode (Free)",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message,
            plan: Some("Free".to_string()),
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}
