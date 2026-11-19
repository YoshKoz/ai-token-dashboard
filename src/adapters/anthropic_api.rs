//! Anthropic API credits (pay-as-you-go, separate from the Claude Pro plan).
//!
//! Anthropic exposes no balance endpoint to a normal API key, so there is no
//! number to draw a bar from. What a key *can* observe is whether it still has
//! credit: the free `count_tokens` endpoint returns a "credit balance is too
//! low" error once the account is empty. The row reports that reachability
//! check and nothing more, so it never implies a balance it cannot see.

use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::adapters::provider_auth;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence};

pub struct AnthropicApiAdapter;

const COUNT_TOKENS_ENDPOINT: &str = "https://api.anthropic.com/v1/messages/count_tokens";
/// Cheapest current model; only its name is used, no completion is requested.
const PROBE_MODEL: &str = "claude-haiku-4-5-20251001";

// The probe is a network round trip against a state that changes slowly. Cache
// it so a 5-second refresh loop does not hit Anthropic on every tick.
type ProbeCache = Option<(Instant, String)>;
static PROBE_CACHE: Mutex<ProbeCache> = Mutex::new(None);
const PROBE_CACHE_TTL: Duration = Duration::from_secs(600);

#[async_trait]
impl Adapter for AnthropicApiAdapter {
    fn id(&self) -> &'static str {
        "anthropic_api"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let key = provider_auth::resolve_key(
            cfg.api_key_file.as_deref(),
            "ANTHROPIC_API_KEY",
            "anthropic",
        );

        let Some(key) = key else {
            return Ok(info(
                cfg,
                "no API key (set ANTHROPIC_API_KEY or add it to OpenCode)".to_string(),
                "credential store".to_string(),
            ));
        };

        {
            let guard = PROBE_CACHE.lock().unwrap();
            if let Some((at, message)) = guard.as_ref() {
                if at.elapsed() < PROBE_CACHE_TTL {
                    return Ok(info(
                        cfg,
                        message.clone(),
                        COUNT_TOKENS_ENDPOINT.to_string(),
                    ));
                }
            }
        }

        let message = probe(&key).await;
        *PROBE_CACHE.lock().unwrap() = Some((Instant::now(), message.clone()));

        Ok(info(cfg, message, COUNT_TOKENS_ENDPOINT.to_string()))
    }
}

/// Ask `count_tokens` (billed at nothing) what state the key is in.
async fn probe(key: &str) -> String {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
    {
        Ok(c) => c,
        Err(e) => return format!("probe failed ({e})"),
    };

    let resp = client
        .post(COUNT_TOKENS_ENDPOINT)
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&serde_json::json!({
            "model": PROBE_MODEL,
            "messages": [{"role": "user", "content": "ping"}],
        }))
        .send()
        .await;

    let resp = match resp {
        Ok(r) => r,
        Err(e) => return format!("credit probe failed ({e})"),
    };

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    if status.is_success() {
        return "key valid, credit available (balance not exposed by the API)".to_string();
    }
    if body.contains("credit balance is too low") {
        return "out of credit — top up at console.anthropic.com".to_string();
    }
    if status.as_u16() == 401 {
        return "key rejected (401) — rotate or re-add the key".to_string();
    }
    format!("credit probe failed (HTTP {status})")
}

fn info(cfg: &AppConfig, status_message: String, source: String) -> AppInfo {
    AppInfo {
        id: "anthropic_api",
        display_name: "Anthropic API",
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
            all_utils: vec![],
            source,
            confidence: Confidence::Medium,
        },
        status_message,
        plan: Some("pay-as-you-go".to_string()),
        subscription_cost_eur: cfg.subscription_cost_eur,
        next_reset: None,
        last_updated: Utc::now(),
    }
}
