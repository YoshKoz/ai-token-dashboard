use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Utc};
use dirs::home_dir;
use regex::Regex;
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use walkdir::WalkDir;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

// In-process cache
static STATUS_CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<UtilizationWindow>)>> =
    std::sync::Mutex::new(None);
const STATUS_CACHE_TTL: Duration = Duration::from_secs(300);
const STATUS_FILE_CACHE_TTL: Duration = Duration::from_secs(300);

pub struct GeminiAdapter;

#[async_trait]
impl Adapter for GeminiAdapter {
    fn id(&self) -> &'static str {
        "gemini"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("gemini")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let version = match binary.as_ref() {
            Some(b) => detect_version(b).await,
            None => None,
        };

        let data_dir_exists = home_dir()
            .map(|h| h.join(".gemini").exists())
            .unwrap_or(false);

        // Check for a recent quota-exhaustion error from the Gemini CLI
        let quota_error = find_quota_error();

        if let Some((reset_at, source)) = quota_error {
            return Ok(AppInfo {
                id: "gemini",
                display_name: "Gemini CLI",
                binary_path: binary,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status: AppStatus::QuotaExhausted {
                    reset_at: Some(reset_at),
                    source,
                },
                status_message: "quota exhausted (detected from CLI error file)".to_string(),
                plan: None,
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        }

        // Parse JSONL session files for token counts
        let local_now = Local::now();
        let today_start = Local
            .with_ymd_and_hms(
                local_now.year(),
                local_now.month(),
                local_now.day(),
                0,
                0,
                0,
            )
            .single()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        let month_start = Local
            .with_ymd_and_hms(local_now.year(), local_now.month(), 1, 0, 0, 0)
            .single()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);

        let (mut today, mut month) = parse_all_sessions(&today_start, &month_start).await;

        // Try to scrape live quota utilization and plan from a tmux session
        let (util, plan) = fetch_quota_util().await;

        let mut all_utils = vec![];
        if let Some(ref u) = util {
            all_utils.push(u.clone());
        }

        let has_util = util.is_some();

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

        let has_data = !today.is_empty() || !month.is_empty();

        let (status, msg) = if has_util || has_data {
            (
                AppStatus::Active {
                    today: if today.is_empty() { None } else { Some(today) },
                    month: if month.is_empty() { None } else { Some(month) },
                    session_util: util,
                    week_util: None,
                    all_utils,
                    source: "~/.gemini/tmp/**/chats/".to_string(),
                    confidence: if has_util || has_data {
                        Confidence::High
                    } else {
                        Confidence::Unknown
                    },
                },
                String::new(),
            )
        } else if binary.is_some() || data_dir_exists {
            let message = match latest_session_date() {
                Some(date) => format!("idle since {date}"),
                None => "no Gemini sessions found".to_string(),
            };
            (AppStatus::InstalledNoSource, message)
        } else {
            (AppStatus::NotInstalled, "not installed".to_string())
        };

        Ok(AppInfo {
            id: "gemini",
            display_name: "Gemini CLI",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message: msg,
            plan,
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}

// ── JSONL session parsing ─────────────────────────────────────────────────────

/// Newest session file date; a cheap mtime scan with no JSON parsing.
fn latest_session_date() -> Option<String> {
    let root = home_dir()?.join(".gemini").join("tmp");
    WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("jsonl"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()
        .map(|t| DateTime::<Local>::from(t).format("%Y-%m-%d").to_string())
}

async fn parse_all_sessions(
    today_start: &DateTime<Utc>,
    month_start: &DateTime<Utc>,
) -> (TokenBreakdown, TokenBreakdown) {
    let Some(home) = home_dir() else {
        return Default::default();
    };
    let tmp_root = home.join(".gemini").join("tmp");
    if !tmp_root.exists() {
        return Default::default();
    }

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();

    for entry in WalkDir::new(&tmp_root)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        // Only files under a chats/ subdirectory
        if !path.components().any(|c| c.as_os_str() == "chats") {
            continue;
        }

        // mtime skip: ignore files untouched before month start
        if let Ok(meta) = entry.metadata() {
            if let Ok(mtime) = meta.modified() {
                let mtime_secs = mtime
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if mtime_secs < month_start.timestamp() as u64 {
                    continue;
                }
            }
        }

        if let Ok((t, m)) = parse_session_file(path, today_start, month_start).await {
            today.add(&t);
            month.add(&m);
        }
    }

    (today, month)
}

async fn parse_session_file(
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
        let Ok(v): Result<Value, _> = serde_json::from_str(line) else {
            continue;
        };

        // Only assistant ("gemini") messages with token data
        if v.get("type").and_then(|t| t.as_str()) != Some("gemini") {
            continue;
        }
        let tokens = match v.get("tokens") {
            Some(t) => t,
            None => continue,
        };

        let ts = match v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
        {
            Some(t) => t,
            None => continue,
        };

        let input = tokens.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
        let output = tokens.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
        let cached = tokens.get("cached").and_then(|v| v.as_u64()).unwrap_or(0);
        let thoughts = tokens.get("thoughts").and_then(|v| v.as_u64()).unwrap_or(0);
        let total = tokens.get("total").and_then(|v| v.as_u64());

        let bd = gemini_breakdown(input, output, cached, thoughts, total);

        if ts >= *today_start {
            today.add(&bd);
        }
        if ts >= *month_start {
            month.add(&bd);
        }
    }

    Ok((today, month))
}

fn gemini_breakdown(
    input: u64,
    output: u64,
    cached: u64,
    thoughts: u64,
    total: Option<u64>,
) -> TokenBreakdown {
    // Gemini writes a source-computed total. Prefer it because cached tokens are
    // also itemized and can otherwise be double-counted in the dashboard total.
    if let Some(total) = total {
        let output = output.min(total);
        return TokenBreakdown {
            input: total.saturating_sub(output),
            output,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0, // Gemini Code Assist is subscription-based
            cost_exact: false,
        };
    }

    TokenBreakdown {
        input: input + thoughts,
        output,
        cache_creation: 0,
        cache_read: cached,
        cost_usd: 0.0, // Gemini Code Assist is subscription-based
        cost_exact: false,
    }
}

// ── Quota scraping via tmux ───────────────────────────────────────────────────

async fn fetch_quota_util() -> (Option<UtilizationWindow>, Option<String>) {
    // 1. In-process cache
    {
        let g = STATUS_CACHE.lock().unwrap();
        if let Some((at, ref u)) = *g {
            if at.elapsed() < STATUS_CACHE_TTL {
                return (u.clone(), read_cached_gemini_plan());
            }
        }
    }

    // 2. File cache
    if let Some(u) = read_file_cache() {
        *STATUS_CACHE.lock().unwrap() = Some((std::time::Instant::now(), Some(u.clone())));
        return (Some(u), read_cached_gemini_plan());
    }

    // 3. Live scrape
    let (result, plan) = match scrape_gemini_quota().await {
        Ok(pair) => pair,
        Err(e) => {
            tracing::debug!("gemini quota scrape failed: {}", e);
            (None, None)
        }
    };

    if result.is_some() {
        write_file_cache(result.as_ref());
    }
    if let Some(ref p) = plan {
        write_cached_gemini_plan(p);
    }
    *STATUS_CACHE.lock().unwrap() = Some((std::time::Instant::now(), result.clone()));
    (result, plan)
}

async fn scrape_gemini_quota() -> Result<(Option<UtilizationWindow>, Option<String>)> {
    which::which("tmux").map_err(|_| anyhow::anyhow!("tmux not found"))?;

    let session = format!("ai-dash-gemini-{}", std::process::id());

    tokio::process::Command::new("tmux")
        .args([
            "new-session",
            "-d",
            "-s",
            &session,
            "-x",
            "120",
            "-y",
            "40",
            "gemini",
        ])
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("tmux new-session: {}", e))?;

    let result = scrape_with_timeout(&session).await;

    let _ = tokio::process::Command::new("tmux")
        .args(["kill-session", "-t", &session])
        .output()
        .await;

    result
}

async fn scrape_with_timeout(session: &str) -> Result<(Option<UtilizationWindow>, Option<String>)> {
    let output = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let out = tmux_capture(session).await;
            if out.contains("% used") || out.contains("limit reached") {
                return out;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("gemini startup timeout"))?;

    let plan = parse_gemini_plan(&output);
    let util = parse_quota_output(&output).unwrap_or(None);
    Ok((util, plan))
}

/// Parse "Plan: Gemini Code Assist for individuals /upgrade" → "Free" or "Code Assist"
fn parse_gemini_plan(text: &str) -> Option<String> {
    let re = Regex::new(r"Plan:\s+(.+?)(?:\s+/\w+)?$").unwrap();
    for line in text.lines() {
        if let Some(caps) = re.captures(line.trim()) {
            let plan = caps.get(1)?.as_str().trim().to_string();
            // The free individual plan is "Gemini Code Assist for individuals"
            // Paid tiers are "Gemini Code Assist Standard" and "Gemini Code Assist Enterprise"
            let short = if plan.contains("Code Assist") && plan.contains("individuals") {
                "Free".to_string()
            } else if plan.contains("Code Assist") {
                "Code Assist".to_string()
            } else {
                plan
            };
            return Some(short);
        }
    }
    None
}

async fn tmux_capture(session: &str) -> String {
    tokio::process::Command::new("tmux")
        .args(["capture-pane", "-t", session, "-p"])
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

/// Parse "0% used", "42% used", or "limit reached" from the Gemini status bar.
/// "limit reached" → 100% utilization.
/// Reset time is not shown by Gemini — estimate as next local midnight (daily quota).
fn parse_quota_output(text: &str) -> Result<Option<UtilizationWindow>> {
    let re_used = Regex::new(r"(\d+)% used").unwrap();
    if let Some(caps) = re_used.captures(text) {
        let pct_used: f64 = match caps.get(1).and_then(|m| m.as_str().parse().ok()) {
            Some(v) => v,
            None => return Ok(None),
        };
        let resets_at = next_local_midnight();
        return Ok(Some(UtilizationWindow {
            utilization: pct_used,
            resets_at,
            label: "day".to_string(),
        }));
    }

    if text.contains("limit reached") || text.contains("quota exhausted") {
        let resets_at = next_local_midnight();
        return Ok(Some(UtilizationWindow {
            utilization: 100.0,
            resets_at,
            label: "day".to_string(),
        }));
    }

    Ok(None)
}

fn next_local_midnight() -> DateTime<Utc> {
    let local_now = Local::now();
    let tomorrow = local_now
        .date_naive()
        .succ_opt()
        .unwrap_or(local_now.date_naive());
    let midnight = NaiveTime::from_hms_opt(0, 0, 0).unwrap();
    Local
        .from_local_datetime(&tomorrow.and_time(midnight))
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(Utc::now)
}

// ── File cache ────────────────────────────────────────────────────────────────

fn cache_path() -> Option<std::path::PathBuf> {
    crate::config::cache_dir().map(|d| d.join("gemini_quota.json"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileCacheEntry {
    fetched_at_secs: u64,
    utilization: f64,
    resets_at: DateTime<Utc>,
}

fn read_file_cache() -> Option<UtilizationWindow> {
    let content = std::fs::read_to_string(cache_path()?).ok()?;
    let entry: FileCacheEntry = serde_json::from_str(&content).ok()?;
    if now_secs().saturating_sub(entry.fetched_at_secs) > STATUS_FILE_CACHE_TTL.as_secs() {
        return None;
    }
    Some(UtilizationWindow {
        utilization: entry.utilization,
        resets_at: entry.resets_at,
        label: "day".to_string(),
    })
}

fn write_file_cache(u: Option<&UtilizationWindow>) {
    let Some(u) = u else { return };
    let Some(path) = cache_path() else { return };
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let entry = FileCacheEntry {
        fetched_at_secs: now_secs(),
        utilization: u.utilization,
        resets_at: u.resets_at,
    };
    if let Ok(json) = serde_json::to_string(&entry) {
        let _ = std::fs::write(&path, json);
    }
}

fn plan_cache_path() -> Option<std::path::PathBuf> {
    crate::config::cache_dir().map(|d| d.join("gemini_plan.txt"))
}

fn read_cached_gemini_plan() -> Option<String> {
    std::fs::read_to_string(plan_cache_path()?)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_cached_gemini_plan(plan: &str) {
    let Some(path) = plan_cache_path() else {
        return;
    };
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::write(path, plan);
}

// ── Quota exhaustion detection from error files ───────────────────────────────

fn find_quota_error() -> Option<(DateTime<Utc>, String)> {
    let re_duration = Regex::new(r"reset after (?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?").ok()?;
    let tmp = std::path::Path::new("/tmp");
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(27 * 3600))
        .unwrap_or(UNIX_EPOCH);

    let mut best: Option<(SystemTime, String, Duration)> = None;

    for entry in std::fs::read_dir(tmp).ok()?.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("gemini-client-error-") || !name_str.ends_with(".json") {
            continue;
        }
        let meta = entry.metadata().ok()?;
        let mtime = meta.modified().ok()?;
        if mtime < cutoff {
            continue;
        }
        let content = std::fs::read_to_string(entry.path()).ok()?;
        if !content.contains("TerminalQuotaError") {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(&content).ok()?;
        let msg = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("");
        let caps = re_duration.captures(msg)?;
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
        if best.as_ref().map(|(t, _, _)| mtime > *t).unwrap_or(true) {
            best = Some((
                mtime,
                entry.path().to_string_lossy().into_owned(),
                reset_after,
            ));
        }
    }

    let (mtime, source, reset_after) = best?;
    let mtime_secs = mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let reset_at = DateTime::from_timestamp((mtime_secs + reset_after.as_secs()) as i64, 0)?;
    if reset_at > Utc::now() {
        Some((reset_at, source))
    } else {
        None
    }
}

async fn detect_version(binary: &str) -> Option<String> {
    let out = tokio::process::Command::new(binary)
        .arg("--version")
        .output()
        .await
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.lines().next().map(|l| l.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::gemini_breakdown;

    #[test]
    fn prefers_source_total_to_avoid_cached_double_count() {
        let bd = gemini_breakdown(13_176, 53, 11_393, 79, Some(13_308));

        assert_eq!(bd.total(), 13_308);
        assert_eq!(bd.output, 53);
        assert_eq!(bd.cache_read, 0);
    }

    #[test]
    fn falls_back_to_itemized_tokens_without_source_total() {
        let bd = gemini_breakdown(13_176, 53, 11_393, 79, None);

        assert_eq!(bd.total(), 24_701);
        assert_eq!(bd.cache_read, 11_393);
    }
}
