use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeZone, Utc};
use dirs::home_dir;
use regex::Regex;
use std::time::{Duration, UNIX_EPOCH};

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct AntigravityAdapter;

#[async_trait]
impl Adapter for AntigravityAdapter {
    fn id(&self) -> &'static str {
        "antigravity"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("agy")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let log_dir = home_dir().map(|h| h.join(".gemini").join("antigravity-cli").join("log"));
        let quota_error = binary
            .as_ref()
            .and(log_dir.as_ref())
            .and_then(|d| find_quota_error(d));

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

        let (status, msg) = if let Some((reset_at, source)) = quota_error {
            (
                AppStatus::QuotaExhausted {
                    reset_at: Some(reset_at),
                    source,
                },
                "quota exhausted (RESOURCE_EXHAUSTED in CLI log)".to_string(),
            )
        } else if !today.is_empty() || !month.is_empty() {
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
                "installed — no local token usage data".to_string(),
            )
        } else {
            (AppStatus::NotInstalled, "not installed".to_string())
        };

        Ok(AppInfo {
            id: "antigravity",
            display_name: "Antigravity",
            binary_path: binary,
            version: None,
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

/// Parse ~/.gemini/antigravity-cli/log/cli-*.log for RESOURCE_EXHAUSTED quota errors.
fn find_quota_error(log_dir: &std::path::Path) -> Option<(DateTime<Utc>, String)> {
    let re = Regex::new(r"Resets in (?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?").ok()?;

    // Antigravity uses a ~7-day quota window; look back 8 days
    let cutoff = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(8 * 24 * 3600))
        .unwrap_or(UNIX_EPOCH);

    let mut best: Option<(u64, String, Duration)> = None;

    for entry in std::fs::read_dir(log_dir).ok()?.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("cli-") || !name_str.ends_with(".log") {
            continue;
        }

        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let mtime = match meta.modified() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if mtime < cutoff {
            continue;
        }

        let path = entry.path();
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => continue,
        };

        if !content.contains("RESOURCE_EXHAUSTED") || !content.contains("quota reached") {
            continue;
        }

        // Use the last occurrence — most recent error has the most accurate reset time
        let last_line = content
            .lines()
            .filter(|l| l.contains("RESOURCE_EXHAUSTED") && l.contains("Resets in"))
            .last()?;

        let caps = re.captures(last_line)?;
        let hours: u64 = caps
            .get(1)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let mins: u64 = caps
            .get(2)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let secs: u64 = caps
            .get(3)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let reset_after = Duration::from_secs(hours * 3600 + mins * 60 + secs);

        // Prefer log line timestamp over file mtime — more accurate reference point
        let base_time = parse_log_timestamp(last_line)
            .map(|dt| {
                dt.duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            })
            .unwrap_or_else(|| {
                mtime
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            });

        if best
            .as_ref()
            .map(|(t, _, _)| base_time > *t)
            .unwrap_or(true)
        {
            best = Some((base_time, path.to_string_lossy().into_owned(), reset_after));
        }
    }

    let (base_secs, source, reset_after) = best?;
    let reset_at = DateTime::from_timestamp((base_secs + reset_after.as_secs()) as i64, 0)?;

    if reset_at > Utc::now() {
        Some((reset_at, source))
    } else {
        None
    }
}

/// Parse "E0531 13:46:41.888313 ..." log line timestamp → SystemTime.
/// Falls back to None if the format doesn't match.
fn parse_log_timestamp(line: &str) -> Option<std::time::SystemTime> {
    // Format: E<MMDD> <HH:MM:SS.ffffff> ...
    let rest = line.strip_prefix('E')?;
    let mut parts = rest.splitn(3, ' ');
    let mmdd = parts.next()?;
    let time_part = parts.next()?;
    if mmdd.len() != 4 {
        return None;
    }
    let month: u32 = mmdd[..2].parse().ok()?;
    let day: u32 = mmdd[2..].parse().ok()?;
    let time_str = time_part.split('.').next()?;
    let year = Local::now().year();
    let full = format!("{:04}-{:02}-{:02} {}", year, month, day, time_str);
    let naive = NaiveDateTime::parse_from_str(&full, "%Y-%m-%d %H:%M:%S").ok()?;
    let local_dt = Local.from_local_datetime(&naive).single()?;
    let unix = local_dt.timestamp() as u64;
    Some(std::time::UNIX_EPOCH + Duration::from_secs(unix))
}
