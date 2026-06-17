use anyhow::{Context, Result};
use chrono::{Datelike, Local, TimeZone, Utc};
use dirs::home_dir;
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;

use crate::model::TokenBreakdown;

pub fn find_db_path() -> Option<PathBuf> {
    let home = home_dir()?;
    let candidate = home.join(".local/share/opencode/opencode.db");
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

/// Known free model IDs provided by OpenCode's public tier (no API key needed).
/// Zen and other paid models share the `opencode` providerID, so we distinguish them
/// by model ID.
const FREE_MODEL_IDS: &[&str] = &[
    "deepseek-v4-flash-free",
    "nemotron-3-ultra-free",
    "north-mini-code-free",
    "gpt-4-mini",
];

const KNOWN_PROVIDER_IDS: &[&str] = &["opencode", "opencode-go"];

pub enum SessionFilter {
    /// All sessions for the given providerID.
    All,
    /// Only known-free model IDs.
    FreeOnly,
    /// Exclude known-free model IDs (paid/Zen models only).
    PaidOnly,
}

/// Sum sessions whose providerID is NOT in KNOWN_PROVIDER_IDS (opencode, opencode-go).
pub fn query_other_provider_sessions(
    db_path: &PathBuf,
    today_start_ms: i64,
    month_start_ms: i64,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;
    conn.pragma_update(None, "query_only", "true")
        .context("setting query_only pragma")?;

    let placeholders: Vec<String> = KNOWN_PROVIDER_IDS.iter().map(|_| "?".to_string()).collect();
    let sql = format!(
        "SELECT time_created, tokens_input, tokens_output, tokens_reasoning, \
         tokens_cache_read, tokens_cache_write, cost \
         FROM session WHERE time_created >= ? \
         AND json_extract(model, '$.providerID') NOT IN ({})",
        placeholders.join(",")
    );

    let mut stmt = conn.prepare(&sql).context("preparing statement")?;
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new(month_start_ms)];
    for id in KNOWN_PROVIDER_IDS {
        params.push(Box::new(*id));
    }
    let param_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();

    let rows = stmt
        .query_map(param_refs.as_slice(), |row| {
            let time_created: i64 = row.get(0)?;
            let tokens_input: u64 = row.get::<_, i64>(1)? as u64;
            let tokens_output: u64 = row.get::<_, i64>(2)? as u64;
            let tokens_reasoning: u64 = row.get::<_, i64>(3)? as u64;
            let tokens_cache_read: u64 = row.get::<_, i64>(4)? as u64;
            let tokens_cache_write: u64 = row.get::<_, i64>(5)? as u64;
            let cost: f64 = row.get(6)?;
            Ok((
                time_created,
                tokens_input,
                tokens_output,
                tokens_reasoning,
                tokens_cache_read,
                tokens_cache_write,
                cost,
            ))
        })
        .context("executing query")?;

    for row in rows {
        let (
            time_created,
            tokens_input,
            tokens_output,
            tokens_reasoning,
            tokens_cache_read,
            tokens_cache_write,
            cost,
        ) = row.context("reading row")?;
        let breakdown = TokenBreakdown {
            input: tokens_input + tokens_reasoning,
            output: tokens_output,
            cache_creation: tokens_cache_write,
            cache_read: tokens_cache_read,
            cost_usd: cost,
            cost_exact: true,
        };
        if time_created >= today_start_ms {
            today.add(&breakdown);
        }
        month.add(&breakdown);
    }

    Ok((today, month))
}

fn where_clause(filter: &SessionFilter) -> String {
    match filter {
        SessionFilter::All => {
            "time_created >= ? AND json_extract(model, '$.providerID') = ?".to_string()
        }
        SessionFilter::FreeOnly => {
            let ids: Vec<String> = FREE_MODEL_IDS
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect();
            format!(
                "time_created >= ? AND json_extract(model, '$.providerID') = ? \
                 AND json_extract(model, '$.id') IN ({})",
                ids.join(",")
            )
        }
        SessionFilter::PaidOnly => {
            let free_ids: Vec<String> = FREE_MODEL_IDS
                .iter()
                .map(|id| format!("'{}'", id.replace('\'', "''")))
                .collect();
            format!(
                "time_created >= ? AND json_extract(model, '$.providerID') = ? \
                 AND json_extract(model, '$.id') NOT IN ({})",
                free_ids.join(",")
            )
        }
    }
}

pub fn query_sessions_by_provider(
    db_path: &PathBuf,
    provider_id: &str,
    today_start_ms: i64,
    month_start_ms: i64,
    filter: SessionFilter,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;

    conn.pragma_update(None, "query_only", "true")
        .context("setting query_only pragma")?;

    let where_clause = where_clause(&filter);

    let sql = format!(
        "SELECT time_created, tokens_input, tokens_output, tokens_reasoning, \
         tokens_cache_read, tokens_cache_write, cost, model \
         FROM session WHERE {}",
        where_clause
    );

    let mut stmt = conn.prepare(&sql).context("preparing statement")?;

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();

    let params: [&dyn rusqlite::types::ToSql; 2] = [&month_start_ms, &provider_id];
    let rows = stmt
        .query_map(params, |row| {
            let time_created: i64 = row.get(0)?;
            let tokens_input: u64 = row.get::<_, i64>(1)? as u64;
            let tokens_output: u64 = row.get::<_, i64>(2)? as u64;
            let tokens_reasoning: u64 = row.get::<_, i64>(3)? as u64;
            let tokens_cache_read: u64 = row.get::<_, i64>(4)? as u64;
            let tokens_cache_write: u64 = row.get::<_, i64>(5)? as u64;
            let cost: f64 = row.get(6)?;
            Ok((
                time_created,
                tokens_input,
                tokens_output,
                tokens_reasoning,
                tokens_cache_read,
                tokens_cache_write,
                cost,
            ))
        })
        .context("executing query")?;

    for row in rows {
        let (
            time_created,
            tokens_input,
            tokens_output,
            tokens_reasoning,
            tokens_cache_read,
            tokens_cache_write,
            cost,
        ) = row.context("reading row")?;

        let breakdown = TokenBreakdown {
            input: tokens_input + tokens_reasoning,
            output: tokens_output,
            cache_creation: tokens_cache_write,
            cache_read: tokens_cache_read,
            cost_usd: cost,
            cost_exact: true,
        };

        if time_created >= today_start_ms {
            today.add(&breakdown);
        }
        month.add(&breakdown);
    }

    Ok((today, month))
}

pub fn today_month_start_ms() -> (i64, i64) {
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
    (today_start_ms, month_start_ms)
}
