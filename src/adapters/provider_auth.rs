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
use dirs::{data_dir, home_dir};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Query a credential field from OpenCode's SQLite database.
fn opencode_db_credential(provider: &str, field: &str) -> Option<String> {
    let home = home_dir()?;
    let path = [
        home.join(".local/share/opencode/opencode.db"),
        data_dir()?.join("opencode").join("opencode.db"),
    ]
    .into_iter()
    .find(|path| path.exists())?;
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.pragma_update(None, "query_only", "true").ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT value FROM credential WHERE integration_id = ?1 AND (active IS NULL OR active = 1) ORDER BY time_updated DESC LIMIT 1",
        )
        .ok()?;
    let mut rows = stmt.query([provider]).ok()?;
    let row = rows.next().ok()??;
    let val_str: String = row.get(0).ok()?;
    let json: Value = serde_json::from_str(&val_str).ok()?;
    json.get(field)?
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// Candidate paths where OpenCode or secrets vault stores auth.json.
fn auth_json_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(p) = home_dir().map(|h| h.join(".local/share/opencode/auth.json")) {
        if p.exists() {
            paths.push(p);
        }
    }
    if let Some(p) = data_dir().map(|d| d.join("opencode").join("auth.json")) {
        if p.exists() {
            paths.push(p);
        }
    }
    if let Some(p) = home_dir().map(|h| {
        h.join(".secrets-vault")
            .join("app-secrets")
            .join("opencode")
            .join("auth.json")
    }) {
        if p.exists() {
            paths.push(p);
        }
    }
    paths
}

/// Read `field` from the OpenCode credential entry for `provider`.
pub fn opencode_credential(provider: &str, field: &str) -> Option<String> {
    // 1. Try SQLite credential table first (most recent active credentials)
    if let Some(val) = opencode_db_credential(provider, field) {
        return Some(val);
    }

    // 2. Fall back to JSON files (data_dir or secrets vault)
    for path in auth_json_paths() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(val) = json
            .get(provider)
            .and_then(|p| p.get(field))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty())
        {
            return Some(val);
        }
    }
    None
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
