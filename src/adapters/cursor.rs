use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use dirs::home_dir;
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence};

pub struct CursorAdapter;

#[async_trait]
impl Adapter for CursorAdapter {
    fn id(&self) -> &'static str {
        "cursor"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("cursor")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let version = detect_version(&binary).await;
        let state_db = state_db_path();
        let plan = state_db.as_ref().and_then(|p| read_plan(p).ok().flatten());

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
                last_updated: Utc::now(),
            });
        };

        let source = state_db
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "~/.config/Cursor/User/globalStorage/state.vscdb not found".into());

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
                month: None,
                session_util: None,
                week_util: None,
                all_utils: vec![],
                source,
                confidence: Confidence::High,
            },
            status_message: "local state found; no local token counters exposed".to_string(),
            plan,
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
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.lines().next().map(|l| l.trim().to_string())
}

fn state_db_path() -> Option<PathBuf> {
    let path = home_dir()?
        .join(".config")
        .join("Cursor")
        .join("User")
        .join("globalStorage")
        .join("state.vscdb");
    path.exists().then_some(path)
}

fn read_plan(db_path: &PathBuf) -> Result<Option<String>> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;
    conn.pragma_update(None, "query_only", "true")?;
    let mut stmt =
        conn.prepare("SELECT value FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipType'")?;
    let mut rows = stmt.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let plan: String = row.get(0)?;
    Ok(Some(plan))
}
