use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Utc};
use dirs::home_dir;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

// In-process cache for /status scrape results
type StatusCacheData = Option<(
    Instant,
    Option<UtilizationWindow>,
    Option<UtilizationWindow>,
)>;

static STATUS_CACHE: Mutex<StatusCacheData> = Mutex::new(None);
// 15 min — the tmux scrape is the slowest adapter by far; quota windows
// (5h/7d) barely move between scrapes, so don't re-drive the TUI constantly.
const STATUS_CACHE_TTL: Duration = Duration::from_secs(900);
const STATUS_FILE_CACHE_TTL: Duration = Duration::from_secs(900);

pub struct CodexAdapter;

#[async_trait]
impl Adapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("codex")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let version = binary.as_ref().and_then(|b| detect_version(b));

        let db_path = find_db_path();

        // Fetch live rate-limit utilization from /status scrape
        let (session_util, week_util) = fetch_status_util().await;

        // Fall back to SQLite thread token counts
        let (today, month) = if let Some(ref db) = db_path {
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
            let db = db.clone();
            tokio::task::spawn_blocking(move || query_tokens(&db, today_start_ms, month_start_ms))
                .await
                .context("spawn_blocking panicked")?
                .unwrap_or_default()
        } else {
            (TokenBreakdown::default(), TokenBreakdown::default())
        };

        let source = db_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "state_5.sqlite not found".to_string());

        let mut all_utils = vec![];
        if let Some(ref s) = session_util {
            all_utils.push(s.clone());
        }
        if let Some(ref w) = week_util {
            all_utils.push(w.clone());
        }

        let confidence = if session_util.is_some() {
            Confidence::High
        } else if !today.is_empty() {
            Confidence::Medium
        } else {
            Confidence::Unknown
        };

        // Apply manual overrides if present
        let mut today_final = if today.is_empty() { None } else { Some(today) };
        let mut month_final = if month.is_empty() { None } else { Some(month) };

        if let Some(manual_today) = cfg.manual_today_tokens {
            today_final = Some(TokenBreakdown {
                input: manual_today,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost_usd: 0.0,
                cost_exact: false,
            });
        }
        if let Some(manual_month) = cfg.manual_month_tokens {
            month_final = Some(TokenBreakdown {
                input: manual_month,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost_usd: 0.0,
                cost_exact: false,
            });
        }

        let status = if binary.is_some() || db_path.is_some() {
            AppStatus::Active {
                today: today_final,
                month: month_final,
                session_util,
                week_util,
                all_utils,
                source,
                confidence,
            }
        } else {
            AppStatus::NotInstalled
        };

        Ok(AppInfo {
            id: "codex",
            display_name: "Codex CLI",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message: String::new(),
            plan: read_cached_plan(),
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset: None,
            last_updated: Utc::now(),
        })
    }
}

// ── /status scraping ──────────────────────────────────────────────────────────

async fn fetch_status_util() -> (Option<UtilizationWindow>, Option<UtilizationWindow>) {
    // 1. In-process cache
    {
        let g = STATUS_CACHE.lock().unwrap();
        if let Some((at, ref s, ref w)) = *g {
            if at.elapsed() < STATUS_CACHE_TTL {
                return (s.clone(), w.clone());
            }
        }
    }

    // 2. File cache
    if let Some(pair) = read_status_file_cache() {
        *STATUS_CACHE.lock().unwrap() = Some((Instant::now(), pair.0.clone(), pair.1.clone()));
        return pair;
    }

    // 3. Scrape live from codex /status
    let result = match app_server_status().await {
        Ok(triple) => triple,
        Err(app_err) => {
            tracing::debug!("codex app-server limits failed: {:#}", app_err);
            match scrape_codex_status().await {
                Ok(triple) => triple,
                Err(e) => {
                    tracing::debug!("codex /status scrape failed: {}", e);
                    (None, None, None)
                }
            }
        }
    };

    if result.0.is_some() || result.1.is_some() {
        write_status_file_cache(&result.0, &result.1, result.2.clone());
    }
    *STATUS_CACHE.lock().unwrap() = Some((Instant::now(), result.0.clone(), result.1.clone()));
    (result.0, result.1)
}

async fn scrape_codex_status() -> Result<(
    Option<UtilizationWindow>,
    Option<UtilizationWindow>,
    Option<String>,
)> {
    // Need tmux to drive the interactive TUI
    which::which("tmux").context("tmux not found")?;

    let session = format!("ai-dash-codex-{}", std::process::id());

    // Start codex in a detached tmux session
    tokio::process::Command::new("tmux")
        .kill_on_drop(true)
        .args([
            "new-session",
            "-d",
            "-s",
            &session,
            "-x",
            "100",
            "-y",
            "40",
            "codex",
        ])
        .output()
        .await
        .context("tmux new-session failed")?;

    let result = scrape_with_timeout(&session).await;

    // Always clean up
    let _ = tokio::process::Command::new("tmux")
        .kill_on_drop(true)
        .args(["kill-session", "-t", &session])
        .output()
        .await;

    result
}

async fn scrape_with_timeout(
    session: &str,
) -> Result<(
    Option<UtilizationWindow>,
    Option<UtilizationWindow>,
    Option<String>,
)> {
    // Wait for codex to be fully ready, dismissing the update prompt if it appears.
    // Codex cold-start can take 30s+ to render; 60s gives it headroom.
    //
    // IMPORTANT: requiring the "Ask Codex" input-prompt line in addition to the
    // banner is not cosmetic — if we type /status before the input is attached,
    // the keys are lost and the pane can go blank (observed: empty pane for the
    // whole wait window), so the scrape silently yields no quota data.
    let prompt_ready = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let out = tmux_capture(session).await;
            // Dismiss "Update available" prompt by pressing 2 (Skip)
            if out.contains("Update available") && out.contains("Skip") {
                let _ = tmux_send(session, "2").await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            // Ready when the banner AND the input prompt are both rendered.
            if (out.contains("% left") || out.contains("/model to change"))
                && out.contains("Ask Codex")
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await;

    if prompt_ready.is_err() {
        anyhow::bail!("codex startup timeout");
    }

    // Settle to ensure the prompt input is accepting commands
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // /status is a local command; occasionally the first send lands before the
    // input is attached and nothing happens (or the pane blanks). Retry a few
    // times; each attempt is bounded so the whole scrape stays within the
    // adapter timeout budget.
    let mut last_err = anyhow::anyhow!("codex /status produced no output");
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let _ = tmux_send(session, "/status").await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = tmux_send(session, "Enter").await;

        let wait = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let out = tmux_capture(session).await;
                // /status accidentally submitted as a chat prompt — cancel it
                // immediately so we don't burn tokens, then retry the command.
                if out.contains("Esc to interrupt") {
                    let _ = tmux_send(session, "Escape").await;
                    anyhow::bail!("codex treated /status as a chat prompt");
                }
                if out.contains("% left") && out.contains("resets") {
                    return Ok(out);
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        })
        .await;
        match wait {
            Ok(Ok(out)) => {
                return parse_status_output(&out).map(|(s, w)| (s, w, parse_account_plan(&out)));
            }
            Ok(Err(e)) => last_err = e,
            Err(_) => last_err = anyhow::anyhow!("timeout waiting for /status output"),
        }
    }

    Err(last_err)
}

async fn tmux_send(session: &str, keys: &str) -> Result<()> {
    tokio::process::Command::new("tmux")
        .kill_on_drop(true)
        .args(["send-keys", "-t", session, keys])
        .output()
        .await
        .context("tmux send-keys failed")?;
    Ok(())
}

async fn tmux_capture(session: &str) -> String {
    tokio::process::Command::new("tmux")
        .kill_on_drop(true)
        .args(["capture-pane", "-t", session, "-p"])
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

/// Rate limits and plan from `codex app-server` (JSON-RPC over stdio); needs no tmux.
async fn app_server_status() -> Result<(
    Option<UtilizationWindow>,
    Option<UtilizationWindow>,
    Option<String>,
)> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let binary = which::which("codex").context("codex not found")?;
    let mut child = tokio::process::Command::new(binary)
        .arg("app-server")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("spawning codex app-server")?;
    let mut stdin = child
        .stdin
        .take()
        .context("codex app-server has no stdin")?;
    let stdout = child
        .stdout
        .take()
        .context("codex app-server has no stdout")?;
    let mut lines = BufReader::new(stdout).lines();

    let exchange = async {
        let init = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"clientInfo": {"name": "ai-token-dashboard", "title": "AI Token Dashboard", "version": "0.1.0"}}
        });
        stdin.write_all(format!("{init}\n").as_bytes()).await?;
        wait_for_response(&mut lines, 1).await?;
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}\n")
            .await?;
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"account/rateLimits/read\"}\n")
            .await?;
        wait_for_response(&mut lines, 2).await
    };
    let response = tokio::time::timeout(Duration::from_secs(20), exchange)
        .await
        .context("codex app-server timed out")??;

    let limits = response
        .pointer("/result/rateLimits")
        .context("no rateLimits in app-server response")?;
    let window = |key: &str| -> Option<UtilizationWindow> {
        let w = limits.get(key)?;
        Some(UtilizationWindow {
            utilization: w.get("usedPercent")?.as_f64()?.clamp(0.0, 100.0),
            resets_at: DateTime::from_timestamp(w.get("resetsAt")?.as_i64()?, 0)?,
            label: window_label(w.get("windowDurationMins").and_then(|m| m.as_i64())),
        })
    };
    let plan = limits.get("planType").and_then(|p| p.as_str()).map(|p| {
        let mut chars = p.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default()
    });
    Ok((window("primary"), window("secondary"), plan))
}

async fn wait_for_response(
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    id: u64,
) -> Result<serde_json::Value> {
    while let Some(line) = lines.next_line().await? {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("method").is_some() || v.get("id").and_then(|i| i.as_u64()) != Some(id) {
            continue;
        }
        if let Some(err) = v.get("error") {
            anyhow::bail!("codex app-server error: {err}");
        }
        return Ok(v);
    }
    anyhow::bail!("codex app-server closed before answering")
}

fn window_label(minutes: Option<i64>) -> String {
    match minutes {
        Some(300) => "5h".to_string(),
        Some(10080) => "7d".to_string(),
        Some(43200) => "30d".to_string(),
        Some(m) if m > 0 && m % 1440 == 0 => format!("{}d", m / 1440),
        Some(m) if m > 0 && m % 60 == 0 => format!("{}h", m / 60),
        _ => "limit".to_string(),
    }
}

/// Parse /status output for rate limit windows.
///
/// Input example:
///   "5h limit:   [████████████████████] 99% left (resets 21:12)"
///   "Weekly limit: [█████████████████░░░] 84% left (resets 09:12 on 7 Jun)"
fn parse_status_output(
    text: &str,
) -> Result<(Option<UtilizationWindow>, Option<UtilizationWindow>)> {
    let re_5h = Regex::new(r"5h limit.*?(\d+)% left.*?resets (\d{1,2}:\d{2})\)").unwrap();
    let re_weekly =
        Regex::new(r"Weekly limit.*?(\d+)% left.*?resets (\d{1,2}:\d{2}) on (\d{1,2} \w+)")
            .unwrap();

    let session = re_5h.captures(text).and_then(|c| {
        let pct_left: f64 = c.get(1)?.as_str().parse().ok()?;
        let utilization = 100.0 - pct_left; // convert "% left" → "% used"
        let resets_at = parse_time_today(c.get(2)?.as_str())?;
        Some(UtilizationWindow {
            utilization,
            resets_at,
            label: "5h".to_string(),
        })
    });

    let week = re_weekly.captures(text).and_then(|c| {
        let pct_left: f64 = c.get(1)?.as_str().parse().ok()?;
        let utilization = 100.0 - pct_left;
        let resets_at = parse_date_time(c.get(2)?.as_str(), c.get(3)?.as_str())?;
        Some(UtilizationWindow {
            utilization,
            resets_at,
            label: "7d".to_string(),
        })
    });

    Ok((session, week))
}

/// Parse "Account: user@example.com (Plus)" → "Plus"
fn parse_account_plan(text: &str) -> Option<String> {
    let re = Regex::new(r"Account:.*\(([^)]+)\)").unwrap();
    re.captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Parse "21:12" as today (or tomorrow if already past) in local time → UTC.
fn parse_time_today(s: &str) -> Option<DateTime<Utc>> {
    let t: NaiveTime = NaiveTime::parse_from_str(s, "%H:%M").ok()?;
    let local_now = Local::now();
    let naive = local_now.date_naive().and_time(t);
    let local_dt = Local.from_local_datetime(&naive).single()?;
    let utc = local_dt.with_timezone(&Utc);
    if utc <= Utc::now() {
        // Already past today — must be tomorrow
        let tomorrow = local_now.date_naive().succ_opt()?.and_time(t);
        Some(
            Local
                .from_local_datetime(&tomorrow)
                .single()?
                .with_timezone(&Utc),
        )
    } else {
        Some(utc)
    }
}

/// Parse "09:12 on 7 Jun" → DateTime<Utc> (current year assumed).
fn parse_date_time(time_str: &str, date_str: &str) -> Option<DateTime<Utc>> {
    // Validate time parses before building the full string
    NaiveTime::parse_from_str(time_str, "%H:%M").ok()?;
    // date_str like "7 Jun"
    let year = Local::now().year();
    let full = format!("{} {} {}", date_str, year, time_str);
    let naive = chrono::NaiveDateTime::parse_from_str(&full, "%d %b %Y %H:%M").ok()?;
    let local_dt = Local.from_local_datetime(&naive).single()?;
    Some(local_dt.with_timezone(&Utc))
}

// ── File cache ────────────────────────────────────────────────────────────────

fn status_cache_path() -> Option<PathBuf> {
    crate::config::cache_dir().map(|d| d.join("codex_status.json"))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StatusCacheEntry {
    fetched_at_secs: u64,
    session: Option<UtilizationWindow>,
    week: Option<UtilizationWindow>,
    #[serde(default)]
    plan: Option<String>,
}

fn read_status_file_cache() -> Option<(Option<UtilizationWindow>, Option<UtilizationWindow>)> {
    let content = std::fs::read_to_string(status_cache_path()?).ok()?;
    let entry: StatusCacheEntry = serde_json::from_str(&content).ok()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if now.saturating_sub(entry.fetched_at_secs) > STATUS_FILE_CACHE_TTL.as_secs() {
        return None;
    }
    Some((entry.session, entry.week))
}

pub fn read_cached_plan() -> Option<String> {
    let content = std::fs::read_to_string(status_cache_path()?).ok()?;
    let entry: StatusCacheEntry = serde_json::from_str(&content).ok()?;
    entry.plan
}

fn write_status_file_cache(
    session: &Option<UtilizationWindow>,
    week: &Option<UtilizationWindow>,
    plan: Option<String>,
) {
    let Some(path) = status_cache_path() else {
        return;
    };
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let entry = StatusCacheEntry {
        fetched_at_secs: now,
        session: session.clone(),
        week: week.clone(),
        plan,
    };
    match serde_json::to_string(&entry) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                tracing::debug!(
                    "codex status cache write to {} failed: {}",
                    path.display(),
                    e
                );
            }
        }
        Err(e) => tracing::debug!("codex status cache serialize failed: {}", e),
    }
}

// ── SQLite fallback ───────────────────────────────────────────────────────────

fn find_db_path() -> Option<PathBuf> {
    let root = std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".codex")))?;
    let p = root.join("state_5.sqlite");
    p.exists().then_some(p)
}

fn query_tokens(
    db_path: &PathBuf,
    today_start_ms: i64,
    month_start_ms: i64,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;
    conn.pragma_update(None, "query_only", "true")?;

    // COALESCE: created_at_ms may be NULL on older threads; fall back to created_at (seconds) * 1000
    let mut stmt = conn.prepare(
        "SELECT tokens_used, COALESCE(created_at_ms, created_at * 1000) AS ts \
         FROM threads WHERE COALESCE(created_at_ms, created_at * 1000) >= ? AND tokens_used > 0",
    )?;

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();

    for row in stmt.query_map([month_start_ms], |r| {
        Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)?))
    })? {
        let (tokens, ts) = row?;
        let bd = TokenBreakdown {
            input: tokens,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: false,
        };
        if ts >= today_start_ms {
            today.add(&bd);
        }
        month.add(&bd);
    }
    Ok((today, month))
}

fn detect_version(binary: &str) -> Option<String> {
    let out = std::process::Command::new(binary)
        .arg("--version")
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
}
