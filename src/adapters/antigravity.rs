use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeZone, Utc};
use dirs::home_dir;
use regex::Regex;
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

pub struct AntigravityAdapter;

// In-process cache for `agy -p /usage` results — the scrape spawns a CLI
// process; don't do it every refresh cycle.
type UsageCache = Option<(Instant, Vec<UtilizationWindow>)>;
static USAGE_CACHE: Mutex<UsageCache> = Mutex::new(None);
const USAGE_CACHE_TTL: Duration = Duration::from_secs(600);

/// Live quota via `agy -p '/usage'`.
///
/// The AGY CLI expands the /usage slash command locally in print mode and exits
/// without an agent turn. Output is tab-separated:
///   `Gemini Models\tWeekly Limit Remaining\t0%\t2026-09-10T09:10:26Z`
/// where the percentage is *remaining*, not used.
async fn scrape_agy_usage() -> Result<Vec<UtilizationWindow>> {
    {
        let guard = USAGE_CACHE.lock().unwrap();
        if let Some((at, windows)) = guard.as_ref() {
            if at.elapsed() < USAGE_CACHE_TTL {
                return Ok(windows.clone());
            }
        }
    }

    let out = tokio::time::timeout(
        Duration::from_secs(40),
        tokio::process::Command::new("agy")
            .args(["-p", "/usage", "--print-timeout", "30s"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("agy /usage timed out (40s)"))??;

    if !out.status.success() {
        bail!(
            "agy exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);

    let mut windows = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').map(str::trim).collect();
        if fields.len() < 4 {
            continue;
        }
        let name = fields[0];
        if name.is_empty() || !fields[2].ends_with('%') {
            continue;
        }
        let remaining: f64 = fields[2]
            .trim_end_matches('%')
            .parse()
            .context("parsing quota percentage")?;
        let resets_at = DateTime::parse_from_rfc3339(fields[3])
            .map(|dt| dt.with_timezone(&Utc))
            .context("parsing quota reset timestamp")?;
        // Short label for the bar: first word of the group name.
        let label = name.split([' ', '/']).next().unwrap_or(name).to_string();
        windows.push(UtilizationWindow {
            utilization: (100.0 - remaining).clamp(0.0, 100.0),
            resets_at,
            label,
        });
    }

    if windows.is_empty() {
        bail!("no quota lines found in agy /usage output");
    }

    *USAGE_CACHE.lock().unwrap() = Some((Instant::now(), windows.clone()));
    Ok(windows)
}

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

        // Live quota windows from the AGY CLI (empty if the scrape failed).
        let usage_windows = if binary.is_some() {
            scrape_agy_usage().await.unwrap_or_default()
        } else {
            vec![]
        };

        let (status, msg) = if let Some((reset_at, source)) = quota_error {
            (
                AppStatus::QuotaExhausted {
                    reset_at: Some(reset_at),
                    source,
                },
                "quota exhausted (RESOURCE_EXHAUSTED in CLI log)".to_string(),
            )
        } else if !usage_windows.is_empty() {
            (
                AppStatus::Active {
                    today: None,
                    month: None,
                    session_util: None,
                    week_util: None,
                    all_utils: usage_windows,
                    source: "agy -p /usage".to_string(),
                    confidence: Confidence::High,
                },
                String::new(),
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
                "installed — no live quota (agy /usage scrape failed; run `agy` → /usage)"
                    .to_string(),
            )
        } else {
            (AppStatus::NotInstalled, "not installed".to_string())
        };

        let plan = binary.as_ref().map(|_| "AGY".to_string());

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
            plan,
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
            .rfind(|l| l.contains("RESOURCE_EXHAUSTED") && l.contains("Resets in"))?;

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
