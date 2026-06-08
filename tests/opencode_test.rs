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
