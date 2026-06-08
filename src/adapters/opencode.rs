use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{Datelike, Local, TimeZone, Utc};
use dirs::home_dir;
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;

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
        let version = detect_version(&binary).await;

        let db_path = find_db_path();

        let Some(db_path) = db_path else {
            let status = if binary.is_some() {
                AppStatus::InstalledNoSource
            } else {
                AppStatus::NotInstalled
            };
            return Ok(AppInfo {
                id: "opencode",
                display_name: "OpenCode",
                binary_path: binary,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status,
                status_message: "database not found".to_string(),
                plan: None,
                last_updated: Utc::now(),
            });
        };

        let local_now = Local::now();
        let today_start_ms = Local
            .with_ymd_and_hms(
                local_now.year(),
                local_now.month(),
                local_now.day(),
                0,
                0,
                0,
            )
            .single()
            .map(|dt| dt.timestamp_millis())
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let month_start_ms = Local
            .with_ymd_and_hms(local_now.year(), local_now.month(), 1, 0, 0, 0)
            .single()
            .map(|dt| dt.timestamp_millis())
            .unwrap_or_else(|| Utc::now().timestamp_millis());

        let source = db_path.to_string_lossy().to_string();

        let (mut today, mut month) = tokio::task::spawn_blocking(move || {
            query_tokens(&db_path, today_start_ms, month_start_ms)
        })
        .await
        .context("spawn_blocking panicked")??;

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

        Ok(AppInfo {
            id: "opencode",
            display_name: "OpenCode",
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
            plan: None,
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

fn find_db_path() -> Option<PathBuf> {
    let home = home_dir()?;
    let candidate = home.join(".local/share/opencode/opencode.db");
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

fn query_tokens(
    db_path: &PathBuf,
    today_start_ms: i64,
    month_start_ms: i64,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;

    // Belt-and-suspenders: ensure we're read-only
    conn.pragma_update(None, "query_only", "true")
        .context("setting query_only pragma")?;

    let mut stmt = conn
        .prepare(
            "SELECT data, time_created FROM message \
             WHERE time_created >= ? \
             AND json_extract(data, '$.tokens') IS NOT NULL",
        )
        .context("preparing statement")?;

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();

    let rows = stmt
        .query_map([month_start_ms], |row| {
            let data: String = row.get(0)?;
            let time_created: i64 = row.get(1)?;
            Ok((data, time_created))
        })
        .context("executing query")?;

    for row in rows {
        let (data, time_created) = row.context("reading row")?;

        let v: serde_json::Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => continue,
        };

        let tokens = match v.get("tokens") {
            Some(t) => t,
            None => continue,
        };

        let input = tokens.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
        let output = tokens.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
        let reasoning = tokens
            .get("reasoning")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_write = tokens
            .get("cache")
            .and_then(|c| c.get("write"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_read = tokens
            .get("cache")
            .and_then(|c| c.get("read"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let cost_usd = v.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);

        let breakdown = TokenBreakdown {
            input: input + reasoning,
            output,
            cache_creation: cache_write,
            cache_read,
            cost_usd,
            cost_exact: true,
        };

        if time_created >= today_start_ms {
            today.add(&breakdown);
        }
        month.add(&breakdown);
    }

    Ok((today, month))
}
