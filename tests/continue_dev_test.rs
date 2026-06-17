use std::io::Write;
use tempfile::TempDir;

fn make_continue_session_json(
    prompt_tokens: u64,
    completion_tokens: u64,
    cached_tokens: u64,
    cache_write_tokens: u64,
    total_cost: f64,
) -> String {
    format!(
        r#"{{"usage":{{"total_cost":{},"prompt_tokens":{},"completion_tokens":{},"prompt_tokens_details":{{"cached_tokens":{},"cache_write_tokens":{}}}}}}}"#,
        total_cost, prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens
    )
}

fn make_tokens_generated_jsonl(ts: &str, prompt: u64, generated: u64) -> String {
    format!(
        r#"{{"timestamp":"{}","prompt_tokens":{},"generated_tokens":{}}}"#,
        ts, prompt, generated
    )
}

#[test]
fn parses_continue_session_files() {
    let dir = TempDir::new().unwrap();
    let sessions_dir = dir.path().join(".continue/sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();

    let json = make_continue_session_json(100, 20, 10, 5, 0.002);
    std::fs::write(sessions_dir.join("session1.json"), &json).unwrap();

    let mut today = ai_token_dashboard::model::TokenBreakdown::default();
    let mut month = ai_token_dashboard::model::TokenBreakdown::default();
    let mut count = 0usize;

    for entry in std::fs::read_dir(&sessions_dir).unwrap().flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let content = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&content).unwrap();
        let usage = v.get("usage").unwrap();
        let bd = ai_token_dashboard::model::TokenBreakdown {
            input: usage
                .get("prompt_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            output: usage
                .get("completion_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            cache_creation: usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cache_write_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            cache_read: usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            cost_usd: usage
                .get("total_cost")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            cost_exact: true,
        };
        count += 1;
        today.add(&bd);
        month.add(&bd);
    }

    assert_eq!(count, 1);
    assert_eq!(today.total(), 100 + 20 + 10 + 5);
    assert!((today.cost_usd - 0.002).abs() < 0.0001);
    assert!(today.cost_exact);
}

#[test]
fn parses_tokens_generated_jsonl() {
    let dir = TempDir::new().unwrap();
    let dev_data_dir = dir.path().join(".continue/dev_data/0.2.0");
    std::fs::create_dir_all(&dev_data_dir).unwrap();

    let now = chrono::Utc::now();
    let ts = now.to_rfc3339();
    let line = make_tokens_generated_jsonl(&ts, 200, 30);
    let mut f = std::fs::File::create(dev_data_dir.join("tokensGenerated.jsonl")).unwrap();
    writeln!(f, "{}", line).unwrap();
    drop(f);

    let today_start_ms = now.timestamp_millis();
    let content = std::fs::read_to_string(dev_data_dir.join("tokensGenerated.jsonl")).unwrap();
    let mut total_prompt = 0u64;
    for line in content.lines().filter(|l| !l.is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let ts_str = v.get("timestamp").and_then(|t| t.as_str()).unwrap();
        let ts_utc = chrono::DateTime::parse_from_rfc3339(ts_str)
            .unwrap()
            .with_timezone(&chrono::Utc);
        if ts_utc.timestamp_millis() < today_start_ms {
            continue;
        }
        total_prompt += v.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    }
    assert_eq!(total_prompt, 200);
}
