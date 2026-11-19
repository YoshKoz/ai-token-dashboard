use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{Local, Utc};
use tokio::task;

use crate::adapters::opencode_shared::{self, SessionFilter};
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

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
        let version = opencode_shared::detect_version(&binary).await;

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
                plan: Some(cfg.plan.clone().unwrap_or_else(|| "Go".to_string())),
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        };

        let source = db_path.to_string_lossy().to_string();
        let (today_start_ms, month_start_ms) = opencode_shared::today_month_start_ms();
        let provider_id = "opencode-go".to_string();

        let db_for_query = db_path.clone();
        let (mut today, mut month) = task::spawn_blocking(move || {
            opencode_shared::stats_sessions_by_provider(
                &db_for_query,
                &provider_id,
                today_start_ms,
                month_start_ms,
                SessionFilter::All,
            )
        })
        .await
        .context("spawn_blocking panicked")??;

        // Go is a flat $10/mo subscription — DB cost values are internal usage-budget
        // accounting against the monthly spend cap, not actual charges. The spend
        // cap IS the real quota (token ratios are meaningless), so it drives a
        // budget window below; the cost column itself stays clean.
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

        // Allowance percentages live only in the opencode console; local stats
        // report $0 for Go. Reset times are fixed by the plan rules instead.
        let all_utils: Vec<UtilizationWindow> = vec![];
        let weekly_reset = opencode_shared::next_monday_utc();
        let renewal = cfg.billing_day.and_then(opencode_shared::next_billing_date);
        let next_reset = Some(renewal.map_or(weekly_reset, |r| r.min(weekly_reset)));
        let reset_note = match renewal {
            Some(r) => format!(
                "weekly limit resets Mon 00:00 UTC · monthly allowance resets {}",
                r.with_timezone(&Local).format("%b %-d")
            ),
            None => "weekly limit resets Mon 00:00 UTC".to_string(),
        };

        // Server-side rate-limit wall from the opencode log, if any.
        let hits = opencode_shared::recent_quota_hits(&db_path);
        let is_go = |h: &opencode_shared::QuotaHit| h.provider_id == "opencode-go";
        let (status, status_message) = if let Some(hit) = opencode_shared::active_hit(&hits, is_go)
        {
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
            let msg = opencode_shared::latest_hit(&hits, is_go)
                .map(|h| {
                    format!(
                        "quota hit {} (recovered)",
                        h.hit_at.with_timezone(&Local).format("%H:%M")
                    )
                })
                .unwrap_or(reset_note);
            (
                AppStatus::Active {
                    today: Some(today),
                    month: Some(month),
                    session_util: None,
                    week_util: None,
                    all_utils,
                    source,
                    confidence: Confidence::High,
                },
                msg,
            )
        };

        Ok(AppInfo {
            id: "go",
            display_name: "OpenCode Go",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message,
            plan: Some(cfg.plan.clone().unwrap_or_else(|| "Go".to_string())),
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset,
            last_updated: Utc::now(),
        })
    }
}
