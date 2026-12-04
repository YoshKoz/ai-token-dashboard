use ai_token_dashboard::adapters::opencode_shared::{
    model_is_free, query_other_provider_sessions, query_sessions_by_provider, SessionFilter,
};
use chrono::{Datelike, TimeZone, Utc};
use rusqlite::Connection;
use std::path::PathBuf;
use tempfile::TempDir;

fn create_test_db(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("opencode.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL
        );
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            time_created INTEGER NOT NULL,
            tokens_input INTEGER NOT NULL,
            tokens_output INTEGER NOT NULL,
            tokens_reasoning INTEGER NOT NULL,
            tokens_cache_read INTEGER NOT NULL,
            tokens_cache_write INTEGER NOT NULL,
            cost REAL NOT NULL,
            model TEXT NOT NULL
        )",
    )
    .unwrap();
    path
}

fn insert_row(conn: &Connection, id: &str, time_created_ms: i64, input: u64, output: u64) {
    let data = serde_json::json!({
        "tokens": {
            "input": input,
            "output": output,
            "total": input + output,
            "cache": { "write": 0, "read": 0 }
        }
    })
    .to_string();
    conn.execute(
        "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, 'sess', ?2, ?2, ?3)",
        rusqlite::params![id, time_created_ms, data],
    )
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn insert_assistant_message(
    conn: &Connection,
    id: &str,
    session_id: &str,
    time_created_ms: i64,
    provider_id: &str,
    model_id: &str,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
    cost: f64,
) {
    let total = input + output + reasoning + cache_read + cache_write;
    let data = serde_json::json!({
        "role": "assistant",
        "providerID": provider_id,
        "modelID": model_id,
        "cost": cost,
        "tokens": {
            "input": input,
            "output": output,
            "reasoning": reasoning,
            "total": total,
            "cache": { "read": cache_read, "write": cache_write }
        }
    })
    .to_string();
    conn.execute(
        "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?3, ?4)",
        rusqlite::params![id, session_id, time_created_ms, data],
    )
    .unwrap();
}

fn insert_session(
    conn: &Connection,
    id: &str,
    time_created_ms: i64,
    provider_id: &str,
    model_id: &str,
    tokens: u64,
    cost: f64,
) {
    let model = serde_json::json!({ "providerID": provider_id, "id": model_id }).to_string();
    conn.execute(
        "INSERT INTO session (id, time_created, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write, cost, model) VALUES (?1, ?2, ?3, 0, 0, 0, 0, ?4, ?5)",
        rusqlite::params![id, time_created_ms, tokens, cost, model],
    )
    .unwrap();
}

#[test]
fn test_new_activity_from_old_session_counts_in_actual_period() {
    let dir = TempDir::new().unwrap();
    let db_path = create_test_db(&dir);
    let conn = Connection::open(&db_path).unwrap();
    let now_ms = Utc::now().timestamp_millis();
    let month_start_ms = Utc
        .with_ymd_and_hms(Utc::now().year(), Utc::now().month(), 1, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    insert_session(
        &conn,
        "old-session",
        month_start_ms - 86_400_000,
        "opencode-go",
        "qwen",
        9_999,
        9.99,
    );
    insert_assistant_message(
        &conn,
        "new-response",
        "old-session",
        now_ms,
        "opencode-go",
        "qwen",
        100,
        50,
        10,
        20,
        30,
        0.25,
    );
    drop(conn);

    let (_today, month) = query_sessions_by_provider(
        &db_path,
        "opencode-go",
        now_ms,
        month_start_ms,
        SessionFilter::All,
    )
    .unwrap();
    assert_eq!(month.input, 110);
    assert_eq!(month.output, 50);
    assert_eq!(month.cache_read, 20);
    assert_eq!(month.cache_creation, 30);
    assert_eq!(month.total(), 210);
    assert_eq!(month.cost_usd, 0.25);
    assert!(!month.cost_exact);
}

#[test]
fn test_mixed_provider_session_attributes_each_response() {
    let dir = TempDir::new().unwrap();
    let db_path = create_test_db(&dir);
    let conn = Connection::open(&db_path).unwrap();
    let now_ms = Utc::now().timestamp_millis();
    let month_start_ms = now_ms - 1000;
    insert_session(&conn, "mixed", now_ms, "opencode-go", "qwen", 9_999, 9.99);
    insert_assistant_message(
        &conn,
        "go",
        "mixed",
        now_ms,
        "opencode-go",
        "qwen",
        100,
        50,
        0,
        0,
        0,
        0.1,
    );
    insert_assistant_message(
        &conn,
        "other",
        "mixed",
        now_ms,
        "llama-server",
        "local",
        200,
        100,
        0,
        0,
        0,
        0.2,
    );
    insert_assistant_message(
        &conn,
        "free",
        "mixed",
        now_ms,
        "opencode",
        "space-bunny-free",
        300,
        150,
        0,
        0,
        0,
        0.0,
    );
    insert_assistant_message(
        &conn,
        "zen",
        "mixed",
        now_ms,
        "opencode",
        "claude-fable-5",
        400,
        200,
        0,
        0,
        0,
        0.4,
    );
    drop(conn);

    let (_, go) = query_sessions_by_provider(
        &db_path,
        "opencode-go",
        now_ms,
        month_start_ms,
        SessionFilter::All,
    )
    .unwrap();
    let (_, other) = query_other_provider_sessions(&db_path, now_ms, month_start_ms).unwrap();
    let (_, free) = query_sessions_by_provider(
        &db_path,
        "opencode",
        now_ms,
        month_start_ms,
        SessionFilter::FreeOnly,
    )
    .unwrap();
    let (_, zen) = query_sessions_by_provider(
        &db_path,
        "opencode",
        now_ms,
        month_start_ms,
        SessionFilter::PaidOnly,
    )
    .unwrap();
    assert_eq!(go.total(), 150);
    assert_eq!(go.cost_usd, 0.1);
    assert_eq!(other.total(), 300);
    assert_eq!(other.cost_usd, 0.2);
    assert_eq!(free.total(), 450);
    assert_eq!(zen.total(), 600);
}

#[test]
fn test_new_free_model_suffix_is_not_misclassified_as_paid() {
    assert!(model_is_free("space-bunny-free"));
    assert!(model_is_free("laguna-s-2.1-free"));
    assert!(model_is_free("deepseek-v4.1-flash-free"));
    assert!(model_is_free("big-pickle"));
    assert!(model_is_free("gpt-4-mini")); // historical model ID
    assert!(!model_is_free("gpt-6.1-sol"));
    assert!(!model_is_free("claude-fable-5"));

    let dir = TempDir::new().unwrap();
    let db_path = create_test_db(&dir);
    let conn = Connection::open(&db_path).unwrap();
    let now_ms = Utc::now().timestamp_millis();
    let month_start_ms = now_ms - 1000;
    insert_session(
        &conn,
        "free-session",
        now_ms,
        "opencode",
        "space-bunny-free",
        450,
        0.0,
    );
    insert_assistant_message(
        &conn,
        "free-response",
        "free-session",
        now_ms,
        "opencode",
        "space-bunny-free",
        300,
        150,
        0,
        0,
        0,
        0.0,
    );
    drop(conn);

    let (_, free) = query_sessions_by_provider(
        &db_path,
        "opencode",
        now_ms,
        month_start_ms,
        SessionFilter::FreeOnly,
    )
    .unwrap();
    let (_, paid) = query_sessions_by_provider(
        &db_path,
        "opencode",
        now_ms,
        month_start_ms,
        SessionFilter::PaidOnly,
    )
    .unwrap();
    assert_eq!(free.total(), 450);
    assert!(paid.is_empty());
}

#[test]
fn test_token_row_parsing() {
    let dir = TempDir::new().unwrap();
    let db_path = create_test_db(&dir);

    let now = Utc::now();
    let today_ms = now.timestamp_millis();

    let conn = Connection::open(&db_path).unwrap();
    insert_row(&conn, "r1", today_ms, 500, 250);
    insert_row(&conn, "r2", today_ms, 300, 100);
    drop(conn);

    // Read it back directly to verify schema
    let conn =
        Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT data, time_created FROM message WHERE time_created >= ?")
        .unwrap();

    let mut total_input = 0u64;
    let mut total_output = 0u64;

    let rows = stmt
        .query_map([today_ms - 1000], |row| {
            let data: String = row.get(0)?;
            let tc: i64 = row.get(1)?;
            Ok((data, tc))
        })
        .unwrap();

    for row in rows {
        let (data, _) = row.unwrap();
        let v: serde_json::Value = serde_json::from_str(&data).unwrap();
        total_input += v["tokens"]["input"].as_u64().unwrap_or(0);
        total_output += v["tokens"]["output"].as_u64().unwrap_or(0);
    }

    assert_eq!(total_input, 800);
    assert_eq!(total_output, 350);
}

#[test]
fn test_old_rows_excluded() {
    let dir = TempDir::new().unwrap();
    let db_path = create_test_db(&dir);

    let now_ms = Utc::now().timestamp_millis();
    let old_ms = 1_000_000_000i64 * 1000; // year 2001

    let conn = Connection::open(&db_path).unwrap();
    insert_row(&conn, "new", now_ms, 100, 50);
    insert_row(&conn, "old", old_ms, 9999, 9999);
    drop(conn);

    let month_start = Utc::now();
    let month_start_ms = Utc
        .with_ymd_and_hms(month_start.year(), month_start.month(), 1, 0, 0, 0)
        .unwrap()
        .timestamp_millis();

    let conn =
        Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = conn
        .prepare("SELECT data FROM message WHERE time_created >= ?")
        .unwrap();

    let mut total_input = 0u64;
    let rows = stmt
        .query_map([month_start_ms], |row| row.get::<_, String>(0))
        .unwrap();
    for row in rows {
        let data = row.unwrap();
        let v: serde_json::Value = serde_json::from_str(&data).unwrap();
        total_input += v["tokens"]["input"].as_u64().unwrap_or(0);
    }

    assert_eq!(total_input, 100, "old row should be excluded");
}
