use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::model::{AppInfo, AppStatus};

#[derive(Serialize, Deserialize)]
struct CachedEntry {
    binary_path: Option<String>,
    version: Option<String>,
    status: AppStatus,
    status_message: String,
    last_updated: DateTime<Utc>,
    plan: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    saved_at: DateTime<Utc>,
    eur_per_usd: f64,
    apps: HashMap<String, CachedEntry>,
}

fn cache_path() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|d| d.join("ai-token-dashboard").join("state.json"))
}

pub fn save(infos: &[AppInfo], eur_per_usd: f64) {
    let Some(path) = cache_path() else { return };
    let mut apps = HashMap::new();
    for info in infos {
        apps.insert(
            info.id.to_string(),
            CachedEntry {
                binary_path: info.binary_path.clone(),
                version: info.version.clone(),
                status: info.status.clone(),
                status_message: info.status_message.clone(),
                last_updated: info.last_updated,
                plan: info.plan.clone(),
            },
        );
    }
    let file = StateFile {
        saved_at: Utc::now(),
        eur_per_usd,
        apps,
    };
    if let Ok(json) = serde_json::to_string(&file) {
        let _ = std::fs::write(&path, json);
    }
}

/// Applies persisted state onto freshly constructed AppInfo list.
/// Returns the eur_per_usd from cache (0.0 if unavailable).
pub fn restore(infos: &mut Vec<AppInfo>) -> f64 {
    let Some(path) = cache_path() else { return 0.0 };
    let Ok(content) = std::fs::read_to_string(&path) else {
        return 0.0;
    };
    let Ok(file) = serde_json::from_str::<StateFile>(&content) else {
        return 0.0;
    };

    for info in infos.iter_mut() {
        if let Some(entry) = file.apps.get(info.id) {
            info.binary_path = entry.binary_path.clone();
            info.version = entry.version.clone();
            info.status = entry.status.clone();
            info.status_message = entry.status_message.clone();
            info.last_updated = entry.last_updated;
            info.plan = entry.plan.clone();
        }
    }

    file.eur_per_usd
}
