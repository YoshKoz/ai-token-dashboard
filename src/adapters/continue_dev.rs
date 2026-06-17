use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use dirs::home_dir;
use serde::Deserialize;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct ContinueDevAdapter;

#[async_trait]
impl Adapter for ContinueDevAdapter {
    fn id(&self) -> &'static str {
        "continue_dev"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        // Continue.dev is a VS Code extension, not a CLI binary
        let data_dir = home_dir().map(|h| h.join(".continue"));
        let installed = data_dir.as_ref().map(|d| d.exists()).unwrap_or(false);

        let (mut today, mut month, source_files) = parse_usage_files().unwrap_or_default();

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

        let (status, msg) = if installed {
            if !today.is_empty() || !month.is_empty() {
                (
                    AppStatus::Active {
                        today: if today.is_empty() { None } else { Some(today) },
                        month: if month.is_empty() { None } else { Some(month) },
                        session_util: None,
                        week_util: None,
                        all_utils: vec![],
                        source: format!("~/.continue sessions/dev_data ({} files)", source_files),
                        confidence: Confidence::High,
                    },
                    String::new(),
                )
            } else {
                (
                    AppStatus::InstalledNoSource,
                    "VS Code extension — no nonzero session usage found".to_string(),
                )
            }
        } else {
            (AppStatus::NotInstalled, "not installed".to_string())
        };

        Ok(AppInfo {
            id: "continue_dev",
            display_name: "Continue.dev",
            binary_path: None,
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

#[derive(Deserialize)]
struct ContinueSession {
    usage: Option<ContinueUsage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContinueUsage {
    total_cost: Option<f64>,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptTokensDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokensGeneratedEvent {
    timestamp: Option<String>,
    prompt_tokens: Option<u64>,
    generated_tokens: Option<u64>,
}

fn parse_usage_files() -> Result<(TokenBreakdown, TokenBreakdown, usize)> {
    let Some(home) = home_dir() else {
        return Ok(Default::default());
    };
    let sessions_dir = home.join(".continue").join("sessions");
    if !sessions_dir.exists() {
        return Ok(Default::default());
    }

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
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let month_start = Local
        .with_ymd_and_hms(local_now.year(), local_now.month(), 1, 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis());

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();
    let mut source_files = 0usize;

    for entry in std::fs::read_dir(&sessions_dir)?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if path.file_name().and_then(|n| n.to_str()) == Some("sessions.json") {
            continue;
        }

        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if modified_ms < month_start {
            continue;
        }

        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(_) => continue,
        };
        let session: ContinueSession = match serde_json::from_str(&content) {
            Ok(session) => session,
            Err(_) => continue,
        };
        let Some(usage) = session.usage else {
            continue;
        };
        let details = usage.prompt_tokens_details;
        let cache_read = details.as_ref().and_then(|d| d.cached_tokens).unwrap_or(0);
        let cache_write = details.and_then(|d| d.cache_write_tokens).unwrap_or(0);
        let bd = TokenBreakdown {
            input: usage.prompt_tokens.unwrap_or(0),
            output: usage.completion_tokens.unwrap_or(0),
            cache_creation: cache_write,
            cache_read,
            cost_usd: usage.total_cost.unwrap_or(0.0),
            cost_exact: true,
        };
        source_files += 1;
        if bd.is_empty() && bd.cost_usd <= 0.0 {
            continue;
        }
        if modified_ms >= today_start {
            today.add(&bd);
        }
        month.add(&bd);
    }

    let dev_data_dir = home.join(".continue").join("dev_data").join("0.2.0");
    let tokens_file = dev_data_dir.join("tokensGenerated.jsonl");
    if tokens_file.exists() {
        source_files += 1;
        let content = std::fs::read_to_string(tokens_file)?;
        for line in content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let event: TokensGeneratedEvent = match serde_json::from_str(line) {
                Ok(event) => event,
                Err(_) => continue,
            };
            let Some(ts) = event
                .timestamp
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
            else {
                continue;
            };
            if ts.timestamp_millis() < month_start {
                continue;
            }

            let bd = TokenBreakdown {
                input: event.prompt_tokens.unwrap_or(0),
                output: event.generated_tokens.unwrap_or(0),
                cache_creation: 0,
                cache_read: 0,
                cost_usd: 0.0,
                cost_exact: false,
            };
            if bd.is_empty() {
                continue;
            }
            if ts.timestamp_millis() >= today_start {
                today.add(&bd);
            }
            month.add(&bd);
        }
    }

    Ok((today, month, source_files))
}
