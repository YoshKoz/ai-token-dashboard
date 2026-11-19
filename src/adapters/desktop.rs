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
            next_reset: None,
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

// Identity probe: dump Claude creds + detect installed CLIs.
// wrapped in `cmd /c` so that PowerShell (the default SSH shell on modern Windows)
// doesn't mangle `&`, `|`, or `%USERPROFILE%` before forwarding to cmd.exe.
// NOTE: no quotes around the type path — escaped quotes get mangled by the
// PowerShell→cmd handoff ("network path was not found"); %USERPROFILE%
// (C:\Users\<name>) has no spaces, so unquoted is safe.
async fn probe() -> anyhow::Result<Vec<AppInfo>> {
    let remote = "cmd /c \"type %USERPROFILE%\\.claude\\.credentials.json & \
                  echo ===MARK=== & \
                  where claude opencode codex gemini llama-server\"";
    let mut args = ssh_base_args();
    args.push(remote.to_string());
    let out = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new("ssh")
            .kill_on_drop(true)
            .args(args)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("ssh probe timed out (15s)"))??;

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
    // If the desktop token is missing/revoked/expired, fall back to the
    // laptop's token for the same account (quota is account-wide).
    let claude_token = parse_token(creds_part);
    let direct = match &claude_token {
        Some(tok) => fetch_claude_usage(tok).await.ok().flatten(),
        None => None,
    };
    let (claude_util, claude_note) = match direct {
        Some(u) => (Some(u), String::new()),
        None => try_laptop_claude_token(creds_part).await,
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
            (AppStatus::Active { .. }, "desktop_claude_code") if !claude_note.is_empty() => {
                claude_note.clone()
            }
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
            next_reset: None,
            last_updated: Utc::now(),
        });
    }
    Ok(infos)
}

fn usage_status(installed: bool, usage: &Option<DesktopUsage>) -> AppStatus {
    if let Some(usage) = usage {
        // Keep explicit zeros when the remote source exists but had no usage in
        // the period — the row then shows today:0 / tokens 0 instead of "─".
        return AppStatus::Active {
            today: Some(usage.today.clone()),
            month: Some(usage.month.clone()),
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
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new("ssh")
            .kill_on_drop(true)
            .args(args)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("ssh command timed out (20s)"))??;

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
    let script = format!(
        r#"
import json, sqlite3, os
db = os.path.expanduser('~/.local/share/opencode/opencode.db')
ts = {today_start_ms}
ms = {month_start_ms}
inp, out, cw, cr, co = 0, 0, 0, 0, 0.0
inp_m, out_m, cw_m, cr_m, co_m = 0, 0, 0, 0, 0.0
try:
    c = sqlite3.connect(db)
    for created, raw in c.execute("SELECT time_created,data FROM message WHERE time_created >= ? AND json_extract(data,'$.role')='assistant'", (ms,)):
        obj = json.loads(raw)
        tokens = obj.get('tokens') or {{}}
        cache = tokens.get('cache') or {{}}
        ti = tokens.get('input') or 0; tr = tokens.get('reasoning') or 0
        to = tokens.get('output') or 0; tcw = cache.get('write') or 0; tcr = cache.get('read') or 0
        t = ti + tr; tc = obj.get('cost') or 0.0
        inp_m += t; out_m += to; cw_m += tcw; cr_m += tcr; co_m += tc
        if created >= ts:
            inp += t; out += to; cw += tcw; cr += tcr; co += tc
except Exception:
    print('')
    exit(0)
print(json.dumps({{'today':[inp,out,cw,cr,co],'month':[inp_m,out_m,cw_m,cr_m,co_m]}}))
"#,
    );
    let remote = format!(
        "py -c \"exec(bytes.fromhex('{}').decode())\"",
        hex_encode(script.as_bytes())
    );
    let stdout = ssh(&remote).await?;
    let line = stdout.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let v: serde_json::Value = serde_json::from_str(line)?;
    let today_arr = v["today"]
        .as_array()
        .and_then(|a| {
            if a.len() >= 5 {
                Some(TokenBreakdown {
                    input: a[0].as_u64().unwrap_or(0),
                    output: a[1].as_u64().unwrap_or(0),
                    cache_creation: a[2].as_u64().unwrap_or(0),
                    cache_read: a[3].as_u64().unwrap_or(0),
                    cost_usd: a[4].as_f64().unwrap_or(0.0),
                    cost_exact: false,
                })
            } else {
                None
            }
        })
        .unwrap_or_default();
    let month_arr = v["month"]
        .as_array()
        .and_then(|a| {
            if a.len() >= 5 {
                Some(TokenBreakdown {
                    input: a[0].as_u64().unwrap_or(0),
                    output: a[1].as_u64().unwrap_or(0),
                    cache_creation: a[2].as_u64().unwrap_or(0),
                    cache_read: a[3].as_u64().unwrap_or(0),
                    cost_usd: a[4].as_f64().unwrap_or(0.0),
                    cost_exact: false,
                })
            } else {
                None
            }
        })
        .unwrap_or_default();

    Ok(Some(DesktopUsage {
        today: if today_arr.is_empty() {
            TokenBreakdown::default()
        } else {
            today_arr
        },
        month: if month_arr.is_empty() {
            TokenBreakdown::default()
        } else {
            month_arr
        },
        source: format!("ssh {SSH_HOST} ~/.local/share/opencode/opencode.db"),
        confidence: Confidence::High,
    }))
}

async fn fetch_codex_usage() -> anyhow::Result<Option<DesktopUsage>> {
    let (today_start_ms, month_start_ms) = period_starts_ms();
    let script = format!(
        r#"
import json, sqlite3, os
db = os.path.expanduser('~/.codex/state_5.sqlite')
if not os.path.isfile(db):
    print('')
    exit(0)
ts = {today_start_ms}
ms = {month_start_ms}
try:
    c = sqlite3.connect(db)
    row = c.execute('SELECT COALESCE(SUM(CASE WHEN COALESCE(created_at_ms, created_at * 1000) >= ? THEN tokens_used ELSE 0 END),0), COALESCE(SUM(tokens_used),0) FROM threads WHERE COALESCE(created_at_ms, created_at * 1000) >= ? AND tokens_used > 0', (ts, ms)).fetchone()
    if row:
        print(json.dumps({{'today':row[0],'month':row[1]}}))
    else:
        print('')
except Exception:
    print('')
"#,
    );
    let remote = format!(
        "py -c \"exec(bytes.fromhex('{}').decode())\"",
        hex_encode(script.as_bytes())
    );
    let stdout = ssh(&remote).await?;
    let line = stdout.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let v: serde_json::Value = serde_json::from_str(line)?;
    let today_val = v["today"].as_u64().unwrap_or(0);
    let month_val = v["month"].as_u64().unwrap_or(0);

    Ok(Some(DesktopUsage {
        today: TokenBreakdown {
            input: today_val,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: false,
        },
        month: TokenBreakdown {
            input: month_val,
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
        "py -c \"exec(bytes.fromhex('{}').decode())\"",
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

/// Fall back to the laptop's Claude token when the desktop's own token is
/// revoked/expired. Only applied when both creds belong to the same org —
/// Claude quota windows are account-wide, so identical numbers would appear
/// on either machine anyway.
async fn try_laptop_claude_token(
    desktop_creds_json: &str,
) -> (Option<(UtilizationWindow, UtilizationWindow)>, String) {
    let none = (None, String::new());
    let desktop_org = serde_json::from_str::<serde_json::Value>(desktop_creds_json.trim())
        .ok()
        .and_then(|v| {
            // organizationUuid is a top-level field in newer creds files;
            // older ones nest it inside claudeAiOauth.
            v.pointer("/organizationUuid")
                .or_else(|| v.pointer("/claudeAiOauth/organizationUuid"))
                .and_then(|u| u.as_str())
                .map(str::to_owned)
        });
    let Some(desktop_org) = desktop_org else {
        return none;
    };
    let Some(path) = dirs::home_dir().map(|h| h.join(".claude").join(".credentials.json")) else {
        return none;
    };
    let Ok(content) = tokio::fs::read_to_string(&path).await else {
        return none;
    };
    let v: serde_json::Value = serde_json::from_str(&content).unwrap_or_default();
    let Some(tok) = v
        .pointer("/claudeAiOauth/accessToken")
        .and_then(|t| t.as_str())
        .map(str::to_owned)
    else {
        return none;
    };
    // Prove same account: the laptop creds file has no organizationUuid, so
    // fetch the profile and compare org uuids against the desktop creds.
    let profile: serde_json::Value = async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .ok()?;
        client
            .get("https://api.anthropic.com/api/oauth/profile")
            .header("Authorization", format!("Bearer {tok}"))
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()
    }
    .await
    .unwrap_or_default();
    let laptop_org = profile
        .pointer("/organization/uuid")
        .and_then(|u| u.as_str());
    if laptop_org != Some(desktop_org.as_str()) {
        return none;
    }
    match fetch_claude_usage(&tok).await.ok().flatten() {
        Some(u) => (
            Some(u),
            "desktop token revoked — re-login `claude` on desktop (quota via laptop, same account)"
                .to_string(),
        ),
        None => none,
    }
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
        .filter(|t| !t.is_empty())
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
