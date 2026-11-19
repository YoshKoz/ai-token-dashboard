use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{Datelike, Local, TimeZone, Utc};
use dirs::{data_local_dir, home_dir};
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;
use tokio::task;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct HermesAdapter;

fn db_path() -> Option<PathBuf> {
    let candidates = [
        data_local_dir().map(|dir| dir.join("hermes").join("state.db")),
        home_dir().map(|home| home.join(".hermes").join("state.db")),
    ];
    candidates.into_iter().flatten().find(|path| path.exists())
}

/// `model.provider` from the config.yaml next to state.db.
fn default_provider(db: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(db.with_file_name("config.yaml")).ok()?;
    let mut in_model = false;
    for line in text.lines() {
        if !line.starts_with(' ') && !line.is_empty() {
            in_model = line.trim_end() == "model:";
            continue;
        }
        if in_model {
            if let Some(v) = line.trim().strip_prefix("provider:") {
                return Some(v.trim().trim_matches(['"', '\'']).to_string());
            }
        }
    }
    None
}

/// Local-midnight and first-of-month as epoch seconds (hermes stores started_at as REAL epoch secs).
fn today_month_start_secs() -> (f64, f64) {
    let now = Local::now();
    let today = Local
        .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp() as f64)
        .unwrap_or(0.0);
    let month = Local
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp() as f64)
        .unwrap_or(0.0);
    (today, month)
}

fn query(db: &PathBuf, since: f64) -> Result<TokenBreakdown> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db.display()))?;
    conn.pragma_update(None, "query_only", "true").ok();
    let mut stmt = conn.prepare(
        "SELECT COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), \
         COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(cache_read_tokens),0), \
         COALESCE(SUM(COALESCE(actual_cost_usd, estimated_cost_usd, 0)),0) \
         FROM sessions WHERE started_at >= ?1",
    )?;
    let row = stmt.query_row([since], |r| {
        Ok(TokenBreakdown {
            input: r.get::<_, i64>(0)? as u64,
            output: r.get::<_, i64>(1)? as u64,
            cache_creation: r.get::<_, i64>(2)? as u64,
            cache_read: r.get::<_, i64>(3)? as u64,
            cost_usd: r.get::<_, f64>(4)?,
            // estimated_cost_usd may be mixed in; treat as approximate
            cost_exact: false,
        })
    })?;
    Ok(row)
}

#[async_trait]
impl Adapter for HermesAdapter {
    fn id(&self) -> &'static str {
        "hermes"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("hermes-agent")
            .or_else(|_| which::which("hermes"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let Some(db) = db_path() else {
            let status = if binary.is_some() {
                AppStatus::InstalledNoSource
            } else {
                AppStatus::NotInstalled
            };
            return Ok(AppInfo {
                id: "hermes",
                display_name: "Hermes",
                binary_path: binary,
                version: None,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status,
                status_message: "state.db not found".to_string(),
                plan: None,
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        };

        let plan = default_provider(&db).map(|p| match p.as_str() {
            "llama-server" | "llama.cpp" | "ollama" | "lmstudio" => "local".to_string(),
            _ => p,
        });
        let source = db.to_string_lossy().to_string();
        let (today_s, month_s) = today_month_start_secs();
        let db2 = db.clone();
        let (today, month) = task::spawn_blocking(move || -> Result<_> {
            Ok((query(&db2, today_s)?, query(&db, month_s)?))
        })
        .await
        .context("spawn_blocking panicked")??;

        Ok(AppInfo {
            id: "hermes",
            display_name: "Hermes",
            binary_path: binary,
            version: None,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status: AppStatus::Active {
                // Some(zeros) when the DB exists but has no usage in the period —
                // shows today:0 / tokens 0 instead of an ambiguous "─".
                today: Some(today),
                month: Some(month),
                session_util: None,
                week_util: None,
                all_utils: vec![],
                source,
                confidence: Confidence::High,
            },
            status_message: String::new(),
            plan,
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}
