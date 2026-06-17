use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use serde::Deserialize;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence};

pub struct OllamaAdapter;

#[derive(Deserialize)]
struct TagsResponse {
    models: Vec<OllamaModel>,
}

#[derive(Deserialize)]
struct PsResponse {
    models: Vec<OllamaModel>,
}

#[derive(Deserialize)]
struct OllamaModel {
    name: Option<String>,
    model: Option<String>,
}

#[async_trait]
impl Adapter for OllamaAdapter {
    fn id(&self) -> &'static str {
        "ollama"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("ollama")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let version = detect_version(&binary).await;

        if binary.is_none() {
            return Ok(AppInfo {
                id: "ollama",
                display_name: "Ollama",
                binary_path: None,
                version,
                hourly_limit: cfg.hourly_limit_tokens,
                daily_limit: cfg.daily_limit_tokens,
                weekly_limit: cfg.weekly_limit_tokens,
                monthly_limit: cfg.monthly_limit_tokens,
                status: AppStatus::NotInstalled,
                status_message: "not installed".to_string(),
                plan: None,
                subscription_cost_eur: cfg.subscription_cost_eur,
                last_updated: Utc::now(),
            });
        }

        let (model_names, running_names) = fetch_live_state().await.unwrap_or_default();
        let status_message = if model_names.is_empty() {
            "local server reachable; no local models listed".to_string()
        } else {
            let preview = model_names
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if model_names.len() > 3 { ", ..." } else { "" };
            format!(
                "{} models, {} running: {}{}",
                model_names.len(),
                running_names.len(),
                preview,
                suffix
            )
        };

        Ok(AppInfo {
            id: "ollama",
            display_name: "Ollama",
            binary_path: binary,
            version,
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
                source: "http://127.0.0.1:11434/api/tags + /api/ps".to_string(),
                confidence: Confidence::High,
            },
            status_message,
            plan: Some("local".to_string()),
            subscription_cost_eur: cfg.subscription_cost_eur,
            last_updated: Utc::now(),
        })
    }
}

async fn detect_version(binary: &Option<String>) -> Option<String> {
    let bin = binary.as_deref()?;
    let out = tokio::process::Command::new(bin)
        .arg("--version")
        .output()
        .await
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.lines().next().map(|l| l.trim().to_string())
}

async fn fetch_live_state() -> Result<(Vec<String>, Vec<String>)> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;
    let tags: TagsResponse = client
        .get("http://127.0.0.1:11434/api/tags")
        .send()
        .await?
        .json()
        .await?;
    let ps: PsResponse = client
        .get("http://127.0.0.1:11434/api/ps")
        .send()
        .await?
        .json()
        .await?;

    Ok((names(tags.models), names(ps.models)))
}

fn names(models: Vec<OllamaModel>) -> Vec<String> {
    models
        .into_iter()
        .filter_map(|m| m.name.or(m.model))
        .collect()
}
