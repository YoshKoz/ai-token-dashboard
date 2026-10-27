use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeZone, Utc};
use dirs::home_dir;
use regex::Regex;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use walkdir::WalkDir;

use crate::adapters::Adapter;
use crate::config::expand_tilde;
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

        let now = Local::now();
        let today_start = Local
            .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
            .single()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        let month_start = Local
            .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
            .single()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);

        let log_paths = resolve_log_paths(cfg);
        let (scanned_today, scanned_month, source_files) =
            scan_transcripts(&log_paths, &today_start, &month_start).await;

        let mut today = scanned_today;
        let mut month = scanned_month;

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

        let active_source = if !usage_windows.is_empty() {
            if source_files > 0 {
                format!("agy -p /usage + brain/ ({} transcripts)", source_files)
            } else {
                "agy -p /usage".to_string()
            }
        } else if source_files > 0 {
            format!("brain/ ({} transcripts)", source_files)
        } else {
            "manual override".to_string()
        };

        let (status, msg) = if let Some((reset_at, source)) = quota_error {
            (
                AppStatus::QuotaExhausted {
                    reset_at: Some(reset_at),
                    source,
                },
                "quota exhausted (RESOURCE_EXHAUSTED in CLI log)".to_string(),
            )
        } else if !usage_windows.is_empty() || !today.is_empty() || !month.is_empty() {
            (
                AppStatus::Active {
                    today: if today.is_empty() { None } else { Some(today) },
                    month: if month.is_empty() { None } else { Some(month) },
                    session_util: None,
                    week_util: None,
                    all_utils: usage_windows,
                    source: active_source,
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

        // AGY is the CLI name, not a subscription tier. No plan is exposed by
        // the available sources, so leave the plan column unknown.
        let plan = None;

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

fn resolve_log_paths(cfg: &AppConfig) -> Vec<PathBuf> {
    if !cfg.custom_log_paths.is_empty() {
        return cfg
            .custom_log_paths
            .iter()
            .map(|p| expand_tilde(p))
            .collect();
    }
    let mut paths = vec![];
    if let Some(h) = home_dir() {
        let brain = h.join(".gemini").join("antigravity-cli").join("brain");
        if brain.exists() {
            paths.push(brain);
        }
    }
    paths
}

async fn scan_transcripts(
    paths: &[PathBuf],
    today_start: &DateTime<Utc>,
    month_start: &DateTime<Utc>,
) -> (TokenBreakdown, TokenBreakdown, usize) {
    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();
    let mut file_count = 0;

    let month_start_sys = UNIX_EPOCH + Duration::from_secs(month_start.timestamp().max(0) as u64);

    for base_dir in paths {
        if !base_dir.exists() {
            continue;
        }
        for entry in WalkDir::new(base_dir)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if entry.file_name() != "transcript.jsonl" {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    if mtime < month_start_sys {
                        continue;
                    }
                }
            }
            if let Ok((t, m)) = parse_transcript_file(entry.path(), today_start, month_start).await
            {
                today.add(&t);
                month.add(&m);
                file_count += 1;
            }
        }
    }
    (today, month, file_count)
}

async fn parse_transcript_file(
    path: &std::path::Path,
    today_start: &DateTime<Utc>,
    month_start: &DateTime<Utc>,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let file = tokio::fs::File::open(path).await?;
    let reader = BufReader::new(file);
    let mut lines = reader.lines();

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();

    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let Ok(v): Result<serde_json::Value, _> = serde_json::from_str(line) else {
            continue;
        };

        if v.get("type").and_then(|t| t.as_str()) != Some("PLANNER_RESPONSE") {
            continue;
        }

        let ts = match v
            .get("created_at")
            .and_then(|t| t.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
        {
            Some(t) => t,
            None => continue,
        };

        let input = v.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let output = v.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        let cache_read = v
            .get("cache_read_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_creation = v
            .get("cache_creation_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let breakdown = TokenBreakdown {
            input,
            output,
            cache_creation,
            cache_read,
            cost_usd: 0.0,
            cost_exact: false,
        };

        if ts >= *today_start {
            today.add(&breakdown);
        }
        if ts >= *month_start {
            month.add(&breakdown);
        }
    }

    Ok((today, month))
}
