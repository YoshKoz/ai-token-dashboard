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
    #[serde(default)]
    token_based_billing: bool,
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
        let mut token = provider_auth::resolve_key(
            cfg.api_key_file.as_deref(),
            "COPILOT_TOKEN",
            "github-copilot",
        );
        if token.is_none() {
            token = provider_auth::opencode_credential("github-copilot", "access");
        }
        if token.is_none() {
            if let Ok(key) = std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN")) {
                if !key.is_empty() {
                    token = Some(key);
                }
            }
        }
        let user = if let Some(token) = token {
            match fetch_user(&token).await {
                Ok(user) => user,
                Err(error) if is_auth_error(&error) => match gh_cli_user().await {
                    Some(user) => user,
                    None => {
                        return Ok(info(
                            cfg,
                            None,
                            vec![],
                            format!("usage API rejected saved tokens ({error:#})"),
                            USER_ENDPOINT.to_string(),
                        ));
                    }
                },
                Err(error) => {
                    return Ok(info(
                        cfg,
                        None,
                        vec![],
                        format!("usage API failed ({error:#})"),
                        USER_ENDPOINT.to_string(),
                    ));
                }
            }
        } else if let Some(user) = gh_cli_user().await {
            user
        } else {
            return Ok(info(
                cfg,
                None,
                vec![],
                "no Copilot credential (log in with `gh auth login` or configure OpenCode)".to_string(),
                "credential store".to_string(),
            ));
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
                label: if snap.token_based_billing && name == "premium_interactions" {
                    "credits".to_string()
                } else {
                    short_label(name)
                },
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

        // copilot_plan is "individual" for every personal tier; the allowance
        // identifies it (docs.github.com/en/copilot/get-started/plans):
        // AI credits Pro 1500 / Pro+ 7000 / Max 20000, legacy requests Pro 300 / Pro+ 1500.
        let plan = match user
            .quota_snapshots
            .get("premium_interactions")
            .map(|s| (s.token_based_billing, s.entitlement as u64))
        {
            Some((true, 1500)) | Some((false, 300)) => Some("Pro".to_string()),
            Some((true, 7000)) | Some((false, 1500)) => Some("Pro+".to_string()),
            Some((true, 20000)) => Some("Max".to_string()),
            Some((false, 50)) => Some("Free".to_string()),
            _ => user.copilot_plan.clone(),
        };

        Ok(info(
            cfg,
            plan,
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
        next_reset: None,
        last_updated: Utc::now(),
    }
}

fn is_auth_error(error: &anyhow::Error) -> bool {
    error.to_string().contains("HTTP 401") || error.to_string().contains("HTTP 403")
}

async fn gh_cli_user() -> Option<CopilotUser> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("gh")
            .args(["api", "copilot_internal/user"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if out.status.success() {
        return serde_json::from_slice(&out.stdout).ok();
    }
    None
}

async fn fetch_user(token: &str) -> Result<CopilotUser> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let auth_header =
        if token.starts_with("gho_") || token.starts_with("ghu_") || token.starts_with("ghp_") {
            format!("Bearer {token}")
        } else {
            format!("token {token}")
        };
    let mut resp = client
        .get(USER_ENDPOINT)
        .header("Authorization", &auth_header)
        .header("Editor-Version", "vscode/1.99.0")
        .header("User-Agent", "GitHubCopilotChat/0.22.4")
        .send()
        .await?;
    // Fall back to Bearer if token scheme was rejected with 401/403
    if (resp.status() == reqwest::StatusCode::UNAUTHORIZED
        || resp.status() == reqwest::StatusCode::FORBIDDEN)
        && !auth_header.starts_with("Bearer ")
    {
        let retry = client
            .get(USER_ENDPOINT)
            .header("Authorization", format!("Bearer {token}"))
            .header("Editor-Version", "vscode/1.99.0")
            .header("User-Agent", "GitHubCopilotChat/0.22.4")
            .send()
            .await?;
        if retry.status().is_success() {
            resp = retry;
        }
    }
    if !resp.status().is_success() {
        bail!("HTTP {}", resp.status());
    }
    Ok(resp.json::<CopilotUser>().await?)
}
