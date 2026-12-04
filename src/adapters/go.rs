use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Local, Utc};
use tokio::task;

use crate::adapters::opencode_shared::{self, SessionFilter};
use crate::adapters::provider_auth;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown, UtilizationWindow};

pub struct GoAdapter;

#[async_trait]
impl Adapter for GoAdapter {
    fn id(&self) -> &'static str {
        "go"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("opencode")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let version = opencode_shared::detect_version(&binary).await;

        let db_path = opencode_shared::find_db_path();

        let Some(db_path) = db_path else {
            let status = if binary.is_some() {
                AppStatus::InstalledNoSource
            } else {
                AppStatus::NotInstalled
            };
            return Ok(AppInfo {
                id: "go",
                display_name: "OpenCode Go",
                binary_path: binary,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status,
                status_message: "database not found".to_string(),
                plan: Some(cfg.plan.clone().unwrap_or_else(|| "Go".to_string())),
                subscription_cost_eur: cfg.subscription_cost_eur,
                next_reset: None,
                last_updated: Utc::now(),
            });
        };

        let source = db_path.to_string_lossy().to_string();
        let (today_start_ms, month_start_ms) = opencode_shared::today_month_start_ms();
        let provider_id = "opencode-go".to_string();

        let db_for_query = db_path.clone();
        let (mut today, mut month) = task::spawn_blocking(move || {
            opencode_shared::stats_sessions_by_provider(
                &db_for_query,
                &provider_id,
                today_start_ms,
                month_start_ms,
                SessionFilter::All,
            )
        })
        .await
        .context("spawn_blocking panicked")??;

        // Go is a flat $10/mo subscription — DB cost values are internal usage-budget
        // accounting against the monthly spend cap, not actual charges. The spend
        // cap IS the real quota (token ratios are meaningless), so it drives a
        // budget window below; the cost column itself stays clean.
        today.cost_usd = 0.0;
        today.cost_exact = false;
        month.cost_usd = 0.0;
        month.cost_exact = false;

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

        // Allowance meters live only in the opencode console API; local stats
        // report $0 for Go. Fall back to the plan's fixed reset rules if the
        // console login is missing or expired.
        let live = fetch_console_status().await;
        let (all_utils, next_reset, reset_note, live_plan) = match live {
            Ok(status) => {
                let note = status.note();
                (status.windows(), None, note, status.plan_name())
            }
            Err(error) => {
                let weekly_reset = opencode_shared::next_monday_utc();
                let renewal = cfg.billing_day.and_then(opencode_shared::next_billing_date);
                let note = format!("Go usage unavailable ({error:#})");
                (
                    vec![],
                    Some(renewal.map_or(weekly_reset, |r| r.min(weekly_reset))),
                    note,
                    None,
                )
            }
        };
        let plan = live_plan
            .or_else(|| cfg.plan.clone())
            .unwrap_or_else(|| "Go".to_string());

        // Server-side rate-limit wall from the opencode log, if any.
        let hits = opencode_shared::recent_quota_hits(&db_path);
        let is_go = |h: &opencode_shared::QuotaHit| h.provider_id == "opencode-go";
        let (status, status_message) = if let Some(hit) = opencode_shared::active_hit(&hits, is_go)
        {
            (
                AppStatus::QuotaExhausted {
                    reset_at: Some(hit.reset_at),
                    source: format!("opencode.log ({})", hit.session_id),
                },
                format!(
                    "rate-limited at {} — retrying",
                    hit.hit_at.with_timezone(&Local).format("%H:%M")
                ),
            )
        } else {
            let msg = opencode_shared::latest_hit(&hits, is_go)
                .map(|h| {
                    format!(
                        "quota hit {} (recovered)",
                        h.hit_at.with_timezone(&Local).format("%H:%M")
                    )
                })
                .unwrap_or(reset_note);
            (
                AppStatus::Active {
                    today: Some(today),
                    month: Some(month),
                    session_util: None,
                    week_util: None,
                    all_utils,
                    source,
                    confidence: Confidence::High,
                },
                msg,
            )
        };

        Ok(AppInfo {
            id: "go",
            display_name: "OpenCode Go",
            binary_path: binary,
            version,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status,
            status_message,
            plan: Some(plan),
            subscription_cost_eur: cfg.subscription_cost_eur,
            next_reset,
            last_updated: Utc::now(),
        })
    }
}

const GO_USAGE_ENDPOINT: &str = "https://opencode.ai/inference/go/v1/usage";
const GO_STATUS_ENDPOINT: &str = "https://opencode.ai/console/api/go/status";
const BILLING_STATUS_ENDPOINT: &str = "https://opencode.ai/console/api/billing/status";

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meter {
    resets_at: Option<DateTime<Utc>>,
    limit_micro_cents: String,
    used_micro_cents: String,
}

#[derive(serde::Deserialize)]
struct Meters {
    #[serde(rename = "fiveHour")]
    five_hour: Option<Meter>,
    week: Option<Meter>,
    month: Option<Meter>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Access {
    ends_at: Option<DateTime<Utc>>,
    meters: Meters,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoStatus {
    product: Option<String>,
    #[serde(default)]
    cancel_at_period_end: bool,
    access: Option<Access>,
    #[serde(skip)]
    available_usd: Option<f64>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BillingStatus {
    available_micro_cents: Option<String>,
}

#[derive(serde::Deserialize)]
struct UsageResponse {
    usage: UsageWindows,
}

#[derive(serde::Deserialize)]
struct UsageWindows {
    rolling: Option<UsageWindow>,
    weekly: Option<UsageWindow>,
    monthly: Option<UsageWindow>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageWindow {
    percent: f64,
    resets_at: Option<DateTime<Utc>>,
}

/// Console amounts are micro-cents: 1 USD = 100 cents = 1e8 micro-cents.
fn micro_cents_to_usd(raw: &str) -> Option<f64> {
    raw.parse::<f64>().ok().map(|v| v / 1e8)
}

impl GoStatus {
    fn plan_name(&self) -> Option<String> {
        match self.product.as_deref()? {
            "go-plus" => Some("Go Plus".to_string()),
            "go-teams" => Some("Go Teams".to_string()),
            "go" => Some("Go".to_string()),
            other => Some(other.to_string()),
        }
    }

    fn windows(&self) -> Vec<UtilizationWindow> {
        let Some(access) = &self.access else {
            return vec![];
        };
        let m = &access.meters;
        [(&m.five_hour, "5h"), (&m.week, "wk"), (&m.month, "mo")]
            .into_iter()
            .filter_map(|(meter, label)| {
                let meter = meter.as_ref()?;
                let limit = micro_cents_to_usd(&meter.limit_micro_cents)?;
                let used = micro_cents_to_usd(&meter.used_micro_cents)?;
                if limit <= 0.0 {
                    return None;
                }
                Some(UtilizationWindow {
                    utilization: (used / limit * 100.0).clamp(0.0, 100.0),
                    // A 5h window that has not started has no reset; an already
                    // passed instant renders as "no active window".
                    resets_at: meter.resets_at.unwrap_or_else(Utc::now),
                    label: label.to_string(),
                })
            })
            .collect()
    }

    fn note(&self) -> String {
        let mut parts = vec![];
        if let Some(end) = self.access.as_ref().and_then(|a| a.ends_at) {
            let end = end.with_timezone(&Local).format("%b %-d %H:%M");
            parts.push(if self.cancel_at_period_end {
                format!("cancelled, ends {end}")
            } else {
                format!("renews {end}")
            });
        }
        if let Some(usd) = self.available_usd {
            parts.push(format!("extra-usage credit ${usd:.2}"));
        }
        parts.join(" · ")
    }
}

/// Prefer OpenCode's documented Go usage API. The legacy Console endpoint is
/// retained as a fallback for OAuth-only accounts.
async fn fetch_console_status() -> Result<GoStatus> {
    if let Some(token) = provider_auth::resolve_key(None, "OPENCODE_API_KEY", "opencode-go") {
        match fetch_go_usage(&token).await {
            Ok(status) => return Ok(status),
            Err(error) => {
                if provider_auth::opencode_credential("opencode", "access").is_none() {
                    return Err(error);
                }
                tracing::debug!("Go usage API failed, trying Console OAuth: {error:#}");
            }
        }
    }

    let token = provider_auth::opencode_credential("opencode", "access")
        .context("no OpenCode Go API key or Console OAuth login")?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .user_agent("ai-token-dashboard")
        .build()?;
    let get = |url: &'static str| client.get(url).bearer_auth(&token).send();
    let resp = get(GO_STATUS_ENDPOINT).await?;
    if !resp.status().is_success() {
        anyhow::bail!("go/status HTTP {}", resp.status().as_u16());
    }
    let mut status: GoStatus = resp.json().await.context("parsing go/status")?;
    if let Ok(resp) = get(BILLING_STATUS_ENDPOINT).await {
        if let Ok(billing) = resp.json::<BillingStatus>().await {
            status.available_usd = billing
                .available_micro_cents
                .as_deref()
                .and_then(micro_cents_to_usd);
        }
    }
    Ok(status)
}

async fn fetch_go_usage(token: &str) -> Result<GoStatus> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .user_agent("ai-token-dashboard")
        .build()?;
    let get = |url: &'static str| client.get(url).bearer_auth(token).send();
    let resp = get(GO_USAGE_ENDPOINT).await?;
    if !resp.status().is_success() {
        anyhow::bail!("Go usage API HTTP {}", resp.status().as_u16());
    }
    let mut status = parse_usage_status(resp.json().await.context("parsing Go usage API")?)?;
    if let Ok(resp) = get(BILLING_STATUS_ENDPOINT).await {
        if let Ok(billing) = resp.json::<BillingStatus>().await {
            status.available_usd = billing
                .available_micro_cents
                .as_deref()
                .and_then(micro_cents_to_usd);
        }
    }
    Ok(status)
}

fn parse_usage_status(body: serde_json::Value) -> Result<GoStatus> {
    let response: UsageResponse = serde_json::from_value(body)?;
    Ok(GoStatus {
        product: None,
        cancel_at_period_end: false,
        access: Some(Access {
            ends_at: None,
            meters: Meters {
                five_hour: response.usage.rolling.map(usage_meter),
                week: response.usage.weekly.map(usage_meter),
                month: response.usage.monthly.map(usage_meter),
            },
        }),
        available_usd: None,
    })
}

fn usage_meter(window: UsageWindow) -> Meter {
    Meter {
        resets_at: window.resets_at,
        limit_micro_cents: "100000000".to_string(),
        used_micro_cents: (window.percent / 100.0 * 100_000_000.0).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_usage_status, GoStatus};

    #[test]
    fn formats_go_teams_plan_name() {
        let status = GoStatus {
            product: Some("go-teams".to_string()),
            cancel_at_period_end: false,
            access: None,
            available_usd: None,
        };

        assert_eq!(status.plan_name().as_deref(), Some("Go Teams"));
    }

    #[test]
    fn parses_documented_usage_percent_windows() {
        let status = parse_usage_status(serde_json::json!({
            "usage": {
                "rolling": {"status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00Z"},
                "weekly": {"status": "rate-limited", "percent": 100, "resetsAt": "2026-11-23T00:00:00Z"},
                "monthly": {"status": "ok", "percent": 50, "resetsAt": "2026-12-01T00:00:00Z"}
            }
        }))
        .unwrap();
        let windows = status.windows();

        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].utilization, 30.0);
        assert_eq!(windows[1].utilization, 100.0);
        assert_eq!(windows[2].utilization, 50.0);
    }
}
