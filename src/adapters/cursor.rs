use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Months, Utc};
use dirs::{config_dir, home_dir};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

use crate::adapters::opencode_shared;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

pub struct CursorAdapter;

#[derive(Deserialize)]
struct CursorUsageWindow {
    #[serde(rename = "numRequests")]
    num_requests: u64,
    #[serde(rename = "numTokens")]
    num_tokens: u64,
    #[serde(rename = "maxRequestUsage")]
    max_request_usage: Option<u64>,
}

#[derive(Deserialize)]
struct CursorUsageResponse {
    #[serde(rename = "gpt-4")]
    gpt4: Option<CursorUsageWindow>,
    #[serde(rename = "startOfMonth")]
    start_of_month: Option<DateTime<Utc>>,
}

#[async_trait]
impl Adapter for CursorAdapter {
    fn id(&self) -> &'static str {
        "cursor"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("cursor")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let version = opencode_shared::detect_version(&binary).await;
        let state_db = state_db_path();
        let plan = state_db.as_ref().and_then(|p| {
            read_db_value(p, "cursorAuth/stripeMembershipType")
                .ok()
                .flatten()
        });
        let access_token = state_db
            .as_ref()
            .and_then(|p| read_db_value(p, "cursorAuth/accessToken").ok().flatten());

        let Some(binary_path) = binary else {
            return Ok(AppInfo {
                id: "cursor",
                display_name: "Cursor",
                binary_path: None,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status: AppStatus::NotInstalled,
                status_message: "not installed".to_string(),
                plan,
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        };

        let source = state_db
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "state.vscdb not found".into());

        let (month_tokens, all_utils, status_message) = if let Some(token) = access_token {
            match fetch_usage(&token).await {
                Ok(usage) => build_status_from_usage(usage, plan.as_deref()),
                Err(e) => {
                    let err_str = format!("{e:#}");
                    let msg = if err_str.contains("401") {
                        "token expired (open Cursor to refresh)".to_string()
                    } else {
                        format!("usage API error: {err_str}")
                    };
                    (None, vec![], msg)
                }
            }
        } else {
            (None, vec![], "no auth token in state.vscdb".to_string())
        };

        Ok(AppInfo {
            id: "cursor",
            display_name: "Cursor",
            binary_path: Some(binary_path),
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status: AppStatus::Active {
                today: None,
                month: month_tokens,
                session_util: None,
                week_util: None,
                all_utils,
                source,
                confidence: Confidence::High,
            },
            status_message,
            plan,
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}

fn build_status_from_usage(
    usage: CursorUsageResponse,
    _plan: Option<&str>,
) -> (Option<TokenBreakdown>, Vec<UtilizationWindow>, String) {
    let Some(gpt4) = usage.gpt4 else {
        return (None, vec![], String::new());
    };

    let resets_at = usage
        .start_of_month
        .and_then(|t| t.checked_add_months(Months::new(1)))
        .unwrap_or_else(Utc::now);

    let month_tokens = if gpt4.num_tokens > 0 {
        Some(TokenBreakdown {
            input: gpt4.num_tokens,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: false,
        })
    } else {
        None
    };

    // Only the API's real limit is meaningful; plan-based guesses would create
    // a quota bar even when Cursor's plan metering has changed.
    let max_requests = gpt4.max_request_usage;

    let util_windows = if let Some(limit) = max_requests {
        let utilization = (gpt4.num_requests as f64 / limit as f64 * 100.0).min(100.0);
        vec![UtilizationWindow {
            utilization,
            resets_at,
            label: "mo-req".to_string(),
        }]
    } else {
        vec![]
    };

    let msg = if max_requests.is_none() && gpt4.num_requests > 0 {
        format!("{}req used (limit unknown)", gpt4.num_requests)
    } else {
        String::new()
    };

    (month_tokens, util_windows, msg)
}

async fn fetch_usage(access_token: &str) -> Result<CursorUsageResponse> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let resp = client
        .get("https://api2.cursor.sh/auth/usage")
        .header("Authorization", format!("Bearer {}", access_token))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }
    Ok(resp.json::<CursorUsageResponse>().await?)
}

fn state_db_path() -> Option<PathBuf> {
    let candidates = [
        config_dir().map(|dir| {
            dir.join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb")
        }),
        home_dir().map(|home| {
            home.join(".config")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb")
        }),
    ];
    candidates.into_iter().flatten().find(|path| path.exists())
}

fn read_db_value(db_path: &PathBuf, key: &str) -> Result<Option<String>> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;
    conn.pragma_update(None, "query_only", "true")?;
    let mut stmt = conn.prepare("SELECT value FROM ItemTable WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let val: String = row.get(0)?;
    Ok(Some(val))
}

#[cfg(test)]
mod tests {
    use super::{build_status_from_usage, CursorUsageResponse, CursorUsageWindow};
    use chrono::{TimeZone, Utc};

    #[test]
    fn missing_request_limit_shows_count_without_a_quota_bar() {
        let usage = CursorUsageResponse {
            gpt4: Some(CursorUsageWindow {
                num_requests: 20,
                num_tokens: 0,
                max_request_usage: None,
            }),
            start_of_month: Some(Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap()),
        };
        let (_month, windows, message) = build_status_from_usage(usage, Some("free"));
        assert!(windows.is_empty());
        assert_eq!(message, "20req used (limit unknown)");
    }

    #[test]
    fn api_request_limit_still_produces_a_quota_bar() {
        let usage = CursorUsageResponse {
            gpt4: Some(CursorUsageWindow {
                num_requests: 20,
                num_tokens: 0,
                max_request_usage: Some(100),
            }),
            start_of_month: Some(Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap()),
        };
        let (_month, windows, _message) = build_status_from_usage(usage, Some("pro"));
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].utilization, 20.0);
    }
}
