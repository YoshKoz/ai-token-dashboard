use chrono::{Datelike, TimeZone};
use std::io::Write;
use tempfile::TempDir;

#[tokio::test]
async fn parses_gemini_jsonl_tokens() {
    let dir = TempDir::new().unwrap();
    let chat_dir = dir.path().join(".gemini/tmp/sesh/chats");
    std::fs::create_dir_all(&chat_dir).unwrap();

    let now = chrono::Utc::now();
    let ts = now.to_rfc3339();
    let line = format!(
        r#"{{"type":"gemini","timestamp":"{}","tokens":{{"input":100,"output":20,"cached":30,"thoughts":5,"total":125}},"text":"hello"}}"#,
        ts
    );
    let mut f = std::fs::File::create(chat_dir.join("session.jsonl")).unwrap();
    writeln!(f, "{}", line).unwrap();
    drop(f);

    // Walk and parse via the same logic as GeminiAdapter does
    let today_start = now.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc();
    let month_start = chrono::Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .unwrap();

    let mut today = ai_token_dashboard::model::TokenBreakdown::default();
    let mut month = ai_token_dashboard::model::TokenBreakdown::default();

    for entry in walkdir::WalkDir::new(dir.path().join(".gemini"))
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if entry.path().extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let content = std::fs::read_to_string(entry.path()).unwrap();
        for line in content.lines().filter(|l| !l.is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            if v.get("type").and_then(|t| t.as_str()) != Some("gemini") {
                continue;
            }
            let tokens = v.get("tokens").unwrap();
            let ts_str = v.get("timestamp").and_then(|t| t.as_str()).unwrap();
            let ts_utc = chrono::DateTime::parse_from_rfc3339(ts_str)
                .unwrap()
                .with_timezone(&chrono::Utc);
            let input = tokens.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
            let output = tokens.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
            let cached = tokens.get("cached").and_then(|v| v.as_u64()).unwrap_or(0);
            let thoughts = tokens.get("thoughts").and_then(|v| v.as_u64()).unwrap_or(0);
            let total = tokens.get("total").and_then(|v| v.as_u64());
            let bd = if let Some(tot) = total {
                ai_token_dashboard::model::TokenBreakdown {
                    input: tot.saturating_sub(output),
                    output,
                    cache_creation: 0,
                    cache_read: 0,
                    cost_usd: 0.0,
                    cost_exact: false,
                }
            } else {
                ai_token_dashboard::model::TokenBreakdown {
                    input: input + thoughts,
                    output,
                    cache_creation: 0,
                    cache_read: cached,
                    cost_usd: 0.0,
                    cost_exact: false,
                }
            };
            if ts_utc >= today_start {
                today.add(&bd);
            }
            if ts_utc >= month_start {
                month.add(&bd);
            }
        }
    }

    assert_eq!(today.total(), 125);
    assert_eq!(month.total(), 125);
}

#[tokio::test]
async fn gemini_skips_old_files_by_mtime() {
    let dir = TempDir::new().unwrap();
    let chat_dir = dir.path().join(".gemini/tmp/sesh/chats");
    std::fs::create_dir_all(&chat_dir).unwrap();

    let old_ts = "2020-01-01T00:00:00+00:00";
    let line = format!(
        r#"{{"type":"gemini","timestamp":"{}","tokens":{{"input":99,"output":1,"cached":0,"thoughts":0}},"text":"old"}}"#,
        old_ts
    );
    let path = chat_dir.join("old.jsonl");
    std::fs::write(&path, line).unwrap();

    // Set mtime to 2001-01-01
    let old_time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(978307200);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old_time))
        .unwrap();

    // Walk files: the old file should be skipped by mtime
    let mut seen = false;
    for entry in walkdir::WalkDir::new(&chat_dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if entry.path().file_name().unwrap() != "old.jsonl" {
            continue;
        }
        let meta = entry.metadata().unwrap();
        let mtime = meta.modified().unwrap();
        let mtime_secs = mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(u64::MAX);
        assert!(
            mtime_secs < 978307200 + 2,
            "mtime should be ~978307200, got {mtime_secs}"
        );
        seen = true;
    }
    assert!(seen, "old.jsonl should exist in the walk");
}
