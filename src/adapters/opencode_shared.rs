use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use dirs::home_dir;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::model::TokenBreakdown;

/// Run `<binary> --version` bounded by a hard timeout.
///
/// A bare `tokio::process::Command::output()` can hang forever when the child
/// exits but a grandchild inherits (and keeps open) the stdout pipe — EOF never
/// arrives, so `output()` blocks indefinitely and the whole collect stalls.
pub async fn detect_version(binary: &Option<String>) -> Option<String> {
    let bin = binary.as_deref()?;
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(bin)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
}

pub fn find_db_path() -> Option<PathBuf> {
    let home = home_dir()?;
    let candidate = home.join(".local/share/opencode/opencode.db");
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

/// Current and historical free IDs without a `-free` suffix. Most free models
/// are recognized by suffix; Big Pickle is an exception in the current catalog.
/// Keep legacy IDs so older sessions retain their original free classification.
const FREE_MODEL_IDS: &[&str] = &["big-pickle", "gpt-4-mini"];

const KNOWN_PROVIDER_IDS: &[&str] = &["opencode", "opencode-go"];

pub enum SessionFilter {
    /// All sessions for the given providerID.
    All,
    /// Only known-free model IDs.
    FreeOnly,
    /// Exclude known-free model IDs (paid/Zen models only).
    PaidOnly,
}

/// Sum sessions whose providerID is NOT in KNOWN_PROVIDER_IDS (opencode, opencode-go).
#[allow(dead_code)] // legacy reader, exercised by tests/opencode_test.rs
pub fn query_other_provider_sessions(
    db_path: &PathBuf,
    today_start_ms: i64,
    month_start_ms: i64,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    query_assistant_messages(
        db_path,
        None,
        &SessionFilter::All,
        today_start_ms,
        month_start_ms,
    )
}

/// One `opencode stats --models` row: (providerID, modelID, tokens).
type ModelUsage = (String, String, TokenBreakdown);

/// (fetched_at, today rows, month rows); shared by the four opencode adapters.
type StatsSnapshot = (Instant, Vec<ModelUsage>, Vec<ModelUsage>);
static STATS_CACHE: Mutex<Option<StatsSnapshot>> = Mutex::new(None);

/// opencode 2.x stores messages in session_v2 tables (the legacy `message`
/// table stopped updating), so usage comes from opencode's own aggregator.
fn opencode_exe() -> Option<PathBuf> {
    let shim = which::which("opencode").ok()?;
    let npm_exe = shim
        .parent()?
        .join("node_modules/@opencode/cli/bin/opencode.exe");
    Some(if npm_exe.exists() { npm_exe } else { shim })
}

/// `--days 0` starts at local midnight today; `--days N` (N = day of month)
/// starts at the 1st, 00:00 local (verified against the JSON `range.from`).
fn stats_models(days: u32) -> Result<Vec<ModelUsage>> {
    let exe = opencode_exe().context("opencode not on PATH")?;
    let out = std::process::Command::new(exe)
        .args(["stats", "--models", "--json", "--limit", "1000", "--days"])
        .arg(days.to_string())
        .output()
        .context("running opencode stats")?;
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("parsing opencode stats JSON")?;
    let rows = json
        .get("models")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(rows
        .iter()
        .map(|row| {
            let field = |k: &str| {
                row.pointer(&format!("/model/{k}"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let n = |p: &str| row.pointer(p).and_then(|v| v.as_u64()).unwrap_or(0);
            (
                field("providerID"),
                field("id"),
                TokenBreakdown {
                    input: n("/tokens/input") + n("/tokens/reasoning"),
                    output: n("/tokens/output"),
                    cache_creation: n("/tokens/cache/write"),
                    cache_read: n("/tokens/cache/read"),
                    cost_usd: row.get("cost").and_then(|c| c.as_f64()).unwrap_or(0.0),
                    // OpenCode calculates these from model pricing; they are not invoices.
                    cost_exact: false,
                },
            )
        })
        .collect())
}

fn cached_stats() -> Result<(Vec<ModelUsage>, Vec<ModelUsage>)> {
    let mut cache = STATS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, today, month)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return Ok((today.clone(), month.clone()));
        }
    }
    let today = stats_models(0)?;
    let month = stats_models(Local::now().day())?;
    *cache = Some((Instant::now(), today.clone(), month.clone()));
    Ok((today, month))
}

/// Live (today, month) usage for one providerID via `opencode stats`.
/// Same signature as the legacy reader so adapters swap one name.
pub fn stats_sessions_by_provider(
    _db_path: &PathBuf,
    provider_id: &str,
    _today_start_ms: i64,
    _month_start_ms: i64,
    filter: SessionFilter,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    query_stats(Some(provider_id), &filter)
}

/// Live usage for providers outside KNOWN_PROVIDER_IDS via `opencode stats`.
pub fn stats_other_provider_sessions(
    _db_path: &PathBuf,
    _today_start_ms: i64,
    _month_start_ms: i64,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    query_stats(None, &SessionFilter::All)
}

fn query_stats(
    provider_id: Option<&str>,
    filter: &SessionFilter,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let (today_rows, month_rows) = cached_stats()?;
    let sum = |rows: &[ModelUsage]| {
        let mut total = TokenBreakdown::default();
        for (provider, model, tokens) in rows {
            let provider_matches = match provider_id {
                Some(expected) => provider == expected,
                None => !provider_is_known(provider),
            };
            let model_matches = match filter {
                SessionFilter::All => true,
                SessionFilter::FreeOnly => model_is_free(model),
                SessionFilter::PaidOnly => !model_is_free(model),
            };
            if provider_matches && model_matches {
                // Copilot usage draws on the subscription's credits; the list-price
                // estimate opencode attaches is not money spent.
                if provider == "github-copilot" {
                    total.add(&TokenBreakdown {
                        cost_usd: 0.0,
                        ..tokens.clone()
                    });
                } else {
                    total.add(tokens);
                }
            }
        }
        total
    };
    Ok((sum(&today_rows), sum(&month_rows)))
}

/// Legacy reader for the pre-2.x `message` table (kept for its fixture tests;
/// opencode 2.x no longer writes this table).
#[allow(dead_code)] // legacy reader, exercised by tests/opencode_test.rs
fn query_assistant_messages(
    db_path: &PathBuf,
    provider_id: Option<&str>,
    filter: &SessionFilter,
    today_start_ms: i64,
    month_start_ms: i64,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;
    conn.pragma_update(None, "query_only", "true")
        .context("setting query_only pragma")?;

    // Sessions can outlive a month and switch models. Attribute each assistant
    // response by its own timestamp/provider instead of the session's final model.
    let mut stmt = conn
        .prepare(
            "SELECT time_created, data FROM message \
             WHERE time_created >= ? AND json_extract(data, '$.role') = 'assistant'",
        )
        .context("preparing statement")?;
    let rows = stmt
        .query_map([month_start_ms], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .context("executing query")?;

    let mut today = TokenBreakdown::default();
    let mut month = TokenBreakdown::default();
    for row in rows {
        let (time_created, data) = row.context("reading row")?;
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let actual_provider = data
            .get("providerID")
            .and_then(|p| p.as_str())
            .unwrap_or("");
        let provider_matches = match provider_id {
            Some(expected) => actual_provider == expected,
            None => !provider_is_known(actual_provider),
        };
        if !provider_matches {
            continue;
        }
        let model_id = data.get("modelID").and_then(|m| m.as_str()).unwrap_or("");
        let model_matches = match filter {
            SessionFilter::All => true,
            SessionFilter::FreeOnly => model_is_free(model_id),
            SessionFilter::PaidOnly => !model_is_free(model_id),
        };
        if !model_matches {
            continue;
        }
        let Some(tokens) = data.get("tokens") else {
            continue;
        };
        let number = |key: &str| tokens.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        let cache_number = |key: &str| {
            tokens
                .get("cache")
                .and_then(|c| c.get(key))
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
        };
        let breakdown = TokenBreakdown {
            input: number("input") + number("reasoning"),
            output: number("output"),
            cache_creation: cache_number("write"),
            cache_read: cache_number("read"),
            cost_usd: data.get("cost").and_then(|c| c.as_f64()).unwrap_or(0.0),
            // OpenCode calculates these from model pricing; they are not invoices.
            cost_exact: false,
        };
        if time_created >= today_start_ms {
            today.add(&breakdown);
        }
        month.add(&breakdown);
    }

    Ok((today, month))
}

#[allow(dead_code)] // legacy reader, exercised by tests/opencode_test.rs
pub fn query_sessions_by_provider(
    db_path: &PathBuf,
    provider_id: &str,
    today_start_ms: i64,
    month_start_ms: i64,
    filter: SessionFilter,
) -> Result<(TokenBreakdown, TokenBreakdown)> {
    query_assistant_messages(
        db_path,
        Some(provider_id),
        &filter,
        today_start_ms,
        month_start_ms,
    )
}

/// Go weekly limit: Monday 00:00 UTC (opencode.ai/docs/console/go).
pub fn next_monday_utc() -> DateTime<Utc> {
    let now = Utc::now();
    let days = 7 - now.weekday().num_days_from_monday() as i64;
    (now.date_naive() + chrono::Duration::days(days))
        .and_hms_opt(0, 0, 0)
        .map(|dt| dt.and_utc())
        .unwrap_or(now)
}

/// Next local midnight on `day` of the month (clamped to month length).
pub fn next_billing_date(day: u32) -> Option<DateTime<Utc>> {
    let now = Local::now();
    let (mut year, mut month) = (now.year(), now.month());
    for _ in 0..2 {
        let last = (28..=31)
            .rev()
            .find(|d| chrono::NaiveDate::from_ymd_opt(year, month, *d).is_some())?;
        let candidate = Local
            .with_ymd_and_hms(year, month, day.clamp(1, last), 0, 0, 0)
            .single()?;
        if candidate > now {
            return Some(candidate.with_timezone(&Utc));
        }
        (year, month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
    }
    None
}

pub fn today_month_start_ms() -> (i64, i64) {
    let local_now = Local::now();
    let today_start_ms = Local
        .with_ymd_and_hms(
            local_now.year(),
            local_now.month(),
            local_now.day(),
            0,
            0,
            0,
        )
        .single()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let month_start_ms = Local
        .with_ymd_and_hms(local_now.year(), local_now.month(), 1, 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    (today_start_ms, month_start_ms)
}

// ── Quota-hit detection ─────────────────────────────────────────────────────
// When opencode hits a server-side limit, the TUI shows the provider's error
// ("You exceeded your current quota ... Please retry in 24.3s") and the run
// fails — but the local token sums keep looking healthy. The dashboard scrapes
// recent hits from opencode.log so the row can show EXHAUSTED + reset time.

/// A server-side quota wall hit by one session.
#[derive(Debug, Clone)]
pub struct QuotaHit {
    pub session_id: String,
    pub hit_at: DateTime<Utc>,
    pub reset_at: DateTime<Utc>,
    pub provider_id: String,
    pub model_id: String,
}

static QUOTA_HITS_CACHE: Mutex<Option<(Instant, Vec<QuotaHit>)>> = Mutex::new(None);
const QUOTA_HITS_TTL: Duration = Duration::from_secs(60);
const LOG_TAIL_BYTES: u64 = 1024 * 1024;

fn opencode_log_path() -> Option<PathBuf> {
    let p = home_dir()?.join(".local/share/opencode/log/opencode.log");
    p.exists().then_some(p)
}

/// Recent quota hits across all providers (60s cached, shared by all opencode
/// family adapters). Returns empty when the log is missing/unparseable.
pub fn recent_quota_hits(db_path: &Path) -> Vec<QuotaHit> {
    {
        let guard = QUOTA_HITS_CACHE.lock().unwrap();
        if let Some((at, hits)) = guard.as_ref() {
            if at.elapsed() < QUOTA_HITS_TTL {
                return hits.clone();
            }
        }
    }
    let hits = find_quota_hits(db_path).unwrap_or_default();
    *QUOTA_HITS_CACHE.lock().unwrap() = Some((Instant::now(), hits.clone()));
    hits
}

/// Latest still-active hit matching `pred` (i.e. its retry window hasn't
/// passed), or None.
pub fn active_hit(hits: &[QuotaHit], pred: impl Fn(&QuotaHit) -> bool) -> Option<&QuotaHit> {
    let now = Utc::now();
    hits.iter()
        .filter(|h| pred(h) && h.reset_at > now)
        .max_by_key(|h| h.reset_at)
}

/// Latest hit matching `pred` regardless of expiry (for "last hit … ago" notes).
pub fn latest_hit(hits: &[QuotaHit], pred: impl Fn(&QuotaHit) -> bool) -> Option<&QuotaHit> {
    hits.iter().filter(|h| pred(h)).max_by_key(|h| h.hit_at)
}

pub fn model_is_free(model_id: &str) -> bool {
    FREE_MODEL_IDS.contains(&model_id) || model_id.ends_with("-free")
}

pub fn provider_is_known(provider_id: &str) -> bool {
    KNOWN_PROVIDER_IDS.contains(&provider_id)
}

fn find_quota_hits(db_path: &Path) -> Result<Vec<QuotaHit>> {
    let Some(log_path) = opencode_log_path() else {
        return Ok(vec![]);
    };
    let text = tail_file(&log_path, LOG_TAIL_BYTES)?;
    let text = String::from_utf8_lossy(&text);

    let ts_re = Regex::new(r"timestamp=(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)")
        .context("compiling ts regex")?;
    let session_re =
        Regex::new(r"session\.id=(ses_[A-Za-z0-9]+)").context("compiling session regex")?;
    let retry_re = Regex::new(r"retry in (\d+(?:\.\d+)?)s").context("compiling retry regex")?;

    // (session_id, hit_at, retry_secs) — dedupe to the latest hit per session.
    let mut by_session: std::collections::HashMap<String, (DateTime<Utc>, f64)> =
        std::collections::HashMap::new();
    let mut lines = text.lines();
    // First line may be a partial read — skip it.
    lines.next();
    for line in lines {
        let lower = line.to_lowercase();
        if !(lower.contains("exceeded your current quota") || lower.contains("resource_exhausted"))
        {
            continue;
        }
        let (Some(ts_cap), Some(sess_cap)) = (ts_re.captures(line), session_re.captures(line))
        else {
            continue;
        };
        let hit_at = DateTime::parse_from_rfc3339(&ts_cap[1])
            .map(|dt| dt.with_timezone(&Utc))
            .context("parsing log timestamp")?;
        let retry_secs: f64 = retry_re
            .captures(&lower)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(60.0);
        let session_id = sess_cap[1].to_string();
        by_session
            .entry(session_id)
            .and_modify(|e| {
                if hit_at > e.0 {
                    *e = (hit_at, retry_secs);
                }
            })
            .or_insert((hit_at, retry_secs));
    }

    if by_session.is_empty() {
        return Ok(vec![]);
    }

    // Resolve session → provider/model via the db.
    let ids: Vec<&String> = by_session.keys().collect();
    let placeholders: Vec<String> = ids.iter().map(|_| "?".to_string()).collect();
    let sql = format!(
        "SELECT id, model FROM session WHERE id IN ({})",
        placeholders.join(",")
    );
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", db_path.display()))?;
    conn.pragma_update(None, "query_only", "true").ok();
    let mut stmt = conn.prepare(&sql).context("preparing statement")?;
    let params: Vec<&dyn rusqlite::types::ToSql> = ids
        .iter()
        .map(|s| s as &dyn rusqlite::types::ToSql)
        .collect();
    let mut providers: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for row in stmt.query_map(params.as_slice(), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (id, model_json) = row?;
        let (provider_id, model_id) = model_json
            .as_deref()
            .and_then(|m| serde_json::from_str::<serde_json::Value>(m).ok())
            .map(|v| {
                (
                    v.pointer("/providerID")
                        .and_then(|p| p.as_str())
                        .unwrap_or("")
                        .to_string(),
                    v.pointer("/id")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .unwrap_or_default();
        providers.insert(id, (provider_id, model_id));
    }

    let mut hits = Vec::new();
    for (session_id, (hit_at, retry_secs)) in by_session {
        let (provider_id, model_id) = providers.remove(&session_id).unwrap_or_default();
        hits.push(QuotaHit {
            session_id,
            hit_at,
            reset_at: hit_at
                + chrono::Duration::from_std(Duration::from_secs_f64(retry_secs))
                    .unwrap_or_else(|_| chrono::Duration::seconds(60)),
            provider_id,
            model_id,
        });
    }
    hits.sort_by_key(|h| h.hit_at);
    Ok(hits)
}

/// Read at most the last `max_bytes` of a file.
fn tail_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    if len > max_bytes {
        f.seek(SeekFrom::Start(len - max_bytes))?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(buf)
}
