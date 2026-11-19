use ai_token_dashboard::adapters::claude_code::ClaudeCodeAdapter;
use ai_token_dashboard::adapters::Adapter;
use ai_token_dashboard::config::AppConfig;
use chrono::Utc;
use std::io::Write;
use tempfile::TempDir;

fn make_line(ts: &str, input: u64, output: u64, cache_cr: u64, cache_rd: u64) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": ts,
        "message": {
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_creation_input_tokens": cache_cr,
                "cache_read_input_tokens": cache_rd
            }
        }
    })
    .to_string()
}

fn make_line_with_id(ts: &str, id: &str, input: u64, output: u64) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": ts,
        "message": {
            "id": id,
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0
            }
        }
    })
    .to_string()
}

fn write_jsonl(dir: &TempDir, name: &str, lines: &[String]) -> std::path::PathBuf {
    let path = dir.path().join(name);
    let mut f = std::fs::File::create(&path).unwrap();
    for line in lines {
        writeln!(f, "{}", line).unwrap();
    }
    path
}

#[tokio::test]
async fn test_today_tokens_summed() {
    let dir = TempDir::new().unwrap();
    let today = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

    write_jsonl(
        &dir,
        "session.jsonl",
        &[
            make_line(&today, 100, 50, 200, 300),
            make_line(&today, 100, 50, 0, 0),
        ],
    );

    let cfg = AppConfig {
        enabled: true,
        custom_log_paths: vec![dir.path().to_string_lossy().to_string()],
        hourly_limit_tokens: None,
        daily_limit_tokens: Some(1_000_000),
        weekly_limit_tokens: None,
        monthly_limit_tokens: None,
        manual_today_tokens: None,
        manual_month_tokens: None,
        subscription_cost_eur: None,
        monthly_budget_usd: None,
        api_key_file: None,
        billing_day: None,
        plan: None,
    };

    let adapter = ClaudeCodeAdapter;
    let info = adapter.collect(&cfg).await.unwrap();

    if let ai_token_dashboard::model::AppStatus::Active { today, .. } = &info.status {
        let t = today.as_ref().unwrap();
        assert_eq!(t.input, 200);
        assert_eq!(t.output, 100);
        assert_eq!(t.cache_creation, 200);
        assert_eq!(t.cache_read, 300);
        assert_eq!(t.total(), 800);
    } else {
        panic!("expected Active status");
    }
}

#[tokio::test]
async fn test_monthly_excludes_prior_month() {
    let dir = TempDir::new().unwrap();
    let now = Utc::now();
    let today = now.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    // A timestamp from last year
    let old = "2020-01-15T10:00:00Z".to_string();

    write_jsonl(
        &dir,
        "session.jsonl",
        &[
            make_line(&today, 1000, 500, 0, 0),
            make_line(&old, 9999, 9999, 9999, 9999),
        ],
    );

    let cfg = AppConfig {
        enabled: true,
        custom_log_paths: vec![dir.path().to_string_lossy().to_string()],
        hourly_limit_tokens: None,
        daily_limit_tokens: None,
        weekly_limit_tokens: None,
        monthly_limit_tokens: None,
        manual_today_tokens: None,
        manual_month_tokens: None,
        subscription_cost_eur: None,
        monthly_budget_usd: None,
        api_key_file: None,
        billing_day: None,
        plan: None,
    };

    let adapter = ClaudeCodeAdapter;
    let info = adapter.collect(&cfg).await.unwrap();

    if let ai_token_dashboard::model::AppStatus::Active { month, .. } = &info.status {
        let m = month.as_ref().unwrap();
        // Only the current-month line should be counted
        assert_eq!(m.input, 1000);
        assert_eq!(m.output, 500);
    } else {
        panic!("expected Active status");
    }
}

#[tokio::test]
async fn test_duplicate_message_ids_count_only_final_usage_once() {
    let dir = TempDir::new().unwrap();
    let partial_at = Utc::now();
    let final_at = partial_at + chrono::Duration::seconds(1);
    let partial = partial_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let final_ts = final_at.format("%Y-%m-%dT%H:%M:%SZ").to_string();

    write_jsonl(
        &dir,
        "partial.jsonl",
        &[make_line_with_id(&partial, "msg_shared", 100, 10)],
    );
    write_jsonl(
        &dir,
        "final.jsonl",
        &[make_line_with_id(&final_ts, "msg_shared", 100, 50)],
    );

    let cfg = AppConfig {
        enabled: true,
        custom_log_paths: vec![dir.path().to_string_lossy().to_string()],
        hourly_limit_tokens: None,
        daily_limit_tokens: None,
        weekly_limit_tokens: None,
        monthly_limit_tokens: None,
        manual_today_tokens: None,
        manual_month_tokens: None,
        subscription_cost_eur: None,
        monthly_budget_usd: None,
        api_key_file: None,
        billing_day: None,
        plan: None,
    };

    let info = ClaudeCodeAdapter.collect(&cfg).await.unwrap();
    if let ai_token_dashboard::model::AppStatus::Active { today, month, .. } = &info.status {
        let today = today.as_ref().unwrap();
        let month = month.as_ref().unwrap();
        assert_eq!(today.input, 100);
        assert_eq!(today.output, 50);
        assert_eq!(today.total(), 150);
        assert_eq!(month.total(), 150);
    } else {
        panic!("expected Active status");
    }
}

#[tokio::test]
async fn test_malformed_lines_skipped() {
    let dir = TempDir::new().unwrap();
    let today = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();

    let good = make_line(&today, 100, 50, 0, 0);
    let bad = "not json at all {{{".to_string();
    let user_line = serde_json::json!({"type": "user", "timestamp": today}).to_string();

    write_jsonl(&dir, "s.jsonl", &[bad, user_line, good]);

    let cfg = AppConfig {
        enabled: true,
        custom_log_paths: vec![dir.path().to_string_lossy().to_string()],
        hourly_limit_tokens: None,
        daily_limit_tokens: None,
        weekly_limit_tokens: None,
        monthly_limit_tokens: None,
        manual_today_tokens: None,
        manual_month_tokens: None,
        subscription_cost_eur: None,
        monthly_budget_usd: None,
        api_key_file: None,
        billing_day: None,
        plan: None,
    };

    let adapter = ClaudeCodeAdapter;
    let info = adapter.collect(&cfg).await.unwrap();

    if let ai_token_dashboard::model::AppStatus::Active { today, .. } = &info.status {
        let t = today.as_ref().unwrap();
        assert_eq!(t.total(), 150);
    } else {
        panic!("expected Active status");
    }
}
