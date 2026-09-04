//! GitHub Copilot.
//!
//! Copilot bills premium model requests against a monthly allowance and
//! publishes the counter on the same endpoint the editors use. The OAuth token
//! OpenCode already stores is enough to read it.

use anyhow::{bail, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use std::time::Duration;

use crate::adapters::provider_auth;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, UtilizationWindow};

pub struct CopilotAdapter;

const USER_ENDPOINT: &str = "https://api.github.com/copilot_internal/user";

#[derive(Deserialize)]
struct QuotaSnapshot {
    /// Percentage of the allowance still available (100.0 = untouched).
    percent_remaining: f64,
    unlimited: bool,
    #[serde(default)]
    entitlement: f64,
    #[serde(default)]
    credits_used: f64,
}

#[derive(Deserialize)]
struct CopilotUser {
    copilot_plan: Option<String>,
    quota_reset_date_utc: Option<DateTime<Utc>>,
    #[serde(default)]
    quota_snapshots: HashMap<String, QuotaSnapshot>,
}

#[async_trait]
impl Adapter for CopilotAdapter {
    fn id(&self) -> &'static str {
        "copilot"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let token = provider_auth::opencode_credential("github-copilot", "access");

        let Some(token) = token else {
            return Ok(info(
                cfg,
                None,
                vec![],
                "no Copilot OAuth token in the OpenCode credential store".to_string(),
                "credential store".to_string(),
            ));
        };

        let user = match fetch_user(&token).await {
            Ok(u) => u,
            Err(e) => {
                return Ok(info(
                    cfg,
                    None,
                    vec![],
                    format!(
                    "usage API failed ({e:#}) — token likely expired; re-run `opencode auth login`"
                ),
                    USER_ENDPOINT.to_string(),
                ))
            }
        };

        let resets_at = user.quota_reset_date_utc;
        let mut windows = Vec::new();
        let mut message = String::new();

        // Only metered quotas get a bar; chat/completions are unlimited on paid
        // plans and would render as a permanently empty bar.
        for (name, snap) in &user.quota_snapshots {
            if snap.unlimited {
                continue;
            }
            let Some(resets_at) = resets_at else { continue };
            windows.push(UtilizationWindow {
                utilization: (100.0 - snap.percent_remaining).clamp(0.0, 100.0),
                resets_at,
                label: short_label(name),
            });
            if snap.credits_used > snap.entitlement && snap.entitlement > 0.0 {
                message = format!(
                    "{} over allowance: {:.0}/{:.0} used",
                    short_label(name),
                    snap.credits_used,
                    snap.entitlement
                );
            }
        }
        windows.sort_by(|a, b| b.utilization.total_cmp(&a.utilization));

        Ok(info(
            cfg,
            user.copilot_plan.clone(),
            windows,
            message,
            USER_ENDPOINT.to_string(),
        ))
    }
}

/// Compact bar label, e.g. `premium_interactions` -> `prem`.
fn short_label(quota_id: &str) -> String {
    match quota_id {
        "premium_interactions" => "prem".to_string(),
        other => other.split('_').next().unwrap_or(other).to_string(),
    }
}

fn info(
    cfg: &AppConfig,
    plan: Option<String>,
    all_utils: Vec<UtilizationWindow>,
    status_message: String,
    source: String,
) -> AppInfo {
    AppInfo {
        id: "copilot",
        display_name: "GitHub Copilot",
        binary_path: None,
        version: None,
        hourly_limit: cfg.hourly_limit_tokens,
        daily_limit: cfg.daily_limit_tokens,
        weekly_limit: cfg.weekly_limit_tokens,
        monthly_limit: cfg.monthly_limit_tokens,
        status: AppStatus::Active {
            today: None,
            month: None,
            session_util: None,
            week_util: None,
            all_utils,
            source,
            confidence: Confidence::High,
        },
        status_message,
        plan,
        subscription_cost_eur: cfg.subscription_cost_eur,
        last_updated: Utc::now(),
    }
}

async fn fetch_user(token: &str) -> Result<CopilotUser> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = client
        .get(USER_ENDPOINT)
        .header("Authorization", format!("token {token}"))
        .header("Editor-Version", "vscode/1.99")
        .header("User-Agent", "ai-token-dashboard")
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("HTTP {}", resp.status());
    }
    Ok(resp.json::<CopilotUser>().await?)
}
