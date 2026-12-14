use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use dirs::home_dir;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use walkdir::WalkDir;

use crate::adapters::Adapter;
use crate::config::expand_tilde;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

type UtilFetch = (
    Option<UtilizationWindow>,
    Option<UtilizationWindow>,
    Option<ExtraUsage>,
    Vec<NamedUtilizationWindow>,
);

// In-process cache to avoid repeated calls within the same TUI session
static UTIL_CACHE: Mutex<Option<(Instant, UtilFetch)>> = Mutex::new(None);
const UTIL_CACHE_TTL: Duration = Duration::from_secs(300);
// File cache persists across process restarts
const UTIL_FILE_CACHE_TTL: Duration = Duration::from_secs(300); // 5 min

pub struct ClaudeCodeAdapter;

#[derive(Clone)]
struct ClaudeUsageRecord {
    timestamp: DateTime<Utc>,
    usage: TokenBreakdown,
    in_today: bool,
    in_month: bool,
}

// Structs for /api/oauth/usage response
#[derive(Deserialize)]
struct ApiUsageWindow {
    utilization: f64,
    // API may send null for scoped windows (e.g. seven_day_sonnet)
    #[serde(default)]
    resets_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct ApiUsageResponse {
    five_hour: Option<ApiUsageWindow>,
    seven_day: Option<ApiUsageWindow>,
    extra_usage: Option<ExtraUsage>,
    // Catch-all for scoped windows. Kept as raw Value because the response also
    // carries non-window keys (`limits` array, `spend` object) that must not break decoding.
    #[serde(flatten)]
    other_limits: HashMap<String, serde_json::Value>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct NamedUtilizationWindow {
    label: String,
    window: UtilizationWindow,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ExtraUsage {
    is_enabled: bool,
    monthly_limit: f64,
    used_credits: f64,
    currency: String,
    disabled_reason: Option<String>,
}

#[derive(Deserialize)]
struct CredentialsFile {
    #[serde(rename = "claudeAiOauth")]
    claude_ai_oauth: Option<OauthCreds>,
}

#[derive(Deserialize)]
struct OauthCreds {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "expiresAt")]
    #[allow(dead_code)]
    expires_at: i64,
    #[serde(rename = "subscriptionType")]
    subscription_type: Option<String>,
}

#[async_trait]
impl Adapter for ClaudeCodeAdapter {
    fn id(&self) -> &'static str {
        "claude_code"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("claude")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let version = detect_version(&binary).await;

        let log_paths = resolve_log_paths(cfg);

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
        let _now = Utc::now();

        let mut records: HashMap<String, ClaudeUsageRecord> = HashMap::new();
        let mut source_files = 0usize;

        for root in &log_paths {
            for entry in WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }

                // mtime optimization: skip files not touched since month start
                if let Ok(meta) = entry.metadata() {
                    if let Ok(mtime) = meta.modified() {
                        let mtime_secs = mtime
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        if mtime_secs < month_start.timestamp() as u64 {
                            continue;
                        }
                    }
                }

                match parse_jsonl_file(path, &today_start, &month_start, &mut records).await {
                    Ok(()) => source_files += 1,
                    Err(e) => tracing::debug!("skipping {}: {}", path.display(), e),
                }
            }
        }

        let mut today = TokenBreakdown::default();
        let mut month = TokenBreakdown::default();
        for record in records.into_values() {
            if record.in_today {
                today.add(&record.usage);
            }
            if record.in_month {
                month.add(&record.usage);
            }
        }

        // Fetch quota utilization from Anthropic's API
        let (session_util, week_util, extra_usage, other_limits) = fetch_utilization().await;

        let mut all_utils = vec![];
        if let Some(ref s) = session_util {
            all_utils.push(s.clone());
        }
        if let Some(ref w) = week_util {
            all_utils.push(w.clone());
        }
        for o in &other_limits {
            all_utils.push(o.window.clone());
        }

        let source = if source_files > 0 {
            format!("~/.claude/projects/ ({} files)", source_files)
        } else {
            "~/.claude/projects/ (no files in window)".to_string()
        };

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

        // Prefer API-based confidence when utilization is available
        let confidence = if session_util.is_some() || !today.is_empty() || !month.is_empty() {
            Confidence::High
        } else {
            Confidence::Medium
        };

        let plan = read_subscription_plan();
        let status_message =
            claude_status_message(extra_usage.as_ref(), &other_limits, session_util.as_ref());

        Ok(AppInfo {
            id: "claude_code",
            display_name: "Claude Code",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status: AppStatus::Active {
                today: if today.is_empty() { None } else { Some(today) },
                month: if month.is_empty() { None } else { Some(month) },
                session_util,
                week_util,
                all_utils,
                source,
                confidence,
            },
            status_message,
            plan,
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}

async fn fetch_utilization() -> UtilFetch {
    // 1. Check in-process cache first (fastest)
    {
        let guard = UTIL_CACHE.lock().unwrap();
        if let Some((fetched_at, ref data)) = *guard {
            if fetched_at.elapsed() < UTIL_CACHE_TTL {
                return data.clone();
            }
        }
    }

    // 2. Check file cache — returns stale data if still in rate-limit backoff
    let (cached, can_retry) = read_file_cache();
    if !can_retry {
        // In backoff period; return cached data (possibly stale) rather than hammering the API
        *UTIL_CACHE.lock().unwrap() = Some((Instant::now(), cached.clone()));
        return cached;
    }

    // 3. Call the API
    let result = match try_fetch_utilization().await {
        Ok(pair) => {
            write_file_cache(&pair.0, &pair.1, &pair.2, &pair.3, None);
            pair
        }
        Err(e) => {
            let retry_after = e
                .downcast_ref::<RateLimitError>()
                .map(|r| r.retry_after_secs)
                .or(Some(3600));
            tracing::debug!("claude usage API failed: {}", e);
            // Preserve existing cache and set retry delay so stale data is served
            write_file_cache(&cached.0, &cached.1, &cached.2, &cached.3, retry_after);
            cached
        }
    };

    *UTIL_CACHE.lock().unwrap() = Some((Instant::now(), result.clone()));
    result
}

fn read_cache_error() -> Option<(u64, String)> {
    let path = cache_file_path()?;
    let content = std::fs::read_to_string(path).ok()?;
    let entry: FileCacheEntry = serde_json::from_str(&content).ok()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let in_backoff = entry.retry_not_before.map(|t| now < t).unwrap_or(false);
    let has_data = entry.session.is_some();
    if in_backoff && !has_data {
        let remaining = entry.retry_not_before.unwrap_or(0).saturating_sub(now);
        Some((
            remaining,
            format!("quota API unavailable (retry in {}s)", remaining),
        ))
    } else {
        None
    }
}

fn cache_file_path() -> Option<std::path::PathBuf> {
    crate::config::cache_dir().map(|d| d.join("claude_util.json"))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileCacheEntry {
    fetched_at_secs: u64,
    /// Unix timestamp before which we must not retry (from Retry-After header)
    retry_not_before: Option<u64>,
    session: Option<UtilizationWindow>,
    week: Option<UtilizationWindow>,
    extra_usage: Option<ExtraUsage>,
    #[serde(default)]
    other_limits: Vec<NamedUtilizationWindow>,
}

/// Returns (cached_data, can_retry_now).
/// can_retry_now = false means we're in a 429 backoff window.
fn read_file_cache() -> (UtilFetch, bool) {
    let path = match cache_file_path() {
        Some(p) => p,
        None => return ((None, None, None, vec![]), true),
    };
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return ((None, None, None, vec![]), true),
    };
    let entry: FileCacheEntry = match serde_json::from_str(&content) {
        Ok(e) => e,
        Err(_) => return ((None, None, None, vec![]), true),
    };

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Check if we're still in rate-limit backoff
    let can_retry = entry
        .retry_not_before
        .map(|t| now_secs >= t)
        .unwrap_or(true);

    // Only serve cached data if it's fresh enough (or if we're in backoff — serve stale)
    let is_fresh = now_secs.saturating_sub(entry.fetched_at_secs) <= UTIL_FILE_CACHE_TTL.as_secs();
    let data = if is_fresh || !can_retry {
        (
            entry.session,
            entry.week,
            entry.extra_usage,
            entry.other_limits,
        )
    } else {
        (None, None, None, vec![])
    };

    (data, can_retry)
}

fn write_file_cache(
    session: &Option<UtilizationWindow>,
    week: &Option<UtilizationWindow>,
    extra_usage: &Option<ExtraUsage>,
    other_limits: &[NamedUtilizationWindow],
    retry_after_secs: Option<u64>,
) {
    let Some(path) = cache_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let retry_not_before = retry_after_secs.map(|s| now_secs + s);

    // A failed fetch (session/week both None) must not overwrite the last known
    // good windows — otherwise a single 429 blanks the bars until the backoff
    // expires. Preserve previous values; they're marked stale by fetched_at.
    let (session, week, extra_usage, other_limits) = if session.is_none() && week.is_none() {
        match std::fs::read_to_string(&path)
            .ok()
            .and_then(|c| serde_json::from_str::<FileCacheEntry>(&c).ok())
        {
            Some(prev) if prev.session.is_some() || prev.week.is_some() => {
                (prev.session, prev.week, prev.extra_usage, prev.other_limits)
            }
            _ => (
                session.clone(),
                week.clone(),
                extra_usage.clone(),
                other_limits.to_vec(),
            ),
        }
    } else {
        (
            session.clone(),
            week.clone(),
            extra_usage.clone(),
            other_limits.to_vec(),
        )
    };

    let entry = FileCacheEntry {
        fetched_at_secs: now_secs,
        retry_not_before,
        session,
        week,
        extra_usage,
        other_limits,
    };
    match serde_json::to_string(&entry) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                tracing::debug!(
                    "claude util cache write to {} failed: {}",
                    path.display(),
                    e
                );
            }
        }
        Err(e) => tracing::debug!("claude util cache serialize failed: {}", e),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("rate limited (retry after {retry_after_secs}s)")]
struct RateLimitError {
    retry_after_secs: u64,
}

const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";

async fn get_usage(client: &reqwest::Client, token: &str) -> reqwest::Result<reqwest::Response> {
    client
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", format!("Bearer {token}"))
        // Without a Claude Code User-Agent this endpoint answers 429 with retry-after: 0.
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1.0")
        .send()
        .await
}

/// Rotate the OAuth token via the stored refresh token (the same flow Claude
/// Code runs on startup) and persist the new pair atomically into
/// ~/.claude/.credentials.json, preserving all other fields (mcpOAuth etc.).
/// Returns the new access token.
///
/// NOTE: the server rotates the refresh token on every call and invalidates
/// the old one immediately — the new pair MUST be written back before the
/// process exits, or the account needs an interactive `claude` login.
async fn refresh_oauth_token(creds_path: &std::path::Path) -> Result<String> {
    let content = tokio::fs::read_to_string(creds_path).await?;
    let mut v: serde_json::Value = serde_json::from_str(&content)?;
    let refresh_token = v
        .pointer("/claudeAiOauth/refreshToken")
        .and_then(|t| t.as_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("no refresh token in credentials file"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .json(&serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": CLAUDE_OAUTH_CLIENT_ID,
        }))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("token refresh failed: HTTP {}", resp.status());
    }
    let r: serde_json::Value = resp.json().await?;
    let access_token = r
        .get("access_token")
        .and_then(|t| t.as_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("refresh response missing access_token"))?;

    let now_ms = Utc::now().timestamp_millis();
    let oauth = v
        .get_mut("claudeAiOauth")
        .ok_or_else(|| anyhow::anyhow!("claudeAiOauth block missing"))?;
    if let Some(obj) = oauth.as_object_mut() {
        obj.insert(
            "accessToken".into(),
            serde_json::Value::String(access_token.clone()),
        );
        if let Some(rt) = r.get("refresh_token").and_then(|t| t.as_str()) {
            obj.insert("refreshToken".into(), rt.to_owned().into());
        }
        if let Some(secs) = r.get("expires_in").and_then(|t| t.as_i64()) {
            obj.insert("expiresAt".into(), (now_ms + secs * 1000).into());
        }
        if let Some(secs) = r.get("refresh_token_expires_in").and_then(|t| t.as_i64()) {
            obj.insert(
                "refreshTokenExpiresAt".into(),
                (now_ms + secs * 1000).into(),
            );
        }
    }

    // Atomic write with 0600 perms (credentials file).
    let tmp = creds_path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&tmp)?.permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(&tmp, perms)?;
    }
    std::fs::rename(&tmp, creds_path)?;

    Ok(access_token)
}

async fn try_fetch_utilization() -> Result<UtilFetch> {
    let creds_path = home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home dir"))?
        .join(".claude")
        .join(".credentials.json");

    let content = tokio::fs::read_to_string(&creds_path).await?;
    let creds: CredentialsFile = serde_json::from_str(&content)?;
    let oauth = creds
        .claude_ai_oauth
        .ok_or_else(|| anyhow::anyhow!("no oauth creds"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    let mut resp = get_usage(&client, &oauth.access_token).await?;

    // Access token expired — rotate via the stored refresh token, persist the
    // new pair, and retry once with it.
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        tracing::debug!("claude oauth token expired, refreshing via refresh token");
        let new_token = refresh_oauth_token(&creds_path).await?;
        resp = get_usage(&client, &new_token).await?;
    }

    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(120);
        return Err(RateLimitError {
            retry_after_secs: retry_after,
        }
        .into());
    }

    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }

    let usage: ApiUsageResponse = resp.json().await?;

    let session = usage.five_hour.map(|w| UtilizationWindow {
        utilization: w.utilization,
        resets_at: w.resets_at.unwrap_or_else(Utc::now),
        label: "5h".to_string(),
    });
    let week = usage.seven_day.map(|w| UtilizationWindow {
        utilization: w.utilization,
        resets_at: w.resets_at.unwrap_or_else(Utc::now),
        label: "7d".to_string(),
    });
    let mut other_limits: Vec<NamedUtilizationWindow> = usage
        .other_limits
        .into_iter()
        .filter_map(|(name, value)| {
            // Non-window keys (limits array, spend object, nulls) fail to parse and are skipped.
            let window: ApiUsageWindow = serde_json::from_value(value).ok()?;
            let resets_at = window.resets_at?;
            Some(NamedUtilizationWindow {
                label: claude_limit_label(&name),
                window: UtilizationWindow {
                    utilization: window.utilization,
                    resets_at,
                    label: claude_limit_label(&name),
                },
            })
        })
        .collect();
    other_limits.sort_by(|a, b| a.label.cmp(&b.label));

    Ok((session, week, usage.extra_usage, other_limits))
}

fn claude_status_message(
    extra_usage: Option<&ExtraUsage>,
    other_limits: &[NamedUtilizationWindow],
    session_util: Option<&UtilizationWindow>,
) -> String {
    let mut parts = vec![];

    if let Some(extra_usage) = extra_usage {
        if !extra_usage.is_enabled {
            parts.push(
                extra_usage
                    .disabled_reason
                    .as_ref()
                    .map(|reason| format!("extra usage off ({})", reason.replace('_', " ")))
                    .unwrap_or_else(|| "extra usage off".to_string()),
            );
        } else {
            parts.push(format!(
                "extra usage: {:.2}/{:.0} {}",
                extra_usage.used_credits, extra_usage.monthly_limit, extra_usage.currency
            ));
        }
    }

    if session_util.is_none() && other_limits.is_empty() && extra_usage.is_none() {
        if let Some((_, msg)) = read_cache_error() {
            parts.push(msg);
        }
    }

    parts.join("; ")
}

fn claude_limit_label(name: &str) -> String {
    name.strip_prefix("seven_day_")
        .map(|suffix| format!("7d-{}", suffix.replace('_', "-")))
        .unwrap_or_else(|| name.replace('_', "-"))
}

async fn parse_jsonl_file(
    path: &std::path::Path,
    today_start: &DateTime<Utc>,
    month_start: &DateTime<Utc>,
    records: &mut HashMap<String, ClaudeUsageRecord>,
) -> Result<()> {
    let file = tokio::fs::File::open(path).await?;
    let reader = BufReader::new(file);
    let mut lines = reader.lines();
    let mut line_number = 0usize;

    while let Some(line) = lines.next_line().await? {
        line_number += 1;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let Ok(v): Result<Value, _> = serde_json::from_str(line) else {
            continue;
        };

        if v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
            continue;
        }

        let ts = match v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
        {
            Some(t) => t,
            None => continue,
        };

        let msg = match v.get("message") {
            Some(m) => m,
            None => continue,
        };
        let usage = match msg.get("usage") {
            Some(u) => u,
            None => continue,
        };

        let input = usage
            .get("input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output = usage
            .get("output_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_creation = usage
            .get("cache_creation_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        // Claude Code is subscription-based — no per-token cost
        let breakdown = TokenBreakdown {
            input,
            output,
            cache_creation,
            cache_read,
            cost_usd: 0.0,
            cost_exact: false,
        };
        let record = ClaudeUsageRecord {
            timestamp: ts,
            usage: breakdown,
            in_today: ts >= *today_start,
            in_month: ts >= *month_start,
        };
        let key = msg
            .get("id")
            .and_then(|id| id.as_str())
            .map(|id| format!("id:{id}"))
            .unwrap_or_else(|| format!("anon:{}:{line_number}", path.display()));
        let replace = records
            .get(&key)
            .map(|previous| {
                ts > previous.timestamp
                    || (ts == previous.timestamp && record.usage.total() >= previous.usage.total())
            })
            .unwrap_or(true);
        if replace {
            records.insert(key, record);
        }
    }

    Ok(())
}

fn resolve_log_paths(cfg: &AppConfig) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = cfg
        .custom_log_paths
        .iter()
        .map(|p| expand_tilde(p))
        .filter(|p| p.exists())
        .collect();

    if paths.is_empty() {
        if let Some(home) = home_dir() {
            let default = home.join(".claude").join("projects");
            if default.exists() {
                paths.push(default);
            }
        }
    }
    paths
}

async fn detect_version(binary: &Option<String>) -> Option<String> {
    let bin = binary.as_deref()?;
    let out = tokio::process::Command::new(bin)
        .arg("--version")
        .output()
        .await
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.lines().next().map(|l| l.trim().to_string())
}

fn read_subscription_plan() -> Option<String> {
    let path = home_dir()?.join(".claude").join(".credentials.json");
    let content = std::fs::read_to_string(path).ok()?;
    let creds: CredentialsFile = serde_json::from_str(&content).ok()?;
    let sub = creds.claude_ai_oauth?.subscription_type?;
    // Capitalise first letter: "pro" → "Pro"
    let mut chars = sub.chars();
    Some(
        chars
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
            + chars.as_str(),
    )
}
