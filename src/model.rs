use chrono::{DateTime, Utc};

/// Default daily token budget (100M tokens/day) used when no explicit daily_limit
/// is configured. This provides a progress bar for tools without API quota windows.
pub const DAILY_DEFAULT: u64 = 100_000_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TokenBreakdown {
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    pub cost_usd: f64,
    /// false = cost computed from token counts × pricing (approximate); true = exact billed amount from source
    #[allow(clippy::struct_field_names)]
    pub cost_exact: bool,
}

impl TokenBreakdown {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_creation + self.cache_read
    }

    pub fn add(&mut self, other: &TokenBreakdown) {
        self.input += other.input;
        self.output += other.output;
        self.cache_creation += other.cache_creation;
        self.cache_read += other.cache_read;
        self.cost_usd += other.cost_usd;
        // exact only if both sides are exact
        self.cost_exact = self.cost_exact && other.cost_exact;
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

impl Default for TokenBreakdown {
    fn default() -> Self {
        TokenBreakdown {
            input: 0,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost_usd: 0.0,
            cost_exact: true, // identity for AND — preserved until an approximate source is added
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum Confidence {
    High,
    Medium,
    Low,
    Unknown,
}

/// API-provided utilization for a rate-limit window (e.g. 5-hour or 7-day).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UtilizationWindow {
    /// 0.0 to 100.0
    pub utilization: f64,
    pub resets_at: DateTime<Utc>,
    /// Short label shown in UI, e.g. "5h", "7d", "day"
    #[serde(default = "default_window_label")]
    pub label: String,
}

fn default_window_label() -> String {
    "5h".to_string()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(dead_code, clippy::large_enum_variant)]
pub enum AppStatus {
    Active {
        today: Option<TokenBreakdown>,
        month: Option<TokenBreakdown>,
        /// Primary session utilization (e.g. 5-hour)
        session_util: Option<UtilizationWindow>,
        /// Primary weekly utilization (e.g. 7-day)
        week_util: Option<UtilizationWindow>,
        /// All available utilization windows from the API
        all_utils: Vec<UtilizationWindow>,
        source: String,
        confidence: Confidence,
    },
    /// Quota confirmed exhausted; reset time computed from error file mtime + parsed duration
    QuotaExhausted {
        reset_at: Option<DateTime<Utc>>,
        source: String,
    },
    InstalledNoSource,
    NotInstalled,
    Unsupported,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AppInfo {
    pub id: &'static str,
    pub display_name: &'static str,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub hourly_limit: Option<u64>,
    pub daily_limit: Option<u64>,
    pub weekly_limit: Option<u64>,
    pub monthly_limit: Option<u64>,
    pub status: AppStatus,
    pub status_message: String,
    pub last_updated: DateTime<Utc>,
    pub plan: Option<String>,
    /// Monthly subscription cost in EUR (set for subscription-based services).
    /// When present and > 0, shown instead of "sub" in the cost column.
    pub subscription_cost_eur: Option<f64>,
}

impl AppInfo {
    pub fn pct_weekly(&self) -> Option<f64> {
        if let AppStatus::Active {
            week_util: Some(u), ..
        } = &self.status
        {
            return Some((u.utilization / 100.0).min(1.0));
        }
        if let AppStatus::Active { month: Some(m), .. } = &self.status {
            if let Some(limit) = self.monthly_limit {
                if limit > 0 {
                    return Some((m.total() as f64 / limit as f64).min(1.0));
                }
            }
        }
        None
    }

    /// Daily usage ratio: today's tokens / daily_limit (or DAILY_DEFAULT if unset).
    pub fn pct_daily(&self) -> Option<f64> {
        if let AppStatus::Active { today: Some(t), .. } = &self.status {
            let n = t.total();
            if n == 0 {
                return None;
            }
            let limit = self.daily_limit.unwrap_or(DAILY_DEFAULT);
            if limit == 0 {
                return None;
            }
            Some((n as f64 / limit as f64).min(1.0))
        } else {
            None
        }
    }

    /// Today's token count for display labels.
    pub fn today_total(&self) -> Option<u64> {
        if let AppStatus::Active { today: Some(t), .. } = &self.status {
            let n = t.total();
            if n > 0 {
                Some(n)
            } else {
                None
            }
        } else {
            None
        }
    }
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.0}K", n as f64 / 1_000.0)
    } else {
        format!("{}", n)
    }
}

pub fn progress_bar(ratio: f64, width: usize) -> String {
    let filled = (ratio.clamp(0.0, 1.0) * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}
