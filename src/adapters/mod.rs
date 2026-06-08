use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use tokio::task::JoinSet;

use crate::config::{AppConfig, Config};
use crate::model::AppInfo;

pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod continue_dev;
pub mod cursor;
pub mod exchange_rate;
pub mod gemini;
pub mod ollama;
pub mod opencode;
pub mod qwen_code;

#[async_trait]
pub trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;
    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo>;
}

pub struct Registry {
    adapters: Vec<Arc<dyn Adapter>>,
}

impl Registry {
    pub fn new() -> Self {
        Registry {
            adapters: vec![
                Arc::new(claude_code::ClaudeCodeAdapter),
                Arc::new(opencode::OpenCodeAdapter),
                Arc::new(gemini::GeminiAdapter),
                Arc::new(codex::CodexAdapter),
                Arc::new(continue_dev::ContinueDevAdapter),
                Arc::new(qwen_code::QwenCodeAdapter),
                Arc::new(ollama::OllamaAdapter),
                Arc::new(cursor::CursorAdapter),
                Arc::new(antigravity::AntigravityAdapter),
            ],
        }
    }

    pub async fn collect_all(&self, config: &Config) -> Vec<AppInfo> {
        let mut set = JoinSet::new();

        for adapter in &self.adapters {
            let adapter = Arc::clone(adapter);
            let cfg = config.app(adapter.id());
            if !cfg.enabled {
                continue;
            }
            set.spawn(async move {
                let id = adapter.id();
                match adapter.collect(&cfg).await {
                    Ok(info) => info,
                    Err(e) => {
                        tracing::warn!("adapter {} failed: {:#}", id, e);
                        fallback_info(id, &format!("error: {:#}", e))
                    }
                }
            });
        }

        let mut results: Vec<AppInfo> = vec![];
        while let Some(res) = set.join_next().await {
            match res {
                Ok(info) => results.push(info),
                Err(e) => tracing::error!("adapter task panicked: {}", e),
            }
        }

        // Sort by display order
        let order = [
            "claude_code",
            "opencode",
            "gemini",
            "codex",
            "continue_dev",
            "qwen_code",
            "ollama",
            "cursor",
            "antigravity",
        ];
        results.retain(|i| !matches!(i.status, crate::model::AppStatus::NotInstalled));
        results.sort_by_key(|i| order.iter().position(|&o| o == i.id).unwrap_or(99));
        results
    }
}

fn fallback_info(id: &'static str, msg: &str) -> AppInfo {
    use crate::model::AppStatus;
    use chrono::Utc;

    let display = match id {
        "claude_code" => "Claude Code",
        "opencode" => "OpenCode",
        "gemini" => "Gemini CLI",
        "codex" => "Codex CLI",
        "antigravity" => "Antigravity",
        "continue_dev" => "Continue.dev",
        "qwen_code" => "Qwen Code",
        "ollama" => "Ollama",
        "cursor" => "Cursor",
        _ => id,
    };

    AppInfo {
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
        last_updated: Utc::now(),
    }
}
