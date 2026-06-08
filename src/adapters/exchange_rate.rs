use anyhow::Result;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CACHE_TTL_SECS: u64 = 6 * 3600;
const FALLBACK_RATE: f64 = 0.92; // fallback if API unreachable

#[derive(serde::Serialize, serde::Deserialize)]
struct CacheEntry {
    fetched_at_secs: u64,
    eur_per_usd: f64,
}

fn cache_path() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|d| d.join("ai-token-dashboard").join("eur_rate.json"))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_cache() -> Option<f64> {
    let content = std::fs::read_to_string(cache_path()?).ok()?;
    let entry: CacheEntry = serde_json::from_str(&content).ok()?;
    if now_secs().saturating_sub(entry.fetched_at_secs) < CACHE_TTL_SECS {
        Some(entry.eur_per_usd)
    } else {
        None
    }
}

fn write_cache(rate: f64) {
    let Some(path) = cache_path() else { return };
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let entry = CacheEntry {
        fetched_at_secs: now_secs(),
        eur_per_usd: rate,
    };
    if let Ok(json) = serde_json::to_string(&entry) {
        let _ = std::fs::write(&path, json);
    }
}

async fn fetch_live() -> Result<f64> {
    #[derive(serde::Deserialize)]
    struct Resp {
        rates: std::collections::HashMap<String, f64>,
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let resp: Resp = client
        .get("https://api.frankfurter.app/latest?from=USD&to=EUR")
        .send()
        .await?
        .json()
        .await?;
    resp.rates
        .get("EUR")
        .copied()
        .ok_or_else(|| anyhow::anyhow!("EUR not in response"))
}

/// Returns EUR/USD exchange rate. Uses 6h file cache, falls back to hardcoded rate on error.
pub async fn eur_per_usd() -> f64 {
    if let Some(rate) = read_cache() {
        return rate;
    }
    match fetch_live().await {
        Ok(rate) => {
            write_cache(rate);
            rate
        }
        Err(e) => {
            tracing::debug!("exchange rate fetch failed: {}", e);
            FALLBACK_RATE
        }
    }
}
