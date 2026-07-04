use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use tokio::task::JoinSet;

use crate::config::{AppConfig, Config};
use crate::model::AppInfo;

pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod cursor;
pub mod desktop;
pub mod exchange_rate;
pub mod gemini;
pub mod go;
pub mod hermes;
pub mod llama_cpp;
pub mod opencode;
pub mod opencode_other;
pub mod opencode_shared;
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

        // Remote desktop tools (single SSH probe, 60s cached) appended as their own group.
        results.extend(desktop::collect(config).await);

        results.retain(|i| !matches!(i.status, crate::model::AppStatus::NotInstalled));
        results.sort_by_key(|i| order_pos(i.id));
        results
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
        last_updated: Utc::now(),
    }
}
