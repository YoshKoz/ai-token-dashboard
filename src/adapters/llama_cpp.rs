use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use std::time::Duration;

use crate::adapters::Adapter;
use crate::config::AppConfig;
use crate::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};

pub struct LlamaCppAdapter;

/// Candidate server ports: default 8080, plus the common alternative 8081.
const PORTS: &[u16] = &[8080, 8081];

struct Live {
    base: String,
    model: Option<String>,
    prompt_tokens: u64,
    predicted_tokens: u64,
}

/// Pull live server state: model name from /props, token counters from /metrics.
/// Probes each candidate port; the first one answering /props wins.
async fn fetch_live() -> Result<Live> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;

    let mut props: Option<serde_json::Value> = None;
    let mut base = String::new();
    for port in PORTS {
        let candidate = format!("http://127.0.0.1:{port}");
        if let Ok(resp) = client.get(format!("{candidate}/props")).send().await {
            if let Ok(p) = resp.json::<serde_json::Value>().await {
                props = Some(p);
                base = candidate;
                break;
            }
        }
    }
    let props = props.context("no llama-server responding on 8080/8081")?;

    // model name lives in a couple of possible places depending on build
    let model = props
        .get("model_path")
        .and_then(|v| v.as_str())
        .or_else(|| {
            props
                .get("default_generation_settings")
                .and_then(|g| g.get("model"))
                .and_then(|v| v.as_str())
        })
        .map(|s| {
            s.rsplit(['/', '\\'])
                .next()
                .unwrap_or(s)
                .trim_end_matches(".gguf")
                .to_string()
        });

    // /metrics is Prometheus text; counters are cumulative since server start
    let (mut prompt_tokens, mut predicted_tokens) = (0u64, 0u64);
    if let Ok(resp) = client.get(format!("{base}/metrics")).send().await {
        if let Ok(text) = resp.text().await {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("llamacpp:prompt_tokens_total ") {
                    prompt_tokens = rest.trim().parse::<f64>().unwrap_or(0.0) as u64;
                } else if let Some(rest) = line.strip_prefix("llamacpp:tokens_predicted_total ") {
                    predicted_tokens = rest.trim().parse::<f64>().unwrap_or(0.0) as u64;
                }
            }
        }
    }

    Ok(Live {
        base,
        model,
        prompt_tokens,
        predicted_tokens,
    })
}

#[async_trait]
impl Adapter for LlamaCppAdapter {
    fn id(&self) -> &'static str {
        "llama_cpp"
    }

    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo> {
        let binary = which::which("llama-server")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());

        let base = AppInfo {
            id: "llama_cpp",
            display_name: "llama.cpp",
            binary_path: binary.clone(),
            version: None,
            hourly_limit: cfg.hourly_limit_tokens,
            daily_limit: cfg.daily_limit_tokens,
            weekly_limit: cfg.weekly_limit_tokens,
            monthly_limit: cfg.monthly_limit_tokens,
            status: AppStatus::NotInstalled,
            status_message: String::new(),
            plan: Some("local".to_string()),
            subscription_cost_eur: cfg.subscription_cost_eur,
            last_updated: Utc::now(),
        };

        if binary.is_none() {
            return Ok(AppInfo {
                status: AppStatus::NotInstalled,
                status_message: "not installed".to_string(),
                ..base
            });
        }

        match fetch_live().await {
            Ok(live) => {
                let today = TokenBreakdown {
                    input: live.prompt_tokens,
                    output: live.predicted_tokens,
                    cache_creation: 0,
                    cache_read: 0,
                    cost_usd: 0.0,
                    cost_exact: true,
                };
                let msg = match &live.model {
                    Some(m) => format!("server up · {}", m),
                    None => "server up".to_string(),
                };
                Ok(AppInfo {
                    status: AppStatus::Active {
                        today: Some(today),
                        month: None,
                        session_util: None,
                        week_util: None,
                        all_utils: vec![],
                        source: format!("{}/props + /metrics", live.base),
                        confidence: Confidence::Medium,
                    },
                    status_message: msg,
                    ..base
                })
            }
            // installed but server not running on :8080 — no local token history exists
            Err(_) => Ok(AppInfo {
                status: AppStatus::InstalledNoSource,
                status_message: "server not running (:8080)".to_string(),
                ..base
            }),
        }
    }
}
