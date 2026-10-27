//! DeepSeek.
//!
//! Prepaid credit, not a quota: DeepSeek publishes a wallet balance and a flag
//! for whether that balance still covers requests. There is no usage window to
//! draw a bar from, so the row reports the balance itself.

use anyhow::{bail, Result};
use async_trait::async_trait;
use chrono::Utc;
use serde::Deserialize;
use std::time::Duration;

use crate::adapters::provider_auth;
use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence};

pub struct DeepSeekAdapter;

const BALANCE_ENDPOINT: &str = "https://api.deepseek.com/user/balance";

#[derive(Deserialize)]
struct BalanceInfo {
    currency: String,
    total_balance: String,
}

#[derive(Deserialize)]
struct BalanceResponse {
    /// False once the balance can no longer pay for a request.
    is_available: bool,
    #[serde(default)]
    balance_infos: Vec<BalanceInfo>,
}

#[async_trait]
impl Adapter for DeepSeekAdapter {
    fn id(&self) -> &'static str {
        "deepseek"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let key =
            provider_auth::resolve_key(cfg.api_key_file.as_deref(), "DEEPSEEK_API_KEY", "deepseek");
        let stored_key = provider_auth::opencode_credential("deepseek", "key");

        let Some(key) = key else {
            return Ok(info(
                cfg,
                "no API key (set DEEPSEEK_API_KEY or add it to OpenCode)".to_string(),
                "credential store".to_string(),
            ));
        };

        let message = match fetch_balance(&key).await {
            Ok(balance) => describe(&balance),
            Err(error)
                if (error.to_string().contains("HTTP 401")
                    || error.to_string().contains("HTTP 403"))
                    && stored_key.as_deref().is_some_and(|stored| stored != key) =>
            {
                match fetch_balance(stored_key.as_deref().unwrap()).await {
                    Ok(balance) => describe(&balance),
                    Err(fallback_error) => format!("balance API failed ({fallback_error:#})"),
                }
            }
            Err(error) => format!("balance API failed ({error:#})"),
        };

        Ok(info(cfg, message, BALANCE_ENDPOINT.to_string()))
    }
}

fn describe(balance: &BalanceResponse) -> String {
    if balance.balance_infos.is_empty() {
        return "no balance returned".to_string();
    }
    let mut totals = std::collections::BTreeMap::<String, f64>::new();
    for info in &balance.balance_infos {
        let Ok(amount) = info.total_balance.parse::<f64>() else {
            return format!("invalid {} balance returned", info.currency);
        };
        *totals.entry(info.currency.clone()).or_insert(0.0) += amount;
    }
    let amount = totals
        .iter()
        .map(|(currency, value)| {
            // Avoid displaying IEEE signed zero after parsing "-0.00" or summing
            // small balances. Values that round to zero cents are zero to users.
            let normalized = if (*value * 100.0).round() == 0.0 {
                0.0
            } else {
                *value
            };
            format!("{normalized:.2} {currency}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    if balance.is_available {
        format!("{amount} left")
    } else {
        format!("{amount} — out of credit, top up to use the API")
    }
}

fn info(cfg: &AppConfig, status_message: String, source: String) -> AppInfo {
    AppInfo {
        id: "deepseek",
        display_name: "DeepSeek",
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
            confidence: Confidence::High,
        },
        status_message,
        plan: Some("prepaid".to_string()),
        subscription_cost_eur: cfg.subscription_cost_eur,
        last_updated: Utc::now(),
    }
}

async fn fetch_balance(key: &str) -> Result<BalanceResponse> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = client
        .get(BALANCE_ENDPOINT)
        .header("Authorization", format!("Bearer {key}"))
        .send()
        .await?;
    if !resp.status().is_success() {
        bail!("HTTP {}", resp.status());
    }
    Ok(resp.json::<BalanceResponse>().await?)
}

#[cfg(test)]
mod tests {
    use super::{describe, BalanceInfo, BalanceResponse};

    fn balance(is_available: bool, values: &[(&str, &str)]) -> BalanceResponse {
        BalanceResponse {
            is_available,
            balance_infos: values
                .iter()
                .map(|(total_balance, currency)| BalanceInfo {
                    total_balance: total_balance.to_string(),
                    currency: currency.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn signed_zero_is_normalized() {
        let text = describe(&balance(false, &[("-0.00", "USD")]));
        assert_eq!(text, "0.00 USD — out of credit, top up to use the API");
    }

    #[test]
    fn balances_are_summed_per_currency() {
        let text = describe(&balance(
            true,
            &[("1.00", "USD"), ("2.50", "USD"), ("4.00", "CNY")],
        ));
        assert_eq!(text, "4.00 CNY, 3.50 USD left");
    }
}
