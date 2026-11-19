//! ElevenLabs.
//!
//! The subscription endpoint reports characters used against the plan's monthly
//! character allowance plus the reset time, which maps cleanly onto a quota bar.
//! Reading it needs a key with the `user_read` permission; scoped keys made for
//! text-to-speech alone will be rejected, and the row says so.

use anyhow::{bail, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::time::Duration;

use crate::adapters::provider_auth;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, UtilizationWindow};

pub struct ElevenLabsAdapter;

const SUBSCRIPTION_ENDPOINT: &str = "https://api.elevenlabs.io/v1/user/subscription";

#[derive(Deserialize)]
struct Subscription {
    tier: Option<String>,
    character_count: Option<u64>,
    character_limit: Option<u64>,
    next_character_count_reset_unix: Option<i64>,
}

#[async_trait]
impl Adapter for ElevenLabsAdapter {
    fn id(&self) -> &'static str {
        "elevenlabs"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let key = provider_auth::resolve_key(
            cfg.api_key_file.as_deref(),
            "ELEVENLABS_API_KEY",
            "elevenlabs",
        );

        let Some(key) = key else {
            return Ok(info(
                cfg,
                None,
                vec![],
                "no API key (set ELEVENLABS_API_KEY, add it to OpenCode, or configure api_key_file)".to_string(),
                "credential store".to_string(),
            ));
        };

        match fetch_subscription(&key).await {
            Ok(sub) => {
                let (windows, message) = build(&sub);
                Ok(info(
                    cfg,
                    sub.tier,
                    windows,
                    message,
                    SUBSCRIPTION_ENDPOINT.to_string(),
                ))
            }
            Err(e) => Ok(info(
                cfg,
                None,
                vec![],
                format!("subscription API failed ({e:#})"),
                SUBSCRIPTION_ENDPOINT.to_string(),
            )),
        }
    }
}

fn build(sub: &Subscription) -> (Vec<UtilizationWindow>, String) {
    let (Some(used), Some(limit)) = (sub.character_count, sub.character_limit) else {
        return (vec![], "no character quota reported".to_string());
    };
    if limit == 0 {
        return (
            vec![],
            format!("{used} characters used (no limit reported)"),
        );
    }
    let resets_at = sub
        .next_character_count_reset_unix
        .and_then(|t| DateTime::from_timestamp(t, 0));
    let Some(resets_at) = resets_at else {
        return (
            vec![],
            format!("{used}/{limit} characters used (no reset time)"),
        );
    };
    (
        vec![UtilizationWindow {
            utilization: (used as f64 / limit as f64 * 100.0).clamp(0.0, 100.0),
            resets_at,
            label: "mo-char".to_string(),
        }],
        String::new(),
    )
}

fn info(
    cfg: &AppConfig,
    plan: Option<String>,
    all_utils: Vec<UtilizationWindow>,
    status_message: String,
    source: String,
) -> AppInfo {
    AppInfo {
        id: "elevenlabs",
        display_name: "ElevenLabs",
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

async fn fetch_subscription(key: &str) -> Result<Subscription> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = client
        .get(SUBSCRIPTION_ENDPOINT)
        .header("xi-api-key", key)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        // The permission error is the common one and is actionable, so surface
        // its text rather than a bare status code.
        let body = resp.text().await.unwrap_or_default();
        if body.contains("user_read") {
            bail!("key lacks the user_read permission");
        }
        bail!("HTTP {status}");
    }
    Ok(resp.json::<Subscription>().await?)
}
