//! Desktop (remote, over SSH) AI-tool collection.
//!
//! The dashboard runs on the laptop; the desktop is a Windows box reachable via
//! `ssh desktop`. Per refresh we use a cheap identity probe for installed CLIs,
//! then fetch small aggregate usage summaries for tools with a known remote source.
//! Results are cached in-process for 60s so we don't reopen SSH sessions on every
//! short refresh cycle.

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use serde::Deserialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

const SSH_HOST: &str = "desktop";
const CACHE_TTL: Duration = Duration::from_secs(60);

static CACHE: Mutex<Option<(Instant, Vec<AppInfo>)>> = Mutex::new(None);

/// (id, display_name, needle matched in `where` output)
const TOOLS: &[(&str, &str, &str)] = &[
    ("desktop_claude_code", "Claude Code", "claude"),
    ("desktop_opencode", "OpenCode", "opencode"),
    ("desktop_codex", "Codex CLI", "codex"),
    ("desktop_gemini", "Gemini CLI", "gemini"),
    ("desktop_llama_cpp", "llama.cpp", "llama-server"),
];

pub fn display_name(id: &str) -> Option<&'static str> {
    TOOLS.iter().find(|(i, _, _)| *i == id).map(|(_, d, _)| *d)
}

/// Placeholder rows shown before/while the SSH probe runs, or when the host is down.
pub fn placeholders(msg: &str) -> Vec<AppInfo> {
    TOOLS
        .iter()
        .map(|(id, display, _)| AppInfo {
            id,
            display_name: display,
            binary_path: None,
            version: None,
            hourly_limit: None,
            daily_limit: None,
            weekly_limit: None,
            monthly_limit: None,
            status: AppStatus::InstalledNoSource,
            status_message: msg.to_string(),
            plan: None,
            subscription_cost_eur: None,
            last_updated: Utc::now(),
        })
        .collect()
}

pub async fn collect(config: &Config) -> Vec<AppInfo> {
    if !config.app("desktop").enabled {
        return vec![];
    }

    {
        let guard = CACHE.lock().unwrap();
        if let Some((at, ref data)) = *guard {
            if at.elapsed() < CACHE_TTL {
                return data.clone();
            }
        }
    }

    let result = match probe().await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("desktop probe failed: {:#}", e);
            placeholders("desktop unreachable")
        }
    };

    *CACHE.lock().unwrap() = Some((Instant::now(), result.clone()));
    result
}

#[derive(Debug, Clone)]
struct DesktopUsage {
    today: TokenBreakdown,
    month: TokenBreakdown,
    source: String,
    confidence: Confidence,
}

/// Identity probe: dump Claude creds + detect installed CLIs.
async fn probe() -> anyhow::Result<Vec<AppInfo>> {
    let remote = "type \"%USERPROFILE%\\.claude\\.credentials.json\" & \
                  echo ===MARK=== & \
                  where claude opencode codex gemini llama-server";
    let mut args = ssh_base_args();
    args.push(remote.to_string());
    let out = tokio::process::Command::new("ssh")
        .args(args)
        .output()
        .await?;

    if !out.status.success() && out.stdout.is_empty() {
        anyhow::bail!(
            "ssh exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let (creds_part, where_part) = stdout
        .split_once("===MARK===")
        .unwrap_or(("", stdout.as_ref()));
    let where_lower = where_part.to_lowercase();

    // Claude quota: parse token from creds, call usage API from the laptop.
    let claude_token = parse_token(creds_part);
    let claude_util = match &claude_token {
        Some(tok) => fetch_claude_usage(tok).await.ok().flatten(),
        None => None,
    };
    let opencode_usage = if where_lower.contains("opencode") {
        fetch_opencode_usage().await.ok().flatten()
    } else {
        None
    };
    let codex_usage = if where_lower.contains("codex") {
        fetch_codex_usage().await.ok().flatten()
    } else {
        None
    };
    let gemini_usage = if where_lower.contains("gemini") {
        fetch_gemini_usage().await.ok().flatten()
    } else {
        None
    };

    let mut infos = Vec::new();
    for (id, display, needle) in TOOLS {
        let installed = where_lower.contains(needle);
        let status = match *id {
            "desktop_claude_code" => match &claude_util {
                Some((session, week)) => AppStatus::Active {
                    today: None,
                    month: None,
                    session_util: Some(session.clone()),
                    week_util: Some(week.clone()),
                    all_utils: vec![],
                    source: format!("ssh {SSH_HOST} → api/oauth/usage"),
                    confidence: Confidence::High,
                },
                None if installed => AppStatus::InstalledNoSource,
                None => AppStatus::NotInstalled,
            },
            "desktop_opencode" => usage_status(installed, &opencode_usage),
            "desktop_codex" => usage_status(installed, &codex_usage),
            "desktop_gemini" => usage_status(installed, &gemini_usage),
            _ if installed => AppStatus::InstalledNoSource,
            _ => AppStatus::NotInstalled,
        };

        let status_message = match (&status, *id) {
            (AppStatus::Active { .. }, _) => String::new(),
            (AppStatus::InstalledNoSource, "desktop_codex") => {
                "installed (remote state_5.sqlite not found)".to_string()
            }
            (AppStatus::InstalledNoSource, "desktop_llama_cpp") => {
                "installed (no remote token source)".to_string()
            }
            (AppStatus::InstalledNoSource, _) => "installed (remote usage unavailable)".to_string(),
            _ => "not installed".to_string(),
        };

        infos.push(AppInfo {
            id,
            display_name: display,
            binary_path: None,
            version: None,
            hourly_limit: None,
            daily_limit: None,
            weekly_limit: None,
            monthly_limit: None,
            status,
            status_message,
            plan: if *id == "desktop_llama_cpp" {
                Some("local".to_string())
            } else {
                None
            },
            subscription_cost_eur: None,
            last_updated: Utc::now(),
        });
    }
    Ok(infos)
}

fn usage_status(installed: bool, usage: &Option<DesktopUsage>) -> AppStatus {
    if let Some(usage) = usage {
        return AppStatus::Active {
            today: if usage.today.is_empty() {
                None
            } else {
                Some(usage.today.clone())
            },
            month: if usage.month.is_empty() {
                None
            } else {
                Some(usage.month.clone())
            },
            session_util: None,
            week_util: None,
            all_utils: vec![],
            source: usage.source.clone(),
            confidence: usage.confidence.clone(),
        };
    }

    if installed {
        AppStatus::InstalledNoSource
    } else {
        AppStatus::NotInstalled
    }
}

fn period_starts_ms() -> (i64, i64) {
    let now = Local::now();
    let today_start = Local
        .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let month_start = Local
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    (today_start, month_start)
}

async fn ssh(remote: &str) -> anyhow::Result<String> {
    let mut args = ssh_base_args();
    args.push(remote.to_string());
    let out = tokio::process::Command::new("ssh")
        .args(args)
        .output()
        .await?;

    if !out.status.success() {
        anyhow::bail!(
            "ssh exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn ssh_base_args() -> Vec<String> {
    let mut args = vec![
        "-o".to_string(),
        "ConnectTimeout=4".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
    ];
    if let Some(home) = dirs::home_dir() {
        let config = home.join(".ssh/config");
        if config.exists() {
            args.push("-F".to_string());
            args.push(config.display().to_string());
        }
    }
    args.push(SSH_HOST.to_string());
    args
}

async fn fetch_opencode_usage() -> anyhow::Result<Option<DesktopUsage>> {
    let (today_start_ms, month_start_ms) = period_starts_ms();
    let sql = format!(
        "SELECT \
         COALESCE(SUM(CASE WHEN time_created >= {today_start_ms} THEN tokens_input + tokens_reasoning ELSE 0 END),0), \
         COALESCE(SUM(CASE WHEN time_created >= {today_start_ms} THEN tokens_output ELSE 0 END),0), \
         COALESCE(SUM(CASE WHEN time_created >= {today_start_ms} THEN tokens_cache_write ELSE 0 END),0), \
         COALESCE(SUM(CASE WHEN time_created >= {today_start_ms} THEN tokens_cache_read ELSE 0 END),0), \
         COALESCE(SUM(CASE WHEN time_created >= {today_start_ms} THEN cost ELSE 0 END),0), \
         COALESCE(SUM(tokens_input + tokens_reasoning),0), \
         COALESCE(SUM(tokens_output),0), \
         COALESCE(SUM(tokens_cache_write),0), \
         COALESCE(SUM(tokens_cache_read),0), \
         COALESCE(SUM(cost),0) \
         FROM session WHERE time_created >= {month_start_ms};"
    );
    let remote = format!(
        "sqlite3 -separator \"|\" \"%USERPROFILE%\\.local\\share\\opencode\\opencode.db\" \"{sql}\""
    );
    let stdout = ssh(&remote).await?;
    let fields: Vec<&str> = stdout.trim().split('|').collect();
    if fields.len() != 10 {
        anyhow::bail!("unexpected OpenCode sqlite output: {}", stdout.trim());
    }

    Ok(Some(DesktopUsage {
        today: breakdown_from_fields(&fields[0..5], true)?,
        month: breakdown_from_fields(&fields[5..10], true)?,
        source: format!("ssh {SSH_HOST} ~/.local/share/opencode/opencode.db"),
        confidence: Confidence::High,
    }))
}

async fn fetch_codex_usage() -> anyhow::Result<Option<DesktopUsage>> {
    let (today_start_ms, month_start_ms) = period_starts_ms();
    let sql = format!(
        "SELECT \
         COALESCE(SUM(CASE WHEN COALESCE(created_at_ms, created_at * 1000) >= {today_start_ms} THEN tokens_used ELSE 0 END),0), \
         COALESCE(SUM(tokens_used),0) \
         FROM threads \
         WHERE COALESCE(created_at_ms, created_at * 1000) >= {month_start_ms} AND tokens_used > 0;"
    );
    let remote = format!(
        "cmd /c if exist \"%USERPROFILE%\\.codex\\state_5.sqlite\" \
         (sqlite3 -separator \"|\" \"%USERPROFILE%\\.codex\\state_5.sqlite\" \"{sql}\")"
    );
    let stdout = ssh(&remote).await?;
    let line = stdout.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let fields: Vec<&str> = line.split('|').collect();
    if fields.len() != 2 {
        anyhow::bail!("unexpected Codex sqlite output: {line}");
    }

    Ok(Some(DesktopUsage {
        today: TokenBreakdown {
            input: fields[0].parse()?,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: false,
        },
        month: TokenBreakdown {
            input: fields[1].parse()?,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: false,
        },
        source: format!("ssh {SSH_HOST} ~/.codex/state_5.sqlite"),
        confidence: Confidence::Medium,
    }))
}

#[derive(Deserialize)]
struct GeminiSummary {
    today: [u64; 4],
    month: [u64; 4],
}

async fn fetch_gemini_usage() -> anyhow::Result<Option<DesktopUsage>> {
    let (today_start_ms, month_start_ms) = period_starts_ms();
    let script = format!(
        r#"
import json
from datetime import datetime, timezone
from pathlib import Path
today_start = {today_start_ms}
month_start = {month_start_ms}
today = [0, 0, 0, 0]
month = [0, 0, 0, 0]
root = Path.home() / '.gemini' / 'tmp'
def add(dst, vals):
    for idx, val in enumerate(vals):
        dst[idx] += val
def to_int(value):
    try:
        return int(value or 0)
    except Exception:
        return 0
if root.exists():
    for path in root.rglob('*.jsonl'):
        if 'chats' not in path.parts:
            continue
        try:
            if int(path.stat().st_mtime * 1000) < month_start:
                continue
            fh = path.open('r', encoding='utf-8', errors='ignore')
        except Exception:
            continue
        with fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except Exception:
                    continue
                if obj.get('type') != 'gemini':
                    continue
                tokens = obj.get('tokens') or {{}}
                timestamp = obj.get('timestamp')
                if not timestamp:
                    continue
                try:
                    dt = datetime.fromisoformat(timestamp.replace('Z', '+00:00'))
                    if dt.tzinfo is None:
                        dt = dt.replace(tzinfo=timezone.utc)
                    ts_ms = int(dt.timestamp() * 1000)
                except Exception:
                    continue
                output = to_int(tokens.get('output'))
                total = tokens.get('total')
                if total is not None:
                    vals = [max(to_int(total) - output, 0), output, 0, 0]
                else:
                    vals = [
                        to_int(tokens.get('input')) + to_int(tokens.get('thoughts')),
                        output,
                        0,
                        to_int(tokens.get('cached')),
                    ]
                if ts_ms >= month_start:
                    add(month, vals)
                if ts_ms >= today_start:
                    add(today, vals)
print(json.dumps({{'today': today, 'month': month}}))
"#
    );
    let remote = format!(
        "py -3 -c \"exec(bytes.fromhex('{}').decode())\"",
        hex_encode(script.as_bytes())
    );
    let stdout = ssh(&remote).await?;
    let line = stdout.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let summary: GeminiSummary = serde_json::from_str(line)?;

    Ok(Some(DesktopUsage {
        today: gemini_breakdown(summary.today),
        month: gemini_breakdown(summary.month),
        source: format!("ssh {SSH_HOST} ~/.gemini/tmp/**/chats/*.jsonl"),
        confidence: Confidence::High,
    }))
}

fn breakdown_from_fields(fields: &[&str], cost_exact: bool) -> anyhow::Result<TokenBreakdown> {
    Ok(TokenBreakdown {
        input: fields[0].parse()?,
        output: fields[1].parse()?,
        cache_creation: fields[2].parse()?,
        cache_read: fields[3].parse()?,
        cost_usd: fields[4].parse()?,
        cost_exact,
    })
}

fn gemini_breakdown(vals: [u64; 4]) -> TokenBreakdown {
    TokenBreakdown {
        input: vals[0],
        output: vals[1],
        cache_creation: vals[2],
        cache_read: vals[3],
        cost_usd: 0.0,
        cost_exact: false,
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn parse_token(creds_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(creds_json.trim()).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    // skip if expired
    if let Some(exp) = oauth.get("expiresAt").and_then(|e| e.as_i64()) {
        let now_ms = Utc::now().timestamp_millis();
        if exp <= now_ms {
            return None;
        }
    }
    oauth
        .get("accessToken")
        .and_then(|t| t.as_str())
        .map(String::from)
}

#[derive(serde::Deserialize)]
struct ApiWindow {
    utilization: f64,
    #[serde(default)]
    resets_at: Option<DateTime<Utc>>,
}

#[derive(serde::Deserialize)]
struct ApiUsage {
    five_hour: Option<ApiWindow>,
    seven_day: Option<ApiWindow>,
}

async fn fetch_claude_usage(
    token: &str,
) -> anyhow::Result<Option<(UtilizationWindow, UtilizationWindow)>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let resp = client
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status());
    }
    let usage: ApiUsage = resp.json().await?;
    let (Some(s), Some(w)) = (usage.five_hour, usage.seven_day) else {
        return Ok(None);
    };
    Ok(Some((
        UtilizationWindow {
            utilization: s.utilization,
            resets_at: s.resets_at.unwrap_or_else(Utc::now),
            label: "5h".to_string(),
        },
        UtilizationWindow {
            utilization: w.utilization,
            resets_at: w.resets_at.unwrap_or_else(Utc::now),
            label: "7d".to_string(),
        },
    )))
}
