use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

use crate::config::{AppConfig, Config};
use crate::model::AppInfo;

/// Hard ceiling for a single adapter collect. Without this, one hung adapter
/// (dead pipe, wedged SSH, blocked sqlite) stalls every refresh cycle forever.
const ADAPTER_TIMEOUT: Duration = Duration::from_secs(150);

pub mod anthropic_api;
pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod copilot;
pub mod cursor;
pub mod deepseek;
pub mod desktop;
pub mod elevenlabs;
pub mod exchange_rate;
pub mod gemini;
pub mod go;
pub mod hermes;
pub mod llama_cpp;
pub mod opencode;
pub mod opencode_other;
pub mod opencode_shared;
pub mod provider_auth;
pub mod zen;

#[async_trait]
pub trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;
    async fn collect(&self, cfg: &AppConfig) -> Result<AppInfo>;
}

pub struct Registry {
    adapters: Vec<Arc<dyn Adapter>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    pub fn new() -> Self {
        Registry {
            adapters: vec![
                Arc::new(claude_code::ClaudeCodeAdapter),
                Arc::new(opencode::OpenCodeAdapter),
                Arc::new(go::GoAdapter),
                Arc::new(zen::ZenAdapter),
                Arc::new(opencode_other::OpenCodeOtherAdapter),
                Arc::new(gemini::GeminiAdapter),
                Arc::new(codex::CodexAdapter),
                Arc::new(hermes::HermesAdapter),
                Arc::new(llama_cpp::LlamaCppAdapter),
                Arc::new(cursor::CursorAdapter),
                Arc::new(antigravity::AntigravityAdapter),
                Arc::new(copilot::CopilotAdapter),
                Arc::new(deepseek::DeepSeekAdapter),
                Arc::new(elevenlabs::ElevenLabsAdapter),
                Arc::new(anthropic_api::AnthropicApiAdapter),
            ],
        }
    }

    /// Returns placeholder AppInfo entries (InstalledNoSource) for all enabled adapters.
    /// Used to seed the UI with static metadata before cached/live data is applied.
    pub fn empty_infos(&self, config: &Config) -> Vec<AppInfo> {
        let mut results: Vec<AppInfo> = self
            .adapters
            .iter()
            .filter(|a| config.app(a.id()).enabled)
            .map(|a| fallback_info(a.id(), ""))
            .collect();
        if config.app("desktop").enabled {
            results.extend(desktop::placeholders("connecting…"));
        }
        results.sort_by_key(|i| order_pos(i.id));
        results
    }

    /// Collect all adapters. `seed` is the previous cycle's data (kept for rows
    /// whose adapter hasn't reported yet); when `progress` is set, the merged
    /// list is published after every adapter completes so the UI fills
    /// row-by-row instead of waiting for the slowest adapter.
    pub async fn collect_all(
        &self,
        config: &Config,
        seed: Vec<AppInfo>,
        progress: Option<tokio::sync::watch::Sender<Vec<AppInfo>>>,
    ) -> Vec<AppInfo> {
        let mut set = JoinSet::new();

        for adapter in &self.adapters {
            let adapter = Arc::clone(adapter);
            let cfg = config.app(adapter.id());
            if !cfg.enabled {
                continue;
            }
            set.spawn(async move {
                let id = adapter.id();
                match tokio::time::timeout(ADAPTER_TIMEOUT, adapter.collect(&cfg)).await {
                    Ok(Ok(info)) => info,
                    Ok(Err(e)) => {
                        tracing::warn!("adapter {} failed: {:#}", id, e);
                        fallback_info(id, &format!("error: {:#}", e))
                    }
                    Err(_) => {
                        tracing::warn!(
                            "adapter {} timed out after {}s",
                            id,
                            ADAPTER_TIMEOUT.as_secs()
                        );
                        fallback_info(
                            id,
                            &format!("timed out after {}s", ADAPTER_TIMEOUT.as_secs()),
                        )
                    }
                }
            });
        }

        let mut results = seed;
        while let Some(res) = set.join_next().await {
            match res {
                Ok(info) => {
                    merge_info(&mut results, info);
                    publish_progress(&progress, &mut results);
                }
                Err(e) => tracing::error!("adapter task panicked: {}", e),
            }
        }

        // Remote desktop tools (single SSH probe, 60s cached) appended as their own group.
        // Also capped — a wedged SSH chain must not stall the refresh loop.
        let desktop_result = tokio::time::timeout(ADAPTER_TIMEOUT, desktop::collect(config))
            .await
            .unwrap_or_else(|_| {
                tracing::warn!(
                    "desktop collect timed out after {}s",
                    ADAPTER_TIMEOUT.as_secs()
                );
                desktop::placeholders("desktop probe timed out")
            });
        for info in desktop_result {
            merge_info(&mut results, info);
        }

        results.retain(|i| !matches!(i.status, crate::model::AppStatus::NotInstalled));
        results.sort_by_key(|i| order_pos(i.id));
        if let Some(tx) = &progress {
            let _ = tx.send(results.clone());
        }
        results
    }
}

/// Replace the row with the same id, or append it if new.
fn merge_info(results: &mut Vec<AppInfo>, info: AppInfo) {
    if let Some(pos) = results.iter().position(|i| i.id == info.id) {
        results[pos] = info;
    } else {
        results.push(info);
    }
}

/// Publish a sorted snapshot of the in-progress results.
fn publish_progress(
    progress: &Option<tokio::sync::watch::Sender<Vec<AppInfo>>>,
    results: &mut [AppInfo],
) {
    if let Some(tx) = progress {
        results.sort_by_key(|i| order_pos(i.id));
        let _ = tx.send(results.to_vec());
    }
}

/// Display order: local tools first, then the desktop group.
const ORDER: &[&str] = &[
    "claude_code",
    "opencode",
    "go",
    "zen",
    "opencode_other",
    "gemini",
    "codex",
    "hermes",
    "llama_cpp",
    "cursor",
    "antigravity",
    "copilot",
    "deepseek",
    "elevenlabs",
    "anthropic_api",
    "desktop_claude_code",
    "desktop_opencode",
    "desktop_codex",
    "desktop_gemini",
    "desktop_llama_cpp",
];

fn order_pos(id: &str) -> usize {
    ORDER.iter().position(|&o| o == id).unwrap_or(99)
}

/// True for remote desktop entries (rendered under a separate group bar).
pub fn is_desktop(id: &str) -> bool {
    id.starts_with("desktop_")
}

fn fallback_info(id: &'static str, msg: &str) -> AppInfo {
    use crate::model::AppStatus;
    use chrono::Utc;

    let display = match id {
        "claude_code" => "Claude Code",
        "opencode" => "OpenCode (Free)",
        "go" => "OpenCode Go",
        "zen" => "OpenCode Zen",
        "opencode_other" => "OpenCode (Other)",
        "gemini" => "Gemini CLI",
        "codex" => "Codex CLI",
        "antigravity" => "Antigravity",
        "hermes" => "Hermes",
        "llama_cpp" => "llama.cpp",
        "cursor" => "Cursor",
        "copilot" => "GitHub Copilot",
        "deepseek" => "DeepSeek",
        "elevenlabs" => "ElevenLabs",
        "anthropic_api" => "Anthropic API",
        _ => desktop::display_name(id).unwrap_or(id),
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
        subscription_cost_eur: None,
        next_reset: None,
        last_updated: Utc::now(),
    }
}
