//! Credential lookup for providers that have no CLI of their own.
//!
//! These adapters talk to a vendor API directly, so they need a key. Three
//! sources are tried, in order of how authoritative they are:
//!
//! 1. an explicit `api_key_file` in the app config (a `KEY=value` env file),
//! 2. the process environment,
//! 3. OpenCode's credential store, which already holds keys for several of
//!    the same providers.
//!
//! Keys are only ever returned to the caller that asked for them; nothing here
//! logs a key or writes one back to disk.

use anyhow::{Context, Result};
use dirs::data_dir;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Where OpenCode keeps its provider credentials.
fn auth_json_path() -> Option<PathBuf> {
    let p = data_dir()?.join("opencode").join("auth.json");
    p.exists().then_some(p)
}

/// Read `field` from the OpenCode credential entry for `provider`.
pub fn opencode_credential(provider: &str, field: &str) -> Option<String> {
    let path = auth_json_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    json.get(provider)?
        .get(field)?
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// Read `var` out of a `KEY=value` env file, tolerating quotes and `export`.
pub fn key_from_env_file(path: &Path, var: &str) -> Result<Option<String>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading key file {}", path.display()))?;
    for line in text.lines() {
        let line = line.trim().trim_start_matches("export ").trim();
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() != var {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'').trim();
        if !value.is_empty() {
            return Ok(Some(value.to_string()));
        }
    }
    Ok(None)
}

/// Resolve a provider key from the configured file, then the environment, then
/// OpenCode's store. Returns `None` when the provider is simply not set up.
pub fn resolve_key(
    key_file: Option<&str>,
    env_var: &str,
    opencode_provider: &str,
) -> Option<String> {
    if let Some(file) = key_file {
        let path = crate::config::expand_tilde(file);
        match key_from_env_file(&path, env_var) {
            Ok(Some(key)) => return Some(key),
            Ok(None) => tracing::warn!("{} not found in {}", env_var, path.display()),
            Err(e) => tracing::warn!("reading {}: {:#}", path.display(), e),
        }
    }
    if let Ok(key) = std::env::var(env_var) {
        if !key.is_empty() {
            return Some(key);
        }
    }
    opencode_credential(opencode_provider, "key")
}
